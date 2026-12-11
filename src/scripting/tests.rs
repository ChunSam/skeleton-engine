use super::context::{
    set_script_ctx, take_script_ctx, BbEntry, ScriptCommands, ScriptCtx, SteeringCmd,
};
use super::ScriptRegistry;
use super::*;
use crate::behavior::BlackboardValue;
use crate::components::Transform;
use crate::ecs::{Entity, System, World};
use crate::steering::{Arrive, Flee, Seek, SteeringVelocity, Wander};
use glam::Vec2;
use rhai::Scope;
use std::collections::HashMap;

fn test_entity() -> Entity {
    Entity::from_raw_parts(7, 3)
}

fn make_engine() -> ScriptingSystem {
    ScriptingSystem::new()
}

/// Sets the thread_local ctx, evaluates `script`, then recovers and returns the
/// ctx (with the buffers the script wrote into).
fn eval_with_ctx(sys: &ScriptingSystem, ctx: ScriptCtx, script: &str) -> ScriptCtx {
    let ast = sys.engine.compile(script).unwrap();
    let mut scope = Scope::new();
    set_script_ctx(ctx);
    let _ = sys
        .engine
        .eval_ast_with_scope::<rhai::Dynamic>(&mut scope, &ast);
    take_script_ctx().expect("ctx was set above")
}

fn empty_ctx(entity: Entity) -> ScriptCtx {
    ScriptCtx {
        entity,
        cmd_buf: ScriptCommands::default(),
        bb_buf: Vec::new(),
        steer_buf: None,
        bb_snap: HashMap::new(),
    }
}

#[test]
fn scripting_limits_default_is_conservative() {
    // #30: defaults should bound strings/arrays/maps/recursion/expr-depth so a
    // trusted-local script can't accidentally run away, while staying generous.
    let limits = ScriptingLimits::default();
    assert_eq!(limits.max_operations, 1_000_000);
    assert!(limits.max_string_size > 0, "string size must be bounded");
    assert!(limits.max_array_size > 0, "array size must be bounded");
    assert!(limits.max_map_size > 0, "map size must be bounded");
    assert!(
        (1..=256).contains(&limits.max_call_levels),
        "call depth must be bounded but usable"
    );
    assert!(
        (1..=512).contains(&limits.max_expr_depth),
        "expr depth must be bounded but usable"
    );

    // The engine builds with these limits applied (no panic from the setters).
    let _sys = ScriptingSystem::with_limits(limits);
}

#[test]
fn scripting_spawn_entity_works() {
    let sys = make_engine();
    let ctx = eval_with_ctx(
        &sys,
        empty_ctx(test_entity()),
        "let id = spawn_entity(); spawn_entity();",
    );
    assert_eq!(ctx.cmd_buf.spawn_count, 2);
}

#[test]
fn scripting_bb_roundtrip() {
    let sys = make_engine();
    let mut ctx = empty_ctx(test_entity());
    // Pre-populate the snapshot with a value (for get testing)
    ctx.bb_snap
        .insert("score".to_string(), BlackboardValue::Float(42.0));

    let ctx = eval_with_ctx(
        &sys,
        ctx,
        r#"
            bb_set_bool("active", true);
            bb_set_int("hp", 99);
            let s = bb_get_float("score");
        "#,
    );

    let changes = &ctx.bb_buf;
    assert!(changes
        .iter()
        .any(|e| matches!(e, BbEntry::Bool(k, true) if k == "active")));
    assert!(changes
        .iter()
        .any(|e| matches!(e, BbEntry::Int(k, 99) if k == "hp")));
}

