use std::collections::{HashMap, HashSet};

use crate::components::{Sprite, Transform};
use crate::ecs::{Entity, System, World};
use crate::renderer::uv::UvRect;

use super::animation::{AnimatedTileCell, TileAnimationSet};
use super::autotile::{compute_tile_mask, compute_tile_mask_typed, AutotileMode, TilemapAutotile};
use super::Tilemap;

// ─── System internals ─────────────────────────────────────────────────────────

/// Per-tilemap-entity view tracked by [`TilemapSystem`].
struct TilemapView {
    /// (row, col) → tile entity
    cells: HashMap<(usize, usize), Entity>,
    /// Last-seen tile grid (for diffing)
    cached_tiles: Vec<Vec<u32>>,
    /// Last-seen dimensions
    cached_dims: (usize, usize),
    /// Generation counter mirrored from [`Tilemap::generation`] after each rebuild.
    /// When this equals `Tilemap::generation` and dims are unchanged, the diff is skipped.
    cached_generation: u64,
    /// Placement fields the cells were built with; any change forces a full rebuild.
    layout: Layout,
    /// The `TilemapAutotile` the UVs were resolved with (`None` = absent).
    cached_autotile: Option<TilemapAutotile>,
    /// The `TileAnimationSet` the animation tags were built from (`None` = absent).
    cached_anims: Option<TileAnimationSet>,
}

/// "Unchanged" for the cached animation set: bitwise on its floats, so a NaN setting compares
/// equal to itself instead of forcing a rebuild every frame.
fn anims_same(a: Option<&TileAnimationSet>, b: Option<&TileAnimationSet>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.same_bits(b),
        _ => false,
    }
}

/// Every non-cell [`Tilemap`] field a tile entity's `Transform`/`Sprite`/`UvRect` depends on.
struct Layout {
    atlas: super::TilemapAtlas,
    tile_size: f32,
    origin: glam::Vec2,
    projection: super::TilemapProjection,
    z: f32,
}

impl Layout {
    fn of(tm: &Tilemap) -> Self {
        Self {
            atlas: tm.atlas.clone(),
            tile_size: tm.tile_size,
            origin: tm.origin,
            projection: tm.projection,
            z: tm.z,
        }
    }

    /// Allocation-free comparison against the live component.
    fn matches(&self, tm: &Tilemap) -> bool {
        // Bitwise float compare: a NaN field must not read as "changed" (and rebuild) every frame.
        self.atlas == tm.atlas
            && self.tile_size.to_bits() == tm.tile_size.to_bits()
            && self.origin.x.to_bits() == tm.origin.x.to_bits()
            && self.origin.y.to_bits() == tm.origin.y.to_bits()
            && self.projection == tm.projection
            && self.z.to_bits() == tm.z.to_bits()
    }
}

// ─── Systems ──────────────────────────────────────────────────────────────────

/// System that reads Tilemap components and manages tile entities.
///
/// - Spawns tile entities the first time a Tilemap entity is seen.
/// - Reacts to tile mutations each frame: despawns removed tiles, spawns new ones,
///   and updates UvRect in place for changed tiles.
/// - Despawns all tile entities when the Tilemap entity disappears.
/// - When a [`TilemapAutotile`] component is present, chooses display UVs based on
///   neighbor connectivity and propagates UV updates to the 8 surrounding cells when
///   any cell changes.
pub struct TilemapSystem {
    views: HashMap<Entity, TilemapView>,
    /// [`World::instance_id`] the cached `views` belong to. An App-level system outlives a scene
    /// reset, whose fresh `World` reuses entity ids from 0 — the old views' tile ids may then name
    /// the player, so they are forgotten (never despawned) when this changes.
    world_id: Option<u64>,
    /// Alive tilemap entities, refilled each frame. A scratch field rather than a local `collect`
    /// because this system runs every frame: on a map nobody is editing, this and
    /// [`scratch_alive`](Self::scratch_alive) were the **entire** cost of the frame — 2 allocations,
    /// invisible until `tests/per_frame_alloc.rs` measured the system against a populated world
    /// instead of an empty one.
    scratch_entities: Vec<Entity>,
    /// Membership set for the same list, so the "did a tilemap entity disappear" check stays O(1)
    /// without allocating a `HashSet` per frame. `clear()` keeps the table (the values are unit, so
    /// nothing is dropped) — unlike `HashMap<_, Vec<_>>::clear`, which frees every bucket.
    scratch_alive: HashSet<Entity>,
}

