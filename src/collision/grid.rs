use glam::Vec2;
use std::collections::HashMap;

use crate::components::Transform;
use crate::ecs::{Entity, System, World};

// ─── Collider ────────────────────────────────────────────────────────────────

/// Collision shape component attached to an entity
#[derive(Debug, Clone, Copy)]
pub enum Collider {
    Circle { radius: f32 },
    Aabb { half_extents: Vec2 },
}

impl Collider {
    /// Whether this collider, centred at `center`, describes a real region: finite centre and
    /// finite, non-negative size. [`SpatialGrid::rebuild`] skips any collider that is not —
    /// NaN, infinite, or negative sizes give inverted or NaN bounds that the narrow-phase
    /// tests cannot handle (`f32::clamp` panics on `min > max`).
    pub fn is_well_formed(&self, center: Vec2) -> bool {
        let size_ok = match *self {
            Collider::Circle { radius } => radius.is_finite() && radius >= 0.0,
            Collider::Aabb { half_extents } => {
                half_extents.is_finite() && half_extents.cmpge(Vec2::ZERO).all()
            }
        };
        size_ok && center.is_finite()
    }

    /// AABB (min, max) occupied by this collider — used for grid cell indexing
    pub fn aabb(&self, center: Vec2) -> (Vec2, Vec2) {
        match self {
            Collider::Circle { radius } => (
                Vec2::new(center.x - radius, center.y - radius),
                Vec2::new(center.x + radius, center.y + radius),
            ),
            Collider::Aabb { half_extents } => (center - *half_extents, center + *half_extents),
        }
    }
}

// ─── CollisionLayer ──────────────────────────────────────────────────────────

/// Bitmask collision layer. If `self & mask == 0`, the collision is ignored.
///
/// Example:
/// ```rust
/// const LAYER_PLAYER: u32 = 1 << 0;
/// const LAYER_ENEMY:  u32 = 1 << 1;
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CollisionLayer(pub u32);

impl CollisionLayer {
    pub const ALL: Self = Self(u32::MAX);
    pub const NONE: Self = Self(0);

    /// Returns `true` if this layer and `mask` share at least one bit
    pub fn matches(&self, mask: CollisionLayer) -> bool {
        (self.0 & mask.0) != 0
    }
}

// ─── SpatialGrid ─────────────────────────────────────────────────────────────

/// Per-entity grid entry — used during queries
#[derive(Debug, Clone, Copy)]
pub struct GridEntry {
    pub center: Vec2,
    pub collider: Collider,
    pub layer: CollisionLayer,
}

/// Spatial hash grid.
///
/// Rebuilt every frame via `rebuild`; queried via `query_radius` / `query_aabb`.
/// Default cell size: 128 pixels.
///
/// `CollisionGridSystem` mirrors the rebuilt grid into the World as a resource each
/// frame, so external systems can issue read-only queries via
/// `world.resource::<SpatialGrid>()`.
#[derive(Debug, Clone)]
pub struct SpatialGrid {
    /// Cell side length (pixels)
    pub cell: f32,
    /// (col, row) → list of entities overlapping that cell
    pub buckets: HashMap<(i32, i32), Vec<Entity>>,
    /// Cache so center/collider/layer don't need to be re-read during queries
    pub entries: HashMap<Entity, GridEntry>,
    /// Entities whose AABB spans more than [`MAX_CELLS_PER_ENTRY`] cells (or is non-finite).
    /// Bucketing them would loop over up to ~2^64 cells, so they are kept here instead and
    /// offered as candidates to every query.
    oversized: Vec<Entity>,
    /// A malformed collider was skipped and reported once already (see `rebuild`).
    warned_malformed: bool,
}

/// Cell size used when a non-finite or non-positive one is supplied.
const FALLBACK_CELL: f32 = 128.0;

/// An entry spanning more cells than this goes to the `oversized` list instead of buckets.
const MAX_CELLS_PER_ENTRY: i64 = 1024;

