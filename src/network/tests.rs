use super::*;
use crate::ecs::world::World;

#[test]
fn network_config_defaults() {
    let cfg = NetworkConfig::default();
    assert_eq!(cfg.max_message_bytes, DEFAULT_MAX_MESSAGE_BYTES);
    assert_eq!(cfg.max_pending_messages, DEFAULT_MAX_PENDING_MESSAGES);
    assert_eq!(cfg.max_pending_events, DEFAULT_MAX_PENDING_EVENTS);
    assert_eq!(
        cfg.read_timeout, DEFAULT_READ_TIMEOUT,
        "read_timeout defaults to the historical 5 ms"
    );
    assert_eq!(cfg.connect_timeout, DEFAULT_CONNECT_TIMEOUT);
}

#[test]
fn network_config_carries_custom_read_timeout() {
    let cfg = NetworkConfig {
        read_timeout: std::time::Duration::from_millis(1),
        ..Default::default()
    };
    assert_eq!(cfg.read_timeout, std::time::Duration::from_millis(1));
    // The other fields keep their defaults (struct-update syntax).
    assert_eq!(cfg.max_message_bytes, DEFAULT_MAX_MESSAGE_BYTES);
}

#[test]
fn connect_with_custom_read_timeout_constructs() {
    // The config→thread plumbing must accept a custom read_timeout without panicking and behave
    // like a normal failed connect (port 1 never listens). Exercises the new field end-to-end on
    // the native client path.
    let cfg = NetworkConfig {
        read_timeout: std::time::Duration::from_millis(1),
        ..Default::default()
    };
    let client = native::NetworkClient::connect_with_config("ws://127.0.0.1:1", cfg);
    assert!(
        !client.is_connected(),
        "is_connected stays false against a dead port regardless of read_timeout"
    );
}

#[test]
fn network_bounded_channel_drops_on_full() {
    // SyncSender with capacity 1: first send succeeds, second fails (full).
    let (tx, _rx) = std::sync::mpsc::sync_channel::<u8>(1);
    assert!(tx.try_send(1).is_ok());
    assert!(
        tx.try_send(2).is_err(),
        "queue should be full after capacity is reached"
    );
}

#[test]
fn receive_queue_reports_full_when_capacity_reached() {
    // capacity=1: pushing the first message fills the queue; the second
    // triggers first-overflow handling, which displaces the queued message and
    // installs the marker with dropped=2 (one displaced + one rejected).
    let buffer = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
    push_event_bounded(&buffer, NetworkEvent::TextMessage("first".into()), 1);
    push_event_bounded(&buffer, NetworkEvent::TextMessage("dropped".into()), 1);
    let events: Vec<_> = buffer.lock().unwrap().iter().cloned().collect();
    assert!(matches!(
        events.as_slice(),
        [NetworkEvent::ReceiveQueueFull {
            dropped: 2,
            capacity: 1
        }]
    ));

    // A queued `Connected` is never the displaced slot — this test used to pin the opposite.
    let buffer = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
    push_event_bounded(&buffer, NetworkEvent::Connected, 1);
    push_event_bounded(&buffer, NetworkEvent::TextMessage("dropped".into()), 1);
    let events: Vec<_> = buffer.lock().unwrap().iter().cloned().collect();
    assert!(matches!(
        events.as_slice(),
        [
            NetworkEvent::Connected,
            NetworkEvent::ReceiveQueueFull {
                dropped: 1,
                capacity: 1
            }
        ]
    ));
}

// ── push_event_bounded overflow invariants ────────────────────────────────

/// Helper: create a fresh native event buffer.
fn make_buffer() -> std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<NetworkEvent>>> {
    std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()))
}

/// Helper: drain all events from a buffer.
fn drain_buffer(
    buffer: &std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<NetworkEvent>>>,
) -> Vec<NetworkEvent> {
    buffer.lock().unwrap().drain(..).collect()
}

/// Helper: current length of the buffer.
fn buf_len(
    buffer: &std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<NetworkEvent>>>,
) -> usize {
    buffer.lock().unwrap().len()
}

