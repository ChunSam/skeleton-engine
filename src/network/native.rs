use super::{NetworkConfig, NetworkEvent};
use std::collections::VecDeque;
use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tungstenite::client::IntoClientRequest;
use tungstenite::error::{CapacityError, UrlError};
use tungstenite::handshake::HandshakeError;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tungstenite::stream::{MaybeTlsStream, Mode};

type Socket = tungstenite::WebSocket<MaybeTlsStream<DeadlineStream>>;

/// A `TcpStream` that, while `deadline` is set, re-arms its I/O timeout to the time **left**
/// before every read and write, and fails with `TimedOut` once it has passed.
///
/// Setting the timeout once is not a deadline: it bounds each read, so a peer that drips one
/// handshake byte per period keeps the handshake alive indefinitely (TLS adds round trips of its
/// own). The deadline is cleared once the handshake completes; after that the stream is a plain
/// `TcpStream` with the loop's poll timeout.
struct DeadlineStream {
    tcp: TcpStream,
    deadline: Option<Instant>,
}

impl DeadlineStream {
    fn arm(&self, read: bool) -> io::Result<()> {
        let Some(deadline) = self.deadline else {
            return Ok(());
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "handshake timed out",
            ));
        }
        if read {
            self.tcp.set_read_timeout(Some(left))
        } else {
            self.tcp.set_write_timeout(Some(left))
        }
    }
}

impl io::Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.arm(true)?;
        self.tcp.read(buf)
    }
}

impl io::Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.arm(false)?;
        self.tcp.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.arm(false)?;
        self.tcp.flush()
    }
}
type EventBuffer = Arc<Mutex<VecDeque<NetworkEvent>>>;

/// Redirects followed during the handshake — the count `tungstenite::connect` used, kept so the
/// switch to [`open_socket`] changed only the timeout.
const MAX_REDIRECTS: u8 = 3;

/// How long the courtesy close after a refused message may block before the thread gives up.
const CLOSE_GRACE: Duration = Duration::from_secs(1);

fn timed_out(what: &str) -> tungstenite::Error {
    tungstenite::Error::Io(io::Error::new(io::ErrorKind::TimedOut, what.to_string()))
}

/// Time left before `deadline`, or a `TimedOut` error once it has passed.
fn remaining(deadline: Instant, what: &str) -> tungstenite::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(timed_out(what))
    } else {
        Ok(left)
    }
}

