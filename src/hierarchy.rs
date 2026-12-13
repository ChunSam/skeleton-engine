use glam::{EulerRot, Mat4, Quat, Vec2, Vec3};

use crate::components::Transform;
use crate::ecs::{Entity, System, World};

/// Component pointing to the parent entity.
///
/// Each frame, `HierarchySystem` computes a `GlobalTransform` for entities
/// that have this component by composing the parent's world transform.
#[derive(Debug, Clone, Copy)]
pub struct Parent(pub Entity);

/// Component holding the list of child entities.
///
/// Managed automatically alongside `Parent` via the `attach()` helper.
#[derive(Debug, Clone)]
pub struct Children(pub Vec<Entity>);

/// World-space transform after hierarchy propagation.
///
/// Computed and overwritten every frame by `HierarchySystem`.
/// The renderer prefers this component over `Transform`.
/// Root entities (without a `Parent`) are also populated with a copy of their `Transform`.
#[derive(Debug, Clone, Copy)]
pub struct GlobalTransform {
    pub position: Vec2,
    pub scale: Vec2,
    pub rotation: f32,
    pub z: f32,
}

impl GlobalTransform {
    pub fn from_transform(t: &Transform) -> Self {
        Self {
            position: t.position,
            scale: t.scale,
            rotation: t.rotation,
            z: t.z,
        }
    }

    pub fn to_matrix(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(
            Vec3::new(self.scale.x, self.scale.y, 1.0),
            Quat::from_rotation_z(self.rotation),
            Vec3::new(self.position.x, self.position.y, 0.0),
        )
    }
}

/// Attaches `child` to `parent`.
///
/// Manages the `Parent` component and the `Children` list simultaneously. A child that already has
/// another parent is removed from that parent's `Children` first. An edge that would close a cycle
/// is refused with a warning.
pub fn attach(world: &mut World, child: Entity, parent: Entity) {
    if child == parent {
        log::warn!("hierarchy::attach: cannot attach an entity to itself ({child:?}); ignoring");
        return;
    }
    // A longer loop is as fatal as a self-loop: with A under B, attaching B under A made every
    // later `descendants` walk and `despawn_recursive` run forever. `reparent` already refused
    // this; `attach` — which scene loading calls with whatever `parent` tags the file holds — did
    // not.
    if is_ancestor(world, child, parent) {
        log::warn!(
            "hierarchy::attach: {parent:?} is a descendant of {child:?}; attaching would create a \
             cycle — ignoring"
        );
        return;
    }
    // Moving from another parent: drop the child from that parent's list first, or it stays in
    // both and a recursive delete of the old parent takes the moved child with it.
    if let Some(old) = world.get::<Parent>(child).map(|p| p.0) {
        if old != parent {
            detach(world, child);
        }
    }
    world.add_component(child, Parent(parent));
    let mut children = world
        .get::<Children>(parent)
        .map(|c| c.0.clone())
        .unwrap_or_default();
    if !children.contains(&child) {
        children.push(child);
    }
    world.add_component(parent, Children(children));
}

/// Detaches `child` from its parent.
///
/// Removes the `Parent` component and also removes the child from the parent's `Children` list.
pub fn detach(world: &mut World, child: Entity) {
    let parent = match world.get::<Parent>(child).copied() {
        Some(p) => p.0,
        None => return,
    };
    world.remove_component::<Parent>(child);

    let children: Vec<Entity> = world
        .get::<Children>(parent)
        .map(|c| c.0.iter().copied().filter(|&e| e != child).collect())
        .unwrap_or_default();
    world.add_component(parent, Children(children));
}