#[test]
fn overflow_accumulates_dropped_across_multiple_rejections() {
    // capacity=3: fill with 2 real events, then send 4 overflow events.
    // First overflow: displaces the 2nd real event, marker installed with dropped=2.
    // Next 3 overflows: marker incremented to 3, 4, 5.
    let buf = make_buffer();
    let cap = 3;
    push_event_bounded(&buf, NetworkEvent::Connected, cap); // slot 0
    push_event_bounded(&buf, NetworkEvent::TextMessage("a".into()), cap); // slot 1
    push_event_bounded(&buf, NetworkEvent::TextMessage("b".into()), cap); // slot 2 (fills queue)
                                                                          // overflow 1 — displaces "b" (back), installs marker with dropped=2
    push_event_bounded(&buf, NetworkEvent::TextMessage("ov1".into()), cap);
    assert_eq!(buf_len(&buf), 3, "len must stay at capacity");
    // overflow 2, 3, 4 — increment marker
    push_event_bounded(&buf, NetworkEvent::TextMessage("ov2".into()), cap);
    push_event_bounded(&buf, NetworkEvent::TextMessage("ov3".into()), cap);
    push_event_bounded(&buf, NetworkEvent::TextMessage("ov4".into()), cap);
    assert_eq!(buf_len(&buf), 3, "len must stay at capacity");

    let events = drain_buffer(&buf);
    assert_eq!(events.len(), 3);
    assert!(matches!(events[0], NetworkEvent::Connected));
    assert!(matches!(events[1], NetworkEvent::TextMessage(_)));
    assert!(
        matches!(
            events[2],
            NetworkEvent::ReceiveQueueFull {
                dropped: 5,
                capacity: 3
            }
        ),
        "expected dropped=5 (2 on install + 3 increments), got {:?}",
        events[2]
    );
}

#[test]
fn overflow_does_not_remove_events_queued_before_the_back() {
    // With capacity=4 fill 3 slots, then overflow multiple times.
    // Only the event at slot 3 (back) is displaced when the marker is installed;
    // slots 0-2 must survive intact.
    let buf = make_buffer();
    let cap = 4;
    push_event_bounded(&buf, NetworkEvent::Connected, cap); // slot 0
    push_event_bounded(&buf, NetworkEvent::TextMessage("s1".into()), cap); // slot 1
    push_event_bounded(&buf, NetworkEvent::BinaryMessage(vec![1, 2]), cap); // slot 2
    push_event_bounded(&buf, NetworkEvent::TextMessage("s3".into()), cap); // slot 3 (fills)
                                                                           // overflow events
    for _ in 0..5 {
        push_event_bounded(&buf, NetworkEvent::TextMessage("ov".into()), cap);
    }
    assert_eq!(buf_len(&buf), 4, "len must equal capacity");

    let events = drain_buffer(&buf);
    assert!(
        matches!(events[0], NetworkEvent::Connected),
        "slot 0 preserved"
    );
    assert!(
        matches!(events[1], NetworkEvent::TextMessage(_)),
        "slot 1 preserved"
    );
    assert!(
        matches!(events[2], NetworkEvent::BinaryMessage(_)),
        "slot 2 preserved"
    );
    // slot 3 holds the marker (s3 was displaced + 5 overflow events → dropped=6)
    assert!(
        matches!(events[3], NetworkEvent::ReceiveQueueFull { dropped: 6, .. }),
        "marker at slot 3 with dropped=6, got {:?}",
        events[3]
    );
}

#[test]
fn queue_length_never_exceeds_capacity() {
    // Push capacity + 20 events; length must never exceed capacity at any point.
    let buf = make_buffer();
    let cap = 5;
    for i in 0u32..25 {
        push_event_bounded(&buf, NetworkEvent::TextMessage(i.to_string()), cap);
        assert!(buf_len(&buf) <= cap, "len exceeded capacity after push {i}");
    }
}

