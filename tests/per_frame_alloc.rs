//! Per-frame allocation measurements for built-in systems.
//!
//! **Its OWN integration binary, and it must stay that way**: it installs a
//! `#[global_allocator]`, and a process gets exactly one. Do not merge these tests into another
//! file, and do not add unrelated tests here — every allocation in this binary is counted.
//!
//! # Why this exists
//!
//! The engine's rule is that a system running every frame keeps its temporaries as scratch fields
//! (`clear()` + refill) or uses `std::mem::take`. Until now that rule was enforced by **reading
//! the code**, which is how the 2026-08-07 analysis produced a list of per-frame allocation
//! candidates that nobody could confirm or refute without reading them all again. Six were fixed
//! in v0.150.0 on exactly that basis — plausible, unmeasured.
//!
//! These tests measure instead. Each drives a system for two frames over an unchanging World and
//! asserts the **second** frame allocates nothing: the first frame is allowed to fill scratch
//! buffers, and steady state is the property that actually matters for a game loop.
//!
//! # Writing one
//!
//! ⚠️ **Pair every must-be-zero assertion with a positive control in the same test.** Zero is also
//! what a system reads when it bailed on its first line, and v0.150.7 found a test in this very file
//! that had been passing for four releases against a `World` with **no `Tilemap` in it** — the
//! system returned immediately and never reached the allocation it was written to guard. Green
//! proves two things at once (*the code is clean*, *the code ran*) and only the second is cheap to
//! check, so check it: drive the guarded path and require a non-zero reading.
//!
//! When zero is not reachable — `DialogueSystem` legitimately allocates on a frame with a visible
//! box — measure a **difference** instead. Two runs differing only in the size of the thing that
//! must not be cloned settle the claim, with the same kind of control: a third run where that thing
//! *is* used, which must cost more.
//!
//! # Reading a failure
//!
//! A failure prints allocation count and bytes for the steady-state frame. That is a real
//! regression: something in that system started allocating every frame. Find it by bisecting the
//! system's body with `measure()`.

use std::alloc::{GlobalAlloc, Layout, System as SysAlloc};
use std::cell::Cell;

use engine::{
    AnimEffectBindings, AnimEffectRegistry, AnimEffectSystem, AnimationEvent, Collider,
    CollisionLayer, Color, DialogueBox, DialogueStyle, DialogueSystem, Effect, Entity, Events,
    HierarchySystem, HitFlash, Label, LayoutDir, LayoutSystem, LocaleData, LocaleResource,
    LocalizationSystem, LocalizedText, Panel, Parent, Particle, ParticleSystem, SpatialGrid,
    Sprite, System, Tag, TextInput, Tilemap, TilemapAtlas, TilemapSystem, Transform, UiNode,
    UiSystem, UvRect, Vec2, ViewportSize, World, ZoneEffectBindings, ZoneEffectRegistry,
    ZoneEffectRule, ZoneEffectSystem, ZoneEvent, ZonePhase,
};
use engine::{Button, InputState};

// ── Counting allocator ────────────────────────────────────────────────────────────────────────

// Counters are **thread-local**, not global. The first version of this file used globals plus a
// mutex around `measure`, and its own control test caught the flaw: the mutex serialises the
// measuring calls, but every OTHER test thread keeps allocating in its setup while the counter is
// armed, and those allocations land in whoever is measuring. Per-thread counters make a
// measurement see only its own work, and remove the need for the mutex entirely.
//
// `const`-initialised so the TLS needs no lazy allocation on first touch — a `thread_local!` that
// allocates while being read from inside the allocator would recurse. `Cell<usize>` has no
// destructor, so there is no destructor registration to allocate either.
thread_local! {
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
    static COUNTING: Cell<bool> = const { Cell::new(false) };
}

struct Counting;

fn record(size: usize) {
    // `try_with`: during thread teardown the TLS may already be gone, and an allocation then must
    // not panic inside the allocator.
    let _ = COUNTING.try_with(|c| {
        if c.get() {
            let _ = ALLOCS.try_with(|a| a.set(a.get() + 1));
            let _ = BYTES.try_with(|b| b.set(b.get() + size));
        }
    });
}

// SAFETY: every method forwards to the system allocator unchanged; the counters are the only
// addition and they never touch the returned pointers.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        SysAlloc.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        SysAlloc.dealloc(ptr, layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // A grow counts: a scratch buffer that keeps growing every frame is exactly the bug these
        // tests exist to catch, and it would be invisible if only `alloc` were counted.
        if new_size > layout.size() {
            record(new_size - layout.size());
        }
        SysAlloc.realloc(ptr, layout, new_size)
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Allocation count and total bytes requested by **this thread** inside `f`.
fn measure<F: FnOnce()>(f: F) -> (usize, usize) {
    ALLOCS.with(|a| a.set(0));
    BYTES.with(|b| b.set(0));
    COUNTING.with(|c| c.set(true));
    f();
    COUNTING.with(|c| c.set(false));
    (ALLOCS.with(|a| a.get()), BYTES.with(|b| b.get()))
}

/// Warms the system up, then measures **two consecutive** frames and returns the worse one.
///
/// Two details this had to learn the hard way. **One warm-up frame is not enough**: a system can
/// reach steady state on its third frame, not its second — `HierarchySystem` adds
/// `GlobalTransform` on frame 1 (archetype migration) and only creates its change-tracking entry
/// on frame 2, so frame 2 measures 207 allocations and frame 3 measures none. A single warm-up
/// reported that transient as a per-frame leak. **And measuring one frame is not enough**: a
/// system that allocates every *other* frame would pass half the time. Two consecutive frames,
/// worst one wins.
fn steady_state_frame(system: &mut dyn System, world: &mut World, dt: f32) -> (usize, usize) {
    for _ in 0..WARMUP_FRAMES {
        system.run(world, dt);
    }
    let first = measure(|| system.run(world, dt));
    let second = measure(|| system.run(world, dt));
    if first.0 >= second.0 {
        first
    } else {
        second
    }
}

/// Frames a system is allowed before it must be at steady state. Three, because reaching it can
/// take two (see [`steady_state_frame`]); the third is slack, not a licence to be slow to settle.
const WARMUP_FRAMES: usize = 3;

/// The assertion every test here makes, with a message that names the system and the numbers.
fn assert_no_steady_state_allocation(name: &str, (allocs, bytes): (usize, usize)) {
    assert_eq!(
        allocs, 0,
        "{name} allocated {allocs} times ({bytes} bytes) on an unchanged steady-state frame — \
         a system that runs every frame must keep its temporaries as scratch fields"
    );
}

// ── Fixtures ──────────────────────────────────────────────────────────────────────────────────

/// A world with `n` particles that are nowhere near expiring, so the frame under measurement
/// neither despawns nor emits — the pure "update what exists" path a running game spends its
/// frames in.
fn particle_world(n: usize) -> World {
    let mut world = World::new();
    for i in 0..n {
        let e = world.spawn();
        world.add_component(
            e,
            Transform {
                position: Vec2::new(i as f32, i as f32),
                ..Default::default()
            },
        );
        world.add_component(e, Sprite::default());
        world.add_component(
            e,
            Particle {
                // Long lifetime and a fresh age: nothing expires during the test.
                age: 0.0,
                lifetime: 1_000.0,
                velocity: Vec2::new(1.0, 0.0),
                gravity: Vec2::ZERO,
                color_start: Color::rgba(1.0, 1.0, 1.0, 1.0),
                color_end: Color::rgba(1.0, 1.0, 1.0, 0.0),
            },
        );
    }
    world
}

fn collider_world(n: usize) -> World {
    let mut world = World::new();
    for i in 0..n {
        let e = world.spawn();
        world.add_component(
            e,
            Transform {
                position: Vec2::new((i % 40) as f32 * 50.0, (i / 40) as f32 * 50.0),
                ..Default::default()
            },
        );
        world.add_component(e, Collider::Circle { radius: 16.0 });
        world.add_component(e, CollisionLayer::ALL);
    }
    world
}

// ── The measurements ──────────────────────────────────────────────────────────────────────────

/// `ParticleSystem` must not allocate **per particle** — one bulk buffer is acceptable, 500 is
/// not.
///
/// This is deliberately a weaker assertion than the others, and the reason is worth stating so
/// nobody "tightens" it without reading this. §10 proposed replacing the collect with
/// `query3_mut`, which would take this to zero. It would also silently change behaviour: the
/// current code advances `age` through `get_mut::<Particle>` regardless of what else the entity
/// carries, while `query3_mut::<Transform, Sprite, Particle>` skips any particle missing one of
/// the three. The engine's own spawner always attaches all three, but a hand-spawned `Particle`
/// would stop ageing — and a particle that never ages never reaches its lifetime, so it would
/// never despawn. Trading one bulk allocation for a leak that only appears in forked game code
/// is a bad trade, and `ParticleSystem` is a unit struct constructed bare in seven places here
/// alone, so the scratch-field route is a breaking change for one allocation.
///
/// Measured: 1 allocation / 32,000 bytes for 500 particles — a single `Vec<ParticleUpdate>`.
#[test]
fn particle_system_does_not_allocate_per_particle() {
    let mut world = particle_world(500);
    let mut system = ParticleSystem;
    let (allocs, bytes) = steady_state_frame(&mut system, &mut world, 1.0 / 60.0);
    assert!(
        allocs <= 1,
        "ParticleSystem allocated {allocs} times ({bytes} bytes) for 500 particles — at most one \
         bulk buffer is allowed; anything more means an allocation crept into the per-particle loop"
    );
}

