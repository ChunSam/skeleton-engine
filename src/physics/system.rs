use std::collections::{HashMap, HashSet};

use glam::Vec2;
use rapier2d::prelude::ColliderHandle as RapierColliderHandle;
use rapier2d::prelude::RigidBodyHandle as RapierBodyHandle;

use crate::components::Transform;
use crate::ecs::{Entity, Events, System, World};
use crate::physics::body::PhysicsBody;
use crate::physics::events::{CollisionEvent, TriggerEvent};
use crate::physics::world::{BodyHandle, PhysicsWorld, TilemapColliders};

/// General-purpose physics system: steps the simulation every frame and syncs transforms.
///
/// Positions and sizes used when creating bodies in `PhysicsWorld` are in physics units.
/// This system multiplies Rapier results by `pixels_per_unit` to write pixel coordinates
/// into `Transform.position`. For example, `pixels_per_unit = 50.0` means 1 physics unit
/// equals 50 screen pixels.
///
/// In addition to position, it also **syncs the body's rotation angle to `Transform.rotation`
/// (radians)** — so sprites on freely-rotating bodies (hinge arms, etc.) turn with the
/// physics simulation. Bodies with `lock_rotation: true` always have angle 0, so syncing
/// them is a no-op.
///
/// # Setup
///
/// `PhysicsWorld` is managed as a **World resource**, not inside this system. Before use,
/// insert it via `world.insert_resource(physics)` and register only `PhysicsSystem::new(ppu)`
/// as a system.
///
/// ```ignore
/// let physics = PhysicsWorld::new(gravity);
/// app.world.insert_resource(physics);
/// app.add_system(PhysicsSystem::new(50.0));
/// ```
///
/// To access the physics world from other systems or game code, use
/// `world.resource_mut::<PhysicsWorld>()`.
///
/// # Event registration
///
/// Collision and trigger events are silently discarded if the corresponding event bus has
/// not been registered. Call the following during app setup to receive them:
///
/// ```ignore
/// app.register_event::<engine::CollisionEvent>();
/// app.register_event::<engine::TriggerEvent>();
/// ```
///
/// If contacts or intersections are detected but the bus is absent, a `log::warn!` is
/// emitted once per missing type so the omission is visible in the console.
pub struct PhysicsSystem {
    /// Pixels per physics unit ratio. Example: 50.0 → 1 unit = 50 px.
    pub pixels_per_unit: f32,
    /// Entity pairs touching / overlapping as of last frame. Kept per **entity** pair, not
    /// collider pair: one entity may own many colliders (a tilemap's tiles, extra colliders on
    /// a body), and a character straddling two tiles is one contact, not two. Storing entities
    /// also lets a pair end with `Stopped` after one side despawned — no handle lookup needed.
    active_contacts: HashSet<(Entity, Entity)>,
    active_intersections: HashSet<(Entity, Entity)>,
    // Per-frame scratch buffers reused via clear() to avoid per-frame allocations.
    col_map: HashMap<RapierColliderHandle, Entity>,
    current_contacts: HashSet<(Entity, Entity)>,
    current_intersections: HashSet<(Entity, Entity)>,
    body_pairs: Vec<(Entity, BodyHandle)>,
    /// Scratch rigid-body→entity map, so extra colliders on a `PhysicsBody`'s body resolve.
    body_map: HashMap<RapierBodyHandle, Entity>,
    /// [`PhysicsWorld::instance_id`] of the world the contact sets above describe. A different
    /// id means a scene reset swapped the world in, so the remembered sets are meaningless.
    world_id: Option<u64>,
    // Scratch Vecs for entity-pair events — reused each frame (clear → fill → drain).
    col_started: Vec<(Entity, Entity)>,
    col_stopped: Vec<(Entity, Entity)>,
    trig_entered: Vec<(Entity, Entity)>,
    trig_exited: Vec<(Entity, Entity)>,
    // Guard flags: emit the missing-registration warning at most once per event type.
    warned_missing_collision_events: bool,
    warned_missing_trigger_events: bool,
}

impl PhysicsSystem {
    pub fn new(pixels_per_unit: f32) -> Self {
        debug_assert!(
            pixels_per_unit > 0.0,
            "PhysicsSystem::new requires pixels_per_unit > 0"
        );
        Self {
            pixels_per_unit: pixels_per_unit.max(f32::EPSILON),
            active_contacts: HashSet::new(),
            active_intersections: HashSet::new(),
            col_map: HashMap::new(),
            current_contacts: HashSet::new(),
            current_intersections: HashSet::new(),
            body_pairs: Vec::new(),
            body_map: HashMap::new(),
            world_id: None,
            col_started: Vec::new(),
            col_stopped: Vec::new(),
            trig_entered: Vec::new(),
            trig_exited: Vec::new(),
            warned_missing_collision_events: false,
            warned_missing_trigger_events: false,
        }
    }
}

