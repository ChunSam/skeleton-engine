//! Behavior Tree system (Phase 36) + Blackboard (Phase 37a)
//!
//! # Core types
//! - [`BehaviorStatus`] — node execution result (`Running` / `Success` / `Failure`)
//! - [`BehaviorNode`] — trait that every node must implement
//! - [`Sequence`] — runs children in order, stops immediately on first Failure
//! - [`Selector`] — runs children in order, stops immediately on first Success
//! - [`Inverter`] — inverts the child result (Success↔Failure)
//! - [`BehaviorTree`] — ECS component. Wraps the root node.
//! - [`BehaviorSystem`] — ticks every entity that has a `BehaviorTree` each frame.
//! - [`Blackboard`] — independent ECS component. Shared key-value state store.
//! - [`BlackboardValue`] — value types that can be stored in a Blackboard.
//!
//! # Example
//! ```rust,no_run
//! use engine::behavior::{BehaviorNode, BehaviorStatus, BehaviorTree, Sequence, Selector, Blackboard};
//! use engine::ecs::World;
//! use engine::System;
//!
//! struct ChasePlayer;
//! impl BehaviorNode for ChasePlayer {
//!     fn tick(&mut self, world: &mut World, entity: engine::ecs::Entity, _dt: f32) -> BehaviorStatus {
//!         // Blackboard is an independent ECS component; access via world.get_mut::<Blackboard>(entity)
//!         if let Some(bb) = world.get_mut::<Blackboard>(entity) {
//!             bb.set_bool("chasing", true);
//!         }
//!         BehaviorStatus::Success
//!     }
//! }
//!
//! let mut world = engine::ecs::World::new();
//! let e = world.spawn();
//! world.add_component(e, BehaviorTree::new(Box::new(Sequence::new(vec![
//!     Box::new(ChasePlayer),
//! ]))));
//! world.add_component(e, Blackboard::new());
//! ```

use std::collections::HashMap;

use glam::{IVec2, Vec2};

use crate::ecs::{Entity, World};
use crate::System;

// ─── Blackboard ───────────────────────────────────────────────────────────────

/// Value types that can be stored in a Blackboard.
///
/// Marked `#[non_exhaustive]`, so external crates must include a wildcard (`_`) arm in `match`.
/// This allows new value types to be added without breaking downstream code.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum BlackboardValue {
    Bool(bool),
    Float(f32),
    Int(i32),
    Vec2(Vec2),
    String(String),
    /// Tile-coordinate path (e.g. A* result). Cache a computed path to avoid recalculating every tick.
    Path(Vec<IVec2>),
}

/// Shared key-value state store used alongside a BehaviorTree.
///
/// An independent ECS component added to the same entity as `BehaviorTree`.
/// Access it inside `BehaviorNode::tick` via `world.get_mut::<Blackboard>(entity)`.
///
/// # Example
/// ```rust,no_run
/// # use engine::behavior::Blackboard;
/// let mut bb = Blackboard::new();
/// bb.set_bool("is_running", true);
/// assert_eq!(bb.get_bool("is_running"), Some(true));
/// assert_eq!(bb.get_bool("unknown"), None);
/// ```
pub struct Blackboard {
    values: HashMap<String, BlackboardValue>,
}

impl Blackboard {
    pub fn new() -> Self {
        Self {
            values: HashMap::new(),
        }
    }

    pub fn set_bool(&mut self, key: &str, v: bool) {
        self.values
            .insert(key.to_string(), BlackboardValue::Bool(v));
    }

    pub fn set_float(&mut self, key: &str, v: f32) {
        self.values
            .insert(key.to_string(), BlackboardValue::Float(v));
    }

    pub fn set_int(&mut self, key: &str, v: i32) {
        self.values.insert(key.to_string(), BlackboardValue::Int(v));
    }

    pub fn set_vec2(&mut self, key: &str, v: Vec2) {
        self.values
            .insert(key.to_string(), BlackboardValue::Vec2(v));
    }

    pub fn set_string(&mut self, key: &str, v: impl Into<String>) {
        self.values
            .insert(key.to_string(), BlackboardValue::String(v.into()));
    }