#[test]
fn marker_at_back_then_normal_push_after_drain() {
    // Fill queue, trigger overflow (installs marker), drain, then push normally.
    let buf = make_buffer();
    let cap = 2;
    push_event_bounded(&buf, NetworkEvent::Connected, cap); // slot 0
    push_event_bounded(&buf, NetworkEvent::TextMessage("a".into()), cap); // slot 1 (fills)
                                                                          // overflow — displaces "a", marker installed with dropped=2
    push_event_bounded(&buf, NetworkEvent::TextMessage("ov".into()), cap);
    let first_drain = drain_buffer(&buf);
    assert_eq!(first_drain.len(), 2);
    assert!(matches!(first_drain[0], NetworkEvent::Connected));
    assert!(matches!(
        first_drain[1],
        NetworkEvent::ReceiveQueueFull {
            dropped: 2,
            capacity: 2
        }
    ));

    // Queue is now empty — normal pushes must work again.
    push_event_bounded(&buf, NetworkEvent::TextMessage("after".into()), cap);
    let second_drain = drain_buffer(&buf);
    assert_eq!(second_drain.len(), 1);
    assert!(matches!(second_drain[0], NetworkEvent::TextMessage(ref s) if s == "after"));
}

#[derive(Clone)]
struct Marker;

#[test]
fn remote_entities_get_or_spawn_reuses_on_second_sight() {
    let mut world = World::new();
    let mut remotes: RemoteEntities<usize> = RemoteEntities::new();
    assert!(remotes.is_empty());

    let first = remotes.get_or_spawn(&mut world, 1, |w| w.spawn());
    assert_eq!(remotes.len(), 1);
    assert!(remotes.contains_key(&1));
    assert_eq!(remotes.get(&1), Some(first));

    // Same key → same entity; the spawn closure is not run again.
    let again = remotes.get_or_spawn(&mut world, 1, |w| w.spawn());
    assert_eq!(again, first);
    assert_eq!(remotes.len(), 1);

    // Different key → distinct entity.
    let second = remotes.get_or_spawn(&mut world, 2, |w| w.spawn());
    assert_ne!(second, first);
    assert_eq!(remotes.len(), 2);
}

#[test]
fn remote_entities_remove_and_clear_despawn() {
    let mut world = World::new();
    let mut remotes: RemoteEntities<usize> = RemoteEntities::new();
    let a = remotes.get_or_spawn(&mut world, 1, |w| {
        let e = w.spawn();
        w.add_component(e, Marker);
        e
    });
    let b = remotes.get_or_spawn(&mut world, 2, |w| {
        let e = w.spawn();
        w.add_component(e, Marker);
        e
    });
    assert!(world.get_mut::<Marker>(a).is_some());

    remotes.remove(&mut world, &1);
    assert!(remotes.get(&1).is_none());
    assert_eq!(remotes.len(), 1);
    assert!(
        world.get_mut::<Marker>(a).is_none(),
        "removed key's entity should be despawned"
    );

    remotes.clear(&mut world);
    assert!(remotes.is_empty());
    assert!(
        world.get_mut::<Marker>(b).is_none(),
        "clear should despawn every tracked entity"
    );
}

#[test]
fn snapshot_buffer_lerps_between_two_samples() {
    let mut buf: SnapshotBuffer<f32> = SnapshotBuffer::new();
    buf.push(0.0, 0.0);
    buf.push(1.0, 10.0);
    assert_eq!(buf.sample(0.5), Some(5.0));
    assert_eq!(buf.sample(0.25), Some(2.5));
    assert_eq!(buf.sample(0.0), Some(0.0));
    assert_eq!(buf.len(), 2);
}

#[test]
fn snapshot_buffer_clamps_outside_range_and_handles_empty() {
    let mut buf: SnapshotBuffer<f32> = SnapshotBuffer::new();
    buf.push(1.0, 1.0);
    buf.push(2.0, 2.0);
    assert_eq!(buf.sample(0.0), Some(1.0), "before range → first");
    assert_eq!(buf.sample(9.0), Some(2.0), "after range → last");
    assert_eq!(
        SnapshotBuffer::<f32>::new().sample(0.0),
        None,
        "empty → None"
    );
}

#[test]
fn snapshot_buffer_ignores_out_of_order_stamps() {
    let mut buf: SnapshotBuffer<f32> = SnapshotBuffer::new();
    buf.push(2.0, 2.0);
    buf.push(1.0, 9.0); // stale → ignored
    assert_eq!(buf.len(), 1);
    assert_eq!(buf.sample(5.0), Some(2.0));
}

/// Two snapshots stamped with the same frame clock: the later one is the newer position.
#[test]
fn snapshot_buffer_a_duplicate_stamp_replaces_the_value() {
    let mut buf: SnapshotBuffer<f32> = SnapshotBuffer::new();
    buf.push(1.0, 1.0);
    buf.push(1.0, 7.0);
    assert_eq!(buf.len(), 1);
    assert_eq!(buf.sample(1.0), Some(7.0));
}