impl TilemapSystem {
    pub fn new() -> Self {
        Self {
            views: HashMap::new(),
            world_id: None,
            scratch_entities: Vec::new(),
            scratch_alive: HashSet::new(),
        }
    }
}

impl Default for TilemapSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl TilemapSystem {
    /// Schedule label for ordering via `add_system_labeled`.
    pub const LABEL: crate::ecs::schedule::SystemLabel = "engine::tilemap";
}

/// Spawns a single tile entity for cell `(row, col)` with the given UV.
///
/// If `anim_cell` is `Some`, the `AnimatedTileCell` marker is also attached so
/// `AnimatedTileSystem` can advance the animation each frame.
fn spawn_tile_entity(
    world: &mut World,
    tm: &Tilemap,
    row: usize,
    col: usize,
    uv: UvRect,
    anim_cell: Option<AnimatedTileCell>,
) -> Entity {
    // Position + depth come from the tilemap's projection (orthographic square or isometric
    // diamond), so this one call site handles both.
    let position = tm.cell_center_world(row, col);
    let tile_entity = world.spawn();
    world.add_component(
        tile_entity,
        Transform {
            position,
            scale: tm.cell_render_size(),
            rotation: 0.0,
            z: tm.cell_z(row, col),
        },
    );
    world.add_component(tile_entity, Sprite::textured(tm.atlas.texture.as_str()));
    world.add_component(tile_entity, uv);
    if let Some(cell) = anim_cell {
        world.add_component(tile_entity, cell);
    }
    tile_entity
}

/// Builds an [`AnimatedTileCell`] for `tile_value` if the tilemap entity has a
/// `TileAnimationSet` containing that value.  Returns `None` for non-animated values.
fn make_anim_cell(
    world: &World,
    map_entity: Entity,
    tile_value: u32,
    tm: &Tilemap,
    row: usize,
    col: usize,
) -> Option<AnimatedTileCell> {
    let anim_set = world.get::<TileAnimationSet>(map_entity)?;
    let anim = anim_set.get(tile_value)?;
    if anim.frames.is_empty() {
        return None;
    }
    let frame_uvs: Vec<UvRect> = anim.frames.iter().map(|&id| tm.atlas.uv_for(id)).collect();
    // Phase offset based on cell position so neighbouring cells don't sync-flash. The stagger
    // factor is configurable on the TileAnimationSet (0.0 = synchronized lockstep).
    let phase = super::animation::stagger_phase(
        row,
        col,
        anim.frame_time,
        anim.total_time(),
        anim_set.stagger,
    );
    Some(AnimatedTileCell::new(frame_uvs, anim.frame_time, phase))
}