#[test]
fn scripting_two_entities_no_buffer_cross_contamination() {
    let sys = make_engine();

    // Run entity A
    let ctx_a = eval_with_ctx(
        &sys,
        empty_ctx(test_entity()),
        r#"bb_set_bool("flag_a", true);"#,
    );

    // Run entity B
    let ctx_b = eval_with_ctx(
        &sys,
        empty_ctx(Entity::from_raw_parts(8, 4)),
        r#"bb_set_bool("flag_b", true);"#,
    );

    // A's buffer should contain only flag_a; B's buffer should contain only flag_b
    let a = &ctx_a.bb_buf;
    let b = &ctx_b.bb_buf;
    assert!(a
        .iter()
        .any(|e| matches!(e, BbEntry::Bool(k, _) if k == "flag_a")));
    assert!(!a
        .iter()
        .any(|e| matches!(e, BbEntry::Bool(k, _) if k == "flag_b")));
    assert!(b
        .iter()
        .any(|e| matches!(e, BbEntry::Bool(k, _) if k == "flag_b")));
    assert!(!b
        .iter()
        .any(|e| matches!(e, BbEntry::Bool(k, _) if k == "flag_a")));
}

#[test]
fn scripting_entity_identity_functions_return_context_entity() {
    let sys = make_engine();
    let ctx = eval_with_ctx(
        &sys,
        empty_ctx(test_entity()),
        r#"
            bb_set_int("idx", entity_index());
            bb_set_int("gen", entity_generation());
        "#,
    );

    let changes = &ctx.bb_buf;
    assert!(changes
        .iter()
        .any(|e| matches!(e, BbEntry::Int(k, 7) if k == "idx")));
    assert!(changes
        .iter()
        .any(|e| matches!(e, BbEntry::Int(k, 3) if k == "gen")));
}

#[test]
fn scripting_self_despawn_can_use_context_identity() {
    let sys = make_engine();
    let entity = test_entity();
    let ctx = eval_with_ctx(
        &sys,
        empty_ctx(entity),
        "despawn_entity(entity_index(), entity_generation());",
    );

    assert_eq!(ctx.cmd_buf.despawn, vec![entity]);
}

#[test]
fn scripting_arrive_at_sets_arrive_cmd() {
    let sys = make_engine();
    let ctx = eval_with_ctx(
        &sys,
        empty_ctx(test_entity()),
        "arrive_at(300.0, 200.0, 150.0, 80.0, 10.0);",
    );
    match ctx.steer_buf {
        Some(SteeringCmd::Arrive {
            tx,
            ty,
            speed,
            slow_radius,
            stop_radius,
        }) => {
            assert!((tx - 300.0).abs() < 1e-4, "tx mismatch: {tx}");
            assert!((ty - 200.0).abs() < 1e-4, "ty mismatch: {ty}");
            assert!((speed - 150.0).abs() < 1e-4, "speed mismatch: {speed}");
            assert!(
                (slow_radius - 80.0).abs() < 1e-4,
                "slow_radius mismatch: {slow_radius}"
            );
            assert!(
                (stop_radius - 10.0).abs() < 1e-4,
                "stop_radius mismatch: {stop_radius}"
            );
        }
        other => panic!("expected SteeringCmd::Arrive, got {other:?}"),
    }
}

#[test]
fn scripting_wander_sets_wander_cmd() {
    let sys = make_engine();
    let ctx = eval_with_ctx(&sys, empty_ctx(test_entity()), "wander(120.0, 2.5);");
    match ctx.steer_buf {
        Some(SteeringCmd::Wander {
            speed,
            change_interval,
        }) => {
            assert!((speed - 120.0).abs() < 1e-4, "speed mismatch: {speed}");
            assert!(
                (change_interval - 2.5).abs() < 1e-4,
                "change_interval mismatch: {change_interval}"
            );
        }
        other => panic!("expected SteeringCmd::Wander, got {other:?}"),
    }
}

#[test]
fn scripting_arrive_at_overwrites_previous_steer_cmd() {
    // Only one steering command per frame — the last one wins.
    let sys = make_engine();
    let ctx = eval_with_ctx(
        &sys,
        empty_ctx(test_entity()),
        r#"
            seek_target(100.0, 0.0, 50.0);
            arrive_at(200.0, 100.0, 80.0, 40.0, 5.0);
        "#,
    );
    assert!(
        matches!(ctx.steer_buf, Some(SteeringCmd::Arrive { .. })),
        "Arrive should win over the earlier Seek"
    );
}

