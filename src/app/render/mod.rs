//! Frame-rendering orchestration for [`App`](crate::App), split across focused
//! submodules:
//!
//! - [`debug_draw`] — `DebugShape` → `DrawRect` conversion.
//! - [`offscreen`] — `OffscreenCamera`/`RenderTarget` offscreen rendering.
//! - [`docked`] — docked-editor render-target handling (native-only).
//! - [`post_lighting`] — post-process + lighting setup/run.
//! - [`frame`] — top-level frame orchestration (`render`, `step_frame`).
//!
//! Each submodule adds methods to the same `App` via separate `impl App` blocks.

mod debug_draw;
mod frame;
mod offscreen;
mod post_lighting;

#[cfg(not(target_arch = "wasm32"))]
mod docked;

/// Clear color for the docked-editor surface (the area egui draws the editor chrome onto, both
/// the warm-up placeholder and the post-scene docked clear).
///
/// Shows the same color as [`DEFAULT_CLEAR_COLOR`](crate::resources::DEFAULT_CLEAR_COLOR) but is
/// intentionally a separate constant: a game changing its own `WindowConfig::clear_color` should
/// not repaint the editor letterbox to match. Unlike `clear_color` this is a raw `wgpu::Color`,
/// i.e. LINEAR — `0.08` here is the `0.3133` sRGB that `DEFAULT_CLEAR_COLOR` stores.
const EDITOR_SURFACE_CLEAR: wgpu::Color = wgpu::Color {
    r: 0.08,
    g: 0.08,
    b: 0.12,
    a: 1.0,
};

/// `WindowConfig::clear_color` / `RenderTarget::clear_color` → the clear value wgpu wants.
///
/// Those fields are sRGB-encoded as authored, like [`Color`](crate::Color) (v0.166.0), while a
/// wgpu clear value is linear on every target the engine renders to — an sRGB surface encodes it
/// on store, a float/linear RT stores it as-is, which is also what the sprite shader writes there.
/// Alpha is coverage and passes through.
pub(crate) fn clear_color_to_wgpu([r, g, b, a]: [f64; 4]) -> wgpu::Color {
    let lin = |c: f64| crate::color::srgb_to_linear(c as f32) as f64;
    wgpu::Color {
        r: lin(r),
        g: lin(g),
        b: lin(b),
        a,
    }
}
