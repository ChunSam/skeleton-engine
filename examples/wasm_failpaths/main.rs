//! `wasm_failpaths` — a page that takes two failure paths **on purpose**, and reports what happened.
//!
//! # Why this is not a game, and why it lives here anyway
//!
//! Every other browser smoke drives a path that is supposed to succeed, and passes when nothing
//! goes wrong. That leaves a blind spot the engine has been bitten by twice: a *failure* handler
//! can be completely broken while every green check stays green, because nothing ever fails on
//! purpose. Both bugs below were fixed in v0.150.1 / v0.150.2 and shipped **compile-verified
//! only** — no automated check could reach either.
//!
//! ⚠️ **This is deliberately `main.rs`, not `wasm_failpaths.rs`.** `scripts/selftests.sh` defines a
//! *game* as `examples/<name>/<name>.rs` and requires every game to carry a `<NAME>_SELFTEST`. This
//! is a browser harness, not a game: it has no play, and its two defects live entirely in
//! `#[cfg(target_arch = "wasm32")]` code, so a native selftest could only ever print a skip — and
//! "a skip is not a pass" is the rule that layout exists to enforce. Cargo auto-discovers
//! `examples/*/main.rs`, and an explicit `[[example]]` block in `Cargo.toml` puts it in front of
//! `scripts/build_wasm_examples.sh`. It **is** gated — by `scripts/wasm_failpaths_web_smoke.sh` in the
//! `wasm-smokes` CI job, which is a stronger gate than a native selftest could be here.
//!
//! # The three paths
//!
//! | # | What it does on purpose | What used to happen |
//! |---|---|---|
//! | 1 | `load_image_async` on a URL that 404s | The failure set `AssetLoadState::Failed` but never called `record_failure`, so `asset_failures()` stayed **empty** and `set_strict_assets` never fired. Both are documented as the way to refuse to start on a missing asset; both were native-only in practice. On the web a 404 painted magenta and said nothing either could act on. |
//! | 2 | `send_text` **immediately after `connect`**, while the socket is still `CONNECTING` | The web client handed it to a `CONNECTING` socket, which **throws** — the message was silently gone. Native queues it in a `sync_channel` and delivers it on open, so the same game lost its join packet on the web and nowhere else. |
//! | 3 | Ask the echo server for a 1 MiB text message, then (on a second connection) a 1 MiB binary one, against a 4 KiB `max_message_bytes` | Both were copied whole into linear memory **before** the size check, with no browser-side cap — one huge message could abort the page. The connection also carried on, while native could not. Now: `MessageTooLarge` with the full size, then `Disconnected`; and a `try_send_text` on the closed socket returns `false` instead of claiming success for a message the browser discards. |
//!
//! Check 2 is why the echo server exists: send before open, and the message must come back.
//! ⚠️ `netplay_game` also sends before open (its `ClientMsg::Join`), but the server ignores that
//! message's *content*, so its arrival is unobservable — which is exactly how this bug survived.
//! A sentinel that must be echoed is the only way to see it.
//!
//! # Running it
//!
//! ```text
//! cargo run --example wasm_failpaths_echo_server        # terminal 1
//! examples/wasm_failpaths/web/build.sh                  # terminal 2
//! python3 -m http.server 8092 --directory examples/wasm_failpaths/web
//! # then open http://localhost:8092
//! ```
//!
//! or just `scripts/wasm_failpaths_web_smoke.sh`, which does all of it headlessly.

// Only `web_check_failpaths` uses this; gated so a native build does not compile a module it
// cannot reach.
#[cfg(target_arch = "wasm32")]
#[path = "../shared/web_check.rs"]
mod web_check;

/// The URL check 1 asks for. It **must not exist** — that is the whole point — and the `404-`
/// prefix is a hint to anyone who finds it in a server log wondering what broke.
#[cfg(target_arch = "wasm32")]
const MISSING_ASSET: &str = "assets/404-this-asset-does-not-exist.png";