/// `SpatialGrid::rebuild` clears a `HashMap<_, Vec<Entity>>` every frame. `HashMap::clear` DROPS
/// the values, so every bucket's `Vec` is freed and reallocated on the next rebuild — the
/// capacity a steady scene would otherwise reuse is thrown away 60 times a second.
#[test]
fn spatial_grid_rebuild_steady_state_does_not_allocate() {
    let world = collider_world(400);
    let mut grid = SpatialGrid::new(128.0);
    grid.rebuild(&world);
    let measured = measure(|| grid.rebuild(&world));
    assert_no_steady_state_allocation("SpatialGrid::rebuild", measured);
}

/// `LocalizationSystem` was half-fixed in v0.150.0: the *write* side stops cloning when the text
/// is already correct, but the read side still builds two `Vec`s and two `String`s per entity
/// every frame before discovering there is nothing to do.
#[test]
fn localization_system_steady_state_does_not_allocate() {
    let mut world = World::new();
    world.insert_resource(LocaleResource::default());
    for _ in 0..200 {
        let e = world.spawn();
        world.add_component(e, LocalizedText::new("menu.start"));
        world.add_component(e, Label::new(""));
    }
    let mut system = LocalizationSystem;
    // Two warm-up frames: the first resolves the text, the second proves it is already correct,
    // so the measured third frame is pure steady state.
    system.run(&mut world, 0.0);
    let measured = steady_state_frame(&mut system, &mut world, 0.0);
    assert_no_steady_state_allocation("LocalizationSystem", measured);
}

/// The harness itself must be able to see an allocation, or every test above passes vacuously.
#[test]
fn the_counter_actually_counts() {
    let (allocs, bytes) = measure(|| {
        let v: Vec<u64> = Vec::with_capacity(128);
        std::hint::black_box(&v);
    });
    assert!(
        allocs >= 1 && bytes >= 1024,
        "the counting allocator saw {allocs} allocs / {bytes} bytes for a 1 KiB Vec — \
         if this reads zero, every other test in this file is vacuous"
    );
}

/// And it must read zero for work that genuinely does not allocate, or the tests above would be
/// impossible to satisfy and someone would "fix" them by loosening the assertion.
#[test]
fn the_counter_reads_zero_for_allocation_free_work() {
    let mut buf: Vec<u64> = Vec::with_capacity(256);
    let (allocs, _) = measure(|| {
        buf.clear();
        for i in 0..256u64 {
            buf.push(i);
        }
        std::hint::black_box(&buf);
    });
    assert_eq!(allocs, 0, "refilling a pre-sized Vec must not allocate");
}

// ── v0.150.0's claims, measured for the first time ────────────────────────────────────────────
//
// v0.150.0 fixed six of these on a code-reading basis and nothing has checked them since. A claim
// that a system stopped allocating deserves the same instrument as a claim that it allocates.

/// `HierarchySystem` is the one built-in **every game is forced to pay for** — `App` registers it
/// unconditionally and it runs over every entity with a `Transform` whether or not the game uses
/// hierarchies. v0.150.0 turned its six per-frame containers into scratch buffers; this is the
/// first thing to confirm that actually happened.
#[test]
fn hierarchy_system_steady_state_does_not_allocate() {
    let mut world = World::new();
    // A parented chain plus loose entities: exercises the topological sort, not just the trivial
    // "no Parent anywhere" path.
    let mut previous = None;
    for i in 0..200 {
        let e = world.spawn();
        world.add_component(
            e,
            Transform {
                position: Vec2::new(i as f32, 0.0),
                ..Default::default()
            },
        );
        if i % 2 == 1 {
            if let Some(parent) = previous {
                world.add_component(e, Parent(parent));
            }
        }
        previous = Some(e);
    }
    let mut system = HierarchySystem::default();
    let measured = steady_state_frame(&mut system, &mut world, 1.0 / 60.0);
    assert_no_steady_state_allocation("HierarchySystem", measured);
}

/// The "no tilemaps at all" frame: `run` collects an empty entity list and returns.
///
/// ⚠️ **This was written to guard the grid clone and does not.** It has no `Tilemap` in its world,
/// so it never reaches step 3 — it passed for four releases while `TilemapSystem` allocated twice
/// per frame on a real map, and the v0.150.5 CHANGELOG called v0.150.0's fix "confirmed" on the
/// strength of it. `tilemap_system_edit_frame_works_and_the_next_frame_is_idle_again` is the test
/// that actually measures the claim. Kept because the empty-world path is worth pinning on its own
/// (a game that despawns its last tilemap must not start allocating), but **do not read it as
/// covering the clone**.
#[test]
fn tilemap_system_steady_state_does_not_allocate() {
    let mut world = World::new();
    let mut system = TilemapSystem::new();
    let measured = steady_state_frame(&mut system, &mut world, 1.0 / 60.0);
    assert_no_steady_state_allocation("TilemapSystem (idle)", measured);
}

// ── The leftovers v0.150.0 named and nobody wrote down ────────────────────────────────────────

/// `LayoutSystem` snapshots every panel each frame, cloning each panel's child list. Named as
/// "not addressed" by v0.150.0 and then recorded nowhere the backlog looks, so it survived three
/// more releases unmeasured.
///
/// ⚠️ **And then it was measured wrong for five more.** This test's world had no `ViewportSize`
/// (`World::new` starts with an empty resource map), so `LayoutSystem::run` returned on its first
/// line and the zero it asserted was the zero of a system that never ran — the exact trap this
/// file's header warns about, in this file. With the resource inserted the same fixture measured
/// **58 allocations / 10,066 bytes**; v0.157.0 gave the system scratch fields and it is back to
/// zero, this time on the path that lays panels out.
#[test]
fn layout_system_steady_state_does_not_allocate() {
    let mut world = World::new();
    world.insert_resource(ViewportSize::new(800, 600));
    let mut first_child = None;
    for _ in 0..50 {
        let panel = world.spawn();
        world.add_component(panel, UiNode::new(10.0, 20.0, 200.0, 400.0));
        let mut p = Panel::new(LayoutDir::Vertical);
        for _ in 0..8 {
            let child = world.spawn();
            world.add_component(child, UiNode::new(0.0, 0.0, 180.0, 40.0));
            p.children.push(child);
            first_child.get_or_insert(child);
        }
        world.add_component(panel, p);
    }
    let mut system = LayoutSystem::default();

    // Positive control, in two halves. The cold frame must *cost* something — filling five scratch
    // buffers for 50 panels cannot be free — and the layout must have actually happened, which is
    // what the missing `ViewportSize` used to hide.
    let cold = measure(|| system.run(&mut world, 1.0 / 60.0));
    assert!(
        cold.0 > 0,
        "the first frame fills the scratch buffers, so it must allocate; zero here means `run` \
         bailed on its first line again"
    );
    let child = first_child.expect("fixture spawns children");
    assert_ne!(
        world.get::<UiNode>(child).unwrap().offset,
        Vec2::ZERO,
        "the panel's first child must have been positioned — otherwise the pass never reached \
         step 3 and every reading below is vacuous"
    );

    let measured = steady_state_frame(&mut system, &mut world, 1.0 / 60.0);
    assert_no_steady_state_allocation("LayoutSystem (50 panels x 8 children)", measured);
}

// ── The 2026-09-06 `src/ui` review's allocation rows ──────────────────────────────────────────

/// A world `UiSystem` will actually run in: an `InputState` and a `ViewportSize`, without which
/// `run` returns on its first two lines. No `UiQueue`/`TextQueue` — queue *growth* is not what is
/// being measured here, and leaving them out keeps the reading to what the passes themselves do.
fn ui_world(labels: usize) -> World {
    let mut world = World::new();
    world.insert_resource(ViewportSize::new(800, 600));
    world.insert_resource(InputState::default());
    for i in 0..labels {
        let e = world.spawn();
        world.add_component(e, UiNode::new(0.0, i as f32 * 24.0, 200.0, 20.0));
        world.add_component(e, Label::new(format!("row {i}")));
    }
    world
}

/// `UiSystem` was measured nowhere at all (`rg -c UiSystem tests/per_frame_alloc.rs` → no matches)
/// until the 2026-09-06 `src/ui` review, which measured **n=0 → 0 · n=1 → 3 · n=10 → 16 · n=50 →
/// 60 (9,210 bytes)**.
///
/// Two terms hid in that: a **fixed** cost of three `Vec`s from `UiOutput::default()` every frame,
/// which is `src/ui`'s to fix and v0.157.0 did, and a **per-widget** cost of one `String` per
/// `DrawText` — a renderer-API cost (`DrawText.text: String`) that every text-drawing pass in the
/// engine pays, and not a widget pass's to answer for.
///
/// So this asserts **exactly one allocation per drawn text and not one more**, which is sharp
/// enough to see the fixed term come back: reverting the `UiOutput` reuse reads 13 and 55 against
/// the 10 and 50 below (6,434 bytes against 290), because three `Vec`s regrow from empty every
/// frame.
#[test]
fn ui_system_steady_state_allocates_only_per_drawn_text() {
    let mut empty = ui_world(0);
    let mut system = UiSystem::default();
    let measured = steady_state_frame(&mut system, &mut empty, 1.0 / 60.0);
    assert_no_steady_state_allocation("UiSystem (no widgets)", measured);

    // Control for that zero — it is also what an early return reads. Ten labels must cost ten
    // Strings, which both proves the passes ran and pins the fixed term at nothing.
    for n in [10, 50] {
        let mut world = ui_world(n);
        let mut system = UiSystem::default();
        let (allocs, bytes) = steady_state_frame(&mut system, &mut world, 1.0 / 60.0);
        assert_eq!(
            allocs, n,
            "{n} labels must cost exactly {n} allocations — one owned String per DrawText, and no \
             per-frame UiOutput buffers — but measured {allocs} ({bytes} bytes)"
        );
    }
}