/// Inclusive cell range `(col_min, row_min, col_max, row_max)` and its cell count, computed in
/// `i64` so a saturated `i32::MIN..=i32::MAX` span cannot overflow.
///
/// A count of **0** means an empty (inverted) span — negative half extents or `min > max` on
/// either axis. Callers must not loop over such a range: a 0-tall span can still be ~2^32
/// columns wide, and the outer loop would walk them all with nothing to do.
fn cell_span(min: Vec2, max: Vec2, cell: f32) -> ((i32, i32, i32, i32), i64) {
    let c = |v: f32| (v / cell).floor() as i32; // saturates on inf, 0 on NaN
    let r = (c(min.x), c(min.y), c(max.x), c(max.y));
    let w = (r.2 as i64 - r.0 as i64 + 1).max(0);
    let h = (r.3 as i64 - r.1 as i64 + 1).max(0);
    (r, w.saturating_mul(h))
}

fn usable_cell(cell: f32) -> f32 {
    if cell.is_finite() && cell > 0.0 {
        cell
    } else {
        FALLBACK_CELL
    }
}

impl SpatialGrid {
    /// A grid with `cell_size`-wide cells. A non-finite or non-positive size (which would make
    /// every cell index `i32::MIN`/`MAX`) falls back to 128 with a warning.
    pub fn new(cell_size: f32) -> Self {
        if usable_cell(cell_size) != cell_size {
            log::warn!(
                "SpatialGrid: cell size {cell_size} is not a positive finite number — using \
                 {FALLBACK_CELL}"
            );
        }
        Self {
            cell: usable_cell(cell_size),
            buckets: HashMap::new(),
            entries: HashMap::new(),
            oversized: Vec::new(),
            warned_malformed: false,
        }
    }

    /// Clears internal state, releasing the bucket storage.
    ///
    /// [`rebuild`](Self::rebuild) does **not** use this — it reuses the bucket capacity instead
    /// (see there). Call this to actually hand the memory back.
    pub fn clear(&mut self) {
        self.buckets.clear();
        self.entries.clear();
        self.oversized.clear();
    }

    /// Empties the buckets for a rebuild **without** dropping their `Vec`s.
    ///
    /// `HashMap::clear` drops the values, which throws away every bucket's capacity and
    /// reallocates it on the next rebuild — measured at 190 allocations / 7,520 bytes per frame
    /// for 400 colliders (`tests/per_frame_alloc.rs`), paid 60 times a second by every game with
    /// colliders. Clearing each `Vec` in place keeps the capacity a stable scene reuses.
    ///
    /// The cost is that a cell which empties keeps its (now empty) entry. For a scene that roams
    /// far — a scrolling world — that set would grow without bound, so the empties are pruned
    /// once they outnumber the occupied cells. That keeps the waste under 2× while still making
    /// the steady state allocation-free, because a scene that is not roaming never prunes.
    fn clear_buckets_reusing_capacity(&mut self) {
        // Decide BEFORE emptying: `Vec::clear` keeps capacity, so once everything is cleared
        // there is no way left to tell which cells had actually emptied out.
        let occupied = self.buckets.values().filter(|b| !b.is_empty()).count();
        if self.buckets.len() > 2 * occupied.max(1) {
            self.buckets.retain(|_, bucket| !bucket.is_empty());
        }
        for bucket in self.buckets.values_mut() {
            bucket.clear();
        }
        self.entries.clear();
        self.oversized.clear();
    }