#[test]
fn scripting_wander_overwrites_previous_steer_cmd() {
    let sys = make_engine();
    let ctx = eval_with_ctx(
        &sys,
        empty_ctx(test_entity()),
        r#"
            seek_target(100.0, 0.0, 50.0);
            wander(90.0, 1.0);
        "#,
    );
    assert!(
        matches!(ctx.steer_buf, Some(SteeringCmd::Wander { .. })),
        "Wander should win over the earlier Seek"
    );
}

// ─── World-level exclusivity tests ───────────────────────────────────────────
//
// These tests exercise the full ScriptingSystem::run path so that component
// mutations on the World are verified — not just the steer_buf in the context.
//
// Helper: build a minimal World+entity with a ScriptRunner wired to `source`.
fn make_world_with_script(source: &str) -> (World, Entity, ScriptingSystem) {
    let mut world = World::new();
    let mut scripts = ScriptRegistry::default();
    let handle = scripts.load_script_inline(format!("inline::{source}"), source);
    world.insert_resource(scripts);
    let e = world.spawn();
    world.add_component(
        e,
        Transform {
            position: Vec2::ZERO,
            scale: Vec2::ONE,
            rotation: 0.0,
            z: 0.0,
        },
    );
    world.add_component(e, ScriptRunner::new(handle));
    let sys = ScriptingSystem::new();
    (world, e, sys)
}

/// (a) wander-then-arrive: after a frame with wander() followed by arrive_at() via
/// two separate script runs (simulating a previous-frame Wander + this-frame Arrive),
/// only Arrive should remain and no Wander component should be on the entity.
#[test]
fn steering_exclusivity_wander_then_arrive_removes_wander() {
    // First frame: entity runs wander() → Wander component added
    let wander_src = "fn on_update(dt) { wander(90.0, 1.5); }";
    let (mut world, e, mut sys) = make_world_with_script(wander_src);
    sys.run(&mut world, 0.016);
    assert!(
        world.get::<Wander>(e).is_some(),
        "Wander component should be present after wander() script"
    );

    // Second frame: swap to arrive_at() script
    // Simulate switching by overwriting the ScriptRunner with an arrive script.
    let mut scripts = world.remove_resource::<ScriptRegistry>().unwrap();
    let arrive_handle = scripts.load_script_inline(
        "inline::arrive",
        "fn on_update(dt) { arrive_at(500.0, 300.0, 120.0, 60.0, 8.0); }",
    );
    world.insert_resource(scripts);
    if let Some(runner) = world.get_mut::<ScriptRunner>(e) {
        runner.script = arrive_handle;
        runner.started = false;
    }
    sys.run(&mut world, 0.016);

    assert!(
        world.get::<Arrive>(e).is_some(),
        "Arrive component should be present after arrive_at() script"
    );
    assert!(
        world.get::<Wander>(e).is_none(),
        "Wander component must be removed when arrive_at() is called"
    );
    assert!(world.get::<Seek>(e).is_none(), "Seek must not be present");
    assert!(world.get::<Flee>(e).is_none(), "Flee must not be present");
}