    /// Stores a tile-coordinate path. Cache A* results to avoid recalculating every tick.
    pub fn set_path(&mut self, key: &str, v: Vec<IVec2>) {
        self.values
            .insert(key.to_string(), BlackboardValue::Path(v));
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        match self.values.get(key) {
            Some(BlackboardValue::Bool(v)) => Some(*v),
            _ => None,
        }
    }

    pub fn get_float(&self, key: &str) -> Option<f32> {
        match self.values.get(key) {
            Some(BlackboardValue::Float(v)) => Some(*v),
            _ => None,
        }
    }

    pub fn get_int(&self, key: &str) -> Option<i32> {
        match self.values.get(key) {
            Some(BlackboardValue::Int(v)) => Some(*v),
            _ => None,
        }
    }

    pub fn get_vec2(&self, key: &str) -> Option<Vec2> {
        match self.values.get(key) {
            Some(BlackboardValue::Vec2(v)) => Some(*v),
            _ => None,
        }
    }

    pub fn get_string(&self, key: &str) -> Option<&str> {
        match self.values.get(key) {
            Some(BlackboardValue::String(v)) => Some(v.as_str()),
            _ => None,
        }
    }

    /// Returns the stored tile-coordinate path as a slice.
    pub fn get_path(&self, key: &str) -> Option<&[IVec2]> {
        match self.values.get(key) {
            Some(BlackboardValue::Path(v)) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// Returns all (key, value) pairs as an iterator. Snapshot use (used by the scripting system).
    pub fn entries(&self) -> impl Iterator<Item = (&str, &BlackboardValue)> {
        self.values.iter().map(|(k, v)| (k.as_str(), v))
    }
}

impl Default for Blackboard {
    fn default() -> Self {
        Self::new()
    }
}

// ─── BehaviorStatus ───────────────────────────────────────────────────────────

/// Behavior node execution result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BehaviorStatus {
    /// Still executing (will be ticked again next frame).
    Running,
    /// Completed successfully.
    Success,
    /// Failed.
    Failure,
}

// ─── BehaviorNode trait ───────────────────────────────────────────────────────

/// A single node in a behavior tree.
///
/// Implement this trait to define custom behaviors.
pub trait BehaviorNode: Send + Sync {
    /// Runs for one frame and returns the node's status.
    fn tick(&mut self, world: &mut World, entity: Entity, dt: f32) -> BehaviorStatus;

    /// Resets internal state when the node is restarted (optional).
    fn reset(&mut self) {}
}

// ─── Built-in composite nodes ─────────────────────────────────────────────────

/// Runs child nodes in order.
/// - Child returns `Success` → advance to the next child
/// - Child returns `Running`  → return `Running` (restart the same child next frame)
/// - Child returns `Failure`  → stop immediately and return `Failure`
/// - All children return `Success` → return `Success`
pub struct Sequence {
    children: Vec<Box<dyn BehaviorNode>>,
    current: usize,
}

impl Sequence {
    pub fn new(children: Vec<Box<dyn BehaviorNode>>) -> Self {
        Self {
            children,
            current: 0,
        }
    }
}

impl BehaviorNode for Sequence {
    fn tick(&mut self, world: &mut World, entity: Entity, dt: f32) -> BehaviorStatus {
        while self.current < self.children.len() {
            match self.children[self.current].tick(world, entity, dt) {
                BehaviorStatus::Success => self.current += 1,
                BehaviorStatus::Running => return BehaviorStatus::Running,
                BehaviorStatus::Failure => {
                    self.reset();
                    return BehaviorStatus::Failure;
                }
            }
        }
        self.reset();
        BehaviorStatus::Success
    }

