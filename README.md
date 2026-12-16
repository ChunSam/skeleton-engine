# skeleton-engine

`skeleton-engine` is a lightweight Rust 2D game engine built on `wgpu`, a custom ECS, Rapier2D physics, input, UI, audio, particles, tilemaps, scripting, and WASM support.

The package name is `skeleton-engine`; the library crate name is intentionally `engine`, so all code uses `use engine::*`.

## Why skeleton-engine

The name is the thesis: a **skeleton** — a clean, MIT-licensed 2D engine meant to be
forked and fleshed out. It favors being hackable and readable over being a sealed black
box, so you can take the source, modify engine code directly, and grow it into your own
engine.

Goals, in priority order:

1. **An open-source skeleton others can fork and extend.**
2. **A personal foundation for building 2D games.**
3. **A learning vehicle for how a 2D engine works from the ground up.**

Scope is **genre-agnostic 2D**: platformers, shooters, RPGs, puzzles, top-down action.
New features are validated through small, playable example games rather than in
isolation. See [`docs/VISION.md`](docs/VISION.md) for the full rationale.

> ⚠️ **The `examples/` tree was deleted on 2026-08-19 and rebuilt as five feature-test games.**
> **All five are in** as of 2026-08-21: `platformer_game`, `rpg_quest_game`, `survivor_game`,
> `puzzle_grid_game` and `netplay_game` (which wants `netplay_server` running beside it). Run one
> with `cargo run --example <name>`; each self-verdicts headlessly with
> `<NAME>_SELFTEST=1 cargo run --example <name>`, 35 checks across the five. The ~85 single-feature
> demos are not coming back. The engine library itself was never affected. Past examples are
> recoverable from git history (`git log -- examples/`).

## Requirements

- Rust 1.95 or newer (the CI toolchain is pinned to 1.95.0)
- Native Linux builds need common window/audio development packages such as `libasound2-dev`, `libudev-dev`, `libxkbcommon-dev`, Wayland/X11 headers, and `pkg-config`
- WASM builds use the `wasm32-unknown-unknown` target

## Getting Started

This engine is meant to be **forked, not added as a crates.io dependency** — it is
unpublished by design. You take the source and grow it into your own engine. The library
crate is `engine`, so all code uses `use engine::*`.

```sh
# 1. Get the source
git clone https://github.com/ChunSam/skeleton-engine
cd skeleton-engine

# 2. Check that it builds
cargo build
cargo test

# 3. Start your own game. Create examples/my_game.rs with a `fn main`, add
#    an [[example]] entry to Cargo.toml naming it, then:
cargo run --example my_game
```

From there, edit engine code directly under `src/` — that is the point of a skeleton.
See [`FORKING.md`](FORKING.md) for the crate layout, where to put assets, and common patterns.

## API notes

- `Entity` is an opaque generation-checked handle. Use `entity.index()` and
  `entity.generation()` for display, serialization boundaries, or script calls.
- `World::clone_entity(src)` returns `Option<Entity>`.
- Rhai scripts use `entity_index()`, `entity_generation()`, and
  `despawn_entity(index, generation)`.
- Sprites use flat-normal lighting internally; per-sprite normal maps are not exposed.

## Quick Start