    /// Reads all entities with `(Transform, Collider)` from the World and rebuilds the grid.
    ///
    /// Entities without a `CollisionLayer` component are treated as `CollisionLayer::ALL`.
    ///
    /// A **malformed** collider (see [`Collider::is_well_formed`]: NaN or infinite centre or
    /// size, negative radius or half extent) is **skipped** — it is in no cell and not in
    /// `entries`, so no query ever returns it — and the first one is reported with a warning.
    pub fn rebuild(&mut self, world: &World) {
        self.clear_buckets_reusing_capacity();
        // `cell` is a pub field, so it may have been set after `new` validated it.
        let cell = usable_cell(self.cell);

        for (entity, transform, collider) in world.query2::<Transform, Collider>() {
            // Mirror the renderer's policy: a parented entity's WORLD position is its
            // `GlobalTransform`, and `Transform.position` is only the parent-relative offset.
            // Indexing by the local offset put every child collider at the wrong place — a
            // hitbox parented to a moving character sat near the world origin while its sprite
            // drew correctly on the character, so hits landed in empty space and nothing about
            // the scene looked wrong.
            let center = world
                .get::<crate::hierarchy::GlobalTransform>(entity)
                .map(|gt| gt.position)
                .unwrap_or(transform.position);
            let layer = world
                .get::<CollisionLayer>(entity)
                .copied()
                .unwrap_or(CollisionLayer::ALL);

            // Validate before anything is derived from the bounds. An inverted range can sit
            // inside one row and still produce a positive cell count, so checking the cells is
            // not enough — the narrow-phase would later panic on `clamp(min > max)`.
            if !collider.is_well_formed(center) {
                if !self.warned_malformed {
                    log::warn!(
                        "SpatialGrid: skipping malformed collider {collider:?} at {center} on \
                         {entity:?} (NaN/infinite or negative size) — it will not collide. \
                         Further malformed colliders are skipped silently."
                    );
                    self.warned_malformed = true;
                }
                continue;
            }

            // Compute cell index range. A huge collider (radius 1e30) would span ~2^64 cells;
            // it goes to `oversized` instead of being bucketed.
            let (aabb_min, aabb_max) = collider.aabb(center);
            let ((col_min, row_min, col_max, row_max), cells) = cell_span(aabb_min, aabb_max, cell);
            if cells > MAX_CELLS_PER_ENTRY {
                self.oversized.push(entity);
            } else {
                for col in col_min..=col_max {
                    for row in row_min..=row_max {
                        self.buckets.entry((col, row)).or_default().push(entity);
                    }
                }
            }

            self.entries.insert(
                entity,
                GridEntry {
                    center,
                    collider: *collider,
                    layer,
                },
            );
        }
    }

    /// Collects unique candidate entities from all cells that overlap the given AABB.
    pub(crate) fn candidates_in_aabb(&self, min: Vec2, max: Vec2) -> Vec<Entity> {
        let ((col_min, row_min, col_max, row_max), cells) =
            cell_span(min, max, usable_cell(self.cell));
        // An inverted query covers no cell; never enter a loop over its (possibly huge) range.
        let mut result = if cells == 0 {
            Vec::new()
        } else {
            self.candidates_in_cells(col_min, row_min, col_max, row_max, cells)
        };
        // Oversized entries are in no bucket, so they cannot duplicate a bucketed candidate.
        result.extend_from_slice(&self.oversized);
        result
    }

    fn candidates_in_cells(
        &self,
        col_min: i32,
        row_min: i32,
        col_max: i32,
        row_max: i32,
        cells: i64,
    ) -> Vec<Entity> {
        // Single-cell fast path: an entity appears at most once in any one bucket, so no
        // cross-cell deduplication is needed — skip the per-query `HashSet` allocation. This is
        // the common case for small colliders whose AABB fits inside one grid cell.
        if col_min == col_max && row_min == row_max {
            return self
                .buckets
                .get(&(col_min, row_min))
                .cloned()
                .unwrap_or_default();
        }

        let mut seen = std::collections::HashSet::new();
        let mut result = Vec::new();

        // A query wider than the occupied cell count (radius 1e30 spans ~2^64 cells) walks the
        // buckets instead of the range — bounded by what exists rather than by the query.
        if cells > self.buckets.len() as i64 {
            for (&(col, row), bucket) in &self.buckets {
                if (col_min..=col_max).contains(&col) && (row_min..=row_max).contains(&row) {
                    for &entity in bucket {
                        if seen.insert(entity) {
                            result.push(entity);
                        }
                    }
                }
            }
            return result;
        }

        for col in col_min..=col_max {
            for row in row_min..=row_max {
                if let Some(bucket) = self.buckets.get(&(col, row)) {
                    for &entity in bucket {
                        if seen.insert(entity) {
                            result.push(entity);
                        }
                    }
                }
            }
        }
        result
    }
}

// ─── CollisionGridSystem ──────────────────────────────────────────────────────