    fn reset(&mut self) {
        self.current = 0;
        for child in &mut self.children {
            child.reset();
        }
    }
}

/// Runs child nodes in order.
/// - Child returns `Failure`  → advance to the next child
/// - Child returns `Running`  → return `Running`
/// - Child returns `Success`  → stop immediately and return `Success`
/// - All children return `Failure` → return `Failure`
pub struct Selector {
    children: Vec<Box<dyn BehaviorNode>>,
    current: usize,
}

impl Selector {
    pub fn new(children: Vec<Box<dyn BehaviorNode>>) -> Self {
        Self {
            children,
            current: 0,
        }
    }
}

impl BehaviorNode for Selector {
    fn tick(&mut self, world: &mut World, entity: Entity, dt: f32) -> BehaviorStatus {
        while self.current < self.children.len() {
            match self.children[self.current].tick(world, entity, dt) {
                BehaviorStatus::Failure => self.current += 1,
                BehaviorStatus::Running => return BehaviorStatus::Running,
                BehaviorStatus::Success => {
                    self.reset();
                    return BehaviorStatus::Success;
                }
            }
        }
        self.reset();
        BehaviorStatus::Failure
    }

    fn reset(&mut self) {
        self.current = 0;
        for child in &mut self.children {
            child.reset();
        }
    }
}

/// Inverts the child node's result (Success → Failure, Failure → Success, Running unchanged).
pub struct Inverter {
    child: Box<dyn BehaviorNode>,
}

impl Inverter {
    pub fn new(child: Box<dyn BehaviorNode>) -> Self {
        Self { child }
    }
}

impl BehaviorNode for Inverter {
    fn tick(&mut self, world: &mut World, entity: Entity, dt: f32) -> BehaviorStatus {
        let status = self.child.tick(world, entity, dt);
        if status != BehaviorStatus::Running {
            // A finished child starts over next time, like `Sequence`/`Selector` children.
            self.child.reset();
        }
        match status {
            BehaviorStatus::Success => BehaviorStatus::Failure,
            BehaviorStatus::Failure => BehaviorStatus::Success,
            BehaviorStatus::Running => BehaviorStatus::Running,
        }
    }

    fn reset(&mut self) {
        self.child.reset();
    }
}

/// Decorator node that converts child `Failure` to `Success`, but passes `Running` through.
///
/// - Child returns `Running`  → returns `Running` (child is still executing; do not advance)
/// - Child returns `Success`  → returns `Success`
/// - Child returns `Failure`  → returns `Success`
pub struct AlwaysSucceed {
    child: Box<dyn BehaviorNode>,
}

impl AlwaysSucceed {
    pub fn new(child: Box<dyn BehaviorNode>) -> Self {
        Self { child }
    }
}

impl BehaviorNode for AlwaysSucceed {
    fn tick(&mut self, world: &mut World, entity: Entity, dt: f32) -> BehaviorStatus {
        match self.child.tick(world, entity, dt) {
            BehaviorStatus::Running => BehaviorStatus::Running,
            _ => {
                // A finished child starts over next time.
                self.child.reset();
                BehaviorStatus::Success
            }
        }
    }

    fn reset(&mut self) {
        self.child.reset();
    }
}

// ─── BehaviorTree component ───────────────────────────────────────────────────

/// ECS component. Wraps the root `BehaviorNode`.
///
/// `BehaviorSystem` calls `tick()` every frame.
/// Because `BehaviorNode: Send + Sync`, `BehaviorTree` is also thread-safe.
pub struct BehaviorTree {
    root: Box<dyn BehaviorNode>,
}

impl BehaviorTree {
    pub fn new(root: Box<dyn BehaviorNode>) -> Self {
        Self { root }
    }

    /// Ticks the root. When the root finishes (`Success` or `Failure`) it is reset, so the
    /// next tick starts the tree over instead of resuming a finished node's stale state.
    pub fn tick(&mut self, world: &mut World, entity: Entity, dt: f32) -> BehaviorStatus {
        let status = self.root.tick(world, entity, dt);
        if status != BehaviorStatus::Running {
            self.root.reset();
        }
        status
    }

