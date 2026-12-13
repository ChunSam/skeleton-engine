//! macOS GameController-framework gamepad backend.
//!
//! On macOS the IOKit-HID `gilrs` backend can't read modern Bluetooth/USB Xbox & PS5 pads — Apple's
//! GameController framework claims them (their HID device shows
//! `IOUserServerName = com.apple.gamecontroller.driver.*`), so gilrs enumerates the pad but gets
//! zero input reports. This module polls the GameController framework each frame and feeds the
//! engine's [`GamepadState`] instead; `gilrs` is left uninitialized on macOS (see `App::new`).
//!
//! The bug and this backend's premise were confirmed empirically with the `gamepad_probe` example
//! (gilrs/HID reads all-zero while GameController reads full stick/button/trigger input).

// Self-contained OS gate: the `mod` declaration in `input/mod.rs` is already cfg-gated, but
// pinning it here too means the file can never be compiled on Linux/CI (where the objc2
// GameController bindings don't exist) even if an extra include path is added later.
#![cfg(target_os = "macos")]

use crate::input::{GamepadAxis, GamepadButton, GamepadState};
use objc2::rc::Retained;
use objc2_game_controller::{GCController, GCExtendedGamepad};
use std::cell::RefCell;

/// Polls the GameController framework and writes each connected pad into `state`. A controller
/// keeps the slot it was first given (identified by its object address); unplugging another pad does not move it.
///
/// Stick / D-pad Y is negated to match the engine's `AxisBinding` convention (up = −Y), so games
/// written against the gilrs path behave identically on macOS.
pub(crate) fn poll(state: &mut GamepadState) {
    // SAFETY: `GCController::controllers()` and the element accessors are read on the main thread
    // (this runs from the winit event loop), where the framework services its run loop and updates
    // the element snapshots. Each call only reads a retained snapshot value.
    let controllers = unsafe { GCController::controllers() };
    let id_of = |c: &Retained<GCController>| Retained::as_ptr(c) as usize;
    HELD.with_borrow_mut(|(held, current)| {
        current.extend((0..controllers.len()).filter_map(|i| controllers.get_retained(i)));
        state.sync_pads(held, current, id_of, |state, controller| {
            let id = id_of(controller);
            match unsafe { controller.extendedGamepad() } {
                Some(gp) => {
                    let (buttons, axes) = unsafe { read_extended(&gp) };
                    state.apply_pad_snapshot(id, &buttons, &axes);
                }
                // Connected but no extended (dual-stick) profile — keep the slot present but empty.
                None => state.apply_pad_snapshot(id, &[], &[]),
            }
        });
    });
}

thread_local! {
    /// The controllers of the previous poll and the scratch list for this one (main thread only).
    /// See [`GamepadState::sync_pads`] for why the previous ones stay retained.
    static HELD: RefCell<(Controllers, Controllers)> = Default::default();
}

type Controllers = Vec<Retained<GCController>>;

type Buttons = [(GamepadButton, bool); 16];
type Axes = [(GamepadAxis, f32); 8];

/// Reads the buttons + axis values from a `GCExtendedGamepad`, on the stack.
///
/// # Safety
/// Must be called on the main thread (see [`poll`]).
unsafe fn read_extended(gp: &GCExtendedGamepad) -> (Buttons, Axes) {
    use GamepadButton as B;
    let dpad = gp.dpad();
    let buttons = [
        // Face buttons.
        (B::South, gp.buttonA().isPressed()),
        (B::East, gp.buttonB().isPressed()),
        (B::West, gp.buttonX().isPressed()),
        (B::North, gp.buttonY().isPressed()),
        // Shoulders + triggers (as digital buttons).
        (B::LeftBumper, gp.leftShoulder().isPressed()),
        (B::RightBumper, gp.rightShoulder().isPressed()),
        (B::LeftTrigger, gp.leftTrigger().isPressed()),
        (B::RightTrigger, gp.rightTrigger().isPressed()),
        // Menu / Options → Start / Select. `buttonOptions` is absent on pads that lack it.
        (B::Start, gp.buttonMenu().isPressed()),
        (B::Select, gp.buttonOptions().is_some_and(|b| b.isPressed())),
        // Thumbstick clicks (optional on some pads).
        (
            B::LeftThumb,
            gp.leftThumbstickButton().is_some_and(|b| b.isPressed()),
        ),
        (
            B::RightThumb,
            gp.rightThumbstickButton().is_some_and(|b| b.isPressed()),
        ),
        // D-pad (buttons).
        (B::DPadUp, dpad.up().isPressed()),
        (B::DPadDown, dpad.down().isPressed()),
        (B::DPadLeft, dpad.left().isPressed()),
        (B::DPadRight, dpad.right().isPressed()),
    ];

    // Axes — negate Y so up = −Y (engine `AxisBinding` convention; matches the gilrs path).
    let ls = gp.leftThumbstick();
    let rs = gp.rightThumbstick();
    let axes = [
        (GamepadAxis::LeftStickX, ls.xAxis().value()),
        (GamepadAxis::LeftStickY, -ls.yAxis().value()),
        (GamepadAxis::RightStickX, rs.xAxis().value()),
        (GamepadAxis::RightStickY, -rs.yAxis().value()),
        (GamepadAxis::LeftTrigger, gp.leftTrigger().value()),
        (GamepadAxis::RightTrigger, gp.rightTrigger().value()),
        (GamepadAxis::DPadX, dpad.xAxis().value()),
        (GamepadAxis::DPadY, -dpad.yAxis().value()),
    ];

    (buttons, axes)
}
