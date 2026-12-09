use std::marker::PhantomData;
use std::path::Path;
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use notify::{RecursiveMode, Watcher};

#[cfg(target_arch = "wasm32")]
use super::async_loading::spawn_image_fetch_wasm;
use super::{
    alloc_id, asset_key, AssetId, AssetLoadState, AssetServer, Handle, ImageAsset, ImageEntry,
};

impl AssetServer {
    /// Loads an image and returns a handle. Returns the cached handle if the same path is loaded again.
    ///
    /// On failure a magenta (1×1) fallback texture is used; check the result via `load_state()`.
    /// A failure stays cached — requesting the path again does not re-read it, so a game that
    /// asks for a missing image every frame costs nothing. Call
    /// [`retry_failed_image`](Self::retry_failed_image) to try again.
    pub fn load_image(&mut self, path: impl AsRef<Path>) -> Handle<ImageAsset> {
        let key = asset_key(path.as_ref());
        if let Some(&id) = self.path_to_id.get(&key) {
            return Handle {
                id,
                path: key,
                _marker: PhantomData,
            };
        }
        let id = alloc_id();
        self.path_to_id.insert(Arc::clone(&key), id);

        #[cfg(not(target_arch = "wasm32"))]
        {
            let (asset, state) = decode_image_with_state(&key);
            self.images.insert(id, asset);
            self.image_load_states.insert(id, state);
            self.watch_if_loaded(id, &key);
        }

        #[cfg(target_arch = "wasm32")]
        {
            self.images.insert(id, magenta_fallback());
            self.image_load_states.insert(id, AssetLoadState::Loading);
            spawn_image_fetch_wasm(id, key.to_string(), self.wasm_completions.clone());
        }

        Handle {
            id,
            path: key,
            _marker: PhantomData,
        }
    }

    /// Whether the image `id` finished loading with a failure (so a new request should retry it).
    pub(super) fn is_failed(&self, id: AssetId) -> bool {
        matches!(
            self.image_load_states.get(&id),
            Some(AssetLoadState::Failed(_))
        )
    }

    /// Loads a **failed** image again, under the same handle and key. Returns `false` (and does
    /// nothing) when the handle is unknown or did not fail.
    ///
    /// A failure is cached on purpose — see [`load_image`](Self::load_image) — so before this a
    /// file repaired on disk, or a web fetch that failed once on a flaky connection, served magenta
    /// for the rest of the session. The retry reads the handle's own key, so a file created after
    /// the first attempt is found even though its path would now canonicalize differently.
    ///
    /// Native decodes synchronously; on success the key is queued for the GPU re-upload `App`
    /// already does for hot reloads. On wasm the image is fetched again and arrives through the
    /// normal async completion path (state `Loading` until then).
    pub fn retry_failed_image(&mut self, handle: &Handle<ImageAsset>) -> bool {
        let id = handle.id;
        if !self.is_failed(id) {
            return false;
        }
        let key = Arc::clone(&handle.path);

        #[cfg(not(target_arch = "wasm32"))]
        {
            let (asset, state) = decode_image_with_state(&key);
            let loaded = matches!(state, AssetLoadState::Loaded);
            self.images.insert(id, asset);
            self.image_load_states.insert(id, state);
            if loaded {
                self.watch_if_loaded(id, &key);
                self.refreshed.push(key.to_string());
            }
        }

        #[cfg(target_arch = "wasm32")]
        {
            self.image_load_states.insert(id, AssetLoadState::Loading);
            spawn_image_fetch_wasm(id, key.to_string(), self.wasm_completions.clone());
        }
        true
    }

