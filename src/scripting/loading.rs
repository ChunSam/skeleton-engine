use super::asset::ScriptAsset;
use super::ScriptingLimits;

/// A fresh revision number for every compile, so a runner can tell a hot-reloaded script
/// from the one it ran `on_start` against.
pub(super) fn next_revision() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The engine used only to *parse* scripts. Parse-time limits (expression depth) must match the
/// ones the `ScriptingSystem` runs with, or a script that is legal at run time fails to compile.
pub(super) fn compile_engine(limits: &ScriptingLimits) -> rhai::Engine {
    let mut engine = rhai::Engine::new();
    engine.set_max_expr_depths(limits.max_expr_depth, limits.max_expr_depth);
    engine.set_max_string_size(limits.max_string_size);
    engine.set_max_array_size(limits.max_array_size);
    engine.set_max_map_size(limits.max_map_size);
    engine
}

/// Compiles `source`; a failure is reported loudly (error log + asset failure record) and yields
/// an empty script, so the entity keeps running without crashing the game.
pub(super) fn compile_source(path: &str, source: String, limits: &ScriptingLimits) -> ScriptAsset {
    let engine = compile_engine(limits);
    let ast = engine.compile(&source).unwrap_or_else(|e| {
        // `record_failure` logs at error level and records the failure for
        // `asset_load_failures()` (and panics in strict asset mode).
        crate::asset_path::record_failure(path, format!("script compile failed: {e}"));
        rhai::AST::empty()
    });
    ScriptAsset {
        source,
        ast: std::sync::Arc::new(ast),
        revision: next_revision(),
    }
}

/// Compiles a script from the file at `path`. Handles native/wasm differences.
///
/// On native: reads the file from the filesystem.
/// On wasm: file I/O is unsupported; logs a warning and returns an empty script.
pub(super) fn compile_script_file(path: &str, limits: &ScriptingLimits) -> ScriptAsset {
    #[cfg(not(target_arch = "wasm32"))]
    let source = match std::fs::read_to_string(crate::asset_path::resolve(path)) {
        Ok(s) => s,
        Err(e) => {
            crate::asset_path::record_failure(path, format!("script read failed: {e}"));
            String::new()
        }
    };
    // wasm: no filesystem, so path-based script loading is not supported.
    // (replaces the previous silent empty-script fallback with an explicit warning)
    #[cfg(target_arch = "wasm32")]
    let source = {
        log::warn!(
            "load_script('{path}'): filesystem script loading is not supported on the wasm target"
        );
        String::new()
    };
    compile_source(path, source, limits)
}