impl System for TilemapSystem {
    // `clippy::map_entry` is suppressed here because the "first-time" branch
    // calls `world.spawn`/`world.add_component` (mutable World borrows) between
    // the `contains_key` check and the eventual `self.views.insert`.  The entry
    // API would require holding a mutable borrow on `self.views` across those
    // world mutations, which the borrow checker disallows.
    #[allow(clippy::map_entry)]
    fn run(&mut self, world: &mut World, _dt: f32) {
        // ── Step 0: a different World means every cached entity id is foreign ──
        if self.world_id != Some(world.instance_id()) {
            self.views.clear(); // drop, don't despawn: those ids belong to the old world
            self.world_id = Some(world.instance_id());
        }

        // ── Step 1: collect alive tilemap entities (avoids holding borrow) ──────
        // Refill the scratch buffer instead of collecting a fresh `Vec` — see the field's docs.
        self.scratch_entities.clear();
        self.scratch_entities
            .extend(world.query::<Tilemap>().map(|(e, _)| e));

        // ── Step 2: despawn views for disappeared tilemap entities ────────────
        // A HashSet for O(1) membership checks instead of O(M×N) Vec::contains.
        self.scratch_alive.clear();
        self.scratch_alive
            .extend(self.scratch_entities.iter().copied());
        // `removed` stays a local: it is empty on every frame nobody despawns a tilemap, and an
        // empty `collect` does not allocate. A frame that *does* remove one is not a steady-state
        // frame, so there is nothing here for the per-frame rule to bite on.
        let removed: Vec<Entity> = self
            .views
            .keys()
            .filter(|e| !self.scratch_alive.contains(e))
            .copied()
            .collect();
        for map_entity in removed {
            if let Some(view) = self.views.remove(&map_entity) {
                for (_, tile_e) in view.cells {
                    world.despawn(tile_e);
                }
            }
        }

        // ── Step 3: process each alive tilemap entity ──────────────────────────
        // `mem::take` hands the buffer out for the loop so the body can take `self.views` mutably,
        // then hands it back below with its capacity intact. `run` has no early return, so the
        // buffer is never dropped on the floor — **keep it that way**, or the next frame silently
        // reallocates.
        let entities = std::mem::take(&mut self.scratch_entities);
        for map_entity in entities.iter().copied() {
            // Check the CHEAP fields first and bail before cloning anything — an idle tilemap
            // must not copy its grid every frame (the single biggest per-frame allocation in the
            // engine on a large map). Everything compared here is allocation-free: the stamp, the
            // dims, the placement fields, and the (small) autotile/animation tables by value.
            let full_rebuild = {
                let Some(tm) = world.get::<Tilemap>(map_entity) else {
                    continue;
                };
                let autotile = world.get::<TilemapAutotile>(map_entity);
                let anims = world.get::<TileAnimationSet>(map_entity);
                match self.views.get(&map_entity) {
                    None => true,
                    Some(view) => {
                        let layout_same = view.layout.matches(tm)
                            && view.cached_autotile.as_ref() == autotile
                            && anims_same(view.cached_anims.as_ref(), anims);
                        if layout_same
                            && tm.generation == view.cached_generation
                            && tm.dims() == view.cached_dims
                        {
                            continue;
                        }
                        // Placement, projection, z, atlas, autotile rules or animation set
                        // moved: every cell's Transform/UV/animation tag may be stale, so
                        // rebuild rather than diff cell values (which may all be unchanged).
                        // A row whose length changed with dims unchanged (ragged map) would be
                        // missed by the cell diff, which walks only the new rows — rebuild.
                        !layout_same
                            || tm.dims() != view.cached_dims
                            || tm.tiles.len() != view.cached_tiles.len()
                            || tm
                                .tiles
                                .iter()
                                .zip(&view.cached_tiles)
                                .any(|(a, b)| a.len() != b.len())
                    }
                }
            };

            let (tm_clone, autotile) = {
                // The entity was alive when collected, but a script/coroutine could despawn it
                // mid-frame; skip instead of panicking (release builds abort on panic).
                let Some(tm) = world.get::<Tilemap>(map_entity) else {
                    continue;
                };
                let at = world.get::<TilemapAutotile>(map_entity).cloned();
                (tm.clone(), at)
            };

            // Whether autotiling is active (controls neighbor UV refresh on edits).
            let any_autotile = autotile.is_some();

            // Helper: resolve UV for a non-zero cell.
            let resolve_uv = |row: usize, col: usize, value: u32| -> UvRect {
                let Some(at) = &autotile else {
                    return tm_clone.atlas.uv_for(value - 1);
                };
                match &at.mode {
                    AutotileMode::Single { mask_to_tile } => {
                        let mask = compute_tile_mask(
                            &tm_clone.tiles,
                            row,
                            col,
                            at.neighborhood,
                            at.oob_filled,
                        );
                        let display_id = mask_to_tile.get(&mask).copied().unwrap_or(0);
                        tm_clone.atlas.uv_for(display_id)
                    }
                    AutotileMode::Multi { .. } => {
                        if let Some(rule) = at.rule_for(value) {
                            let mask = compute_tile_mask_typed(
                                &tm_clone.tiles,
                                row,
                                col,
                                at.neighborhood,
                                at.oob_filled,
                                value,
                            );
                            let display_id = rule.mask_to_tile.get(&mask).copied().unwrap_or(0);
                            tm_clone.atlas.uv_for(display_id)
                        } else {
                            // No rule for this terrain value: plain non-autotiled mapping.
                            tm_clone.atlas.uv_for(value - 1)
                        }
                    }
                }
            };

            if full_rebuild {
                // ── First sight, or something every cell depends on changed: full build ──
                if let Some(old) = self.views.remove(&map_entity) {
                    for (_, e) in old.cells {
                        world.despawn(e);
                    }
                }
                let mut cells: HashMap<(usize, usize), Entity> = HashMap::new();
                for (row_idx, row) in tm_clone.tiles.iter().enumerate() {
                    for (col_idx, &tile_value) in row.iter().enumerate() {
                        if tile_value == 0 {
                            continue;
                        }
                        let uv = resolve_uv(row_idx, col_idx, tile_value);
                        let anim_cell = make_anim_cell(
                            world, map_entity, tile_value, &tm_clone, row_idx, col_idx,
                        );
                        let tile_e =
                            spawn_tile_entity(world, &tm_clone, row_idx, col_idx, uv, anim_cell);
                        cells.insert((row_idx, col_idx), tile_e);
                    }
                }
                let cached_anims = world.get::<TileAnimationSet>(map_entity).cloned();
                self.views.insert(
                    map_entity,
                    TilemapView {
                        cells,
                        cached_dims: tm_clone.dims(),
                        cached_generation: tm_clone.generation,
                        layout: Layout::of(&tm_clone),
                        cached_autotile: autotile.clone(),
                        cached_anims,
                        cached_tiles: tm_clone.tiles,
                    },
                );
            } else {
                // ── Same layout and dims, new stamp: cell-level diff ───────────────
                let current_dims = tm_clone.dims();
                // Take the cached grid out instead of cloning it; it is replaced below.
                let cached =
                    std::mem::take(&mut self.views.get_mut(&map_entity).unwrap().cached_tiles);

                let mut changed_cells: Vec<(usize, usize, u32, u32)> = Vec::new(); // (row, col, old, new)
                for (r, row) in tm_clone.tiles.iter().enumerate() {
                    for (c, &new_val) in row.iter().enumerate() {
                        let old_val = cached.get(r).and_then(|rr| rr.get(c)).copied().unwrap_or(0);
                        if old_val != new_val {
                            changed_cells.push((r, c, old_val, new_val));
                        }
                    }
                }

                // Determine which cells need a UV refresh (changed + neighbors when autotile is active).
                // HashSet deduplicates neighbor cells that multiple changed tiles share.
                let mut uv_refresh: HashSet<(usize, usize)> = HashSet::new();

                for &(r, c, old_val, new_val) in &changed_cells {
                    let view = self.views.get_mut(&map_entity).unwrap();

                    if old_val != 0 && new_val == 0 {
                        // Non-zero → zero: despawn tile entity.
                        if let Some(tile_e) = view.cells.remove(&(r, c)) {
                            world.despawn(tile_e);
                        }
                    } else if old_val == 0 && new_val != 0 {
                        // Zero → non-zero: spawn new tile entity.
                        let uv = resolve_uv(r, c, new_val);
                        let anim_cell = make_anim_cell(world, map_entity, new_val, &tm_clone, r, c);
                        let tile_e = spawn_tile_entity(world, &tm_clone, r, c, uv, anim_cell);
                        view.cells.insert((r, c), tile_e);
                    } else if old_val != 0 && new_val != 0 {
                        // Non-zero → different non-zero: update UvRect in place and
                        // refresh the AnimatedTileCell tag (remove old, add new if animated).
                        let uv = resolve_uv(r, c, new_val);
                        if let Some(&tile_e) = view.cells.get(&(r, c)) {
                            if let Some(uv_comp) = world.get_mut::<UvRect>(tile_e) {
                                *uv_comp = uv;
                            }
                            // Refresh animation tag: remove stale tag first, then add if
                            // new value is animated (handles animated→static and vice-versa).
                            world.remove_component::<AnimatedTileCell>(tile_e);
                            if let Some(anim_cell) =
                                make_anim_cell(world, map_entity, new_val, &tm_clone, r, c)
                            {
                                world.add_component(tile_e, anim_cell);
                            }
                        } else {
                            // Safety spawn (shouldn't happen in normal flow).
                            let anim_cell =
                                make_anim_cell(world, map_entity, new_val, &tm_clone, r, c);
                            let tile_e = spawn_tile_entity(world, &tm_clone, r, c, uv, anim_cell);
                            view.cells.insert((r, c), tile_e);
                        }
                    }

                    // When autotile is active, neighbors also need UV refresh.
                    if any_autotile {
                        let (rows, cols) = current_dims;
                        for dr in -1i32..=1 {
                            for dc in -1i32..=1 {
                                if dr == 0 && dc == 0 {
                                    continue;
                                }
                                let nr = r as i32 + dr;
                                let nc = c as i32 + dc;
                                if nr >= 0 && nr < rows as i32 && nc >= 0 && nc < cols as i32 {
                                    uv_refresh.insert((nr as usize, nc as usize));
                                }
                            }
                        }
                    }
                }

                // Apply neighbor UV refreshes (only for non-zero cells that have entities).
                for (nr, nc) in uv_refresh {
                    let current_val = tm_clone
                        .tiles
                        .get(nr)
                        .and_then(|r| r.get(nc))
                        .copied()
                        .unwrap_or(0);
                    if current_val == 0 {
                        continue;
                    }
                    let uv = resolve_uv(nr, nc, current_val);
                    let view = self.views.get_mut(&map_entity).unwrap();
                    if let Some(&tile_e) = view.cells.get(&(nr, nc)) {
                        if let Some(uv_comp) = world.get_mut::<UvRect>(tile_e) {
                            *uv_comp = uv;
                        }
                    }
                }

                // Record the stamp even when no cell value changed (a bare `bump_generation`):
                // leaving it stale made every later frame miss the fast path and clone the grid.
                let view = self.views.get_mut(&map_entity).unwrap();
                view.cached_tiles = tm_clone.tiles;
                view.cached_dims = current_dims;
                view.cached_generation = tm_clone.generation;
            }
        }
        // Hand the scratch buffer back with its capacity, so step 1 refills it next frame instead
        // of allocating a new one.
        self.scratch_entities = entities;
    }
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ecs::World;
    use crate::tilemap::{Tilemap, TilemapAtlas};
    use glam::Vec2;

