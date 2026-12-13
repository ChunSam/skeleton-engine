use std::collections::{HashMap, HashSet};

use glam::Vec2;

use crate::physics::body::PhysicsBody;
use crate::tilemap::Tilemap;

use super::{BodyHandle, ColliderHandle, PhysicsWorld, TileCollider};

// ── TileColliderIndex ────────────────────────────────────────────────────────

/// Tracks which tile cell owns which static collider so a mutating tilemap can
/// be re-synced incrementally (add/remove only changed cells) rather than
/// rebuilt from scratch on every change.
///
/// Pass an empty `TileColliderIndex` to
/// [`PhysicsWorld::sync_static_from_tilemap`] on the first call — that
/// performs a full build equivalent to
/// [`PhysicsWorld::add_static_from_tilemap`].
///
/// **Limitation (v1):** when a cell is present in *both* the current index
/// and the new desired state, the existing collider is left untouched even if
/// the `TileCollider` kind (groups, `one_way`) changed.  To change a cell's
/// kind, first clear it (tile id → 0) and sync, then restore the new kind and
/// sync again.
#[derive(Debug, Default)]
pub struct TileColliderIndex {
    // (row, col) -> (BodyHandle, ColliderHandle)
    cells: HashMap<(usize, usize), (BodyHandle, ColliderHandle)>,
    /// `(origin, tile_size, pixels_per_unit)` the tracked colliders were placed with. A sync
    /// against different geometry rebuilds every cell — occupancy alone cannot see a move.
    geometry: Option<(Vec2, f32, f32)>,
}

impl TileColliderIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of tracked collider cells.
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    /// Returns `true` if no cells are tracked.
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }
}

// ── Per-cell creation helper ─────────────────────────────────────────────────

/// Creates a single static tile collider using the same world-center + half-extent
/// math as `add_static_from_tilemap` so rendered tiles and colliders align exactly.
///
/// Inserts into `one_way_colliders` when `kind.one_way` is set.
/// Returns the `(BodyHandle, ColliderHandle)` pair.
fn create_tile_collider(
    world: &mut PhysicsWorld,
    tilemap: &Tilemap,
    ppu: f32,
    half: f32,
    row_idx: usize,
    col_idx: usize,
    kind: TileCollider,
) -> (BodyHandle, ColliderHandle) {
    let x = tilemap.origin.x + col_idx as f32 * tilemap.tile_size + tilemap.tile_size * 0.5;
    let y = tilemap.origin.y + row_idx as f32 * tilemap.tile_size + tilemap.tile_size * 0.5;
    let pair = world.add_static_box_with_groups(Vec2::new(x, y) / ppu, half, half, kind.groups);
    if kind.one_way {
        world.one_way_colliders.insert(pair.1 .0);
    }
    pair
}

// ── impl PhysicsWorld ────────────────────────────────────────────────────────

impl PhysicsWorld {
    /// Creates a static box collider for each tile in the tilemap.
    ///
    /// World-center coordinates are computed using the same convention as
    /// [`crate::tilemap::TilemapSystem`] when placing tile sprites, so rendered tiles
    /// and colliders align exactly. A collider is created only for tiles where
    /// `collider_for` returns [`Some`]; [`None`] tiles are skipped (empty cells,
    /// decorative tiles, etc.). [`TileCollider`] allows mixing solid and one-way
    /// platform tiles in a single call (one-way tiles are automatically tagged via
    /// [`PhysicsWorld::set_one_way`]).
    ///
    /// `pixels_per_unit` is the scale factor that converts world (pixel) coordinates
    /// to physics (meter) units.
    /// The return value is a list of created `(BodyHandle, ColliderHandle)` pairs
    /// (spawn order: row → column).
    pub fn add_static_from_tilemap(
        &mut self,
        tilemap: &Tilemap,
        pixels_per_unit: f32,
        mut collider_for: impl FnMut(u32) -> Option<TileCollider>,
    ) -> Vec<(BodyHandle, ColliderHandle)> {
        let ppu = pixels_per_unit.max(f32::MIN_POSITIVE);
        let half = (tilemap.tile_size * 0.5) / ppu;
        let mut handles = Vec::new();
        for (row_idx, row) in tilemap.tiles.iter().enumerate() {
            for (col_idx, &tile_id) in row.iter().enumerate() {
                let Some(kind) = collider_for(tile_id) else {
                    continue;
                };
                let pair = create_tile_collider(self, tilemap, ppu, half, row_idx, col_idx, kind);
                handles.push(pair);
            }
        }
        let created: Vec<_> = handles.iter().map(|(_, c)| c.0).collect();
        self.admit_new_tiles(&created);
        handles
    }