/// Every descendant of `root`, **parents before children**; `root` itself is not included.
///
/// Breadth-first over the `Children` lists, so the result can be replayed in order: each entity's
/// parent appears before it. Entities whose `Children` entry holds a dead handle are skipped, so a
/// graph left inconsistent by a raw `World::despawn` does not produce phantom entries.
///
/// A cycle would make this loop forever if the graph could hold one; [`reparent`] is the only
/// public way to move an entity and it refuses cycles, and so does [`attach`].
pub fn descendants(world: &World, root: Entity) -> Vec<Entity> {
    let mut out = Vec::new();
    let mut frontier = vec![root];
    while let Some(e) = frontier.pop() {
        let Some(children) = world.get::<Children>(e) else {
            continue;
        };
        for &c in &children.0 {
            if world.is_alive(c) {
                out.push(c);
                frontier.push(c);
            }
        }
    }
    out
}

/// Despawns `root` **and its whole subtree**, leaving no entity pointing at a dead parent.
///
/// `World::despawn` is storage-level: it does not touch `Parent` / `Children`, so despawning a
/// parent on its own leaves every child holding a `Parent(<dead>)`. `HierarchySystem` survives
/// that — an unresolvable parent sorts as a root — but the composition arm then falls back to
/// `GlobalTransform::from_transform(local)`, so a child at local `(16, 0)` under a parent at
/// `(500, 300)` stops drawing at `(516, 300)` and starts drawing at `(16, 0)`. Deleting a subtree
/// is the operation that avoids that, and this is the only function in the engine that performs
/// it.
///
/// `root` is detached from its own parent first, so the surviving parent's `Children` list does
/// not keep a dead handle either.
///
/// Storage-level, like `World::despawn`: nothing the subtree owns in `PhysicsWorld` is released.
/// Call [`crate::physics::release_physics`] on each entity first — the editor's delete does,
/// through `App::editor_despawn_subtree`.
pub fn despawn_recursive(world: &mut World, root: Entity) {
    if !world.is_alive(root) {
        return;
    }
    let subtree = descendants(world, root);
    detach(world, root);
    for e in subtree {
        world.despawn(e);
    }
    world.despawn(root);
}

/// The local position that puts `child` at `world_pos`, given whatever parent it has now.
///
/// The inverse of what this module's `compose` multiplies by, so a rotated and scaled parent is
/// exact. With no parent — or a parent the hierarchy has not composed yet — the local position *is*
/// the world one.
pub fn world_to_local_position(world: &World, child: Entity, world_pos: Vec2) -> Vec2 {
    let Some(parent) = world.get::<Parent>(child).map(|p| p.0) else {
        return world_pos;
    };
    let Some(pg) = world.get::<GlobalTransform>(parent) else {
        return world_pos;
    };
    let Some(inv) = invertible(pg) else {
        // A zero-scale parent maps every local position to one point, so no local position puts
        // the child at `world_pos`; inverting it would store NaN. Fall back as for "no parent".
        return world_pos;
    };
    let v = inv * glam::Vec4::new(world_pos.x, world_pos.y, 0.0, 1.0);
    Vec2::new(v.x, v.y)
}

/// The inverse of a composed transform's matrix, or `None` when it has none (a zero or non-finite
/// scale) or the inverse is not finite.
fn invertible(g: &GlobalTransform) -> Option<Mat4> {
    let m = g.to_matrix();
    let det = m.determinant();
    if det == 0.0 || !det.is_finite() {
        return None;
    }
    let inv = m.inverse();
    inv.is_finite().then_some(inv)
}

/// [`reparent`], but the child stays where it is **on screen**: its local `Transform.position` is
/// re-derived so the new parent composes back to the world position it had.
///
/// `reparent` keeps the local position, so a root at `(500, 316)` dropped onto a parent at
/// `(500, 300)` jumps to `(1000, 616)`. That is right for code that means an offset and wrong for a
/// drag someone just performed, which is why the editor's Scene tree calls this one (v0.156.25).
///
/// Returns what `reparent` returns; a refused move changes nothing at all. A new parent whose
/// composed transform is singular (zero scale) is refused too. The world position is
/// read from `GlobalTransform` when the hierarchy has composed one, else from `Transform` — so a
/// child whose parent moved since the last `HierarchySystem` pass is preserved at where it was
/// last **drawn**, which is what the person dragging it sees.
pub fn reparent_keeping_world_position(
    world: &mut World,
    child: Entity,
    new_parent: Option<Entity>,
) -> bool {
    // A parent whose transform cannot be inverted (zero scale) has no local position that keeps
    // the child where it is; refuse rather than move it and store NaN or a jump.
    if let Some(p) = new_parent {
        if world
            .get::<GlobalTransform>(p)
            .is_some_and(|g| invertible(g).is_none())
        {
            log::warn!(
                "hierarchy::reparent_keeping_world_position: {p:?} has a singular transform; \
                 ignoring"
            );
            return false;
        }
    }
    let before = world
        .get::<GlobalTransform>(child)
        .map(|g| g.position)
        .or_else(|| world.get::<Transform>(child).map(|t| t.position));
    if !reparent(world, child, new_parent) {
        return false;
    }
    if let Some(before) = before {
        let local = world_to_local_position(world, child, before);
        if let Some(t) = world.get_mut::<Transform>(child) {
            t.position = local;
        }
    }
    true
}