```rust
use engine::{
    App, Entity, InputState, KeyCode, ShouldQuit, Sprite, System, Transform, Vec2, WindowConfig,
    World,
};

#[derive(Clone)]
struct Player;

struct PlayerSystem;

impl System for PlayerSystem {
    fn run(&mut self, world: &mut World, dt: f32) {
        let mut direction = Vec2::ZERO;
        let mut should_quit = false;

        if let Some(input) = world.resource::<InputState>() {
            if input.is_pressed(KeyCode::KeyA) || input.is_pressed(KeyCode::ArrowLeft) {
                direction.x -= 1.0;
            }
            if input.is_pressed(KeyCode::KeyD) || input.is_pressed(KeyCode::ArrowRight) {
                direction.x += 1.0;
            }
            if input.is_pressed(KeyCode::KeyW) || input.is_pressed(KeyCode::ArrowUp) {
                direction.y += 1.0;
            }
            if input.is_pressed(KeyCode::KeyS) || input.is_pressed(KeyCode::ArrowDown) {
                direction.y -= 1.0;
            }
            should_quit = input.just_pressed(KeyCode::Escape);
        }

        if should_quit {
            if let Some(quit) = world.resource_mut::<ShouldQuit>() {
                quit.0 = true;
            }
        }

        let entities: Vec<Entity> = world.query::<Player>().map(|(entity, _)| entity).collect();
        let velocity = direction.normalize_or_zero() * 220.0 * dt;

        for entity in entities {
            if let Some(transform) = world.get_mut::<Transform>(entity) {
                transform.position += velocity;
                transform.rotation += dt;
            }
        }
    }
}

fn main() {
    let mut app = App::new();
    app.world.insert_resource(WindowConfig {
        title: "skeleton-engine basic".to_string(),
        width: 960,
        height: 540,
        clear_color: [0.04, 0.05, 0.08, 1.0],
    });

    let player = app.world.spawn();
    app.world.add_component(
        player,
        Transform {
            position: Vec2::new(480.0, 270.0),
            scale: Vec2::splat(64.0),
            ..Default::default()
        },
    );
    app.world.add_component(player, Sprite::colored(0.2, 0.8, 1.0));
    app.world.add_component(player, Player);

    app.add_system(PlayerSystem);
    app.run();
}
```

Save that as `examples/my_game.rs`, register it in `Cargo.toml`, and run it:

```toml
[[example]]
name = "my_game"
path = "examples/my_game.rs"
```

```sh
cargo run --example my_game
```

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
cargo build --target wasm32-unknown-unknown
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
cargo package --locked --list
cargo package --locked
cargo publish --dry-run --locked
```

## WASM

```sh
rustup target add wasm32-unknown-unknown
./scripts/build_wasm.sh
python3 -m http.server --directory dist 8080
```

Physics and the platformer example run on wasm. Build the game with
`bash examples/platformer_game/web/build.sh` and serve that directory. Browser gamepads use
standard mappings; click/activate the page and keep keyboard controls available. Survivor uses
the left stick to move and South to toggle its debug overlay. Synthetic Chrome checks cover the
adapter; physical controller compatibility needs a device test.

The RPG pause menu offers interact rebinding and reset. Overrides use a separate versioned
settings slot, survive restarts, and preserve unreadable saves while reporting the error.

For fast grid-game projectiles, use `SpatialGrid::cast_segment` with reusable `SegmentScratch`.
It returns the earliest contact against the current grid snapshot; use `cast_segment_filtered`
when targets can disappear between queries. Moving-target relative motion is not included.

The puzzle's fourth Tab-selected board uses `TiledLayer::from_json`: finite orthogonal square
cells, one embedded tileset, plain integer layer data, no flips/offsets/compression. Atlas layout
must match. `AnimationClipSet::from_aseprite_json` accepts array JSON with untrimmed, unrotated
frames, forward named tags and uniform nonzero duration per tag. Input is capped at 8 MiB;
expanded animation references at 65,536. Use names to resolve clips; the platformer overrides
jump/land looping. Example fixtures and provenance live beside each game's assets.

## Documentation

- The Korean HTML docs (`REFERENCE.html`, `ARCHITECTURE.html`, `STRUCTURE.html`, `DEPENDENCY_GRAPH.html`) were **deleted on 2026-08-20 and will not be rewritten** (decided 2026-09-05). They described the examples tree removed in v0.153.0 — 145 cargo targets, against the 8 this tree has now — so a rewrite would be a fresh pass rather than a revision, and a stale reference is worse than none. The replacements are English and live: [`src/lib.rs`](src/lib.rs) is the public API list, and [`docs/MODULE_MAP.md`](docs/MODULE_MAP.md) is the "where is X?" table.
- [`FORKING.md`](FORKING.md) is the English getting-started guide for building your own game on the engine.
- Contributor handoff and agent notes live in the repository, outside the crates.io package.

## License

MIT. See `LICENSE`.