#[test]
fn snapshot_buffer_ignores_a_non_finite_stamp() {
    let mut buf: SnapshotBuffer<f32> = SnapshotBuffer::new();
    buf.push(1.0, 1.0);
    buf.push(f64::NAN, 50.0);
    buf.push(f64::INFINITY, 50.0);
    buf.push(2.0, 3.0);
    assert_eq!(buf.len(), 2);
    assert_eq!(buf.sample(1.5), Some(2.0), "still a monotonic pair");
}

#[test]
fn snapshot_buffer_interpolates_vec2() {
    use glam::Vec2;
    let mut buf: SnapshotBuffer<Vec2> = SnapshotBuffer::new();
    buf.push(0.0, Vec2::new(0.0, 0.0));
    buf.push(1.0, Vec2::new(10.0, 20.0));
    assert_eq!(buf.sample(0.5), Some(Vec2::new(5.0, 10.0)));
}

#[test]
fn snapshot_buffer_trims_to_capacity() {
    let mut buf: SnapshotBuffer<f32> = SnapshotBuffer::with_capacity(3);
    for i in 0..6 {
        buf.push(i as f64, i as f32);
    }
    assert_eq!(
        buf.len(),
        3,
        "only the most recent `capacity` snapshots are kept"
    );
    // Oldest retained sample is t=3; earlier ones were dropped → clamps to 3.0.
    assert_eq!(buf.sample(0.0), Some(3.0));
    assert_eq!(buf.sample(5.0), Some(5.0));
}

#[test]
fn snapshot_buffer_capacity_floor_is_two() {
    let buf: SnapshotBuffer<f32> = SnapshotBuffer::with_capacity(0);
    assert_eq!(buf.capacity, 2, "capacity is clamped to a ≥2 floor");
}

// ── NetworkClient::is_connected ───────────────────────────────────────────
// We cannot construct a live WebSocket without a running server, so we
// verify the two cheapest invariants:
//   1. A fresh client reports false immediately (flag starts false).
//   2. After the background thread exhausts the failed connect and exits,
//      the flag is still false (it was never set to true).
//
// Both branches that *would* set the flag to true require a successful
// TCP+WebSocket handshake, which cannot happen against a non-listening port,
// so the test is deterministic once the thread exits.
#[test]
fn native_client_is_not_connected_before_handshake() {
    // Port 1 is reserved/non-routable on every platform; connect will fail immediately.
    let client = native::NetworkClient::connect("ws://127.0.0.1:1");
    // Flag starts false — readable without waiting.
    assert!(
        !client.is_connected(),
        "is_connected should be false on a freshly created client"
    );
    // Give the background thread a moment to finish the failed connect so
    // we also verify the flag stays false after the thread exits.
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(
        !client.is_connected(),
        "is_connected should remain false after a failed connection attempt"
    );
}

// ── Task 4: RemoteEntities::get_or_spawn re-spawns after external despawn ──

#[test]
fn remote_entities_respawns_dead_entity() {
    let mut world = World::new();
    let mut remotes: RemoteEntities<usize> = RemoteEntities::new();

    // Spawn for key 1 normally.
    let original = remotes.get_or_spawn(&mut world, 1, |w| w.spawn());
    assert!(
        world.is_alive(original),
        "entity should be alive after spawn"
    );

    // Externally despawn the entity (simulating a scene reset that cleared entities).
    world.despawn(original);
    assert!(
        !world.is_alive(original),
        "entity should be dead after despawn"
    );

    // get_or_spawn should detect the stale entry and re-spawn.
    let replacement = remotes.get_or_spawn(&mut world, 1, |w| w.spawn());
    assert_ne!(
        replacement, original,
        "re-spawn must produce a different entity"
    );
    assert!(
        world.is_alive(replacement),
        "replacement entity must be alive"
    );
    assert_eq!(
        remotes.len(),
        1,
        "map still holds exactly one entry for key 1"
    );
}

// ── Task 3: NetworkSystem warns once when Events<NetworkEvent> is absent ───

#[test]
fn network_system_default_initialises_warn_flag_false() {
    let sys = NetworkSystem::default();
    assert!(!sys.warned_missing_events, "warn flag must start false");
}