/// Re-parents `child` under `new_parent` (or detaches it to a root when `new_parent` is `None`),
/// maintaining both the `Parent` and `Children` lists and **preventing cycles**.
///
/// Unlike the low-level [`attach`] (which refuses cycles but reports nothing), this is safe to
/// drive from arbitrary UI — e.g. the editor's drag-to-reparent — because it returns `false` and
/// makes no change instead of corrupting the graph when the move would:
/// - create a cycle (`new_parent == child`, or `new_parent` is a descendant of `child`), or
/// - change nothing (`new_parent` is already the current parent, or `None` is passed for a root).
///
/// Otherwise the child is detached from its old parent, attached to the new one (or left detached
/// for `None`), and `true` is returned. The child keeps its **local** `Transform`, so its world
/// position shifts to be relative to the new parent — matching [`attach`]. Use
/// [`reparent_keeping_world_position`] when the child should stay where it is on screen.
pub fn reparent(world: &mut World, child: Entity, new_parent: Option<Entity>) -> bool {
    let current = world.get::<Parent>(child).map(|p| p.0);
    match new_parent {
        Some(p) => {
            if p == child || current == Some(p) {
                return false;
            }
            if is_ancestor(world, child, p) {
                log::warn!(
                    "hierarchy::reparent: {p:?} is a descendant of {child:?}; reparenting would \
                     create a cycle — ignoring"
                );
                return false;
            }
            detach(world, child);
            attach(world, child, p);
            true
        }
        None => {
            if current.is_none() {
                return false;
            }
            detach(world, child);
            true
        }
    }
}

/// Returns `true` if `maybe_ancestor` lies on the `Parent` chain above `entity`
/// (i.e. `entity` is in the subtree rooted at `maybe_ancestor`). Self is not an ancestor.
///
/// Walks up at most once per entity (a `visited` set guards against a pre-existing cycle).
fn is_ancestor(world: &World, maybe_ancestor: Entity, entity: Entity) -> bool {
    let mut visited = std::collections::HashSet::new();
    let mut cur = world.get::<Parent>(entity).map(|p| p.0);
    while let Some(p) = cur {
        if p == maybe_ancestor {
            return true;
        }
        if !visited.insert(p) {
            break; // already-cyclic graph — stop rather than loop forever
        }
        cur = world.get::<Parent>(p).map(|x| x.0);
    }
    false
}

/// Topologically sorts the entity list so roots come before their children.
///
/// Uses BFS from root entities (those with no `Parent` in the provided slice) down to
/// their children. Entities whose parent is not in `entities` are treated as roots.
///
/// This is a pure hierarchy utility: it only inspects the `Parent` component and does not
/// depend on any serialization logic.
pub fn topological_sort_entities(entities: &[Entity], world: &World) -> Vec<Entity> {
    use std::collections::{HashMap, HashSet, VecDeque};

    // Parent → children adjacency map
    let mut children_map: HashMap<Entity, Vec<Entity>> = HashMap::new();
    let entity_set: HashSet<Entity> = entities.iter().copied().collect();
    let mut roots: Vec<Entity> = Vec::new();

    for &e in entities {
        match world.get::<Parent>(e) {
            Some(p) if entity_set.contains(&p.0) => {
                children_map.entry(p.0).or_default().push(e);
            }
            _ => roots.push(e),
        }
    }

    // BFS: collect from roots down to children
    let mut result = Vec::with_capacity(entities.len());
    let mut queue: VecDeque<Entity> = roots.into_iter().collect();
    while let Some(e) = queue.pop_front() {
        result.push(e);
        if let Some(kids) = children_map.get(&e) {
            for &kid in kids {
                queue.push_back(kid);
            }
        }
    }
    result
}

