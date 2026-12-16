//! Browser acceptance through the real event loop, adapter and PlayerSystem.
use super::*;
use web_check::{Step, WebCheck};

#[wasm_bindgen::prelude::wasm_bindgen(
    inline_js = "export function padStage(s) { globalThis.setPadStage(s); }"
)]
extern "C" {
    fn padStage(stage: u32);
}

pub(super) fn run() {
    let mut app = build_app();
    let mut stage = 0u32;
    let mut frames = 0u32;
    let mut origin = app
        .world
        .get::<Transform>(app.world.resource::<Survivor>().unwrap().player)
        .unwrap()
        .position;
    padStage(0);
    app.add_system(WebCheck::new("PAD_CHECK", 25.0, move |world, _| {
        frames += 1;
        if frames < 8 { return Step::Pending; }
        let s = world.resource::<Survivor>().unwrap();
        let pos = world.get::<Transform>(s.player).unwrap().position;
        let pads = world.resource::<GamepadState>().unwrap();
        let ok = match stage {
            0 => pads.primary() == Some(0) && pads.axis(0, GamepadAxis::LeftStickX) == 0.0 && pos.distance(origin) < 0.01,
            1 => pads.is_connected(1) && pos.x > origin.x + 0.1,
            2 | 3 | 4 => s.debug_overlay,
            5 => !s.debug_overlay,
            6 => !pads.is_connected(0) && pads.primary() == Some(1) && pos.distance(origin) < 0.01,
            7 | 8 => !pads.any_connected() && pos.distance(origin) < 0.01,
            9 => pads.primary() == Some(0) && pos.y < origin.y - 0.1,
            10 => !pads.any_connected() && pos.x > origin.x + 0.1,
            _ => false,
        };
        if !ok { return Step::fail(format!("stage {stage}: pos={pos:?}, origin={origin:?}, primary={:?}, debug={}", pads.primary(), s.debug_overlay)); }
        if stage == 10 { return Step::pass("dead zone, sparse slots, hold/repress, unplug, denial, mapping, Y polarity and keyboard fallback"); }
        origin = pos;
        stage += 1;
        frames = 0;
        padStage(stage);
        Step::Pending
    }));
    app.run();
}
