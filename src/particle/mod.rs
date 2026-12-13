mod config_set;
pub use config_set::{ParticleConfigError, ParticleConfigRegistry, ParticleConfigSet};

use std::sync::Arc;

use glam::Vec2;
use rand::Rng;

use crate::color::Color;
use crate::components::{Sprite, Transform};
use crate::ecs::{Entity, System, World};

type ParticleUpdate = (Entity, f32, f32, Vec2, Vec2, Color, Color);
// (entity, pos, emit, spawn_rate, lifetime, velocity, velocity_spread,
//  color_start, color_end, size, has_burst, burst_remaining)
// NOTE: `texture` is intentionally omitted — it is looked up lazily via
// `world.get::<ParticleEmitter>(emitter_entity)` only when particles actually spawn,
// so no `Arc<str>` refcount bump occurs on frames where 0 particles are emitted.
type EmitterSnapshot = (
    Entity,
    Vec2,
    f32, // z
    bool,
    f32,
    f32,
    Vec2,
    Vec2,
    Color,
    Color,
    Vec2,
    Vec2,      // gravity
    EmitShape, // emit_shape
    bool,
    u32,
);

// ─── Components ───────────────────────────────────────────────────────────────

/// Shape over which a [`ParticleEmitter`] scatters newly-spawned particles, as an offset from the
/// emitter's position. `Point` (the default) spawns them all exactly at the emitter.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub enum EmitShape {
    /// All particles spawn at the emitter position.
    #[default]
    Point,
    /// Uniformly inside a disc of the given radius.
    Circle { radius: f32 },
    /// On the circumference of a circle of the given radius (hollow).
    Ring { radius: f32 },
    /// Uniformly inside an axis-aligned box of the given half-extents.
    Box { half_extents: Vec2 },
}

impl EmitShape {
    /// Samples a spawn offset (relative to the emitter) from this shape.
    pub(crate) fn sample_offset(&self, rng: &mut impl rand::Rng) -> Vec2 {
        match *self {
            EmitShape::Point => Vec2::ZERO,
            EmitShape::Circle { radius } => {
                // sqrt of a uniform [0,1] gives a uniform-area disc sample.
                let r = radius * rng.gen_range(0.0f32..=1.0).sqrt();
                let a = rng.gen_range(0.0..std::f32::consts::TAU);
                Vec2::new(a.cos(), a.sin()) * r
            }
            EmitShape::Ring { radius } => {
                let a = rng.gen_range(0.0..std::f32::consts::TAU);
                Vec2::new(a.cos(), a.sin()) * radius
            }
            // `.abs()` for the same reason as `velocity_spread`: a negative half-extent makes
            // `-x..=x` an empty range, which panics inside `gen_range`.
            EmitShape::Box { half_extents } => Vec2::new(
                rng.gen_range(-half_extents.x.abs()..=half_extents.x.abs()),
                rng.gen_range(-half_extents.y.abs()..=half_extents.y.abs()),
            ),
        }
    }
}

/// Default per-frame spawn cap for a continuous [`ParticleEmitter`] — see
/// [`ParticleEmitter::max_per_frame`]. Also the runaway guard's historical value.
pub const DEFAULT_MAX_PER_FRAME: u32 = 64;

/// Emitter component that spawns particles.
///
/// Attach to an entity together with `Transform`; `ParticleSystem` will create particles.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ParticleEmitter {
    /// Particles spawned per second.
    pub spawn_rate: f32,
    /// Particle lifetime in seconds.
    pub lifetime: f32,
    /// Base velocity (pixels/second).
    pub velocity: Vec2,
    /// Random range added to velocity (±per axis).
    pub velocity_spread: Vec2,
    /// Color at spawn (RGBA).
    pub color_start: Color,
    /// Color at death (RGBA) — interpolated over lifetime.
    pub color_end: Color,
    /// Particle size in pixels.
    pub size: Vec2,
    /// Constant acceleration applied to each particle every frame (pixels/s²). `ZERO` = none.
    /// e.g. `Vec2::new(0.0, 200.0)` for falling sparks, `Vec2::new(0.0, -60.0)` for rising smoke.
    pub gravity: Vec2,
    /// Shape the spawn position is scattered over (offset from the emitter). Default `Point`.
    pub emit_shape: EmitShape,
    /// Texture path. `None` renders a solid-color rectangle.
    /// Uses `Arc<str>` so per-spawn clones are refcount bumps, consistent with
    /// [`Sprite::texture`].
    pub texture: Option<Arc<str>>,
    /// Z-depth of spawned particles.
    pub z: f32,
    /// Set to false to stop emitting.
    pub emit: bool,
    /// Upper bound on particles spawned in a single frame — a runaway guard against a very large
    /// `spawn_rate` combined with a long frame `dt`. Default `64`. A continuous emitter whose
    /// `spawn_rate` exceeds `max_per_frame * fps` (e.g. dense rain/snow at 60 fps needs
    /// `spawn_rate > 3840`) silently under-emits at the default; raise this to let it reach full
    /// density. Set it high (e.g. a few thousand) for "effectively unlimited" while keeping a bound.
    pub max_per_frame: u32,
    /// Internal timer (no need to modify directly).
    pub(crate) timer: f32,
}

