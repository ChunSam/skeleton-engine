mod gamepad;
/// macOS GameController backend (gilrs can't read modern pads there). Polled from the app loop.
#[cfg(target_os = "macos")]
pub(crate) mod gamepad_macos;
#[cfg(target_arch = "wasm32")]
pub(crate) mod gamepad_web;
mod map;
mod state;
mod touch;

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(target_os = "macos", allow(unused_imports))]
pub(crate) use gamepad::new_gilrs;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use gamepad::TEST_STARTUP_PADS;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use gamepad::{next_gilrs_event, startup_pads};
pub use gamepad::{GamepadAxis, GamepadButton, GamepadState};
pub use map::{AxisBinding, Binding, BindingCapture, BindingError, BindingProfile, InputMap};
pub use state::InputState;
pub use touch::TouchState;