    /// Incrementally syncs tile colliders against `index` so only cells whose
    /// desired collider presence changed are added or removed.
    ///
    /// An empty `index` on the first call performs a full build equivalent to
    /// [`PhysicsWorld::add_static_from_tilemap`]. For a tilemap you intend to
    /// mutate at runtime, do the **initial** build through this method (with a
    /// fresh [`TileColliderIndex`]) rather than `add_static_from_tilemap` — that
    /// way the index tracks every collider and later syncs can remove the exact
    /// cell that was dug. Do not mix the two on the same tiles: colliders created
    /// by `add_static_from_tilemap` are untracked, so a later sync would add a
    /// second, overlapping collider and the original would never be removed.
    ///
    /// `pixels_per_unit` is the scale factor that converts world (pixel)
    /// coordinates to physics (meter) units.
    ///
    /// **Algorithm:**
    /// 1. Compute desired set — every `(row, col)` where
    ///    `collider_for(tile_id)` returns `Some`.
    /// 2. *Removals* — cells in `index` but not in the desired set: the
    ///    collider is removed via [`PhysicsWorld::remove_body`] (which already
    ///    purges `one_way_colliders` and refreshes the query pipeline) and the
    ///    entry is dropped from `index`.
    /// 3. *Additions* — desired cells not yet in `index`: a new static box
    ///    collider is created (same math as `add_static_from_tilemap`, row →
    ///    column order) and stored in `index`.
    /// 4. *Unchanged cells* (present in both index and desired set) are left
    ///    untouched.
    ///
    /// If the tilemap's `origin` or `tile_size` (or `pixels_per_unit`) differs from the last
    /// sync, every tracked collider is removed and rebuilt at the new place first.
    ///
    /// **Limitation (v1):** an existing cell whose `TileCollider` kind
    /// (groups / `one_way`) changes is NOT re-evaluated — only its *presence*
    /// is diffed.  To change a cell's kind, clear it (tile id → 0) and sync,
    /// then restore the new kind and sync again.
    pub fn sync_static_from_tilemap(
        &mut self,
        tilemap: &Tilemap,
        pixels_per_unit: f32,
        mut collider_for: impl FnMut(u32) -> Option<TileCollider>,
        index: &mut TileColliderIndex,
    ) {
        let ppu = pixels_per_unit.max(f32::MIN_POSITIVE);
        let half = (tilemap.tile_size * 0.5) / ppu;

        // Removals are deferred and the query pipeline rebuilt once for the whole batch: a
        // rebuild walks every collider, so one per erased cell costs cells × colliders.
        let mut removed = false;

        // 0. Geometry changed (tilemap moved, tile size or ppu changed): every tracked
        //    collider sits at the old place, so drop them all and let step 3 rebuild.
        let geometry = (tilemap.origin, tilemap.tile_size, ppu);
        if index.geometry != Some(geometry) {
            for (_, (body_handle, collider_handle)) in index.cells.drain() {
                self.remove_body_deferred(&PhysicsBody {
                    rigid_body_handle: body_handle,
                    collider_handle,
                });
                removed = true;
            }
            index.geometry = Some(geometry);
        }

        // 1. Compute desired set.
        let mut desired: HashMap<(usize, usize), TileCollider> = HashMap::new();
        for (row_idx, row) in tilemap.tiles.iter().enumerate() {
            for (col_idx, &tile_id) in row.iter().enumerate() {
                if let Some(kind) = collider_for(tile_id) {
                    desired.insert((row_idx, col_idx), kind);
                }
            }
        }

        // 2. Removals: cells in index but not desired.
        let to_remove: Vec<(usize, usize)> = index
            .cells
            .keys()
            .filter(|key| !desired.contains_key(*key))
            .copied()
            .collect();
        for key in to_remove {
            if let Some((body_handle, collider_handle)) = index.cells.remove(&key) {
                let physics_body = PhysicsBody {
                    rigid_body_handle: body_handle,
                    collider_handle,
                };
                self.remove_body_deferred(&physics_body);
                removed = true;
            }
        }

        // 3. Additions: desired cells not yet in index (row → col order for stability).
        let mut to_add: Vec<(usize, usize)> = desired
            .keys()
            .filter(|key| !index.cells.contains_key(*key))
            .copied()
            .collect();
        // Sort by row then col for deterministic, stable ordering.
        to_add.sort_unstable();
        let mut created = Vec::with_capacity(to_add.len());
        for (row_idx, col_idx) in to_add {
            let kind = desired[&(row_idx, col_idx)];
            let pair = create_tile_collider(self, tilemap, ppu, half, row_idx, col_idx, kind);
            index.cells.insert((row_idx, col_idx), pair);
            created.push(pair.1 .0);
        }
        // `admit_new_tiles` refreshes when it added anything.
        if removed && created.is_empty() {
            self.refresh_queries();
        }
        self.admit_new_tiles(&created);
    }
}

// ── TilemapColliders component ─────────────────────────────────────────────────

/// Which tile ids become solid box colliders when a [`TilemapColliders`] entity is synced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SolidTiles {
    /// Any non-zero tile id is solid (the common "0 = empty, anything else = wall" convention).
    NonZero,
    /// Only these specific tile ids are solid; everything else is empty.
    ///
    /// Stored as a [`HashSet`] for O(1) membership tests — prefer the [`SolidTiles::only`]
    /// constructor over constructing this variant directly.
    Only(HashSet<u32>),
}

