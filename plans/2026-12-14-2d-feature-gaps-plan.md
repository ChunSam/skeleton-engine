# 2D feature gaps — eight candidates against the five games

> Status: **implemented and reviewed 2026-12-16; local verification passed**.
> [Results and limits](2026-12-16-2d-feature-gaps-results.md) supersede the original proposal
> below, which was read against `09284a6`. The board gate remains paused.

## Execution plan — 2026-12-16

Planning and subsequent implementation authorized on 2026-12-16. This section turns the
eight candidates below into delivery milestones. The detailed rows remain the technical
scope and acceptance criteria. Proposed signatures are design sketches, not frozen contracts.
Targeted source checks at `1d4842d` reconfirmed native-only Rapier/gilrs dependencies and
physics exports, existing tile line of sight, and netplay's existing input accumulator.
The earlier build/browser claims below were not rerun for this planning update.

**Goal.** Make the existing five games usable across their intended platforms, preserve
player controls across restarts, then shorten the path from authored assets to playable games.
Extend the existing examples; each delivered feature needs observable gameplay evidence.

| Milestone | Deliverable and order | Exit condition | Initial budget |
|---|---|---|---|
| M1 — platform and controls | #1 platformer browser physics → #2 survivor browser pad → #3 RPG rebinding and persistence | Browser jump/land and switch passage work; pad hold/release/disconnect work; a changed RPG binding survives a fresh app/page load and reset restores defaults | 6–9 work sessions |
| M2 — authored content | #4 one Tiled puzzle board → #5 named Aseprite platformer clips | A real editor export loads, the puzzle route/edit/undo works, and imported animation reaches jump/fall/land with correct UVs and timing | 4–5 work sessions |
| M3 — demonstrated gaps | Probe #6 swept hits, then #7 fixed ticks; probe #8 haptics only with suitable hardware | Each probe either reproduces a gameplay need and earns implementation, or records a concrete reason to defer | Estimate after each probe |

M1 and M2 total **10–14 work sessions**, an initial scope estimate rather than a delivery-date
promise. Re-estimate after each first-session probe. M3 is excluded from that total; eight
candidates do not imply eight features must ship. #2 can proceed if #1 is blocked. #3's native
path can proceed independently, but browser pad acceptance waits for #2. #5 shares #4's parser
decision; if #4 stops at offline conversion, #5 must justify its parser separately.

### Work packet for each candidate

1. **Probe.** Reproduce the limitation through its named game or real exported asset. Record
   the baseline, command, observed result and cheapest alternative. Stop if the current engine
   already meets the need. The detailed row below specifies what would invalidate the proposal.
2. **Small playable slice.** Implement only the accepted subset and connect it to normal game
   controls. Preserve native behavior, explicit system ordering, scene/session resource lifetime
   and reusable frame scratch storage. Keep errors visible in the example.
3. **Evidence.** Extend the existing selftest and relevant browser smoke. Deliberately break
   the changed path and confirm its assertion fails, then restore and rerun. Run `verify.sh`
   for source changes; collect device/windowed evidence separately as specified below.
4. **Reviewable delivery.** Update exports, module map, controls/help and backlog status.
   Record tested platforms, skipped checks and remaining restrictions. A work packet is roughly
   one review unit; do not stage, commit, push or open a PR as part of planning alone.

### Proposed choices and decision points

- **Physics:** probe the locked Rapier version first. Measure clean build time, compressed
  bundle size and actual browser startup/stepping before choosing default versus opt-in wasm
  physics. No size/performance budget has been agreed; present measured deltas for that choice.
- **Input:** probe the locked gilrs web backend first, retain the macOS backend, and share slot
  and dead-zone policy. Start rebinding with keys/buttons and stored overrides so new defaults
  can survive upgrades; settle stable action IDs, conflicts and migration before fixing the schema.
- **Assets:** use finite orthogonal Tiled JSON and Aseprite array JSON as the first supported
  subsets. Reject unsupported input explicitly. Obtain real exports before deciding whether a
  runtime parser is warranted; a shared `serde_json` addition remains a dependency decision.
- **Conditional features:** #6 needs a reproduced missed hit; #7 needs evidence that the existing
  accumulator/Timer is insufficient, and two interleaved systems before a scheduler; #8 needs a
  verified Windows/Linux device and user-authorized pulse. Otherwise leave the row deferred.