/// `focus_pass` walked every `TextInput` in the world into a **fresh** `Vec` each frame, to clear
/// `focused` on the ones outside the focusable list. `focus_scratch` is still borrowed as that
/// list at the time, so v0.157.0's fix is a second scratch buffer rather than a reuse.
///
/// Measured as a delta, not against zero: a `UiSystem` frame allocates regardless (one `String`
/// per drawn text, above). The `TextInput`s here are **invisible**, so they draw nothing and are
/// not focusable — the only per-frame cost they can add is the walk this row is about.
#[test]
fn focus_pass_does_not_allocate_per_text_input() {
    fn frame_cost(hidden_inputs: usize) -> (usize, usize) {
        let mut world = World::new();
        world.insert_resource(ViewportSize::new(800, 600));
        world.insert_resource(InputState::default());
        // One visible focusable, so the pass takes the main path rather than its empty-list
        // branch — the branch a hidden-only world would exercise.
        let b = world.spawn();
        world.add_component(b, UiNode::new(0.0, 0.0, 100.0, 30.0));
        world.add_component(b, Button::new("ok"));
        for _ in 0..hidden_inputs {
            let e = world.spawn();
            let mut node = UiNode::new(0.0, 0.0, 100.0, 30.0);
            node.visible = false;
            world.add_component(e, node);
            world.add_component(e, TextInput::new(""));
        }
        let mut system = UiSystem::default();
        steady_state_frame(&mut system, &mut world, 1.0 / 60.0)
    }

    let none = frame_cost(0);
    let many = frame_cost(200);
    assert_eq!(
        none.0, many.0,
        "200 invisible TextInputs must cost the same steady-state frame as none: {} vs {} \
         allocations ({} vs {} bytes)",
        none.0, many.0, none.1, many.1
    );
}

// ── v0.150.0's four remaining unmeasured claims ────────────────────────────────────────────────
//
// v0.150.0 claimed six systems stopped allocating per frame. By v0.150.5 two had been genuinely
// measured — `HierarchySystem` and `LocalizationSystem`, **both still allocating**, fixed properly —
// and `TilemapSystem` had been *reported* clean by a test that turned out to hold no `Tilemap` at
// all. These four close the set: the three nobody had touched, plus the tilemap claim measured
// against a map for the first time.
//
// **Every zero below carries a positive control in the same test.** Zero allocations is also what
// a system that bailed on its first line reads — a missing `Events` resource, a query that matched
// nothing — so each test proves the instrument sees *this* system allocate once the path under
// measurement is genuinely entered. Without that a "steady state is clean" assertion is the
// vacuous kind #456 found in `decode_valid_png_returns_rgba`: it passes because nothing ran.

/// A binding table with `tags` entries, big enough that cloning it is unmissable against a
/// zero-allocation frame.
fn anim_effect_bindings(tags: usize) -> AnimEffectBindings {
    let mut b = AnimEffectBindings::default();
    for i in 0..tags {
        b.bindings.insert(
            format!("tag{i}"),
            vec![Effect::Flash {
                color: (1.0, 1.0, 1.0, 1.0),
                secs: 0.1,
            }],
        );
    }
    b
}

/// `AnimEffectSystem` snapshots the event bus **before** touching the registry, so a frame with no
/// animation events must not deep-clone the binding table. v0.150.0 made that reordering; nothing
/// had measured it.
#[test]
fn anim_effect_system_idle_frame_does_not_allocate() {
    let mut world = World::new();
    world.insert_resource(Events::<AnimationEvent>::default());
    let mut reg = AnimEffectRegistry::default();
    reg.insert("fx", anim_effect_bindings(64));
    world.insert_resource(reg);

    let actor = world.spawn();
    world.add_component(actor, Transform::default());
    world.add_component(actor, Sprite::default());

    let mut system = AnimEffectSystem::new("fx");
    let measured = steady_state_frame(&mut system, &mut world, 1.0 / 60.0);
    assert_no_steady_state_allocation("AnimEffectSystem (no events)", measured);

    // The control. `run` returns early in two places that both read zero: a missing
    // `Events<AnimationEvent>` resource (line 1) and an empty queue (line 2). Only the second is
    // the claim, so drive one event through and require the frame to cost something — that is what
    // distinguishes "the fast path works" from "the fixture never reached the system".
    world
        .resource_mut::<Events<AnimationEvent>>()
        .unwrap()
        .send(AnimationEvent {
            entity: actor,
            clip: 0,
            frame: 1,
            tag: "tag0".to_string(),
        });
    let (allocs, _) = measure(|| system.run(&mut world, 1.0 / 60.0));
    assert!(
        allocs > 0,
        "AnimEffectSystem read 0 allocations on a frame WITH an event — the table clone should be \
         visible here, so the zero above proves nothing about the fast path"
    );
    assert!(
        world.get::<HitFlash>(actor).is_some(),
        "the control event did not apply its effect, so the measured frame was not this system \
         doing its job"
    );
}

/// The zone half of the same claim, same shape: snapshot the bus, return before the registry clone.
#[test]
fn zone_effect_system_idle_frame_does_not_allocate() {
    let mut world = World::new();
    world.insert_resource(Events::<ZoneEvent>::default());
    let mut bindings = ZoneEffectBindings::default();
    for i in 0..64 {
        bindings.bindings.insert(
            format!("tag{i}"),
            vec![ZoneEffectRule {
                on: ZonePhase::Entered,
                effect: Effect::Flash {
                    color: (1.0, 0.3, 0.3, 1.0),
                    secs: 0.25,
                },
            }],
        );
    }
    let mut reg = ZoneEffectRegistry::default();
    reg.insert("fx", bindings);
    world.insert_resource(reg);

    let zone = world.spawn();
    world.add_component(zone, Transform::default());
    world.add_component(zone, Tag("tag0".to_string()));
    let entrant = world.spawn();
    world.add_component(entrant, Transform::default());
    world.add_component(entrant, Sprite::default());

    let mut system = ZoneEffectSystem::new("fx");
    let measured = steady_state_frame(&mut system, &mut world, 1.0 / 60.0);
    assert_no_steady_state_allocation("ZoneEffectSystem (no events)", measured);

    // Control, as above.
    world
        .resource_mut::<Events<ZoneEvent>>()
        .unwrap()
        .send(ZoneEvent::Entered {
            zone,
            other: entrant,
        });
    let (allocs, _) = measure(|| system.run(&mut world, 1.0 / 60.0));
    assert!(
        allocs > 0,
        "ZoneEffectSystem read 0 allocations on a frame WITH an event — the zero above proves \
         nothing about the fast path"
    );
    assert!(
        world.get::<HitFlash>(entrant).is_some(),
        "the control event did not apply its effect, so the measured frame was not this system \
         doing its job"
    );
}

/// A locale table with `entries` translations — the thing `DialogueSystem` must not clone.
fn locale_with(entries: usize) -> LocaleResource {
    let mut translations = std::collections::HashMap::new();
    for i in 0..entries {
        translations.insert(format!("key.{i}"), format!("translated string number {i}"));
    }
    let mut locale = LocaleResource::new("en");
    locale.insert_locale(
        "en",
        LocaleData {
            translations,
            ..Default::default()
        },
    );
    locale
}

/// One steady-state frame of `DialogueSystem` over a single box, as an allocation count.
///
/// The render queues (`TextQueue` / `UiImageQueue`) are deliberately absent: an `App` clears them
/// every frame and nothing here can (`TextQueue::items` is `pub(super)`), so leaving them in would
/// add amortized `Vec`-growth noise to a differential that is about step 0.
fn dialogue_frame_allocs(locale_entries: usize, localized: bool) -> usize {
    let mut world = World::new();
    world.insert_resource(locale_with(locale_entries));
    world.insert_resource(DialogueStyle::default());
    let e = world.spawn();
    if localized {
        world.add_component(e, DialogueBox::localized("key.0", ["key.1", "key.2"]));
    } else {
        world.add_component(e, DialogueBox::new("Guide", ["a literal line", "and more"]));
    }
    let mut system = DialogueSystem;
    steady_state_frame(&mut system, &mut world, 1.0 / 60.0).0
}