impl SolidTiles {
    /// Builds a `SolidTiles::Only` from any iterable of tile ids.
    ///
    /// ```rust,no_run
    /// use engine::SolidTiles;
    /// let solid = SolidTiles::only([1, 2, 3]);
    /// ```
    pub fn only(ids: impl IntoIterator<Item = u32>) -> Self {
        SolidTiles::Only(ids.into_iter().collect())
    }

    /// The `collider_for` rule this variant represents: solid tiles → [`TileCollider::solid`].
    pub fn collider_for(&self, tile_id: u32) -> Option<TileCollider> {
        let solid = match self {
            SolidTiles::NonZero => tile_id != 0,
            SolidTiles::Only(ids) => ids.contains(&tile_id),
        };
        solid.then(TileCollider::solid)
    }
}

/// Opt-in component: attach to a [`Tilemap`] entity to keep its static tile colliders in the
/// [`PhysicsWorld`] resource in sync when the tilemap is mutated — by the editor's Tile Paint or a
/// game's runtime `set_tile`. Without it, tilemap edits are visual-only (no collider change).
///
/// Carries the `pixels_per_unit` + solid-tile rule the generic sync needs (which the editor can't
/// infer) plus the persistent [`TileColliderIndex`] that makes resyncs incremental. Build the initial
/// colliders through [`sync`](Self::sync) (a fresh index does a full build) — do **not** also call
/// [`PhysicsWorld::add_static_from_tilemap`] on the same tiles, or you get untracked duplicates.
///
/// # Cleanup — call `drain_into_physics` before despawning
///
/// `World::despawn` has no lifecycle hook, so **the rapier bodies owned by this component are
/// NOT removed automatically when the entity is despawned**. Failing to clean up leaks every
/// `(BodyHandle, ColliderHandle)` tracked by the internal index. Always call
/// [`drain_into_physics`](Self::drain_into_physics) before (or instead of) despawning the entity:
///
/// ```rust,no_run
/// # use engine::{TilemapColliders, PhysicsWorld};
/// # use engine::ecs::World;
/// # let mut world = World::new();
/// # let e = world.spawn();
/// # world.insert_resource(PhysicsWorld::new(glam::Vec2::ZERO));
/// world.with_resource_mut::<PhysicsWorld, _>(|physics, world| {
///     if let Some(tc) = world.get_mut::<TilemapColliders>(e) {
///         tc.drain_into_physics(physics);
///     }
/// });
/// world.despawn(e);
/// ```
///
/// # Example
/// ```rust,no_run
/// use engine::{TilemapColliders, SolidTiles};
/// # use engine::{App, Tilemap, TilemapAtlas, PhysicsWorld};
/// # use glam::Vec2;
/// let mut app = App::new();
/// # let tm = Tilemap::new(TilemapAtlas::new("t.png", 1, 1), vec![vec![1]], 32.0, Vec2::ZERO);
/// let e = app.world.spawn();
/// app.world.add_component(e, tm);
/// app.world.add_component(e, TilemapColliders::new(32.0, SolidTiles::NonZero));
/// app.world.insert_resource(PhysicsWorld::new(Vec2::ZERO));
/// // after any set_tile / paint:
/// app.sync_tilemap_colliders(e);
/// ```
#[derive(Debug)]
pub struct TilemapColliders {
    /// Scale converting world (pixel) coordinates to physics (meter) units. Must match the
    /// `pixels_per_unit` the game's `PhysicsSystem` uses.
    pub pixels_per_unit: f32,
    /// Which tile ids become solid colliders.
    pub solid: SolidTiles,
    /// Tracks created colliders so resyncs only touch changed cells. Not serialized.
    index: TileColliderIndex,
}

impl TilemapColliders {
    /// New collider config with an empty index (first [`sync`](Self::sync) does a full build).
    pub fn new(pixels_per_unit: f32, solid: SolidTiles) -> Self {
        Self {
            pixels_per_unit,
            solid,
            index: TileColliderIndex::new(),
        }
    }

    /// Sync this tilemap's colliders into `physics` (incremental add/remove of changed cells).
    /// Call after the `tilemap` mutates.
    pub fn sync(&mut self, physics: &mut PhysicsWorld, tilemap: &Tilemap) {
        physics.sync_static_from_tilemap(
            tilemap,
            self.pixels_per_unit,
            |id| self.solid.collider_for(id),
            &mut self.index,
        );
    }