impl Default for ParticleEmitter {
    fn default() -> Self {
        Self {
            spawn_rate: 20.0,
            lifetime: 1.0,
            velocity: Vec2::new(0.0, -50.0),
            velocity_spread: Vec2::new(20.0, 10.0),
            color_start: Color::WHITE,
            color_end: Color::rgba(1.0, 1.0, 1.0, 0.0),
            size: Vec2::splat(8.0),
            gravity: Vec2::ZERO,
            emit_shape: EmitShape::Point,
            texture: None,
            z: 0.0,
            emit: true,
            max_per_frame: DEFAULT_MAX_PER_FRAME,
            timer: 0.0,
        }
    }
}

impl ParticleEmitter {
    /// Emitter preset for one-shot bursts (explosions, hit effects).
    ///
    /// Disables continuous emission (`emit = false`, `spawn_rate = 0`) and fills
    /// in defaults suited for short-lived radial spread. Must be attached to the
    /// same entity as [`ParticleBurst`] — [`ParticleSystem`] will emit all
    /// `remaining` particles at once on the next tick, then despawn the entity.
    ///
    /// This is a purely additive API and does not affect continuous emitter behavior.
    pub fn burst() -> Self {
        Self {
            spawn_rate: 0.0,
            lifetime: 0.5,
            velocity: Vec2::ZERO,
            velocity_spread: Vec2::splat(160.0),
            color_start: Color::rgb(1.0, 0.931, 0.626),
            color_end: Color::rgba(1.0, 0.537, 0.349, 0.0),
            size: Vec2::splat(6.0),
            gravity: Vec2::ZERO,
            emit_shape: EmitShape::Point,
            texture: None,
            z: 0.0,
            emit: false,
            max_per_frame: DEFAULT_MAX_PER_FRAME,
            timer: 0.0,
        }
    }

    /// Sets the Z-depth of spawned particles and returns `self` (builder style).
    pub fn with_z(mut self, z: f32) -> Self {
        self.z = z;
        self
    }

    /// Sets the constant per-particle acceleration (builder style). e.g. falling sparks /
    /// rising smoke.
    pub fn with_gravity(mut self, gravity: Vec2) -> Self {
        self.gravity = gravity;
        self
    }

    /// Sets the spawn scatter shape (builder style).
    pub fn with_emit_shape(mut self, shape: EmitShape) -> Self {
        self.emit_shape = shape;
        self
    }

    /// Sets the per-frame spawn cap (builder style). Raise above the default
    /// [`DEFAULT_MAX_PER_FRAME`] for dense rain/snow whose `spawn_rate` exceeds
    /// `max_per_frame * fps`. See [`max_per_frame`](ParticleEmitter::max_per_frame).
    pub fn with_max_per_frame(mut self, max_per_frame: u32) -> Self {
        self.max_per_frame = max_per_frame;
        self
    }
}

/// Active particle component.
pub struct Particle {
    pub lifetime: f32,
    pub age: f32,
    pub velocity: Vec2,
    /// Per-particle constant acceleration (copied from the emitter's `gravity` at spawn).
    pub gravity: Vec2,
    pub color_start: Color,
    pub color_end: Color,
}

