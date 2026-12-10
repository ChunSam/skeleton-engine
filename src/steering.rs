//! Steering Behaviors system (Phase 37a)
//!
//! Reads each entity's `Transform.position`, computes a velocity vector toward the
//! desired direction, and stores it in `SteeringVelocity`. `SteeringSystem` then
//! applies the velocity to `Transform` every frame.
//!
//! # Included behaviors
//! - [`Seek`]   — move toward a target at full speed
//! - [`Flee`]   — flee from a target (only when within `flee_radius`)
//! - [`Arrive`] — decelerate as the target nears; stop within `stop_radius`
//! - [`Wander`] — roam in a random direction (changes every `change_interval`)
//!
//! # Registration example
//! ```rust,no_run
//! use engine::steering::{Seek, SteeringSystem, SteeringVelocity};
//! use engine::{App, Transform};
//! use glam::Vec2;
//!
//! let mut app = App::new();
//! let e = app.world.spawn();
//! app.world.add_component(e, Transform::default());
//! app.world.add_component(e, SteeringVelocity { velocity: Vec2::ZERO, max_speed: 200.0 });
//! app.world.add_component(e, Seek { target: Vec2::new(400.0, 300.0), max_speed: 200.0 });
//! app.add_system(SteeringSystem::default());
//! ```

use glam::Vec2;

use crate::components::Transform;
use crate::ecs::{Entity, World};
use crate::System;

// ─── SteeringVelocity ─────────────────────────────────────────────────────────

/// Component that stores the result of steering calculations.
///
/// `SteeringSystem` evaluates each steering behavior component (Seek/Flee/Arrive/Wander),
/// updates this field, and finally applies it to `Transform.position`.
///
/// The apply step moves **every** entity with a `SteeringVelocity`, behaviour or not, so the
/// last velocity persists: **removing a behaviour component does not stop the entity** — it keeps
/// sliding at its last velocity. To stop, also zero `velocity` (or remove this component), as the
/// script `stop_steering()` call does.
#[derive(Debug, Clone, Default)]
pub struct SteeringVelocity {
    pub velocity: Vec2,
    pub max_speed: f32,
}

// ─── Seek ─────────────────────────────────────────────────────────────────────

/// Move in a straight line toward the target at full speed.
#[derive(Debug, Clone)]
pub struct Seek {
    pub target: Vec2,
    pub max_speed: f32,
}

// ─── Flee ─────────────────────────────────────────────────────────────────────

/// Flee from a target position. Only activates when within `flee_radius`.
#[derive(Debug, Clone)]
pub struct Flee {
    pub target: Vec2,
    pub max_speed: f32,
    /// Flee velocity is only generated when within this distance.
    pub flee_radius: f32,
}

// ─── Arrive ───────────────────────────────────────────────────────────────────

/// Decelerate as the target nears. Come to a full stop within `stop_radius`.
#[derive(Debug, Clone)]
pub struct Arrive {
    pub target: Vec2,
    pub max_speed: f32,
    /// Begin decelerating within this distance.
    pub slow_radius: f32,
    /// Zero out velocity within this distance.
    pub stop_radius: f32,
}

// ─── Wander ───────────────────────────────────────────────────────────────────

/// Roam in a random direction, changing direction every `change_interval`.
#[derive(Debug, Clone)]
pub struct Wander {
    pub max_speed: f32,
    /// Direction change interval (seconds).
    pub change_interval: f32,
    /// Optional override for the direction picker. When `Some`, it is called each
    /// time `change_interval` elapses, receiving `(entity_index, previous_dir)` and
    /// returning the new wander direction (should be unit-length). When `None`, a
    /// deterministic built-in placeholder is used (see [`Wander::with_initial_dir`]).
    ///
    /// Set this to plug in real randomness (e.g. via the `rand` crate) without
    /// forking `SteeringSystem` — the override is a plain `fn` pointer so `Wander`
    /// stays `Clone`/`Debug`:
    ///
    /// ```
    /// use engine::{Wander, Vec2};
    /// let w = Wander::new(100.0, 0.5).with_direction_fn(|idx, _prev| {
    ///     let a = (idx as f32 * 2.399963).sin();
    ///     Vec2::new(a.cos(), a.sin())
    /// });
    /// assert!(w.direction_fn.is_some());
    /// ```
    pub direction_fn: Option<fn(u32, Vec2) -> Vec2>,
    pub(crate) timer: f32,
    pub(crate) current_dir: Vec2,
}