/// Computes the started and stopped entity pairs by diffing `current` against `previous`,
/// then advances `previous` to match `current`.
///
/// Pairs in `current` but not `previous` → appended to `started`.
/// Pairs in `previous` but not `current` → appended to `stopped`.
fn diff_pairs(
    previous: &mut HashSet<(Entity, Entity)>,
    current: &HashSet<(Entity, Entity)>,
    started: &mut Vec<(Entity, Entity)>,
    stopped: &mut Vec<(Entity, Entity)>,
) {
    started.extend(current.difference(previous).copied());
    stopped.extend(previous.difference(current).copied());
    previous.clone_from(current);
}

/// The two colliders' owning entities as a normalised pair, or `None` if either collider has
/// no owner or both belong to the same entity (a body's own colliders touching each other).
///
/// Normalising by entity (index, then generation) makes the set diff independent of which
/// slot rapier puts each collider in, and gives events a stable argument order.
fn entity_pair(
    col_map: &HashMap<RapierColliderHandle, Entity>,
    c1: RapierColliderHandle,
    c2: RapierColliderHandle,
) -> Option<(Entity, Entity)> {
    let (&a, &b) = (col_map.get(&c1)?, col_map.get(&c2)?);
    if a == b {
        return None;
    }
    let key = |e: Entity| (e.index(), e.generation());
    Some(if key(a) <= key(b) { (a, b) } else { (b, a) })
}

impl PhysicsSystem {
    /// Schedule label for ordering via `add_system_labeled` (e.g. `.after(PhysicsSystem::LABEL)`).
    pub const LABEL: crate::ecs::schedule::SystemLabel = "engine::physics";
}