/// `DialogueSystem` guards its `LocaleResource` clone on a box that actually has keys to resolve.
/// `LocaleResource` owns **every translated string in the game**, so before v0.150.0 a game with no
/// localized dialogue — or no dialogue on screen — still deep-cloned the whole table 60 times a
/// second.
///
/// This is a **differential** measurement, not a zero: `DialogueSystem` legitimately allocates on a
/// frame with a visible box (it gathers speaker/body/choice strings to release the query borrow
/// before writing the queues). A blanket zero is therefore unreachable without changing behaviour,
/// and asserting one would only invite someone to loosen it. What the claim actually says is that
/// the cost does not depend on the size of the locale table — which is exactly what two runs
/// differing *only* in table size can settle.
#[test]
fn dialogue_system_frame_cost_is_independent_of_locale_table_size() {
    let empty = dialogue_frame_allocs(0, false);
    let large = dialogue_frame_allocs(400, false);
    assert_eq!(
        empty, large,
        "a literal DialogueBox cost {empty} allocations against an empty locale table and {large} \
         against a 400-entry one — the table is being cloned on frames no box could use it"
    );

    // The control: with a *localized* box the table size must show through, or the assertion above
    // is measuring an instrument that cannot see a locale clone in the first place.
    let empty_localized = dialogue_frame_allocs(0, true);
    let large_localized = dialogue_frame_allocs(400, true);
    assert!(
        large_localized > empty_localized,
        "a localized DialogueBox cost {empty_localized} allocations against an empty locale table \
         and {large_localized} against a 400-entry one — if the table size does not show up HERE, \
         this test cannot see a locale clone at all and the equality above is vacuous"
    );
}

/// The tilemap claim, on a tilemap.
///
/// ⚠️ `tilemap_system_steady_state_does_not_allocate` above measures a world with **no `Tilemap`
/// in it**, so it reads zero without ever reaching the grid clone it was written to guard. This is
/// the first measurement of the claim on a populated map, and of the non-idle half: v0.150.0 moved
/// the generation/dims check in **front** of the clone, and a fast path that swallowed a real edit
/// would look identical to a working one from the idle side.
#[test]
fn tilemap_system_edit_frame_works_and_the_next_frame_is_idle_again() {
    let mut world = World::new();
    let map = world.spawn();
    // One empty cell, so the edit below spawns a tile entity — an ECS-visible proof the edit was
    // processed rather than skipped.
    let mut tiles = vec![vec![1u32; 20]; 20];
    tiles[0][0] = 0;
    world.add_component(
        map,
        Tilemap::new(
            TilemapAtlas::new("atlas.png", 4, 4),
            tiles,
            16.0,
            Vec2::ZERO,
        ),
    );

    let mut system = TilemapSystem::new();
    let idle = steady_state_frame(&mut system, &mut world, 1.0 / 60.0);
    assert_no_steady_state_allocation("TilemapSystem (populated, idle)", idle);
    let tiles_before = world.query::<UvRect>().count();
    assert_eq!(tiles_before, 399, "the fixture should have built 399 tiles");

    // The edit frame. It is allowed to allocate — an edit is not a steady-state frame — but it must
    // do the work, and that is the half the reordering could have broken.
    world.get_mut::<Tilemap>(map).unwrap().set_tile(0, 0, 1);
    let (edit_allocs, _) = measure(|| system.run(&mut world, 1.0 / 60.0));
    assert_eq!(
        world.query::<UvRect>().count(),
        tiles_before + 1,
        "the edited cell did not spawn a tile — the generation/dims fast path in front of the grid \
         clone swallowed a real change"
    );
    assert!(
        edit_allocs > 0,
        "an edit frame read 0 allocations, so this fixture cannot tell a working fast path from a \
         system that never runs"
    );

    // And it converges: the view's cached generation was updated, so an edited tilemap does not
    // keep re-cloning its grid for the rest of the session.
    let settled = steady_state_frame(&mut system, &mut world, 1.0 / 60.0);
    assert_no_steady_state_allocation("TilemapSystem (frames after an edit)", settled);
}

/// The **real** per-frame sequence, which the system-only tests above do not cover.
///
/// `App` calls `World::clear_change_tracking()` at the start of every frame. That used to
/// `HashMap::clear` the per-entity sets — dropping them — so every entity that changed last frame
/// paid a fresh `HashSet` to be recorded again this frame. `HierarchySystem` writes
/// `GlobalTransform` for **every** entity with a `Transform`, so that was a per-entity allocation
/// per frame in the one built-in every game is forced to register, and no system-only test could
/// see it: without the `clear`, the entry survives and the cost vanishes.
///
/// Measured before the fix: 200 allocations per frame for 200 entities, on top of the 200
/// `Box<GlobalTransform>` the write itself was doing.
#[test]
fn a_full_frame_including_change_tracking_reset_does_not_allocate() {
    let mut world = World::new();
    for i in 0..200 {
        let e = world.spawn();
        world.add_component(
            e,
            Transform {
                position: Vec2::new(i as f32, 0.0),
                ..Default::default()
            },
        );
    }
    let mut system = HierarchySystem::default();

    // A frame is: reset tracking, then run the systems.
    let frame = |world: &mut World, system: &mut HierarchySystem| {
        world.clear_change_tracking();
        system.run(world, 1.0 / 60.0);
    };
    for _ in 0..WARMUP_FRAMES {
        frame(&mut world, &mut system);
    }
    let first = measure(|| frame(&mut world, &mut system));
    let second = measure(|| frame(&mut world, &mut system));
    let worst = if first.0 >= second.0 { first } else { second };
    assert_no_steady_state_allocation("clear_change_tracking + HierarchySystem", worst);
}

// ── Archetype transitions ─────────────────────────────────────────────────────────────────────
//
// The one per-frame path `steady_state_frame` structurally cannot see. It measures frames where
// nothing changes archetype; every allocation below happens *because* something does. A game that
// spawns — bullets, particles-as-entities, enemies — pays this on live frames, and until now
// nothing in this file would have noticed it growing.

// The `f32` is load-bearing, not filler: a zero-sized component would make `Box::new` skip its
// allocation entirely and the measurement would stop resembling a real component. `dead_code` is
// allowed for the same reason `src/ecs/world/tests.rs` allows it — the field exists to give the
// type a size, and the tests below assert on component *presence*, not on the value.
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct T1(f32);
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct T2(f32);
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct T3(f32);
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct T4(f32);
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct T5(f32);
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct T6(f32);
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct T7(f32);
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct T8(f32);

fn add_nth(world: &mut World, e: Entity, n: usize) {
    match n {
        1 => world.add_component(e, T1(0.0)),
        2 => world.add_component(e, T2(0.0)),
        3 => world.add_component(e, T3(0.0)),
        4 => world.add_component(e, T4(0.0)),
        5 => world.add_component(e, T5(0.0)),
        6 => world.add_component(e, T6(0.0)),
        7 => world.add_component(e, T7(0.0)),
        _ => world.add_component(e, T8(0.0)),
    }
}

/// Spawn `count` entities, each built up to `width` components one `add_component` at a time —
/// the only way an entity can be assembled (there is no bundle spawn), so every step past the
/// first is an archetype transition.
fn build_entities(world: &mut World, count: usize, width: usize) -> (usize, usize) {
    measure(|| {
        for _ in 0..count {
            let e = world.spawn();
            for n in 1..=width {
                add_nth(world, e, n);
            }
        }
    })
}

/// Allocations per *component added*, averaged over `BATCH` entities of the given width.
///
/// Averaging is not cosmetic. A single transition's reading is dominated by whichever archetype
/// column `Vec` happened to double on that push — measured 7 allocations for the 256th entity and
/// **17** for the 257th, same operation. Amortising over a batch turns that into the ~0 per
/// transition it actually is and leaves `move_entity`'s own temporaries, which is what this test
/// is about. The first batch is discarded so archetypes and their column capacity already exist.
fn allocs_per_component(width: usize) -> f64 {
    const BATCH: usize = 512;
    let mut world = World::new();
    build_entities(&mut world, BATCH, width);
    let (allocs, _) = build_entities(&mut world, BATCH, width);
    allocs as f64 / BATCH as f64 / width as f64
}

/// What `spawn()` alone costs, per entity — allocations and bytes.
///
/// ⚠️ **This is what the two ratio tests below have to subtract to mean what they say.**
/// `build_entities` measures one `spawn()` plus `width` transitions and divides by `width`, so the
/// fixed spawn cost enters every reading as `spawn / width` — a term that *shrinks* as the entity
/// widens. A wide entity therefore reads cheaper per component than a narrow one before
/// `move_entity` is measured at all, and that structural discount was being spent out of the same
/// allowance the assertion offers for real regressions.
///
/// Same warm-up discipline as the measurements it corrects: the first batch is discarded so the
/// entity table and the empty archetype already have capacity.
fn spawn_baseline() -> (f64, f64) {
    const BATCH: usize = 512;
    let mut world = World::new();
    let spawn_batch = |w: &mut World| {
        measure(|| {
            for _ in 0..BATCH {
                w.spawn();
            }
        })
    };
    spawn_batch(&mut world);
    let (allocs, bytes) = spawn_batch(&mut world);
    (allocs as f64 / BATCH as f64, bytes as f64 / BATCH as f64)
}

/// Allocations per component of the **transitions only**, with the per-entity `spawn()` cost
/// removed. This is the quantity the width-scaling claim is actually about.
fn transition_allocs_per_component(width: usize) -> f64 {
    const BATCH: usize = 512;
    let mut world = World::new();
    build_entities(&mut world, BATCH, width);
    let (allocs, _) = build_entities(&mut world, BATCH, width);
    let (spawn_allocs, _) = spawn_baseline();
    (allocs as f64 / BATCH as f64 - spawn_allocs) / width as f64
}