/// Rebuilds the `SpatialGrid` World resource every frame.
///
/// Mirrors the [`crate::physics::PhysicsSystem`] / `PhysicsWorld` pattern: the
/// grid lives in the World as a resource, and this system *moves* it out, rebuilds
/// it in place, and moves it back each frame (remove → rebuild → insert). Because
/// `rebuild` only `clear()`s and refills the existing `HashMap`s, their allocations
/// are reused across frames and no per-frame deep clone is made.
///
/// After this system runs, any later system can read the grid with
/// `world.resource::<SpatialGrid>()` and call `query_radius` / `query_aabb`.
///
/// ```ignore
/// app.add_system(CollisionGridSystem::new(128.0));
/// // later systems: if let Some(grid) = world.resource::<SpatialGrid>() { grid.query_radius(..) }
/// ```
pub struct CollisionGridSystem {
    cell_size: f32,
}

impl CollisionGridSystem {
    /// `cell_size` must be positive and finite; anything else falls back to 128 (with a
    /// warning) rather than hanging the first rebuild.
    pub fn new(cell_size: f32) -> Self {
        Self {
            cell_size: usable_cell(cell_size),
        }
    }
}

impl CollisionGridSystem {
    /// Schedule label. Systems reading the mirrored `SpatialGrid` resource should
    /// declare `.after(CollisionGridSystem::LABEL)`.
    pub const LABEL: crate::ecs::schedule::SystemLabel = "engine::collision_grid";
}

impl System for CollisionGridSystem {
    fn run(&mut self, world: &mut World, _dt: f32) {
        // Take last frame's grid (keeping its allocated buckets) or make a fresh
        // one on the first frame, rebuild in place, then move it back. No clone.
        let mut grid = world
            .remove_resource::<SpatialGrid>()
            .unwrap_or_else(|| SpatialGrid::new(self.cell_size));
        grid.rebuild(world);
        world.insert_resource(grid);
    }
}