    /// Resets the entire tree state starting from the root.
    pub fn reset(&mut self) {
        self.root.reset();
    }
}

// ─── BehaviorSystem ───────────────────────────────────────────────────────────

/// System that ticks every entity with a `BehaviorTree` component each frame.
///
/// # Registration
/// ```rust,no_run
/// # use engine::App;
/// # use engine::behavior::BehaviorSystem;
/// let mut app = App::new();
/// app.add_system(BehaviorSystem);
/// ```
pub struct BehaviorSystem;

impl BehaviorSystem {
    /// Schedule label for ordering via `add_system_labeled`.
    pub const LABEL: crate::ecs::schedule::SystemLabel = "engine::behavior";
}

impl System for BehaviorSystem {
    fn run(&mut self, world: &mut World, dt: f32) {
        // Borrow-checker workaround: collect entity list first.
        let entities: Vec<Entity> = world.query::<BehaviorTree>().map(|(e, _)| e).collect();

        for entity in entities {
            // Temporarily remove BehaviorTree, tick it, then put it back.
            // take_component → tick(world) → add_component avoids a double borrow.
            //
            // PERF: this costs two archetype migrations per entity per frame (take +
            // re-add each call move_entity). Evaluated for v6 and deliberately kept:
            // it is this ECS's documented idiom for "tick a component that needs
            // &mut World" (TimelineSystem uses the same shape), the cost is bounded
            // by AI entity count (small Vec/HashMap per move; negligible at <=100
            // entities), and the alternatives are worse — a mem::take swap needs a
            // Default sentinel tree that stays visible on the entity mid-tick, and a
            // resource side-map breaks the component API with no despawn hook for
            // cleanup. Revisit only if profiling shows this in a flamegraph.
            if let Some(mut tree) = world.take_component::<BehaviorTree>(entity) {
                tree.tick(world, entity, dt);
                world.add_component(entity, tree);
            }
        }
    }

    fn name(&self) -> &'static str {
        "BehaviorSystem"
    }
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    struct AlwaysOk;
    impl BehaviorNode for AlwaysOk {
        fn tick(&mut self, _: &mut World, _: Entity, _: f32) -> BehaviorStatus {
            BehaviorStatus::Success
        }
    }

    struct AlwaysFail;
    impl BehaviorNode for AlwaysFail {
        fn tick(&mut self, _: &mut World, _: Entity, _: f32) -> BehaviorStatus {
            BehaviorStatus::Failure
        }
    }

    struct AlwaysRun;
    impl BehaviorNode for AlwaysRun {
        fn tick(&mut self, _: &mut World, _: Entity, _: f32) -> BehaviorStatus {
            BehaviorStatus::Running
        }
    }

    fn dummy() -> (World, Entity) {
        let mut w = World::new();
        let e = w.spawn();
        (w, e)
    }

    #[test]
    fn blackboard_path_roundtrip() {
        let mut bb = Blackboard::new();
        let path = vec![IVec2::new(1, 2), IVec2::new(3, 4), IVec2::new(5, 6)];
        bb.set_path("route", path.clone());
        assert_eq!(bb.get_path("route"), Some(path.as_slice()));
        // Type mismatch / missing key returns None.
        assert_eq!(bb.get_path("missing"), None);
        bb.set_vec2("v", Vec2::new(1.0, 2.0));
        assert_eq!(bb.get_path("v"), None);
        assert_eq!(bb.get_vec2("route"), None);
    }

    #[test]
    fn sequence_all_success() {
        let (mut w, e) = dummy();
        let mut seq = Sequence::new(vec![Box::new(AlwaysOk), Box::new(AlwaysOk)]);
        assert_eq!(seq.tick(&mut w, e, 0.016), BehaviorStatus::Success);
    }

    #[test]
    fn sequence_fails_on_failure() {
        let (mut w, e) = dummy();
        let mut seq = Sequence::new(vec![
            Box::new(AlwaysOk),
            Box::new(AlwaysFail),
            Box::new(AlwaysOk),
        ]);
        assert_eq!(seq.tick(&mut w, e, 0.016), BehaviorStatus::Failure);
    }

    #[test]
    fn sequence_running_pauses() {
        let (mut w, e) = dummy();
        let mut seq = Sequence::new(vec![
            Box::new(AlwaysOk),
            Box::new(AlwaysRun),
            Box::new(AlwaysOk),
        ]);
        assert_eq!(seq.tick(&mut w, e, 0.016), BehaviorStatus::Running);
    }

