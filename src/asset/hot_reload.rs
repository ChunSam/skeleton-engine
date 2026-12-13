#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use notify::{RecursiveMode, Watcher};

#[cfg(not(target_arch = "wasm32"))]
use super::asset_key;
#[cfg(not(target_arch = "wasm32"))]
use super::image_loading::try_decode_image;
#[cfg(not(target_arch = "wasm32"))]
use super::AssetLoadState;
use super::AssetServer;

impl AssetServer {
    /// Returns a list of changed file paths and refreshes the internal CPU cache.
    ///
    /// `App` calls this every frame and re-uploads GPU textures for the returned paths.
    /// Paths registered via `watch_path` (or the typed delegates) are also included in
    /// the returned `Vec` so that `App` can forward them to registered
    /// [`crate::asset::HotReloadable`] registries.
    ///
    /// **Platform note:** hot reloading is native-only. On `wasm32` targets this method
    /// always returns an empty `Vec` (no-op on wasm32).
    pub fn poll_reloads(&mut self) -> Vec<String> {
        #[cfg(target_arch = "wasm32")]
        {
            Vec::new()
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let rx = match &self.reload_rx {
                Some(r) => r,
                // No watcher: no file events, but a retried image still needs its re-upload.
                None => return gpu_reload_list(Vec::new(), &[], &mut self.refreshed),
            };
            let mut seen: Vec<String> = Vec::new();
            while let Ok(path) = rx.try_recv() {
                // The watcher fires on the *resolved* file; translate it back to the *logical*
                // key the caches and registries stored, so a change under an asset root
                // (packaged / foreign-cwd layout) dispatches under the key they can match.
                for key in self.logical_for_changed(&path) {
                    let key_str = key.to_string();
                    let is_known = self.path_to_id.contains_key(&key)
                        || self.watched_paths.contains(&key)
                        || self.atlas_path_to_id.contains_key(&key);
                    if is_known && !seen.contains(&key_str) {
                        seen.push(key_str);
                    }
                }
            }
            // An image whose reload failed is dropped from the result: `App` re-reads every
            // returned path from disk for the GPU, and that read would record the failure
            // (panicking in strict mode) and upload magenta — undoing the exemption below.
            let failed = self.reload_images(&seen);
            // Non-image paths are returned as-is; registries (ScriptRegistry,
            // DataTableRegistry, etc.) reload them via the HotReloadable forwarder
            // in schedule.rs.
            gpu_reload_list(seen, &failed, &mut self.refreshed)
        }
    }