/// System that propagates `GlobalTransform` through the `Transform` hierarchy.
///
/// `App::new()` registers this system automatically as a permanent built-in — it
/// survives scene transitions and runs **last** among unconstrained systems every
/// frame, ensuring `GlobalTransform` values are always current before rendering.
///
/// # Ordering
///
/// By default `HierarchySystem` has the highest insertion index of any system in the
/// app, so Kahn's topological sort (lowest-index tie-breaker) places it after all
/// unconstrained user systems.  A system that reads `GlobalTransform` values produced
/// this frame should declare:
///
/// ```rust,no_run
/// # use engine::{scene::{Scene, SystemRegistrar}, ecs::{System, World}, SystemConfig, HierarchySystem};
/// # struct ReadGtSystem;
/// # impl System for ReadGtSystem { fn run(&mut self, _: &mut World, _: f32) {} }
/// # struct MyScene;
/// # impl Scene for MyScene {
/// fn on_enter(&mut self, _world: &mut World, systems: &mut SystemRegistrar) {
///     systems.add_labeled(
///         ReadGtSystem,
///         SystemConfig::new().after(HierarchySystem::LABEL),
///     );
/// }
/// # fn on_exit(&mut self, _: &mut World) {}
/// # }
/// ```
///
/// # Depth
/// Uses topological sort (root → children order) for a single-pass propagation, supporting
/// **arbitrary-depth** hierarchies (e.g. deep bone chains like hip→torso→upper_arm→forearm→hand).
#[derive(Default)]
pub struct HierarchySystem {
    /// Scratch buffers reused every frame (`clear()` + refill), per the engine's per-frame
    /// allocation rule. This system is the one built-in every game is forced to pay for — it
    /// runs unconditionally, on every entity with a `Transform`, whether or not the game uses
    /// hierarchies at all — and it previously allocated six containers per frame: the entity
    /// list, plus the sort's children map, entity set, roots, queue and result.
    all: Vec<Entity>,
    ordered: Vec<Entity>,
    scratch: TopoScratch,
}

/// Reusable working set for the topological sort.
#[derive(Default)]
struct TopoScratch {
    children_map: std::collections::HashMap<Entity, Vec<Entity>>,
    entity_set: std::collections::HashSet<Entity>,
    roots: Vec<Entity>,
    queue: std::collections::VecDeque<Entity>,
}

impl TopoScratch {
    /// Allocation-free twin of [`topological_sort_entities`], writing into `out`.
    ///
    /// `children_map`'s per-parent `Vec`s are cleared rather than dropped, so a stable hierarchy
    /// reaches a steady state where no frame allocates at all.
    fn sort_into(&mut self, entities: &[Entity], world: &World, out: &mut Vec<Entity>) {
        for kids in self.children_map.values_mut() {
            kids.clear();
        }
        self.entity_set.clear();
        self.roots.clear();
        self.queue.clear();
        out.clear();

        self.entity_set.extend(entities.iter().copied());
        let mut parents = 0;
        for &e in entities {
            match world.get::<Parent>(e) {
                Some(p) if self.entity_set.contains(&p.0) => {
                    let kids = self.children_map.entry(p.0).or_default();
                    parents += usize::from(kids.is_empty());
                    kids.push(e);
                }
                _ => self.roots.push(e),
            }
        }

        // A key still empty belongs to a parent with no children this frame (usually a
        // despawned one). Kept, spawn/despawn churn grows the map without bound.
        // A stable hierarchy has none, and skips the walk.
        if self.children_map.len() != parents {
            self.children_map.retain(|_, kids| !kids.is_empty());
        }

        self.queue.extend(self.roots.iter().copied());
        while let Some(e) = self.queue.pop_front() {
            out.push(e);
            if let Some(kids) = self.children_map.get(&e) {
                self.queue.extend(kids.iter().copied());
            }
        }
    }
}