    #[test]
    fn selector_succeeds_on_first_success() {
        let (mut w, e) = dummy();
        let mut sel = Selector::new(vec![
            Box::new(AlwaysFail),
            Box::new(AlwaysOk),
            Box::new(AlwaysFail),
        ]);
        assert_eq!(sel.tick(&mut w, e, 0.016), BehaviorStatus::Success);
    }

    #[test]
    fn selector_fails_when_all_fail() {
        let (mut w, e) = dummy();
        let mut sel = Selector::new(vec![Box::new(AlwaysFail), Box::new(AlwaysFail)]);
        assert_eq!(sel.tick(&mut w, e, 0.016), BehaviorStatus::Failure);
    }

    #[test]
    fn inverter_flips_success() {
        let (mut w, e) = dummy();
        let mut inv = Inverter::new(Box::new(AlwaysOk));
        assert_eq!(inv.tick(&mut w, e, 0.016), BehaviorStatus::Failure);
    }

    #[test]
    fn inverter_flips_failure() {
        let (mut w, e) = dummy();
        let mut inv = Inverter::new(Box::new(AlwaysFail));
        assert_eq!(inv.tick(&mut w, e, 0.016), BehaviorStatus::Success);
    }

    // ── AlwaysSucceed tests ───────────────────────────────────────────────────

    /// A node that returns `Running` on the first tick, then `Success` thereafter.
    struct RunOnce {
        ticked: bool,
    }
    impl RunOnce {
        fn new() -> Self {
            Self { ticked: false }
        }
    }
    impl BehaviorNode for RunOnce {
        fn tick(&mut self, _: &mut World, _: Entity, _: f32) -> BehaviorStatus {
            if self.ticked {
                BehaviorStatus::Success
            } else {
                self.ticked = true;
                BehaviorStatus::Running
            }
        }
        fn reset(&mut self) {
            self.ticked = false;
        }
    }

    #[test]
    fn always_succeed_passes_running_through() {
        // When the child returns Running, AlwaysSucceed must return Running
        // (not Success). Without this, a Sequence/Selector sees Success on
        // frame 1 and advances, abandoning the in-progress child.
        let (mut w, e) = dummy();
        let mut node = AlwaysSucceed::new(Box::new(AlwaysRun));
        assert_eq!(
            node.tick(&mut w, e, 0.016),
            BehaviorStatus::Running,
            "AlwaysSucceed must propagate Running from child"
        );
    }

    #[test]
    fn always_succeed_converts_failure_to_success() {
        let (mut w, e) = dummy();
        let mut node = AlwaysSucceed::new(Box::new(AlwaysFail));
        assert_eq!(
            node.tick(&mut w, e, 0.016),
            BehaviorStatus::Success,
            "AlwaysSucceed must convert child Failure to Success"
        );
    }

    #[test]
    fn always_succeed_passes_success_through() {
        let (mut w, e) = dummy();
        let mut node = AlwaysSucceed::new(Box::new(AlwaysOk));
        assert_eq!(
            node.tick(&mut w, e, 0.016),
            BehaviorStatus::Success,
            "AlwaysSucceed must pass child Success through as Success"
        );
    }

    #[test]
    fn always_succeed_running_then_success() {
        // Multi-frame: child runs for 1 frame then succeeds.
        // AlwaysSucceed must return Running on frame 1, Success on frame 2.
        let (mut w, e) = dummy();
        let mut node = AlwaysSucceed::new(Box::new(RunOnce::new()));
        assert_eq!(
            node.tick(&mut w, e, 0.016),
            BehaviorStatus::Running,
            "tick 1: child is Running → AlwaysSucceed must return Running"
        );
        assert_eq!(
            node.tick(&mut w, e, 0.016),
            BehaviorStatus::Success,
            "tick 2: child is done → AlwaysSucceed must return Success"
        );
    }