The subsequent implementation-and-merge request authorizes the planned dependency target moves,
shared parser dependency, additive API and v0.173.0 release. Independent review units are retained
within one integrated branch/PR. No public API removal or large unrelated refactor is included.
Unavailable hardware blocks a hardware-support claim, not independent work on another candidate.

**CI and merge status:** [PR #605](https://github.com/ChunSam/skeleton-engine/pull/605). See the results document for per-candidate
outcomes, independent review fixes, and deferred hardware/measurement evidence.

## Phasing, in recommended order

Numbers keep the original filing. Sessions include the game, a failing control and the prose sweep.
Spend the first session on the cheapest disproof, the middle on the smallest playable slice and
the last on the evidence the gate misses. Re-estimate after the first session.

| Phase | # | Game / change | Sessions | Why here / depends on |
|---|---|---|---|---|
| A | 1 | Platformer physics on wasm | 2–3 | One whole game excluded. Establish what the existing dependency actually costs |
| A | 2 | Survivor browser pad | 2–3 | Independent of 1. Establish the device path before promising configurable controls |
| A | 3 | RPG controls across restarts | 2–3 | Native can start alone. Browser button acceptance uses 2 |
| B | 4 | Puzzle board from Tiled JSON | 2–3 | One real level settles the JSON dependency and the boundary between map and game |
| B | 5 | Platformer clips from Aseprite JSON | 2 | Reuse 4's dependency decision. Native independent of 1, repeat its smoke if landed |
| B | 6 | Survivor swept hit | 1–2 | Re-price after 1. Tile sight already exists. Require a missed hit in the grid game |
| C | 7 | Netplay fixed input ticks | 1 to decide, 2–4 if pursued | Existing accumulator and timer lower the priority. No dependency on physics |
| C | 8 | Survivor damage pulse | 1 to probe, 1–2 more if supported | Needs hardware and a usable output backend. Reuse 2's controls |

## What was measured

- `CARGO_TARGET_DIR=/tmp/gapplan-target cargo check --locked --offline` passed natively.
  Add `--target wasm32-unknown-unknown --example platformer_game` and it exits **101**.
  All six diagnostics point at the missing physics exports or missing `rapier2d` at
  `examples/platformer_game/platformer_game.rs:54,63–64,238,816,1233`. That establishes the
  current failure. It cannot tell us what the next compiler error will be.
- The 17 s dev build of a separate crate with a pipeline step and gilrs was measured earlier on
  2026-12-14, in the session that filed the candidates, and **not repeated** for this plan. Compiling a call does not execute it. No altered dependency graph, linked web
  game, browser, controller, import fixture, performance delta or protection state was tested
  for this plan. No external project was built. `./scripts/verify.sh` skipped for prose only.
- Paths below are repo-relative. Game names stand for `examples/<name>/<name>.rs`. Map rows
  are in `docs/MODULE_MAP.md`, terms in `docs/ENGINE_TERMS_FOR_BEGINNERS.md`. Line references
  are for the read above. Re-grep at the start of each PR.

## Per-PR bar

1. Reproduce on the game first. Use its setup, real systems in labeled order and, where possible,
   `App::step_headless` with `InputScript`. Extend the existing native selftest with a distinct
   nonzero exit code. No pad skip. Keep wall-clock work off the capture clock. Break the path
   deliberately, see the intended assertion fail, restore and rerun. Unit tests live beside the code.
2. **Every implementation row runs `./scripts/verify.sh`** (check its own exit status).
   `scripts/verify.sh:18–56` includes wasm build, lint and example builds, native tests, docs and
   `selftests.sh`. It never opens Chrome, guarantees a GPU, plays a windowed game or tests a pad.
   Record release link, required-GPU render, package and OS-specific evidence separately where relevant.
3. For each new `scripts/*_web_smoke.sh`, add an **explicit step** to the existing `wasm-smokes`
   job in `.github/workflows/ci.yml:256,318–330` with its own HTTP/debug ports. Use the game's
   `web/build.sh`, matching wasm-bindgen CLI, a real `#[wasm_bindgen]` export and the shipped
   loop. Poll DevTools `/json` for a page-written `TAG: PASS — values` or `TAG: FAIL — reason`
   title. Fail on timeout with the last observation. Neither console output nor canvas pixels
   are the verdict. No new context for a step. If a separate job becomes necessary, **land the
   job on main first**, then add its required context additively. Compare job display names in
   `git show origin/main:.github/workflows/ci.yml` against
   `gh api repos/ChunSam/skeleton-engine/branches/main/protection --jq '.required_status_checks.contexts'`
   both ways (`docs/NEXT_WORK.md:34–58`). Never replace the protection object.
4. Each shipped engine feature below is **MINOR** pre-1.0. With confirmation update `Cargo.toml`,
   `Cargo.lock` and `docs/CHANGELOG.md` together. No bump for this plan or a stopped probe.
   The export lists below mean `src/lib.rs` via the owning module. Sweep live docs, rustdoc,
   script headers and game help by concept, repeat the grep and recount changed totals in
   `README.md`, `CLAUDE.md`, VISION, NEXT_WORK and VERIFICATION. Preserve dated evidence.
   Follow `.agents/skills/{example-selftest,browser-smoke,prose-sweep}/SKILL.md`.

## 1. Let the platformer stand on something in a browser

**Partly right.** `Cargo.toml:129–133` and `src/lib.rs:45–46,180–186` exclude the dependency,
module and exports. The declaration lives in **the game** at line 40. The script reads it and
fails a stale exemption (`scripts/build_wasm_examples.sh:71–92`). NEXT_WORK:128 says “no wasm
backend”. VERIFICATION:402–409 attributes the exclusion to Rapier without that exact wording.
Neither proves an upstream limitation. Cached `rapier2d-0.22.0/Cargo.toml:131–163` defaults to
`dim2,f32`, with `parallel` separate. `rg 'rayon|thread|std::fs|notify|dirs|wasm32' src/physics`
found nothing. That says nothing about transitive code.

**First session.** After target-scope approval, expose unchanged Rapier on wasm and build
`cargo build --target wasm32-unknown-unknown --example platformer_game` before doing page work.
Measure clean build time and stripped/compressed release bytes for the same survivor bundle before
and after, then time actual platformer startup and stepping. A trap in the first step blocks the
port. A material cost to games without physics reopens the default decision.

**Cut.** Lift both lib gates together, including handles, events, controllers, queries and tile
helpers. Same signatures, e.g. `PhysicsWorld::step(&mut self, dt: f32)` and
`sync_tilemap_entity_colliders(&mut World, Entity) -> bool`. Align timestep persistence
(`src/app.rs:342–343,1131–1152`) and `App::sync_tilemap_colliders(&mut self, Entity) -> bool`
including the Entity import in `src/app/editor/loading.rs:2–19`. Keep editor history, shortcuts
and docked load native (`src/app/editor.rs:13–33`). Exercise `src/physics/character.rs:21`,
`world/character_movement.rs:84` and `world/tile_collider.rs:234,310,381` through the same system.
`SolidTiles::NonZero` and `TilemapColliders` come with physics. One-way planks are separate bodies
(game:961–968). `src/fov.rs:236` needs no Rapier. Neither do grid `ZoneEvent`s or their effects.
Leave the file-loader gates in `src/trigger_zone.rs:459–505` and `src/zone_effect.rs:107–153`.

**Acceptance · MINOR.** Remove the game's marker when it builds. Split native generation/selftest
from `run_platformer_game()`, add `examples/platformer_game/web/`, serve both PNG paths or
embed them, reuse `build_app` (931–946). Keep `PLATFORMER_SELFTEST`. In
`scripts/platformer_physics_web_smoke.sh` script settle → jump → land, then repeat check 4's
blocked door → switch → passage through `open_door` (game:797–820). Assert controller edges,
body displacement and collider count change after
real ticks. A true sync return alone proves too little. Disable sync to fail the last check.
Run verify plus Chrome and windowed play for art, input and one-way drops. Update map rows
64–67, terms:180, README WASM, both passages above, editor comments and script header.
Expect 6/8 only after rerunning the derived list with the two TCP servers still excluded.

## 2. Feed the existing gamepad resource on wasm

**Confirmed here.** NEXT_WORK:1472 closed the documentation gap. `src/input/gamepad.rs:214–222`
still describes an inert resource. `Cargo.toml:133`, `src/app.rs:181–223` and
`src/app/window.rs:539–554,961` gate gilrs and polling. macOS polls `gamepad_macos.rs` through
GameController. Cached `gilrs-core-0.6.8/src/platform/wasm/gamepad.rs:49–105` actually calls
`get_gamepads()`. The engine never reaches it.

**First session.** Try the locked gilrs 0.11.2 path in survivor after approval. Inject a sparse
standard pad snapshot before init, hold across polls, release and disconnect. Check JS conversion,
axis polarity, mapping, denial and stale held state before committing to that backend. If the
adapter loses edges or traps, price a direct web-sys snapshot adapter against fixing it. A bad
stub is inconclusive. Inspect what the binding expects and verify on hardware.

**Cut.** Adjust Cargo target and `src/input/{mod,gamepad}.rs`, App init and window polling above.
Prefer one backend on web. Preserve macOS and native startup seeding. For a direct adapter add
`src/input/gamepad_web.rs`, private `poll(&mut GamepadState)`, share slot reconciliation,
`apply_pad_snapshot` and filtering (gamepad:280–458). Keep four stable slots across holes, release
on loss, clear on access failure, accumulate edges until `src/app/schedule.rs:572` flushes.
Avoid a second dead zone. Existing `GamepadState::primary() -> Option<usize>`, `axis` and
`just_pressed` suffice. No new root exports.

**Acceptance · MINOR.** In `survivor_game` PlayerSystem (429–462) move with the stick and toggle
the debug overlay with South alongside keyboard controls. Add `scripts/survivor_pad_web_smoke.sh`
and a test page under its web directory. Advance the stub on observed game frames. Require
dead-zone rest, movement, exactly one toggle through a hold, another after release/repress,
neutral on unplug and keyboard fallback. Suppress polling to turn it red. Verify plus Chrome
proves JS → backend → game with synthetic data. Record a real browser, OS, device, activation,
reconnect and macOS native regression run separately. Update map:63, terms:171, README controls,
gamepad rustdoc and the no-gamepad coverage claims in CLAUDE and VISION.

## 3. Keep an RPG binding after closing the game

**Confirmed, with pieces in place.** `src/input/map.rs:103–163,202–278` has additive keys,
buttons and axes. `unbind` drops all three. No serde or capture API. `src/input/state.rs:11–13,62`
keeps unordered edges. `src/input_script.rs:282–284,341,460` already names a subset of winit keys.
`src/ui/system/state.rs:133–154` consumes pad navigation too. RPG:910–930 hardcodes interact.

**First session.** Round-trip the game's defaults through `key_names` / `key_from_name` and a
temporary settings slot. Try opening capture with the same button used for UI activation. If only
a changed binding needs storage, persist overrides and retain new game defaults on upgrade.

**Cut.** In `src/input/{map,state,gamepad,mod}.rs` and `src/input_script.rs` share a reversible
key table. Export `Binding` (key, button, signed axis + threshold), serde `BindingProfile<A>`,
`BindingError`, `BindingCapture`. Sketch `InputMap<A>::profile(&self) -> Result<BindingProfile<A>,
BindingError>`, `apply_profile(&mut self, &BindingProfile<A>) -> Result<(), BindingError>`,
`BindingCapture::poll(&mut self, &InputState, &GamepadState) -> Option<Binding>`. Bound serde
only at storage. Use stable action IDs, reject unknown keys and invalid thresholds atomically.
Capture fresh keys/buttons after opener release, retry simultaneous edges, reserve cancel and
preserve axes on key replacement. No axis learning yet.

**Acceptance · MINOR.** RPG settings via existing Button, Label and focus handling. Suspend game
actions during capture, reject conflicts, offer reset. Keep bindings persistent across scenes.
Use `src/save.rs:669,721` versioned save/migration in a separate slot, surface failures without
overwriting it. `RPG_QUEST_SELFTEST` scripts rebind, cancel, fresh app reload, old key inert,
new key opens dialogue, reset restores defaults. Use an isolated path. Bypass reload to fail it.
Verify plus extend `scripts/rpg_save_web_smoke.sh` with a separate page reload and the same
resolver. Play through focus and pad capture manually. Map:61,84,97,107, terms:170, README
controls and RPG help need the supported key set and storage policy.

## 4. One authored puzzle board

**Confirmed for the named formats.** `rg -i 'aseprite|texturepacker|\.tmx|tiled json|ldtk|serde_json'
src examples Cargo.toml Cargo.lock` finds no loader or JSON crate. `src/tilemap/mod.rs:64,117–148`
already accepts rows (zero empty, positive value minus one selects the atlas cell).
`puzzle_grid_game:61–62,75–110,166,636–645` builds a logical wall/floor board and autotiles it.
VISION excludes a primary visual editor. Tiled JSON's finite integer layer fits these rows and
shares a parser with 5. LDtk's project and level model buys little for this board.

**First session.** Get a real export for an asymmetric board with a known route. Check whether
one embedded tileset and a plain integer array suffice. If normal authoring requires external
tilesets or chunks, reconsider a maintained parser before writing a partial resolver. Compare
dependency tree, wasm build and byte-input support. If only one static board is wanted, price
offline conversion to existing rows and stop before adding a runtime API.

**Cut.** With approval use serde derives plus `serde_json` in new `src/tilemap/tiled.rs` and
wire `src/tilemap/mod.rs`. Export `TiledMapError` and `TiledLayer` with
`TiledLayer::from_json(bytes: &[u8], name: &str) -> Result<Self, TiledMapError>` and
`into_tilemap(self, atlas: TilemapAtlas, origin: Vec2) -> Result<Tilemap, TiledMapError>`.
Expose row access for game rules. Bound bytes and checked dimensions before allocating rows.
Require finite orthogonal square cells, one unshifted named layer, exact length, compatible atlas.
Keep zero, check and subtract firstgid then add one. Reject flip bits, out-of-range IDs,
external references, unsupported offsets, encodings and compression explicitly. No file reads.

**Acceptance · MINOR.** Add a selectable authored board in puzzle and embed the export under
its assets. Validate board size and logical IDs, reuse spawn/exit selection, path grid, fog,
edits and history. Keep old generator saves readable. `PUZZLE_GRID_SELFTEST` selects it through
normal controls, checks asymmetric corners, walks a known route and edits/undoes a blocked
cell. Transpose rows to fail. Verify plus re-export from the editor and visually compare tile
orientation in play. A hand-built JSON test alone misses exporter drift. Map:94 and 76 where
the game source is described, terms Tilemap, README supported subset and puzzle instructions.

## 5. Import frames without changing the renderer

**Partly right.** Same search as 4. `src/atlas.rs:13–41` and `src/asset/atlas_loading.rs:11,59`
are uniform grids, as is RON resolution in `src/animation/clip_set.rs:72–90`. But
`src/animation/player.rs:33–37` already takes arbitrary `Vec<UvRect>`. The constraint is one
fps and loop flag per clip. Crossfade duration is unrelated.

**First session.** Export an array with forward tags, unequal frame positions and constant
nonzero duration within each tag. Compare against platformer:824–866. Its land clip reuses
fall art at another speed. Duplicate those frames in the export if necessary. If the real
sheet requires varied timing, trim offsets or rotation, stop for a separate playback decision.
A uniform sheet with no tags may need only the RON loader.

**Cut.** Add `src/animation/clip_set/aseprite.rs` under `clip_set.rs`, wire `animation/mod.rs`
and export `AsepriteError`. Existing root `AnimationClipSet` gains
`from_aseprite_json(bytes: &[u8], image_px: [u32; 2]) -> Result<Self, AsepriteError>`.
Use 4's approved parser. Validate actual sheet size, checked rect bounds, unique names,
inclusive tag ranges and duration before computing normalized UVs and fps. Reject unsupported
packing, directions and timing. Default looping with the game overriding jump/land on cloned
clips. Preserve alphabetical indexing. No changes to TextureAtlas, AtlasSprite or shader.

**Acceptance · MINOR.** Replace `player_clips` in platformer with embedded JSON and matching
art. Resolve names into the existing state-machine order. Keep the walker's grid asset separate
if packing changes. `PLATFORMER_SELFTEST` checks a known off-grid UV, duration boundary and
jump → fall → land → idle, including AnimationEnd. Swap tag lookup to fail. Verify plus
windowed preview for bleed, flips and landing alignment, repeat 1's Chrome check when available.
Map:39,78–79, terms:207–211, README export preset, RON-only loading examples and game asset notes.

## 6. What passed through a grid cell between frames?

**Partly wrong.** `src/collision/query.rs:14–70` exposes radius and AABB plus internal scratch
variants. `src/physics/world/raycast.rs:12,40` casts continuous rays. But
`FovMap::line_of_sight(IVec2, IVec2)` already walks tiles with endpoint exceptions
(`src/fov.rs:236,544`). It cannot return the first continuous collider. Survivor:629–639,666–687
moves, possibly releases, then samples a radius of 18 at the endpoint.

**First session.** At 460 units/s and the default 0.1 s cap, travel is 46. A centre crossing
needs more than 58 to miss both ends (22-wide box plus twice 18, game:59,64,215,674).
Try a glancing pass instead. Relative to the stationary box, (−23, 27) → (23, 27) puts both
ends 20 from the box and the middle 16 away. Reproduce through the game before claiming a miss. If
there is no playable miss, or 1 covers the only prospective user via an existing PhysicsWorld,
defer. Rebuilding a parallel Rapier world for a grid-only game is a separate cost.

**Cut.** In `src/collision/{mod,grid,query}.rs` reuse `candidates_into` (grid:251), mask and
dedup buffers. Export `SegmentHit { entity: Entity, t: f32 }` and opaque default
`SegmentScratch`. Sketch `SpatialGrid::cast_segment(&self, from: Vec2, to: Vec2, radius: f32,
mask: CollisionLayer, scratch: &mut SegmentScratch) -> Option<SegmentHit>`. Zero radius gives
a line. Use a padded bounding box then exact circle and rounded AABB tests in f64. Include
endpoints, start-inside at zero and stationary overlaps. Reject invalid inputs, break equal t
by entity index then generation. Test corner near-misses and large spans against brute force.

**Acceptance · MINOR.** In survivor retain previous positions, rebuild the grid before combat,
sweep with the existing reach and defer pool return until the valid travel interval is tested.
Reuse scratch, validate live targets and release once. `SURVIVOR_SELFTEST` crosses two enemies
in one update, damages only the nearer, checks pool count and a parallel miss. Revert to endpoint
sampling to fail. Verify plus measure warm allocations and frame cost at full pool occupancy.
This tests a snapshot of targets, not relative motion. Map:68,75, terms:197, README collision
choices and survivor's combat comments.

## 7. Fixed logic — prove a schedule is needed

**Partly wrong.** Window dt is capped (`src/app/render/frame.rs:807–820`), then scene systems
run once with scaling and pause rules (`src/app/schedule.rs:414–470`). `SystemConfig` orders
and groups them (`src/ecs/schedule.rs:6–41`). Physics owns its accumulator and cap
(`src/physics/system.rs:228–275`). But `Timer::repeating` counts periods (`src/timer.rs:53–79,108`),
survivor:502–504 uses them, and `netplay_game:472–492` already predicts and sends once per
`INPUT_DT` in a while loop. Server hazards step separately (`examples/netplay_game/server.rs:151`).
Capture's fixed dt does not schedule windowed systems.

**First session.** Replay the same tick-indexed movement through today's pump and Timer with
half, whole and multi-tick frames. Compare sequence, pending inputs and position before and
after reconciliation, including near-boundary rounding. If Timer plus a local cap suffices,
keep it local. Require two systems needing interleaved A,B,A,B before adding a scheduler.
A helper alone leaves the general schedule open.

**Cut if justified · MINOR.** For bounded counting alone extend `src/resources/time.rs` and
export `FixedClock` via `src/resources/mod.rs`, with `FixedClock::new(step: f32, limit: u32) -> Option<Self>`,
`advance(&mut self, dt: f32) -> u32`, `reset(&mut self)` on a game-owned `FixedClock`.
For the stronger case **instead** export `FixedSchedule` implementing System, with
`new(step: f32, limit: u32) -> Option<Self>` and
`add_system_labeled<S: System + 'static>(&mut self, S, SystemConfig)` in
`src/ecs/{mod,schedule}.rs`. Register as one labeled group in the normal schedule.
Reuse ordering and define local labels, set disabling, errors and panic policy explicitly
against `src/app/schedule.rs`. No second global App update.

Use scaled scene dt, reject invalid steps, bound catch-up, discard excess whole ticks and
retain the fraction. No backlog during pause. Reset debt on scene replacement/reconnect.
Sample held input once per frame. Latch edges through zero-tick frames and consume once in
game commands. Keep event/input flush, scene commands and render once per frame (schedule:564–579).
Leave physics outside. Fixed tick counts alone do not guarantee deterministic peers.

**Acceptance.** In netplay keep receive → predict/send → display → claims (672–742).
Replace only the accumulator or group prediction and ordered send between receive and display.
`NETPLAY_SELFTEST` compares equivalent below-cap partitions, one edge and a capped stall,
then runs real server reconciliation on wall time. Force one tick per frame to fail. Verify
plus `scripts/netplay_web_smoke.sh` and a live reconnect under jitter. Streaming alone says
nothing about tick parity. Map:47,54,88,98 as applicable, terms time/system entries, README
timing and `examples/netplay_game/protocol.rs` comments. Preserve the wire protocol.

## 8. One supported damage pulse, last

**Confirmed at engine level.** `rg -i 'rumble|haptic|gilrs::ff|force.feedback|vibration' src examples`
finds no pad output API. Cached gilrs 0.11.2 exposes `is_ff_supported` (gamepad.rs:919), but
`ff/server.rs:288–293` excludes its worker on wasm. macOS leaves gilrs unset (App:209–215).
Input support establishes no motor capability.

**First session.** On a consenting user's Windows/Linux pad check capability, play one short
low-gain pulse and stop it, then unplug during playback. Defer without a verified device.
No speculative macOS or browser implementation.

**Cut · MINOR.** Add `src/input/rumble.rs`, wire `src/input/{mod,gamepad}.rs`, `src/app.rs`,
`src/app/window.rs` and frame-end drain in `src/app/schedule.rs`. Export `GamepadRumble` with
`supported(&self, slot: usize) -> bool`, `pulse(&mut self, slot: usize, strength: f32,
duration: Duration) -> bool` (accepted for dispatch), `stop(&mut self, slot: usize)`.
Keep effect handles in App. Bind requests to device identity, bound and coalesce each slot,
reject unsupported or invalid input, cancel on focus loss, reset, disconnect and exit.

**Acceptance.** Survivor:718–740 deals continuous damage. Pulse once on contact entry with
an opt-out. `SURVIVOR_SELFTEST` uses a recording sink at dispatch to check one request through
sustained contact, re-entry, cancellation and unsupported silence. Remove edge detection to
fail. Verify plus real windowed motor and stop checks with model, OS and transport recorded.
A fake sink proves routing only. Map:63, terms:171, README support matrix and controls.

## Decisions for the maintainer

- Approve dependency target moves and release bumps separately. Prefer default wasm Rapier
  at the locked version if measured cost is acceptable. For opt-in `web-physics`, preserve
  native defaults and explicitly build/test both graphs in the script and CI. Derive eligibility
  from feature state so the stale-marker check still works. No silent exclusion.
- Try locked gilrs on web first. Alternative web-sys features include Navigator, Gamepad,
  GamepadButton and mapping types. Choose one after the browser probe. Defer any new haptics crate.
- Choose finite Tiled JSON first and Aseprite array JSON second. Confirm adding `serde_json`
  for both, or request a parser comparison for broader Tiled/LDtk support. No assumed dependency
  approval. Without it, keep existing rows and RON and record import as open.
- Approve the additive surfaces per row before implementation, especially the binding schema
  and conflicts, unsupported import errors, sweep radius and tie policy, dropped tick policy,
  clock versus group, and rumble acceptance semantics. No removals or renames proposed.

## Out of scope

- Mobile builds and touch redesign have no device acceptance path in this plan.
- Steam distribution, Steam Input and achievements require a separate integration decision.
- A primary editor and two-way project export exceed the one-way import slices.
- TMX, LDtk, TexturePacker, multi-page packing and variable frame timing wait for real assets.
- Rollback, lockstep, protocol changes and cross-platform bit equality need separate evidence.
- Browser TCP servers, pixel readback and general browser logging remain separate work.