/// One-shot particle burst marker.
///
/// Attach alongside [`ParticleEmitter`] on an entity; [`ParticleSystem`] will
/// emit all `remaining` particles radially at once on the next tick, then
/// **despawn the entity.** Use on a dedicated single-use entity for explosion or
/// hit effects.
///
/// Independent of continuous emission (`ParticleEmitter::emit`) — it is a
/// purely additive component that does not change existing emitter behavior.
/// Emission speed (pixels/second) uses the emitter's `velocity_spread` magnitude
/// as the radius.
pub struct ParticleBurst {
    /// Number of particles to emit in this burst.
    pub remaining: u32,
}

// ─── Emission policy (shared with the GPU path) ───────────────────────────────

/// How many particles a continuous emitter spawns this frame. Advances `timer` by `dt`.
///
/// Shared by the CPU [`ParticleSystem`] and `gpu_particle::collect_new_particles` so the two
/// cannot drift. On a slow frame where the timer covers several intervals, spawns that many
/// (density stays frame-rate independent), capped at `max_per_frame` — the surplus is dropped.
///
/// Closed form, NOT a drain loop. `spawn_rate: f32::INFINITY` makes the interval exactly 0.0,
/// and `timer -= 0.0` never terminates — a `while timer >= interval` loop hung the frame
/// forever, and a cap applied after the loop could not save it. A degenerate interval emits the
/// cap and clears the timer instead.
pub(crate) fn continuous_spawn_count(
    timer: &mut f32,
    dt: f32,
    spawn_rate: f32,
    max_per_frame: u32,
) -> u32 {
    // A frozen frame spawns nothing — the arithmetic below would still pay out an infinite
    // rate, or a backlog left by a rate the game raised while frozen.
    if dt <= 0.0 {
        return 0;
    }
    *timer += dt;
    let interval = 1.0 / spawn_rate;
    let count = if interval > 0.0 && interval.is_finite() {
        let n = (*timer / interval).floor();
        if n >= max_per_frame as f32 {
            // Capped: drop the backlog with `rem_euclid`, which stays in `[0, interval)`. The
            // subtraction below overflows when `timer / interval` is inf (e.g. `spawn_rate: 1e38`
            // with a 4 s frame): `inf * interval` made the timer -inf, then NaN, and emission
            // stopped for good.
            *timer = timer.rem_euclid(interval);
            return max_per_frame;
        }
        *timer -= n * interval;
        if n > 0.0 {
            n as u32
        } else {
            0
        }
    } else {
        *timer = 0.0;
        max_per_frame
    };
    count.min(max_per_frame)
}

/// `velocity` plus a uniform ±`spread` per axis. Shared by the CPU and GPU emitters.
///
/// `.abs()`: a negative spread makes `-x..=x` an EMPTY range and `gen_range` panics on it. A
/// spread is a +/- magnitude, so the sign carries no meaning and mirroring it is the
/// intent-preserving read. (A NaN spread still panics — as before, on both paths.)
pub(crate) fn spread_velocity(rng: &mut impl Rng, velocity: Vec2, spread: Vec2) -> Vec2 {
    let (sx, sy) = (spread.x.abs(), spread.y.abs());
    Vec2::new(
        velocity.x + rng.gen_range(-sx..=sx),
        velocity.y + rng.gen_range(-sy..=sy),
    )
}

// ─── System ───────────────────────────────────────────────────────────────────

pub struct ParticleSystem;

impl ParticleSystem {
    /// Schedule label for ordering via `add_system_labeled`.
    pub const LABEL: crate::ecs::schedule::SystemLabel = "engine::particle";
}