    #[test]
    fn behavior_system_ticks_entity() {
        use std::sync::{Arc, Mutex};

        let ticked = Arc::new(Mutex::new(false));
        let ticked_clone = Arc::clone(&ticked);

        struct TickRecorder(Arc<Mutex<bool>>);
        impl BehaviorNode for TickRecorder {
            fn tick(&mut self, _: &mut World, _: Entity, _: f32) -> BehaviorStatus {
                *self.0.lock().unwrap() = true;
                BehaviorStatus::Success
            }
        }

        let mut world = World::new();
        let e = world.spawn();
        world.add_component(e, BehaviorTree::new(Box::new(TickRecorder(ticked_clone))));

        let mut sys = BehaviorSystem;
        sys.run(&mut world, 0.016);

        assert!(*ticked.lock().unwrap());
    }

    // ── Blackboard tests ──────────────────────────────────────────────────────

    #[test]
    fn blackboard_bool() {
        let mut bb = Blackboard::new();
        assert_eq!(bb.get_bool("flag"), None);
        bb.set_bool("flag", true);
        assert_eq!(bb.get_bool("flag"), Some(true));
        bb.set_bool("flag", false);
        assert_eq!(bb.get_bool("flag"), Some(false));
    }

    #[test]
    fn blackboard_float() {
        let mut bb = Blackboard::new();
        assert_eq!(bb.get_float("speed"), None);
        bb.set_float("speed", 3.125);
        let v = bb.get_float("speed").unwrap();
        assert!((v - 3.125).abs() < 1e-5);
    }

    #[test]
    fn blackboard_int() {
        let mut bb = Blackboard::new();
        assert_eq!(bb.get_int("count"), None);
        bb.set_int("count", 42);
        assert_eq!(bb.get_int("count"), Some(42));
    }

    #[test]
    fn blackboard_vec2() {
        let mut bb = Blackboard::new();
        assert!(bb.get_vec2("pos").is_none());
        bb.set_vec2("pos", Vec2::new(1.0, 2.0));
        let v = bb.get_vec2("pos").unwrap();
        assert!((v.x - 1.0).abs() < 1e-5);
        assert!((v.y - 2.0).abs() < 1e-5);
    }

    #[test]
    fn blackboard_string() {
        let mut bb = Blackboard::new();
        assert!(bb.get_string("name").is_none());
        bb.set_string("name", "hero");
        assert_eq!(bb.get_string("name"), Some("hero"));
    }

    #[test]
    fn blackboard_missing_key_returns_none() {
        let bb = Blackboard::new();
        assert!(bb.get_bool("x").is_none());
        assert!(bb.get_float("x").is_none());
        assert!(bb.get_int("x").is_none());
        assert!(bb.get_vec2("x").is_none());
        assert!(bb.get_string("x").is_none());
    }

    // ── Stale-child-state reset tests ─────────────────────────────────────────

    /// A stateful node that tracks how many times it has been ticked; returns
    /// `Running` on the first tick, then `Success` thereafter. Its `reset()`
    /// clears the counter. Used to verify that parent nodes call `child.reset()`
    /// when they complete so the child starts fresh on the next evaluation.
    struct CountingNode {
        tick_count: u32,
        /// Status returned from the second tick onward (first tick is always `Running`).
        terminal: BehaviorStatus,
    }
    impl CountingNode {
        /// `Running` on the first tick, then `Success`.
        fn new() -> Self {
            Self {
                tick_count: 0,
                terminal: BehaviorStatus::Success,
            }
        }
        /// `Running` on the first tick, then `Failure` — drives a Selector to advance.
        fn new_failing() -> Self {
            Self {
                tick_count: 0,
                terminal: BehaviorStatus::Failure,
            }
        }
    }
    impl BehaviorNode for CountingNode {
        fn tick(&mut self, _: &mut World, _: Entity, _: f32) -> BehaviorStatus {
            self.tick_count += 1;
            if self.tick_count == 1 {
                BehaviorStatus::Running
            } else {
                self.terminal
            }
        }
        fn reset(&mut self) {
            self.tick_count = 0;
        }
    }

