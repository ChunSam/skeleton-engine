//! Standard Web Gamepad snapshots. The shared state owns slots, edges and dead zones.
use super::{GamepadAxis as A, GamepadButton as B, GamepadState};
use wasm_bindgen::JsCast;

pub(crate) fn poll(state: &mut GamepadState) {
    let Some(window) = web_sys::window() else {
        state.disconnect_all();
        return;
    };
    let Ok(devices) = window.navigator().get_gamepads() else {
        // A permission failure must not leave a previously held stick/button latched.
        state.disconnect_all();
        return;
    };
    let valid = |value: wasm_bindgen::JsValue| {
        if value.is_null() || value.is_undefined() {
            return None;
        }
        let pad: web_sys::Gamepad = value.unchecked_into();
        (pad.connected() && pad.mapping() == web_sys::GamepadMappingType::Standard).then_some(pad)
    };
    state.retain_pads(|id| {
        devices
            .iter()
            .filter_map(&valid)
            .any(|p| p.index() as usize == id)
    });
    for pad in devices.iter().filter_map(valid) {
        let raw_buttons = pad.buttons();
        let raw_axes = pad.axes();
        let button = |i: u32| -> (bool, f32) {
            let value = raw_buttons.get(i);
            if value.is_null() || value.is_undefined() {
                return (false, 0.0);
            }
            let b: web_sys::GamepadButton = value.unchecked_into();
            let v = b.value();
            (
                b.pressed(),
                if v.is_finite() {
                    v.clamp(0.0, 1.0) as f32
                } else {
                    0.0
                },
            )
        };
        let axis = |i| {
            raw_axes
                .get(i)
                .as_f64()
                .filter(|v| v.is_finite())
                .unwrap_or(0.0)
                .clamp(-1.0, 1.0) as f32
        };
        let names = [
            B::South,
            B::East,
            B::West,
            B::North,
            B::LeftBumper,
            B::RightBumper,
            B::LeftTrigger,
            B::RightTrigger,
            B::Select,
            B::Start,
            B::LeftThumb,
            B::RightThumb,
            B::DPadUp,
            B::DPadDown,
            B::DPadLeft,
            B::DPadRight,
        ];
        let buttons = std::array::from_fn::<_, 16, _>(|i| (names[i], button(i as u32).0));
        let axes = [
            (A::LeftStickX, axis(0)),
            (A::LeftStickY, axis(1)),
            (A::RightStickX, axis(2)),
            (A::RightStickY, axis(3)),
            (A::LeftTrigger, button(6).1),
            (A::RightTrigger, button(7).1),
            (
                A::DPadX,
                button(15).0 as u8 as f32 - button(14).0 as u8 as f32,
            ),
            (
                A::DPadY,
                button(13).0 as u8 as f32 - button(12).0 as u8 as f32,
            ),
        ];
        state.apply_pad_snapshot(pad.index() as usize, &buttons, &axes);
    }
}