impl Wander {
    pub fn new(max_speed: f32, change_interval: f32) -> Self {
        Self {
            max_speed,
            change_interval,
            direction_fn: None,
            timer: 0.0,
            current_dir: Vec2::X,
        }
    }

    /// Sets a custom direction picker (see [`Wander::direction_fn`]). Builder form
    /// of assigning the public `direction_fn` field.
    pub fn with_direction_fn(mut self, f: fn(u32, Vec2) -> Vec2) -> Self {
        self.direction_fn = Some(f);
        self
    }

    /// Like [`Wander::new`] but sets an explicit initial wander direction instead of
    /// the default `Vec2::X`. `dir` is stored as-is (not normalized); the built-in
    /// direction picker will overwrite it on the first `change_interval` expiry.
    ///
    /// # Note
    ///
    /// The built-in direction picker is a **deterministic placeholder** based on
    /// `entity.index()` and the previous direction. Entities created in the same
    /// order will always wander the same pattern. Pass a random initial direction
    /// (or replace the direction-update logic in a subclassed system) for truly
    /// varied behaviour.
    pub fn with_initial_dir(max_speed: f32, change_interval: f32, dir: Vec2) -> Self {
        Self {
            max_speed,
            change_interval,
            direction_fn: None,
            timer: 0.0,
            current_dir: dir,
        }
    }
}

// ─── SteeringSystem ───────────────────────────────────────────────────────────

/// `speed`, lowered so one `dt` step covers at most `dist` — a step longer than the remaining
/// distance would overshoot the target and come back next frame (a Seek chaser jittered on top of
/// its target; Arrive overshot at large `dt`). A non-positive `dt` moves nothing, so no cap.
fn capped_speed(speed: f32, dist: f32, dt: f32) -> f32 {
    if dt > 0.0 {
        speed.min(dist / dt)
    } else {
        speed
    }
}

/// System that evaluates steering behavior components every frame and moves `Transform`.
///
/// Evaluation order is **Seek → Flee → Arrive → Wander**. When an entity has
/// more than one steering component, each pass overwrites `SteeringVelocity` —
/// the **last behavior evaluated wins** (silent last-wins). Attach only one
/// steering component per entity unless the intentional behaviour is to have
/// Wander always override Seek/Flee/Arrive.
#[derive(Default)]
pub struct SteeringSystem {
    seek_scratch: Vec<Entity>,
    flee_scratch: Vec<Entity>,
    arrive_scratch: Vec<Entity>,
    wander_scratch: Vec<Entity>,
    velocity_scratch: Vec<Entity>,
}

impl SteeringSystem {
    /// Schedule label for ordering via `add_system_labeled`.
    pub const LABEL: crate::ecs::schedule::SystemLabel = "engine::steering";

    /// Creates a new `SteeringSystem`. Equivalent to `SteeringSystem::default()`.
    pub fn new() -> Self {
        Self::default()
    }
}