    /// Sequence: after a successful completion the child's state must be reset so
    /// the next re-evaluation starts from scratch (tick_count == 0 again).
    #[test]
    fn sequence_resets_children_on_success() {
        let (mut w, e) = dummy();
        // Wrap CountingNode in a Box so we can later check tick_count via a raw ptr.
        // Using two ticks to succeed: tick 1 → Running (child ticked once),
        // tick 2 → Success (child ticked again, returns Success; Sequence completes).
        // On tick 3 the child must be at tick_count == 1 again (was reset), not 3.
        let mut seq = Sequence::new(vec![Box::new(CountingNode::new())]);

        // tick 1: child tick_count 0→1, returns Running
        assert_eq!(seq.tick(&mut w, e, 0.016), BehaviorStatus::Running);
        // tick 2: child tick_count 1→2, returns Success; Sequence completes and resets
        assert_eq!(seq.tick(&mut w, e, 0.016), BehaviorStatus::Success);
        // tick 3: child must have been reset — tick_count is 0 before this tick,
        // so it returns Running (not Success which would happen if tick_count were 2).
        assert_eq!(
            seq.tick(&mut w, e, 0.016),
            BehaviorStatus::Running,
            "child state was not reset after Sequence completed (stale tick_count retained)"
        );
    }

    /// Sequence: on early Failure the failed child's state must also be reset.
    #[test]
    fn sequence_resets_children_on_failure() {
        let (mut w, e) = dummy();
        // CountingNode as child 0, AlwaysFail as child 1.
        // Tick 1: child 0 → Running (not yet advanced to child 1).
        // Actually simpler: just put AlwaysFail first so Sequence fails immediately,
        // then verify a second Sequence (wrapping CountingNode) sees a fresh child.
        let mut seq = Sequence::new(vec![Box::new(CountingNode::new()), Box::new(AlwaysFail)]);
        // tick 1: CountingNode tick_count 0→1 → Running; Sequence returns Running
        assert_eq!(seq.tick(&mut w, e, 0.016), BehaviorStatus::Running);
        // tick 2: CountingNode tick_count 1→2 → Success; Sequence advances to AlwaysFail
        //         AlwaysFail → Failure; Sequence resets all children and returns Failure
        assert_eq!(seq.tick(&mut w, e, 0.016), BehaviorStatus::Failure);
        // tick 3: if CountingNode was reset, tick_count == 0 → returns Running again
        assert_eq!(
            seq.tick(&mut w, e, 0.016),
            BehaviorStatus::Running,
            "child state was not reset after Sequence failed"
        );
    }

    /// Selector: after a successful completion the winning child's state must be reset.
    #[test]
    fn selector_resets_children_on_success() {
        let (mut w, e) = dummy();
        // Child 0: CountingNode (Running first tick, Success on second)
        // Tick 1: child 0 → Running → Selector returns Running
        // Tick 2: child 0 → Success → Selector completes (reset called)
        // Tick 3: child 0 must be reset → returns Running again
        let mut sel = Selector::new(vec![Box::new(CountingNode::new())]);

        assert_eq!(sel.tick(&mut w, e, 0.016), BehaviorStatus::Running);
        assert_eq!(sel.tick(&mut w, e, 0.016), BehaviorStatus::Success);
        assert_eq!(
            sel.tick(&mut w, e, 0.016),
            BehaviorStatus::Running,
            "child state was not reset after Selector completed"
        );
    }

    /// Selector: after exhausting all children (Failure) state must be reset.
    #[test]
    fn selector_resets_children_on_failure() {
        let (mut w, e) = dummy();
        // Child 0: CountingNode (Running then *Failure* — a Selector advances on
        // Failure, not Success), Child 1: AlwaysFail.
        // Tick 1: child 0 → Running → Selector returns Running
        // Tick 2: child 0 → Failure → Selector advances to child 1;
        //         child 1 → Failure → Selector exhausted → reset + return Failure
        // Tick 3: child 0 must be reset → returns Running again
        let mut sel = Selector::new(vec![
            Box::new(CountingNode::new_failing()),
            Box::new(AlwaysFail),
        ]);

        assert_eq!(sel.tick(&mut w, e, 0.016), BehaviorStatus::Running);
        assert_eq!(sel.tick(&mut w, e, 0.016), BehaviorStatus::Failure);
        assert_eq!(
            sel.tick(&mut w, e, 0.016),
            BehaviorStatus::Running,
            "child state was not reset after Selector failed"
        );
    }

