use std::collections::HashMap;
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;
#[cfg(target_arch = "wasm32")]
use web_time::Instant;

mod assets;
mod core_resources;
mod editor;
mod egui_pass;
/// Headless rendering — render frames to an offscreen target and read them back with no window
/// or display (works with the monitor off/asleep/locked). Backs `App::save_screenshot_headless`.
#[cfg(not(target_arch = "wasm32"))]
mod headless;
mod render;
mod render_state;
mod scenes;
mod schedule;
mod window;

pub use schedule::{ScheduleErrorPolicy, SystemPanicPolicy};

use editor::EditorState;
#[cfg(test)]
use egui_pass::paint_jobs_contain_callbacks;
use render_state::RenderState;

// WASM: GPU init is async (WebGPU Promise-based), so we use thread_local to pass the result.
#[cfg(target_arch = "wasm32")]
thread_local! {
    static PENDING_GPU: std::cell::RefCell<Option<(
        crate::renderer::GpuContext,
        Arc<winit::window::Window>,
    )>> = const { std::cell::RefCell::new(None) };
}

use glam::Vec2;
use winit::window::Window;

use crate::{
    asset::{AssetServer, Handle, ImageAsset},
    camera::Camera,
    debug_ui::DebugUi,
    ecs::{Entity, Events, System, World},
    hierarchy::HierarchySystem,
    input::{GamepadState, InputState, TouchState},
    prefab::Tag,
    reflect::ReflectValue,
    renderer::{GpuContext, SpriteRenderer, TextRenderer},
    resources::{
        DesignResolution, DisplayScaleFactor, Letterbox, LoadProgress, ViewportSize, WindowConfig,
        WindowMode, WindowOptions,
    },
    scene::{Scene, SceneChange, SceneCmd},
};

type EventHook = Box<dyn Fn(&mut World)>;
#[cfg(not(target_arch = "wasm32"))]
type ComponentFactory = Box<dyn Fn(&mut World, Entity) + Send + Sync>;
type OffscreenRenderInfo = (
    String,
    crate::camera::Camera,
    u32, // rt_w
    u32, // rt_h
    wgpu::TextureView,
    Arc<wgpu::BindGroup>,
    u32,                 // layer_mask
    Option<[f64; 4]>,    // clear_color
    wgpu::TextureFormat, // rt format (HDR/linear render targets render with a matching pipeline)
);

// WASM: the logical (CSS) canvas size, captured from the authored `<canvas>` width/height
// attributes in `finish_init`. The drawing buffer is this × devicePixelRatio (uniform, capped so
// neither axis exceeds WebGL2's 2048 limit) for a crisp Retina render, while the CSS display box
// stays at the logical size. The per-frame viewport math (`schedule.rs`) divides the buffer by
// `buffer / logical` to recover the logical viewport. Stored here rather than read from
// `WindowConfig` because a scene transition (`World` reset) can revert `WindowConfig` to its
// default, whereas the canvas attributes are stable.
#[cfg(target_arch = "wasm32")]
thread_local! {
    pub(crate) static WASM_LOGICAL_SIZE: std::cell::Cell<(u32, u32)> =
        const { std::cell::Cell::new((0, 0)) };
}

/// Engine entry point.
///
/// # Usage
/// ```rust,no_run
/// # use engine::App;
/// let mut app = App::new();
/// app.world.spawn();
/// // app.add_system(MySystem);
/// app.run();
/// ```
pub struct App {
    /// ECS world (entities, components, resources).
    pub world: World,

    systems: Vec<Box<dyn System>>,
    /// Per-system label/order/group metadata. Kept in parallel with `systems` by index.
    system_meta: Vec<crate::ecs::schedule::SystemConfig>,
    /// Number of systems at the **tail** of `systems` that are permanent engine built-ins.
    ///
    /// These systems are registered by `App::new()` and survive scene transitions
    /// (`SceneCmd::Replace`). Scene systems occupy `systems[..systems.len() - builtin_tail_count]`;
    /// built-ins occupy `systems[systems.len() - builtin_tail_count..]`.
    ///
    /// Currently always 1: `HierarchySystem` is the only engine-forced built-in.
    builtin_tail_count: usize,
    /// Per-frame scratch: `(system index, name, microseconds)` for the profiler.
    timings: Vec<(usize, &'static str, u64)>,
    /// Execution order computed by `compute_order` (list of indices).
    exec_order: Vec<usize>,
    /// True when `system_meta` has changed — triggers a recompute on the next frame.
    schedule_dirty: bool,
    /// Disabled SystemSet labels. Systems belonging to a disabled set are skipped.
    disabled_sets: std::collections::HashSet<crate::ecs::schedule::SystemLabel>,
    /// Set of system indices disabled by a panic. Those systems are skipped in subsequent frames.
    panicked_systems: std::collections::HashSet<usize>,
    /// Policy for handling cyclic schedule dependencies.
    schedule_error_policy: ScheduleErrorPolicy,
    /// Policy for handling system panics.
    system_panic_policy: SystemPanicPolicy,
    /// (scene, number of systems registered by that scene). Used to restore systems on Push/Pop.
    /// Each entry's token marks the systems it registered (`SystemConfig::owner`).
    scene_stack: Vec<(Box<dyn Scene>, u64)>,
    /// The next scene token; `0` is reserved for systems the App registered.
    next_scene_token: u64,
    window: Option<Arc<Window>>,
    gpu: Option<GpuContext>,
    render: RenderState,
    last_frame: Option<Instant>,
    /// The `dt` scene systems got in the last [`update`](Self::update): scaled by `TimeScale`,
    /// `0.0` while the editor is paused. The render stage advances GPU particles by it.
    last_scene_dt: f32,
    /// Next scheduled frame time. The native event loop uses `ControlFlow::WaitUntil`
    /// to sleep until this instant, requesting a redraw when it is due. This yields the
    /// macOS main run loop idle time between frames (smooth window drag + prompt input)
    /// instead of busy-spinning under `ControlFlow::Poll`. wasm is unaffected (rAF-driven).
    #[cfg(not(target_arch = "wasm32"))]
    next_frame: Option<Instant>,
    /// Target interval between rendered frames, derived from the monitor refresh rate at
    /// init (fallback 60 Hz). Frames are still vsync-paced by `AutoVsync`; this only bounds
    /// the redraw-request cadence so the loop doesn't spin.
    #[cfg(not(target_arch = "wasm32"))]
    frame_interval: Duration,
    /// Texture paths registered before GPU init. Actually loaded in `resumed()`.
    pending_textures: Vec<String>,
    /// Async image keys counted in `LoadProgress.total` and not yet completed. A key is counted
    /// once however often it is requested, and only while it is actually loading, so `loaded`
    /// can reach `total`. Cleared with `LoadProgress` on a scene reset.
    load_progress_pending: std::collections::HashSet<String>,
    /// Non-sRGB pixel-format overrides for `pending_textures`, keyed by the registered
    /// path. Absent = the default `Rgba8UnormSrgb`. Set via `load_image_with_format`.
    pending_texture_formats: std::collections::HashMap<String, wgpu::TextureFormat>,
    /// Render target info registered before GPU init. Actually created in `finish_init()`.
    /// The optional format is the caller's chosen pixel format; `None` = inherit the surface format
    /// (not known until GPU init). The `FilterMode` is the sampler filter used when the RT is
    /// displayed.
    pending_render_targets: Vec<(
        String,
        u32,
        u32,
        Option<wgpu::TextureFormat>,
        wgpu::FilterMode,
    )>,
    /// Closures that drain event queues at the end of each frame.
    event_flushers: Vec<EventHook>,
    /// Closures that re-insert event resources on `reload_scene`.
    event_initializers: Vec<EventHook>,
    /// Closures that re-apply game-side world registrations (reflect, clone, serde components)
    /// after a scene Replace resets the World. Scene Replace calls `World::new()`, which
    /// discards all per-type metadata stored on the old world; replaying these thunks
    /// restores `register_editable_component` / `register_serde_component` registrations.
    world_registrars: Vec<EventHook>,
    /// Resource types to preserve across scene transitions (World reset) via `register_persistent`.
    persistent_resources: Vec<std::any::TypeId>,
    /// gilrs gamepad context. None if initialization failed (runs without gamepad).
    #[cfg(not(target_arch = "wasm32"))]
    gilrs: Option<gilrs::Gilrs>,
    /// Guard flag: set to `true` the first time `step_frame` runs in a given winit
    /// event-loop iteration. Reset in `about_to_wait` at the start of each new
    /// iteration. Prevents both `Resized` and `RedrawRequested` from calling
    /// `step_frame` in the same iteration (double-stepping physics/tween/timer).
    stepped_this_iteration: bool,
    /// All editor/inspector-only state grouped for clean fork extraction.
    editor: EditorState,
    /// Registered hot-reload forwarders. Each entry is a monomorphized fn that calls
    /// `HotReloadable::reload_path` on one resource type. Populated by
    /// [`App::register_hot_reloadable`] and the three built-in auto-registrations in
    /// `App::new`. Native-only — hot reload is not supported on wasm.
    #[cfg(not(target_arch = "wasm32"))]
    hot_reload_forwarders: Vec<fn(&mut crate::ecs::World, &[String])>,
}

impl App {
    fn insert_core_resources(world: &mut World) {
        core_resources::insert_core_resources(world);
    }