// ─── Unit tests ──────────────────────────────────────────────────────────────
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ecs::World;

    fn make_world_with_circle(pos: Vec2, radius: f32) -> (World, Entity) {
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
        world.add_component(e, Collider::Circle { radius });
        (world, e)
    }

    /// `query_radius` on an empty grid must return an empty Vec.
    #[test]
    fn empty_grid_returns_empty_query() {
        let grid = SpatialGrid::new(128.0);
        let result = grid.query_radius(Vec2::ZERO, 100.0, CollisionLayer::ALL);
        assert!(result.is_empty());
    }

    /// A single Circle collider within the radius must be detected.
    #[test]
    fn single_circle_in_radius() {
        let (world, e) = make_world_with_circle(Vec2::new(50.0, 50.0), 16.0);
        let mut grid = SpatialGrid::new(128.0);
        grid.rebuild(&world);

        // distance from query center = 0, radius 200 → must be detected
        let result = grid.query_radius(Vec2::new(50.0, 50.0), 200.0, CollisionLayer::ALL);
        assert!(result.contains(&e), "entity should be within the radius");
    }

    /// Entities whose layer ANDs to 0 with the mask must be excluded.
    #[test]
    fn layer_mask_filters_results() {
        let mut world = World::new();

        // LAYER_A entity
        let e_a = world.spawn();
        world.add_component(
            e_a,
            Transform {
                position: Vec2::new(10.0, 10.0),
                scale: Vec2::ONE,
                rotation: 0.0,
                z: 0.0,
            },
        );
        world.add_component(e_a, Collider::Circle { radius: 8.0 });
        world.add_component(e_a, CollisionLayer(1 << 0)); // bit 0

        // LAYER_B entity
        let e_b = world.spawn();
        world.add_component(
            e_b,
            Transform {
                position: Vec2::new(20.0, 10.0),
                scale: Vec2::ONE,
                rotation: 0.0,
                z: 0.0,
            },
        );
        world.add_component(e_b, Collider::Circle { radius: 8.0 });
        world.add_component(e_b, CollisionLayer(1 << 1)); // bit 1

        let mut grid = SpatialGrid::new(128.0);
        grid.rebuild(&world);

        // bit 0 mask → only e_a detected, e_b excluded
        let result = grid.query_radius(Vec2::ZERO, 500.0, CollisionLayer(1 << 0));
        assert!(result.contains(&e_a), "e_a should match the mask");
        assert!(!result.contains(&e_b), "e_b should not match the mask");
    }

    /// `CollisionGridSystem` must mirror the rebuilt grid into the World resource
    /// (remove→rebuild→insert pattern, no deep clone).
    #[test]
    fn grid_system_mirrors_grid_to_resource() {
        let (mut world, e) = make_world_with_circle(Vec2::new(50.0, 50.0), 16.0);
        let mut system = CollisionGridSystem::new(128.0);

        // First frame: builds a fresh grid from scratch (no prior resource).
        system.run(&mut world, 0.016);
        let grid = world
            .resource::<SpatialGrid>()
            .expect("grid system should mirror a SpatialGrid resource");
        assert!(
            grid.entries.contains_key(&e),
            "entity should be in the mirror"
        );
        assert!(grid
            .query_radius(Vec2::new(50.0, 50.0), 200.0, CollisionLayer::ALL)
            .contains(&e));

        // Second frame: must reuse the previous frame's grid (remove→rebuild→insert).
        system.run(&mut world, 0.016);
        let grid = world.resource::<SpatialGrid>().unwrap();
        assert!(
            grid.entries.contains_key(&e),
            "mirror should persist after rebuild"
        );

        // After despawn, one more frame should remove the entity from the mirror too.
        world.despawn(e);
        system.run(&mut world, 0.016);
        let grid = world.resource::<SpatialGrid>().unwrap();
        assert!(
            !grid.entries.contains_key(&e),
            "despawned entity should be removed from the mirror"
        );
    }

    /// After despawn and rebuild, the entity must be absent from results.
    #[test]
    fn rebuild_after_despawn() {
        let (mut world, e) = make_world_with_circle(Vec2::new(30.0, 30.0), 10.0);
        let mut grid = SpatialGrid::new(128.0);

        grid.rebuild(&world);
        assert!(!grid
            .query_radius(Vec2::ZERO, 500.0, CollisionLayer::ALL)
            .is_empty());

        // rebuild after despawn
        world.despawn(e);
        grid.rebuild(&world);

        let result = grid.query_radius(Vec2::ZERO, 500.0, CollisionLayer::ALL);
        assert!(
            result.is_empty(),
            "despawned entity should not appear in results"
        );
    }

    /// Regression for `candidates_in_aabb`: a collider larger than a cell is registered in
    /// several buckets, so a multi-cell query must dedup it to a single result, while a
    /// single-cell query (the fast path that skips the dedup `HashSet`) still finds it.
    #[test]
    fn candidates_dedup_across_cells_and_single_cell_fast_path() {
        // Circle r=200 at (100,100) with cell=128 → AABB spans multiple cells (in each bucket).
        let (world, e) = make_world_with_circle(Vec2::new(100.0, 100.0), 200.0);
        let mut grid = SpatialGrid::new(128.0);
        grid.rebuild(&world);

        // Multi-cell query: the dedup path must return the spanning collider exactly once.
        let multi = grid.query_aabb(
            Vec2::new(-200.0, -200.0),
            Vec2::new(400.0, 400.0),
            CollisionLayer::ALL,
        );
        assert_eq!(
            multi.iter().filter(|&&x| x == e).count(),
            1,
            "collider spanning multiple cells must be deduped to a single result"
        );

        // Single-cell query (fast path, no dedup set): still returns the in-cell candidate.
        let single = grid.query_aabb(
            Vec2::new(100.0, 100.0),
            Vec2::new(101.0, 101.0),
            CollisionLayer::ALL,
        );
        assert!(
            single.contains(&e),
            "single-cell fast path must return the in-cell candidate"
        );
    }

    /// A parented collider must be indexed at its **world** position.
    ///
    /// `Transform.position` on a child is only the parent-relative offset; the world position is
    /// `GlobalTransform`, which `HierarchySystem` composes and which the renderer already reads.
    /// Indexing by the local offset put a hitbox parented to a moving character near the world
    /// origin while its sprite drew correctly on the character — so hits landed in empty space
    /// and nothing about the scene looked wrong.
    #[test]
    fn rebuild_indexes_children_at_their_global_position() {
        let mut world = World::new();
        let child = world.spawn();
        // Local offset is small; the parent carries it far away.
        world.add_component(
            child,
            Transform::new(Vec2::new(4.0, 0.0), Vec2::splat(8.0), 0.0),
        );
        world.add_component(child, Collider::Circle { radius: 8.0 });
        world.add_component(
            child,
            crate::hierarchy::GlobalTransform {
                position: Vec2::new(500.0, 500.0),
                scale: Vec2::splat(8.0),
                rotation: 0.0,
                z: 0.0,
            },
        );

        let mut grid = SpatialGrid::new(64.0);
        grid.rebuild(&world);

        assert!(
            grid.query_radius(Vec2::new(500.0, 500.0), 16.0, CollisionLayer::ALL)
                .contains(&child),
            "the collider was not indexed at its GlobalTransform position"
        );
        assert!(
            !grid
                .query_radius(Vec2::new(4.0, 0.0), 16.0, CollisionLayer::ALL)
                .contains(&child),
            "the collider is still indexed at its parent-relative offset"
        );
    }

    /// The capacity-reuse in `rebuild` keeps a cell's `Vec` after the cell empties, which is what
    /// makes a stable scene allocation-free. This pins the bound on the other side: a scene that
    /// roams must not accumulate one bucket per cell it has ever touched.
    #[test]
    fn a_roaming_scene_does_not_grow_the_bucket_map_without_bound() {
        let mut world = World::new();
        let e = world.spawn();
        world.add_component(e, Transform::default());
        world.add_component(e, Collider::Circle { radius: 8.0 });

        let mut grid = SpatialGrid::new(128.0);
        // Walk far enough to touch hundreds of distinct cells, rebuilding at each step the way a
        // scrolling game would.
        for step in 0..400 {
            if let Some(tr) = world.get_mut::<Transform>(e) {
                tr.position = Vec2::new(step as f32 * 200.0, 0.0);
            }
            grid.rebuild(&world);
        }

        // One collider occupies 1-2 cells, so the live set is tiny; the prune keeps the map near
        // that rather than near 400.
        assert!(
            grid.buckets.len() <= 8,
            "bucket map grew to {} entries while tracking ONE roaming collider — the prune in \
             clear_buckets_reusing_capacity is not firing",
            grid.buckets.len()
        );
        // And it still answers correctly at the final position.
        let hits = grid.query_radius(Vec2::new(399.0 * 200.0, 0.0), 16.0, CollisionLayer::ALL);
        assert!(
            hits.contains(&e),
            "the collider must still be found at its final position"
        );
    }

    // ── Group 5: degenerate cell / collider sizes must not hang ──────────────

    /// Env var naming the test a child process should run for real (see [`bounded`]).
    const HANG_CHILD_ENV: &str = "ENGINE_GRID_HANG_CHILD";

    /// Runs the dangerous part of hang test `name` in a **child process** and fails if it does
    /// not finish within 10 s, killing the child.
    ///
    /// The cases below are ~2^32–2^64-iteration, allocating loops when a guard is missing; with
    /// the guards they take milliseconds. A thread cannot be stopped from outside, so a timed-out
    /// thread would keep allocating while the rest of the suite runs. A process can be killed.
    ///
    /// In the parent this re-runs the current test binary with `--exact <this test>` and
    /// [`HANG_CHILD_ENV`] set to `name`; in that child the same call runs `f` directly.
    fn bounded(name: &str, f: impl FnOnce()) {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        if std::env::var(HANG_CHILD_ENV).as_deref() == Ok(name) {
            f();
            return;
        }
        let path = format!("{}::{name}", module_path!().split_once("::").unwrap().1);
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &path, "--nocapture", "--test-threads=1"])
            .env(HANG_CHILD_ENV, name)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn the hang-test child");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                use std::io::Read;
                let (mut out, mut err) = (String::new(), String::new());
                let _ = child.stdout.take().unwrap().read_to_string(&mut out);
                let _ = child.stderr.take().unwrap().read_to_string(&mut err);
                assert!(
                    status.success(),
                    "{name} failed in its child process:\n{err}"
                );
                // A wrong `--exact` path runs zero tests and still exits 0 — refuse that.
                assert!(
                    out.contains("test result: ok. 1 passed"),
                    "{name}: the child did not run exactly this test:\n{out}"
                );
                return;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait(); // reap — no zombie, no leftover process
                panic!("{name}: did not finish within 10 s — an unbounded cell loop is back (child killed)");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// An inverted AABB — negative half extents, e.g. `(1e30, -128)` — is ~2^32 cells wide and
    /// 0 tall. A cell *count* of 0 slipped under the size limit, and the outer column loop then
    /// ran ~2^32 times with an empty inner loop. Empty spans must be rejected up front, for
    /// colliders and for queries.
    #[test]
    fn inverted_bounds_do_not_hang() {
        bounded("inverted_bounds_do_not_hang", || {
            let mut world = World::new();
            let e = world.spawn();
            world.add_component(e, Transform::default());
            world.add_component(
                e,
                Collider::Aabb {
                    half_extents: Vec2::new(1e30, -128.0),
                },
            );
            let (_, ok) = {
                let ok = world.spawn();
                world.add_component(
                    ok,
                    Transform {
                        position: Vec2::new(10.0, 10.0),
                        ..Default::default()
                    },
                );
                world.add_component(ok, Collider::Circle { radius: 4.0 });
                ((), ok)
            };
            let mut grid = SpatialGrid::new(128.0);
            grid.rebuild(&world);
            assert!(grid
                .query_radius(Vec2::new(10.0, 10.0), 1.0, CollisionLayer::ALL)
                .contains(&ok));
            // Inverted query: wide in x, inverted in y.
            let _ = grid.query_aabb(
                Vec2::new(-1e30, 500.0),
                Vec2::new(1e30, -500.0),
                CollisionLayer::ALL,
            );
        });
    }

    /// Cell size 0 (or negative / NaN / inf) turned `floor() as i32` into `i32::MIN/MAX` and the
    /// bucket loops ran ~2^64 times. The grid must fall back to a usable cell size.
    #[test]
    fn degenerate_cell_size_does_not_hang() {
        bounded("degenerate_cell_size_does_not_hang", || {
            for cell in [0.0, -5.0, f32::NAN, f32::INFINITY] {
                let (mut world, e) = make_world_with_circle(Vec2::new(50.0, 50.0), 16.0);
                CollisionGridSystem::new(cell).run(&mut world, 0.016);
                let grid = world.resource::<SpatialGrid>().unwrap();
                assert!(
                    grid.query_radius(Vec2::new(50.0, 50.0), 10.0, CollisionLayer::ALL)
                        .contains(&e),
                    "cell {cell}: the grid must still work"
                );
                let mut g = SpatialGrid::new(cell);
                g.rebuild(&world);
                assert!(g
                    .query_aabb(Vec2::splat(40.0), Vec2::splat(60.0), CollisionLayer::ALL)
                    .contains(&e));
            }
        });
    }

    /// A huge collider (a RON zone with `radius: 1e30`) spans ~2^64 cells. It must be indexed in
    /// bounded time and still be found by queries anywhere it covers. (An *infinite* radius is
    /// malformed and skipped — see `malformed_colliders_are_skipped_and_queries_do_not_panic`.)
    #[test]
    fn huge_collider_does_not_hang_and_is_still_found() {
        bounded("huge_collider_does_not_hang_and_is_still_found", || {
            for radius in [1e30_f32, 1e7] {
                let (mut world, e) = make_world_with_circle(Vec2::ZERO, radius);
                let small = world.spawn();
                world.add_component(
                    small,
                    Transform {
                        position: Vec2::new(300.0, 0.0),
                        ..Default::default()
                    },
                );
                world.add_component(small, Collider::Circle { radius: 4.0 });
                let mut grid = SpatialGrid::new(128.0);
                grid.rebuild(&world);
                let hits = grid.query_radius(Vec2::new(5000.0, -7000.0), 1.0, CollisionLayer::ALL);
                assert!(
                    hits.contains(&e),
                    "radius {radius}: huge collider must be found"
                );
                assert!(!hits.contains(&small));
                let hits =
                    grid.query_aabb(Vec2::splat(290.0), Vec2::splat(310.0), CollisionLayer::ALL);
                assert!(hits.contains(&e));
            }
        });
    }

    /// A huge query (radius 1e30) over a normal grid must not walk 2^64 empty cells.
    #[test]
    fn huge_query_does_not_hang() {
        bounded("huge_query_does_not_hang", || {
            let (world, e) = make_world_with_circle(Vec2::new(50.0, 50.0), 16.0);
            let mut grid = SpatialGrid::new(128.0);
            grid.rebuild(&world);
            for r in [1e30_f32, f32::INFINITY, 1e7] {
                assert!(
                    grid.query_radius(Vec2::ZERO, r, CollisionLayer::ALL)
                        .contains(&e),
                    "query radius {r}"
                );
                assert!(
                    grid.query_aabb(Vec2::splat(-r), Vec2::splat(r), CollisionLayer::ALL)
                        .contains(&e),
                    "query aabb {r}"
                );
            }
        });
    }

    /// Malformed colliders — NaN / infinite sizes or centres, negative radius or half extents —
    /// are skipped by `rebuild` (with a warning), so no query's narrow-phase ever sees one.
    /// `(1e30, -1)` at y = 64 was the dangerous case: its inverted y-range sits inside one row, so
    /// the cell count stayed positive, it went on the oversized list, and every matching radius
    /// query panicked in `f32::clamp(65, 63)`.
    #[test]
    fn malformed_colliders_are_skipped_and_queries_do_not_panic() {
        // Includes an infinite-radius query, which loops ~2^64 cells if the bucket-walk guard
        // regresses — so it runs in a killable child too.
        bounded(
            "malformed_colliders_are_skipped_and_queries_do_not_panic",
            || {
                let mut world = World::new();
                let at = |world: &mut World, pos: Vec2, c: Collider| {
                    let e = world.spawn();
                    world.add_component(
                        e,
                        Transform {
                            position: pos,
                            ..Default::default()
                        },
                    );
                    world.add_component(e, c);
                    e
                };
                let bad = [
                    at(
                        &mut world,
                        Vec2::new(0.0, 64.0),
                        Collider::Aabb {
                            half_extents: Vec2::new(1e30, -1.0),
                        },
                    ),
                    at(
                        &mut world,
                        Vec2::ZERO,
                        Collider::Aabb {
                            half_extents: Vec2::new(f32::NAN, 4.0),
                        },
                    ),
                    at(
                        &mut world,
                        Vec2::ZERO,
                        Collider::Aabb {
                            half_extents: Vec2::new(4.0, -4.0),
                        },
                    ),
                    at(
                        &mut world,
                        Vec2::ZERO,
                        Collider::Circle { radius: f32::NAN },
                    ),
                    at(&mut world, Vec2::ZERO, Collider::Circle { radius: -3.0 }),
                    at(
                        &mut world,
                        Vec2::ZERO,
                        Collider::Circle {
                            radius: f32::INFINITY,
                        },
                    ),
                    at(
                        &mut world,
                        Vec2::new(f32::NAN, 0.0),
                        Collider::Circle { radius: 4.0 },
                    ),
                ];
                let good = at(
                    &mut world,
                    Vec2::new(10.0, 64.0),
                    Collider::Circle { radius: 4.0 },
                );
                let mut grid = SpatialGrid::new(128.0);
                grid.rebuild(&world);
                for e in bad {
                    assert!(
                        !grid.entries.contains_key(&e),
                        "malformed collider {e:?} must be skipped"
                    );
                }
                let hits = grid.query_radius(Vec2::new(10.0, 64.0), 5.0, CollisionLayer::ALL);
                assert_eq!(hits, vec![good]);
                // Malformed *queries* never reach `clamp` (it clamps against the collider's bounds,
                // which are now always valid) — check they cannot panic either.
                for r in [f32::NAN, -5.0, f32::INFINITY] {
                    let _ = grid.query_radius(Vec2::new(10.0, 64.0), r, CollisionLayer::ALL);
                }
                let _ = grid.query_radius(Vec2::splat(f32::NAN), 5.0, CollisionLayer::ALL);
                let _ =
                    grid.query_aabb(Vec2::splat(f32::NAN), Vec2::splat(5.0), CollisionLayer::ALL);
                let _ = grid.query_aabb(Vec2::splat(50.0), Vec2::splat(-50.0), CollisionLayer::ALL);
            },
        );
    }
}