/// The payload check 2 sends before the socket opens and expects to see echoed back.
#[cfg(target_arch = "wasm32")]
const PREOPEN_SENTINEL: &str = "PREOPEN-SENTINEL";

/// Check 3's requests, and the size the echo server answers them with. Kept in sync with
/// `echo_server.rs` by hand, like the address.
#[cfg(target_arch = "wasm32")]
const BIG_TEXT_REQUEST: &str = "SEND-BIG-TEXT";
#[cfg(target_arch = "wasm32")]
const BIG_BINARY_REQUEST: &str = "SEND-BIG-BINARY";
#[cfg(target_arch = "wasm32")]
const BIG_BYTES: usize = 1024 * 1024;

/// The page's `max_message_bytes` — tiny, so the 1 MiB answers are 256× over it, and still large
/// enough for the sentinel.
#[cfg(target_arch = "wasm32")]
const PAGE_MESSAGE_LIMIT: usize = 4096;

/// Where the echo server listens. Kept in sync with `echo_server.rs` by hand — a wasm build has no
/// environment to read, so the page can only ever dial a compiled-in address, and hardcoding one
/// string in two files beats inventing a config channel for a smoke. `9007` is clear of
/// `netplay_server`'s `9006` so both can run at once.
#[cfg(target_arch = "wasm32")]
const ECHO_URL: &str = "ws://127.0.0.1:9007";

/// Generous: a cold wasm start, plus a fetch, plus a WebSocket handshake, on a software renderer,
/// on a loaded CI runner. The cost of being generous is paid only when something is already broken.
#[cfg(target_arch = "wasm32")]
const DEADLINE_SECS: f32 = 25.0;