impl System for PhysicsSystem {
    fn run(&mut self, world: &mut World, dt: f32) {
        let Some(mut physics) = world.remove_resource::<PhysicsWorld>() else {
            return;
        };

        // A scene reset drops `PhysicsWorld` but not this system. The new world reuses rapier
        // handles from 0, so last scene's pairs would read as "still touching" (no `Started` /
        // `Entered` after a restart) or end as `Stopped` for despawned entities. Forget them.
        if self.world_id != Some(physics.instance_id()) {
            self.world_id = Some(physics.instance_id());
            self.active_contacts.clear();
            self.active_intersections.clear();
        }

        physics.step(dt);

        // ── Build collider→entity map (reused for both diff passes) ───────────
        // Three owners: a `PhysicsBody`'s own collider; any other collider attached to that
        // body (a foot sensor, a hitbox); and tile colliders owned by a `TilemapColliders`
        // entity. Mapping only the first dropped every contact with the other two.
        self.col_map.clear();
        self.body_map.clear();
        for (e, b) in world.query::<PhysicsBody>() {
            self.col_map.insert(b.collider_handle.0, e);
            self.body_map.insert(b.rigid_body_handle.0, e);
        }
        // No "every collider is already mapped" shortcut by count: a `PhysicsBody` whose rapier
        // body was removed still adds a (stale) entry, so equal counts do not mean coverage.
        for (h, c) in physics.collider_set.iter() {
            if let Some(&e) = c.parent().and_then(|rb| self.body_map.get(&rb)) {
                self.col_map.entry(h).or_insert(e);
            }
        }
        for (e, tiles) in world.query::<TilemapColliders>() {
            for h in tiles.collider_handles() {
                self.col_map.entry(h).or_insert(e);
            }
        }

        // ── Collision event diff (per entity pair) ────────────────────────────
        self.current_contacts.clear();
        self.current_contacts.extend(
            physics
                .narrow_phase
                .contact_pairs()
                .filter(|p| p.has_any_active_contact)
                .filter_map(|p| entity_pair(&self.col_map, p.collider1, p.collider2)),
        );

        self.col_started.clear();
        self.col_stopped.clear();
        diff_pairs(
            &mut self.active_contacts,
            &self.current_contacts,
            &mut self.col_started,
            &mut self.col_stopped,
        );

        if !self.col_started.is_empty() || !self.col_stopped.is_empty() {
            if let Some(bus) = world.resource_mut::<Events<CollisionEvent>>() {
                for &(e1, e2) in &self.col_started {
                    bus.send(CollisionEvent::Started(e1, e2));
                }
                for &(e1, e2) in &self.col_stopped {
                    bus.send(CollisionEvent::Stopped(e1, e2));
                }
            } else if !self.warned_missing_collision_events {
                log::warn!(
                    "PhysicsSystem: CollisionEvent bus not found — collision events are \
                     being dropped. Call `app.register_event::<CollisionEvent>()` during setup."
                );
                self.warned_missing_collision_events = true;
            }
        }
        // ── end collision event diff ──────────────────────────────────────────

        // ── Sensor event diff ─────────────────────────────────────────────────
        self.current_intersections.clear();
        self.current_intersections.extend(
            physics
                .narrow_phase
                .intersection_pairs()
                .filter(|(_, _, intersecting)| *intersecting)
                .filter_map(|(c1, c2, _)| entity_pair(&self.col_map, c1, c2)),
        );

        self.trig_entered.clear();
        self.trig_exited.clear();
        diff_pairs(
            &mut self.active_intersections,
            &self.current_intersections,
            &mut self.trig_entered,
            &mut self.trig_exited,
        );

        if !self.trig_entered.is_empty() || !self.trig_exited.is_empty() {
            if let Some(bus) = world.resource_mut::<Events<TriggerEvent>>() {
                for &(e1, e2) in &self.trig_entered {
                    bus.send(TriggerEvent::Entered(e1, e2));
                }
                for &(e1, e2) in &self.trig_exited {
                    bus.send(TriggerEvent::Exited(e1, e2));
                }
            } else if !self.warned_missing_trigger_events {
                log::warn!(
                    "PhysicsSystem: TriggerEvent bus not found — trigger/sensor events are \
                     being dropped. Call `app.register_event::<TriggerEvent>()` during setup."
                );
                self.warned_missing_trigger_events = true;
            }
        }
        // ── end sensor event diff ─────────────────────────────────────────────

        // borrow checker: collect (entity, handle) pairs first so we can re-borrow world
        self.body_pairs.clear();
        self.body_pairs.extend(
            world
                .query::<PhysicsBody>()
                .map(|(e, b)| (e, b.rigid_body_handle)),
        );

        let scale = self.pixels_per_unit.max(f32::EPSILON);
        for &(entity, handle) in &self.body_pairs {
            if let Some(body) = physics.rigid_body_set.get(handle.0) {
                let t = *body.translation();
                let angle = body.rotation().angle();
                // Only write rotation back when the body actually owns it. A rotation-LOCKED
                // body's rapier angle is pinned at 0, so copying it into the Transform
                // clobbered whatever rotation the game had set itself — a sprite facing, a
                // turret aim, a tilted platform — with 0, every single frame. The sync was
                // documented as a no-op for locked bodies; it was the exact opposite, and the
                // guard test could not see it because it only checked unlocked bodies.
                let owns_rotation = !body.is_rotation_locked();
                if let Some(tr) = world.get_mut::<Transform>(entity) {
                    tr.position = Vec2::new(t.x * scale, t.y * scale);
                    if owns_rotation {
                        tr.rotation = angle;
                    }
                }
            }
        }

        world.insert_resource(physics);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::Transform;
    use crate::physics::events::{CollisionEvent, TriggerEvent};

    #[test]
    fn sensor_intersection_emits_trigger_entered() {
        let mut physics = PhysicsWorld::new(Vec2::ZERO);
        let (sensor_body, sensor_col) = physics.add_sensor_box(Vec2::ZERO, 1.0, 1.0);
        let (actor_body, actor_col) = physics.add_dynamic_box(Vec2::ZERO, 0.5, 0.5, false);

        let mut world = World::new();
        world.insert_resource(physics);
        world.insert_resource(Events::<TriggerEvent>::default());
        let mut system = PhysicsSystem::new(1.0);

        let sensor = world.spawn();
        world.add_component(
            sensor,
            PhysicsBody {
                rigid_body_handle: sensor_body,
                collider_handle: sensor_col,
            },
        );
        world.add_component(sensor, Transform::default());

        let actor = world.spawn();
        world.add_component(
            actor,
            PhysicsBody {
                rigid_body_handle: actor_body,
                collider_handle: actor_col,
            },
        );
        world.add_component(actor, Transform::default());

        system.run(&mut world, 1.0 / 60.0);

        let events = world.resource::<Events<TriggerEvent>>().unwrap().read();
        assert_eq!(events, &[TriggerEvent::Entered(sensor, actor)]);
    }

    #[test]
    fn missing_event_bus_does_not_panic() {
        // Events<CollisionEvent> and Events<TriggerEvent> are NOT registered here.
        // PhysicsSystem must not panic and must set the warned flags after the first frame
        // with active contacts/intersections.
        let mut physics = PhysicsWorld::new(Vec2::ZERO);
        // Two overlapping boxes → immediate contact on step.
        let (rb1, col1) = physics.add_dynamic_box(Vec2::ZERO, 0.5, 0.5, false);
        let (rb2, col2) = physics.add_dynamic_box(Vec2::new(0.1, 0.0), 0.5, 0.5, false);

        let mut world = World::new();
        world.insert_resource(physics);
        // Deliberately omit register_event for both types.
        let mut system = PhysicsSystem::new(1.0);

        let e1 = world.spawn();
        world.add_component(
            e1,
            PhysicsBody {
                rigid_body_handle: rb1,
                collider_handle: col1,
            },
        );
        world.add_component(e1, Transform::default());

        let e2 = world.spawn();
        world.add_component(
            e2,
            PhysicsBody {
                rigid_body_handle: rb2,
                collider_handle: col2,
            },
        );
        world.add_component(e2, Transform::default());

        // Must not panic even though both event buses are absent.
        system.run(&mut world, 1.0 / 60.0);
    }

    #[test]
    #[should_panic(expected = "PhysicsSystem::new requires pixels_per_unit > 0")]
    fn non_positive_pixels_per_unit_is_clamped() {
        let _ = PhysicsSystem::new(0.0);
    }

    #[test]
    fn syncs_body_rotation_to_transform() {
        // The angle of a rotating dynamic body must be synced to Transform.rotation.
        let mut physics = PhysicsWorld::new(Vec2::ZERO);
        let (rb, col) = physics.add_dynamic_box(Vec2::ZERO, 0.5, 0.5, false);
        physics.rigid_body_mut(rb).unwrap().set_angvel(3.0, true);

        let mut world = World::new();
        world.insert_resource(physics);
        let mut system = PhysicsSystem::new(1.0);
        let e = world.spawn();
        world.add_component(
            e,
            PhysicsBody {
                rigid_body_handle: rb,
                collider_handle: col,
            },
        );
        world.add_component(e, Transform::default());

        let dt = 1.0 / 60.0;
        system.run(&mut world, dt);

        let rotation = world.get_mut::<Transform>(e).unwrap().rotation;
        // angvel 3.0 rad/s integrated over dt → ~0.05 rad. Without sync it stays at 0.
        assert!(
            (rotation - 3.0 * dt).abs() < 1e-2,
            "rotation must match body angle (≈angvel*dt): {rotation}"
        );
    }

    #[test]
    fn stopped_event_emitted_when_contacting_entity_despawns() {
        // Two boxes overlapping → contact on frame 1. Despawn one entity on frame 2.
        // A `CollisionEvent::Stopped` must still be emitted with both entity ids.
        let mut physics = PhysicsWorld::new(Vec2::ZERO);
        let (rb1, col1) = physics.add_dynamic_box(Vec2::ZERO, 0.5, 0.5, false);
        let (rb2, col2) = physics.add_dynamic_box(Vec2::new(0.1, 0.0), 0.5, 0.5, false);

        let mut world = World::new();
        world.insert_resource(physics);
        world.insert_resource(Events::<CollisionEvent>::default());
        let mut system = PhysicsSystem::new(1.0);

        let e1 = world.spawn();
        world.add_component(
            e1,
            PhysicsBody {
                rigid_body_handle: rb1,
                collider_handle: col1,
            },
        );
        world.add_component(e1, Transform::default());

        let e2 = world.spawn();
        world.add_component(
            e2,
            PhysicsBody {
                rigid_body_handle: rb2,
                collider_handle: col2,
            },
        );
        world.add_component(e2, Transform::default());

        // Frame 1: step the simulation so a contact is registered.
        system.run(&mut world, 1.0 / 60.0);

        // Flush events so we only see events from frame 2.
        world
            .resource_mut::<Events<CollisionEvent>>()
            .unwrap()
            .flush();

        // "Despawn" e2 by removing its PhysicsBody component — it will vanish from
        // col_map but its collider handle is still known from prev_col_map.
        world.remove_component::<PhysicsBody>(e2);

        // Frame 2: step again; the contact pair is gone from narrow_phase's side too
        // because the body was removed, so a Stopped event should fire.
        system.run(&mut world, 1.0 / 60.0);

        let events = world.resource::<Events<CollisionEvent>>().unwrap().read();
        let stopped = events.iter().any(|ev| {
            matches!(ev, CollisionEvent::Stopped(a, b) if (*a == e1 && *b == e2) || (*a == e2 && *b == e1))
        });
        assert!(
            stopped,
            "Stopped event must be emitted when a contacting entity is despawned; events: {events:?}"
        );
    }

    #[test]
    fn locked_rotation_body_keeps_zero_rotation() {
        // A rotation-locked body stays at angle 0 even with torque — verifies syncing is harmless.
        let mut physics = PhysicsWorld::new(Vec2::ZERO);
        let (rb, col) = physics.add_dynamic_box(Vec2::ZERO, 0.5, 0.5, true);
        physics
            .rigid_body_mut(rb)
            .unwrap()
            .apply_torque_impulse(5.0, true);

        let mut world = World::new();
        world.insert_resource(physics);
        let mut system = PhysicsSystem::new(1.0);
        let e = world.spawn();
        world.add_component(
            e,
            PhysicsBody {
                rigid_body_handle: rb,
                collider_handle: col,
            },
        );
        world.add_component(e, Transform::default());

        system.run(&mut world, 1.0 / 60.0);

        let rotation = world.get_mut::<Transform>(e).unwrap().rotation;
        assert!(
            rotation.abs() < 1e-6,
            "rotation-locked body must keep rotation 0: {rotation}"
        );
    }

    /// A rotation-locked body must not have its `Transform.rotation` **overwritten**.
    ///
    /// The guard test above starts from `Transform::default()` (rotation 0), so writing rapier's
    /// pinned 0 back over it is indistinguishable from leaving it alone — it could never see the
    /// defect. The sync was documented as a no-op for locked bodies; in fact it clobbered any
    /// rotation the game had set itself (a sprite facing, a turret aim, a tilted platform) with
    /// 0, every single frame, so the value simply refused to stick.
    #[test]
    fn locked_rotation_body_does_not_clobber_a_game_set_rotation() {
        let mut physics = PhysicsWorld::new(Vec2::ZERO);
        let (rb, col) = physics.add_dynamic_box(Vec2::ZERO, 0.5, 0.5, true);

        let mut world = World::new();
        world.insert_resource(physics);
        let mut system = PhysicsSystem::new(1.0);
        let e = world.spawn();
        world.add_component(
            e,
            PhysicsBody {
                rigid_body_handle: rb,
                collider_handle: col,
            },
        );
        world.add_component(e, Transform::default());
        // The game aims the sprite itself — physics does not own this value.
        world.get_mut::<Transform>(e).unwrap().rotation = 1.25;

        system.run(&mut world, 1.0 / 60.0);

        let rotation = world.get_mut::<Transform>(e).unwrap().rotation;
        assert!(
            (rotation - 1.25).abs() < 1e-6,
            "a rotation-locked body must leave the game's rotation alone, got {rotation}"
        );
    }

    /// `despawn_with_body` must remove the rapier body, not just the entity.
    ///
    /// `World::despawn` drops only the `PhysicsBody` component; the rigid body and collider live
    /// in `PhysicsWorld`, so they stayed behind as an invisible solid that kept colliding — and
    /// were never reclaimed, leaking one body per spawn/despawn cycle.
    #[test]
    fn despawn_with_body_removes_the_rapier_body() {
        let mut physics = PhysicsWorld::new(Vec2::ZERO);
        let (rb, col) = physics.add_dynamic_box(Vec2::ZERO, 0.5, 0.5, false);

        let mut world = World::new();
        world.insert_resource(physics);
        let e = world.spawn();
        world.add_component(
            e,
            PhysicsBody {
                rigid_body_handle: rb,
                collider_handle: col,
            },
        );
        world.add_component(e, Transform::default());

        crate::physics::despawn_with_body(&mut world, e);

        assert!(!world.is_alive(e), "the entity must be despawned");
        let physics = world.resource::<PhysicsWorld>().unwrap();
        assert!(
            physics.rigid_body(rb).is_none(),
            "the rigid body outlived its entity — an invisible ghost that keeps colliding"
        );
    }

    // ── Task 2: ordered_pair symmetry for contacts ────────────────────────────

    /// Two overlapping boxes stepped for ~10 frames must emit exactly ONE
    /// `CollisionEvent::Started` and zero spurious repeats.
    #[test]
    fn contact_started_emitted_exactly_once() {
        let mut physics = PhysicsWorld::new(Vec2::ZERO);
        let (rb1, col1) = physics.add_dynamic_box(Vec2::ZERO, 0.5, 0.5, false);
        let (rb2, col2) = physics.add_dynamic_box(Vec2::new(0.1, 0.0), 0.5, 0.5, false);

        let mut world = World::new();
        world.insert_resource(physics);
        world.insert_resource(Events::<CollisionEvent>::default());
        let mut system = PhysicsSystem::new(1.0);

        let e1 = world.spawn();
        world.add_component(
            e1,
            PhysicsBody {
                rigid_body_handle: rb1,
                collider_handle: col1,
            },
        );
        world.add_component(e1, Transform::default());

        let e2 = world.spawn();
        world.add_component(
            e2,
            PhysicsBody {
                rigid_body_handle: rb2,
                collider_handle: col2,
            },
        );
        world.add_component(e2, Transform::default());

        let dt = 1.0 / 60.0;
        let mut started_count = 0usize;
        for _ in 0..10 {
            system.run(&mut world, dt);
            if let Some(bus) = world.resource_mut::<Events<CollisionEvent>>() {
                for ev in bus.read() {
                    if matches!(ev, CollisionEvent::Started(_, _)) {
                        started_count += 1;
                    }
                }
                bus.flush();
            }
        }
        assert_eq!(
            started_count, 1,
            "exactly one Started event expected over 10 frames, got {started_count}"
        );
    }

    // ── Task 3: reused scratch Vecs have identical behaviour ─────────────────

    /// Verifies that reusing the promoted scratch Vecs does not accumulate stale
    /// data across frames: stepping 3 disjoint contact phases produces clean events.
    #[test]
    fn scratch_vecs_cleared_between_frames() {
        // Two boxes touching for 1 frame only — we remove PhysicsBody immediately after
        // the first frame so no residual data should appear on frame 2.
        let mut physics = PhysicsWorld::new(Vec2::ZERO);
        let (rb1, col1) = physics.add_dynamic_box(Vec2::ZERO, 0.5, 0.5, false);
        let (rb2, col2) = physics.add_dynamic_box(Vec2::new(0.1, 0.0), 0.5, 0.5, false);

        let mut world = World::new();
        world.insert_resource(physics);
        world.insert_resource(Events::<CollisionEvent>::default());
        let mut system = PhysicsSystem::new(1.0);

        let e1 = world.spawn();
        world.add_component(
            e1,
            PhysicsBody {
                rigid_body_handle: rb1,
                collider_handle: col1,
            },
        );
        world.add_component(e1, Transform::default());

        let e2 = world.spawn();
        world.add_component(
            e2,
            PhysicsBody {
                rigid_body_handle: rb2,
                collider_handle: col2,
            },
        );
        world.add_component(e2, Transform::default());

        // Frame 1: contact starts.
        system.run(&mut world, 1.0 / 60.0);
        world
            .resource_mut::<Events<CollisionEvent>>()
            .unwrap()
            .flush();

        // Remove both PhysicsBodies so no entity maps on frame 2.
        world.remove_component::<PhysicsBody>(e1);
        world.remove_component::<PhysicsBody>(e2);

        // Frame 2: with the entity↔collider mapping removed, the prior contact resolves to a
        // single Stopped event (the contact genuinely ended for these entities).
        system.run(&mut world, 1.0 / 60.0);
        let f2_len = world
            .resource::<Events<CollisionEvent>>()
            .unwrap()
            .read()
            .len();
        assert_eq!(f2_len, 1, "frame 2 should emit exactly one Stopped event");
        world
            .resource_mut::<Events<CollisionEvent>>()
            .unwrap()
            .flush();

        // Frame 3: the reused scratch event vecs must be cleared between frames — no stale leak.
        system.run(&mut world, 1.0 / 60.0);
        let events_f3 = world.resource::<Events<CollisionEvent>>().unwrap().read();
        assert!(
            events_f3.is_empty(),
            "no stale events expected on frame 3; got: {events_f3:?}"
        );
    }

    // ── Group 5: scene reset + non-PhysicsBody colliders ─────────────────────

    fn spawn_body(
        world: &mut World,
        rb: BodyHandle,
        col: crate::physics::world::ColliderHandle,
    ) -> Entity {
        let e = world.spawn();
        world.add_component(
            e,
            PhysicsBody {
                rigid_body_handle: rb,
                collider_handle: col,
            },
        );
        world.add_component(e, Transform::default());
        e
    }

    /// A scene reset drops `PhysicsWorld` (scene state) but an App-level `PhysicsSystem`
    /// survives. The new world reuses rapier handles from 0, so the system's remembered
    /// contact set made the same layout look "still touching" — no `Started` after a restart.
    #[test]
    fn fresh_physics_world_after_reset_emits_started_again() {
        let build = |world: &mut World| -> (Entity, Entity) {
            let mut physics = PhysicsWorld::new(Vec2::ZERO);
            let (rb1, col1) = physics.add_dynamic_box(Vec2::ZERO, 0.5, 0.5, false);
            let (rb2, col2) = physics.add_dynamic_box(Vec2::new(0.1, 0.0), 0.5, 0.5, false);
            world.insert_resource(physics);
            world.insert_resource(Events::<CollisionEvent>::default());
            (spawn_body(world, rb1, col1), spawn_body(world, rb2, col2))
        };
        let mut system = PhysicsSystem::new(1.0);

        let mut world = World::new();
        build(&mut world);
        system.run(&mut world, 1.0 / 60.0);

        // "Scene reset": a brand-new World with the same layout; the system object survives.
        let mut world = World::new();
        let (a, b) = build(&mut world);
        system.run(&mut world, 1.0 / 60.0);

        let events = world.resource::<Events<CollisionEvent>>().unwrap().read();
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, CollisionEvent::Started(x, y)
                if (*x == a && *y == b) || (*x == b && *y == a))),
            "a restarted scene must see its first contact as Started; events: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, CollisionEvent::Stopped(..))),
            "no Stopped may leak from the previous scene; events: {events:?}"
        );
    }

    /// The same reset for sensors: a checkpoint overlapping the player at spawn must fire
    /// `Entered` again after a restart.
    #[test]
    fn fresh_physics_world_after_reset_emits_entered_again() {
        let build = |world: &mut World| {
            let mut physics = PhysicsWorld::new(Vec2::ZERO);
            let (srb, scol) = physics.add_sensor_box(Vec2::ZERO, 1.0, 1.0);
            let (arb, acol) = physics.add_dynamic_box(Vec2::ZERO, 0.5, 0.5, false);
            world.insert_resource(physics);
            world.insert_resource(Events::<TriggerEvent>::default());
            spawn_body(world, srb, scol);
            spawn_body(world, arb, acol);
        };
        let mut system = PhysicsSystem::new(1.0);
        let mut world = World::new();
        build(&mut world);
        system.run(&mut world, 1.0 / 60.0);
        let mut world = World::new();
        build(&mut world);
        system.run(&mut world, 1.0 / 60.0);
        let events = world.resource::<Events<TriggerEvent>>().unwrap().read();
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, TriggerEvent::Entered(..))),
            "a restarted scene's sensor must fire Entered; events: {events:?}"
        );
    }

    /// A body landing on tile colliders (owned by a `TilemapColliders` entity, not a
    /// `PhysicsBody`) must get `Started` naming the tilemap entity.
    #[test]
    fn landing_on_tile_colliders_emits_started_with_the_tilemap_entity() {
        use crate::physics::world::{SolidTiles, TilemapColliders};
        use crate::tilemap::{Tilemap, TilemapAtlas};

        let mut physics = PhysicsWorld::new(Vec2::ZERO);
        let tilemap = Tilemap::new(
            TilemapAtlas::new("t.png", 1, 1),
            vec![vec![1, 1, 1]],
            32.0,
            Vec2::ZERO,
        );
        let mut tc = TilemapColliders::new(32.0, SolidTiles::NonZero);
        tc.sync(&mut physics, &tilemap);
        // Tile row spans y 0..1 (physics units); the box overlaps its top edge.
        let (rb, col) = physics.add_dynamic_box(Vec2::new(1.5, -0.4), 0.5, 0.5, false);

        let mut world = World::new();
        world.insert_resource(physics);
        world.insert_resource(Events::<CollisionEvent>::default());
        let map_e = world.spawn();
        world.add_component(map_e, tilemap);
        world.add_component(map_e, tc);
        let body_e = spawn_body(&mut world, rb, col);

        let mut system = PhysicsSystem::new(32.0);
        system.run(&mut world, 1.0 / 60.0);

        let events = world.resource::<Events<CollisionEvent>>().unwrap().read();
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, CollisionEvent::Started(x, y)
                if (*x == map_e && *y == body_e) || (*x == body_e && *y == map_e))),
            "landing on tiles must emit Started(tilemap, body); events: {events:?}"
        );
    }

    /// A second collider attached to a `PhysicsBody`'s rigid body (a foot sensor, a hitbox)
    /// reports as that body's entity.
    #[test]
    fn extra_collider_on_a_body_reports_as_that_entity() {
        use rapier2d::prelude::{ColliderBuilder, Vector};
        let mut physics = PhysicsWorld::new(Vec2::ZERO);
        let (rb1, col1) = physics.add_dynamic_box(Vec2::new(-5.0, 0.0), 0.5, 0.5, false);
        let (rb2, col2) = physics.add_dynamic_box(Vec2::new(5.0, 0.0), 0.5, 0.5, false);
        // Extra collider on rb1, offset so it overlaps rb2's box.
        let extra = ColliderBuilder::cuboid(0.5, 0.5)
            .translation(Vector::new(9.9, 0.0))
            .build();
        let PhysicsWorld {
            collider_set,
            rigid_body_set,
            ..
        } = &mut physics;
        collider_set.insert_with_parent(extra, rb1.0, rigid_body_set);

        let mut world = World::new();
        world.insert_resource(physics);
        world.insert_resource(Events::<CollisionEvent>::default());
        let e1 = spawn_body(&mut world, rb1, col1);
        let e2 = spawn_body(&mut world, rb2, col2);
        let mut system = PhysicsSystem::new(1.0);
        system.run(&mut world, 1.0 / 60.0);

        let events = world.resource::<Events<CollisionEvent>>().unwrap().read();
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, CollisionEvent::Started(x, y)
                if (*x == e1 && *y == e2) || (*x == e2 && *y == e1))),
            "an extra collider on e1's body must report as e1; events: {events:?}"
        );
    }

    // ── Codex pass 1: entity-pair transitions ────────────────────────────────

    /// A one-row tilemap of `n` solid tiles (ppu 32 → each tile is 1×1 physics unit, row
    /// spanning y 0..1) owned by a fresh entity.
    fn spawn_tile_row(world: &mut World, physics: &mut PhysicsWorld, n: usize) -> Entity {
        use crate::physics::world::{SolidTiles, TilemapColliders};
        use crate::tilemap::{Tilemap, TilemapAtlas};
        let tilemap = Tilemap::new(
            TilemapAtlas::new("t.png", 1, 1),
            vec![vec![1; n]],
            32.0,
            Vec2::ZERO,
        );
        let mut tc = TilemapColliders::new(32.0, SolidTiles::NonZero);
        tc.sync(physics, &tilemap);
        let e = world.spawn();
        world.add_component(e, tilemap);
        world.add_component(e, tc);
        e
    }

    fn drain<E: Clone + Send + Sync + 'static>(world: &mut World) -> Vec<E> {
        let bus = world.resource_mut::<Events<E>>().unwrap();
        let v = bus.read().to_vec();
        bus.flush();
        v
    }

    /// A box resting across the seam of two tiles touches two colliders of ONE entity. Events
    /// are entity-pair transitions: exactly one `Started`, and no `Stopped` while it rests.
    #[test]
    fn body_straddling_two_tiles_gets_exactly_one_started() {
        let mut physics = PhysicsWorld::new(Vec2::new(0.0, 9.8));
        let mut world = World::new();
        let map = spawn_tile_row(&mut world, &mut physics, 2);
        // Centred on the seam x = 1.0, just above the row top y = 0.
        let (rb, col) = physics.add_dynamic_box(Vec2::new(1.0, -0.6), 0.5, 0.5, true);
        world.insert_resource(physics);
        world.insert_resource(Events::<CollisionEvent>::default());
        let body = spawn_body(&mut world, rb, col);

        let mut system = PhysicsSystem::new(32.0);
        let mut all = Vec::new();
        for _ in 0..60 {
            system.run(&mut world, 1.0 / 60.0);
            all.extend(drain::<CollisionEvent>(&mut world));
        }
        let started = all
            .iter()
            .filter(|ev| {
                matches!(ev, CollisionEvent::Started(a, b)
                if (*a == map && *b == body) || (*a == body && *b == map))
            })
            .count();
        assert_eq!(
            started, 1,
            "exactly one Started(map, body); events: {all:?}"
        );
        assert!(
            !all.iter()
                .any(|ev| matches!(ev, CollisionEvent::Stopped(..))),
            "no Stopped while resting on the tiles; events: {all:?}"
        );
    }

    /// A sensor moving from straddling two tiles onto one of them is still inside the map:
    /// no `Exited` until it leaves every tile, then exactly one.
    #[test]
    fn sensor_leaving_one_tile_of_two_does_not_exit_the_map() {
        let mut physics = PhysicsWorld::new(Vec2::ZERO);
        let mut world = World::new();
        let map = spawn_tile_row(&mut world, &mut physics, 3);
        let (rb, col) = physics.add_dynamic_box(Vec2::new(1.0, 0.5), 0.3, 0.3, true);
        physics
            .collider_set
            .get_mut(col.0)
            .unwrap()
            .set_sensor(true);
        world.insert_resource(physics);
        world.insert_resource(Events::<TriggerEvent>::default());
        let probe = spawn_body(&mut world, rb, col);
        let mut system = PhysicsSystem::new(32.0);

        let mut step_at = |world: &mut World, x: f32| -> Vec<TriggerEvent> {
            world
                .resource_mut::<PhysicsWorld>()
                .unwrap()
                .rigid_body_mut(rb)
                .unwrap()
                .set_translation(rapier2d::prelude::Vector::new(x, 0.5), true);
            let mut evs = Vec::new();
            for _ in 0..3 {
                system.run(world, 1.0 / 60.0);
                evs.extend(drain::<TriggerEvent>(world));
            }
            evs
        };

        let evs = step_at(&mut world, 1.0); // straddles tiles 0 and 1
        assert_eq!(
            evs,
            vec![TriggerEvent::Entered(map, probe)],
            "exactly one Entered for two overlapped tiles"
        );
        let evs = step_at(&mut world, 1.5); // tile 1 only
        assert!(evs.is_empty(), "still inside the map: {evs:?}");
        let evs = step_at(&mut world, 2.0); // seam 1|2
        assert!(
            evs.is_empty(),
            "crossing a seam is not a transition: {evs:?}"
        );
        let evs = step_at(&mut world, 10.0); // off the map
        assert_eq!(evs, vec![TriggerEvent::Exited(map, probe)]);
    }

    /// A `PhysicsBody` whose rapier body was removed (but whose component remains) must not
    /// hide a tile collider from the map: the old `col_map.len() < collider_set.len()` shortcut
    /// counted the stale handle and skipped mapping the tiles.
    #[test]
    fn stale_physics_body_does_not_hide_tile_contacts() {
        let mut physics = PhysicsWorld::new(Vec2::ZERO);
        let mut world = World::new();
        let map = spawn_tile_row(&mut world, &mut physics, 1);
        let (rb, col) = physics.add_dynamic_box(Vec2::new(0.5, -0.4), 0.5, 0.5, false);
        let (gone_rb, gone_col) = physics.add_dynamic_box(Vec2::new(50.0, 0.0), 0.5, 0.5, false);
        physics.remove_body(&PhysicsBody {
            rigid_body_handle: gone_rb,
            collider_handle: gone_col,
        });
        world.insert_resource(physics);
        world.insert_resource(Events::<CollisionEvent>::default());
        let body = spawn_body(&mut world, rb, col);
        spawn_body(&mut world, gone_rb, gone_col); // stale component, body already gone

        let mut system = PhysicsSystem::new(32.0);
        system.run(&mut world, 1.0 / 60.0);
        let evs = drain::<CollisionEvent>(&mut world);
        assert_eq!(
            evs.iter()
                .filter(|ev| matches!(ev, CollisionEvent::Started(a, b)
                    if (*a == map && *b == body) || (*a == body && *b == map)))
                .count(),
            1,
            "the tile contact must be reported; events: {evs:?}"
        );
    }
}