// ── Task 1: disconnect() sets close_requested flag ────────────────────────

#[test]
fn disconnect_sets_close_flag() {
    use std::sync::atomic::Ordering;
    // Connect to a guaranteed-to-fail address; the thread exits on connect error
    // before setting `connected`, but the close_requested flag is on the struct side.
    let client = native::NetworkClient::connect("ws://127.0.0.1:1");
    assert!(
        !client.close_requested.load(Ordering::Acquire),
        "close_requested starts false"
    );
    client.disconnect();
    assert!(
        client.close_requested.load(Ordering::Acquire),
        "close_requested must be true after disconnect()"
    );
}

// ── Task 5: NetworkConfig carries max_buffered_bytes, defaults to None ────

#[test]
fn network_config_max_buffered_bytes_defaults_to_none() {
    let cfg = NetworkConfig::default();
    assert_eq!(
        cfg.max_buffered_bytes, None,
        "max_buffered_bytes should default to None"
    );
}

// ── Socket-level tests against a real local listener ─────────────────────────────────────────
//
// Each waits on a wall-clock bound rather than a frame count: the client thread runs on its own
// schedule. The bounds are generous; a pass takes milliseconds.

/// Drains `client` until `done` returns true for the accumulated events or `bound` elapses.
fn poll_until(
    client: &mut native::NetworkClient,
    bound: std::time::Duration,
    mut done: impl FnMut(&[NetworkEvent]) -> bool,
) -> Vec<NetworkEvent> {
    let start = std::time::Instant::now();
    let mut seen = Vec::new();
    while start.elapsed() < bound {
        seen.extend(client.poll());
        if done(&seen) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    seen
}

/// A server that accepts TCP and never answers the upgrade must not hold the client forever.
/// Before the fix `tungstenite::connect` blocked with no timeout: no event ever arrived.
#[test]
fn a_silent_server_times_the_connect_out() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // Accept and hold the stream open without ever writing a byte.
    let holder = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(3));
        drop(stream);
    });
    let cfg = NetworkConfig {
        connect_timeout: std::time::Duration::from_millis(200),
        ..Default::default()
    };
    let mut client = native::NetworkClient::connect_with_config(&format!("ws://{addr}"), cfg);
    let started = std::time::Instant::now();
    let seen = poll_until(&mut client, std::time::Duration::from_secs(2), |e| {
        e.iter().any(|e| matches!(e, NetworkEvent::Error(_)))
    });
    assert!(
        seen.iter().any(|e| matches!(e, NetworkEvent::Error(_))),
        "no Error within 2 s of a 200 ms connect timeout: {seen:?}"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert!(!client.is_connected());
    holder.join().unwrap();
}

/// A peer that drips the handshake response one byte at a time must not outlast the deadline.
/// A timeout set once bounds each read, not the handshake: every byte would re-arm it.
#[test]
fn a_dripping_handshake_still_times_out() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0u8; 1024];
        let _ = stream.read(&mut request);
        // A valid-looking status line, one byte per 50 ms, never finishing the headers.
        for byte in b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nX-Drip: " {
            if stream.write_all(&[*byte]).is_err() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    });
    let cfg = NetworkConfig {
        connect_timeout: std::time::Duration::from_millis(300),
        ..Default::default()
    };
    let mut client = native::NetworkClient::connect_with_config(&format!("ws://{addr}"), cfg);
    let started = std::time::Instant::now();
    let seen = poll_until(&mut client, std::time::Duration::from_secs(2), |e| {
        e.iter().any(|e| matches!(e, NetworkEvent::Error(_)))
    });
    let took = started.elapsed();
    assert!(
        seen.iter().any(|e| matches!(e, NetworkEvent::Error(_))),
        "the drip outlasted a 300 ms deadline by 2 s: {seen:?}"
    );
    assert!(
        took < std::time::Duration::from_secs(1),
        "the deadline held only per read: {took:?}"
    );
    server.join().unwrap();
}

