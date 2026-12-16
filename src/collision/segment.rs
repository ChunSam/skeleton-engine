//! Continuous circle sweeps against a snapshot of the spatial grid.
use super::{Collider, CollisionLayer, SpatialGrid};
use crate::ecs::Entity;
use glam::{DVec2, Vec2};
use std::collections::HashSet;

/// Earliest contact along a segment, including both endpoints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SegmentHit {
    /// Collider contacted.
    pub entity: Entity,
    /// Fraction of travel in the inclusive range 0..=1.
    pub t: f32,
}
/// Reusable candidate storage; retain across frame queries.
#[derive(Default)]
pub struct SegmentScratch {
    candidates: Vec<Entity>,
    seen: HashSet<Entity>,
}
impl SpatialGrid {
    /// Cast a circle against the current collider snapshot. Radius zero casts a line.
    /// Invalid/nonfinite inputs return no hit. Equal contacts use entity index then generation.
    /// This does not account for target motion between grid rebuilds.
    pub fn cast_segment(
        &self,
        from: Vec2,
        to: Vec2,
        radius: f32,
        mask: CollisionLayer,
        scratch: &mut SegmentScratch,
    ) -> Option<SegmentHit> {
        self.cast_segment_filtered(from, to, radius, mask, scratch, |_| true)
    }

