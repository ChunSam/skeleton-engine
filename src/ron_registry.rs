//! Generic `name → value` registry with native, canonical-path hot-reload.
//!
//! The data-driven config registries (particle configs, dialogue trees, animation clip sets)
//! all share one shape: a `name → value` map plus a `name → source-path` map, a
//! `load(name, path)`, and a `reload_path(path)` that re-reads the file whose canonical source
//! path matches the one `AssetServer::poll_reloads` reports. This module factors that out so the
//! three public registries become thin wrappers that keep their own value and error types.
//!
//! It is also a **fork-friendly extension point**: a game can register its **own** RON-loaded
//! config type — implement [`RonLoadable`] for it and store instances in a [`RonRegistry`] keyed by
//! name, getting the same load-by-path + canonical-path hot-reload the built-in registries use,
//! with no engine fork. See the `ron_registry` example.
//!
//! The data-table registry is intentionally **not** built on this — it stores the path on each
//! value and adds dirty-tracking plus a richer reload outcome, so it stays bespoke.

use std::collections::HashMap;

/// A value type that can be loaded from a RON file on disk.
///
/// Native-only: hot-reload (the sole consumer) does not run on wasm.
#[cfg(not(target_arch = "wasm32"))]
pub trait RonLoadable: Sized {
    /// Error returned by [`load_ron`](RonLoadable::load_ron).
    type Err: std::fmt::Display;
    /// Read and parse the value from the file at `path`.
    fn load_ron(path: &str) -> Result<Self, Self::Err>;
}

/// Generic `name → value` registry. Hot-reload (native) keys off the canonical source path.
///
/// Use it for a game's own RON-loaded config type: implement [`RonLoadable`] and call
/// [`load`](RonRegistry::load) / [`get`](RonRegistry::get) / [`names`](RonRegistry::names).
/// In-memory values need no `RonLoadable` (use [`insert`](RonRegistry::insert)):
///
/// ```
/// use engine::RonRegistry;
/// let mut reg: RonRegistry<i32> = RonRegistry::default();
/// reg.insert("easy", 1);
/// reg.insert("hard", 3);
/// assert_eq!(reg.get("hard"), Some(&3));
/// assert_eq!(reg.names(), vec!["easy".to_string(), "hard".to_string()]);
/// ```
pub struct RonRegistry<V> {
    items: HashMap<String, V>,
    /// `name → canonical source key` (native only). Stored as the `asset_key` so it matches the
    /// canonical path `AssetServer::poll_reloads` reports.
    #[cfg(not(target_arch = "wasm32"))]
    paths: HashMap<String, String>,
}

// Hand-written so `V` need not be `Default`.
impl<V> Default for RonRegistry<V> {
    fn default() -> Self {
        Self {
            items: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            paths: HashMap::new(),
        }
    }
}

impl<V> RonRegistry<V> {
    /// Insert a value directly under `name` (in-memory; records no source path).
    ///
    /// Replacing a value that was [`load`](RonRegistry::load)ed from a file also drops that file
    /// binding: otherwise the next edit of the old file hot-reloaded over the inserted value.
    pub fn insert(&mut self, name: impl Into<String>, value: V) {
        let name = name.into();
        #[cfg(not(target_arch = "wasm32"))]
        self.paths.remove(&name);
        self.items.insert(name, value);
    }

    /// Look up a value by name.
    pub fn get(&self, name: &str) -> Option<&V> {
        self.items.get(name)
    }