    fn register_core_component_metadata(world: &mut World) {
        core_resources::register_core_component_metadata(world);
    }

    pub fn new() -> Self {
        // gilrs (IOKit-HID) can't read modern Xbox/PS5 pads on macOS — Apple's GameController
        // framework claims them. macOS uses the GameController backend (`input::gamepad_macos`,
        // polled in `about_to_wait`) instead, so gilrs is left uninitialized there.
        #[cfg(all(not(target_arch = "wasm32"), not(target_os = "macos")))]
        let gilrs = crate::input::new_gilrs();
        #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
        let gilrs: Option<gilrs::Gilrs> = None;
        let mut world = World::new();
        Self::insert_core_resources(&mut world);
        Self::register_core_component_metadata(&mut world);

        // Pads plugged in before start get no `Connected` event, so give them slots now.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(state) = world.resource_mut::<GamepadState>() {
            state.seed_pads(crate::input::startup_pads(gilrs.as_ref()));
        }

        // EditorState::new() (native) registers default component removers; wasm only
        // has Default (no native-only fields).
        #[cfg(not(target_arch = "wasm32"))]
        let editor_state = EditorState::new();
        #[cfg(target_arch = "wasm32")]
        let editor_state = EditorState::default();

        // Single struct literal covering both targets.  Fields that exist only on
        // native (lighting/fade/gilrs/…) are gated with #[cfg]; the cfg on the struct
        // field definition ensures the field is absent on wasm, so this compiles on
        // both targets without duplication.
        // `mut` is needed on native for register_default_components(); wasm doesn't use it.
        #[allow(unused_mut)]
        let mut app = Self {
            world,
            systems: Vec::new(),
            system_meta: Vec::new(),
            builtin_tail_count: 0,
            timings: Vec::new(),
            exec_order: Vec::new(),
            schedule_dirty: true,
            disabled_sets: std::collections::HashSet::new(),
            panicked_systems: std::collections::HashSet::new(),
            schedule_error_policy: ScheduleErrorPolicy::default(),
            system_panic_policy: SystemPanicPolicy::default(),
            scene_stack: Vec::new(),
            next_scene_token: 1,
            window: None,
            gpu: None,
            render: RenderState::new(),
            last_frame: None,
            last_scene_dt: 0.0,
            #[cfg(not(target_arch = "wasm32"))]
            next_frame: None,
            #[cfg(not(target_arch = "wasm32"))]
            frame_interval: Duration::from_secs_f64(1.0 / 60.0),
            pending_textures: Vec::new(),
            load_progress_pending: std::collections::HashSet::new(),
            pending_texture_formats: std::collections::HashMap::new(),
            pending_render_targets: Vec::new(),
            event_flushers: Vec::new(),
            event_initializers: Vec::new(),
            world_registrars: Vec::new(),
            // A styled SceneTransition must survive the mid-transition scene Replace so the reveal
            // half still renders after the swap (see `App::transition_to_scene`).
            persistent_resources: vec![std::any::TypeId::of::<
                crate::scene_transition::SceneTransition,
            >()],
            #[cfg(not(target_arch = "wasm32"))]
            gilrs,
            stepped_this_iteration: false,
            editor: editor_state,
            #[cfg(not(target_arch = "wasm32"))]
            hot_reload_forwarders: Vec::new(),
        };
        #[cfg(not(target_arch = "wasm32"))]
        app.register_default_components();

        // Auto-register the four built-in hot-reloadable registries.
        #[cfg(not(target_arch = "wasm32"))]
        {
            app.register_hot_reloadable::<crate::scripting::ScriptRegistry>();
            app.register_hot_reloadable::<crate::data_table::DataTableRegistry>();
            app.register_hot_reloadable::<crate::animation::clip_set::AnimationClipRegistry>();
            app.register_hot_reloadable::<crate::particle::ParticleConfigRegistry>();
            app.register_hot_reloadable::<crate::dialogue::DialogueRegistry>();
            app.register_hot_reloadable::<crate::trigger_zone::TriggerZoneRegistry>();
            app.register_hot_reloadable::<crate::zone_effect::ZoneEffectRegistry>();
            app.register_hot_reloadable::<crate::anim_effect::AnimEffectRegistry>();
        }

        // Register HierarchySystem as the one permanent tail built-in.
        //
        // The tail design: built-in systems live at the *end* of `self.systems`.
        // `builtin_tail_count` tells the engine how many trailing entries are permanent
        // (i.e. survive `SceneCmd::Replace`).  `add_system` / `add_system_labeled` and
        // `SystemRegistrar` all insert *before* the tail so the tail indices stay highest.
        // Kahn's algorithm breaks ties by lowest index, which means unconstrained user
        // systems (smaller indices) run before HierarchySystem (largest index) by default.
        // A user system that explicitly declares `.after(HierarchySystem::LABEL)` is placed
        // after it by the topological sort, so it sees the freshly-propagated GlobalTransforms.
        app.systems.push(Box::new(HierarchySystem::default()));
        app.system_meta
            .push(crate::ecs::schedule::SystemConfig::new().label(HierarchySystem::LABEL));
        app.builtin_tail_count = 1;
        app.schedule_dirty = true;

        // The text measurer is lazily built (its FontSystem scans system fonts), but once a
        // game has paid for it a scene change must not throw it away and re-pay on the next
        // measurement. Registering the type is free when the resource never exists.
        app.register_persistent::<crate::text_measure::TextMeasurer>();

        // `WindowConfig` is set-up configuration, not scene state: a game inserts it once before
        // `run()` and never again. Without this it was wiped by the `World` reset on the FIRST
        // scene enter and silently replaced by `WindowConfig::default()`, so any `Scene`-based
        // game lost its `clear_color` (read per frame) and `save_screenshot_headless` /
        // `ENGINE_CAPTURE` captured at the default 1280x720 instead of the game's own size.
        // The engine had already routed around this twice rather than fixing it — see the
        // `WASM_LOGICAL_SIZE` comment above and `schedule.rs`'s "unlike WindowConfig".
        app.register_persistent::<crate::resources::WindowConfig>();

        // The rest of the same family, found by auditing every resource `insert_core_resources`
        // inserts (plus the engine-defined config types a game inserts itself) against the
        // `docs/PATTERNS.md` scene-state-vs-session-state test. Each is engine-defined
        // configuration that engine code only ever *reads* — no production path mutates one — so
        // without this each was silently reverted to its default by the `World` reset on the first
        // scene enter, exactly as `WindowConfig` was. Registering a type is free when the resource
        // never exists (`reload_scene` skips absent ones), which is what lets the four types the
        // engine does not insert itself be covered by the same one-liner.
        //
        // `TimeScale` is deliberately excluded: it is a live gameplay effect (hit-stop, slow-mo)
        // that games drive moment-to-moment, so a frozen or slowed *old* scene leaking into the
        // next one would be the worse bug. Resetting it to 1.0 per scene is correct.
        app.register_persistent::<crate::ui::FocusRingStyle>();
        app.register_persistent::<crate::ui::StickNavConfig>();
        app.register_persistent::<crate::resources::FrameConfig>();
        #[cfg(not(target_arch = "wasm32"))]
        app.register_persistent::<crate::physics::PhysicsTimestep>();
        // Not engine-inserted, but engine-read every frame — and losing this one does not revert a
        // value, it silently switches letterboxing off and stretches a fixed-aspect layout.
        app.register_persistent::<crate::resources::DesignResolution>();
        app.register_persistent::<crate::resources::WindowOptions>();
        app.register_persistent::<crate::resources::LightingConfig>();
        app.register_persistent::<crate::dialogue::DialogueStyle>();

        // `Audio` is the one member of this list the engine *drives* rather than reads —
        // `AudioFacadeSystem` pumps it every frame — and it owns an OS output device instead of a
        // value. That is why it sat outside the audit's line ("engine-defined config engine code
        // only ever reads") and stayed the game's job for several releases. The v0.139.1 audit
        // settled it the other way: seven config types were being dropped the same way and four of
        // them are game-inserted, so *who inserts it* was never the distinction. A device handle is
        // the textbook session state `docs/PATTERNS.md` already tells games to register, and the
        // failure mode is the worst in the family — losing this one does not revert a value, it
        // takes the output device with it. Audio then dies silently, and a game that clocks itself
        // off `Audio::bands()` (the since-deleted `beat_crawler` example) stops progressing at all.
        app.register_persistent::<crate::audio_facade::Audio>();

