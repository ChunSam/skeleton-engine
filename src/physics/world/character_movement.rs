use glam::Vec2;
use rapier2d::prelude::ColliderHandle as RapierColliderHandle;
use rapier2d::prelude::*;

use crate::physics::character::CharacterController;

use super::{BodyHandle, ColliderHandle, PhysicsWorld};

/// How deep two shapes must interpenetrate to count as overlapping (physics units). Resting
/// contact keeps a small gap, so it never does.
const OVERLAP_DEPTH: f32 = 1e-3;

fn overlaps(pos: &Isometry<f32>, shape: &dyn Shape, other: &Collider) -> bool {
    rapier2d::parry::query::contact(pos, shape, other.position(), other.shape(), 0.0)
        .ok()
        .flatten()
        .is_some_and(|c| c.dist < -OVERLAP_DEPTH)
}

impl PhysicsWorld {
    /// Makes just-created tile colliders known: exempts the characters they landed on and
    /// refreshes the query pipeline (once per batch), so a move before the next step sees them.
    pub(super) fn admit_new_tiles(&mut self, tiles: &[RapierColliderHandle]) {
        if tiles.is_empty() {
            return;
        }
        self.exempt_overlapping(tiles);
        self.query_pipeline.update(&self.collider_set);
    }

    /// Lifts the exemption of every tile its character is no longer inside.
    pub(super) fn release_exemptions(&mut self) {
        let colliders = &self.collider_set;
        self.tile_exemptions.retain(|&(character, tile)| {
            let (Some(c), Some(t)) = (colliders.get(character), colliders.get(tile)) else {
                return false;
            };
            overlaps(c.position(), c.shape(), t)
        });
    }

    /// Exempts every kinematic body's collider that one of the just-created `tiles` landed on.
    fn exempt_overlapping(&mut self, tiles: &[RapierColliderHandle]) {
        for (_, body) in self.rigid_body_set.iter().filter(|(_, b)| b.is_kinematic()) {
            for &handle in body.colliders() {
                let Some(collider) = self.collider_set.get(handle) else {
                    continue;
                };
                if collider.is_sensor() {
                    continue;
                }
                let pos = match collider.position_wrt_parent() {
                    Some(offset) => body.next_position() * offset,
                    None => *collider.position(),
                };
                for &tile in tiles {
                    if let Some(t) = self.collider_set.get(tile) {
                        if overlaps(&pos, collider.shape(), t) {
                            self.tile_exemptions.insert((handle, tile));
                        }
                    }
                }
            }
        }
    }