/// (b) arrive-then-seek: after an Arrive frame, switching to seek_target() removes Arrive.
#[test]
fn steering_exclusivity_arrive_then_seek_removes_arrive() {
    // First frame: arrive_at()
    let (mut world, e, mut sys) =
        make_world_with_script("fn on_update(dt) { arrive_at(100.0, 0.0, 80.0, 40.0, 5.0); }");
    sys.run(&mut world, 0.016);
    assert!(
        world.get::<Arrive>(e).is_some(),
        "Arrive should be set after first frame"
    );

    // Second frame: seek_target()
    let mut scripts = world.remove_resource::<ScriptRegistry>().unwrap();
    let seek_handle = scripts.load_script_inline(
        "inline::seek",
        "fn on_update(dt) { seek_target(200.0, 150.0, 100.0); }",
    );
    world.insert_resource(scripts);
    if let Some(runner) = world.get_mut::<ScriptRunner>(e) {
        runner.script = seek_handle;
        runner.started = false;
    }
    sys.run(&mut world, 0.016);

    assert!(
        world.get::<Seek>(e).is_some(),
        "Seek should be present after seek_target()"
    );
    assert!(
        world.get::<Arrive>(e).is_none(),
        "Arrive must be removed when seek_target() takes over"
    );
    assert!(
        world.get::<Wander>(e).is_none(),
        "Wander must not be present"
    );
    assert!(world.get::<Flee>(e).is_none(), "Flee must not be present");
}

/// (c) stop_steering removes all steering components and the entity stays stopped.
/// On the frame after stop_steering() the entity must have no Seek/Flee/Arrive/Wander
/// and SteeringVelocity must be zero.
#[test]
fn steering_exclusivity_stop_clears_all_and_stays_stopped() {
    // Frame 1: wander() → Wander + SteeringVelocity added
    let (mut world, e, mut sys) = make_world_with_script("fn on_update(dt) { wander(90.0, 1.5); }");
    sys.run(&mut world, 0.016);
    assert!(
        world.get::<Wander>(e).is_some(),
        "Wander present after frame 1"
    );

    // Frame 2: stop_steering()
    let mut scripts = world.remove_resource::<ScriptRegistry>().unwrap();
    let stop_handle =
        scripts.load_script_inline("inline::stop", "fn on_update(dt) { stop_steering(); }");
    world.insert_resource(scripts);
    if let Some(runner) = world.get_mut::<ScriptRunner>(e) {
        runner.script = stop_handle;
        runner.started = false;
    }
    sys.run(&mut world, 0.016);

    assert!(world.get::<Seek>(e).is_none(), "Seek absent after stop");
    assert!(world.get::<Flee>(e).is_none(), "Flee absent after stop");
    assert!(world.get::<Arrive>(e).is_none(), "Arrive absent after stop");
    assert!(world.get::<Wander>(e).is_none(), "Wander absent after stop");
    if let Some(sv) = world.get::<SteeringVelocity>(e) {
        assert!(
            sv.velocity.length_squared() < 1e-8,
            "SteeringVelocity must be zeroed by stop_steering()"
        );
    }

    // Frame 3: no steering call — entity should remain stopped (no components re-fire).
    sys.run(&mut world, 0.016);
    assert!(
        world.get::<Wander>(e).is_none(),
        "Wander stays absent on frame 3 (no re-apply)"
    );
    if let Some(sv) = world.get::<SteeringVelocity>(e) {
        assert!(
            sv.velocity.length_squared() < 1e-8,
            "SteeringVelocity stays zero on frame 3"
        );
    }
}

/// (d) wander-then-wander: re-calling wander() preserves existing timer/current_dir.
#[test]
fn steering_wander_reapply_preserves_timer_and_dir() {
    let (mut world, e, mut sys) = make_world_with_script("fn on_update(dt) { wander(90.0, 1.5); }");

    // Frame 1: Wander added fresh.
    sys.run(&mut world, 0.016);
    // Manually advance timer to a non-zero state to detect preservation.
    if let Some(w) = world.get_mut::<Wander>(e) {
        w.timer = 0.7;
        w.current_dir = Vec2::new(0.5, 0.866);
    }

    // Frame 2: same wander() call; timer/dir must survive.
    sys.run(&mut world, 0.016);

    let w = world
        .get::<Wander>(e)
        .expect("Wander must still be present after re-apply");
    // Timer is ticked by SteeringSystem (not running here), so it should still be ≈ 0.7
    // (ScriptingSystem only calls add_component which preserves the existing value via
    // the merge-on-reapply path).
    assert!(
        w.timer > 0.5,
        "timer should be preserved (~0.7), got {}",
        w.timer
    );
    assert!(
        (w.current_dir - Vec2::new(0.5, 0.866)).length() < 1e-3,
        "current_dir should be preserved, got {:?}",
        w.current_dir
    );
}