    /// Registers the hot-reload watch for an image that loaded successfully.
    ///
    /// Only loaded images are watched — `notify` cannot watch non-existent paths on macOS/Linux,
    /// and silently failing to register would mean a later file-create never triggers a reload.
    /// A failed image is retried with [`retry_failed_image`](Self::retry_failed_image) instead.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn watch_if_loaded(&mut self, id: AssetId, key: &Arc<str>) {
        if !matches!(
            self.image_load_states.get(&id),
            Some(AssetLoadState::Loaded)
        ) {
            return;
        }
        // Watch the resolved file (the one that exists under the asset root), and map its key
        // back to the logical image key so a change reloads under `path_to_id`'s key. In a
        // packaged / foreign-cwd layout the logical path is not watchable; the resolved one is.
        let resolved = crate::asset_path::resolve(&**key);
        if let Some(ref mut w) = self._watcher {
            let _ = w.watch(&resolved, RecursiveMode::NonRecursive);
        }
        self.watched_resolved_to_logical
            .insert(asset_key(&resolved), Arc::clone(key));
    }

    /// Registers an image already in memory under `key`, returning a handle — **no file is read**.
    ///
    /// For art embedded at compile time with `include_bytes!` (a single-file / jam build) or an
    /// image produced at runtime. The `key` is used **verbatim** as both the cache key and the
    /// handle path, so a [`Sprite::with_handle`](crate::Sprite::with_handle) — or a
    /// [`Sprite::textured(key)`](crate::Sprite::textured) naming the same string — renders it
    /// exactly like a path-loaded image. It is a *logical identifier*, not a path: it is never
    /// resolved against the asset root or canonicalized, so it cannot collide with a real file and
    /// needs no `assets/` on disk. Loading the same `key` again returns the cached handle (the
    /// bytes are ignored on a hit).
    ///
    /// Cross-platform: unlike [`load_image`](Self::load_image), which fetches asynchronously on
    /// wasm, this decodes synchronously on every target because the bytes are already present —
    /// which is what makes `include_bytes!` art work in a single-file wasm build.
    ///
    /// On a decode failure (corrupt bytes) a magenta 1×1 fallback is stored and the failure is
    /// recorded via [`asset_failures`](crate::asset_path::asset_failures), exactly like a path load.
    pub fn load_image_bytes(&mut self, key: impl Into<String>, bytes: &[u8]) -> Handle<ImageAsset> {
        let key: Arc<str> = Arc::from(key.into());
        if let Some(&id) = self.path_to_id.get(&key) {
            return Handle {
                id,
                path: key,
                _marker: PhantomData,
            };
        }
        let id = alloc_id();
        self.path_to_id.insert(Arc::clone(&key), id);
        let (asset, state) = decode_bytes_with_state(&key, bytes);
        self.images.insert(id, asset);
        self.image_load_states.insert(id, state);
        Handle {
            id,
            path: key,
            _marker: PhantomData,
        }
    }

    /// Returns the load state for a handle.
    ///
    /// Returns `AssetLoadState::Failed` for an unknown handle.
    pub fn load_state(&self, handle: &Handle<ImageAsset>) -> AssetLoadState {
        self.image_load_states
            .get(&handle.id)
            .cloned()
            .unwrap_or_else(|| AssetLoadState::Failed("unknown handle".into()))
    }

    /// Returns a list of image handles that failed to load (for debugging).
    pub fn failed_images(&self) -> Vec<AssetId> {
        self.image_load_states
            .iter()
            .filter_map(|(&id, state)| matches!(state, AssetLoadState::Failed(_)).then_some(id))
            .collect()
    }

    /// Returns the number of currently cached image assets.
    pub fn image_count(&self) -> usize {
        self.images.len()
    }

    /// Returns the CPU-side image data.
    pub fn get_image(&self, handle: &Handle<ImageAsset>) -> Option<&ImageAsset> {
        self.images.get(&handle.id)
    }

    /// Looks up an image asset directly by id (for asset browsers).
    pub fn get_image_by_id(&self, id: AssetId) -> Option<&ImageAsset> {
        self.images.get(&id)
    }

    /// Returns the list of currently loaded image assets (for asset browsers).
    pub fn image_list(&self) -> Vec<ImageEntry> {
        self.path_to_id
            .iter()
            .filter_map(|(path, &id)| {
                self.images.get(&id).map(|img| ImageEntry {
                    path: path.to_string(),
                    id,
                    width: img.width,
                    height: img.height,
                })
            })
            .collect()
    }

    /// CPU-side images paired with their cache keys for lazy GPU upload.
    ///
    /// **Borrowed, and it has to stay borrowed.** `App` calls this from the render stage on
    /// *every* frame, and the caller discards nearly every item — `has_texture_key` is already
    /// true for everything except an image loaded since the last frame, which is almost always
    /// nothing. Returning `Vec<(String, ImageAsset)>` therefore allocated one `String` per
    /// loaded image plus the `Vec`, every frame, to throw all of it away. The keys are
    /// `Arc<str>` in the map, so copying them was pure waste even before the discard.
    ///
    /// The steady-state cost is now zero allocations. Do not "simplify" this back to a `Vec`.
    pub(crate) fn image_assets_for_gpu(&self) -> impl Iterator<Item = (&str, &ImageAsset)> + '_ {
        self.path_to_id
            .iter()
            .filter_map(|(path, id)| self.images.get(id).map(|img| (&**path, img)))
    }
}