/// **An archetype transition must not get more expensive as the entity widens.**
///
/// `move_entity` cloned the source *and* destination `type_set` and built a fresh `HashMap` of
/// the extracted components on every transition, so assembling an N-component entity re-copied
/// the whole signature N times — O(N²) work to build one entity, and a per-component allocation
/// count that climbed with N:
///
/// | width | allocs/entity | per component | after v0.152.5 |
/// |-------|---------------|---------------|----------------|
/// | 2     | 10.02         | 5.01          | 1.51           |
/// | 4     | 23.02         | 5.75          | 1.50           |
/// | 8     | 52.03         | 6.50          | 1.38           |
///
/// Reusing the scratch and taking the two `type_set`s instead of cloning them made the cost flat
/// — an 8-component entity went from 52.03 allocations and 5,160 bytes to 11.03 and 1,076.
///
/// The assertion is the *shape*, not a magic number: a wide entity may not cost meaningfully more
/// per component than a narrow one. An absolute budget would go stale on any unrelated change;
/// this only fails if the per-transition cost starts scaling with width again.
///
/// ⚠️ **Measured with `spawn()` subtracted** — see `spawn_baseline`. Dividing the fixed per-entity
/// spawn cost by `width` handed the wide reading a discount that grew with width, so part of
/// `wide < narrow` was structural and was being paid out of the same allowance this assertion
/// offers for genuine regressions. The test still catches width-scaling either way (it was
/// sabotage-checked before and after), but it now measures the thing it names.
#[test]
fn an_archetype_transition_does_not_get_more_expensive_as_the_entity_widens() {
    let narrow = transition_allocs_per_component(2);
    let wide = transition_allocs_per_component(8);

    // Positive control, two ways. Zero is also what this reads if the path never ran, and a
    // plausible-looking number is also what it reads if `add_component` silently no-opped.
    let mut control = World::new();
    build_entities(&mut control, 1, 8);
    let e = control.entities()[0];
    assert!(
        control.has_component::<T1>(e) && control.has_component::<T8>(e),
        "control failed — the fixture did not actually put components on the entity"
    );
    assert!(
        narrow > 0.5,
        "control failed — a transition must allocate, got {narrow:.2} per component. The \
         measurement is not seeing the work. (The bar is below 1.0 because this is the \
         spawn-subtracted figure; `allocs_per_component` is the one that reads above 1.)"
    );

    assert!(
        wide <= narrow * 1.15,
        "an 8-component entity costs {wide:.2} allocations per component against {narrow:.2} for \
         a 2-component one ({:.0}% more). A transition is re-copying something that scales with \
         the archetype's width — check `move_entity`'s temporaries.",
        (wide / narrow - 1.0) * 100.0
    );
}

/// The ratio test above guards the *shape*; this guards the *constant*.
///
/// A `Vec` clone is one allocation whatever its length, so restoring `move_entity`'s two
/// `type_set` clones — or the throwaway signature `add_component` used to hand
/// `get_or_create_archetype` — adds a fixed cost per transition and leaves the ratio almost
/// untouched. Sabotage-checked, and the three tests split the work cleanly — re-verified
/// 2026-08-24, each figure produced by reinstating the named half in `move_entity`:
///
/// | Reinstated | allocation ratio | bytes ratio | budget |
/// |---|---|---|---|
/// | the width-scaling half (fresh scratch per transition) | **FAILS, +31%** | passes | passes |
/// | the constant halves (both `type_set` clones) | passes | **FAILS, +17%** | passes |
///
/// That is why there are three and not one: a `Vec` clone is **one** allocation whatever its
/// length, so the constant halves are invisible to a per-component *count* and show up only in
/// *bytes*. ⚠️ The bytes half only became able to fail them when `spawn()` was subtracted from
/// both readings — see `spawn_baseline`.
///
/// The ceiling is deliberately loose. Measured 1.38–1.51 depending on width, so 2.5 leaves room
/// for an honest change to cost a little more without a red build, while any of the three
/// reverted allocations puts it over.
#[test]
fn building_an_entity_stays_within_its_per_component_allocation_budget() {
    const CEILING: f64 = 2.5;
    for width in [2usize, 4, 8] {
        let per_component = allocs_per_component(width);
        assert!(
            per_component > 0.5,
            "control failed — width {width} measured {per_component:.2} allocations per \
             component, which is too low to be measuring the work at all"
        );
        assert!(
            per_component <= CEILING,
            "a {width}-component entity costs {per_component:.2} allocations per component, over \
             the {CEILING} ceiling. Something on the archetype-transition path started \
             allocating again — `move_entity`'s temporaries or the signature built by \
             `add_component` / `remove_component`."
        );
    }
}

/// The same claim in bytes, which is where an O(N²) copy shows up first: the counts above grow
/// slowly because a `Vec` clone is one allocation whatever its length, while the bytes it moves
/// are proportional to the width.
#[test]
fn archetype_transition_bytes_do_not_scale_with_entity_width() {
    const BATCH: usize = 512;
    // Spawn-subtracted, for the reason in `spawn_baseline`: the fixed per-entity cost divided
    // by `width` is a discount that grows with width, and it lands on the side the assertion is
    // trying to bound.
    fn bytes_per_component(width: usize) -> f64 {
        let mut world = World::new();
        build_entities(&mut world, BATCH, width);
        let (_, bytes) = build_entities(&mut world, BATCH, width);
        let (_, spawn_bytes) = spawn_baseline();
        (bytes as f64 / BATCH as f64 - spawn_bytes) / width as f64
    }

    let narrow = bytes_per_component(2);
    let wide = bytes_per_component(8);
    assert!(narrow > 0.0, "control failed — no bytes measured at all");
    // The bar is 1.0 — "a wide entity must not cost MORE bytes per component than a narrow one",
    // which is literally what this test is named for, rather than a tuned tolerance.
    //
    // ⚠️ **It is reachable only because `spawn()` is subtracted above.** `spawn` costs a flat 188
    // bytes per entity, and dividing that by `width` handed the wide reading a discount that grew
    // with width. On the raw figures the healthy ratio is 0.506 and the ratio with both `type_set`
    // clones reinstated — the exact bug the message names — is 0.881, so a 1.0 bar would have
    // passed it and the old 1.25 bar was never within reach of failing. Corrected, the same two
    // readings are 0.645 and 1.172, and the bar separates them.
    assert!(
        wide <= narrow,
        "an 8-component entity requests {wide:.0} bytes per component against {narrow:.0} for a \
         2-component one ({:.0}% more). Bytes are where a per-transition copy of the whole \
         signature shows up first.",
        (wide / narrow - 1.0) * 100.0
    );
}

// ── Profiling, network poll, zone effects, trigger zones (v0.170.0) ────────────────────────────

/// The profiler's timing buffer and system names: `step_headless` runs the same schedule loop as
/// a windowed frame. Measured before the fix: 41 allocations per frame with 40 named systems.
#[test]
fn profiling_does_not_allocate_per_frame() {
    struct Noop;
    impl System for Noop {
        fn run(&mut self, _: &mut World, _: f32) {}
        fn name(&self) -> &'static str {
            "Noop"
        }
    }
    let mut app = engine::App::new();
    for _ in 0..40 {
        app.add_system(Noop);
    }
    for _ in 0..WARMUP_FRAMES {
        app.step_headless(1.0 / 60.0);
    }
    // Control: scribble over the names (same length, so restoring them needs no new buffer).
    // Only a measured frame that really records can put them back.
    let recorded = app.world.resource_mut::<engine::ProfilerData>().unwrap();
    for system in recorded.systems.iter_mut().filter(|s| s.name == "Noop") {
        system.name.replace_range(.., "????");
    }
    let measured = measure(|| app.step_headless(1.0 / 60.0));
    let recorded = app.world.resource::<engine::ProfilerData>().unwrap();
    assert_eq!(
        recorded.systems.iter().filter(|s| s.name == "Noop").count(),
        40,
        "control: the measured frame recorded every system"
    );
    assert_no_steady_state_allocation("App::step_headless profiling", measured);
}

/// A frame with network events. The message strings are allocated on the socket thread, which
/// this thread's counter does not see; what is measured is the hand-over to `Events`.
/// Measured before the fix: 1 allocation, 256 bytes, per frame with 8 events.
#[test]
fn network_system_does_not_allocate_on_a_frame_with_events() {
    use engine::{NetworkClient, NetworkEvent, NetworkSystem};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let (tx, rx) = std::sync::mpsc::channel::<usize>();
    let (queued_tx, queued) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let stream = listener.accept().unwrap().0;
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        while let Ok(n) = rx.recv() {
            for _ in 0..n {
                ws.send(tungstenite::Message::text("x")).unwrap();
            }
            // The client reads frames in order and queues each message before reading the next,
            // so its pong proves all `n` are in the receive queue.
            ws.send(tungstenite::Message::Ping(Default::default()))
                .unwrap();
            while !ws.read().unwrap().is_pong() {}
            queued_tx.send(()).unwrap();
        }
    });
    let mut world = World::new();
    world.insert_resource(NetworkClient::connect(&url));
    world.insert_resource(Events::<NetworkEvent>::default());
    let mut system = NetworkSystem::new();

    let mut worst = (0, 0);
    for round in 0..WARMUP_FRAMES + 2 {
        tx.send(8).unwrap();
        queued
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the client never answered the ping");
        let measured = measure(|| system.run(&mut world, 1.0 / 60.0));
        let bus = world.resource_mut::<Events<NetworkEvent>>().unwrap();
        let messages = bus
            .read()
            .iter()
            .filter(|e| matches!(e, NetworkEvent::TextMessage(_)))
            .count();
        bus.flush();
        if round >= WARMUP_FRAMES {
            assert_eq!(
                messages, 8,
                "control: the frame under measurement had events"
            );
            worst = worst.max(measured);
        }
    }
    drop(tx);
    server.join().unwrap();
    assert_no_steady_state_allocation("NetworkSystem (8 events)", worst);
}