        // `RenderCapabilities` describes the live GPU, which a scene change does not replace. It is
        // inserted once at GPU init and never again, so the first `Replace` used to drop it and
        // every later scene read "no capabilities" from a device that still had them.
        app.register_persistent::<crate::renderer::context::RenderCapabilities>();

        // `AssetServer` and `ScriptRegistry` are **caches**, which `docs/PATTERNS.md` names
        // explicitly as session state that must persist ("config, device handles, caches").
        // Both were being rebuilt empty by `insert_core_resources` on every `Replace`, and the
        // loss was invisible in the worst possible way: the `SpriteRenderer` texture cache lives
        // on `App`, not in the World, so plain `Sprite`s kept rendering perfectly while
        // `AtlasSprite` (which needs `AssetServer.atlases` for its UV lookup) and every
        // `ScriptRunner` quietly stopped working. A game that loads its sheets and scripts once
        // at startup — the obvious thing to do — got a working first scene and a broken second
        // one, with no error anywhere.
        //
        // `AssetServer` also owns the native file-watch registrations behind F2 hot-reload, so
        // dropping it silently ended hot-reload for the rest of the session.
        //
        // A game that genuinely wants per-scene asset teardown can still clear the resource
        // itself; that is a deliberate act, unlike the previous silent drop.
        app.register_persistent::<crate::asset::AssetServer>();
        app.register_persistent::<crate::scripting::ScriptRegistry>();
        // Connected devices and their slots: `gilrs` never re-announces a pad, so a reset would
        // leave it dead for the rest of the session.
        app.register_persistent::<GamepadState>();

        app
    }

    /// Register a resource type as a hot-reload target (native only).
    ///
    /// After registration, the engine calls `T::reload_path` on the resource every frame
    /// for each changed asset path detected by the file watcher.
    ///
    /// # Requirements
    /// - `T` must implement [`crate::asset::HotReloadable`].
    /// - `T` must already be inserted as a resource in `self.world` before hot-reload ticks
    ///   fire (typically done right after `App::new()`).
    ///
    /// # Example
    /// ```rust,no_run
    /// # use engine::{App, asset::HotReloadable};
    /// struct MyRegistry;
    /// impl HotReloadable for MyRegistry {
    ///     fn reload_path(&mut self, path: &str) { /* ... */ }
    /// }
    ///
    /// let mut app = App::new();
    /// // app.world.insert_resource(MyRegistry);
    /// app.register_hot_reloadable::<MyRegistry>();
    /// ```
    #[cfg(not(target_arch = "wasm32"))]
    pub fn register_hot_reloadable<T: crate::asset::HotReloadable>(&mut self) {
        self.hot_reload_forwarders.push(forward_hot_reload::<T>);
    }

    /// Register a custom render pass invoked once per frame after the main sprite
    /// pass and before post-processing/lighting. See [`RenderPlugin`](crate::RenderPlugin).
    /// Plugins run in registration order. Available on native and wasm.
    pub fn add_render_plugin(
        &mut self,
        plugin: impl crate::renderer::RenderPlugin + 'static,
    ) -> &mut Self {
        self.render.render_plugins.push(Box::new(plugin));
        self
    }
}