/// Runs every deliberate failure and publishes the verdict to `document.title`, where
/// `scripts/wasm_failpaths_web_smoke.sh` reads it over Chrome's DevTools endpoint.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn web_check_failpaths() {
    use engine::{App, NetworkClient, NetworkConfig, NetworkEvent, NetworkSystem, WindowConfig};
    use web_check::{Step, WebCheck};

    let mut app = App::new();
    app.world.insert_resource(WindowConfig {
        title: "wasm_failpaths".to_string(),
        width: 800,
        height: 600,
        ..Default::default()
    });
    app.register_event::<NetworkEvent>();

    // ── Failure 1 ────────────────────────────────────────────────────────────────────────────
    // Ask for something that is not there. The handle is deliberately dropped: the engine records
    // the failure *globally*, and reading it back through the public `asset_failures()` is
    // precisely the hook under test — not the handle's own load state, which was never the broken
    // half.
    let _ = app.load_image_async(MISSING_ASSET);

    // ── Failure 2 ────────────────────────────────────────────────────────────────────────────
    // Connect, then send IMMEDIATELY. `connect` returns with the socket still `CONNECTING` — a
    // browser cannot complete a handshake without yielding to the event loop, and this is the same
    // synchronous block — so this send is *guaranteed* to take the pre-open path. That is the
    // whole point: it is the branch nothing else in the tree deliberately takes.
    let config = NetworkConfig {
        max_message_bytes: PAGE_MESSAGE_LIMIT,
        ..Default::default()
    };
    let client = NetworkClient::connect_with_config(ECHO_URL, config);
    client.send_text(PREOPEN_SENTINEL);
    app.world.insert_resource(client);

    app.add_system(NetworkSystem::new());

    let mut asset_reported = false;
    let mut preopen_echoed = false;
    // Check 3, one connection per message kind (a refused message ends its connection).
    let mut big_text_requested = false;
    let mut text_refused = false;
    let mut closed_send_refused = false;
    let mut second_client = false;
    let mut big_binary_requested = false;
    let mut binary_refused = false;
    let mut binary_closed = false;

    app.add_system(WebCheck::new(
        "FAILPATH_CHECK",
        DEADLINE_SECS,
        move |world, _t| {
            // `record_failure` runs inside the fetch future rather than the frame poll, so this
            // becomes true on its own once the browser resolves the request.
            if !asset_reported {
                asset_reported = engine::asset_path::asset_failures()
                    .iter()
                    .any(|f| f.path.contains("404-this-asset-does-not-exist"));
            }

            // The bus is drained every frame, so each event is visible for exactly one frame —
            // latch what it shows rather than reading the current frame only.
            let events: Vec<NetworkEvent> = world
                .resource::<engine::Events<NetworkEvent>>()
                .map(|bus| bus.read().to_vec())
                .unwrap_or_default();
            let refused = |events: &[NetworkEvent]| {
                events.iter().any(|e| {
                    matches!(e, NetworkEvent::MessageTooLarge { len, limit }
                        if *len == BIG_BYTES && *limit == PAGE_MESSAGE_LIMIT)
                })
            };
            let closed = |events: &[NetworkEvent]| {
                events
                    .iter()
                    .any(|e| matches!(e, NetworkEvent::Disconnected { .. }))
            };

            if !preopen_echoed {
                preopen_echoed = events.iter().any(
                    |event| matches!(event, NetworkEvent::TextMessage(t) if t == PREOPEN_SENTINEL),
                );
            }

            // ── Failure 3a: oversized text on the first connection ───────────────────────
            if preopen_echoed && !big_text_requested {
                if let Some(client) = world.resource::<NetworkClient>() {
                    client.send_text(BIG_TEXT_REQUEST);
                    big_text_requested = true;
                }
            }
            if big_text_requested && !second_client {
                text_refused |= refused(&events);
                if text_refused && closed(&events) {
                    // The socket is CLOSED now; a send must say it went nowhere.
                    closed_send_refused = world
                        .resource::<NetworkClient>()
                        .is_some_and(|c| !c.try_send_text("after-close"));
                    // ── Failure 3b: oversized binary on a fresh connection ───────────────
                    world.insert_resource(NetworkClient::connect_with_config(ECHO_URL, config));
                    second_client = true;
                }
            } else if second_client {
                if !big_binary_requested
                    && events.iter().any(|e| matches!(e, NetworkEvent::Connected))
                {
                    if let Some(client) = world.resource::<NetworkClient>() {
                        client.send_text(BIG_BINARY_REQUEST);
                        big_binary_requested = true;
                    }
                }
                if big_binary_requested {
                    binary_refused |= refused(&events);
                    binary_closed |= binary_refused && closed(&events);
                }
            }

            if asset_reported
                && preopen_echoed
                && text_refused
                && closed_send_refused
                && binary_refused
                && binary_closed
            {
                return Step::pass(
                    "a 404 reached asset_failures(), a send issued before the socket opened \
                     came back from the echo server, and 1 MiB text and binary messages were \
                     refused against a 4 KiB limit with the socket closed after each",
                );
            }
            // Report both halves every frame so a timeout names WHICH failure handler is broken.
            // Without this both sabotages produce the same 'no verdict' message, and a matrix
            // where every row fails identically has verified the deadline, not the assertions.
            Step::Waiting(format!(
                "asset_failures saw the 404: {asset_reported} · the pre-open send came back: \
                 {preopen_echoed} · big text refused: {text_refused} · send on the closed \
                 socket refused: {closed_send_refused} · big binary refused: {binary_refused} · its socket closed: {binary_closed}"
            ))
        },
    ));

    app.run();
}

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    // Not a silent no-op: someone runs this natively sooner or later and deserves to know why
    // nothing happened.
    println!(
        "wasm_failpaths is a BROWSER check — both defects it exercises live in \
         #[cfg(target_arch = \"wasm32\")] code, so there is nothing to reproduce natively.\n\
         \n\
         Run it with:\n  \
           scripts/wasm_failpaths_web_smoke.sh\n\
         \n\
         or by hand:\n  \
           cargo run --example wasm_failpaths_echo_server\n  \
           examples/wasm_failpaths/web/build.sh\n  \
           python3 -m http.server 8092 --directory examples/wasm_failpaths/web"
    );
}