impl HierarchySystem {
    /// Schedule label for `HierarchySystem`.
    ///
    /// Use this label to declare ordering relative to hierarchy propagation:
    /// - **`.after(HierarchySystem::LABEL)`** — system runs after propagation and sees
    ///   the current frame's `GlobalTransform` values (typical for render helpers or
    ///   systems that composite world-space positions).
    /// - **`.before(HierarchySystem::LABEL)`** — system runs before propagation; mutated
    ///   `Transform` values will be picked up by `HierarchySystem` in the same frame.
    pub const LABEL: crate::ecs::schedule::SystemLabel = "engine::hierarchy";
}

impl System for HierarchySystem {
    fn run(&mut self, world: &mut World, _dt: f32) {
        // Topological sort of all entities with a Transform (root → children order).
        // Parents are always processed before children, so arbitrary depth propagates in a single pass.
        self.all.clear();
        self.all.extend(world.query::<Transform>().map(|(e, _)| e));
        // `mem::take` the output so the loop below can borrow `world` mutably while the buffer
        // stays owned; it is put back at the end, so the allocation is reused next frame.
        let mut ordered = std::mem::take(&mut self.ordered);
        self.scratch.sort_into(&self.all, world, &mut ordered);

        for &entity in &ordered {
            let gt = match world.get::<Parent>(entity).map(|p| p.0) {
                // Has a parent: compose with the parent's GlobalTransform (already computed).
                Some(parent) => {
                    match (
                        world.get::<GlobalTransform>(parent).copied(),
                        world.get::<Transform>(entity),
                    ) {
                        (Some(pgt), Some(lt)) => compose(&pgt, lt),
                        // If the parent lacks Transform/GlobalTransform, fall back to local.
                        _ => match world.get::<Transform>(entity) {
                            Some(lt) => GlobalTransform::from_transform(lt),
                            None => continue,
                        },
                    }
                }
                // Root: copy local Transform
                None => match world.get::<Transform>(entity) {
                    Some(lt) => GlobalTransform::from_transform(lt),
                    None => continue,
                },
            };
            // Overwrite in place when the component already exists. `add_component` on an
            // existing component does `column[row] = Box::new(value)` — a fresh heap allocation
            // per entity per frame, with the old box dropped — and this loop runs over EVERY
            // entity with a `Transform`, in the one built-in every game is forced to register.
            // Measured at 407 allocations / 49,012 bytes per frame for 200 entities before this
            // (`tests/per_frame_alloc.rs`); v0.150.0 converted this system's scratch buffers but
            // left the write.
            //
            // `get_mut_tracked` rather than `get_mut`: it still records the change, so
            // `query_changed::<GlobalTransform>()` keeps returning what it always did. That
            // record is not free — see the test for what it still costs and why removing it is a
            // separate decision, not a perf cleanup.
            match world.get_mut_tracked::<GlobalTransform>(entity) {
                Some(slot) => *slot = gt,
                None => world.add_component(entity, gt),
            }
        }
        self.ordered = ordered;
    }
}