    fn make_atlas() -> TilemapAtlas {
        TilemapAtlas::new("tiles.png", 4, 4) // 16 tiles in a 4×4 grid
    }

    fn make_tilemap(tiles: Vec<Vec<u32>>) -> Tilemap {
        Tilemap::new(make_atlas(), tiles, 32.0, Vec2::ZERO)
    }

    fn run_tilemap_system(world: &mut World, sys: &mut TilemapSystem) {
        sys.run(world, 0.0);
    }

    fn tile_positions(world: &World) -> Vec<(i32, i32)> {
        let mut v: Vec<(i32, i32)> = world
            .query::<UvRect>()
            .filter_map(|(e, _)| world.get::<Transform>(e))
            .map(|t| (t.position.x as i32, t.position.y as i32))
            .collect();
        v.sort();
        v
    }

    /// Codex 1: a fresh `World` (scene reset) reuses entity ids from 0. The cached tile ids of
    /// the old world must be forgotten, never despawned in the new one — there they may be the
    /// player.
    #[test]
    fn world_swap_forgets_old_views_without_despawning() {
        let mut sys = TilemapSystem::new();
        let mut old = World::new();
        let m = old.spawn();
        old.add_component(m, make_tilemap(vec![vec![1, 2]]));
        run_tilemap_system(&mut old, &mut sys);

        // New world: same map entity id, different origin; the old tile ids are now the player's.
        let mut new = World::new();
        let m2 = new.spawn();
        assert_eq!(m2, m);
        let player = new.spawn();
        new.add_component(player, Transform::default());
        let mut tm = make_tilemap(vec![vec![1, 2]]);
        tm.origin = Vec2::new(500.0, 0.0);
        new.add_component(m2, tm);
        run_tilemap_system(&mut new, &mut sys);
        assert!(new.get::<Transform>(player).is_some(), "player despawned");
        assert_eq!(new.query::<UvRect>().count(), 2, "new map has its tiles");

        // Identical layout and cells in the next world: still gets its sprites.
        let mut third = World::new();
        let m3 = third.spawn();
        third.add_component(m3, make_tilemap(vec![vec![1, 2]]));
        run_tilemap_system(&mut third, &mut sys);
        assert_eq!(
            third.query::<UvRect>().count(),
            2,
            "identical map has its tiles"
        );
    }