    /// Re-decodes the images among `keys` after their files changed on disk.
    ///
    /// A hot reload that fails is **not** a load failure (see the `asset_path` module docs): the
    /// image loaded once, and an editor that writes in two steps can be caught half-saved. It
    /// used to go through the initial-load path anyway, so a strict dev build panicked despite
    /// the documented exemption and a non-strict one swapped the last good image for magenta.
    /// Now a failed reload warns and keeps the last good pixels; the next save reloads again.
    ///
    /// Returns the keys whose reload failed, so the caller can keep them away from the GPU.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn reload_images(&mut self, keys: &[String]) -> Vec<String> {
        let mut failed = Vec::new();
        for path_str in keys {
            let key: Arc<str> = path_str.as_str().into();
            let Some(&id) = self.path_to_id.get(&key) else {
                continue;
            };
            match try_decode_image(path_str) {
                Ok(asset) => {
                    self.images.insert(id, asset);
                    self.image_load_states.insert(id, AssetLoadState::Loaded);
                }
                Err(e) => {
                    log::warn!(
                        "hot reload of '{path_str}' failed, keeping the last good image: {e}"
                    );
                    failed.push(path_str.clone());
                }
            }
        }
        failed
    }

    /// Translate a path the OS watcher reported (the *resolved* file it fired on) back to the
    /// *logical* dispatch keys (`asset_key(logical)`) that the image cache, `watched_paths`, and
    /// the RON registries stored. One file loaded under two spellings has two.
    ///
    /// Falls back to `asset_key(changed)` — the historical behavior — when the path was not
    /// registered through the resolved→logical map. That covers the dev-from-repo-root case (where
    /// `resolve(logical)` canonicalizes to the same path as `asset_key(logical)`, so the map entry
    /// is an identity anyway) and any absolute-path caller, keeping their dispatch byte-identical.
    ///
    /// Pure over `&self` — no watcher, so it is directly unit-testable (see `asset/tests.rs`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn logical_for_changed(&self, changed: &std::path::Path) -> Vec<Arc<str>> {
        let key = asset_key(changed);
        self.watched_resolved_to_logical
            .get(&key)
            .cloned()
            .unwrap_or_else(|| vec![key])
    }

    /// Register a file path with the filesystem watcher so that edits on disk are
    /// included in the next `poll_reloads` result.
    ///
    /// This is the canonical, type-agnostic entry point. The typed helpers
    /// `watch_data_table_path`, `watch_animation_clip_path`, and
    /// `watch_particle_config_path` are thin delegates to this method and are kept
    /// for backwards compatibility.
    ///
    /// Idempotent: calling with the same path a second time is a no-op.
    ///
    /// Native-only. Excluded from wasm builds.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn watch_path(&mut self, path: impl Into<String>) {
        let path_str = path.into();
        let key = asset_key(std::path::Path::new(&path_str));
        // Watch the file that actually exists. `resolve` finds it under the asset root, which in a
        // packaged / foreign-cwd layout is NOT the logical path — and `notify` cannot watch a
        // nonexistent path, so watching the logical path verbatim silently failed to register there.
        let resolved = crate::asset_path::resolve(&path_str);
        self.watch_file(&resolved, &key);
        self.watched_paths.insert(key);
    }

    /// Watches `resolved` (once per file that could be watched) and records `key` as one of the logical keys a change
    /// to it dispatches under, so `poll_reloads` reloads under the keys the caches stored.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn watch_file(&mut self, resolved: &std::path::Path, key: &Arc<str>) {
        let file = asset_key(resolved);
        if !self.watched_files.contains(&file) {
            if let Some(ref mut w) = self._watcher {
                if w.watch(resolved, RecursiveMode::NonRecursive).is_ok() {
                    self.watched_files.insert(Arc::clone(&file));
                }
            }
        }
        let keys = self.watched_resolved_to_logical.entry(file).or_default();
        if !keys.contains(key) {
            keys.push(Arc::clone(key));
        }
    }

    /// Register a data-table file path with the filesystem watcher so that edits
    /// on disk are included in the next `poll_reloads` result.
    ///
    /// Idempotent: calling with the same path a second time is a no-op.
    ///
    /// Native-only. Excluded from wasm builds.
    ///
    /// Delegates to [`Self::watch_path`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn watch_data_table_path(&mut self, path: impl Into<String>) {
        self.watch_path(path);
    }

    /// Register an animation-clip file path with the filesystem watcher so that edits
    /// on disk are included in the next `poll_reloads` result.
    ///
    /// Idempotent: calling with the same path a second time is a no-op.
    ///
    /// Native-only. Excluded from wasm builds.
    ///
    /// Delegates to [`Self::watch_path`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn watch_animation_clip_path(&mut self, path: impl Into<String>) {
        self.watch_path(path);
    }

    /// Register a particle-config file path with the filesystem watcher so that
    /// edits on disk are included in the next `poll_reloads` result.
    ///
    /// Idempotent: calling with the same path a second time is a no-op.
    ///
    /// Native-only. Excluded from wasm builds.
    ///
    /// Delegates to [`Self::watch_path`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn watch_particle_config_path(&mut self, path: impl Into<String>) {
        self.watch_path(path);
    }
}

/// What `poll_reloads` hands `App` to re-read for the GPU: the changed paths minus the images
/// whose reload failed (re-reading those would record the failure and upload magenta), plus the
/// keys a successful retry refreshed since the last poll (the per-frame upload skips keys the GPU
/// already holds, so without this the cached magenta stays on screen). Pure, so it is tested
/// without a watcher.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn gpu_reload_list(
    mut changed: Vec<String>,
    failed: &[String],
    refreshed: &mut Vec<String>,
) -> Vec<String> {
    for key in refreshed.drain(..) {
        if !changed.contains(&key) {
            changed.push(key);
        }
    }
    // Last, so a failure wins over a refresh queued earlier in the same frame: the file on disk is
    // the failed one either way.
    changed.retain(|p| !failed.contains(p));
    changed
}