impl System for ParticleSystem {
    fn run(&mut self, world: &mut World, dt: f32) {
        // 1. Move and update color of existing particles; collect expired ones.
        let updates: Vec<ParticleUpdate> = world
            .query::<Particle>()
            .map(|(e, p)| {
                (
                    e,
                    p.age,
                    p.lifetime,
                    p.velocity,
                    p.gravity,
                    p.color_start,
                    p.color_end,
                )
            })
            .collect();

        let mut to_despawn = Vec::new();
        for (entity, age, lifetime, velocity, gravity, color_start, color_end) in updates {
            let new_age = age + dt;
            // A NaN lifetime expires at once instead of living forever (with a NaN colour
            // lerp): `age >= NaN` is always false.
            if new_age >= lifetime || lifetime.is_nan() {
                to_despawn.push(entity);
                continue;
            }
            // Integrate gravity (no-op when ZERO → constant-velocity, byte-identical to before).
            let new_velocity = velocity + gravity * dt;
            if let Some(tr) = world.get_mut::<Transform>(entity) {
                tr.position += new_velocity * dt;
            }
            let t = new_age / lifetime;
            let lerped = Color::rgba(
                color_start.r + (color_end.r - color_start.r) * t,
                color_start.g + (color_end.g - color_start.g) * t,
                color_start.b + (color_end.b - color_start.b) * t,
                color_start.a + (color_end.a - color_start.a) * t,
            );
            if let Some(sp) = world.get_mut::<Sprite>(entity) {
                sp.color = lerped;
            }
            if let Some(p) = world.get_mut::<Particle>(entity) {
                p.age = new_age;
                p.velocity = new_velocity; // persist the gravity-integrated velocity
            }
        }
        for e in to_despawn {
            world.despawn(e);
        }

        // 2. Emit new particles from emitters (continuous) and fire one-shot bursts.
        //    Both passes need (Transform, ParticleEmitter), so we collect a single
        //    snapshot that includes the burst state — avoiding a second query scan.
        let emitter_data: Vec<EmitterSnapshot> = world
            .query2::<Transform, ParticleEmitter>()
            .map(|(e, tr, em)| {
                let (has_burst, burst_remaining) = world
                    .get::<ParticleBurst>(e)
                    .map(|b| (true, b.remaining))
                    .unwrap_or((false, 0));
                (
                    e,
                    tr.position,
                    em.z,
                    em.emit,
                    em.spawn_rate,
                    em.lifetime,
                    em.velocity,
                    em.velocity_spread,
                    em.color_start,
                    em.color_end,
                    em.size,
                    em.gravity,
                    em.emit_shape,
                    has_burst,
                    burst_remaining,
                )
            })
            .collect();

        let mut rng = rand::thread_rng();
        let mut burst_despawn = Vec::new();
        for (
            emitter_entity,
            pos,
            z,
            emit,
            spawn_rate,
            lifetime,
            velocity,
            spread,
            color_start,
            color_end,
            size,
            gravity,
            emit_shape,
            has_burst,
            burst_remaining,
        ) in emitter_data
        {
            // ── Continuous emission ──────────────────────────────────────────────
            if emit && spawn_rate > 0.0 {
                let spawn_count = {
                    let em = world.get_mut::<ParticleEmitter>(emitter_entity).unwrap();
                    continuous_spawn_count(&mut em.timer, dt, spawn_rate, em.max_per_frame)
                };

                if spawn_count > 0 {
                    // Lazy texture lookup: clone only when particles actually spawn.
                    let texture = world
                        .get::<ParticleEmitter>(emitter_entity)
                        .and_then(|em| em.texture.clone());
                    for _ in 0..spawn_count {
                        let actual_velocity = spread_velocity(&mut rng, velocity, spread);
                        let spawn_pos = pos + emit_shape.sample_offset(&mut rng);

                        spawn_particle(
                            world,
                            spawn_pos,
                            z,
                            size,
                            &texture,
                            actual_velocity,
                            gravity,
                            lifetime,
                            color_start,
                            color_end,
                        );
                    }
                }
            }

            // ── One-shot burst emission ──────────────────────────────────────────
            // Independent of continuous emission; despawns the emitter entity after
            // firing all particles.
            // It waits out a frozen frame like continuous emission does.
            if has_burst && dt > 0.0 {
                // Lazy texture lookup: clone only when burst actually fires.
                let texture = world
                    .get::<ParticleEmitter>(emitter_entity)
                    .and_then(|em| em.texture.clone());
                let radius = spread.max_element().max(1.0);
                for _ in 0..burst_remaining {
                    let angle = rng.gen_range(0.0..std::f32::consts::TAU);
                    let speed = rng.gen_range(0.2..=1.0) * radius;
                    let vel = Vec2::new(angle.cos(), angle.sin()) * speed;
                    let spawn_pos = pos + emit_shape.sample_offset(&mut rng);
                    spawn_particle(
                        world,
                        spawn_pos,
                        z,
                        size,
                        &texture,
                        vel,
                        gravity,
                        lifetime,
                        color_start,
                        color_end,
                    );
                }
                burst_despawn.push(emitter_entity);
            }
        }
        for e in burst_despawn {
            world.despawn(e);
        }
    }
}