    /// Codex 2: a ragged row shrinking with dims unchanged must drop the cell it lost.
    #[test]
    fn shrunk_row_with_same_dims_removes_its_tail() {
        let mut world = World::new();
        let mut sys = TilemapSystem::new();
        let m = world.spawn();
        world.add_component(m, make_tilemap(vec![vec![1, 1], vec![1, 1]]));
        run_tilemap_system(&mut world, &mut sys);
        {
            let tm = world.get_mut::<Tilemap>(m).unwrap();
            tm.tiles = vec![vec![1], vec![1, 1]];
            tm.bump_generation();
        }
        run_tilemap_system(&mut world, &mut sys);
        assert_eq!(world.query::<UvRect>().count(), 3, "ghost sprite at (0,1)");
    }

    /// Codex 3: a NaN animation setting must rebuild once, then take the fast path.
    #[test]
    fn nan_animation_settings_do_not_rebuild_every_frame() {
        use crate::tilemap::TileAnimation;
        let mut world = World::new();
        let mut sys = TilemapSystem::new();
        let m = world.spawn();
        world.add_component(m, make_tilemap(vec![vec![1, 1]]));
        let mut set = TileAnimationSet::new().with_stagger(f32::NAN);
        set.insert(1, TileAnimation::new(vec![0, 1], f32::NAN));
        world.add_component(m, set);
        run_tilemap_system(&mut world, &mut sys);
        let first: Vec<Entity> = sys.views[&m].cells.values().copied().collect();
        run_tilemap_system(&mut world, &mut sys);
        let second: Vec<Entity> = sys.views[&m].cells.values().copied().collect();
        assert_eq!(
            first, second,
            "rebuilt (new tile entities) on an idle frame"
        );
    }