impl System for SteeringSystem {
    fn run(&mut self, world: &mut World, dt: f32) {
        // ── 1. Seek ────────────────────────────────────────────────────────────
        {
            self.seek_scratch.clear();
            self.seek_scratch
                .extend(world.query::<Seek>().map(|(e, _)| e));

            for entity in self.seek_scratch.iter().copied() {
                let (pos, target, max_speed) = {
                    let t = world.get::<Transform>(entity).map(|t| t.position);
                    let seek = world.get::<Seek>(entity).map(|s| (s.target, s.max_speed));
                    match (t, seek) {
                        (Some(p), Some((tgt, ms))) => (p, tgt, ms),
                        _ => continue,
                    }
                };

                let dir = target - pos;
                let velocity = if dir.length_squared() > 1e-6 {
                    dir.normalize() * capped_speed(max_speed, dir.length(), dt)
                } else {
                    Vec2::ZERO
                };

                if let Some(sv) = world.get_mut::<SteeringVelocity>(entity) {
                    sv.velocity = velocity;
                    sv.max_speed = max_speed;
                }
            }
        }

        // ── 2. Flee ────────────────────────────────────────────────────────────
        {
            self.flee_scratch.clear();
            self.flee_scratch
                .extend(world.query::<Flee>().map(|(e, _)| e));

            for entity in self.flee_scratch.iter().copied() {
                let (pos, target, max_speed, flee_radius) = {
                    let t = world.get::<Transform>(entity).map(|t| t.position);
                    let flee = world
                        .get::<Flee>(entity)
                        .map(|f| (f.target, f.max_speed, f.flee_radius));
                    match (t, flee) {
                        (Some(p), Some((tgt, ms, fr))) => (p, tgt, ms, fr),
                        _ => continue,
                    }
                };

                let diff = pos - target;
                let dist = diff.length();
                let velocity = if dist < flee_radius && dist > 1e-6 {
                    diff.normalize() * max_speed
                } else {
                    Vec2::ZERO
                };

                if let Some(sv) = world.get_mut::<SteeringVelocity>(entity) {
                    sv.velocity = velocity;
                    sv.max_speed = max_speed;
                }
            }
        }

        // ── 3. Arrive ──────────────────────────────────────────────────────────
        {
            self.arrive_scratch.clear();
            self.arrive_scratch
                .extend(world.query::<Arrive>().map(|(e, _)| e));

            for entity in self.arrive_scratch.iter().copied() {
                let (pos, target, max_speed, slow_radius, stop_radius) = {
                    let t = world.get::<Transform>(entity).map(|t| t.position);
                    let arrive = world
                        .get::<Arrive>(entity)
                        .map(|a| (a.target, a.max_speed, a.slow_radius, a.stop_radius));
                    match (t, arrive) {
                        (Some(p), Some((tgt, ms, sr, pr))) => (p, tgt, ms, sr, pr),
                        _ => continue,
                    }
                };

                let dir = target - pos;
                let dist = dir.length();
                // The `1e-6` floor comes first: with a negative `stop_radius` an entity sitting on
                // its target used to reach the slow branch and normalise a zero vector (NaN).
                let velocity = if dist <= stop_radius || dist <= 1e-6 {
                    Vec2::ZERO
                } else if dist <= slow_radius {
                    // Linear deceleration
                    let ratio = (dist - stop_radius) / (slow_radius - stop_radius);
                    dir.normalize() * capped_speed(max_speed * ratio, dist, dt)
                } else {
                    dir.normalize() * capped_speed(max_speed, dist, dt)
                };

                if let Some(sv) = world.get_mut::<SteeringVelocity>(entity) {
                    sv.velocity = velocity;
                    sv.max_speed = max_speed;
                }
            }
        }

        // ── 4. Wander ─────────────────────────────────────────────────────────
        {
            self.wander_scratch.clear();
            self.wander_scratch
                .extend(world.query::<Wander>().map(|(e, _)| e));

            for entity in self.wander_scratch.iter().copied() {
                // Advance timer and determine direction
                let (max_speed, current_dir) = {
                    let wander = match world.get_mut::<Wander>(entity) {
                        Some(w) => w,
                        None => continue,
                    };
                    wander.timer += dt;
                    if wander.timer >= wander.change_interval {
                        // Carry leftover time instead of zeroing, so a slow frame (dt larger
                        // than the interval) doesn't insert an extra full-interval gap before
                        // the next direction change. Guard against a zero interval looping.
                        if wander.change_interval > 0.0 {
                            wander.timer -= wander.change_interval;
                        } else {
                            wander.timer = 0.0;
                        }
                        wander.current_dir = match wander.direction_fn {
                            // Caller-supplied picker (e.g. real RNG) — no need to fork the system.
                            Some(pick) => pick(entity.index(), wander.current_dir),
                            // Pseudo-random direction: simple deterministic calculation based on
                            // entity id (use the `rand` crate, or `direction_fn`, in a real project)
                            None => {
                                let seed = (entity.index() as f32 * 1.6180339)
                                    + wander.current_dir.x * 31.7;
                                let angle = (seed.sin() * 6283.185).abs() % std::f32::consts::TAU;
                                Vec2::new(angle.cos(), angle.sin())
                            }
                        };
                    }
                    (wander.max_speed, wander.current_dir)
                };

                if let Some(sv) = world.get_mut::<SteeringVelocity>(entity) {
                    sv.velocity = current_dir * max_speed;
                    sv.max_speed = max_speed;
                }
            }
        }

        // ── 5. Apply movement to Transform ────────────────────────────────────
        {
            self.velocity_scratch.clear();
            self.velocity_scratch
                .extend(world.query::<SteeringVelocity>().map(|(e, _)| e));

            for entity in self.velocity_scratch.iter().copied() {
                let velocity = match world.get::<SteeringVelocity>(entity).map(|sv| sv.velocity) {
                    Some(v) => v,
                    None => continue,
                };

                if let Some(transform) = world.get_mut::<Transform>(entity) {
                    transform.position += velocity * dt;
                }
            }
        }
    }

