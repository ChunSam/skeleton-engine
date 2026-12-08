# Subsystem review plan — the `src/` the 2026-08/09 reviews did not read

> Status: **read phase complete 2026-12-08** — all nine groups filed in `docs/NEXT_WORK.md`
> (51 fix-now, 80 backlog, all read-derived). Fixing has not started. One group per session. Each group follows
> `.agents/skills/subsystem-review/SKILL.md` (read `references/gotchas.md` first), and **its
> findings list goes into `docs/NEXT_WORK.md` as its own section before its first fix ships.**

## Already reviewed — out of scope

| Subsystem | Review | Closed in |
|---|---|---|
| `src/ecs` | 2026-08-18 (+ follow-up) | v0.155.0 |
| `src/renderer` | 2026-08-19 | v0.154.2 |
| `src/app/editor` | 2026-08-28, 2026-09-02 | v0.159.6 |
| `src/ui` | 2026-09-06 | v0.159.0 |
| `src/audio` (+ `audio_*.rs`) | 2026-09-11 | v0.159.5 |

## Groups, in recommended order

Line counts measured 2026-12-08 with `wc -l` over `*.rs`. "Game use" = names re-exported from
`src/lib.rs` that appear anywhere under `examples/`; glob re-exports are not counted, so it
under-reads. It says how far a finding can be confirmed in real play, not how important it is.

| # | Group | Files | ~Lines | Game use | Why this position |
|---|---|---|---|---|---|
| 1 | Save, assets, data | `save/`, `save.rs`, `asset/`, `asset.rs`, `asset_path.rs`, `prefab/`, `prefab.rs`, `data_table.rs`, `serde_registry.rs`, `ron_registry.rs`, `reflect.rs`, `locale.rs`, `atlas.rs` | 5,700 | save 10/13 | Failure loses user data; tamper/migration code is security-adjacent; `rpg_save_web_smoke.sh` can judge findings |
| 2 | App core (no editor) | `src/app/` minus `editor*` (5,357), `app.rs`, `scene.rs`, `scene_transition.rs`, `hierarchy.rs`, `camera.rs`, `resources/`, `components.rs`, `pool.rs`, `rng.rs` | 10,800 | mixed | Everything runs on it (scene reset, schedule, window). May need two sessions |
| 3 | Network | `network/`, `network.rs` | 1,600 | 6/6 | Small; parses untrusted input; fully exercised by `netplay_game` |
| 4 | Input | `input/`, `input_buffer.rs`, `input_script.rs` | 3,000 | input 1/7 | `input_script` underpins headless tests — a bug there discredits other checks |
| 5 | Physics, collision | `physics/`, `collision/`, `trigger_zone.rs`, `zone_effect.rs` | 5,300 | physics 9/18, zone_effect 0/6 | |
| 6 | Map, pathing | `tilemap/`, `mapgen.rs`, `pathfinding.rs`, `fov.rs`, `steering.rs` | 5,800 | mapgen 8/9 | Mostly pure functions — unit tests judge findings cheaply |
| 7 | Game logic | `dialogue/`, `scripting/`, `scripting.rs`, `behavior.rs`, `coroutine.rs`, `timer.rs`, `history.rs` | 5,400 | scripting 0/5 | |
| 8 | Animation | `animation/`, `skeletal.rs`, `tween.rs`, `timeline.rs`, `anim_effect.rs` | 5,900 | skeletal/timeline/anim_effect 0 | |
| 9 | Effects | `particle/`, `gpu_particle.rs`, `hit_flash.rs`, `sprite_trail.rs`, `effect.rs`, `floating_text.rs`, `parallax.rs`, `ysort.rs` | 3,000 | | |

Leftovers (~1,000 lines: `text_measure.rs`, `nine_slice.rs`, `debug_ui.rs`, `color.rs`,
`material.rs`) join the nearest group or a final sweep.

## Per-group procedure

1. Record file and line counts first — the only evidence for "read in full".
2. Read in order; do not grep for symptoms.
3. Every finding names what judges it: unit test / gate / GPU-browser job / eyes. A finding that
   cannot name one is not ready.
4. Separate measured from unmeasured; an efficiency claim is a hypothesis until measured.
5. File the list in `docs/NEXT_WORK.md` **before** the first fix (the 2026-09-01 timing review's
   list was lost because it was not).
6. Shipped fixes correct wrong behaviour only; cleanup goes separately. `sabotage-check` each test.

## Known limit

Findings in modules no game uses (`scripting`, `skeletal`, `timeline`, `zone_effect`,
`anim_effect`) cannot be confirmed in play — they get a unit test or are recorded only.
