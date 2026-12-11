use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::Arc;

use crate::asset::{alloc_id, asset_key, AssetId, Handle};

use super::loading::compile_script_file;
#[cfg(test)]
use super::loading::compile_source;
use super::ScriptingLimits;

// ─── ScriptAsset ─────────────────────────────────────────────────────────────

/// CPU-side Rhai script asset.
///
/// `ast` is wrapped in an `Arc`. `ScriptingSystem` clones the AST handle for every
/// script entity each frame; with `Arc` only the refcount is bumped instead of
/// deep-cloning the entire tree.
pub struct ScriptAsset {
    pub source: String,
    pub(crate) ast: Arc<rhai::AST>,
    /// Bumped on every (re)compile; a `ScriptRunner` that started against an older revision
    /// runs its top level and `on_start` again.
    pub(crate) revision: u64,
}

// ─── ScriptRegistry ──────────────────────────────────────────────────────────

/// Resource that owns all compiled script assets and manages script loading,
/// deduplication, and hot-reload.
///
/// Registered automatically in `App::new`. Access via
/// `world.resource_mut::<ScriptRegistry>()`.
///
/// # Hot reloading (native only)
/// `ScriptRegistry` implements [`crate::asset::HotReloadable`] and is registered
/// with the engine via `register_hot_reloadable`. When the file watcher detects a
/// change the engine calls `reload_path`, which recompiles any tracked script whose
/// canonical path matches.
#[derive(Default)]
pub struct ScriptRegistry {
    scripts: HashMap<AssetId, ScriptAsset>,
    script_path_to_id: HashMap<Arc<str>, AssetId>,
    /// Parse-time limits; set with [`ScriptRegistry::set_limits`] to match the
    /// `ScriptingSystem::with_limits` value.
    limits: ScriptingLimits,
}

impl ScriptRegistry {
    /// Sets the limits scripts are *compiled* with (expression depth, literal sizes).
    ///
    /// Pass the same value given to `ScriptingSystem::with_limits`, before loading scripts —
    /// already-loaded scripts keep their AST until hot-reloaded. The default is
    /// `ScriptingLimits::default()`, matching `ScriptingSystem::new()`.
    pub fn set_limits(&mut self, limits: ScriptingLimits) {
        self.limits = limits;
    }

    /// The limits scripts are compiled with.
    pub fn limits(&self) -> ScriptingLimits {
        self.limits
    }

    /// Loads a script from `path`, compiles it, and returns a handle.
    /// Returns the cached handle on repeated calls with the same path.
    pub fn load_script(&mut self, path: impl AsRef<std::path::Path>) -> Handle<ScriptAsset> {
        let key = asset_key(path.as_ref());
        if let Some(&id) = self.script_path_to_id.get(&key) {
            return Handle {
                id,
                path: key,
                _marker: PhantomData,
            };
        }
        let id = alloc_id();
        let asset = compile_script_file(&key, &self.limits);
        self.scripts.insert(id, asset);
        self.script_path_to_id.insert(Arc::clone(&key), id);
        Handle {
            id,
            path: key,
            _marker: PhantomData,
        }
    }

    /// Looks up a script asset by id (internal use by `ScriptingSystem`).
    pub(crate) fn get_script_by_id(&self, id: AssetId) -> Option<&ScriptAsset> {
        self.scripts.get(&id)
    }

    /// Compiles an inline Rhai source string and returns a handle.
    ///
    /// Primarily intended for tests that need a fully-functional `ScriptRunner` without
    /// loading from disk. Uses a synthetic path key so it participates in the normal
    /// handle-dedup cache; repeated calls with the same `key` return the cached handle.
    #[cfg(test)]
    pub fn load_script_inline(
        &mut self,
        key: impl Into<Arc<str>>,
        source: &str,
    ) -> Handle<ScriptAsset> {
        let key: Arc<str> = key.into();
        if let Some(&id) = self.script_path_to_id.get(&key) {
            return Handle {
                id,
                path: key,
                _marker: PhantomData,
            };
        }
        let id = alloc_id();
        let asset = compile_source(&key, source.to_string(), &self.limits);
        self.scripts.insert(id, asset);
        self.script_path_to_id.insert(Arc::clone(&key), id);
        Handle {
            id,
            path: key,
            _marker: PhantomData,
        }
    }
}

#[cfg(test)]
impl ScriptRegistry {
    /// Test stand-in for a hot reload: recompiles an inline script in place, keeping its id.
    pub(crate) fn reload_inline(&mut self, key: &str, source: &str) {
        let key: Arc<str> = key.into();
        let id = self.script_path_to_id[&key];
        let asset = compile_source(&key, source.to_string(), &self.limits);
        self.scripts.insert(id, asset);
    }
}

// ─── HotReloadable impl ───────────────────────────────────────────────────────

#[cfg(not(target_arch = "wasm32"))]
impl crate::asset::HotReloadable for ScriptRegistry {
    /// Called with each changed asset path. If the path matches a tracked script,
    /// recompiles it in place (preserving the existing AssetId so all live handles
    /// remain valid).
    fn reload_path(&mut self, path: &str) {
        let key: Arc<str> = path.into();
        if let Some(&id) = self.script_path_to_id.get(&key) {
            self.scripts
                .insert(id, compile_script_file(path, &self.limits));
        }
    }
}