/// Option B: per-frame `let` bindings in `on_update` must NOT grow the persistent scope
/// across frames (the scope is rewound to its 5-var transform baseline each frame), and
/// the transform round-trip must still work after the rewind.
#[test]
fn script_scope_does_not_grow_across_frames() {
    let src = "fn on_update(dt) { let tmp = dt + 1.0; x = x + 1.0; }";
    let (mut world, e, mut sys) = make_world_with_script(src);

    sys.run(&mut world, 0.016);
    let len_after_1 = world.get::<ScriptRunner>(e).unwrap().scope_len();
    let x1 = world.get::<Transform>(e).unwrap().position.x;

    for _ in 0..50 {
        sys.run(&mut world, 0.016);
    }
    let len_after_51 = world.get::<ScriptRunner>(e).unwrap().scope_len();
    let x51 = world.get::<Transform>(e).unwrap().position.x;

    // Scope stays at the 5-var transform baseline — no per-frame `let` accumulation.
    assert_eq!(
        len_after_1, 5,
        "scope should be the 5 transform vars after frame 1"
    );
    assert_eq!(
        len_after_51, len_after_1,
        "scope must not grow across frames"
    );
    // Transform round-trip survives the rewind: x advances exactly once per frame.
    assert!(
        (x1 - 1.0).abs() < 1e-6,
        "x should be 1 after 1 frame, got {x1}"
    );
    assert!(
        (x51 - 51.0).abs() < 1e-6,
        "x should be 51 after 51 frames, got {x51}"
    );
}

// ─── Group 7 review rows ────────────────────────────────────────────────────────────

fn bb_int(world: &World, e: Entity, key: &str) -> Option<i32> {
    world.get::<crate::behavior::Blackboard>(e)?.get_int(key)
}

#[test]
fn top_level_statements_run_once_not_every_frame() {
    // rhai's `call_fn` re-evaluates the AST's top level before every call by default; a
    // top-level `spawn_entity()` then spawned once per frame (plus once more for on_start).
    let (mut world, e, mut sys) =
        make_world_with_script("spawn_entity();\nfn on_start() {}\nfn on_update(dt) {}");
    for _ in 0..3 {
        sys.run(&mut world, 0.016);
    }
    let probe = world.spawn();
    assert_eq!(
        probe.index(),
        e.index() + 2,
        "top level must spawn exactly one entity across 3 frames"
    );
}

#[test]
fn top_level_runs_without_lifecycle_functions() {
    // A script with only top-level code still runs it once.
    let (mut world, e, mut sys) = make_world_with_script("bb_set_int(\"ran\", 1);");
    sys.run(&mut world, 0.016);
    assert_eq!(bb_int(&world, e, "ran"), Some(1));
}

/// What the compiled script evaluates to (`None` for an empty / non-int script).
fn eval_int(ast: &rhai::AST) -> Option<i64> {
    ScriptingSystem::new().engine.eval_ast::<i64>(ast).ok()
}

#[test]
fn compile_honours_scripting_limits_expr_depth() {
    // Default `ScriptingLimits::max_expr_depth` is 128; rhai's own parser default is 32 (each
    // parenthesis costs two levels: measured max 15 nested parens at the default, 63 at 128).
    // 40 nested parentheses must compile under the configured limit.
    let depth = 40;
    let src = format!("{}1{}", "(".repeat(depth), ")".repeat(depth));
    let mut scripts = ScriptRegistry::default();
    let key = "inline::deep_expr_ok";
    let h = scripts.load_script_inline(key, &src);
    let asset = scripts.get_script_by_id(h.id()).unwrap();
    assert!(
        eval_int(&asset.ast) == Some(1),
        "a depth-{depth} expression compiled to an empty script"
    );
    assert!(!crate::asset_path::asset_failures()
        .iter()
        .any(|f| f.path == key));
}