    /// Moves a kinematic body using `CharacterController` with collision resolution.
    ///
    /// `desired_translation` — movement vector in **pixel units**.
    /// Internally converts to physics units via `pixels_per_unit`, resolves collisions,
    /// then applies the result with `set_next_kinematic_translation()`.
    /// The body moves to that position on the next `step()` call. Moves from earlier frames that
    /// had no step yet (a frame rate above the physics rate) add up; a second call in the
    /// **same** frame replaces the first. A frame ends with `PhysicsSystem::run` or `step()`.
    ///
    /// Calling this repeatedly with neither in between is all one frame, so only the last
    /// call counts.
    ///
    /// A tile collider created on top of a character (a tile painted over it) is ignored by
    /// that character until it is out of the tile. Feet dipping no more than
    /// `one_way_tolerance` below the tile's top is a landing, not a paint-over.
    ///
    /// `controller.grounded` is updated here, so call this method before `PhysicsSystem::run()`.
    pub fn move_character(
        &mut self,
        controller: &mut CharacterController,
        body_handle: BodyHandle,
        col_handle: ColliderHandle,
        desired_translation: Vec2,
        dt: f32,
        pixels_per_unit: f32,
    ) {
        let ppu = pixels_per_unit;
        let desired = vector![desired_translation.x / ppu, desired_translation.y / ppu];

        // Make max_slope_angle authoritative: sync the public field into the Rapier
        // controller before every move so a direct field assignment takes effect immediately.
        controller.inner.max_slope_climb_angle = controller.max_slope_angle;
        controller.inner.min_slope_slide_angle = controller.max_slope_angle;

        let raw_col = col_handle.0;

        // Copy collider position first to split the borrow, then re-acquire the shape reference.
        let mut col_pos = match self.collider_set.get(raw_col) {
            Some(c) => *c.position(),
            None => return,
        };
        // Start from where the body is headed: a move from an earlier frame that no step has
        // consumed yet must not be overwritten. A repeat within this frame replaces its move,
        // unless the game has repositioned the body in between.
        let raw_body = body_handle.0;
        let Some(body) = self.rigid_body_set.get(raw_body) else {
            return;
        };
        let next = *body.next_position();
        let repeat = self
            .pending_moves
            .get(&raw_body)
            .copied()
            .filter(|m| m.frame == self.move_frame && m.target == next.translation.vector);
        let base = repeat.map_or(next.translation.vector, |m| m.base);
        // Compose with the collider's offset on the body: the collider's own position is only
        // brought up to date by a step, and lags a teleport.
        if let Some(offset) = self
            .collider_set
            .get(raw_col)
            .and_then(|c| c.position_wrt_parent())
        {
            let mut at = next;
            at.translation.vector = base;
            col_pos = at * offset;
        }

        // Re-acquire shape from collider_set (a second shared reference — allowed by Rust)
        let shape = match self.collider_set.get(raw_col) {
            Some(c) => c.shape(),
            None => return,
        };

        // One-way platform handling: update the drop window and pre-compute this frame's pass-through values.
        // Screen coordinates (Y+ is down): "moving down" = desired.y > 0, character bottom = AABB.maxs.y.
        let drop_active = controller.drop_timer > 0.0 || repeat.is_some_and(|m| m.drop_active);
        if repeat.is_none() {
            controller.drop_timer = (controller.drop_timer - dt).max(0.0);
        }
        let moving_down = desired.y > 1e-6;
        let char_aabb = shape.compute_aabb(&col_pos);
        let char_bottom = char_aabb.maxs.y;
        // Lift the exemption of every tile the character has got out of, and of any it only
        // dips into with its feet (within the landing skin): that one it stands on.
        let colliders = &self.collider_set;
        let tolerance = controller.one_way_tolerance;
        self.tile_exemptions.retain(|&(character, tile)| {
            character != raw_col
                || colliders.get(tile).is_some_and(|t| {
                    overlaps(&col_pos, shape, t)
                        && char_bottom > t.compute_aabb().mins.y + tolerance
                })
        });
        let exempt = &self.tile_exemptions;
        // Treat anything slightly above the top surface (within skin thickness) as "above" for stable landing.
        // The skin width is a physics-unit length the caller scales to their PPU (default ≈ PPU 64).
        let one_way_tolerance = controller.one_way_tolerance;
        let one_way = &self.one_way_colliders;
        let predicate =
            move |handle: rapier2d::prelude::ColliderHandle, collider: &Collider| -> bool {
                if exempt.contains(&(raw_col, handle)) {
                    return false; // Painted over the character: let it walk out.
                }
                if !one_way.contains(&handle) {
                    return true; // Regular solid: always collide.
                }
                if drop_active || !moving_down {
                    return false; // Dropping or moving up → pass through.
                }
                // Block only when moving down AND the character bottom is above (or nearly touching) the platform top.
                let platform_top = collider.compute_aabb().mins.y;
                char_bottom <= platform_top + one_way_tolerance
            };

        let output = controller.inner.move_shape(
            dt,
            &self.rigid_body_set,
            &self.collider_set,
            &self.query_pipeline,
            shape,
            &col_pos,
            desired,
            QueryFilter::default()
                .exclude_collider(raw_col)
                .predicate(&predicate),
            |_| {},
        );

        controller.grounded = output.grounded;

        // Set next_kinematic_translation to the base target + movement vector
        let new_t = base + output.translation;
        self.pending_moves.insert(
            raw_body,
            super::PendingMove {
                frame: self.move_frame,
                base,
                target: new_t,
                drop_active,
            },
        );
        if let Some(body) = self.rigid_body_set.get_mut(raw_body) {
            body.set_next_kinematic_translation(new_t);
        }
    }
}