/// Composes a parent world transform with a child local transform.
fn compose(parent: &GlobalTransform, local: &Transform) -> GlobalTransform {
    let world_mat = parent.to_matrix() * local.to_matrix();
    let (scale, rot_quat, translation) = world_mat.to_scale_rotation_translation();
    GlobalTransform {
        position: Vec2::new(translation.x, translation.y),
        scale: Vec2::new(scale.x, scale.y),
        rotation: rot_quat.to_euler(EulerRot::ZYX).0,
        z: parent.z + local.z,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ecs::World;

    /// A two-entity loop is refused. Asserted on the components alone — walking `descendants`
    /// on a cyclic graph would hang the test instead of failing it.
    #[test]
    fn attach_refuses_a_multi_entity_cycle() {
        let mut world = World::new();
        let a = world.spawn();
        let b = world.spawn();
        let c = world.spawn();
        attach(&mut world, a, b); // a under b
        attach(&mut world, b, c); // b under c
        attach(&mut world, c, a); // would close c → a → b → c

        assert!(
            world.get::<Parent>(c).is_none(),
            "the cycle-closing edge must be refused"
        );
        let a_children = world.get::<Children>(a).map(|ch| ch.0.clone());
        assert!(
            a_children.is_none_or(|ch| !ch.contains(&c)),
            "nor may it be half-applied on the parent's side"
        );
        assert_eq!(world.get::<Parent>(a).map(|p| p.0), Some(b));
        assert_eq!(world.get::<Parent>(b).map(|p| p.0), Some(c));
    }

    #[test]
    fn attaching_to_a_new_parent_leaves_the_old_parents_children() {
        let mut world = World::new();
        let a = world.spawn();
        let b = world.spawn();
        let c = world.spawn();
        attach(&mut world, c, a);
        attach(&mut world, c, b);

        let a_children = world.get::<Children>(a).map(|ch| ch.0.clone());
        assert!(
            a_children.is_none_or(|ch| !ch.contains(&c)),
            "the old parent must not keep the moved child"
        );
        despawn_recursive(&mut world, a);
        assert!(
            world.is_alive(c),
            "deleting the old parent must not take the moved child"
        );
        assert_eq!(
            world.get::<Children>(b).map(|ch| ch.0.clone()),
            Some(vec![c])
        );
    }

    #[test]
    fn a_zero_scale_parent_is_refused_and_never_stores_nan() {
        let mut world = World::new();
        let parent = world.spawn();
        world.add_component(
            parent,
            GlobalTransform {
                position: Vec2::new(100.0, 0.0),
                scale: Vec2::ZERO,
                rotation: 0.0,
                z: 0.0,
            },
        );
        let child = world.spawn();
        world.add_component(child, Transform::new(Vec2::new(30.0, 40.0), Vec2::ONE, 0.0));

        let moved = reparent_keeping_world_position(&mut world, child, Some(parent));
        // The raw conversion too, for a child `attach` put under the singular parent anyway.
        let other = world.spawn();
        attach(&mut world, other, parent);
        let local = world_to_local_position(&world, other, Vec2::new(5.0, 5.0));

        assert!(!moved, "a singular parent must be refused");
        assert!(
            world.get::<Parent>(child).is_none(),
            "a refused move changes nothing"
        );
        assert_eq!(
            world.get::<Transform>(child).unwrap().position,
            Vec2::new(30.0, 40.0)
        );
        assert!(local.is_finite());
    }

    fn pos(world: &World, e: Entity) -> Vec2 {
        world.get::<GlobalTransform>(e).unwrap().position
    }

    #[test]
    fn propagates_arbitrary_depth_chain() {
        // hip→torso→upper_arm→forearm→hand : depth 5 (impossible with the old 2-pass approach)
        let mut world = World::new();
        let names = ["hip", "torso", "upper_arm", "forearm", "hand"];
        let mut prev: Option<Entity> = None;
        let mut bones = Vec::new();
        for _ in names {
            let e = world.spawn();
            // Each bone is offset +10 to the right of its parent, no rotation or scale
            world.add_component(
                e,
                Transform {
                    position: Vec2::new(10.0, 0.0),
                    scale: Vec2::ONE,
                    rotation: 0.0,
                    z: 0.0,
                },
            );
            if let Some(p) = prev {
                attach(&mut world, e, p);
            }
            prev = Some(e);
            bones.push(e);
        }

        HierarchySystem::default().run(&mut world, 0.0);

        // Cumulative position: bone i is at (i+1)*10
        for (i, &e) in bones.iter().enumerate() {
            assert!(
                (pos(&world, e).x - (i as f32 + 1.0) * 10.0).abs() < 1e-3,
                "bone {i} expected x={}, got {}",
                (i as f32 + 1.0) * 10.0,
                pos(&world, e).x
            );
        }
    }

    #[test]
    fn root_without_parent_copies_local() {
        let mut world = World::new();
        let e = world.spawn();
        world.add_component(
            e,
            Transform {
                position: Vec2::new(5.0, 7.0),
                scale: Vec2::ONE,
                rotation: 0.0,
                z: 2.0,
            },
        );
        HierarchySystem::default().run(&mut world, 0.0);
        let gt = world.get::<GlobalTransform>(e).unwrap();
        assert_eq!(gt.position, Vec2::new(5.0, 7.0));
        assert_eq!(gt.z, 2.0);
    }

    /// Helpers for the reparent tests: spawn a bare entity (Transform only) and read a parent's
    /// `Children` list (empty when absent).
    fn spawn_t(world: &mut World) -> Entity {
        let e = world.spawn();
        world.add_component(e, Transform::default());
        e
    }
    fn children_of(world: &World, e: Entity) -> Vec<Entity> {
        world
            .get::<Children>(e)
            .map(|c| c.0.clone())
            .unwrap_or_default()
    }

    #[test]
    fn reparent_moves_child_between_parents() {
        let mut world = World::new();
        let (r1, r2, c) = (
            spawn_t(&mut world),
            spawn_t(&mut world),
            spawn_t(&mut world),
        );
        attach(&mut world, c, r1);

        assert!(
            reparent(&mut world, c, Some(r2)),
            "a valid move returns true"
        );
        assert_eq!(
            world.get::<Parent>(c).map(|p| p.0),
            Some(r2),
            "Parent updated"
        );
        assert!(
            children_of(&world, r1).is_empty(),
            "old parent's Children pruned"
        );
        assert_eq!(
            children_of(&world, r2),
            vec![c],
            "new parent's Children gains the child"
        );
    }

    #[test]
    fn reparent_to_none_detaches_to_root() {
        let mut world = World::new();
        let (p, c) = (spawn_t(&mut world), spawn_t(&mut world));
        attach(&mut world, c, p);

        assert!(
            reparent(&mut world, c, None),
            "detaching a child returns true"
        );
        assert!(world.get::<Parent>(c).is_none(), "child becomes a root");
        assert!(
            children_of(&world, p).is_empty(),
            "parent's Children pruned"
        );
    }

    #[test]
    fn reparent_rejects_self() {
        let mut world = World::new();
        let e = spawn_t(&mut world);
        assert!(!reparent(&mut world, e, Some(e)), "self-parent rejected");
        assert!(world.get::<Parent>(e).is_none());
    }

    #[test]
    fn reparent_rejects_descendant_cycle() {
        // p → c. Reparenting p UNDER c would make a cycle; must be refused.
        let mut world = World::new();
        let (p, c) = (spawn_t(&mut world), spawn_t(&mut world));
        attach(&mut world, c, p);

        assert!(
            !reparent(&mut world, p, Some(c)),
            "descendant target rejected"
        );
        assert!(world.get::<Parent>(p).is_none(), "p stays a root");
        assert_eq!(
            world.get::<Parent>(c).map(|x| x.0),
            Some(p),
            "c still under p"
        );
    }

    #[test]
    fn reparent_to_same_parent_is_noop_false() {
        let mut world = World::new();
        let (p, c) = (spawn_t(&mut world), spawn_t(&mut world));
        attach(&mut world, c, p);
        assert!(
            !reparent(&mut world, c, Some(p)),
            "no-op move returns false"
        );
        assert_eq!(
            children_of(&world, p),
            vec![c],
            "Children unchanged (no duplicate)"
        );
    }

    #[test]
    fn reparent_root_to_none_is_noop_false() {
        let mut world = World::new();
        let e = spawn_t(&mut world);
        assert!(!reparent(&mut world, e, None), "already a root → false");
    }

    #[test]
    fn self_attach_is_ignored() {
        // Attaching an entity to itself would create a Parent(self)+Children([self]) cycle.
        let mut world = World::new();
        let e = world.spawn();
        attach(&mut world, e, e);
        assert!(
            world.get::<Parent>(e).is_none(),
            "self-attach must not add a Parent"
        );
        assert!(
            world.get::<Children>(e).is_none(),
            "self-attach must not add Children"
        );
    }

    // ── descendants / despawn_recursive ──────────────────────────────────────

    #[test]
    fn descendants_lists_parents_before_children() {
        let mut world = World::new();
        let root = world.spawn();
        let a = world.spawn();
        let b = world.spawn();
        let grandchild = world.spawn();
        attach(&mut world, a, root);
        attach(&mut world, b, root);
        attach(&mut world, grandchild, a);

        let d = descendants(&world, root);
        assert_eq!(d.len(), 3, "root itself is not included: {d:?}");
        assert!(!d.contains(&root));
        let ix = |e: Entity| d.iter().position(|&x| x == e).unwrap();
        assert!(
            ix(a) < ix(grandchild),
            "a parent must be listed before its child, or undo cannot replay the list in order"
        );
        // Control: a leaf has no descendants, so the walk is not just returning everything alive.
        assert!(descendants(&world, grandchild).is_empty());
    }

    #[test]
    fn despawn_recursive_takes_the_whole_subtree_and_leaves_no_dead_handle() {
        let mut world = World::new();
        let keep = world.spawn();
        let root = world.spawn();
        let child = world.spawn();
        let grandchild = world.spawn();
        attach(&mut world, root, keep);
        attach(&mut world, child, root);
        attach(&mut world, grandchild, child);

        despawn_recursive(&mut world, root);

        assert!(!world.is_alive(root));
        assert!(
            !world.is_alive(child),
            "a child outlived its deleted parent"
        );
        assert!(
            !world.is_alive(grandchild),
            "the walk stopped one level short"
        );
        // Control: an entity outside the subtree is untouched...
        assert!(world.is_alive(keep));
        // ...and its Children list does not keep a handle to the entity that was deleted.
        assert_eq!(
            world.get::<Children>(keep).map(|c| c.0.len()),
            Some(0),
            "the surviving parent still lists its deleted child"
        );
    }

    #[test]
    fn despawning_a_parent_without_the_subtree_is_what_makes_children_jump() {
        // The behaviour `despawn_recursive` exists to avoid, pinned so the cost of the plain
        // `World::despawn` is on the record rather than in a comment: an orphaned child falls
        // back to its *local* transform, so it moves.
        let mut world = World::new();
        let parent = world.spawn();
        world.add_component(
            parent,
            Transform::new(Vec2::new(500.0, 300.0), Vec2::ONE, 0.0),
        );
        let child = world.spawn();
        world.add_component(child, Transform::new(Vec2::new(16.0, 0.0), Vec2::ONE, 0.0));
        attach(&mut world, child, parent);

        HierarchySystem::default().run(&mut world, 0.0);
        assert_eq!(pos(&world, child), Vec2::new(516.0, 300.0));

        world.despawn(parent); // storage-level only — the child keeps `Parent(<dead>)`
        HierarchySystem::default().run(&mut world, 0.0);
        assert_eq!(
            pos(&world, child),
            Vec2::new(16.0, 0.0),
            "the orphan is expected to jump to its local offset — if this ever stops being true, \
             `despawn_recursive`'s doc needs rewriting, not this test"
        );
    }

    #[test]
    fn spawn_despawn_churn_does_not_grow_the_children_map() {
        let mut world = World::new();
        let mut system = HierarchySystem::default();
        for _ in 0..50 {
            let parent = world.spawn();
            world.add_component(parent, Transform::default());
            let child = world.spawn();
            world.add_component(child, Transform::default());
            world.add_component(child, Parent(parent));
            system.run(&mut world, 0.0);
            // Control: a live parent is tracked.
            assert_eq!(system.scratch.children_map[&parent], [child]);
            assert_eq!(system.scratch.children_map.len(), 1);
            world.despawn(child);
            world.despawn(parent);
        }
    }
}