    /// Group 6 fix-now: moving `origin` (no cell change) + `bump_generation` must move the tiles,
    /// and the stamp must be recorded so later frames take the fast path again.
    #[test]
    fn origin_change_with_bump_generation_moves_tiles() {
        let mut world = World::new();
        let mut sys = TilemapSystem::new();
        let map_e = world.spawn();
        world.add_component(map_e, make_tilemap(vec![vec![1, 2]]));
        run_tilemap_system(&mut world, &mut sys);
        assert_eq!(tile_positions(&world), vec![(16, 16), (48, 16)]);

        {
            let tm = world.get_mut::<Tilemap>(map_e).unwrap();
            tm.origin = Vec2::new(100.0, 0.0);
            tm.tile_size = 10.0;
            tm.z = 3.0;
            tm.bump_generation();
        }
        run_tilemap_system(&mut world, &mut sys);
        assert_eq!(tile_positions(&world), vec![(105, 5), (115, 5)]);
        assert!(world
            .query::<UvRect>()
            .all(|(e, _)| world.get::<Transform>(e).unwrap().z == 3.0));
        let tm_gen = world.get::<Tilemap>(map_e).unwrap().generation;
        assert_eq!(
            sys.views[&map_e].cached_generation, tm_gen,
            "stamp recorded"
        );
    }

    /// A bare `bump_generation` with nothing changed must still record the stamp (no perpetual
    /// slow path cloning the grid every frame).
    #[test]
    fn bare_bump_generation_records_the_stamp() {
        let mut world = World::new();
        let mut sys = TilemapSystem::new();
        let map_e = world.spawn();
        world.add_component(map_e, make_tilemap(vec![vec![1, 2]]));
        run_tilemap_system(&mut world, &mut sys);
        world.get_mut::<Tilemap>(map_e).unwrap().bump_generation();
        run_tilemap_system(&mut world, &mut sys);
        let tm_gen = world.get::<Tilemap>(map_e).unwrap().generation;
        assert_eq!(sys.views[&map_e].cached_generation, tm_gen);
        assert_eq!(world.query::<UvRect>().count(), 2);
    }

    /// Replacing the component with a same-size new `Tilemap` must show the new level.
    #[test]
    fn replaced_same_size_tilemap_is_rebuilt() {
        let mut world = World::new();
        let mut sys = TilemapSystem::new();
        let map_e = world.spawn();
        world.add_component(map_e, make_tilemap(vec![vec![1, 0], vec![0, 0]]));
        run_tilemap_system(&mut world, &mut sys);
        assert_eq!(world.query::<UvRect>().count(), 1);
        world.add_component(map_e, make_tilemap(vec![vec![1, 1], vec![1, 0]]));
        run_tilemap_system(&mut world, &mut sys);
        assert_eq!(world.query::<UvRect>().count(), 3, "new level on screen");
    }

