# 2D feature gaps — implementation and review evidence

Status: implementation, independent reviews and local verification complete.
CI and merge status: [PR #605](https://github.com/ChunSam/skeleton-engine/pull/605).
Release: v0.173.0. Scope: the eight candidates in the 2026-12-14 plan, authorized on 2026-12-16.

| Candidate | Outcome | Acceptance evidence |
|---|---|---|
| 1. Browser physics | Implemented with unchanged Rapier version | Chrome shipped loop: jump, land, closed door, switch, passage. Removing collider sync fails the intended assertion |
| 2. Browser gamepad | Implemented for standard browser mappings | Chrome real loop with synthetic snapshots: dead zone, sparse stable slots, hold/repress, disconnect, denied access, unsupported mapping, Y polarity, keyboard fallback. Disabling polling fails stage 0 |
| 3. Persistent bindings | Implemented in RPG pause menu | Atomic profiles, release-gated capture, conflicts/cancel/reset, actual loaded binding advances dialogue, full page reload/reset. Removing load-time application fails restore and invalid-save tests |
| 4. Tiled board | Implemented finite orthogonal subset | Normal Tab selection, asymmetric cells/corners, known path data, edit/undo, normal Space carving makes the nearby exit visible and fires the win rule once. Reversing imported rows fails acceptance |
| 5. Aseprite clips | Implemented bounded array subset | Named UV/timing/AnimationEnd checks, real jump → fall → land → idle trace; real Aseprite 1.2.8 MIT fixture compatibility. Wrong tag lookup fails acceptance |
| 6. Swept grid hits | Reproduced and fixed | Glancing hit versus parallel miss, nearest target, pool return, two bullets with a dead nearest target; long-segment hit/miss; public mask/tie/dedup/broadphase tests. Endpoint-only mutation fails acceptance; warm scratch query allocation test passes |
| 7. General fixed schedule | Deferred after probe | Actual netplay input pump: 24 half-tick, 12 whole-tick and 4 triple-tick frames each produce 12 pending inputs. No interleaved-system caller demonstrated |
| 8. Haptics | Deferred at hardware gate | Current machine is macOS; the proposed Windows/Linux output backend has no verified device here. No motor output or support claim |

## Separate reviews and fixes

`review_m1_m3` independently reviewed physics, gamepad, binding and sweep changes. It found:

- Bullets precomputed against a target killed earlier in the frame: fixed with sequential
  casts and a live-target predicate; two-bullet regression added.
- A stale Chrome PASS could satisfy the pad smoke: both ports are checked and only the exact
  current page URL's title is accepted.
- A long circle sweep lost perpendicular separation in the quadratic discriminant: replaced
  with a perpendicular-distance calculation and long parallel hit/miss regressions.

The reviewer rechecked all fixes and reported no remaining concrete findings. Native captures
also exposed out-of-panel RPG controls and dialogue text overlapping them. All widgets now
participate in the compact panel layout; bounds, keyboard activation/cancel, paused dialogue
suppression and Pop restoration have regressions. A final review accepted the game-only fix.

`review_m2` independently reviewed importers and their game integration. It found unbounded
tag-range expansion despite the JSON byte limit. The parser now checks the total referenced
frames before range scans/clones, caps it at 65,536, and rejects a many-overlapping-tags fixture.
Re-review accepted the fix and the added gameplay acceptance. Parent integration additionally
caught an authored exit beyond the fixed player's sight radius; it is now nearby and the real
carve-to-win path is tested. Final re-review reported no remaining blocking code findings.

## Scope adjustments and limits

- The puzzle has no walking mechanic. The plan's “walk a known route” became a path-data check
  plus a real carve-to-win test, preserving the existing game rather than adding movement.
- Browser gamepads use a direct `web-sys` snapshot adapter. Source inspection of the locked gilrs
  backend showed that an access error returns no event without clearing previous held input.
  The new adapter shares existing slot, edge and dead-zone policy and clears on access failure.
  A runtime gilrs comparison was not performed.
- Physical controller compatibility, motor output and manual windowed interactions remain
  unverified. Synthetic browser input proves adapter/game behavior, not hardware compatibility.
- The Tiled game fixture is hand-authored. No Tiled editor roundtrip is claimed. The Aseprite
  game fixture is also hand-authored; a separate attributed real export tests parser compatibility.
  Native captures of the platformer art, authored board and corrected RPG settings panel were
  inspected; this is headless render evidence, not a manual windowed playtest.
  Integer millisecond durations slightly round the former run/jump/land frame rates.
- An isolated archive of `1d4842d` compared the same survivor release bundle before/after only
  physics enablement. `wasm-bindgen --target web` output: raw 13,410,732 → 13,406,884 bytes;
  gzip level 9 with fixed mtime: 4,835,010 → 4,837,871 bytes (**+2,861 / +0.0592%**).
  This measures unused physics API enablement, not the payload of a physics game. The default
  wasm exposure is retained. Rust 1.95.0, wasm-bindgen 0.2.122. Clean baseline build took
  127.98 s; corrected cached physics build 52.91 s is not a comparable clean timing. An initial
  temporary patch failed before correction, so no compile-time speedup is claimed.
- Sweeps use a target snapshot, not target-relative motion. The native audio selftests may skip
  without a device; browser audio is checked separately.

## Integrated verification

Passed locally:

- `SKELETON_MUTE=1 ./scripts/verify.sh`: exit 0, including all five selftests. Native audio
  exercised a real device in the escalated final run; it did not skip.
- All six `scripts/*_web_smoke.sh`: exit 0. RPG was rerun after the final UI correction.
- `SKELETON_REQUIRE_GPU=1 cargo test --test render`: 22 passed, exit 0.
- `cargo build --release --offline`: exit 0.
- `cargo package --locked --allow-dirty --offline`: package verification exit 0; intentional
  example/test exclusions remain unchanged. No package was published.
- Final formatting, Clippy `--all-targets -D warnings`, workflow lint, diff whitespace and
  `CLAUDE.md` 200-line bound checked. A private rustdoc link found during integration was fixed.

The first gate run completed its checks but its final echo failed after an in-flight script
comment edit; it was not counted as passing. The final successful invocation used a fixed script.
A later full run found the private rustdoc link; after correction the full gate passed.
Required branch-protection contexts were read live: eight contexts match the eight existing CI
job names. New browser checks are steps in the existing job, with no protection changes.
CI and merge status are tracked in [PR #605](https://github.com/ChunSam/skeleton-engine/pull/605).