    /// Cast while ignoring colliders rejected by `accept`, such as entities despawned
    /// since the grid was rebuilt. All other rules match [`Self::cast_segment`].
    #[allow(clippy::too_many_arguments)]
    pub fn cast_segment_filtered(
        &self,
        from: Vec2,
        to: Vec2,
        radius: f32,
        mask: CollisionLayer,
        scratch: &mut SegmentScratch,
        mut accept: impl FnMut(Entity) -> bool,
    ) -> Option<SegmentHit> {
        if !from.is_finite() || !to.is_finite() || !radius.is_finite() || radius < 0.0 {
            return None;
        }
        // Saturate finite f64 bounds before passing the broad phase its f32 coordinates.
        let clamp = |v: DVec2| {
            Vec2::new(
                v.x.clamp(-(f32::MAX as f64), f32::MAX as f64) as f32,
                v.y.clamp(-(f32::MAX as f64), f32::MAX as f64) as f32,
            )
        };
        self.candidates_into(
            clamp(from.as_dvec2().min(to.as_dvec2()) - DVec2::splat(radius as f64)),
            clamp(from.as_dvec2().max(to.as_dvec2()) + DVec2::splat(radius as f64)),
            &mut scratch.seen,
            &mut scratch.candidates,
        );
        let mut best: Option<(Entity, f64)> = None;
        for entity in scratch.candidates.iter().copied() {
            let Some(entry) = self.entries.get(&entity) else {
                continue;
            };
            if !mask.matches(entry.layer) || !accept(entity) {
                continue;
            }
            if let Some(t) = contact(
                from.as_dvec2() - entry.center.as_dvec2(),
                to.as_dvec2() - from.as_dvec2(),
                radius as f64,
                entry.collider,
            ) {
                if best.is_none_or(|(e, old)| {
                    t < old
                        || (t == old
                            && (entity.index(), entity.generation()) < (e.index(), e.generation()))
                }) {
                    best = Some((entity, t));
                }
            }
        }
        best.map(|(entity, t)| SegmentHit {
            entity,
            t: t as f32,
        })
    }
}
fn circle(p: DVec2, d: DVec2, radius: f64) -> Option<f64> {
    let c = p.length_squared() - radius * radius;
    if c <= 0.0 {
        return Some(0.0);
    }
    let a = d.length_squared();
    if a == 0.0 {
        return None;
    }
    let length = a.sqrt();
    let along = -p.dot(d) / length;
    if along < 0.0 {
        return None;
    }
    // Cross product preserves the perpendicular separation of a very long sweep.
    // b*b-a*c subtracts nearly equal huge terms and can turn parallel misses into hits.
    let perpendicular = p.perp_dot(d) / length;
    let gap = radius * radius - perpendicular * perpendicular;
    if gap < 0.0 {
        return None;
    }
    let t = (along - gap.sqrt()) / length;
    (0.0..=1.0).contains(&t).then_some(t)
}
fn slab(p: DVec2, d: DVec2, half: DVec2) -> Option<f64> {
    let (mut enter, mut exit) = (0.0_f64, 1.0_f64);
    for axis in 0..2 {
        if d[axis] == 0.0 {
            if p[axis].abs() > half[axis] {
                return None;
            }
        } else {
            let a = (-half[axis] - p[axis]) / d[axis];
            let b = (half[axis] - p[axis]) / d[axis];
            enter = enter.max(a.min(b));
            exit = exit.min(a.max(b));
            if enter > exit {
                return None;
            }
        }
    }
    Some(enter)
}
fn contact(p: DVec2, d: DVec2, r: f64, collider: Collider) -> Option<f64> {
    match collider {
        Collider::Circle { radius } => circle(p, d, r + radius as f64),
        Collider::Aabb { half_extents } => {
            let h = half_extents.as_dvec2();
            // Rounded rectangle is two face strips plus four corner disks.
            let mut hit = slab(p, d, h + DVec2::new(r, 0.0));
            for t in std::iter::once(slab(p, d, h + DVec2::new(0.0, r)))
                .chain([-1.0, 1.0].into_iter().flat_map(|x| {
                    [-1.0, 1.0]
                        .into_iter()
                        .map(move |y| circle(p - h * DVec2::new(x, y), d, r))
                }))
                .flatten()
            {
                hit = Some(hit.map_or(t, |old| old.min(t)));
            }
            hit
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn public_cast_filters_ties_and_large_broadphase() {
        let mut world = crate::ecs::World::new();
        let mut entities = Vec::new();
        for (x, layer) in [(0.0, 1), (0.0, 1), (-10.0, 2), (1000.0, 1)] {
            let e = world.spawn();
            world.add_component(
                e,
                crate::Transform {
                    position: Vec2::new(x, 0.0),
                    ..Default::default()
                },
            );
            world.add_component(e, Collider::Circle { radius: 2.0 });
            world.add_component(e, CollisionLayer(layer));
            entities.push(e);
        }
        let mut grid = SpatialGrid::new(1.0);
        grid.rebuild(&world);
        let mut scratch = SegmentScratch::default();
        let first = grid
            .cast_segment(
                Vec2::new(-20.0, 0.0),
                Vec2::new(20.0, 0.0),
                0.0,
                CollisionLayer(1),
                &mut scratch,
            )
            .unwrap();
        assert_eq!(first.entity, entities[0]);
        assert!((first.t - 0.45).abs() < 1e-6);
        assert_eq!(
            grid.cast_segment_filtered(
                Vec2::new(-20.0, 0.0),
                Vec2::new(20.0, 0.0),
                0.0,
                CollisionLayer(1),
                &mut scratch,
                |e| e != entities[0]
            )
            .unwrap()
            .entity,
            entities[1]
        );
        for radius in [0.0, 1.0, 5.0] {
            for height in [-10.0, 0.0, 3.0, 10.0] {
                let from = Vec2::new(-1e10, height);
                let to = Vec2::new(1e10, height);
                let expected = grid
                    .entries
                    .iter()
                    .filter_map(|(&e, entry)| {
                        contact(
                            from.as_dvec2() - entry.center.as_dvec2(),
                            to.as_dvec2() - from.as_dvec2(),
                            radius as f64,
                            entry.collider,
                        )
                        .map(|t| (e, t))
                    })
                    .min_by(|(e, a), (f, b)| {
                        a.total_cmp(b).then_with(|| {
                            (e.index(), e.generation()).cmp(&(f.index(), f.generation()))
                        })
                    });
                let actual = grid.cast_segment(from, to, radius, CollisionLayer::ALL, &mut scratch);
                assert_eq!(actual.map(|h| h.entity), expected.map(|(e, _)| e));
                assert_eq!(
                    scratch.candidates.len(),
                    scratch.candidates.iter().collect::<HashSet<_>>().len()
                );
            }
        }
        assert!(grid
            .cast_segment(
                Vec2::ZERO,
                Vec2::ONE,
                f32::NAN,
                CollisionLayer::ALL,
                &mut scratch
            )
            .is_none());
    }

    #[test]
    fn rounded_box_glance_and_corner_miss() {
        let b = Collider::Aabb {
            half_extents: Vec2::splat(11.0),
        };
        assert!(contact(DVec2::new(-23.0, 27.0), DVec2::new(46.0, 0.0), 18.0, b).is_some());
        assert!(contact(DVec2::new(-23.0, 30.0), DVec2::new(46.0, 0.0), 18.0, b).is_none());
        assert!(contact(DVec2::new(28.0, 28.0), DVec2::ZERO, 18.0, b).is_none());
        assert_eq!(contact(DVec2::ZERO, DVec2::ZERO, 0.0, b), Some(0.0));
    }
    #[test]
    fn circle_contacts_include_endpoints_and_huge_coordinates() {
        assert_eq!(circle(DVec2::new(-2.0, 0.0), DVec2::X, 1.0), Some(1.0));
        assert!(circle(DVec2::new(-1e10, 10.0), DVec2::new(2e10, 0.0), 2.0).is_none());
        assert!(circle(DVec2::new(-1e10, 1.0), DVec2::new(2e10, 0.0), 2.0).is_some());
        assert_eq!(circle(DVec2::ZERO, DVec2::ZERO, 1.0), Some(0.0));
        assert!(circle(DVec2::new(-1e38, 0.0), DVec2::new(2e38, 0.0), 1e30).is_some());
    }
}