#[test]
fn compile_failure_is_recorded_not_silent() {
    let mut scripts = ScriptRegistry::default();
    scripts.set_limits(ScriptingLimits {
        max_expr_depth: 8,
        ..ScriptingLimits::default()
    });
    let key = "inline::deep_expr_too_deep";
    let src = format!("{}1{}", "(".repeat(40), ")".repeat(40));
    let h = scripts.load_script_inline(key, &src);
    assert_eq!(
        eval_int(&scripts.get_script_by_id(h.id()).unwrap().ast),
        None
    );
    assert!(
        crate::asset_path::asset_failures()
            .iter()
            .any(|f| f.path == key && f.error.contains("compile failed")),
        "compile failure was not recorded"
    );
}

#[test]
fn bb_set_int_out_of_range_is_an_error_not_a_wrap() {
    let (mut world, e, mut sys) = make_world_with_script(
        "fn on_update(dt) { bb_set_int(\"ok\", 7); bb_set_int(\"hp\", 3000000000); }",
    );
    sys.run(&mut world, 0.016);
    assert_eq!(bb_int(&world, e, "ok"), Some(7));
    assert_eq!(
        bb_int(&world, e, "hp"),
        None,
        "3_000_000_000 must not be stored (it wraps to a negative i32)"
    );
}

#[test]
fn bb_set_float_out_of_range_is_an_error_not_infinity() {
    let (mut world, e, mut sys) =
        make_world_with_script("fn on_update(dt) { bb_set_float(\"big\", 1e300); }");
    sys.run(&mut world, 0.016);
    let got = world
        .get::<crate::behavior::Blackboard>(e)
        .and_then(|bb| bb.get_float("big"));
    assert_eq!(got, None, "1e300 must not be stored as f32 infinity");
}

#[test]
fn failed_on_start_is_retried_and_blocks_update() {
    // on_start throws until the blackboard says otherwise; on_update must not run before a
    // successful start, and the start must be retried.
    let (mut world, e, mut sys) = make_world_with_script(
        r#"
        fn on_start() {
            if !bb_get_bool("allow") { throw "not yet"; }
            bb_set_int("starts", bb_get_int("starts") + 1);
        }
        fn on_update(dt) { bb_set_int("updates", bb_get_int("updates") + 1); }
        "#,
    );
    sys.run(&mut world, 0.016);
    sys.run(&mut world, 0.016);
    assert_eq!(
        bb_int(&world, e, "updates"),
        None,
        "on_update ran after a failed start"
    );
    assert!(!world.get::<ScriptRunner>(e).unwrap().started);
    world
        .get_mut::<crate::behavior::Blackboard>(e)
        .map(|bb| bb.set_bool("allow", true))
        .unwrap_or_else(|| {
            let mut bb = crate::behavior::Blackboard::new();
            bb.set_bool("allow", true);
            world.add_component(e, bb);
        });
    sys.run(&mut world, 0.016);
    assert_eq!(
        bb_int(&world, e, "starts"),
        Some(1),
        "on_start was not retried"
    );
    assert_eq!(bb_int(&world, e, "updates"), Some(1));
}

#[test]
fn hot_reload_restarts_the_runner() {
    let src = "fn on_start() { bb_set_int(\"v\", 1); }";
    let key = format!("inline::{src}");
    let (mut world, e, mut sys) = make_world_with_script(src);
    sys.run(&mut world, 0.016);
    assert_eq!(bb_int(&world, e, "v"), Some(1));
    world
        .resource_mut::<ScriptRegistry>()
        .unwrap()
        .reload_inline(&key, "fn on_start() { bb_set_int(\"v\", 2); }");
    sys.run(&mut world, 0.016);
    assert_eq!(
        bb_int(&world, e, "v"),
        Some(2),
        "on_start did not run against the reloaded script"
    );
}