    /// Runs for `n` ticks, then succeeds; `reset` starts it over. Stateful, like a real action.
    struct RunFor {
        n: u32,
        ticks: u32,
    }
    impl RunFor {
        fn boxed(n: u32) -> Box<Self> {
            Box::new(Self { n, ticks: 0 })
        }
    }
    impl BehaviorNode for RunFor {
        fn tick(&mut self, _: &mut World, _: Entity, _: f32) -> BehaviorStatus {
            self.ticks += 1;
            if self.ticks > self.n {
                BehaviorStatus::Success
            } else {
                BehaviorStatus::Running
            }
        }
        fn reset(&mut self) {
            self.ticks = 0;
        }
    }

    #[test]
    fn inverter_resets_finished_child() {
        let (mut w, e) = dummy();
        let mut n = Inverter::new(RunFor::boxed(1));
        assert_eq!(n.tick(&mut w, e, 0.0), BehaviorStatus::Running);
        assert_eq!(n.tick(&mut w, e, 0.0), BehaviorStatus::Failure);
        assert_eq!(
            n.tick(&mut w, e, 0.0),
            BehaviorStatus::Running,
            "Inverter resumed a finished child instead of restarting it"
        );
    }

    #[test]
    fn always_succeed_resets_finished_child() {
        let (mut w, e) = dummy();
        let mut n = AlwaysSucceed::new(RunFor::boxed(1));
        assert_eq!(n.tick(&mut w, e, 0.0), BehaviorStatus::Running);
        assert_eq!(n.tick(&mut w, e, 0.0), BehaviorStatus::Success);
        assert_eq!(
            n.tick(&mut w, e, 0.0),
            BehaviorStatus::Running,
            "AlwaysSucceed resumed a finished child instead of restarting it"
        );
    }

    #[test]
    fn tree_resets_finished_root() {
        let (mut w, e) = dummy();
        let mut t = BehaviorTree::new(RunFor::boxed(1));
        assert_eq!(t.tick(&mut w, e, 0.0), BehaviorStatus::Running);
        assert_eq!(t.tick(&mut w, e, 0.0), BehaviorStatus::Success);
        assert_eq!(
            t.tick(&mut w, e, 0.0),
            BehaviorStatus::Running,
            "BehaviorTree resumed a finished root instead of restarting it"
        );
    }

    /// Investigation only (group 7, row "Sequence is memoised"): documents current behaviour.
    /// While a later child is `Running`, an earlier condition is *not* re-checked — the guard
    /// flips to false and the sequence keeps running its action.
    #[test]
    fn sequence_does_not_recheck_earlier_condition_while_later_child_runs() {
        struct Flag;
        impl BehaviorNode for Flag {
            fn tick(&mut self, w: &mut World, e: Entity, _: f32) -> BehaviorStatus {
                match w.get::<Blackboard>(e).and_then(|b| b.get_bool("see")) {
                    Some(true) => BehaviorStatus::Success,
                    _ => BehaviorStatus::Failure,
                }
            }
        }
        let (mut w, e) = dummy();
        let mut bb = Blackboard::new();
        bb.set_bool("see", true);
        w.add_component(e, bb);
        let mut seq = Sequence::new(vec![Box::new(Flag), Box::new(AlwaysRun)]);
        assert_eq!(seq.tick(&mut w, e, 0.0), BehaviorStatus::Running);
        w.get_mut::<Blackboard>(e).unwrap().set_bool("see", false);
        assert_eq!(
            seq.tick(&mut w, e, 0.0),
            BehaviorStatus::Running,
            "behaviour changed: Sequence now re-checks earlier children"
        );
    }
}
