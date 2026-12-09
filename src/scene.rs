use crate::ecs::schedule::SystemConfig;
use crate::ecs::{System, World};

/// A registrar passed to [`Scene::on_enter`] for adding systems with optional ordering.
///
/// Systems added via [`SystemRegistrar::add`] receive a default (no-constraint)
/// [`SystemConfig`]; systems added via [`SystemRegistrar::add_labeled`] receive a
/// caller-supplied config, enabling label-based ordering (`.after`, `.before`,
/// `.in_set`) exactly like [`App::add_system_labeled`](crate::App::add_system_labeled).
pub struct SystemRegistrar<'a> {
    systems: &'a mut Vec<Box<dyn System>>,
    configs: &'a mut Vec<SystemConfig>,
    /// Number of permanent tail built-in systems at the end of `systems`.
    /// New systems are inserted at `systems.len() - tail_count` so built-ins stay last.
    tail_count: usize,
    /// The entering scene's token, stamped on every system it registers.
    owner: u64,
}

impl<'a> SystemRegistrar<'a> {
    /// Creates a new registrar that preserves `tail_count` built-in systems at the tail.
    ///
    /// All `add` / `add_labeled` calls insert systems *before* the tail, keeping the
    /// built-ins at the highest indices (so they run last in Kahn's tie-break order).
    pub(crate) fn new_with_tail(
        systems: &'a mut Vec<Box<dyn System>>,
        configs: &'a mut Vec<SystemConfig>,
        tail_count: usize,
        owner: u64,
    ) -> Self {
        Self {
            systems,
            configs,
            tail_count,
            owner,
        }
    }

    /// Registers a system with no ordering constraints (insertion order preserved).
    pub fn add(&mut self, system: impl System + 'static) {
        let insert_at = self.systems.len().saturating_sub(self.tail_count);
        self.systems.insert(insert_at, Box::new(system));
        self.configs.insert(
            insert_at,
            SystemConfig {
                owner: self.owner,
                ..SystemConfig::default()
            },
        );
    }

    /// Registers a system with labels/ordering via [`SystemConfig`].
    ///
    /// # Example
    /// ```rust,no_run
    /// # use engine::{scene::{Scene, SceneCmd, SceneChange, SystemRegistrar}, ecs::{System, World}, SystemConfig, LayoutSystem, UiSystem};
    /// # struct MyScene;
    /// # impl Scene for MyScene {
    /// fn on_enter(&mut self, world: &mut World, systems: &mut SystemRegistrar) {
    ///     // The TARGET must carry the label. `add` attaches `SystemConfig::default()`,
    ///     // whose label is `None`, so an `.after(LayoutSystem::LABEL)` against a plain
    ///     // `add(LayoutSystem::default())` matches nothing and is silently ignored — a `LABEL`
    ///     // is just a `&'static str`, not a self-registering identity.
    ///     systems.add_labeled(LayoutSystem::default(), SystemConfig::new().label(LayoutSystem::LABEL));
    ///     // UiSystem reads layout results — must run after LayoutSystem.
    ///     systems.add_labeled(UiSystem::default(), SystemConfig::new().after(LayoutSystem::LABEL));
    /// }
    /// # fn on_exit(&mut self, _: &mut World) {}
    /// # }
    /// ```
    pub fn add_labeled(&mut self, system: impl System + 'static, mut config: SystemConfig) {
        config.owner = self.owner;
        let insert_at = self.systems.len().saturating_sub(self.tail_count);
        self.systems.insert(insert_at, Box::new(system));
        self.configs.insert(insert_at, config);
    }
}

/// Scene trait. Implemented by each game screen (menu, play, game-over, etc.).
///
/// # Example
/// ```rust,no_run
/// # use engine::{scene::{Scene, SceneCmd, SceneChange, SystemRegistrar}, ecs::{System, World}};
/// struct GamePlay;
///
/// impl Scene for GamePlay {
///     fn on_enter(&mut self, world: &mut World, systems: &mut SystemRegistrar) {
///         // spawn entities, insert resources
///     }
///     fn on_exit(&mut self, _world: &mut World) {}
/// }
/// ```
pub trait Scene: 'static {
    /// Called when the scene is entered. Spawn entities, insert resources, and register systems here.
    fn on_enter(&mut self, world: &mut World, systems: &mut SystemRegistrar);
    /// Called when the scene is exited. Implement only when cleanup is needed.
    fn on_exit(&mut self, _world: &mut World) {}
}

/// Scene transition command.
pub enum SceneCmd {
    /// Clears the entire scene stack and replaces it with a new scene (includes world reset).
    Replace(Box<dyn Scene>),
    /// Pushes a new scene on top of the current one. The world is preserved, and **the systems of
    /// the scenes beneath keep running** — a pause menu gates its gameplay on its own state (as
    /// `rpg_quest_game`'s `Where::Paused` does), or disables a system set with
    /// `App::set_enabled`.
    Push(Box<dyn Scene>),
    /// Pops the top scene off the stack: runs its `on_exit` and removes exactly the systems it
    /// registered, wherever they sit. Systems added with `App::add_system` meanwhile stay.
    Pop,
}

/// Resource used by systems to request a scene transition.
///
/// # Example
/// ```rust,no_run
/// # use engine::{ecs::World, scene::{SceneChange, SceneCmd, SystemRegistrar}};
/// # struct NextScene;
/// # impl engine::scene::Scene for NextScene {
/// #     fn on_enter(&mut self, _: &mut World, _: &mut SystemRegistrar) {}
/// # }
/// # struct MySystem;
/// # impl engine::ecs::System for MySystem {
/// fn run(&mut self, world: &mut World, _dt: f32) {
///     if let Some(sc) = world.resource_mut::<SceneChange>() {
///         sc.request(SceneCmd::Replace(Box::new(NextScene)));
///     }
/// }
/// # }
/// ```
#[derive(Default)]
pub struct SceneChange(pub(crate) Option<SceneCmd>);

impl SceneChange {
    /// Registers a scene transition command. If called multiple times in the same frame, only the last command takes effect.
    pub fn request(&mut self, cmd: SceneCmd) {
        self.0 = Some(cmd);
    }

    /// Returns `true` if a scene transition has been requested this frame.
    pub fn is_pending(&self) -> bool {
        self.0.is_some()
    }

    /// Takes the pending [`SceneCmd`] out, leaving the resource empty.
    ///
    /// Intended for `App` internals and test code that needs to inspect the pending
    /// command without holding a mutable reference across frame boundaries.
    /// Returns `None` if no transition was requested.
    pub fn take(&mut self) -> Option<SceneCmd> {
        self.0.take()
    }
}