    /// Adding/changing `TilemapAutotile` or `TileAnimationSet` alone must refresh the cells.
    #[test]
    fn autotile_and_animation_set_changes_are_picked_up() {
        use crate::tilemap::{TileAnimation, TilemapAutotile};
        let mut world = World::new();
        let mut sys = TilemapSystem::new();
        let map_e = world.spawn();
        world.add_component(map_e, make_tilemap(vec![vec![1, 1]]));
        run_tilemap_system(&mut world, &mut sys);
        let uvs = |w: &World| {
            let mut v: Vec<String> = w.query::<UvRect>().map(|(_, u)| format!("{u:?}")).collect();
            v.sort();
            v
        };
        let before = uvs(&world);

        world.add_component(map_e, TilemapAutotile::edge_16(0));
        run_tilemap_system(&mut world, &mut sys);
        assert_ne!(uvs(&world), before, "autotile attach re-resolves UVs");

        assert_eq!(world.query::<AnimatedTileCell>().count(), 0);
        let mut set = TileAnimationSet::new();
        set.insert(1, TileAnimation::new(vec![0, 1], 0.5));
        world.add_component(map_e, set);
        run_tilemap_system(&mut world, &mut sys);
        assert_eq!(
            world.query::<AnimatedTileCell>().count(),
            2,
            "animation tags attached"
        );
    }

    #[test]
    fn tilemap_system_spawns_one_entity_per_non_zero_cell() {
        let mut world = World::new();
        let mut sys = TilemapSystem::new();

        // 2×2 map: 3 non-zero cells
        let map_e = world.spawn();
        world.add_component(map_e, make_tilemap(vec![vec![1, 0], vec![2, 3]]));
        run_tilemap_system(&mut world, &mut sys);

        let count = world.query::<UvRect>().count();
        assert_eq!(
            count, 3,
            "should spawn 3 tile entities for 3 non-zero cells"
        );
    }

    #[test]
    fn tilemap_system_reactive_despawn_on_zero() {
        let mut world = World::new();
        let mut sys = TilemapSystem::new();

        let map_e = world.spawn();
        world.add_component(map_e, make_tilemap(vec![vec![1, 2], vec![3, 4]]));
        run_tilemap_system(&mut world, &mut sys);
        assert_eq!(world.query::<UvRect>().count(), 4, "initial: 4 tiles");

        // Erase cell (0,0)
        world.get_mut::<Tilemap>(map_e).unwrap().set_tile(0, 0, 0);
        run_tilemap_system(&mut world, &mut sys);
        assert_eq!(world.query::<UvRect>().count(), 3, "after erase: 3 tiles");
    }

    #[test]
    fn tilemap_system_reactive_spawn_on_fill() {
        let mut world = World::new();
        let mut sys = TilemapSystem::new();

        let map_e = world.spawn();
        world.add_component(map_e, make_tilemap(vec![vec![1, 0], vec![0, 0]]));
        run_tilemap_system(&mut world, &mut sys);
        assert_eq!(world.query::<UvRect>().count(), 1, "initial: 1 tile");

        // Fill cell (1,1)
        world.get_mut::<Tilemap>(map_e).unwrap().set_tile(1, 1, 2);
        run_tilemap_system(&mut world, &mut sys);
        assert_eq!(world.query::<UvRect>().count(), 2, "after fill: 2 tiles");
    }

    /// TilemapSystem must not re-process a map that has not been mutated.
    /// After initial spawn, run the system once more with no mutation and verify
    /// the tile entity count stays identical (no duplicate spawns or despawns).
    #[test]
    fn tilemap_system_no_work_when_generation_unchanged() {
        let mut world = World::new();
        let mut sys = TilemapSystem::new();

        let map_e = world.spawn();
        world.add_component(map_e, make_tilemap(vec![vec![1, 2], vec![3, 4]]));
        sys.run(&mut world, 0.0); // initial build: 4 tiles
        assert_eq!(world.query::<UvRect>().count(), 4);

        // Run again without any mutation — generation is unchanged.
        sys.run(&mut world, 0.0);
        assert_eq!(
            world.query::<UvRect>().count(),
            4,
            "re-running with no mutation must not change the tile entity count"
        );
    }
}