/// `Stayed` fires every frame while anyone is inside. Measured before the fix with 64 tags:
/// 131 allocations / 9,686 bytes per frame — a deep copy of the table, even with no `Stayed` rule.
#[test]
fn zone_effect_system_stayed_frame_does_not_copy_the_table() {
    fn frame(on: ZonePhase) -> ((usize, usize), bool) {
        let mut world = World::new();
        world.insert_resource(Events::<ZoneEvent>::default());
        let mut bindings = ZoneEffectBindings::default();
        for i in 0..64 {
            let effect = Effect::Flash {
                color: (1.0, 1.0, 1.0, 1.0),
                secs: 0.1,
            };
            bindings
                .bindings
                .insert(format!("tag{i}"), vec![ZoneEffectRule { on, effect }]);
        }
        let mut reg = ZoneEffectRegistry::default();
        reg.insert("fx", bindings);
        world.insert_resource(reg);
        let zone = world.spawn();
        world.add_component(zone, Tag("tag0".to_string()));
        let other = world.spawn();
        world.add_component(other, Sprite::default());
        let bus = world.resource_mut::<Events<ZoneEvent>>().unwrap();
        bus.send(ZoneEvent::Stayed { zone, other });
        let mut system = ZoneEffectSystem::new("fx");
        for _ in 0..WARMUP_FRAMES {
            system.run(&mut world, 1.0 / 60.0);
        }
        let mut worst = (0, 0);
        for _ in 0..2 {
            // Control: only a measured frame that applies the effect restores `secs`.
            if let Some(flash) = world.get_mut::<HitFlash>(other) {
                flash.secs = 9.0;
            }
            worst = worst.max(measure(|| system.run(&mut world, 1.0 / 60.0)));
            if on == ZonePhase::Stayed {
                assert_eq!(world.get::<HitFlash>(other).unwrap().secs, 0.1);
            }
        }
        (worst, world.get::<HitFlash>(other).is_some())
    }

    let (idle, flashed) = frame(ZonePhase::Entered);
    assert!(!flashed);
    assert_no_steady_state_allocation("ZoneEffectSystem (Stayed, no rule for it)", idle);

    // Control: the same frame with a Stayed rule reaches it and applies the effect. The one
    // allocation is re-adding the HitFlash component, not the table.
    let (applied, flashed) = frame(ZonePhase::Stayed);
    assert!(flashed);
    assert_eq!(applied.0, 1, "a Stayed flash cost {applied:?}");
}

/// Ten zones of five, centred in their 128 px grid cells: radius 20 stays inside one cell,
/// radius 200 spans several (with deduplication). Returns the zones' occupants too.
fn zone_world(radius: f32) -> (World, Vec<Entity>) {
    use engine::TriggerZone;

    let mut world = World::new();
    world.insert_resource(Events::<ZoneEvent>::default());
    let mut occupants = Vec::new();
    for z in 0..10 {
        let at = Transform {
            position: Vec2::new(z as f32 * 1024.0 + 64.0, 64.0),
            ..Default::default()
        };
        let zone = world.spawn();
        world.add_component(zone, at.clone());
        world.add_component(zone, TriggerZone::circle(radius));
        for _ in 0..5 {
            let e = world.spawn();
            world.add_component(e, at.clone());
            world.add_component(e, Collider::Circle { radius: 4.0 });
            occupants.push(e);
        }
    }
    (world, occupants)
}

/// Occupied zones, over both query paths. Measured before the fix: 38 allocations / 2,832 bytes
/// (single cell), 68 / 4,312 (several cells).
#[test]
fn trigger_zone_system_steady_state_does_not_allocate() {
    use engine::{CollisionGridSystem, TriggerZoneSystem};

    for radius in [20.0, 200.0] {
        let (mut world, _) = zone_world(radius);
        CollisionGridSystem::new(128.0).run(&mut world, 0.0);
        let mut system = TriggerZoneSystem::default();
        let mut worst = (0, 0);
        for frame in 0..WARMUP_FRAMES + 2 {
            let measured = measure(|| system.run(&mut world, 1.0 / 60.0));
            let bus = world.resource_mut::<Events<ZoneEvent>>().unwrap();
            if frame >= WARMUP_FRAMES {
                let stayed = bus
                    .read()
                    .iter()
                    .filter(|e| matches!(e, ZoneEvent::Stayed { .. }))
                    .count();
                assert_eq!(stayed, 50, "control: every occupant stayed");
                worst = worst.max(measured);
            }
            bus.flush();
        }
        assert_no_steady_state_allocation("TriggerZoneSystem", worst);
    }
}

/// Everyone walks out of every zone and back in, over and over: an emptied zone keeps its
/// buffers. The grid rebuild between frames is outside the measurement.
#[test]
fn trigger_zone_system_does_not_allocate_when_occupants_leave_and_return() {
    use engine::{CollisionGridSystem, TriggerZoneSystem};

    for radius in [20.0, 200.0] {
        let (mut world, occupants) = zone_world(radius);
        let mut grid = CollisionGridSystem::new(128.0);
        let mut system = TriggerZoneSystem::default();
        let mut worst = (0, 0);
        for frame in 0..12 {
            let inside = frame % 2 == 0;
            for &e in &occupants {
                let y = if inside { 64.0 } else { 5000.0 };
                world.get_mut::<Transform>(e).unwrap().position.y = y;
            }
            grid.run(&mut world, 0.0);
            let measured = measure(|| system.run(&mut world, 1.0 / 60.0));
            let bus = world.resource_mut::<Events<ZoneEvent>>().unwrap();
            let changed = bus
                .read()
                .iter()
                .filter(|e| match e {
                    ZoneEvent::Entered { .. } => inside,
                    ZoneEvent::Exited { .. } => !inside,
                    ZoneEvent::Stayed { .. } => false,
                })
                .count();
            assert_eq!(changed, 50, "control: everyone crossed on frame {frame}");
            bus.flush();
            if frame >= 6 {
                worst = worst.max(measured);
            }
        }
        assert_no_steady_state_allocation("TriggerZoneSystem (leave and return)", worst);
    }
}

// ── Backlog groups 6-9 (v0.171.0) ─────────────────────────────────────────────────────────────

/// What `App` does between two frames: change tracking is emptied (keeping its capacity), so a
/// system that records its writes is measured the way a game pays for them.
///
/// `shake` runs just before each measured frame and puts the outputs somewhere the system would
/// never leave them; `check` runs just after and requires them back. So a zero cannot come from
/// a frame that did nothing while the warm-up's results still sat there.
fn framed_worst(
    system: &mut dyn System,
    world: &mut World,
    mut shake: impl FnMut(&mut World),
    mut check: impl FnMut(&World),
) -> (usize, usize) {
    let mut worst = (0, 0);
    for frame in 0..WARMUP_FRAMES + 2 {
        world.clear_change_tracking();
        let measuring = frame >= WARMUP_FRAMES;
        if measuring {
            shake(world);
        }
        let measured = measure(|| system.run(world, 1.0 / 60.0));
        if measuring {
            check(world);
            worst = worst.max(measured);
        }
    }
    worst
}

/// Measured before the fix with 100 cells: one `Vec` per frame.
#[test]
fn animated_tile_system_does_not_allocate() {
    use engine::{AnimatedTileCell, AnimatedTileSystem};

    let mut world = World::new();
    let uvs: Vec<UvRect> = (0..4)
        .map(|i| UvRect::new(i as f32 * 0.25, 0.0, 0.25, 1.0))
        .collect();
    let mut cells = Vec::new();
    for _ in 0..100 {
        let e = world.spawn();
        // One frame per tick, so every measured frame writes a different UV.
        world.add_component(e, AnimatedTileCell::new(uvs.clone(), 1.0 / 60.0, 0.0));
        world.add_component(e, UvRect::FULL);
        cells.push(e);
    }
    let second = uvs[1];
    // A cell with no `UvRect` still has its clock advanced.
    let bare = world.spawn();
    world.add_component(bare, AnimatedTileCell::new(uvs, 10.0, 0.0));
    let mut system = AnimatedTileSystem::new();
    let sentinel = UvRect::new(9.0, 9.0, 9.0, 9.0);
    let shake = |world: &mut World| {
        for &e in &cells {
            *world.get_mut::<UvRect>(e).unwrap() = sentinel;
            world.get_mut::<AnimatedTileCell>(e).unwrap().elapsed = 0.0;
        }
        if let Some(cell) = world.get_mut::<AnimatedTileCell>(bare) {
            cell.elapsed = 1.0;
        }
    };
    let check = |world: &World| {
        for &e in &cells {
            // One frame on from `elapsed = 0`.
            assert_eq!(*world.get::<UvRect>(e).unwrap(), second);
        }
        if let Some(cell) = world.get::<AnimatedTileCell>(bare) {
            assert_eq!(cell.elapsed, 1.0 + 1.0 / 60.0);
        }
    };
    let measured = framed_worst(&mut system, &mut world, shake, check);
    // The one allocation left is the list of cells without a `UvRect` — here, the one above.
    assert_eq!(measured.0, 1, "one bare cell: {measured:?}");
    world.despawn(bare);
    let measured = framed_worst(&mut system, &mut world, shake, check);
    assert_no_steady_state_allocation("AnimatedTileSystem", measured);
}