/// Why a decode failed: which step (`"image file read failed"` / `"image decode failed"`) and
/// the underlying error. Kept apart so both historical message shapes survive unchanged.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct DecodeError {
    kind: &'static str,
    detail: String,
}

#[cfg(not(target_arch = "wasm32"))]
impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.detail)
    }
}

/// Reads and decodes `path` (resolved against the asset root) without recording anything.
///
/// Whether a failure *is* a reportable load failure depends on the caller — an initial load
/// records it, a hot reload only warns (see [`AssetServer::reload_images`]).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn try_decode_image(path: &str) -> Result<ImageAsset, DecodeError> {
    // Resolved only for the read; `path` remains the asset's key and handle path.
    let bytes = std::fs::read(crate::asset_path::resolve(path)).map_err(|e| DecodeError {
        kind: "image file read failed",
        detail: e.to_string(),
    })?;
    let img = image::load_from_memory(&bytes).map_err(|e| DecodeError {
        kind: "image decode failed",
        detail: e.to_string(),
    })?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Ok(ImageAsset {
        data: Arc::new(rgba.into_raw()),
        width: w,
        height: h,
    })
}

/// An initial load: decode, and on failure record it (panicking in strict mode) and fall back to
/// magenta.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn decode_image_with_state(path: &str) -> (ImageAsset, AssetLoadState) {
    match try_decode_image(path) {
        Ok(asset) => (asset, AssetLoadState::Loaded),
        Err(e) => {
            crate::asset_path::record_failure(path, &e);
            let msg = format!("{} '{path}': {}", e.kind, e.detail);
            (magenta_fallback(), AssetLoadState::Failed(msg))
        }
    }
}

/// Decodes image `bytes` that are already in memory (an `include_bytes!` asset, or one generated
/// at runtime). Nothing is read from disk, so this is cross-platform; `key` is only used to name a
/// decode failure. Mirrors [`decode_image_with_state`] minus the filesystem read.
pub(super) fn decode_bytes_with_state(key: &str, bytes: &[u8]) -> (ImageAsset, AssetLoadState) {
    match image::load_from_memory(bytes) {
        Ok(img) => {
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            (
                ImageAsset {
                    data: Arc::new(rgba.into_raw()),
                    width: w,
                    height: h,
                },
                AssetLoadState::Loaded,
            )
        }
        Err(e) => {
            let msg = format!("embedded image decode failed '{key}': {e}");
            crate::asset_path::record_failure(key, format!("embedded image decode failed: {e}"));
            (magenta_fallback(), AssetLoadState::Failed(msg))
        }
    }
}

pub(super) fn magenta_fallback() -> ImageAsset {
    ImageAsset {
        data: Arc::new(vec![255, 0, 255, 255]),
        width: 1,
        height: 1,
    }
}