    /// Every entry, in no particular order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.items.iter().map(|(n, v)| (n.as_str(), v))
    }

    /// Sorted list of registered names.
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.items.keys().cloned().collect();
        v.sort();
        v
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<V: RonLoadable> RonRegistry<V> {
    /// Load a value from `path` and register it under `name`.
    pub fn load(&mut self, name: impl Into<String>, path: &str) -> Result<(), V::Err> {
        let value = V::load_ron(path)?;
        let name = name.into();
        // Store the canonical key so `reload_path` matches the path poll_reloads reports.
        self.paths
            .insert(name.clone(), crate::asset::asset_key(path).to_string());
        self.items.insert(name, value);
        Ok(())
    }

    /// Re-read the file behind every name whose registered source path matches `path`.
    ///
    /// No-op if nothing is registered for that path; a read/parse failure is logged under the
    /// `what` subsystem tag and leaves the existing value untouched. Both sides are compared as
    /// the files they resolve to, so the canonical path poll_reloads reports, a raw path, and two
    /// spellings of one file all match.
    pub fn reload_path(&mut self, path: &str, what: &str) {
        let target = crate::asset_path::file_identity(path);
        let names: Vec<String> = self
            .paths
            .iter()
            .filter(|(_, p)| crate::asset_path::file_identity(p) == target)
            .map(|(n, _)| n.clone())
            .collect();
        for name in names {
            match V::load_ron(path) {
                Ok(value) => {
                    self.items.insert(name, value);
                }
                Err(e) => {
                    log::warn!("{what}: hot-reload failed for {path}: {e}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_get_names_sorted() {
        let mut reg: RonRegistry<i32> = RonRegistry::default();
        reg.insert("b", 2);
        reg.insert("a", 1);
        assert_eq!(reg.get("a"), Some(&1));
        assert_eq!(reg.get("missing"), None);
        assert_eq!(reg.names(), vec!["a".to_string(), "b".to_string()]);
    }

    /// Replacing a file-loaded value in memory drops the file binding, so editing the old file
    /// no longer reloads over the replacement.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn insert_over_a_loaded_value_unbinds_its_file() {
        struct V(String);
        impl RonLoadable for V {
            type Err = std::io::Error;
            fn load_ron(path: &str) -> Result<Self, Self::Err> {
                Ok(V(std::fs::read_to_string(path)?))
            }
        }

        let path = std::env::temp_dir().join(format!(
            "ron_reg_insert_{}-{:?}.txt",
            std::process::id(),
            std::thread::current().id()
        ));
        let p = path.to_string_lossy().to_string();
        std::fs::write(&path, "from file").unwrap();

        let mut reg: RonRegistry<V> = RonRegistry::default();
        reg.load("config", &p).unwrap();
        reg.insert("config", V("in memory".into()));
        std::fs::write(&path, "edited file").unwrap();
        reg.reload_path(&p, "test");
        let _ = std::fs::remove_file(&path);

        assert_eq!(reg.get("config").unwrap().0, "in memory");
    }

    // The canonical-path hot-reload contract every wrapper relies on: store the canonical key
    // at load, then match a (possibly differently-spelled) path by re-canonicalizing it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn load_then_reload_by_canonical_path() {
        struct V(String);
        impl RonLoadable for V {
            type Err = std::io::Error;
            fn load_ron(path: &str) -> Result<Self, Self::Err> {
                Ok(V(std::fs::read_to_string(crate::asset_path::resolve(
                    path,
                ))?))
            }
        }

        let path = std::env::temp_dir().join(format!("ron_reg_{}.txt", std::process::id()));
        let p = path.to_string_lossy().to_string();
        std::fs::write(&path, "one").expect("write");

        let mut reg: RonRegistry<V> = RonRegistry::default();
        reg.load("k", &p).expect("load");
        assert_eq!(reg.get("k").unwrap().0, "one");

        std::fs::write(&path, "two").expect("rewrite");
        reg.reload_path(crate::asset::asset_key(&p).as_ref(), "test");
        assert_eq!(
            reg.get("k").unwrap().0,
            "two",
            "reload must match the canonical path poll_reloads reports"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn reload_path_updates_every_name_bound_to_the_file() {
        struct V(String);
        impl RonLoadable for V {
            type Err = std::io::Error;
            fn load_ron(path: &str) -> Result<Self, Self::Err> {
                Ok(V(std::fs::read_to_string(path)?))
            }
        }

        let path = std::env::temp_dir().join(format!("ron_reg_alias_{}.txt", std::process::id()));
        let p = path.to_string_lossy().to_string();
        std::fs::write(&path, "one").unwrap();
        let mut reg: RonRegistry<V> = RonRegistry::default();
        for name in ["a", "b", "c", "d"] {
            reg.load(name, &p).unwrap();
        }
        std::fs::write(&path, "two").unwrap();
        reg.reload_path(&p, "test");
        let _ = std::fs::remove_file(&path);

        for name in ["a", "b", "c", "d"] {
            assert_eq!(reg.get(name).unwrap().0, "two", "{name} is stale");
        }
    }
}
