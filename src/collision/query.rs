use std::collections::HashSet;

use glam::Vec2;

use super::grid::{Collider, CollisionLayer, GridEntry, SpatialGrid};
use crate::ecs::Entity;

impl SpatialGrid {
    /// Returns all entities within a circular region.
    ///
    /// - Excludes entities where `mask` AND entity layer equals 0.
    /// - Circle collider: passes when center distance ≤ radius + collider.radius
    /// - Aabb collider: passes when the query circle intersects the AABB
    pub fn query_radius(&self, center: Vec2, radius: f32, mask: CollisionLayer) -> Vec<Entity> {
        let mut result = Vec::new();
        self.query_radius_into(
            center,
            radius,
            mask,
            &mut QueryScratch::default(),
            &mut result,
        );
        result
    }

    /// Returns all entities overlapping the given AABB region.
    ///
    /// - Excludes entities where `mask` AND entity layer equals 0.
    pub fn query_aabb(&self, min: Vec2, max: Vec2, mask: CollisionLayer) -> Vec<Entity> {
        let mut result = Vec::new();
        self.query_aabb_into(min, max, mask, &mut QueryScratch::default(), &mut result);
        result
    }

    /// [`query_radius`](Self::query_radius), **appending** the hits to `out`.
    pub(crate) fn query_radius_into(
        &self,
        center: Vec2,
        radius: f32,
        mask: CollisionLayer,
        scratch: &mut QueryScratch,
        out: &mut Vec<Entity>,
    ) {
        // Narrow candidate cell range using the AABB that wraps the query circle
        let reach = Vec2::splat(radius);
        self.query_into(
            center - reach,
            center + reach,
            mask,
            scratch,
            out,
            |entry| circle_hits_collider(center, radius, entry.center, entry.collider),
        );
    }

    /// [`query_aabb`](Self::query_aabb), **appending** the hits to `out`.
    pub(crate) fn query_aabb_into(
        &self,
        min: Vec2,
        max: Vec2,
        mask: CollisionLayer,
        scratch: &mut QueryScratch,
        out: &mut Vec<Entity>,
    ) {
        self.query_into(min, max, mask, scratch, out, |entry| {
            aabb_hits_collider(min, max, entry.center, entry.collider)
        });
    }

    fn query_into(
        &self,
        min: Vec2,
        max: Vec2,
        mask: CollisionLayer,
        scratch: &mut QueryScratch,
        out: &mut Vec<Entity>,
        hits: impl Fn(&GridEntry) -> bool,
    ) {
        let QueryScratch { candidates, seen } = scratch;
        self.candidates_into(min, max, seen, candidates);
        out.extend(candidates.iter().copied().filter(|entity| {
            self.entries
                .get(entity)
                .is_some_and(|entry| mask.matches(entry.layer) && hits(entry))
        }));
    }
}

/// Working buffers for the `query_*_into` methods, kept by a caller that queries every frame.
#[derive(Default)]
pub(crate) struct QueryScratch {
    candidates: Vec<Entity>,
    seen: HashSet<Entity>,
}

// ─── Internal intersection helpers ──────────────────────────────────────────────────────

/// `|a - b| <= r`, computed in `f64`.
///
/// `Vec2::length()` squares in `f32`, which overflows to infinity once a distance passes
/// ~1.8e19 — and huge-but-finite colliders (radius 1e30) are valid, so a query well inside one
/// was reported as a miss. Every finite `f32` difference squared fits in `f64` (≤ ~4.6e77).
/// A negative `r` is never within (matching the old `length() <= r`); NaN compares false.
fn within(a: Vec2, b: Vec2, r: f64) -> bool {
    let dx = a.x as f64 - b.x as f64;
    let dy = a.y as f64 - b.y as f64;
    r >= 0.0 && dx * dx + dy * dy <= r * r
}

/// Tests whether the query circle (center, radius) overlaps a collider.
fn circle_hits_collider(
    query_center: Vec2,
    query_radius: f32,
    entity_center: Vec2,
    collider: Collider,
) -> bool {
    match collider {
        Collider::Circle { radius } => within(
            query_center,
            entity_center,
            query_radius as f64 + radius as f64,
        ),
        Collider::Aabb { half_extents } => {
            // Circle vs AABB: minimum distance from circle center to AABB ≤ radius
            let aabb_min = entity_center - half_extents;
            let aabb_max = entity_center + half_extents;
            let closest = Vec2::new(
                query_center.x.clamp(aabb_min.x, aabb_max.x),
                query_center.y.clamp(aabb_min.y, aabb_max.y),
            );
            within(query_center, closest, query_radius as f64)
        }
    }
}

/// Tests whether the query AABB (min, max) overlaps a collider.
fn aabb_hits_collider(
    query_min: Vec2,
    query_max: Vec2,
    entity_center: Vec2,
    collider: Collider,
) -> bool {
    // Compute the collider's AABB and check whether the two AABBs overlap
    let (col_min, col_max) = collider.aabb(entity_center);

    // AABB vs AABB intersection: both axes must overlap
    let overlap_x = query_min.x <= col_max.x && query_max.x >= col_min.x;
    let overlap_y = query_min.y <= col_max.y && query_max.y >= col_min.y;
    overlap_x && overlap_y
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Huge but finite colliders pass validation (they go on the oversized list), so the
    /// narrow-phase must not overflow on them: `Vec2::length()` squares in f32, and
    /// `(1e20)^2 = 1e40` is past `f32::MAX` (~3.4e38) — infinity, so a radius-1e30 circle
    /// "missed" a query sitting well inside it.
    #[test]
    fn narrow_phase_does_not_overflow_on_huge_finite_colliders() {
        let far = Vec2::new(1e20, 0.0);
        let huge_circle = Collider::Circle { radius: 1e30 };
        let huge_box = Collider::Aabb {
            half_extents: Vec2::splat(1e30),
        };
        assert!(circle_hits_collider(far, 1.0, Vec2::ZERO, huge_circle));
        // Box: the query centre is inside, so the closest point is itself (distance 0) — but a
        // query just OUTSIDE a huge box must also be measured without overflow.
        assert!(circle_hits_collider(far, 1.0, Vec2::ZERO, huge_box));
        let edge = Vec2::new(1e30 + 1e24, 1e30 + 1e24); // ~1.4e24 from the corner
        assert!(circle_hits_collider(edge, 2e24, Vec2::ZERO, huge_box));
        assert!(!circle_hits_collider(edge, 1e24, Vec2::ZERO, huge_box));
        // Two points 2e38 apart (difference near f32::MAX) — no hit, and no inf/NaN confusion.
        let a = Vec2::new(1e38, 1e38);
        let b = Vec2::new(-1e38, -1e38);
        assert!(!circle_hits_collider(
            a,
            1.0,
            b,
            Collider::Circle { radius: 1.0 }
        ));
        assert!(circle_hits_collider(
            a,
            3e38,
            b,
            Collider::Circle { radius: 3e38 }
        ));
    }

    /// The same scenario end to end through `SpatialGrid`, exactly as reported.
    #[test]
    fn huge_circle_is_found_by_a_far_small_query() {
        use crate::components::Transform;
        use crate::ecs::World;
        let mut world = World::new();
        let e = world.spawn();
        world.add_component(e, Transform::default());
        world.add_component(e, Collider::Circle { radius: 1e30 });
        let mut grid = SpatialGrid::new(128.0);
        grid.rebuild(&world);
        assert_eq!(
            grid.query_radius(Vec2::new(1e20, 0.0), 1.0, CollisionLayer::ALL),
            vec![e]
        );
    }
}
