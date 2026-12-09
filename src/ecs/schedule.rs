/// System label type. Used to identify ordering and groups.
pub type SystemLabel = &'static str;

/// Ordering/group configuration passed to `add_system_labeled`. Builder pattern.
#[derive(Default, Clone)]
pub struct SystemConfig {
    pub(crate) label: Option<SystemLabel>,
    pub(crate) before: Vec<SystemLabel>,
    pub(crate) after: Vec<SystemLabel>,
    pub(crate) set: Option<SystemLabel>,
    /// Which scene registered the system: `0` for the App (and built-ins), otherwise the token
    /// `App` gave the scene when it entered. `SceneCmd::Pop` removes exactly the popped scene's
    /// systems by this, not by position.
    pub(crate) owner: u64,
}

impl SystemConfig {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches a label to this system. Other systems can reference it via before/after.
    pub fn label(mut self, l: SystemLabel) -> Self {
        self.label = Some(l);
        self
    }

    /// Requests that this system run **before** the system with the given label.
    pub fn before(mut self, l: SystemLabel) -> Self {
        self.before.push(l);
        self
    }

    /// Requests that this system run **after** the system with the given label.
    pub fn after(mut self, l: SystemLabel) -> Self {
        self.after.push(l);
        self
    }

    /// Places this system in the given SystemSet. If that set is disabled, the system is skipped.
    pub fn in_set(mut self, s: SystemLabel) -> Self {
        self.set = Some(s);
        self
    }
}

/// Schedule computation error.
#[derive(Debug, PartialEq)]
pub enum ScheduleError {
    /// Circular dependency. Contains every system that never became runnable — the cycle
    /// **plus everything downstream of it**, because a system waiting on a cycle never reaches
    /// in-degree 0 either.
    ///
    /// Do not read it as "these systems form the cycle": in a 40-system schedule a genuine
    /// two-system cycle can name thirty innocent bystanders, and the first thirty registrations
    /// you inspect will be fine. Narrow it by looking for the mutual `before`/`after` pair
    /// *among* these indices.
    Cycle(Vec<usize>),
}