/// The peer resets the connection while the client thread is inside `send`: the read path never
/// runs, so only the send path can report it. It used to return with no event at all.
///
/// Deterministic by construction, with no sleep to race: the server completes the handshake,
/// then blocks until the first byte of the client's frame arrives (`peek`, which reads nothing).
/// From that moment the client is inside `send` writing 32 MiB — far more than the loopback
/// buffers hold, and the server never reads — so it is still blocked there when the server drops
/// the socket. Closing a socket with unread data makes the kernel send RST, so the blocked write
/// fails; the read path cannot run first because the thread is inside the write.
#[test]
fn a_send_failure_reports_disconnected() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let ws = tungstenite::accept(stream).unwrap();
        // Bounded, so a regression that never sends fails the test instead of hanging `join`.
        ws.get_ref()
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut first = [0u8; 1];
        let peeked = ws.get_ref().peek(&mut first).unwrap_or(0);
        drop(ws);
        peeked
    });
    let payload = vec![0u8; 32 * 1024 * 1024];
    let mut client = native::NetworkClient::connect(&format!("ws://{addr}"));
    client.send_bytes(&payload);
    let seen = poll_until(&mut client, std::time::Duration::from_secs(5), |e| {
        e.iter()
            .any(|e| matches!(e, NetworkEvent::Disconnected { .. }))
    });
    assert_eq!(
        server.join().unwrap(),
        1,
        "the server never saw the frame start — the send never began"
    );
    let error = seen.iter().find_map(|e| match e {
        NetworkEvent::Error(m) => Some(m.clone()),
        _ => None,
    });
    assert!(
        seen.iter()
            .any(|e| matches!(e, NetworkEvent::Disconnected { .. })),
        "a failed send must deliver Disconnected: {seen:?}"
    );
    assert!(
        error
            .as_deref()
            .is_some_and(|m| m.starts_with("send failed")),
        "the failure must come from the send path, not the read path: {error:?}"
    );
    assert!(!client.is_connected());
}

/// An oversized message is refused from its frame header, before the payload exists.
///
/// The server sends **only** a header declaring 8 MiB — under tungstenite's default 16 MiB frame
/// cap, so the old after-the-fact `data.len()` check would wait for a payload that never comes
/// and report nothing. The fix reports `MessageTooLarge` with the declared size and closes.
#[test]
fn an_oversized_message_is_refused_from_its_header() {
    use std::io::Write;
    const DECLARED: u64 = 8 * 1024 * 1024;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        // FIN + binary opcode, unmasked, 64-bit extended length — and no payload.
        let mut header = vec![0x82, 127];
        header.extend_from_slice(&DECLARED.to_be_bytes());
        ws.get_mut().write_all(&header).unwrap();
        ws.get_mut().flush().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
    });
    let cfg = NetworkConfig {
        max_message_bytes: 1024,
        ..Default::default()
    };
    let mut client = native::NetworkClient::connect_with_config(&format!("ws://{addr}"), cfg);
    let seen = poll_until(&mut client, std::time::Duration::from_secs(2), |e| {
        e.iter()
            .any(|e| matches!(e, NetworkEvent::Disconnected { .. }))
    });
    assert!(
        seen.iter().any(|e| matches!(
            e,
            NetworkEvent::MessageTooLarge { len, limit: 1024 } if *len == DECLARED as usize
        )),
        "the declared 8 MiB must be refused from the header: {seen:?}"
    );
    assert!(
        seen.iter()
            .any(|e| matches!(e, NetworkEvent::Disconnected { .. })),
        "the connection cannot resync after a refused frame, so it must end: {seen:?}"
    );
    server.join().unwrap();
}

/// A message at exactly the limit still arrives — the cap is `>`, as the old check was.
#[test]
fn a_message_at_the_limit_is_delivered() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        ws.send(tungstenite::Message::Binary(vec![7u8; 1024].into()))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_secs(1));
    });
    let cfg = NetworkConfig {
        max_message_bytes: 1024,
        ..Default::default()
    };
    let mut client = native::NetworkClient::connect_with_config(&format!("ws://{addr}"), cfg);
    let seen = poll_until(&mut client, std::time::Duration::from_secs(2), |e| {
        e.iter()
            .any(|e| matches!(e, NetworkEvent::BinaryMessage(_)))
    });
    assert!(
        seen.iter()
            .any(|e| matches!(e, NetworkEvent::BinaryMessage(b) if b.len() == 1024)),
        "{seen:?}"
    );
    server.join().unwrap();
}