/// One TCP connect + WebSocket handshake, every blocking step bounded by `deadline` (the reads
/// and writes through [`DeadlineStream`]).
///
/// `tungstenite::connect` blocks with no timeout at all, and the socket's read timeout used to be
/// set only *after* it returned — so a server that accepted TCP and never answered the upgrade
/// wedged the client thread forever: no event, `disconnect()` and `Drop` unable to end it, and
/// every reconnect leaking another stuck thread. This is the same sequence with the deadline
/// applied to the TCP connect and, re-armed with the time left, to every handshake read and write.
///
/// ⚠️ Name resolution (`to_socket_addrs`) is still the system resolver's blocking call; it has
/// its own timeouts and std offers no way to bound it further.
fn handshake_once(
    request: tungstenite::handshake::client::Request,
    deadline: Instant,
    config: WebSocketConfig,
) -> tungstenite::Result<Socket> {
    let uri = request.uri();
    let mode = tungstenite::client::uri_mode(uri)?;
    let host = uri
        .host()
        .ok_or(tungstenite::Error::Url(UrlError::NoHostName))?;
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    let port = uri.port_u16().unwrap_or(match mode {
        Mode::Plain => 80,
        Mode::Tls => 443,
    });

    let mut last_err = None;
    let mut stream = None;
    for addr in (host, port).to_socket_addrs()? {
        let left = remaining(deadline, "connect timed out")?;
        match TcpStream::connect_timeout(&addr, left) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let stream = match (stream, last_err) {
        (Some(s), _) => s,
        (None, Some(e)) => return Err(tungstenite::Error::Io(e)),
        (None, None) => {
            return Err(tungstenite::Error::Url(UrlError::UnableToConnect(
                uri.to_string(),
            )))
        }
    };
    stream.set_nodelay(true)?;
    let stream = DeadlineStream {
        tcp: stream,
        deadline: Some(deadline),
    };

    match tungstenite::client_tls_with_config(request, stream, Some(config), None) {
        Ok((socket, _)) => Ok(socket),
        Err(HandshakeError::Failure(e)) => Err(e),
        // A blocking stream only "interrupts" when a read or write hit the timeout set above.
        Err(HandshakeError::Interrupted(_)) => Err(timed_out("handshake timed out")),
    }
}

/// Opens the socket within `timeout`, following up to [`MAX_REDIRECTS`] redirects (the whole
/// sequence shares the one deadline).
fn open_socket(
    url: &str,
    timeout: Duration,
    config: WebSocketConfig,
) -> tungstenite::Result<Socket> {
    let deadline = Instant::now() + timeout;
    let (parts, ()) = url.into_client_request()?.into_parts();
    let mut uri = parts.uri.clone();
    for attempt in 0..=MAX_REDIRECTS {
        let mut builder = tungstenite::http::Request::builder()
            .uri(uri.clone())
            .method(parts.method.clone())
            .version(parts.version);
        if let Some(headers) = builder.headers_mut() {
            *headers = parts.headers.clone();
        }
        let request = builder.body(())?;
        match handshake_once(request, deadline, config) {
            Err(tungstenite::Error::Http(res))
                if res.status().is_redirection() && attempt < MAX_REDIRECTS =>
            {
                let Some(location) = res.headers().get("Location") else {
                    return Err(tungstenite::Error::Http(res));
                };
                uri = location.to_str()?.parse()?;
            }
            other => return other,
        }
    }
    unreachable!("the last attempt returns from inside the loop")
}

/// The TCP stream under the WebSocket, plain or TLS.
fn inner_stream(socket: &mut Socket) -> Option<&mut DeadlineStream> {
    match socket.get_mut() {
        MaybeTlsStream::Plain(stream) => Some(stream),
        // rustls::StreamOwned.sock is a pub field (rustls 0.22+), so wss:// connections are
        // reached the same way.
        MaybeTlsStream::Rustls(tls) => Some(&mut tls.sock),
        _ => None,
    }
}

/// Reports an unexpected end of the connection: an `Error` with the cause, then `Disconnected`.
///
/// **Every** exit that the game did not ask for goes through here. The send path used to clear
/// `connected` and return with no event at all, so a game that tears its world down on
/// `Disconnected` (as `netplay_game` does) sat on "Connected" forever.
fn report_failure(buffer: &EventBuffer, connected: &AtomicBool, cause: String, capacity: usize) {
    connected.store(false, Ordering::Release);
    super::push_event_bounded(buffer, NetworkEvent::Error(cause), capacity);
    super::push_event_bounded(
        buffer,
        NetworkEvent::Disconnected {
            reason: "error".into(),
        },
        capacity,
    );
}

enum OutMsg {
    Binary(Vec<u8>),
    Text(String),
    Close,
}

pub struct NetworkClient {
    event_buffer: Arc<Mutex<VecDeque<NetworkEvent>>>,
    msg_tx: std::sync::mpsc::SyncSender<OutMsg>,
    connected: Arc<AtomicBool>,
    /// Set by `disconnect()` and checked by the background thread each loop iteration.
    /// This guarantees the Close reaches the thread even when the outbound queue is full.
    /// `pub(super)` so the sibling `tests` module can assert on the flag without going
    /// through the public API.
    pub(super) close_requested: Arc<AtomicBool>,
}

impl NetworkClient {
    /// Starts a WebSocket connection on a background thread.
    /// Emits [`NetworkEvent::Connected`] on success or [`NetworkEvent::Error`] on failure.
    pub fn connect(url: &str) -> Self {
        Self::connect_with_config(url, NetworkConfig::default())
    }

    pub fn connect_with_config(url: &str, config: NetworkConfig) -> Self {
        let event_buffer = Arc::new(Mutex::new(VecDeque::<NetworkEvent>::new()));
        let thread_event_buffer = Arc::clone(&event_buffer);
        let (msg_tx, msg_rx) = std::sync::mpsc::sync_channel::<OutMsg>(config.max_pending_messages);
        let url = url.to_string();
        let max_message_bytes = config.max_message_bytes;
        let max_pending_events = config.max_pending_events;
        // Clamp to a 1 ms floor: a zero read timeout puts the socket into blocking mode, which would
        // wedge the loop on `read` and never service the outbound channel.
        let read_timeout = config.read_timeout.max(Duration::from_millis(1));
        let connect_timeout = config.connect_timeout;
        // The size cap lives INSIDE tungstenite: it checks a frame's declared length in the header,
        // before reading the payload. Checking `data.len()` after `read()` — what this did before —
        // bounded nothing, because tungstenite's own defaults (64 MiB message, 16 MiB frame) had
        // already accepted and buffered the whole thing.
        let ws_config = WebSocketConfig::default()
            .max_message_size(Some(max_message_bytes))
            .max_frame_size(Some(max_message_bytes));
        let connected = Arc::new(AtomicBool::new(false));
        let thread_connected = Arc::clone(&connected);
        let close_requested = Arc::new(AtomicBool::new(false));
        let thread_close_requested = Arc::clone(&close_requested);

        std::thread::spawn(move || {
            let mut socket = match open_socket(&url, connect_timeout, ws_config) {
                Ok(s) => s,
                Err(e) => {
                    super::push_event_bounded(
                        &thread_event_buffer,
                        NetworkEvent::Error(format!("connect failed: {e}")),
                        max_pending_events,
                    );
                    // connected stays false — no cleanup needed
                    return;
                }
            };

            // `read_timeout` (from NetworkConfig, default 5 ms) → the loop checks the outbound
            // channel this often. Set directly on the inner TcpStream for both plain TCP and TLS.
            // The handshake's write timeout is cleared again: sends block as they always have.
            if let Some(stream) = inner_stream(&mut socket) {
                stream.deadline = None;
                stream.tcp.set_read_timeout(Some(read_timeout)).ok();
                stream.tcp.set_write_timeout(None).ok();
            }

            thread_connected.store(true, Ordering::Release);
            super::push_event_bounded(
                &thread_event_buffer,
                NetworkEvent::Connected,
                max_pending_events,
            );

            loop {
                // Check the close flag first — reliable close path even when the
                // outbound channel queue is full (task 1).
                if thread_close_requested.load(Ordering::Acquire) {
                    thread_connected.store(false, Ordering::Release);
                    socket.close(None).ok();
                    super::push_event_bounded(
                        &thread_event_buffer,
                        NetworkEvent::Disconnected {
                            reason: "local close".into(),
                        },
                        max_pending_events,
                    );
                    return;
                }

                // Process outbound messages
                loop {
                    match msg_rx.try_recv() {
                        Ok(out @ (OutMsg::Binary(_) | OutMsg::Text(_))) => {
                            let message = match out {
                                OutMsg::Binary(data) => tungstenite::Message::Binary(data.into()),
                                OutMsg::Text(text) => tungstenite::Message::Text(text.into()),
                                OutMsg::Close => unreachable!("matched by the arm below"),
                            };
                            if let Err(e) = socket.send(message) {
                                report_failure(
                                    &thread_event_buffer,
                                    &thread_connected,
                                    format!("send failed: {e}"),
                                    max_pending_events,
                                );
                                return;
                            }
                        }
                        Ok(OutMsg::Close) => {
                            thread_connected.store(false, Ordering::Release);
                            socket.close(None).ok();
                            super::push_event_bounded(
                                &thread_event_buffer,
                                NetworkEvent::Disconnected {
                                    reason: "local close".into(),
                                },
                                max_pending_events,
                            );
                            return;
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            thread_connected.store(false, Ordering::Release);
                            return;
                        }
                    }
                }

                // Process inbound messages (WouldBlock / TimedOut on timeout)
                match socket.read() {
                    Ok(tungstenite::Message::Binary(data)) => {
                        super::push_event_bounded(
                            &thread_event_buffer,
                            NetworkEvent::BinaryMessage(data.to_vec()),
                            max_pending_events,
                        );
                    }
                    Ok(tungstenite::Message::Text(text)) => {
                        super::push_event_bounded(
                            &thread_event_buffer,
                            NetworkEvent::TextMessage(text.to_string()),
                            max_pending_events,
                        );
                    }
                    Ok(tungstenite::Message::Close(frame)) => {
                        let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                        thread_connected.store(false, Ordering::Release);
                        super::push_event_bounded(
                            &thread_event_buffer,
                            NetworkEvent::Disconnected { reason },
                            max_pending_events,
                        );
                        return;
                    }
                    Ok(_) => {} // Ping / Pong / Frame — handled internally by tungstenite
                    Err(tungstenite::Error::Io(e))
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        // No data available — restart the loop
                    }
                    // Over `max_message_bytes`, refused from the frame header — the payload was
                    // never read. The rest of that frame is still in the stream, so there is no
                    // resynchronising: report it, close with 1009 (Message Too Big), and end.
                    // The web client closes on the same condition (`wasm_impl.rs`).
                    Err(tungstenite::Error::Capacity(CapacityError::MessageTooLong {
                        size,
                        ..
                    })) => {
                        thread_connected.store(false, Ordering::Release);
                        super::push_event_bounded(
                            &thread_event_buffer,
                            NetworkEvent::MessageTooLarge {
                                len: size,
                                limit: max_message_bytes,
                            },
                            max_pending_events,
                        );
                        // Events first: the close below writes, and a peer that has stopped
                        // reading must not be able to withhold `Disconnected` by stalling it.
                        super::push_event_bounded(
                            &thread_event_buffer,
                            NetworkEvent::Disconnected {
                                reason: "message too large".into(),
                            },
                            max_pending_events,
                        );
                        // Best effort, and bounded: the thread must still end.
                        if let Some(stream) = inner_stream(&mut socket) {
                            stream.deadline = Some(Instant::now() + CLOSE_GRACE);
                        }
                        socket
                            .close(Some(CloseFrame {
                                code: CloseCode::Size,
                                reason: "message too large".into(),
                            }))
                            .ok();
                        socket.flush().ok();
                        return;
                    }
                    Err(e) => {
                        report_failure(
                            &thread_event_buffer,
                            &thread_connected,
                            e.to_string(),
                            max_pending_events,
                        );
                        return;
                    }
                }
            }
        });

        Self {
            event_buffer,
            msg_tx,
            connected,
            close_requested,
        }
    }

    pub fn send_bytes(&self, data: &[u8]) {
        if let Err(e) = self.msg_tx.try_send(OutMsg::Binary(data.to_vec())) {
            log::warn!(
                "network: {} — binary message dropped ({} bytes)",
                send_failure(&e),
                data.len()
            );
        }
    }

    pub fn send_text(&self, text: impl Into<String>) {
        let text = text.into();
        let len = text.len();
        if let Err(e) = self.msg_tx.try_send(OutMsg::Text(text)) {
            log::warn!(
                "network: {} — text message dropped ({len} bytes)",
                send_failure(&e)
            );
        }
    }

    /// Sends only if the outbound queue is not full; returns whether the send succeeded.
    pub fn try_send_bytes(&self, data: &[u8]) -> bool {
        self.msg_tx.try_send(OutMsg::Binary(data.to_vec())).is_ok()
    }

    /// Sends only if the outbound queue is not full; returns whether the send succeeded.
    pub fn try_send_text(&self, text: impl Into<String>) -> bool {
        self.msg_tx.try_send(OutMsg::Text(text.into())).is_ok()
    }

    /// Requests the background thread to close the WebSocket and exit.
    ///
    /// The close flag (`close_requested`) is set unconditionally so the thread will see
    /// it on its next loop iteration even if the outbound message queue is full. A
    /// best-effort `OutMsg::Close` is also enqueued for faster response; if the queue is
    /// full the flag alone is sufficient.
    pub fn disconnect(&self) {
        self.close_requested.store(true, Ordering::Release);
        if self.msg_tx.try_send(OutMsg::Close).is_err() {
            log::warn!(
                "network: disconnect — outbound queue full; close flag set, thread will exit on next tick"
            );
        }
    }

    /// Returns `true` while the WebSocket handshake has completed and no disconnect or error
    /// has been observed yet. Mirrors the WASM implementation, which checks
    /// `WebSocket.readyState === OPEN`.
    ///
    /// The flag is set by the background thread immediately before emitting
    /// [`NetworkEvent::Connected`] and cleared on every exit path (remote close, local
    /// disconnect, I/O error, or channel drop), so it is safe to poll from the game thread at
    /// any time. Note that there is an inherent race between setting the flag and the main
    /// thread reading it (the same race that exists when reacting to [`NetworkEvent::Connected`]
    /// / [`NetworkEvent::Disconnected`]); treat this as a best-effort snapshot, not a
    /// synchronisation barrier.
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn poll(&mut self) -> Vec<NetworkEvent> {
        let mut out = Vec::new();
        self.poll_into(&mut out);
        out
    }

    /// Moves every received event to the end of `out`, keeping both buffers' capacity.
    pub(super) fn poll_into(&mut self, out: &mut Vec<NetworkEvent>) {
        if let Ok(mut events) = self.event_buffer.lock() {
            out.extend(events.drain(..));
        }
    }
}

/// Why a send was refused. A full queue and a connection that has already ended used to be logged
/// alike as "send queue full", which sent whoever read the log looking at the wrong cause.
fn send_failure<T>(e: &std::sync::mpsc::TrySendError<T>) -> &'static str {
    match e {
        std::sync::mpsc::TrySendError::Full(_) => "send queue full",
        std::sync::mpsc::TrySendError::Disconnected(_) => "connection closed",
    }
}

/// Signals the background thread to close the socket when the [`NetworkClient`] is dropped.
///
/// The thread checks `close_requested` each loop iteration and exits cleanly (calling
/// `socket.close()`). This only requests the exit: the thread is not joined and may outlive the resource.
///
/// A `Disconnected` the thread may queue on a normal close (a refused or failed connect queues
/// only `Error`) is unobservable: events are read through the client.
/// To observe the close, call [`disconnect`](NetworkClient::disconnect) and keep the client.
impl Drop for NetworkClient {
    fn drop(&mut self) {
        self.close_requested.store(true, Ordering::Release);
        // Best-effort fast path — ignored if the queue is full; the flag is the guarantee.
        let _ = self.msg_tx.try_send(OutMsg::Close);
    }
}