/// Computes the execution order via topological sort.
///
/// - Input: metadata for each system (index order = insertion order)
/// - Edges: `after(X)` → all systems with label X run before self.
///   `before(Y)` → self runs before systems with label Y.
/// - Tie-breaker for equal rank is insertion order (ascending index), making the result deterministic.
/// - Success: `Ok(execution index order)`. Cycle: `Err(Cycle(remaining indices))`.
pub fn compute_order(metas: &[SystemConfig]) -> Result<Vec<usize>, ScheduleError> {
    use std::cmp::Reverse;
    use std::collections::{BinaryHeap, HashMap};

    let n = metas.len();

    // label → indices that carry that label
    let mut by_label: HashMap<SystemLabel, Vec<usize>> = HashMap::new();
    for (i, m) in metas.iter().enumerate() {
        if let Some(l) = m.label {
            by_label.entry(l).or_default().push(i);
        }
    }

    // A dangling `after`/`before` reference is always a bug, never intent — but the loops below
    // simply skip it, so the ordering the author wrote silently does not exist and the schedule
    // falls back to insertion order. That is invisible until the day insertion order stops
    // agreeing with the intent, and then it presents as a frame-ordering glitch nowhere near
    // the registration.
    //
    // The dominant cause is NOT a typo. `add`/`add_system` attach `SystemConfig::default()`,
    // whose `label` is `None`, so `X::LABEL` names nothing at all unless X was itself registered
    // with `add_system_labeled(x, SystemConfig::new().label(X::LABEL))` — a `LABEL` constant is
    // just a `&'static str`, not a self-registering identity.
    for (i, m) in metas.iter().enumerate() {
        for l in m.after.iter().chain(m.before.iter()) {
            if !by_label.contains_key(l) {
                log::warn!(
                    "system #{i} is ordered against label {l:?}, but no registered system carries \
                     that label — the constraint is being IGNORED and ordering falls back to \
                     insertion order. Register the target with \
                     `add_system_labeled(sys, SystemConfig::new().label({l:?}))`."
                );
            } else if m.label == Some(*l) && by_label[l].len() == 1 {
                // The other half of the same silent-ordering class, and the one the dangling
                // check above waves through: the label DOES exist, so nothing looked wrong,
                // but the only edge it could produce points from the system to itself and is
                // dropped by the `s != i` guard below. `.label(X).after(X)` — the typo shape of
                // "I meant `.after(Y)`" — therefore yields zero constraints and zero warnings.
                //
                // ⚠️ The `len() == 1` is what makes this a diagnostic rather than noise. Ordering
                // against a label you *share* is the deliberate barrier idiom — the constraint is
                // real, it just holds against the other holders and not against yourself, which
                // `shared_label_after_self_orders_against_the_other_holder_only` blesses. Warning
                // on both shapes taught authors to ignore the message, which costs exactly the
                // case it exists for: sole holder, zero edges, nothing ordered. `by_label` is
                // already built above, so telling them apart is a lookup.
                log::warn!(
                    "system #{i} is the ONLY system carrying label {l:?} and is also ordered \
                     against it. A system cannot run before or after itself, so that self-edge \
                     is dropped and this constraint orders NOTHING — the schedule falls back to \
                     insertion order. This is the `.label(X).after(X)` typo shape of \
                     `.after(Y)`; name the other system's label instead."
                );
            }
        }
    }

    // Edge set (from → to). HashSet to prevent duplicates.
    let mut edges: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();

    for (i, m) in metas.iter().enumerate() {
        // after(a): systems with label a come before i
        for a in &m.after {
            if let Some(srcs) = by_label.get(a) {
                for &s in srcs {
                    if s != i {
                        edges.insert((s, i));
                    }
                }
            }
        }
        // before(b): i comes before systems with label b
        for b in &m.before {
            if let Some(dsts) = by_label.get(b) {
                for &d in dsts {
                    if d != i {
                        edges.insert((i, d));
                    }
                }
            }
        }
    }

    // Adjacency list + in-degrees, built once from the edge set.
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    for &(from, to) in &edges {
        adj[from].push(to);
        indeg[to] += 1;
    }

    // Kahn's algorithm — deterministic: always pick the lowest index among those with
    // in-degree 0. A min-heap (`Reverse`) keeps that tie-break at O(log n) per pop, and the
    // adjacency list relaxes each node's out-edges exactly once — O((V + E) log V) overall,
    // versus the previous full-edge rescan per pop (O(V·E)) plus the O(V) `min()`/`retain`.
    let mut ready: BinaryHeap<Reverse<usize>> =
        (0..n).filter(|&i| indeg[i] == 0).map(Reverse).collect();
    let mut order = Vec::with_capacity(n);

    while let Some(Reverse(next)) = ready.pop() {
        order.push(next);
        for &to in &adj[next] {
            indeg[to] -= 1;
            if indeg[to] == 0 {
                ready.push(Reverse(to));
            }
        }
    }

    if order.len() != n {
        // A node never reaching in-degree 0 is in (or downstream of) a cycle. Equivalent to the
        // old `!order.contains(i)` test, since popped ⟺ in-degree hit 0.
        let remaining: Vec<usize> = (0..n).filter(|&i| indeg[i] > 0).collect();
        return Err(ScheduleError::Cycle(remaining));
    }

    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta_default() -> SystemConfig {
        SystemConfig::default()
    }

    fn meta_label(label: &'static str) -> SystemConfig {
        SystemConfig {
            label: Some(label),
            ..Default::default()
        }
    }

    fn meta_label_after(label: &'static str, after: &'static str) -> SystemConfig {
        SystemConfig {
            label: Some(label),
            after: vec![after],
            ..Default::default()
        }
    }

    fn meta_label_before(label: &'static str, before: &'static str) -> SystemConfig {
        SystemConfig {
            label: Some(label),
            before: vec![before],
            ..Default::default()
        }
    }

    fn meta_after(after: &'static str) -> SystemConfig {
        SystemConfig {
            after: vec![after],
            ..Default::default()
        }
    }

    /// Captures `log` output for the duration of a closure.
    ///
    /// `compute_order`'s self-label handling has exactly one observable — a `log::warn!` — so a
    /// test that only looks at the returned order cannot see it. Both shapes return plain
    /// insertion order (neither produces a self-edge), which is why the guard that tells them
    /// apart shipped with nothing able to fail on it.
    mod warn_capture {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Mutex, OnceLock};

        static SINK: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static GATE: Mutex<()> = Mutex::new(());
        // Off outside a capture window, so the rest of the test binary's warnings are dropped
        // rather than accumulating in a process-global `Vec`.
        static ARMED: AtomicBool = AtomicBool::new(false);

        struct Capture;
        static CAPTURE: Capture = Capture;

        impl log::Log for Capture {
            fn enabled(&self, _: &log::Metadata) -> bool {
                ARMED.load(Ordering::Relaxed)
            }
            fn log(&self, record: &log::Record) {
                if ARMED.load(Ordering::Relaxed) {
                    SINK.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(record.args().to_string());
                }
            }
            fn flush(&self) {}
        }

        /// Runs `f` and returns every message logged while it ran.
        pub fn during(f: impl FnOnce()) -> Vec<String> {
            // One window at a time — the sink is process-global and `cargo test` is threaded.
            let _gate = GATE.lock().unwrap_or_else(|e| e.into_inner());
            static INSTALLED: OnceLock<bool> = OnceLock::new();
            let installed = *INSTALLED.get_or_init(|| {
                if log::set_logger(&CAPTURE).is_ok() {
                    log::set_max_level(log::LevelFilter::Warn);
                    true
                } else {
                    false
                }
            });
            assert!(
                installed,
                "another logger already owns this test binary's one slot — this helper needs it"
            );
            SINK.lock().unwrap_or_else(|e| e.into_inner()).clear();
            ARMED.store(true, Ordering::Relaxed);
            f();
            ARMED.store(false, Ordering::Relaxed);
            let out = SINK.lock().unwrap_or_else(|e| e.into_inner()).clone();
            out
        }
    }

    /// 1. Three unconstrained systems → insertion order preserved
    #[test]
    fn no_constraints_keeps_insertion_order() {
        let metas = vec![meta_default(), meta_default(), meta_default()];
        let order = compute_order(&metas).unwrap();
        assert_eq!(order, vec![0, 1, 2]);
    }

    /// 2. after constraint — sys1(label "b", after "a"), sys0(label "a") → 0 comes before 1
    #[test]
    fn after_orders_correctly() {
        // index 0: label "a"
        // index 1: label "b", after "a"
        let metas = vec![meta_label("a"), meta_label_after("b", "a")];
        let order = compute_order(&metas).unwrap();
        let pos0 = order.iter().position(|&x| x == 0).unwrap();
        let pos1 = order.iter().position(|&x| x == 1).unwrap();
        assert!(
            pos0 < pos1,
            "label 'a'(idx 0) should come before label 'b'(idx 1)"
        );
    }

    /// 3. before constraint — sys0(label "a", before "b"), sys1(label "b") → 0 comes before 1
    #[test]
    fn before_orders_correctly() {
        // index 0: label "a", before "b"
        // index 1: label "b"
        let metas = vec![meta_label_before("a", "b"), meta_label("b")];
        let order = compute_order(&metas).unwrap();
        let pos0 = order.iter().position(|&x| x == 0).unwrap();
        let pos1 = order.iter().position(|&x| x == 1).unwrap();
        assert!(
            pos0 < pos1,
            "label 'a'(idx 0) should come before label 'b'(idx 1)"
        );
    }

    /// 4. Cycle detection
    #[test]
    fn cycle_detected() {
        // index 0: label "a", after "b"
        // index 1: label "b", after "a"
        let metas = vec![meta_label_after("a", "b"), meta_label_after("b", "a")];
        let result = compute_order(&metas);
        assert!(
            matches!(result, Err(ScheduleError::Cycle(_))),
            "a circular dependency should return Err(Cycle(..))"
        );
    }

    /// 5. Shared-label barrier — two systems with label "render", another after "render"
    #[test]
    fn shared_label_barrier() {
        // index 0: label "render"
        // index 1: label "render"
        // index 2: after "render" (both render systems must come before 2)
        let metas = vec![
            meta_label("render"),
            meta_label("render"),
            meta_after("render"),
        ];
        let order = compute_order(&metas).unwrap();
        let pos0 = order.iter().position(|&x| x == 0).unwrap();
        let pos1 = order.iter().position(|&x| x == 1).unwrap();
        let pos2 = order.iter().position(|&x| x == 2).unwrap();
        assert!(
            pos0 < pos2,
            "render(idx 0) should come before after_render(idx 2)"
        );
        assert!(
            pos1 < pos2,
            "render(idx 1) should come before after_render(idx 2)"
        );
    }

    /// A system ordered against **its own** label gets no constraint at all — the label exists,
    /// so the dangling check waves it through, and the only edge it could make points from the
    /// system to itself and is dropped. `.label(X).after(X)` is the typo shape of
    /// "I meant `.after(Y)`", and it used to produce zero edges and zero diagnostics.
    ///
    /// Pinned on the edge, like the dangling case below: reversing registration order is what
    /// tells "no constraint" apart from "constraint that happens to agree with insertion order".
    ///
    /// ⚠️ This is the **sole-holder** shape, which is the one `compute_order` warns about. Sharing
    /// the label with another system is the barrier idiom and produces a real edge — see
    /// `shared_label_after_self_orders_against_the_other_holder_only`.
    #[test]
    fn self_referencing_label_creates_no_constraint() {
        // index 0 carries "layout" AND asks to run after "layout" — itself.
        let metas = vec![meta_label_after("layout", "layout"), meta_label("other")];
        let order = compute_order(&metas).unwrap();
        assert_eq!(
            order,
            vec![0, 1],
            "a self-edge must be dropped, leaving pure insertion order; got {order:?}"
        );

        // Same shape with the registration order flipped: still insertion order, i.e. still
        // genuinely unconstrained rather than accidentally agreeing.
        let metas = vec![meta_label("other"), meta_label_after("layout", "layout")];
        let order = compute_order(&metas).unwrap();
        assert_eq!(order, vec![0, 1], "got {order:?}");
    }

    /// A shared label is a barrier against the OTHER holders only. Two systems labeled
    /// "render", one of them also `.after("render")`: the edge from the other holder is real, the
    /// self-edge is not, so the author's "after both" reading is half-true.
    ///
    /// ⚠️ **The `.after` holder is registered FIRST on purpose**, so the real edge has to *reverse*
    /// insertion order to satisfy the assertion. Written the other way round — plain holder at
    /// index 0 — `pos0 < pos1` is what insertion order alone produces, so the test would pass with
    /// every edge in `compute_order` deleted and could not tell "the barrier works" from "nothing
    /// was ordered". Same discipline as `self_referencing_label_creates_no_constraint` and
    /// `dangling_after_label_creates_no_constraint`, which each flip for the same reason.
    #[test]
    fn shared_label_after_self_orders_against_the_other_holder_only() {
        // index 0 carries "render" AND asks to run after "render"; index 1 also carries "render".
        let metas = vec![meta_label_after("render", "render"), meta_label("render")];
        let order = compute_order(&metas).unwrap();
        assert_eq!(
            order,
            vec![1, 0],
            "the OTHER holder orders it, so the edge must reverse insertion order; got {order:?}"
        );
    }

    /// The sole-holder self-order is warned about; the shared-label barrier idiom is not.
    ///
    /// ⚠️ **This is the only test that can see `by_label[l].len() == 1` at all.** `compute_order`
    /// returns the same order for both shapes — plain insertion order, since neither yields a
    /// self-edge — so every other assertion in this file is blind to the guard, and it shipped in
    /// v0.155.0 with nothing able to go red on it. Both directions are covered here: dropping the
    /// guard makes the barrier case warn, and inverting it silences the sole-holder case.
    #[test]
    fn only_the_sole_holder_of_a_self_ordered_label_is_warned_about() {
        // ⚠️ Probe labels nobody else uses. `cargo test` is threaded and the sink is
        // process-global, so a window opened here also catches whatever `compute_order` calls in
        // *other* tests happen to log — the first draft asserted on the message text alone and
        // read 2 where it wanted 1, from a sibling test running "layout" at the same moment.
        // Filtering on a label unique to this test makes the count immune to that.
        const SOLO: &str = "self-order-probe-sole";
        const SHARED: &str = "self-order-probe-shared";

        let sole = warn_capture::during(|| {
            let _ = compute_order(&[meta_label_after(SOLO, SOLO), meta_label("other")]);
        });
        assert_eq!(
            sole.iter()
                .filter(|m| m.contains(SOLO) && m.contains("is the ONLY system carrying label"))
                .count(),
            1,
            "a sole holder ordered against its own label orders NOTHING and must say so exactly \
             once; got {sole:?}"
        );

        let shared = warn_capture::during(|| {
            let _ = compute_order(&[meta_label_after(SHARED, SHARED), meta_label(SHARED)]);
        });
        let about_shared: Vec<_> = shared.iter().filter(|m| m.contains(SHARED)).collect();
        assert!(
            about_shared.is_empty(),
            "ordering against a label you SHARE is the deliberate barrier idiom and produces a \
             real edge — warning on it is the noise that teaches authors to ignore the message; \
             got {about_shared:?}"
        );
    }

    /// `Cycle` reports every system that never became runnable, which is the cycle plus its
    /// downstream — not the cycle alone. Pins the documented contract.
    #[test]
    fn cycle_reports_downstream_systems_too() {
        // 0 <-> 1 is the cycle; 2 merely waits on it and is blocked by association.
        let metas = vec![
            meta_label_after("a", "b"),
            meta_label_after("b", "a"),
            meta_label_after("c", "a"),
        ];
        match compute_order(&metas) {
            Err(ScheduleError::Cycle(blocked)) => assert_eq!(
                blocked,
                vec![0, 1, 2],
                "index 2 is downstream, not part of the cycle, and is reported anyway"
            ),
            other => panic!("expected a cycle, got {other:?}"),
        }
    }

    /// An `after` naming a label **no registered system carries** creates no constraint at all.
    ///
    /// This is the shape of the trap `compute_order` now warns about. `add`/`add_system` attach
    /// `SystemConfig::default()`, whose `label` is `None` — a `LABEL` constant is just a
    /// `&'static str`, not a self-registering identity. So the extremely natural
    /// `systems.add(LayoutSystem::default()); systems.add_labeled(UiSystem::default(),
    /// SystemConfig::new()
    /// .after(LayoutSystem::LABEL))` produced **zero** edges, and the ordering held only by the
    /// accident of insertion order. The engine's own rustdoc taught that form, and four examples
    /// copied it.
    ///
    /// Pinned as an assertion on the *edge*, not on insertion order: reversing the registration
    /// order is what tells the two cases apart.
    #[test]
    fn dangling_after_label_creates_no_constraint() {
        // index 0 wants to run after "layout", but index 1 carries NO label.
        let metas = vec![meta_after("layout"), SystemConfig::default()];
        let order = compute_order(&metas).unwrap();
        let pos0 = order.iter().position(|&x| x == 0).unwrap();
        let pos1 = order.iter().position(|&x| x == 1).unwrap();
        assert!(
            pos0 < pos1,
            "a dangling label must add no edge, leaving pure insertion order; got {order:?}"
        );

        // Label the target and the very same `after` now genuinely orders them.
        let metas = vec![meta_after("layout"), meta_label("layout")];
        let order = compute_order(&metas).unwrap();
        let pos0 = order.iter().position(|&x| x == 0).unwrap();
        let pos1 = order.iter().position(|&x| x == 1).unwrap();
        assert!(
            pos1 < pos0,
            "with the target labeled, `after` must reorder against insertion order; got {order:?}"
        );
    }
}