/// Monomorphized hot-reload forwarder: extracts resource `T` from the world and forwards
/// each changed path to it via the `HotReloadable` trait. Stored as a function pointer so
/// `App` does not need to carry a `Box<dyn Fn>` per registry.
#[cfg(not(target_arch = "wasm32"))]
fn forward_hot_reload<T: crate::asset::HotReloadable>(
    world: &mut crate::ecs::World,
    paths: &[String],
) {
    if let Some(reg) = world.resource_mut::<T>() {
        for p in paths {
            reg.reload_path(p);
        }
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

// ─── winit ApplicationHandler impl ───────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ecs::schedule::SystemConfig;

    #[derive(Default)]
    struct Counter(u32);

    struct CountSystem;
    impl System for CountSystem {
        fn run(&mut self, world: &mut World, _dt: f32) {
            world.resource_mut::<Counter>().unwrap().0 += 1;
        }
        fn name(&self) -> &'static str {
            "count"
        }
    }

    struct PanicSystem;
    impl System for PanicSystem {
        fn run(&mut self, _world: &mut World, _dt: f32) {
            panic!("intentional test panic");
        }
        fn name(&self) -> &'static str {
            "panic"
        }
    }

    /// A game inserts `WindowConfig` once before `run()`; the `World` reset on the first scene
    /// enter must not replace it with the default. Regression: it used to, so every `Scene`-based
    /// game lost its `clear_color` and headless capture used 1280x720 instead of the game's size.
    #[test]
    fn coroutine_runner_is_fresh_after_a_scene_reset() {
        use crate::coroutine::{Coroutine, CoroutineRunner, CoroutineSystem};
        use crate::ecs::System;
        let mut app = App::new();
        app.world
            .resource_mut::<CoroutineRunner>()
            .expect("App::new must provide a CoroutineRunner")
            .start(Coroutine::new().wait(100.0));

        app.reload_scene();

        let runner = app
            .world
            .resource_mut::<CoroutineRunner>()
            .expect("CoroutineRunner must exist after a scene reset");
        assert_eq!(runner.active_count(), 0, "old scene's coroutine leaked");
        let hit = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let h = hit.clone();
        runner.start(
            Coroutine::new().run(move |_| h.store(true, std::sync::atomic::Ordering::SeqCst)),
        );
        CoroutineSystem.run(&mut app.world, 0.016);
        assert!(hit.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn window_config_survives_a_scene_reset() {
        let mut app = App::new();
        app.world.insert_resource(WindowConfig {
            title: "beat crawler".to_string(),
            width: 864,
            height: 648,
            clear_color: [0.03, 0.03, 0.05, 1.0],
        });

        app.reload_scene();

        let cfg = app
            .world
            .resource::<WindowConfig>()
            .expect("WindowConfig must exist after a scene reset");
        assert_eq!(
            (cfg.width, cfg.height),
            (864, 648),
            "scene reset reverted WindowConfig to its default size"
        );
        assert_eq!(cfg.title, "beat crawler");
        assert_eq!(
            cfg.clear_color,
            [0.03, 0.03, 0.05, 1.0],
            "scene reset reverted the game's clear color"
        );
    }

    // ─── The rest of the set-up-config family ─────────────────────────────────
    //
    // `WindowConfig` above was found by accident, after the engine had routed around it twice.
    // These seven are the result of auditing every resource `insert_core_resources` inserts (plus
    // the engine-defined config types a game inserts itself) against the `docs/PATTERNS.md` test:
    // *scene state* dies with the scene, *session state* (config a game sets once before `run()`)
    // must be registered. Each one below is engine-defined config that engine code only ever
    // **reads** — no production path mutates it — so a silent revert to the default on the first
    // scene enter is the exact `WindowConfig` bug.
    //
    // `TimeScale` is deliberately NOT in this family: it is a live gameplay effect (hit-stop,
    // slow-mo) that games drive moment-to-moment, and a frozen or slowed *old* scene leaking into
    // the next one would be the worse bug. See `docs/PATTERNS.md`.

    #[test]
    fn focus_ring_style_survives_a_scene_reset() {
        let mut app = App::new();
        app.world.insert_resource(crate::ui::FocusRingStyle {
            enabled: false,
            thickness: 9.0,
            ..Default::default()
        });

        app.reload_scene();

        let style = app
            .world
            .resource::<crate::ui::FocusRingStyle>()
            .expect("FocusRingStyle must exist after a scene reset");
        assert!(
            !style.enabled,
            "scene reset re-enabled the focus ring a game had turned off"
        );
        assert_eq!(style.thickness, 9.0, "scene reset reverted ring thickness");
    }

    #[test]
    fn stick_nav_config_survives_a_scene_reset() {
        let mut app = App::new();
        app.world.insert_resource(crate::ui::StickNavConfig {
            activate: 0.9,
            release: 0.2,
        });

        app.reload_scene();

        let cfg = app
            .world
            .resource::<crate::ui::StickNavConfig>()
            .expect("StickNavConfig must exist after a scene reset");
        assert_eq!(
            (cfg.activate, cfg.release),
            (0.9, 0.2),
            "scene reset reverted the game's stick deadzone tuning"
        );
    }

    #[test]
    fn frame_config_survives_a_scene_reset() {
        let mut app = App::new();
        app.world
            .insert_resource(crate::resources::FrameConfig { max_dt: 0.02 });

        app.reload_scene();

        let cfg = app
            .world
            .resource::<crate::resources::FrameConfig>()
            .expect("FrameConfig must exist after a scene reset");
        assert_eq!(
            cfg.max_dt, 0.02,
            "scene reset reverted the game's per-frame dt cap to the 0.1 default"
        );
    }

    #[test]
    fn design_resolution_survives_a_scene_reset() {
        // The most consequential of the family: `DesignResolution` is absent by default, so losing
        // it does not revert a value — it silently switches letterboxing OFF entirely
        // (`schedule.rs` takes the `None` branch), and the game's fixed-aspect layout stretches.
        let mut app = App::new();
        app.world
            .insert_resource(crate::resources::DesignResolution::new(1280.0, 720.0));

        app.reload_scene();

        let res = app
            .world
            .resource::<crate::resources::DesignResolution>()
            .expect("scene reset dropped DesignResolution — letterboxing silently turns off");
        assert_eq!((res.width, res.height), (1280.0, 720.0));
    }

    #[test]
    fn window_options_survive_a_scene_reset() {
        let mut app = App::new();
        app.world.insert_resource(crate::resources::WindowOptions {
            resizable: false,
            lock_aspect: Some(16.0 / 9.0),
            ..Default::default()
        });

        app.reload_scene();

        let opts = app
            .world
            .resource::<crate::resources::WindowOptions>()
            .expect("scene reset dropped WindowOptions");
        assert!(
            !opts.resizable,
            "scene reset made a deliberately fixed-size window resizable again"
        );
        assert_eq!(opts.lock_aspect, Some(16.0 / 9.0));
    }

    #[test]
    fn lighting_config_survives_a_scene_reset() {
        let mut app = App::new();
        app.world
            .insert_resource(crate::resources::LightingConfig { max_lights: 64 });

        app.reload_scene();

        let cfg = app
            .world
            .resource::<crate::resources::LightingConfig>()
            .expect("scene reset dropped LightingConfig");
        assert_eq!(
            cfg.max_lights, 64,
            "scene reset reverted the game's light budget to the default"
        );
    }

    #[test]
    fn dialogue_style_survives_a_scene_reset() {
        let mut app = App::new();
        app.world.insert_resource(crate::dialogue::DialogueStyle {
            body_font_size: 31.0,
            ..Default::default()
        });

        app.reload_scene();

        let style = app
            .world
            .resource::<crate::dialogue::DialogueStyle>()
            .expect("scene reset dropped DialogueStyle");
        assert_eq!(
            style.body_font_size, 31.0,
            "scene reset reverted the game's dialogue box styling"
        );
    }

    /// Scene data is untrusted: a `Slider` saved with `min > max` (or a NaN bound) used to panic in
    /// the engine's own post-spawn hook, because `f32::clamp` asserts `min <= max`.
    #[test]
    fn a_slider_with_inverted_bounds_loads_without_panicking() {
        let mut app = App::new();
        for (min, max) in [(10.0, 0.0), (f32::NAN, 1.0)] {
            let slider = crate::ui::Slider {
                initial_value: 5.0,
                min,
                max,
                ..crate::ui::Slider::default()
            };
            let mut def = crate::prefab::EntityDef::default();
            def.components.insert(
                "Slider".to_string(),
                ron::Value::String(ron::to_string(&slider).unwrap()),
            );
            let e = crate::prefab::spawn_entity_def(&mut app.world, &def);
            let value = app.world.get::<crate::ui::Slider>(e).unwrap().value;
            assert!(value.is_finite(), "min {min}, max {max}: value {value}");
        }
    }

    /// `RenderCapabilities` holds a `wgpu::Adapter`, so no CI runner can build one to carry across
    /// a reset; as with `Audio`, the assertion is on the registration, and the preservation
    /// mechanism it opts into is proven by the tests above.
    #[test]
    fn render_capabilities_are_registered_to_survive_a_scene_reset() {
        let app = App::new();
        assert!(
            app.persistent_resources.contains(&std::any::TypeId::of::<
                crate::renderer::context::RenderCapabilities,
            >()),
            "RenderCapabilities is not persistent — the first scene change drops what the live \
             GPU supports"
        );
    }

    #[test]
    fn audio_is_registered_to_survive_a_scene_reset() {
        // The one member of the family that cannot assert on a surviving *instance*: `Audio::new()`
        // opens an OS output device and returns `None` where there is none, which is every CI
        // runner. So the assertion is on the registration itself — which is precisely what was
        // missing, and it fails without the `register_persistent` call in `App::new`. The
        // preservation mechanism it opts into is already proven by the eight tests above.
        let app = App::new();
        assert!(
            app.persistent_resources
                .contains(&std::any::TypeId::of::<crate::audio_facade::Audio>()),
            "Audio is not registered as persistent — a scene reset drops the output device, so \
             audio dies silently and an Audio-clocked game stops taking turns"
        );
    }

    /// Seeded by `App::new`, then carried through a reset with its slot, device id and held
    /// buttons — `gilrs` announces a pad once, so a dropped slot would leave it dead.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_pad_present_at_startup_keeps_its_slot_through_a_scene_reset() {
        use crate::input::{GamepadButton, TEST_STARTUP_PADS};
        TEST_STARTUP_PADS.with(|p| *p.borrow_mut() = vec![41, 42]);
        let mut app = App::new();
        TEST_STARTUP_PADS.with(|p| p.borrow_mut().clear());
        let held = [(GamepadButton::South, true)];
        let pads = app.world.resource_mut::<GamepadState>().expect("core");
        assert!(pads.is_connected(0) && pads.is_connected(1), "not seeded");
        pads.apply_pad_snapshot(42, &held, &[]);
        pads.flush();

        app.reload_scene();

        let pads = app.world.resource_mut::<GamepadState>().expect("core");
        pads.apply_pad_snapshot(42, &held, &[]);
        assert!(pads.is_pressed(1, GamepadButton::South));
        assert!(!pads.just_pressed(1, GamepadButton::South), "fake press");
    }

    /// The trap the `SceneCmd::Replace` warning exists for. A system registered on the `App`
    /// sits in the *scene* portion of the schedule, so the first `set_scene` sweeps it away and
    /// it never runs again — and nothing reports that. `beat_crawler` shipped several releases
    /// like this: its `AudioFacadeSystem` was registered before `set_scene`, so the turn clock
    /// silently ran on a watchdog fallback (fixed in v0.142.0).
    ///
    /// This test pins the *behaviour*, not the log line. If it ever starts failing because the
    /// counter advanced, the scene/tail split changed and the warning has become a lie.
    #[test]
    fn system_added_before_set_scene_is_discarded_by_the_world_reset() {
        struct CounterScene;
        impl Scene for CounterScene {
            fn on_enter(&mut self, world: &mut World, _s: &mut crate::scene::SystemRegistrar) {
                world.insert_resource(Counter::default());
            }
            fn on_exit(&mut self, _world: &mut World) {}
        }

        let mut app = App::new();
        app.add_system(CountSystem); // on the App — owned by no scene
        app.set_scene(Box::new(CounterScene));

        app.update(1.0 / 60.0);

        assert_eq!(
            app.world.resource::<Counter>().unwrap().0,
            0,
            "a system added before `set_scene` must not survive the Replace"
        );
    }

    /// `push_scene` does not suspend the scene beneath (documented; `rpg_quest_game` relies on it).
    #[test]
    fn the_scene_beneath_a_push_keeps_running() {
        struct Base;
        impl Scene for Base {
            fn on_enter(&mut self, world: &mut World, systems: &mut crate::scene::SystemRegistrar) {
                world.insert_resource(Counter::default());
                systems.add(CountSystem);
            }
            fn on_exit(&mut self, _world: &mut World) {}
        }
        struct Overlay;
        impl Scene for Overlay {
            fn on_enter(&mut self, _w: &mut World, _s: &mut crate::scene::SystemRegistrar) {}
            fn on_exit(&mut self, _world: &mut World) {}
        }
        let mut app = App::new();
        app.set_scene(Box::new(Base));
        app.push_scene(Box::new(Overlay));
        app.update(1.0 / 60.0);
        app.update(1.0 / 60.0);
        assert_eq!(app.world.resource::<Counter>().unwrap().0, 2);
    }

    /// A panicked App system that sits after a popped overlay's systems keeps its "disabled" mark:
    /// Pop shifts its index down past the removed entries instead of dropping it.
    #[test]
    fn a_panicked_app_system_stays_disabled_across_a_pop() {
        struct Base;
        impl Scene for Base {
            fn on_enter(&mut self, world: &mut World, _s: &mut crate::scene::SystemRegistrar) {
                world.insert_resource(Counter::default());
            }
            fn on_exit(&mut self, _world: &mut World) {}
        }
        struct Overlay;
        impl Scene for Overlay {
            fn on_enter(&mut self, _w: &mut World, systems: &mut crate::scene::SystemRegistrar) {
                systems.add(CountSystem);
                systems.add(CountSystem);
            }
            fn on_exit(&mut self, _world: &mut World) {}
        }
        /// Counts its runs, then panics.
        struct CountThenPanic;
        impl System for CountThenPanic {
            fn run(&mut self, world: &mut World, _dt: f32) {
                world.resource_mut::<Counter>().unwrap().0 += 100;
                panic!("intentional test panic");
            }
        }
        let mut app = App::new();
        app.set_scene(Box::new(Base));
        app.push_scene(Box::new(Overlay));
        app.add_system(CountThenPanic);
        app.update(1.0 / 60.0); // overlay counts 2, then the App system panics once
        app.pop_scene();
        app.update(1.0 / 60.0);
        app.update(1.0 / 60.0);
        assert_eq!(
            app.world.resource::<Counter>().unwrap().0,
            102,
            "the panicked system must stay disabled after the pop"
        );
    }

    /// `LoadProgress` counts loads, not requests: the same image requested twice is one load, and
    /// an image already loaded before a scene reset completes nothing new. Either used to leave
    /// `loaded < total` forever, so a loading screen never finished.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn load_progress_completes_for_repeated_and_cached_requests() {
        struct Empty;
        impl Scene for Empty {
            fn on_enter(&mut self, _w: &mut World, _s: &mut crate::scene::SystemRegistrar) {}
            fn on_exit(&mut self, _world: &mut World) {}
        }
        let dir = std::env::temp_dir().join(format!("load_progress_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hero.png");
        let mut png = Vec::new();
        image::RgbaImage::new(2, 2)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&file, png).unwrap();
        let path = file.to_string_lossy().to_string();

        let mut app = App::new();
        app.load_image_async(path.clone());
        app.load_image_async(path.clone());
        let first_total = app.world.resource::<LoadProgress>().unwrap().total;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !app.world.resource::<LoadProgress>().unwrap().is_complete()
            && std::time::Instant::now() < deadline
        {
            app.update(1.0 / 60.0);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let first = app
            .world
            .resource::<LoadProgress>()
            .map(|p| (p.loaded, p.total));

        app.set_scene(Box::new(Empty));
        app.load_image_async(path);
        let after_reset = app
            .world
            .resource::<LoadProgress>()
            .map(|p| (p.loaded, p.total));
        std::fs::remove_dir_all(&dir).ok();

        assert_eq!(first_total, 1, "two requests for one image are one load");
        assert_eq!(first, Some((1, 1)));
        assert_eq!(
            after_reset,
            Some((0, 0)),
            "a cached image is not a new load"
        );
    }

    /// Pop removes the popped scene's own systems, not the last N by position. An App system added
    /// while the overlay was open used to be removed in its place, leaving the overlay's system
    /// running after `on_exit`.
    #[test]
    fn pop_removes_the_popped_scenes_systems_and_keeps_an_app_system_added_later() {
        #[derive(Default)]
        struct Hits {
            overlay: u32,
            app: u32,
        }
        struct OverlaySystem;
        impl System for OverlaySystem {
            fn run(&mut self, world: &mut World, _dt: f32) {
                world.resource_mut::<Hits>().unwrap().overlay += 1;
            }
        }
        struct AppSystem;
        impl System for AppSystem {
            fn run(&mut self, world: &mut World, _dt: f32) {
                world.resource_mut::<Hits>().unwrap().app += 1;
            }
        }
        struct Base;
        impl Scene for Base {
            fn on_enter(&mut self, world: &mut World, _s: &mut crate::scene::SystemRegistrar) {
                world.insert_resource(Hits::default());
            }
            fn on_exit(&mut self, _world: &mut World) {}
        }
        struct Overlay;
        impl Scene for Overlay {
            fn on_enter(&mut self, _w: &mut World, systems: &mut crate::scene::SystemRegistrar) {
                // Both registration paths, so each must stamp the owner.
                systems.add(OverlaySystem);
                systems.add_labeled(
                    OverlaySystem,
                    crate::ecs::schedule::SystemConfig::new().label("overlay"),
                );
            }
            fn on_exit(&mut self, _world: &mut World) {}
        }

        let mut app = App::new();
        app.set_scene(Box::new(Base));
        app.push_scene(Box::new(Overlay));
        app.add_system(AppSystem);
        app.update(1.0 / 60.0);
        app.pop_scene();
        app.update(1.0 / 60.0);
        app.update(1.0 / 60.0);

        let hits = app.world.resource::<Hits>().unwrap();
        assert_eq!(
            hits.overlay, 2,
            "the popped overlay's systems must stop with them"
        );
        assert_eq!(
            hits.app, 3,
            "an App system added later must survive the pop"
        );
    }

    /// The control for the test above: the same system, registered the documented way, runs.
    /// Without this pair the first test would also pass if systems stopped running entirely.
    #[test]
    fn system_registered_by_the_scene_runs_after_set_scene() {
        struct CounterScene;
        impl Scene for CounterScene {
            fn on_enter(&mut self, world: &mut World, systems: &mut crate::scene::SystemRegistrar) {
                world.insert_resource(Counter::default());
                systems.add(CountSystem);
            }
            fn on_exit(&mut self, _world: &mut World) {}
        }

        let mut app = App::new();
        app.set_scene(Box::new(CounterScene));

        app.update(1.0 / 60.0);

        assert_eq!(
            app.world.resource::<Counter>().unwrap().0,
            1,
            "a system registered through the scene's `SystemRegistrar` must run"
        );
    }

    fn app_with_counter() -> App {
        let mut app = App::new();
        app.world.insert_resource(Counter::default());
        app
    }

    #[test]
    fn schedule_cycle_default_falls_back_to_insertion_order() {
        let mut app = app_with_counter();
        app.add_system_labeled(CountSystem, SystemConfig::new().label("a").after("b"));
        app.add_system_labeled(CountSystem, SystemConfig::new().label("b").after("a"));

        app.update(1.0 / 60.0);

        assert_eq!(app.world.resource::<Counter>().unwrap().0, 2);
    }

    #[test]
    fn schedule_cycle_can_skip_user_systems() {
        let mut app = app_with_counter();
        app.set_schedule_error_policy(ScheduleErrorPolicy::DisableRunOnCycle);
        app.add_system_labeled(CountSystem, SystemConfig::new().label("a").after("b"));
        app.add_system_labeled(CountSystem, SystemConfig::new().label("b").after("a"));

        app.update(1.0 / 60.0);

        assert_eq!(app.world.resource::<Counter>().unwrap().0, 0);
    }

    #[test]
    #[should_panic(expected = "system order circular dependency detected")]
    fn schedule_cycle_can_panic() {
        let mut app = app_with_counter();
        app.set_schedule_error_policy(ScheduleErrorPolicy::PanicOnCycle);
        app.add_system_labeled(CountSystem, SystemConfig::new().label("a").after("b"));
        app.add_system_labeled(CountSystem, SystemConfig::new().label("b").after("a"));

        app.update(1.0 / 60.0);
    }

    #[test]
    fn default_panic_policy_disables_panicked_system_and_continues() {
        let mut app = app_with_counter();
        app.add_system(PanicSystem);
        app.add_system(CountSystem);

        // Frame 1: PanicSystem panics → remaining systems aborted this frame (counter stays 0).
        // Frame 2: PanicSystem disabled, CountSystem runs → counter = 1.
        // Frame 3: same → counter = 2.
        app.update(1.0 / 60.0);
        app.update(1.0 / 60.0);
        app.update(1.0 / 60.0);

        assert_eq!(app.world.resource::<Counter>().unwrap().0, 2);
        assert_eq!(app.panicked_systems.len(), 1);
    }

    /// When a system panics, subsequent systems in the SAME frame must not run
    /// (the World may be half-mutated). On the NEXT frame they resume normally.
    #[test]
    fn panic_aborts_remaining_systems_this_frame() {
        let mut app = app_with_counter();
        app.add_system(PanicSystem);
        app.add_system(CountSystem);

        // Frame 1: PanicSystem panics → CountSystem must NOT run this frame.
        app.update(1.0 / 60.0);
        assert_eq!(
            app.world.resource::<Counter>().unwrap().0,
            0,
            "CountSystem must not run in the same frame as a panic"
        );

        // Frame 2: PanicSystem is disabled, CountSystem runs normally.
        app.update(1.0 / 60.0);
        assert_eq!(
            app.world.resource::<Counter>().unwrap().0,
            1,
            "CountSystem must run on subsequent frames after panic"
        );
    }

    #[test]
    #[should_panic(expected = "intentional test panic")]
    fn abort_after_log_panic_policy_rethrows() {
        let mut app = app_with_counter();
        app.set_system_panic_policy(SystemPanicPolicy::AbortAfterLog);
        app.add_system(PanicSystem);

        app.update(1.0 / 60.0);
    }

    #[test]
    fn reload_scene_restores_core_resources_and_preserves_debug_ui() {
        let mut app = App::new();
        app.world
            .insert_resource(DebugUi::new_with_ctx(egui::Context::default()));

        app.reload_scene();

        assert!(app
            .world
            .resource::<crate::resources::PanickedSystems>()
            .is_some());
        assert!(app.world.resource::<SceneChange>().is_some());
        assert!(app.world.resource::<LoadProgress>().is_some());
        assert!(app.world.resource::<DebugUi>().is_some());
    }

    #[test]
    fn egui_callback_jobs_are_detected_before_unsafe_render_pass() {
        let callback = egui::ClippedPrimitive {
            clip_rect: egui::Rect::EVERYTHING,
            primitive: egui::epaint::Primitive::Callback(egui::epaint::PaintCallback {
                rect: egui::Rect::EVERYTHING,
                callback: std::sync::Arc::new(()),
            }),
        };

        assert!(paint_jobs_contain_callbacks(&[callback]));
        assert!(!paint_jobs_contain_callbacks(&[]));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_physics_timestep_survives_a_scene_reset() {
        struct Empty;
        impl Scene for Empty {
            fn on_enter(&mut self, _w: &mut World, _s: &mut crate::scene::SystemRegistrar) {}
            fn on_exit(&mut self, _w: &mut World) {}
        }
        let custom = crate::physics::PhysicsTimestep {
            fixed_dt: 1.0 / 120.0,
            max_substeps: 12,
        };
        let mut app = App::new();
        app.world.insert_resource(custom);
        app.set_scene(Box::new(Empty));
        app.update(1.0 / 60.0);
        app.set_scene(Box::new(Empty));
        app.update(1.0 / 60.0);
        assert_eq!(
            app.world.resource::<crate::physics::PhysicsTimestep>(),
            Some(&custom)
        );
    }

    #[test]
    fn scene_replace_clears_panicked_systems() {
        // Regression test: a system index disabled by panic in scene A must not
        // incorrectly skip the system at the same index in scene B after Replace.
        struct SceneA;
        impl Scene for SceneA {
            fn on_enter(&mut self, _w: &mut World, systems: &mut crate::scene::SystemRegistrar) {
                systems.add(PanicSystem); // idx 0 — disabled after panic
                systems.add(CountSystem); // idx 1
            }
            fn on_exit(&mut self, _w: &mut World) {}
        }
        struct SceneB;
        impl Scene for SceneB {
            fn on_enter(&mut self, _w: &mut World, systems: &mut crate::scene::SystemRegistrar) {
                systems.add(CountSystem); // idx 0
                systems.add(CountSystem); // idx 1
            }
            fn on_exit(&mut self, _w: &mut World) {}
        }

        let mut app = App::new();
        app.register_persistent::<Counter>();
        app.world.insert_resource(Counter::default());
        app.set_scene(Box::new(SceneA));

        // Scene A: PanicSystem(idx0) panics → disabled AND the frame aborts, so
        // CountSystem(idx1) does NOT run this frame → Counter stays 0.
        app.update(1.0 / 60.0);
        assert_eq!(app.world.resource::<Counter>().unwrap().0, 0);
        assert!(app.panicked_systems.contains(&0));

        // Replace with scene B: panicked_systems is cleared so idx0/idx1 both run → +2
        app.set_scene(Box::new(SceneB));
        app.update(1.0 / 60.0);
        assert_eq!(
            app.world.resource::<Counter>().unwrap().0,
            2,
            "stale panicked index suppressed a new scene's system"
        );
        assert!(app.panicked_systems.is_empty());
    }

    /// Regression test: after `SceneCmd::Pop`, a panicked index from the popped scene
    /// that equals `new_scene_len` must NOT alias the builtin tail (`HierarchySystem`).
    ///
    /// Setup:
    ///   - SceneA registers 0 systems (so new_scene_len = 0 after Pop).
    ///   - SceneB is Pushed on top with 1 system (PanicSystem at index 0).
    ///   - PanicSystem panics → index 0 added to panicked_systems.
    ///   - SceneB is Popped: the drain removes index 0..1.
    ///   - Bug (before fix): retain `i < new_len` (= 0 + tail = 1) kept index 0,
    ///     which now aliases HierarchySystem → HierarchySystem permanently skipped.
    ///   - Fix: retain `i < new_scene_len` (= 0) → index 0 is dropped.
    ///
    /// Because panic injection via `std::panic::catch_unwind` in an App update works
    /// the same way as in other panic-recovery tests, we use that real path.
    /// After Pop we assert that panicked_systems does NOT contain the tail index
    /// (the HierarchySystem index = new_scene_len = 0 in this configuration).
    #[test]
    fn scene_pop_does_not_alias_builtin_tail_panicked_index() {
        struct SceneA;
        impl Scene for SceneA {
            fn on_enter(&mut self, _w: &mut World, _systems: &mut crate::scene::SystemRegistrar) {
                // no systems — new_scene_len will be 0 after Pop back to SceneA
            }
            fn on_exit(&mut self, _w: &mut World) {}
        }
        struct SceneB;
        impl Scene for SceneB {
            fn on_enter(&mut self, _w: &mut World, systems: &mut crate::scene::SystemRegistrar) {
                // PanicSystem inserted at index 0 (before the tail HierarchySystem).
                // After panic, panicked_systems = {0}.
                systems.add(PanicSystem);
            }
            fn on_exit(&mut self, _w: &mut World) {}
        }

        let mut app = App::new();
        // Push SceneA first (0 user systems; tail = HierarchySystem at idx 0).
        app.apply_scene_cmd(crate::scene::SceneCmd::Replace(Box::new(SceneA)));
        // Push SceneB (PanicSystem at idx 0; HierarchySystem now at idx 1).
        app.apply_scene_cmd(crate::scene::SceneCmd::Push(Box::new(SceneB)));

        // Run a frame: PanicSystem panics → added to panicked_systems (index 0).
        app.update(1.0 / 60.0);
        assert!(
            app.panicked_systems.contains(&0),
            "PanicSystem at idx 0 should be in panicked_systems"
        );

        // Pop SceneB: drain removes PanicSystem (index 0..1).
        // After drain, HierarchySystem slides back to index 0 (= new_scene_len = 0).
        // Bug: retain `i < new_len` (0 + 1 = 1) would keep panicked index 0,
        //      which now aliases HierarchySystem → it would be permanently skipped.
        // Fix: retain `i < new_scene_len` (= 0) → panicked_systems becomes empty.
        app.apply_scene_cmd(crate::scene::SceneCmd::Pop);

        // The tail index (HierarchySystem = index new_scene_len = 0) must NOT be in panicked_systems.
        let hierarchy_tail_idx = app.systems.len().saturating_sub(app.builtin_tail_count);
        assert!(
            !app.panicked_systems.contains(&hierarchy_tail_idx),
            "HierarchySystem's index {hierarchy_tail_idx} must not be in panicked_systems after Pop; \
             got panicked_systems = {:?}",
            app.panicked_systems
        );
        assert!(
            app.panicked_systems.is_empty(),
            "panicked_systems should be empty after Pop clears the stale index; \
             got: {:?}",
            app.panicked_systems
        );
    }

    #[test]
    fn scene_transition_auto_swaps_at_cover_and_clears_when_done() {
        use crate::scene::SystemRegistrar;
        use crate::scene_transition::{start_scene_transition, SceneTransition, TransitionStyle};

        // Marker resource identifying the active scene (each scene stamps its id on enter).
        struct ActiveScene(u32);
        struct MarkScene(u32);
        impl Scene for MarkScene {
            fn on_enter(&mut self, w: &mut World, _s: &mut SystemRegistrar) {
                w.insert_resource(ActiveScene(self.0));
            }
            fn on_exit(&mut self, _w: &mut World) {}
        }

        let mut app = App::new();
        app.apply_scene_cmd(crate::scene::SceneCmd::Replace(Box::new(MarkScene(1))));
        assert_eq!(app.world.resource::<ActiveScene>().unwrap().0, 1);

        // Cover in 0.1 s, reveal in 0.1 s.
        start_scene_transition(
            &mut app.world,
            Box::new(MarkScene(2)),
            TransitionStyle::Fade,
            0.1,
        );

        // Mid-cover: still scene 1, transition active.
        app.update(0.05);
        assert_eq!(
            app.world.resource::<ActiveScene>().unwrap().0,
            1,
            "scene must not swap before the cover completes"
        );
        assert!(app.world.resource::<SceneTransition>().is_some());

        // Past full cover: swaps to scene 2, and the transition survives the world reset to reveal.
        app.update(0.06);
        assert_eq!(
            app.world.resource::<ActiveScene>().unwrap().0,
            2,
            "scene swaps at full cover"
        );
        assert!(
            app.world.resource::<SceneTransition>().is_some(),
            "the transition is persistent, so the reveal half survives the swap"
        );

        // Past the reveal: transition removed, scene stays 2.
        app.update(0.2);
        assert!(
            app.world.resource::<SceneTransition>().is_none(),
            "the transition is dropped once the reveal finishes"
        );
        assert_eq!(app.world.resource::<ActiveScene>().unwrap().0, 2);
    }

    #[test]
    fn builtin_system_labels_compose_for_ordering() {
        // Verify that built-in system LABEL constants enforce ordering in the real scheduler.
        use crate::animation::{AnimationSystem, StateMachineSystem};
        use crate::ecs::schedule::{compute_order, SystemConfig};
        use crate::ui::{LayoutSystem, UiSystem};

        let metas = vec![
            // idx0: StateMachine — after Animation
            SystemConfig {
                label: Some(StateMachineSystem::LABEL),
                after: vec![AnimationSystem::LABEL],
                ..Default::default()
            },
            // idx1: Animation
            SystemConfig {
                label: Some(AnimationSystem::LABEL),
                ..Default::default()
            },
            // idx2: Ui — after Layout
            SystemConfig {
                label: Some(UiSystem::LABEL),
                after: vec![LayoutSystem::LABEL],
                ..Default::default()
            },
            // idx3: Layout
            SystemConfig {
                label: Some(LayoutSystem::LABEL),
                ..Default::default()
            },
        ];
        let order = compute_order(&metas).unwrap();
        let pos = |i: usize| order.iter().position(|&x| x == i).unwrap();
        assert!(
            pos(1) < pos(0),
            "AnimationSystem::LABEL must order before StateMachineSystem::LABEL"
        );
        assert!(
            pos(3) < pos(2),
            "LayoutSystem::LABEL must order before UiSystem::LABEL"
        );
    }

    // ─── HierarchySystem pipeline-integration tests ───────────────────────────

    /// A user system that mutates `Transform` then `App::update` must see the updated
    /// `GlobalTransform` in the same frame — HierarchySystem propagates after user
    /// systems when running inside the labeled pipeline.
    #[test]
    fn hierarchy_propagates_gt_after_user_transform_mutation() {
        use crate::components::Transform;
        use crate::hierarchy::GlobalTransform;
        use glam::Vec2;

        struct MoveParent(Entity);
        impl System for MoveParent {
            fn run(&mut self, world: &mut World, _dt: f32) {
                if let Some(t) = world.get_mut::<Transform>(self.0) {
                    t.position.x += 1.0;
                }
            }
        }

        let mut app = app_with_counter(); // borrows counter resource but that's fine
        let parent = app.world.spawn();
        let child = app.world.spawn();
        app.world.add_component(
            parent,
            Transform {
                position: Vec2::ZERO,
                scale: Vec2::ONE,
                rotation: 0.0,
                z: 0.0,
            },
        );
        app.world.add_component(
            child,
            Transform {
                position: Vec2::new(5.0, 0.0),
                scale: Vec2::ONE,
                rotation: 0.0,
                z: 0.0,
            },
        );
        crate::hierarchy::attach(&mut app.world, child, parent);
        app.add_system(MoveParent(parent));

        // Frame 1: MoveParent shifts parent to x=1; HierarchySystem propagates → child GT = 6
        app.update(1.0 / 60.0);
        let x1 = app.world.get::<GlobalTransform>(child).unwrap().position.x;
        assert!(
            (x1 - 6.0).abs() < 1e-3,
            "frame 1: child GT.x expected 6.0, got {x1}"
        );

        // Frame 2: parent at x=2 → child GT = 7
        app.update(1.0 / 60.0);
        let x2 = app.world.get::<GlobalTransform>(child).unwrap().position.x;
        assert!(
            (x2 - 7.0).abs() < 1e-3,
            "frame 2: child GT.x expected 7.0, got {x2}"
        );
    }

    /// A system declared `.after(HierarchySystem::LABEL)` must see `GlobalTransform`
    /// values that reflect `Transform` mutations from the same frame.
    #[test]
    fn after_hierarchy_label_sees_fresh_global_transform() {
        use crate::components::Transform;
        use crate::hierarchy::{GlobalTransform, HierarchySystem};
        use glam::Vec2;
        use std::sync::{Arc, Mutex};

        struct SetParentX {
            parent: Entity,
        }
        impl System for SetParentX {
            fn run(&mut self, world: &mut World, _dt: f32) {
                if let Some(t) = world.get_mut::<Transform>(self.parent) {
                    t.position.x = 10.0;
                }
            }
        }

        struct ReadChildGt {
            child: Entity,
            sink: Arc<Mutex<f32>>,
        }
        impl System for ReadChildGt {
            fn run(&mut self, world: &mut World, _dt: f32) {
                if let Some(gt) = world.get::<GlobalTransform>(self.child) {
                    *self.sink.lock().unwrap() = gt.position.x;
                }
            }
        }

        let sink: Arc<Mutex<f32>> = Arc::new(Mutex::new(0.0));
        let mut app = App::new();
        let parent = app.world.spawn();
        let child = app.world.spawn();
        app.world.add_component(
            parent,
            Transform {
                position: Vec2::ZERO,
                scale: Vec2::ONE,
                rotation: 0.0,
                z: 0.0,
            },
        );
        app.world.add_component(
            child,
            Transform {
                position: Vec2::new(3.0, 0.0),
                scale: Vec2::ONE,
                rotation: 0.0,
                z: 0.0,
            },
        );
        crate::hierarchy::attach(&mut app.world, child, parent);

        // SetParentX has no ordering constraint — runs before HierarchySystem by default.
        app.add_system(SetParentX { parent });
        // ReadChildGt explicitly runs after HierarchySystem: sees GT propagated this frame.
        app.add_system_labeled(
            ReadChildGt {
                child,
                sink: sink.clone(),
            },
            SystemConfig::new().after(HierarchySystem::LABEL),
        );

        app.update(1.0 / 60.0);

        // parent.x = 10, child local.x = 3 → child GT.x = 13
        let recorded = *sink.lock().unwrap();
        assert!(
            (recorded - 13.0).abs() < 1e-3,
            "ReadChildGt (after HierarchySystem::LABEL) expected GT.x=13.0, got {recorded}"
        );
    }

    // ─── register_editable_component / load_data_table scene-reset regression tests ──

    /// A component registered via `register_editable_component` must still be inspectable
    /// and serialisable after a `set_scene` (which triggers a World reset via SceneCmd::Replace).
    ///
    /// This test reproduces the exact usage pattern from `stat_editor_game` that was silently
    /// broken: register → set_scene → assert the registration survived the World swap.
    ///
    /// We implement `Reflect` manually rather than via `#[derive(engine_reflect_derive::Reflect)]`
    /// because the derive macro emits `engine::reflect::…` paths — valid in integration tests
    /// (where `engine` is the extern crate name) but NOT inside the `skeleton-engine` lib itself.
    #[test]
    fn editable_component_survives_scene_replace() {
        #[derive(serde::Serialize, serde::Deserialize, Clone, Default)]
        struct TestStat {
            hp: f32,
        }
        impl crate::reflect::Reflect for TestStat {
            fn fields(&self) -> Vec<(&'static str, crate::reflect::ReflectValue)> {
                vec![("hp", crate::reflect::ReflectValue::F32(self.hp))]
            }
            fn set_field(&mut self, name: &str, val: crate::reflect::ReflectValue) -> bool {
                if name == "hp" {
                    if let crate::reflect::ReflectValue::F32(v) = val {
                        self.hp = v;
                        return true;
                    }
                }
                false
            }
            fn type_name(&self) -> &'static str {
                "TestStat"
            }
        }

        use crate::scene::SystemRegistrar;

        struct EmptyScene;
        impl Scene for EmptyScene {
            fn on_enter(&mut self, _w: &mut World, _s: &mut SystemRegistrar) {}
            fn on_exit(&mut self, _w: &mut World) {}
        }

        let mut app = App::new();
        // Register BEFORE set_scene — this is the pattern that was broken.
        app.register_editable_component::<TestStat>("TestStat", None);
        app.set_scene(Box::new(EmptyScene));

        // Spawn an entity and add the component.
        let e = app.world.spawn();
        app.world.add_component(e, TestStat { hp: 42.0 });

        // (a) Reflect: the Inspector must be able to retrieve it.
        let type_id = std::any::TypeId::of::<TestStat>();
        let reflected = app.world.reflected_components(e);
        assert!(
            reflected.contains(&type_id),
            "TestStat must appear in reflected_components after scene Replace"
        );

        // (b) Serde: SerdeComponentRegistry must round-trip it.
        let registry = app
            .world
            .resource::<crate::prefab::SerdeComponentRegistry>()
            .expect("SerdeComponentRegistry must exist after scene Replace");
        let serialized = registry.serialize_entity(&app.world, e);
        assert!(
            serialized.contains_key("TestStat"),
            "TestStat must be serialisable after scene Replace; got keys: {:?}",
            serialized.keys().collect::<Vec<_>>()
        );
    }

    /// `load_data_table` must preserve the `DataTableRegistry` across a scene Replace so
    /// that the Data Tables editor panel retains its loaded data.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn data_table_registry_survives_scene_replace() {
        use crate::scene::SystemRegistrar;

        struct EmptyScene;
        impl Scene for EmptyScene {
            fn on_enter(&mut self, _w: &mut World, _s: &mut SystemRegistrar) {}
            fn on_exit(&mut self, _w: &mut World) {}
        }

        // Write a minimal valid DataTable RON to a temp file.
        let dir = std::env::temp_dir();
        let path = dir.join("test_enemies_table.ron");
        std::fs::write(&path, r#"[(name: "goblin", hp: 10)]"#).expect("write temp ron");

        let mut app = App::new();
        app.load_data_table("enemies", path.to_str().unwrap());

        // Verify the table is present before the scene reset.
        assert!(
            app.world
                .resource::<crate::data_table::DataTableRegistry>()
                .is_some(),
            "DataTableRegistry must exist after load_data_table"
        );

        app.set_scene(Box::new(EmptyScene));

        // After scene Replace the registry must still be there (preserved resource).
        let reg = app
            .world
            .resource::<crate::data_table::DataTableRegistry>()
            .expect("DataTableRegistry must survive scene Replace");
        assert!(
            reg.get("enemies").is_some(),
            "enemies table must survive scene Replace; tables present: {:?}",
            reg.names()
        );

        let _ = std::fs::remove_file(&path);
    }

    /// After `SceneCmd::Replace`, `HierarchySystem` must still propagate `GlobalTransform` —
    /// it is a permanent built-in that survives scene transitions.
    #[test]
    fn hierarchy_survives_scene_replace() {
        use crate::components::Transform;
        use crate::hierarchy::GlobalTransform;
        use crate::scene::SystemRegistrar;
        use glam::Vec2;

        struct EmptyScene;
        impl Scene for EmptyScene {
            fn on_enter(&mut self, _w: &mut World, _s: &mut SystemRegistrar) {}
            fn on_exit(&mut self, _w: &mut World) {}
        }

        let mut app = App::new();
        app.set_scene(Box::new(EmptyScene));

        let parent = app.world.spawn();
        let child = app.world.spawn();
        app.world.add_component(
            parent,
            Transform {
                position: Vec2::new(20.0, 0.0),
                scale: Vec2::ONE,
                rotation: 0.0,
                z: 0.0,
            },
        );
        app.world.add_component(
            child,
            Transform {
                position: Vec2::new(5.0, 0.0),
                scale: Vec2::ONE,
                rotation: 0.0,
                z: 0.0,
            },
        );
        crate::hierarchy::attach(&mut app.world, child, parent);

        app.update(1.0 / 60.0);

        let x = app.world.get::<GlobalTransform>(child).unwrap().position.x;
        assert!(
            (x - 25.0).abs() < 1e-3,
            "after scene replace, child GT.x expected 25.0, got {x}"
        );
    }

    #[test]
    fn render_plugins_starts_empty() {
        let app = App::new();
        assert_eq!(app.render.render_plugins.len(), 0);
    }

    #[test]
    fn add_render_plugin_preserves_order() {
        #[allow(dead_code)]
        struct DummyPlugin(u32);
        impl crate::renderer::RenderPlugin for DummyPlugin {
            fn record(
                &mut self,
                _ctx: &mut crate::renderer::FrameContext<'_>,
                _world: &crate::ecs::World,
                _viewport: (u32, u32),
            ) {
            }
        }

        let mut app = App::new();
        app.add_render_plugin(DummyPlugin(1));
        app.add_render_plugin(DummyPlugin(2));
        assert_eq!(app.render.render_plugins.len(), 2);
    }

    // ── HotReloadable / register_hot_reloadable tests (native only) ───────────

    #[cfg(not(target_arch = "wasm32"))]
    mod hot_reload_tests {
        use super::super::{forward_hot_reload, App};
        use crate::asset::HotReloadable;
        use crate::ecs::World;

        /// A simple recorder that collects every path forwarded to it.
        #[derive(Default)]
        struct Recorder(Vec<String>);

        impl HotReloadable for Recorder {
            fn reload_path(&mut self, path: &str) {
                self.0.push(path.to_owned());
            }
        }

        /// `forward_hot_reload` calls `HotReloadable::reload_path` on the resource.
        #[test]
        fn forward_hot_reload_drives_recorder() {
            let mut world = World::new();
            world.insert_resource(Recorder::default());

            let paths = vec!["assets/foo.ron".to_owned(), "assets/bar.ron".to_owned()];
            forward_hot_reload::<Recorder>(&mut world, &paths);

            let rec = world.resource::<Recorder>().unwrap();
            assert_eq!(rec.0, paths, "recorder should have received both paths");
        }

        /// `register_hot_reloadable` pushes exactly one forwarder per call.
        #[test]
        fn register_hot_reloadable_pushes_one_forwarder() {
            let mut app = App::new();
            let count_before = app.hot_reload_forwarders.len();
            app.register_hot_reloadable::<Recorder>();
            assert_eq!(
                app.hot_reload_forwarders.len(),
                count_before + 1,
                "one forwarder should have been added"
            );
        }

        /// `register_hot_reloadable` + `forward_hot_reload` round-trip through App.
        #[test]
        fn round_trip_recorder_via_app() {
            let mut app = App::new();
            app.world.insert_resource(Recorder::default());
            app.register_hot_reloadable::<Recorder>();

            let paths = vec!["my/asset.ron".to_owned()];
            // Drive via the forwarder fn directly (avoids needing a live window/GPU).
            let f = *app.hot_reload_forwarders.last().unwrap();
            f(&mut app.world, &paths);

            let rec = app.world.resource::<Recorder>().unwrap();
            assert_eq!(rec.0, paths);
        }

        /// Verifies the `DataTableRegistry` HotReloadable impl does NOT stack-overflow
        /// (UFCS delegation is correct — trait method calls the inherent, not itself).
        #[test]
        fn data_table_registry_no_infinite_recursion() {
            use crate::data_table::DataTableRegistry;
            let mut reg = DataTableRegistry::default();
            // Call the trait method with a path that won't match any table → no-op, no crash.
            HotReloadable::reload_path(&mut reg, "nonexistent/path.ron");
        }
    }

    #[test]
    fn step_headless_keeps_only_the_last_steps_draw_commands() {
        struct PushOne;
        impl crate::ecs::System for PushOne {
            fn run(&mut self, world: &mut crate::ecs::World, _: f32) {
                use crate::renderer::{DrawImage, DrawRect, DrawText, TextQueue};
                let color = crate::color::Color::WHITE;
                if let Some(q) = world.resource_mut::<crate::renderer::UiQueue>() {
                    q.push(DrawRect::new(0.0, 0.0, 1.0, 1.0, color));
                }
                if let Some(q) = world.resource_mut::<crate::renderer::UiImageQueue>() {
                    q.push(DrawImage::textured(0.0, 0.0, 1.0, 1.0, "a.png"));
                }
                if let Some(q) = world.resource_mut::<TextQueue>() {
                    q.push(DrawText::new("a", glam::Vec2::ZERO, 12.0, color));
                }
                if let Some(d) = world.resource_mut::<crate::resources::DebugDraw>() {
                    d.rect(glam::Vec2::ZERO, glam::Vec2::ONE, color);
                }
            }
        }
        let mut app = App::new();
        app.add_system(PushOne);
        for _ in 0..5 {
            app.step_headless(1.0 / 60.0);
        }
        let world = &app.world;
        assert_eq!(
            world
                .resource::<crate::renderer::UiQueue>()
                .unwrap()
                .items
                .len(),
            1
        );
        assert_eq!(
            world
                .resource::<crate::renderer::UiImageQueue>()
                .unwrap()
                .items
                .len(),
            1
        );
        assert_eq!(
            world
                .resource::<crate::renderer::TextQueue>()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            world
                .resource::<crate::resources::DebugDraw>()
                .unwrap()
                .shapes
                .len(),
            1
        );
    }
}