struct Spin(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl engine::BehaviorNode for Spin {
    fn tick(&mut self, _: &mut World, _: Entity, _: f32) -> engine::BehaviorStatus {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        engine::BehaviorStatus::Running
    }
}

/// Accepted: the take → tick → re-add idiom boxes each tree once per frame.
#[test]
fn behavior_system_costs_one_box_per_tree_and_one_list() {
    use engine::{BehaviorSystem, BehaviorTree};

    for n in [10, 100] {
        let ticks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut world = World::new();
        for _ in 0..n {
            let e = world.spawn();
            world.add_component(e, BehaviorTree::new(Box::new(Spin(ticks.clone()))));
        }
        let measured = framed_worst(&mut BehaviorSystem, &mut world, |_| {}, |_| {});
        assert_eq!(
            ticks.load(std::sync::atomic::Ordering::Relaxed),
            n * (WARMUP_FRAMES + 2)
        );
        eprintln!("behavior n={n}: {measured:?}");
        assert!(measured.0 > n && measured.0 <= n + 8, "n={n}: {measured:?}");
    }
}

/// Before the fix every frame cloned `DialogueStyle` and all of `DialogueVars`, box or not, and
/// a drawn box copied its hint and choice labels twice.
///
/// What is left is one owned `String` per drawn text (`DrawText.text`) and the one list they are
/// gathered into.
#[test]
fn dialogue_system_does_not_clone_style_or_vars() {
    use engine::{DialogueChoice, DialogueVars, TextQueue};

    #[derive(Clone, Copy)]
    enum Shown {
        Nothing,
        Finished,
        Typing,
        Full,
        Choosing,
    }
    const LINE: &str = "a line long enough that the typewriter is still busy after the few \
                        frames this test runs, so the body keeps being cut from it";

    fn frame(vars: usize, shown: Shown) -> (usize, usize) {
        let mut world = World::new();
        world.insert_resource(DialogueStyle::default());
        world.insert_resource(TextQueue::default());
        let mut store = DialogueVars::new();
        for i in 0..vars {
            store.set_bool(format!("flag{i}"), true);
        }
        world.insert_resource(store);
        if !matches!(shown, Shown::Nothing) {
            let e = world.spawn();
            let mut d = DialogueBox::new("Guide", [LINE]);
            match shown {
                Shown::Finished => {
                    while !d.is_finished() {
                        d.advance();
                    }
                }
                Shown::Full => d.advance(),
                Shown::Choosing => {
                    d = d.with_choices(
                        0,
                        [DialogueChoice::new("Yes", 0), DialogueChoice::new("No", 0)],
                    );
                    d.advance();
                }
                Shown::Nothing | Shown::Typing => {}
            }
            world.add_component(e, d);
        }
        let mut system = DialogueSystem;
        let mut worst = (0, 0);
        for round in 0..WARMUP_FRAMES + 2 {
            // Cleared as the renderer does, so every measured frame has to fill it again.
            world.resource_mut::<TextQueue>().unwrap().clear();
            let measured = measure(|| system.run(&mut world, 1.0 / 60.0));
            let texts: Vec<&str> = world
                .resource::<TextQueue>()
                .unwrap()
                .iter()
                .map(|t| t.text.as_str())
                .collect();
            match shown {
                Shown::Nothing | Shown::Finished => assert!(texts.is_empty(), "{texts:?}"),
                Shown::Typing => {
                    assert_eq!(texts.len(), 2, "{texts:?}");
                    assert_eq!(texts[0], "Guide");
                    assert!(LINE.starts_with(texts[1]) && texts[1].len() < LINE.len());
                }
                Shown::Full => {
                    let hint = DialogueStyle::default().hint_label;
                    assert_eq!(texts, ["Guide", LINE, hint.as_str()]);
                }
                Shown::Choosing => assert_eq!(texts, ["Guide", LINE, "1. Yes", "2. No"]),
            }
            if round >= WARMUP_FRAMES {
                worst = worst.max(measured);
            }
        }
        worst
    }

    let (none, finished) = (frame(400, Shown::Nothing), frame(400, Shown::Finished));
    let (typing, full) = (frame(400, Shown::Typing), frame(400, Shown::Full));
    let choosing = frame(400, Shown::Choosing);
    eprintln!(
        "dialogue none={none:?} finished={finished:?} typing={typing:?} full={full:?} \
         choosing={choosing:?}"
    );
    assert_no_steady_state_allocation("DialogueSystem (no box)", none);
    assert_no_steady_state_allocation("DialogueSystem (finished box)", finished);
    assert_eq!(
        typing,
        frame(0, Shown::Typing),
        "the variables must not be copied"
    );
    // The list, then speaker + body (+ hint | + two numbered choices).
    assert_eq!((typing.0, full.0, choosing.0), (3, 4, 5));
}

/// Before the fix: three boxed components per animated entity per frame.
#[test]
fn animation_system_does_not_allocate_per_entity() {
    use engine::{AnimationClip, AnimationPlayer, AnimationSystem, BlendUv, BlendWeight};

    let mut world = World::new();
    let frames = vec![
        UvRect::new(0.0, 0.0, 0.5, 1.0),
        UvRect::new(0.5, 0.0, 0.5, 1.0),
    ];
    let mut actors = Vec::new();
    for _ in 0..100 {
        let e = world.spawn();
        world.add_component(
            e,
            AnimationPlayer::new(vec![AnimationClip {
                frames: frames.clone(),
                fps: 60.0,
                looping: true,
            }]),
        );
        actors.push(e);
    }
    let mut system = AnimationSystem::new();
    let sentinel = UvRect::new(9.0, 9.0, 9.0, 9.0);
    let measured = framed_worst(
        &mut system,
        &mut world,
        |world| {
            for &e in &actors {
                *world.get_mut::<UvRect>(e).unwrap() = sentinel;
                *world.get_mut::<BlendWeight>(e).unwrap() = BlendWeight(9.0);
                world.get_mut::<BlendUv>(e).unwrap().to = sentinel;
            }
        },
        |world| {
            for &e in &actors {
                let uv = world.get::<AnimationPlayer>(e).unwrap().current_uv();
                assert_eq!(*world.get::<UvRect>(e).unwrap(), uv);
                assert_eq!(world.get::<BlendWeight>(e), Some(&BlendWeight(1.0)));
                assert_eq!(world.get::<BlendUv>(e).unwrap().to, uv);
            }
            // The writes are still reported, as the replacing `add_component` did.
            assert_eq!(world.query_changed::<UvRect>().count(), 100);
            assert_eq!(world.query_changed::<BlendWeight>().count(), 100);
            assert_eq!(world.query_changed::<BlendUv>().count(), 100);
        },
    );
    eprintln!("animation: {measured:?}");
    assert_no_steady_state_allocation("AnimationSystem (100 players)", measured);
}

/// Before the fix: a list, then a box per timeline per frame.
#[test]
fn timeline_system_does_not_allocate_per_entity() {
    use engine::{Timeline, TimelineSystem};

    for n in [10, 100] {
        let mut world = World::new();
        let mut actors = Vec::new();
        for _ in 0..n {
            let e = world.spawn();
            let mut tl = Timeline::new(100.0);
            tl.position.add(0.0, Vec2::ZERO, engine::Easing::Linear);
            tl.position
                .add(100.0, Vec2::new(100.0, 0.0), engine::Easing::Linear);
            world.add_component(e, tl);
            world.add_component(e, Transform::default());
            actors.push(e);
        }
        let measured = framed_worst(
            &mut TimelineSystem,
            &mut world,
            |world| {
                for &e in &actors {
                    world.get_mut::<Transform>(e).unwrap().position.x = -1000.0;
                }
            },
            |world| {
                for &e in &actors {
                    // The track runs 0→100 over 100 s, so x is the playhead's time.
                    let time = world.get::<Timeline>(e).unwrap().time;
                    let x = world.get::<Transform>(e).unwrap().position.x;
                    assert!(time > 0.0 && (x - time).abs() < 1e-4, "x={x} time={time}");
                }
                assert_eq!(world.query_changed::<Timeline>().count(), n);
            },
        );
        eprintln!("timeline n={n}: {measured:?}");
        // The entity list, grown by doubling.
        assert!(measured.0 > 0 && measured.0 <= 6, "n={n}: {measured:?}");
    }
}

/// Before the fix: a list, then a sample `Vec` per animator per frame.
#[test]
fn skeletal_system_does_not_allocate_per_animator() {
    use engine::{
        BoneKeyframe, BoneTrack, SkeletalAnimationSystem, SkeletalAnimator, SkeletalClip,
    };

    for n in [10, 100] {
        let mut world = World::new();
        let mut bones = Vec::new();
        for _ in 0..n {
            let mut map = std::collections::HashMap::new();
            let mut tracks = Vec::new();
            for name in ["a", "b", "c", "d"] {
                let bone = world.spawn();
                world.add_component(bone, Transform::default());
                map.insert(name.to_string(), bone);
                bones.push(bone);
                let key = |time: f32| BoneKeyframe {
                    time,
                    position: Vec2::new(time, 0.0),
                    rotation: 0.0,
                    scale: Vec2::ONE,
                };
                tracks.push(BoneTrack {
                    bone: name.to_string(),
                    keys: vec![key(0.0), key(100.0)],
                });
            }
            let clip = SkeletalClip {
                name: "walk".into(),
                duration: 100.0,
                looping: true,
                tracks,
            };
            let root = world.spawn();
            world.add_component(root, SkeletalAnimator::new(vec![clip], map));
        }
        let mut system = SkeletalAnimationSystem;
        let measured = framed_worst(
            &mut system,
            &mut world,
            |world| {
                for &bone in &bones {
                    world.get_mut::<Transform>(bone).unwrap().position.x = -1000.0;
                }
            },
            |world| {
                let (_, anim) = world.query::<SkeletalAnimator>().next().unwrap();
                for &bone in &bones {
                    // Keys run 0→100 over 100 s, so x is the playhead's time.
                    let x = world.get::<Transform>(bone).unwrap().position.x;
                    assert!(
                        anim.time > 0.0 && (x - anim.time).abs() < 1e-4,
                        "x={x} time={}",
                        anim.time
                    );
                }
            },
        );
        eprintln!("skeletal n={n}: {measured:?}");
        assert!(measured.0 > 0 && measured.0 <= 6, "n={n}: {measured:?}");
    }
}

/// An event frame copied the event tags and the whole binding table.
#[test]
fn anim_effect_system_event_frame_does_not_copy_the_table() {
    fn frame(tags: usize, tag: &str) -> ((usize, usize), bool) {
        let mut world = World::new();
        world.insert_resource(Events::<AnimationEvent>::default());
        let mut reg = AnimEffectRegistry::default();
        reg.insert("fx", anim_effect_bindings(tags));
        world.insert_resource(reg);
        let actor = world.spawn();
        world.add_component(actor, Sprite::default());
        world
            .resource_mut::<Events<AnimationEvent>>()
            .unwrap()
            .send(AnimationEvent {
                entity: actor,
                clip: 0,
                frame: 1,
                tag: tag.to_string(),
            });
        let mut system = AnimEffectSystem::new("fx");
        for _ in 0..WARMUP_FRAMES {
            system.run(&mut world, 1.0 / 60.0);
        }
        let mut worst = (0, 0);
        for _ in 0..2 {
            // Control: only a measured frame that applies the binding restores `secs`.
            if let Some(flash) = world.get_mut::<HitFlash>(actor) {
                flash.secs = 9.0;
            }
            worst = worst.max(measure(|| system.run(&mut world, 1.0 / 60.0)));
            if let Some(flash) = world.get::<HitFlash>(actor) {
                assert_eq!(flash.secs, 0.1);
            }
        }
        (worst, world.get::<HitFlash>(actor).is_some())
    }

    let (unbound, flashed) = frame(64, "nobody");
    assert!(!flashed);
    let (bound, flashed) = frame(64, "tag0");
    eprintln!("anim_effect unbound={unbound:?} bound={bound:?}");
    assert!(flashed, "control: the event reached its binding");
    assert_no_steady_state_allocation("AnimEffectSystem (event, no binding)", unbound);
    // Re-adding the `HitFlash` component.
    assert_eq!(bound.0, 1, "{bound:?}");
}

/// Looking an emitter up by name built (and sorted) the list of set names every time.
#[test]
fn emitter_lookup_by_name_does_not_allocate() {
    use engine::{ParticleConfigRegistry, ParticleConfigSet};

    let mut world = World::new();
    world.insert_resource(Events::<ZoneEvent>::default());
    let mut configs = ParticleConfigRegistry::default();
    for i in 0..8 {
        configs.insert(
            format!("set{i}"),
            ParticleConfigSet::from_ron_str(&format!("(emitters: {{\"e{i}\": ()}})")).unwrap(),
        );
    }
    world.insert_resource(configs);
    let mut reg = ZoneEffectRegistry::default();
    let mut bindings = ZoneEffectBindings::default();
    for (tag, name) in [("missing", "nope"), ("found", "e7")] {
        bindings.bindings.insert(
            tag.to_string(),
            vec![ZoneEffectRule {
                on: ZonePhase::Stayed,
                effect: Effect::SpawnParticles {
                    particles: name.to_string(),
                    count: 1,
                    at: Default::default(),
                    offset: (0.0, 0.0),
                },
            }],
        );
    }
    reg.insert("fx", bindings);
    world.insert_resource(reg);
    let zone = world.spawn();
    world.add_component(zone, Tag("missing".to_string()));
    let other = world.spawn();
    world.add_component(other, Transform::default());
    world
        .resource_mut::<Events<ZoneEvent>>()
        .unwrap()
        .send(ZoneEvent::Stayed { zone, other });

    let mut system = ZoneEffectSystem::new("fx");
    let missing = steady_state_frame(&mut system, &mut world, 1.0 / 60.0);
    world.get_mut::<Tag>(zone).unwrap().0 = "found".to_string();
    let bursts = world.query::<engine::ParticleBurst>().count();
    let (found, _) = measure(|| system.run(&mut world, 1.0 / 60.0));
    eprintln!("lookup missing={missing:?} found={found}");
    assert!(found > 0);
    assert_eq!(
        world.query::<engine::ParticleBurst>().count(),
        bursts + 1,
        "control: the lookup found its emitter"
    );
    assert_no_steady_state_allocation("emitter lookup (8 sets)", missing);
}

/// Accepted: bulk lists whose count does not follow the number of particles or emitters
/// one for one, and one owned `String` per floating text (`DrawText.text`).
#[test]
fn particle_and_floating_text_frames_cost_bulk_buffers_only() {
    use engine::{FloatingText, FloatingTextSystem, ParticleEmitter, TextQueue};

    for n in [10, 100] {
        let mut world = particle_world(n);
        for _ in 0..n {
            let e = world.spawn();
            world.add_component(e, Transform::default());
            let mut emitter = ParticleEmitter::default();
            emitter.emit = false;
            world.add_component(e, emitter);
        }
        // Emitters that are due once a second: none fires while warming up or being measured.
        for (_, emitter) in world.query_mut::<ParticleEmitter>() {
            emitter.emit = true;
            emitter.spawn_rate = 1.0;
        }
        let actors: Vec<Entity> = world.query::<Particle>().map(|(e, _)| e).collect();
        let particles = framed_worst(
            &mut ParticleSystem,
            &mut world,
            |world| {
                for &e in &actors {
                    world.get_mut::<Particle>(e).unwrap().age = 0.0;
                    world.get_mut::<Transform>(e).unwrap().position = Vec2::ZERO;
                }
            },
            |world| {
                for &e in &actors {
                    assert_eq!(world.get::<Particle>(e).unwrap().age, 1.0 / 60.0);
                    assert_eq!(world.get::<Transform>(e).unwrap().position.x, 1.0 / 60.0);
                }
            },
        );
        // The measured frames went through the emitters: their timers hold those frames too, so
        // all of them come due now. Without the 5 frames above this step falls short.
        assert_eq!(world.query::<Particle>().count(), n);
        ParticleSystem.run(&mut world, 1.0 - 4.5 / 60.0);
        assert_eq!(
            world.query::<Particle>().count(),
            2 * n,
            "control: emitters ran"
        );

        let mut world = World::new();
        world.insert_resource(TextQueue::default());
        let mut texts = Vec::new();
        for i in 0..n {
            let e = world.spawn();
            world.add_component(e, Transform::default());
            let mut ft = FloatingText::new(format!("-{i}"));
            ft.lifetime = 1000.0;
            world.add_component(e, ft);
            texts.push(format!("-{i}"));
        }
        let floating = framed_worst(
            &mut FloatingTextSystem,
            &mut world,
            |world| world.resource_mut::<TextQueue>().unwrap().clear(),
            |world| {
                let queue = world.resource::<TextQueue>().unwrap();
                assert!(queue.iter().map(|d| &d.text).eq(texts.iter()));
            },
        );
        eprintln!("particle n={n}: {particles:?}; floating n={n}: {floating:?}");
        assert!(particles.0 > 0 && particles.0 <= 12, "n={n}: {particles:?}");
        assert!(
            floating.0 >= n && floating.0 <= n + 8,
            "n={n}: {floating:?}"
        );
    }
}

#[test]
fn segment_sweeps_reuse_warm_candidate_storage() {
    let mut world = World::new();
    let target = world.spawn();
    world.add_component(target, Transform::default());
    world.add_component(
        target,
        Collider::Aabb {
            half_extents: Vec2::splat(11.0),
        },
    );
    let mut grid = SpatialGrid::new(64.0);
    grid.rebuild(&world);
    let mut scratch = engine::SegmentScratch::default();
    let from = Vec2::new(-23.0, 27.0);
    let to = Vec2::new(23.0, 27.0);
    for _ in 0..2 {
        grid.cast_segment(from, to, 18.0, CollisionLayer::ALL, &mut scratch);
    }
    let mut hit = None;
    let measured = measure(|| {
        for _ in 0..48 {
            hit = grid.cast_segment(from, to, 18.0, CollisionLayer::ALL, &mut scratch);
        }
    });
    assert_eq!(hit.unwrap().entity, target);
    assert_no_steady_state_allocation("48 warm segment sweeps", measured);
    let cold = measure(|| {
        grid.cast_segment(
            from,
            to,
            18.0,
            CollisionLayer::ALL,
            &mut engine::SegmentScratch::default(),
        );
    });
    assert!(
        cold.0 > 0 && cold.1 > 0,
        "cold scratch must allocate: {cold:?}"
    );
}