    /// Every collider this component currently owns — `PhysicsSystem` maps them to the
    /// tilemap entity so contacts with tiles produce events.
    pub(crate) fn collider_handles(
        &self,
    ) -> impl Iterator<Item = rapier2d::prelude::ColliderHandle> + '_ {
        self.index.cells.values().map(|(_, c)| c.0)
    }

    /// Number of tile colliders currently tracked.
    pub fn collider_count(&self) -> usize {
        self.index.len()
    }

    /// Removes every rapier body tracked by this component from `physics` and clears the
    /// internal index.
    ///
    /// **Must be called before despawning the entity** — `World::despawn` has no lifecycle
    /// hook, so bodies are not cleaned up automatically. After this call the component holds an
    /// empty index; calling [`sync`](Self::sync) again will perform a full rebuild.
    pub fn drain_into_physics(&mut self, physics: &mut PhysicsWorld) {
        let had_cells = !self.index.cells.is_empty();
        for (_key, (body_handle, collider_handle)) in self.index.cells.drain() {
            let body = PhysicsBody {
                rigid_body_handle: body_handle,
                collider_handle,
            };
            physics.remove_body_deferred(&body);
        }
        if had_cells {
            physics.refresh_queries();
        }
    }
}

/// Resync the static tile colliders of `entity` against the world's [`PhysicsWorld`] resource.
///
/// No-op (returns `false`) unless `entity` has both a [`Tilemap`] and a [`TilemapColliders`] and the
/// world holds a [`PhysicsWorld`] resource. Usable from any system with `&mut World`; the editor calls
/// it after a paint stroke (and on undo/redo) so colliders track the tiles. Returns `true` if a
/// `PhysicsWorld` was present (the sync ran).
pub fn sync_tilemap_entity_colliders(
    world: &mut crate::ecs::World,
    entity: crate::ecs::Entity,
) -> bool {
    // Clone the tilemap out first so the immutable component borrow is released before we take the
    // mutable PhysicsWorld resource + the mutable TilemapColliders component.
    let Some(tilemap) = world.get::<Tilemap>(entity).cloned() else {
        return false;
    };
    world.with_resource_mut::<PhysicsWorld, _>(|physics, world| {
        if let Some(colliders) = world.get_mut::<TilemapColliders>(entity) {
            colliders.sync(physics, &tilemap);
        }
    })
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics::character::CharacterController;
    use crate::tilemap::TilemapAtlas;

    fn make_world() -> PhysicsWorld {
        PhysicsWorld::new(glam::Vec2::ZERO)
    }

    /// Build a solid 3×3 tilemap where every cell has tile_id = 1.
    fn solid_3x3() -> Tilemap {
        let atlas = TilemapAtlas::new("tiles.png", 4, 4);
        let tiles = vec![vec![1u32; 3]; 3];
        Tilemap::new(atlas, tiles, 32.0, glam::Vec2::ZERO)
    }

    fn solid_kind(tile_id: u32) -> Option<TileCollider> {
        if tile_id > 0 {
            Some(TileCollider::solid())
        } else {
            None
        }
    }

    // ── 1. Empty index = full build ───────────────────────────────────────────

    #[test]
    fn empty_index_full_build_parity() {
        let tilemap = solid_3x3();
        const PPU: f32 = 32.0;

        // Reference count from add_static_from_tilemap.
        let mut ref_world = make_world();
        let handles = ref_world.add_static_from_tilemap(&tilemap, PPU, solid_kind);
        let expected = handles.len();

        // sync on empty index should produce the same count.
        let mut world = make_world();
        let mut index = TileColliderIndex::new();
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);

        assert_eq!(
            index.len(),
            expected,
            "sync on empty index must match add_static_from_tilemap count"
        );
        assert_eq!(expected, 9, "3×3 all-solid = 9 colliders");
    }

    // ── 2. Remove one cell ────────────────────────────────────────────────────

    #[test]
    fn remove_one_cell_decrements_index() {
        let mut tilemap = solid_3x3();
        const PPU: f32 = 32.0;

        let mut world = make_world();
        let mut index = TileColliderIndex::new();
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);
        assert_eq!(index.len(), 9);

        // Clear cell (1, 2) — set tile_id to 0.
        tilemap.tiles[1][2] = 0;
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);

        assert_eq!(index.len(), 8, "one cell removed → 8 remaining");
        assert!(
            !index.cells.contains_key(&(1, 2)),
            "removed cell key must be gone from index"
        );
    }

    // ── 3. Re-add a cell ──────────────────────────────────────────────────────

    #[test]
    fn re_add_cell_increments_index() {
        let mut tilemap = solid_3x3();
        const PPU: f32 = 32.0;

        let mut world = make_world();
        let mut index = TileColliderIndex::new();

        // Full build, then remove one.
        tilemap.tiles[0][0] = 0;
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);
        assert_eq!(index.len(), 8);

        // Restore cell (0, 0).
        tilemap.tiles[0][0] = 1;
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);

        assert_eq!(index.len(), 9, "re-added cell → back to 9");
        assert!(
            index.cells.contains_key(&(0, 0)),
            "re-added cell key must be in index"
        );
    }

    // ── 4. One-way retained in one_way_colliders ──────────────────────────────

    #[test]
    fn one_way_tile_registered_in_world() {
        let atlas = TilemapAtlas::new("tiles.png", 4, 4);
        // tile_id 1 = solid, tile_id 2 = one-way.
        let tiles = vec![vec![1u32, 2u32]];
        let tilemap = Tilemap::new(atlas, tiles, 32.0, glam::Vec2::ZERO);

        let mut world = make_world();
        let mut index = TileColliderIndex::new();
        world.sync_static_from_tilemap(
            &tilemap,
            32.0,
            |id| match id {
                1 => Some(TileCollider::solid()),
                2 => Some(TileCollider::one_way()),
                _ => None,
            },
            &mut index,
        );

        assert_eq!(index.len(), 2, "both tiles should produce colliders");

        // The one-way cell (0, 1) must be flagged in the world.
        let (_, one_way_col) = index.cells[&(0, 1)];
        assert!(
            world.is_one_way(one_way_col),
            "one-way tile collider must be marked in one_way_colliders"
        );
        // Solid cell (0, 0) must NOT be one-way.
        let (_, solid_col) = index.cells[&(0, 0)];
        assert!(
            !world.is_one_way(solid_col),
            "solid tile collider must NOT be marked as one-way"
        );
    }

    // ── 5. No-op sync leaves count unchanged ─────────────────────────────────

    #[test]
    fn noop_sync_leaves_count_unchanged() {
        let tilemap = solid_3x3();
        const PPU: f32 = 32.0;

        let mut world = make_world();
        let mut index = TileColliderIndex::new();

        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);
        let count_after_first = index.len();

        // Sync again without any tilemap change.
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);

        assert_eq!(
            index.len(),
            count_after_first,
            "no-op sync must not change index length"
        );
    }

    // ── TilemapColliders component ────────────────────────────────────────────

    #[test]
    fn solid_tiles_rules() {
        assert!(SolidTiles::NonZero.collider_for(1).is_some());
        assert!(SolidTiles::NonZero.collider_for(0).is_none());
        let only = SolidTiles::only([2, 3]);
        assert!(only.collider_for(2).is_some());
        assert!(only.collider_for(3).is_some());
        assert!(only.collider_for(1).is_none());
        assert!(only.collider_for(0).is_none());
    }

    /// `SolidTiles::only` constructor — a tile in the set is solid, one not in it is not.
    #[test]
    fn solid_tiles_only_constructor_membership() {
        let solid = SolidTiles::only([10u32, 20, 30]);
        // Members → solid.
        assert!(solid.collider_for(10).is_some(), "tile 10 should be solid");
        assert!(solid.collider_for(20).is_some(), "tile 20 should be solid");
        assert!(solid.collider_for(30).is_some(), "tile 30 should be solid");
        // Non-members → empty.
        assert!(
            solid.collider_for(0).is_none(),
            "tile 0 should not be solid"
        );
        assert!(
            solid.collider_for(11).is_none(),
            "tile 11 should not be solid"
        );
        // Clone equivalence — HashSet preserves equality.
        assert_eq!(solid, SolidTiles::only([30u32, 20, 10]));
    }

    #[test]
    fn tilemap_colliders_sync_adds_and_removes() {
        let mut tm = solid_3x3();
        let mut physics = make_world();
        let mut tc = TilemapColliders::new(32.0, SolidTiles::NonZero);

        tc.sync(&mut physics, &tm);
        assert_eq!(tc.collider_count(), 9, "full build of a 3×3 solid map");

        // Erase the center cell → one collider removed.
        tm.set_tile(1, 1, 0);
        tc.sync(&mut physics, &tm);
        assert_eq!(
            tc.collider_count(),
            8,
            "erasing a cell removes its collider"
        );

        // Paint it back → collider restored.
        tm.set_tile(1, 1, 1);
        tc.sync(&mut physics, &tm);
        assert_eq!(tc.collider_count(), 9, "repainting restores the collider");
    }

    #[test]
    fn sync_tilemap_entity_colliders_free_fn() {
        use crate::ecs::World;
        let mut world = World::new();
        let e = world.spawn();
        world.add_component(e, solid_3x3());
        world.add_component(e, TilemapColliders::new(32.0, SolidTiles::NonZero));

        // No PhysicsWorld resource → no-op, returns false.
        assert!(!sync_tilemap_entity_colliders(&mut world, e));

        // With a PhysicsWorld resource → syncs, returns true.
        world.insert_resource(make_world());
        assert!(sync_tilemap_entity_colliders(&mut world, e));
        assert_eq!(
            world.get::<TilemapColliders>(e).unwrap().collider_count(),
            9
        );
    }

    #[test]
    fn sync_tilemap_entity_colliders_missing_component_is_false_path() {
        use crate::ecs::World;
        let mut world = World::new();
        let e = world.spawn();
        world.add_component(e, solid_3x3());
        world.insert_resource(make_world());
        // Has PhysicsWorld + Tilemap but NO TilemapColliders → with_resource_mut runs (true) but
        // nothing is synced; the entity gains no collider tracking.
        let ran = sync_tilemap_entity_colliders(&mut world, e);
        assert!(
            ran,
            "PhysicsWorld present so with_resource_mut returns true"
        );
        assert!(world.get::<TilemapColliders>(e).is_none());
    }

    // ── Task 6: drain_into_physics removes bodies from physics ────────────────

    /// Build colliders for a 3×3 tilemap, call `drain_into_physics`, and assert that the
    /// physics body count returns to the baseline (no bodies leaked).
    #[test]
    fn drain_into_physics_removes_all_bodies() {
        let tilemap = solid_3x3();
        let mut physics = make_world();
        let baseline = physics.rigid_body_set.len();

        let mut tc = TilemapColliders::new(32.0, SolidTiles::NonZero);
        tc.sync(&mut physics, &tilemap);

        assert_eq!(
            physics.rigid_body_set.len(),
            baseline + 9,
            "sync should have added 9 bodies"
        );

        tc.drain_into_physics(&mut physics);

        assert_eq!(
            physics.rigid_body_set.len(),
            baseline,
            "after drain, body count must return to baseline (no leak)"
        );
        assert_eq!(tc.collider_count(), 0, "index must be empty after drain");
    }

    /// A second `sync` after `drain_into_physics` must rebuild the full set of colliders.
    #[test]
    fn drain_then_resync_rebuilds() {
        let tilemap = solid_3x3();
        let mut physics = make_world();
        let mut tc = TilemapColliders::new(32.0, SolidTiles::NonZero);

        tc.sync(&mut physics, &tilemap);
        assert_eq!(tc.collider_count(), 9);

        tc.drain_into_physics(&mut physics);
        assert_eq!(tc.collider_count(), 0);

        // A fresh sync must treat the empty index as a full build.
        tc.sync(&mut physics, &tilemap);
        assert_eq!(
            tc.collider_count(),
            9,
            "resync after drain must rebuild 9 colliders"
        );
    }

    // ── Group 5: geometry change ──────────────────────────────────────────────

    /// Moving a tilemap (`origin`) or rescaling it (`tile_size`) must move its colliders —
    /// the sync used to diff occupancy only and left every collider at the old place.
    #[test]
    fn sync_follows_a_changed_origin_and_tile_size() {
        let mut tilemap = solid_3x3();
        const PPU: f32 = 32.0;
        let mut world = make_world();
        let mut index = TileColliderIndex::new();
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);

        let centre_of = |world: &PhysicsWorld, index: &TileColliderIndex| {
            let (_, c) = index.cells[&(0, 0)];
            let t = world.collider_set.get(c.0).unwrap().translation();
            glam::Vec2::new(t.x, t.y)
        };
        assert!((centre_of(&world, &index) - glam::Vec2::new(0.5, 0.5)).length() < 1e-4);

        tilemap.origin = glam::Vec2::new(320.0, 64.0);
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);
        let c = centre_of(&world, &index);
        assert!(
            (c - glam::Vec2::new(10.5, 2.5)).length() < 1e-4,
            "collider must follow the moved origin, got {c}"
        );

        tilemap.tile_size = 64.0;
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);
        let c = centre_of(&world, &index);
        assert!(
            (c - glam::Vec2::new(11.0, 3.0)).length() < 1e-4,
            "collider must follow the new tile size, got {c}"
        );
        assert_eq!(index.len(), 9);
        assert_eq!(
            world.collider_set.len(),
            9,
            "old colliders must be removed, not leaked"
        );
    }

    // ── Character vs. tile seams / tiles painted over a character ────────────

    const PPU: f32 = 32.0;
    const DT: f32 = 1.0 / 60.0;

    /// A 0.4-half-extent box or circle character at `pos` (physics units).
    fn character(
        world: &mut PhysicsWorld,
        pos: glam::Vec2,
        round: bool,
    ) -> (CharacterController, BodyHandle, ColliderHandle) {
        let (b, c) = if round {
            world.add_kinematic_circle(pos, 0.4)
        } else {
            world.add_kinematic_box(pos, 0.4, 0.4)
        };
        (CharacterController::new(), b, c)
    }

    /// Run one frame of movement (pixels) and return the resulting position.
    fn walk(
        world: &mut PhysicsWorld,
        ch: &mut (CharacterController, BodyHandle, ColliderHandle),
        desired: glam::Vec2,
    ) -> glam::Vec2 {
        world.move_character(&mut ch.0, ch.1, ch.2, desired, DT, PPU);
        world.step(DT);
        let t = world.rigid_body(ch.1).unwrap().translation();
        glam::Vec2::new(t.x, t.y)
    }

    /// Guard: not a bug. The tolerance covers the controller's own jitter, which a single
    /// seamless floor collider shows too.
    #[test]
    fn a_character_running_over_a_tile_row_does_not_snag_on_seams() {
        for round in [false, true] {
            for speed_px in [1.0_f32, 4.0, 13.0] {
                let atlas = TilemapAtlas::new("tiles.png", 4, 4);
                let tilemap =
                    Tilemap::new(atlas, vec![vec![1u32; 40]], 32.0, glam::Vec2::new(0.0, 0.0));
                let mut world = make_world();
                world.add_static_from_tilemap(&tilemap, PPU, solid_kind);
                // Row spans y 0..1; start resting just above it.
                let mut ch = character(&mut world, glam::Vec2::new(1.0, -0.45), round);
                world.step(DT);
                // Settle under "gravity".
                let mut pos = glam::Vec2::ZERO;
                for _ in 0..30 {
                    pos = walk(&mut world, &mut ch, glam::Vec2::new(0.0, 4.0));
                }
                let rest_y = pos.y;
                for frame in 0..80 {
                    let next = walk(&mut world, &mut ch, glam::Vec2::new(speed_px, 4.0));
                    let dx = next.x - pos.x;
                    assert!(
                        (dx - speed_px / PPU).abs() < 0.01,
                        "snag (round={round}, {speed_px}px) frame {frame} at x {}: moved {dx}",
                        pos.x
                    );
                    assert!(
                        (next.y - rest_y).abs() < 0.1 && ch.0.grounded,
                        "left the floor (round={round}, {speed_px}px) frame {frame}: {next}, grounded {}",
                        ch.0.grounded
                    );
                    pos = next;
                }
            }
        }
    }

    #[test]
    fn a_character_can_leave_a_tile_painted_over_it() {
        // Row 2 is the floor; the character rests on it in the cell that gets painted.
        for round in [false, true] {
            for off in [-0.3_f32, -0.05, 0.0, 0.05, 0.3] {
                for dir in [(4.0, 4.0), (-4.0, 4.0), (0.0, -4.0)] {
                    let atlas = TilemapAtlas::new("tiles.png", 4, 4);
                    let tiles = vec![vec![0u32; 20], vec![0; 20], vec![1; 20]];
                    let mut tilemap = Tilemap::new(atlas, tiles, 32.0, glam::Vec2::ZERO);
                    let mut world = make_world();
                    let mut index = TileColliderIndex::new();
                    world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);
                    let start = glam::Vec2::new(10.5 + off, 1.592);
                    let mut ch = character(&mut world, start, round);
                    world.step(DT);

                    assert!(tilemap.set_tile(1, 10, 1));
                    world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);
                    world.step(DT);

                    let dir = glam::Vec2::from(dir);
                    let mut pos = start;
                    for _ in 0..40 {
                        pos = walk(&mut world, &mut ch, dir);
                    }
                    let moved = pos - start;
                    let out = if dir.x == 0.0 {
                        moved.y < -1.0
                    } else {
                        // Walked out sideways without sinking through the floor.
                        moved.x * dir.x.signum() > 1.0 && moved.y.abs() < 0.05
                    };
                    assert!(
                        out,
                        "stuck in a painted tile (round={round}, off {off}, {dir}): {moved}"
                    );
                }
            }
        }
    }

    /// A character created or teleported deep into an existing wall gets no exemption: it
    /// cannot go further in.
    #[test]
    fn a_character_overlapping_an_older_tile_cannot_go_deeper() {
        for teleport in [false, true] {
            let atlas = TilemapAtlas::new("tiles.png", 4, 4);
            // One wall tile spanning x 3..4, y 0..1.
            let tilemap = Tilemap::new(atlas, vec![vec![0, 0, 0, 1]], 32.0, glam::Vec2::ZERO);
            let mut world = make_world();
            world.add_static_from_tilemap(&tilemap, PPU, solid_kind);
            let deep = glam::Vec2::new(2.9, 0.5);
            let at = if teleport {
                glam::Vec2::new(1.0, 0.5)
            } else {
                deep
            };
            let mut ch = character(&mut world, at, false);
            world.step(DT);
            if teleport {
                world
                    .rigid_body_mut(ch.1)
                    .unwrap()
                    .set_translation(rapier2d::prelude::Vector::new(deep.x, deep.y), true);
                world.step(DT);
            }
            let mut pos = deep;
            for _ in 0..20 {
                pos = walk(&mut world, &mut ch, glam::Vec2::new(4.0, 0.0));
            }
            assert!(
                pos.x < deep.x + 0.02,
                "teleport={teleport}: went in to {pos}"
            );
        }
    }

    /// The collision cast must start where a teleport put the body, even before a step.
    #[test]
    fn a_move_right_after_a_teleport_stops_at_the_wall() {
        let mut world = make_world();
        world.add_static_box(glam::Vec2::new(5.0, 0.0), 0.5, 2.0);
        let mut ch = character(&mut world, glam::Vec2::ZERO, false);
        world.step(DT);
        world
            .rigid_body_mut(ch.1)
            .unwrap()
            .set_translation(rapier2d::prelude::Vector::new(4.0, 0.0), true);
        let pos = walk(&mut world, &mut ch, glam::Vec2::new(64.0, 0.0));
        assert!((pos.x - 4.1).abs() < 0.03, "{pos}");
    }

    #[test]
    fn a_painted_tile_is_solid_again_once_the_character_is_out() {
        let atlas = TilemapAtlas::new("tiles.png", 4, 4);
        let mut tilemap = Tilemap::new(atlas, vec![vec![0u32; 5]], 32.0, glam::Vec2::ZERO);
        let mut world = make_world();
        let mut index = TileColliderIndex::new();
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);
        let mut ch = character(&mut world, glam::Vec2::new(2.5, 0.5), false);
        world.step(DT);
        assert!(tilemap.set_tile(0, 2, 1));
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);
        let mut pos = glam::Vec2::ZERO;
        for _ in 0..20 {
            pos = walk(&mut world, &mut ch, glam::Vec2::new(4.0, 0.0));
        }
        assert!(pos.x > 4.0, "did not get out: {pos}");
        for _ in 0..40 {
            pos = walk(&mut world, &mut ch, glam::Vec2::new(-4.0, 0.0));
        }
        assert!(pos.x > 3.39, "walked back into the tile: {pos}");
    }

    /// A 5×1 row (empty) with a character in cell 1; returns what is needed to paint it.
    fn row_with_character(
        x: f32,
    ) -> (
        PhysicsWorld,
        Tilemap,
        TileColliderIndex,
        (CharacterController, BodyHandle, ColliderHandle),
    ) {
        let atlas = TilemapAtlas::new("tiles.png", 4, 4);
        let tilemap = Tilemap::new(atlas, vec![vec![0u32; 5]], 32.0, glam::Vec2::ZERO);
        let mut world = make_world();
        let mut index = TileColliderIndex::new();
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);
        let ch = character(&mut world, glam::Vec2::new(x, 0.5), false);
        world.step(DT);
        (world, tilemap, index, ch)
    }

    /// A new wall blocks a move made before any step has seen it.
    #[test]
    fn a_tile_added_ahead_blocks_before_the_next_step() {
        let (mut world, mut tilemap, mut index, mut ch) = row_with_character(1.0);
        assert!(tilemap.set_tile(0, 2, 1));
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);
        let pos = walk(&mut world, &mut ch, glam::Vec2::new(64.0, 0.0));
        assert!(pos.x < 1.61, "went through the new wall: {pos}");
    }

    #[test]
    fn a_teleport_back_into_a_left_tile_gets_no_exemption() {
        let (mut world, mut tilemap, mut index, mut ch) = row_with_character(2.5);
        assert!(tilemap.set_tile(0, 2, 1));
        world.sync_static_from_tilemap(&tilemap, PPU, solid_kind, &mut index);
        let out = walk(&mut world, &mut ch, glam::Vec2::new(64.0, 0.0));
        assert!(out.x > 4.0, "did not get out: {out}");
        world
            .rigid_body_mut(ch.1)
            .unwrap()
            .set_translation(rapier2d::prelude::Vector::new(1.9, 0.5), true);
        world.step(DT);
        let mut pos = glam::Vec2::ZERO;
        for _ in 0..10 {
            pos = walk(&mut world, &mut ch, glam::Vec2::new(4.0, 0.0));
        }
        assert!(pos.x < 1.92, "went deeper: {pos}");
    }

    /// Feet 0.01 below the top of a tile that appears under them: a landing, not a paint-over.
    #[test]
    fn a_tile_appearing_barely_over_the_feet_is_stood_on() {
        for one_way in [true, false] {
            let atlas = TilemapAtlas::new("tiles.png", 4, 4);
            let tilemap = Tilemap::new(atlas, vec![vec![1u32; 6]], 32.0, glam::Vec2::ZERO);
            let mut world = make_world();
            let start = glam::Vec2::new(2.0, -0.39);
            let mut ch = character(&mut world, start, false);
            world.step(DT);
            world.add_static_from_tilemap(&tilemap, PPU, |_| {
                Some(if one_way {
                    TileCollider::one_way()
                } else {
                    TileCollider::solid()
                })
            });
            let mut pos = start;
            for _ in 0..30 {
                pos = walk(&mut world, &mut ch, glam::Vec2::new(2.0, 4.0));
            }
            assert!(pos.y < -0.37, "one_way={one_way}: sank to {pos}");
            assert!(pos.x > start.x + 1.0, "one_way={one_way}: stuck at {pos}");
        }
    }

    #[test]
    fn a_batch_erase_rebuilds_the_query_pipeline_once() {
        let mut tilemap = solid_3x3();
        let mut world = make_world();
        let mut index = TileColliderIndex::new();
        world.sync_static_from_tilemap(&tilemap, 32.0, solid_kind, &mut index);
        let down = |world: &PhysicsWorld| {
            world.cast_ray(Vec2::new(0.5, -5.0), Vec2::new(0.0, 1.0), 20.0, true)
        };
        assert!(down(&world).is_some(), "control: the column is solid");

        for row in &mut tilemap.tiles {
            row[0] = 0;
        }
        let before = world.query_refreshes;
        world.sync_static_from_tilemap(&tilemap, 32.0, solid_kind, &mut index);
        assert_eq!(index.len(), 6, "control: three cells were erased");
        assert_eq!(world.query_refreshes - before, 1);
        assert!(down(&world).is_none(), "the one rebuild saw every removal");
    }
}