/// Spawns a single particle entity (shared by continuous emission and burst).
#[allow(clippy::too_many_arguments)]
fn spawn_particle(
    world: &mut World,
    pos: Vec2,
    z: f32,
    size: Vec2,
    texture: &Option<Arc<str>>,
    velocity: Vec2,
    gravity: Vec2,
    lifetime: f32,
    color_start: Color,
    color_end: Color,
) {
    let pe = world.spawn();
    world.add_component(
        pe,
        Transform {
            position: pos,
            scale: size,
            rotation: 0.0,
            z,
        },
    );
    // Arc<str> clone here is a refcount bump, not a heap allocation.
    let sprite = match texture {
        Some(path) => Sprite::textured(Arc::clone(path)),
        None => Sprite {
            texture: None,
            color: color_start,
            image_handle: None,
        },
    };
    world.add_component(pe, sprite);
    world.add_component(
        pe,
        Particle {
            lifetime,
            age: 0.0,
            velocity,
            gravity,
            color_start,
            color_end,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ecs::World;

    /// A huge finite rate with a long frame overflows `timer / interval` to inf; the timer must
    /// stay finite so emission continues on later frames (it went -inf, then NaN, and stopped).
    #[test]
    fn huge_rate_keeps_emitting_every_frame() {
        let mut timer = 0.0;
        for frame in 0..5 {
            let n = continuous_spawn_count(&mut timer, 4.0, 1e38, 64);
            assert_eq!(n, 64, "frame {frame}");
            assert!(
                timer.is_finite() && timer >= 0.0,
                "frame {frame}: timer {timer}"
            );
        }
    }

    /// A frozen frame (`TimeScale(0)`) emits nothing, even at an infinite rate or with a backlog.
    #[test]
    fn a_zero_dt_frame_spawns_nothing() {
        for (rate, start) in [(f32::INFINITY, 0.0), (100.0, 0.5)] {
            let mut timer = start;
            assert_eq!(
                continuous_spawn_count(&mut timer, 0.0, rate, 64),
                0,
                "{rate}"
            );
        }
    }

    /// A burst waits out a frozen frame, then fires exactly once.
    #[test]
    fn a_burst_waits_for_time_to_move() {
        let mut world = World::new();
        let e = world.spawn();
        world.add_component(e, Transform::default());
        world.add_component(
            e,
            ParticleEmitter {
                emit: false,
                lifetime: 10.0,
                ..Default::default()
            },
        );
        world.add_component(e, ParticleBurst { remaining: 5 });
        let count = |w: &World| w.query::<Particle>().count();

        ParticleSystem.run(&mut world, 0.0);
        assert_eq!(count(&world), 0, "fired while frozen");
        assert!(world.is_alive(e), "emitter dropped while frozen");

        ParticleSystem.run(&mut world, 1.0 / 60.0);
        assert_eq!(count(&world), 5);
        assert!(!world.is_alive(e));
        ParticleSystem.run(&mut world, 1.0 / 60.0);
        assert_eq!(count(&world), 5, "fired twice");
    }

    /// A NaN lifetime must still expire (`age >= NaN` is false) instead of living forever
    /// with a NaN colour.
    #[test]
    fn nan_lifetime_particle_expires() {
        let mut world = World::new();
        let p = world.spawn();
        world.add_component(p, Transform::default());
        world.add_component(
            p,
            Particle {
                lifetime: f32::NAN,
                age: 0.0,
                velocity: Vec2::ZERO,
                gravity: Vec2::ZERO,
                color_start: Color::WHITE,
                color_end: Color::WHITE,
            },
        );
        ParticleSystem.run(&mut world, 0.016);
        assert!(
            !world.is_alive(p),
            "NaN-lifetime particle must be despawned"
        );
    }

    #[test]
    fn burst_emits_count_then_retires_emitter() {
        let mut world = World::new();
        let emitter = world.spawn();
        world.add_component(emitter, Transform::default());
        world.add_component(emitter, ParticleEmitter::burst());
        world.add_component(emitter, ParticleBurst { remaining: 8 });

        ParticleSystem.run(&mut world, 0.016);

        // Exactly 8 particles are emitted in one tick.
        assert_eq!(world.query::<Particle>().count(), 8);
        // The emitter entity is despawned after the burst (one-shot).
        assert!(!world.is_alive(emitter));
    }

    #[test]
    fn emitter_z_propagates_to_spawned_particles() {
        let mut world = World::new();
        let emitter = world.spawn();
        world.add_component(emitter, Transform::default());
        world.add_component(
            emitter,
            ParticleEmitter {
                spawn_rate: 100.0,
                emit: true,
                ..ParticleEmitter::default()
            }
            .with_z(5.0),
        );

        ParticleSystem.run(&mut world, 0.05);

        // Every spawned particle inherits the emitter's z-depth (previously hardcoded 0.0).
        let zs: Vec<f32> = world
            .query2::<Particle, Transform>()
            .map(|(_, _, tr)| tr.z)
            .collect();
        assert_eq!(zs.len(), 5, "expected 5 particles");
        assert!(
            zs.iter().all(|&z| (z - 5.0).abs() < 1e-6),
            "particles did not inherit emitter z: {zs:?}"
        );
    }

    #[test]
    fn spawn_count_respects_max_per_frame() {
        // A huge spawn_rate * dt would request far more than the cap in one tick.
        let spawn_one_tick = |max_per_frame: u32| -> usize {
            let mut world = World::new();
            let emitter = world.spawn();
            world.add_component(emitter, Transform::default());
            world.add_component(
                emitter,
                ParticleEmitter {
                    spawn_rate: 1_000_000.0,
                    max_per_frame,
                    ..Default::default()
                },
            );
            ParticleSystem.run(&mut world, 1.0);
            world.query::<Particle>().count()
        };
        // Default cap (64) bounds the per-frame spawn even at an extreme rate.
        assert_eq!(spawn_one_tick(DEFAULT_MAX_PER_FRAME), 64);
        // Raising the cap lets a dense emitter spawn more in a single frame.
        assert_eq!(spawn_one_tick(256), 256);
    }

    #[test]
    fn infinite_spawn_rate_does_not_hang_the_frame() {
        // `spawn_rate: f32::INFINITY` makes `interval` exactly 0.0, and the old drain loop
        // (`while em.timer >= interval { em.timer -= interval; }`) subtracted 0.0 forever --
        // the frame never returned. `max_per_frame` could not save it: the cap was applied to
        // the count AFTER the loop had already spun. If this regresses, this test HANGS rather
        // than failing, which is precisely the production symptom.
        let mut world = World::new();
        let emitter = world.spawn();
        world.add_component(emitter, Transform::default());
        world.add_component(
            emitter,
            ParticleEmitter {
                spawn_rate: f32::INFINITY,
                emit: true,
                ..ParticleEmitter::default()
            },
        );

        ParticleSystem.run(&mut world, 0.016);

        assert_eq!(
            world.query::<Particle>().count(),
            DEFAULT_MAX_PER_FRAME as usize,
            "a degenerate interval must emit the per-frame cap, not spin"
        );
    }

    #[test]
    fn negative_velocity_spread_does_not_panic() {
        // `gen_range(-x..=x)` with a negative x is an EMPTY range, which panics. A spread is a
        // +/- magnitude, so the sign carries no meaning -- mirroring it preserves the intent.
        let mut world = World::new();
        let emitter = world.spawn();
        world.add_component(emitter, Transform::default());
        world.add_component(
            emitter,
            ParticleEmitter {
                spawn_rate: 100.0,
                emit: true,
                velocity_spread: Vec2::new(-30.0, -10.0),
                emit_shape: EmitShape::Box {
                    half_extents: Vec2::new(-8.0, -4.0),
                },
                ..ParticleEmitter::default()
            },
        );

        ParticleSystem.run(&mut world, 0.05);
        assert_eq!(world.query::<Particle>().count(), 5);
    }

    #[test]
    fn continuous_emitter_unaffected_by_burst_path() {
        let mut world = World::new();
        let emitter = world.spawn();
        world.add_component(emitter, Transform::default());
        // Continuous emitter: emit=true, high spawn_rate. No ParticleBurst.
        world.add_component(
            emitter,
            ParticleEmitter {
                spawn_rate: 100.0,
                emit: true,
                ..ParticleEmitter::default()
            },
        );

        ParticleSystem.run(&mut world, 0.05);

        // Continuous emitter produces dt(0.05) / interval(1/100 = 0.01) = 5 particles
        // and survives (not despawned). (Previously only 1 per frame → under-emit.)
        assert_eq!(world.query::<Particle>().count(), 5);
        assert!(world.is_alive(emitter));
    }

    /// Verifies that the lazy-texture path still propagates the texture path to spawned
    /// Sprites. The `Arc<str>` refcount bump now happens only when particles actually spawn
    /// (not at snapshot collection time), so this exercises the post-refactor code path.
    #[test]
    fn continuous_emitter_with_texture_propagates_to_spawned_sprites() {
        let mut world = World::new();
        let emitter = world.spawn();
        world.add_component(emitter, Transform::default());
        world.add_component(
            emitter,
            ParticleEmitter {
                spawn_rate: 100.0,
                emit: true,
                texture: Some("textures/particle.png".into()),
                ..ParticleEmitter::default()
            },
        );

        ParticleSystem.run(&mut world, 0.01);

        // At least one particle should have been spawned.
        let particles: Vec<_> = world.query::<Particle>().collect();
        assert!(
            !particles.is_empty(),
            "expected at least 1 particle to spawn"
        );

        // Every spawned Sprite should carry the texture path (lazy clone worked).
        for (e, _particle) in &particles {
            let sprite = world.get::<Sprite>(*e).expect("particle must have Sprite");
            assert_eq!(
                sprite.texture.as_deref(),
                Some("textures/particle.png"),
                "spawned particle sprite should have emitter texture"
            );
        }
    }

    /// An emitter with emit=false (paused) must not produce any clone overhead.
    /// Behavioral check: no particles spawned, emitter survives.
    #[test]
    fn paused_emitter_spawns_no_particles() {
        let mut world = World::new();
        let emitter = world.spawn();
        world.add_component(emitter, Transform::default());
        world.add_component(
            emitter,
            ParticleEmitter {
                spawn_rate: 1000.0,
                emit: false,
                texture: Some("textures/particle.png".into()),
                ..ParticleEmitter::default()
            },
        );

        ParticleSystem.run(&mut world, 1.0);

        assert_eq!(world.query::<Particle>().count(), 0);
        assert!(world.is_alive(emitter));
    }

    fn spawn_test_particle(world: &mut World, velocity: Vec2, gravity: Vec2) -> Entity {
        let p = world.spawn();
        world.add_component(
            p,
            Transform {
                position: Vec2::ZERO,
                scale: Vec2::splat(4.0),
                rotation: 0.0,
                z: 0.0,
            },
        );
        world.add_component(p, Sprite::colored(1.0, 1.0, 1.0));
        world.add_component(
            p,
            Particle {
                lifetime: 100.0,
                age: 0.0,
                velocity,
                gravity,
                color_start: Color::WHITE,
                color_end: Color::WHITE,
            },
        );
        p
    }

    #[test]
    fn gravity_integrates_velocity() {
        let mut world = World::new();
        let p = spawn_test_particle(&mut world, Vec2::ZERO, Vec2::new(0.0, 100.0));
        ParticleSystem.run(&mut world, 0.1);
        // new_vel = v + g*dt = (0,10); pos += new_vel*dt = (0,1).
        assert!((world.get::<Particle>(p).unwrap().velocity.y - 10.0).abs() < 1e-3);
        assert!((world.get::<Transform>(p).unwrap().position.y - 1.0).abs() < 1e-3);
    }

    #[test]
    fn zero_gravity_is_constant_velocity() {
        let mut world = World::new();
        let p = spawn_test_particle(&mut world, Vec2::new(50.0, 0.0), Vec2::ZERO);
        ParticleSystem.run(&mut world, 0.1);
        assert_eq!(
            world.get::<Particle>(p).unwrap().velocity,
            Vec2::new(50.0, 0.0)
        );
        assert!((world.get::<Transform>(p).unwrap().position.x - 5.0).abs() < 1e-3);
    }

    #[test]
    fn emit_shape_samples_stay_in_bounds() {
        let mut rng = rand::thread_rng();
        assert_eq!(EmitShape::Point.sample_offset(&mut rng), Vec2::ZERO);
        for _ in 0..200 {
            let o = EmitShape::Circle { radius: 10.0 }.sample_offset(&mut rng);
            assert!(o.length() <= 10.0 + 1e-3);
            let o = EmitShape::Ring { radius: 7.0 }.sample_offset(&mut rng);
            assert!((o.length() - 7.0).abs() < 1e-3);
            let o = EmitShape::Box {
                half_extents: Vec2::new(5.0, 3.0),
            }
            .sample_offset(&mut rng);
            assert!(o.x.abs() <= 5.0 + 1e-3 && o.y.abs() <= 3.0 + 1e-3);
        }
    }
}