// ─── Codex pass 1 ───────────────────────────────────────────────────────────────────

fn x_of(world: &World, e: Entity) -> f32 {
    world.get::<Transform>(e).unwrap().position.x
}

#[test]
fn top_level_variable_persists_into_callbacks_across_frames() {
    let (mut world, e, mut sys) =
        make_world_with_script("let speed = 5.0;\nfn on_update(dt) { x += speed * dt; }");
    for _ in 0..3 {
        sys.run(&mut world, 1.0);
    }
    assert_eq!(
        x_of(&world, e),
        15.0,
        "top-level `speed` was lost after frame 1"
    );
}

#[test]
fn top_level_const_is_visible_in_callbacks_across_frames() {
    let (mut world, e, mut sys) =
        make_world_with_script("const K = 2.0;\nfn on_update(dt) { x += K; }");
    for _ in 0..3 {
        sys.run(&mut world, 1.0);
    }
    assert_eq!(x_of(&world, e), 6.0);
}

/// A helper module on disk, resolved by the engine's default `FileModuleResolver`.
/// `test` names the directory so parallel tests never share (and race on) one file.
fn helper_module(test: &str) -> String {
    let dir = std::env::temp_dir().join(format!("skeleton_rhai_{}_{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("helpers.rhai");
    std::fs::write(&path, "fn step() { 4.0 }").unwrap();
    path.with_extension("").to_string_lossy().replace('\\', "/")
}

#[test]
fn import_inside_a_callback_works_across_frames() {
    let module = helper_module("import_inside");
    let src = format!("fn on_update(dt) {{ import \"{module}\" as h; x += h::step(); }}");
    let (mut world, e, mut sys) = make_world_with_script(&src);
    for _ in 0..3 {
        sys.run(&mut world, 1.0);
    }
    assert_eq!(x_of(&world, e), 12.0);
}

#[test]
fn top_level_import_in_a_callback_fails_loudly_with_a_hint() {
    // rhai 1.25 builds fresh global state per `call_fn`, so a top-level import cannot reach a
    // callback once the top level stops re-running every call. The failure must say so.
    let module = helper_module("top_level_import");
    let src = format!("import \"{module}\" as h;\nfn on_update(dt) {{ x += h::step(); }}");
    let sys = ScriptingSystem::new();
    let ast = sys.engine.compile(&src).unwrap();
    let mut scope = Scope::new();
    scope.push("x", 0.0_f64);
    let err = super::execution::call_callback(&sys.engine, &mut scope, &ast, "on_update", (1.0,))
        .expect_err("h:: must be unbound inside the callback");
    assert!(err.contains("move the `import` into the function"), "{err}");
}

#[test]
fn error_inside_on_start_is_not_mistaken_for_a_missing_on_start() {
    let (mut world, e, mut sys) = make_world_with_script(
        "fn on_start() { on_start_missing(); }\nfn on_update(dt) { bb_set_int(\"u\", 1); }",
    );
    sys.run(&mut world, 0.016);
    assert!(!world.get::<ScriptRunner>(e).unwrap().started);
    assert_eq!(
        bb_int(&world, e, "u"),
        None,
        "on_update ran after on_start failed"
    );
}

#[test]
fn failing_start_warns_once_per_revision() {
    let src = "fn on_start() { throw \"no\"; }";
    let key = format!("inline::{src}");
    let (mut world, e, mut sys) = make_world_with_script(src);
    for _ in 0..5 {
        sys.run(&mut world, 0.016);
    }
    assert_eq!(world.get::<ScriptRunner>(e).unwrap().start_warnings, 1);
    world
        .resource_mut::<ScriptRegistry>()
        .unwrap()
        .reload_inline(&key, "fn on_start() { throw \"still no\"; }");
    for _ in 0..5 {
        sys.run(&mut world, 0.016);
    }
    assert_eq!(world.get::<ScriptRunner>(e).unwrap().start_warnings, 2);
}

// ─── Codex pass 2 ───────────────────────────────────────────────────────────────────

#[test]
fn top_level_const_of_a_transport_name_does_not_panic_the_host() {
    for name in ["x", "y", "rot", "sx", "sy"] {
        let src = format!("const {name} = 5.0;\nfn on_update(dt) {{ bb_set_int(\"u\", 1); }}");
        let (mut world, e, mut sys) = make_world_with_script(&src);
        for _ in 0..3 {
            sys.run(&mut world, 1.0); // used to panic in Scope::set_value on frame 2
        }
        assert!(
            !world.get::<ScriptRunner>(e).unwrap().started,
            "const {name} must be rejected as a start error"
        );
        assert_eq!(bb_int(&world, e, "u"), None);
    }
}

#[test]
fn top_level_let_of_a_transport_name_initialises_the_transform() {
    let (mut world, e, mut sys) =
        make_world_with_script("let x = 10.0;\nfn on_update(dt) { x += 1.0; }");
    for _ in 0..3 {
        sys.run(&mut world, 1.0);
    }
    assert_eq!(x_of(&world, e), 13.0);
}

#[test]
fn hot_reload_drops_old_startup_bindings_before_syncing_transforms() {
    let src = "let x = 10.0;\nfn on_update(dt) { x += 1.0; }";
    let key = format!("inline::{src}");
    let (mut world, e, mut sys) = make_world_with_script(src);
    sys.run(&mut world, 1.0);
    assert_eq!(x_of(&world, e), 11.0);
    world
        .resource_mut::<ScriptRegistry>()
        .unwrap()
        .reload_inline(&key, "fn on_update(dt) { x += 1.0; }");
    sys.run(&mut world, 1.0);
    assert_eq!(x_of(&world, e), 12.0, "x restored a stale transport value");
    assert_eq!(
        world.get::<ScriptRunner>(e).unwrap().scope_len(),
        5,
        "the old start's `let x` survived the reload"
    );
}

#[test]
fn global_qualified_top_level_const_fails_with_a_hint() {
    let sys = ScriptingSystem::new();
    let ast = sys
        .engine
        .compile("const K = 2.0;\nfn on_update(dt) { x += global::K; }")
        .unwrap();
    let mut scope = Scope::new();
    scope.push("x", 0.0_f64);
    sys.engine.run_ast_with_scope(&mut scope, &ast).unwrap(); // the one-time top level
    let err = super::execution::call_callback(&sys.engine, &mut scope, &ast, "on_update", (1.0,))
        .expect_err("global::K is not carried into callbacks");
    assert!(
        err.contains("refer to the constant by its plain name"),
        "{err}"
    );
}

#[test]
fn reload_that_adds_on_update_refreshes_the_cached_callbacks() {
    let src = "fn on_start() {}";
    let key = format!("inline::{src}");
    let (mut world, e, mut sys) = make_world_with_script(src);
    sys.run(&mut world, 1.0);
    world
        .resource_mut::<ScriptRegistry>()
        .unwrap()
        .reload_inline(&key, "fn on_update(dt) { x += 1.0; }");
    sys.run(&mut world, 1.0);
    sys.run(&mut world, 1.0);
    assert_eq!(x_of(&world, e), 2.0);
}

#[test]
fn callback_discovery_runs_once_per_revision_even_while_start_fails() {
    let src = "fn on_start() { throw \"no\"; }";
    let key = format!("inline::{src}");
    let (mut world, e, mut sys) = make_world_with_script(src);
    for _ in 0..5 {
        sys.run(&mut world, 0.016);
    }
    assert_eq!(world.get::<ScriptRunner>(e).unwrap().discoveries, 1);
    world
        .resource_mut::<ScriptRegistry>()
        .unwrap()
        .reload_inline(&key, "fn on_start() { throw \"still\"; }");
    for _ in 0..5 {
        sys.run(&mut world, 0.016);
    }
    assert_eq!(world.get::<ScriptRunner>(e).unwrap().discoveries, 2);
}