    fn name(&self) -> &'static str {
        "SteeringSystem"
    }
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::Transform;
    use crate::ecs::World;
    use glam::Vec2;

    fn make_world_with_transform(pos: Vec2) -> (World, Entity) {
        let mut world = World::new();
        let e = world.spawn();
        world.add_component(
            e,
            Transform {
                position: pos,
                scale: Vec2::ONE,
                rotation: 0.0,
                z: 0.0,
            },
        );
        (world, e)
    }

    fn pos_of(world: &World, e: Entity) -> Vec2 {
        world.get::<Transform>(e).unwrap().position
    }

    /// Pins the documented behaviour on [`SteeringVelocity`]: removing the behaviour leaves the
    /// last velocity applied; zeroing it stops the entity.
    #[test]
    fn removing_a_behaviour_keeps_the_last_velocity() {
        let (mut world, e) = make_world_with_transform(Vec2::ZERO);
        world.add_component(e, SteeringVelocity::default());
        world.add_component(
            e,
            Seek {
                target: Vec2::new(100.0, 0.0),
                max_speed: 10.0,
            },
        );
        let mut sys = SteeringSystem::default();
        sys.run(&mut world, 1.0);
        world.remove_component::<Seek>(e);
        sys.run(&mut world, 1.0);
        assert_eq!(pos_of(&world, e), Vec2::new(20.0, 0.0), "still sliding");
        world.get_mut::<SteeringVelocity>(e).unwrap().velocity = Vec2::ZERO;
        sys.run(&mut world, 1.0);
        assert_eq!(pos_of(&world, e), Vec2::new(20.0, 0.0), "stopped");
    }

    /// Group 6 backlog: `Arrive` with a negative `stop_radius` sitting on its target normalised a
    /// zero vector — NaN position from then on.
    #[test]
    fn arrive_negative_stop_radius_on_target_stays_finite() {
        let (mut world, e) = make_world_with_transform(Vec2::new(3.0, 4.0));
        world.add_component(e, SteeringVelocity::default());
        world.add_component(
            e,
            Arrive {
                target: Vec2::new(3.0, 4.0),
                max_speed: 100.0,
                slow_radius: 10.0,
                stop_radius: -1.0,
            },
        );
        let mut sys = SteeringSystem::default();
        for _ in 0..3 {
            sys.run(&mut world, 0.016);
        }
        assert_eq!(pos_of(&world, e), Vec2::new(3.0, 4.0));
    }

    /// Group 6 backlog: a step longer than the remaining distance must land on the target, not
    /// overshoot it (Seek chasers jittered on top of the player; Arrive overshot at large dt).
    #[test]
    fn seek_and_arrive_do_not_overshoot_the_target() {
        let target = Vec2::new(1.0, 0.0);
        let (mut world, e) = make_world_with_transform(Vec2::ZERO);
        world.add_component(e, SteeringVelocity::default());
        world.add_component(
            e,
            Seek {
                target,
                max_speed: 100.0,
            },
        );
        let mut sys = SteeringSystem::default();
        sys.run(&mut world, 0.1); // a 10-unit step toward a target 1 unit away
        assert!(
            (pos_of(&world, e) - target).length() < 1e-5,
            "seek: {:?}",
            pos_of(&world, e)
        );
        sys.run(&mut world, 0.1);
        assert!(
            (pos_of(&world, e) - target).length() < 1e-5,
            "seek stays: {:?}",
            pos_of(&world, e)
        );

        let target = Vec2::new(5.0, 0.0);
        let (mut world, e) = make_world_with_transform(Vec2::ZERO);
        world.add_component(e, SteeringVelocity::default());
        world.add_component(
            e,
            Arrive {
                target,
                max_speed: 100.0,
                slow_radius: 1.0,
                stop_radius: 0.0,
            },
        );
        sys.run(&mut world, 0.1);
        assert!(
            (pos_of(&world, e) - target).length() < 1e-5,
            "arrive: {:?}",
            pos_of(&world, e)
        );
    }

    #[test]
    fn seek_generates_velocity_toward_target() {
        let (mut world, e) = make_world_with_transform(Vec2::ZERO);
        world.add_component(e, SteeringVelocity::default());
        world.add_component(
            e,
            Seek {
                target: Vec2::new(100.0, 0.0),
                max_speed: 200.0,
            },
        );

        let mut sys = SteeringSystem::default();
        sys.run(&mut world, 0.016);

        let sv = world
            .query::<SteeringVelocity>()
            .find(|(en, _)| *en == e)
            .map(|(_, sv)| sv.velocity)
            .unwrap();

        // Should move right (+x)
        assert!(sv.x > 0.0, "velocity.x should be positive, got {}", sv.x);
        assert!(sv.y.abs() < 1e-4, "velocity.y should be ~0, got {}", sv.y);
        let speed = sv.length();
        assert!(
            (speed - 200.0).abs() < 1e-3,
            "speed should equal max_speed=200, got {speed}"
        );
    }

    #[test]
    fn arrive_stops_within_stop_radius() {
        // Same position as target — within stop_radius(5.0)
        let (mut world, e) = make_world_with_transform(Vec2::new(1.0, 0.0));
        world.add_component(e, SteeringVelocity::default());
        world.add_component(
            e,
            Arrive {
                target: Vec2::new(2.0, 0.0), // distance 1.0 < stop_radius=5.0
                max_speed: 200.0,
                slow_radius: 50.0,
                stop_radius: 5.0,
            },
        );

        let mut sys = SteeringSystem::default();
        sys.run(&mut world, 0.016);

        let sv = world
            .query::<SteeringVelocity>()
            .find(|(en, _)| *en == e)
            .map(|(_, sv)| sv.velocity)
            .unwrap();

        assert!(
            sv.length() < 1e-5,
            "velocity should be ~0 within stop_radius, got {sv:?}"
        );
    }

    #[test]
    fn wander_direction_fn_overrides_builtin_picker() {
        // The override always points +y; once change_interval elapses, the wander
        // direction (hence velocity) must follow it rather than the deterministic
        // builtin picker — proving the RNG is swappable without forking the system.
        let (mut world, e) = make_world_with_transform(Vec2::ZERO);
        world.add_component(e, SteeringVelocity::default());
        world.add_component(
            e,
            Wander::new(100.0, 0.1).with_direction_fn(|_idx, _prev| Vec2::new(0.0, 1.0)),
        );

        let mut sys = SteeringSystem::default();
        // dt exceeds change_interval, so the picker fires this tick.
        sys.run(&mut world, 0.2);

        let sv = world
            .query::<SteeringVelocity>()
            .find(|(en, _)| *en == e)
            .map(|(_, sv)| sv.velocity)
            .unwrap();

        assert!(
            sv.x.abs() < 1e-5,
            "override sets dir=+y, velocity.x should be ~0, got {}",
            sv.x
        );
        assert!(
            (sv.y - 100.0).abs() < 1e-3,
            "velocity should be +y * max_speed=100, got {sv:?}"
        );
    }

    #[test]
    fn flee_zero_velocity_outside_radius() {
        // flee_radius = 50, entity is 100 away from target
        let (mut world, e) = make_world_with_transform(Vec2::new(100.0, 0.0));
        world.add_component(e, SteeringVelocity::default());
        world.add_component(
            e,
            Flee {
                target: Vec2::ZERO,
                max_speed: 200.0,
                flee_radius: 50.0,
            },
        );

        let mut sys = SteeringSystem::default();
        sys.run(&mut world, 0.016);

        let sv = world
            .query::<SteeringVelocity>()
            .find(|(en, _)| *en == e)
            .map(|(_, sv)| sv.velocity)
            .unwrap();

        assert!(
            sv.length() < 1e-5,
            "velocity outside flee_radius should be 0, got {sv:?}"
        );
    }

    #[test]
    fn flee_generates_velocity_inside_radius() {
        // distance 30 < flee_radius 50
        let (mut world, e) = make_world_with_transform(Vec2::new(30.0, 0.0));
        world.add_component(e, SteeringVelocity::default());
        world.add_component(
            e,
            Flee {
                target: Vec2::ZERO,
                max_speed: 200.0,
                flee_radius: 50.0,
            },
        );

        let mut sys = SteeringSystem::default();
        sys.run(&mut world, 0.016);

        let sv = world
            .query::<SteeringVelocity>()
            .find(|(en, _)| *en == e)
            .map(|(_, sv)| sv.velocity)
            .unwrap();

        // Flee direction = +x (target is origin, position is at +x)
        assert!(
            sv.x > 0.0,
            "flee velocity.x should be positive (away from origin)"
        );
        assert!(
            (sv.length() - 200.0).abs() < 1e-3,
            "flee speed should be max_speed when inside radius"
        );
    }

    /// Regression guard for the O(1) per-entity lookup refactor (was O(N²)
    /// `query().find()` self-scans): with many seekers, *every* one must resolve
    /// its own `Seek`/`Transform`/`SteeringVelocity` and advance toward a shared
    /// target in a single tick. A lookup that crossed entity wires would fail this.
    #[test]
    fn many_seekers_each_advance_toward_shared_target() {
        let mut world = World::new();
        let target = Vec2::new(500.0, 500.0);
        let n = 64;

        // Ring of seekers around the target, each at a distinct position.
        let mut entities = Vec::with_capacity(n);
        for i in 0..n {
            let angle = (i as f32 / n as f32) * std::f32::consts::TAU;
            let pos = target + Vec2::new(angle.cos(), angle.sin()) * 200.0;
            let e = world.spawn();
            world.add_component(
                e,
                Transform {
                    position: pos,
                    scale: Vec2::ONE,
                    rotation: 0.0,
                    z: 0.0,
                },
            );
            world.add_component(e, SteeringVelocity::default());
            world.add_component(
                e,
                Seek {
                    target,
                    max_speed: 100.0,
                },
            );
            entities.push((e, pos));
        }

        let dt = 0.1;
        let mut sys = SteeringSystem::default();
        sys.run(&mut world, dt);

        for (e, start) in entities {
            let now = world
                .query::<Transform>()
                .find(|(en, _)| *en == e)
                .map(|(_, t)| t.position)
                .unwrap();
            // Each seeker moved (Transform changed) and got strictly closer to
            // the shared target — proving its own components were read, not a
            // neighbour's.
            assert!(
                now.distance(target) < start.distance(target) - 1.0,
                "seeker {e:?} should be closer to target after one tick"
            );
            let expected_speed = 100.0 * dt;
            assert!(
                (now.distance(start) - expected_speed).abs() < 1e-2,
                "seeker {e:?} should advance max_speed*dt = {expected_speed}"
            );
        }
    }
}
