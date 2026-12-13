use std::collections::{HashMap, HashSet};

/// Gamepad button identifier.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GamepadButton {
    South,        // A (Xbox) / Cross (PS)
    East,         // B (Xbox) / Circle (PS)
    North,        // Y (Xbox) / Triangle (PS)
    West,         // X (Xbox) / Square (PS)
    LeftBumper,   // LB / L1
    RightBumper,  // RB / R1
    LeftTrigger,  // LT / L2 (digital)
    RightTrigger, // RT / R2 (digital)
    Select,
    Start,
    LeftThumb,
    RightThumb,
    DPadUp,
    DPadDown,
    DPadLeft,
    DPadRight,
}

/// Gamepad axis identifier.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GamepadAxis {
    LeftStickX,
    LeftStickY,
    RightStickX,
    RightStickY,
    LeftTrigger,  // L2/LT analog (0.0 ~ 1.0)
    RightTrigger, // R2/RT analog (0.0 ~ 1.0)
    DPadX,
    DPadY,
}

/// Dead zone for an axis whose device reports none (gilrs' own default).
const DEADZONE: f32 = 0.1;

/// Axis changes smaller than this are ignored (the threshold of `gilrs`' `Jitter` filter).
#[cfg(not(target_arch = "wasm32"))]
const JITTER: f32 = 0.01;

/// Radial dead zone over one stick: inside the zone both axes read 0, outside it the magnitude is
/// rescaled so it still runs from 0 to 1. The formula of `gilrs`' `deadzone` filter, which is
/// switched off (see `new_gilrs`) so that both backends go through this one.
fn radial_deadzone(x: f32, y: f32, threshold: f32) -> (f32, f32) {
    let magnitude = (x * x + y * y).sqrt().min(1.0);
    if magnitude <= threshold {
        (0.0, 0.0)
    } else {
        let norm = (magnitude - threshold) / (1.0 - threshold) / magnitude;
        (x * norm, y * norm)
    }
}

/// `axis` as a game reads it, from the raw values a backend stored. `zones` holds the device's own
/// dead zone per axis; each axis of a pair is cut at its own, as `gilrs` does.
///
/// Unlike `gilrs`, both halves of a pair are computed from their **latest raw** values (`gilrs`
/// pairs the moved axis with the other one's previous filtered value), so a diagonal comes out
/// slightly different, and does not depend on which axis reported first.
fn filtered(
    axes: &HashMap<GamepadAxis, f32>,
    zones: &HashMap<GamepadAxis, f32>,
    axis: GamepadAxis,
) -> f32 {
    use GamepadAxis as A;
    let raw = |a| axes.get(&a).copied().unwrap_or(0.0);
    let zone = zones.get(&axis).copied().unwrap_or(DEADZONE);
    let pair = |x, y| radial_deadzone(raw(x), raw(y), zone);
    match axis {
        A::LeftStickX => pair(A::LeftStickX, A::LeftStickY).0,
        A::LeftStickY => pair(A::LeftStickX, A::LeftStickY).1,
        A::RightStickX => pair(A::RightStickX, A::RightStickY).0,
        A::RightStickY => pair(A::RightStickX, A::RightStickY).1,
        A::DPadX => pair(A::DPadX, A::DPadY).0,
        A::DPadY => pair(A::DPadX, A::DPadY).1,
        A::LeftTrigger | A::RightTrigger => radial_deadzone(raw(axis), 0.0, zone).0,
    }
}

/// Builds `gilrs` without its default filters. [`next_gilrs_event`] re-applies the D-pad one; the
/// dead zone and jitter filters live in [`GamepadState`].
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn new_gilrs() -> Option<gilrs::Gilrs> {
    gilrs::GilrsBuilder::new()
        .with_default_filters(false)
        // Updated by hand *after* filtering, as the default pipeline does.
        .set_update_state(false)
        .build()
        .ok()
}

/// The next event, with the dead zone the device reports for the axis it moved.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn next_gilrs_event(gilrs: &mut gilrs::Gilrs) -> Option<(gilrs::Event, f32)> {
    use gilrs::ev::filter::{axis_dpad_to_button, Filter};
    use gilrs::EventType;
    let event = gilrs.next_event().filter_ev(&axis_dpad_to_button, gilrs)?;
    gilrs.update(&event);
    let zone = match event.event {
        EventType::AxisChanged(_, _, code) | EventType::ButtonChanged(_, _, code) => {
            gilrs.gamepad(event.id).deadzone(code)
        }
        _ => None,
    };
    Some((event, zone.unwrap_or(DEADZONE)))
}

/// The devices already plugged in when the backend started.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn startup_pads(gilrs: Option<&gilrs::Gilrs>) -> Vec<usize> {
    #[cfg(test)]
    {
        // Replaces the real devices, so a pad plugged into the test machine changes nothing.
        let ids = TEST_STARTUP_PADS.with(|p| p.borrow().clone());
        if !ids.is_empty() {
            return ids;
        }
    }
    gilrs
        .into_iter()
        .flat_map(|g| g.gamepads().map(|(id, _)| usize::from(id)))
        .collect()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
thread_local! {
    /// Test-only: devices `startup_pads` reports on this thread, there being no real ones.
    pub(crate) static TEST_STARTUP_PADS: std::cell::RefCell<Vec<usize>> = Default::default();
}

struct Slot {
    pressed: HashSet<GamepadButton>,
    just_pressed: HashSet<GamepadButton>,
    just_released: HashSet<GamepadButton>,
    axes: HashMap<GamepadAxis, f32>,
    /// The axis values as the previous frame left them — snapshotted by [`flush`](Self::flush),
    /// so an axis binding can report a threshold *crossing* instead of a level.
    prev_axes: HashMap<GamepadAxis, f32>,
    /// The dead zone this device reports per axis; absent means [`DEADZONE`].
    zones: HashMap<GamepadAxis, f32>,
}

impl Slot {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn new() -> Self {
        Self {
            pressed: HashSet::new(),
            just_pressed: HashSet::new(),
            just_released: HashSet::new(),
            axes: HashMap::new(),
            prev_axes: HashMap::new(),
            zones: HashMap::new(),
        }
    }

    fn flush(&mut self) {
        self.just_pressed.clear();
        self.just_released.clear();
        // Copy, not clone: the map keeps its capacity, so this allocates only while warming up.
        self.prev_axes.clear();
        self.prev_axes
            .extend(self.axes.iter().map(|(&axis, &value)| (axis, value)));
    }

    /// Folds a **full held-button snapshot** into this slot, *accumulating* the `just_*` edges.
    ///
    /// The edge policy is the whole point, and it must match the event-driven `gilrs` path
    /// (`process_event`), which `insert`s into `just_pressed`/`just_released` and lets [`flush`]
    /// — once per frame — be the only thing that clears them. A snapshot backend that *assigns*
    /// the diff instead silently drops inputs, because it is polled far more often than once per
    /// frame: `about_to_wait` runs once per event-loop **iteration**, and input events wake the
    /// loop, so during any mouse movement several snapshots land between two frames. The second
    /// one computes an empty diff (`pressed` already holds the button) and wipes the edge the
    /// first one recorded, before the frame ever read it.
    ///
    /// Deliberately **not** `#[cfg(target_os = "macos")]` even though the GameController backend
    /// is its only caller: a macOS-gated test never runs in CI (the macOS job only builds), and
    /// this is exactly the "share the policy, not the implementation" rule the repo applies to
    /// cfg-split backends. Keeping it un-gated is what lets the regression test run everywhere.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn apply_snapshot(&mut self, buttons: &[(GamepadButton, bool)], axes: &[(GamepadAxis, f32)]) {
        let held = || buttons.iter().filter(|(_, down)| *down).map(|&(b, _)| b);
        for button in held() {
            if !self.pressed.contains(&button) {
                self.just_pressed.insert(button);
            }
        }
        self.just_released.extend(
            self.pressed
                .iter()
                .copied()
                .filter(|&was| held().all(|b| b != was)),
        );
        // Refilled, not replaced: this runs on every event-loop wake.
        self.pressed.clear();
        self.pressed.extend(held());
        self.axes.clear();
        self.axes.extend(axes.iter().copied());
    }
}

/// ECS resource holding gamepad input state.
///
/// Supports up to 4 gamepads (slots 0–3).
/// Automatically inserted by `App::new()`; no manual registration required.
///
/// # Native only — on wasm this resource never reports input
///
/// The backend is `gilrs`, which is compiled out under `target_arch = "wasm32"`; there is no
/// Web Gamepad API replacement. The resource is still inserted and every method still answers,
/// so a web build **compiles and runs** — `is_connected` / `any_connected` / `is_pressed` /
/// `just_pressed` / `just_released` just stay `false`, `primary` stays `None`, and `axis` stays
/// `0.0`, forever. Nothing logs a warning.
///
/// Give any wasm-targeted game a keyboard or touch path; do not gate play on a pad.
///
/// # Example
/// ```ignore
/// // Slot 0 (first connected pad)
/// if let Some(gs) = world.resource::<GamepadState>() {
///     if gs.just_pressed(0, GamepadButton::South) { /* jump */ }
///     let lx = gs.axis(0, GamepadAxis::LeftStickX);
/// }
/// ```
#[derive(Default)]
pub struct GamepadState {
    slots: [Option<Slot>; 4],
    /// The device each slot belongs to, as the backend identifies it.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    ids: [Option<usize>; 4],
}

impl GamepadState {
    // ── Public query methods ───────────────────────────────────────────────────

    /// Returns `true` if the `pad` slot is connected.
    pub fn is_connected(&self, pad: usize) -> bool {
        pad < 4 && self.slots[pad].is_some()
    }

    /// Returns `true` if at least one gamepad is connected.
    pub fn any_connected(&self) -> bool {
        self.slots.iter().any(|s| s.is_some())
    }

    /// Slot index of the first connected gamepad.
    pub fn primary(&self) -> Option<usize> {
        self.slots.iter().position(|s| s.is_some())
    }

    /// Returns `true` if `button` is held in slot `pad`.
    pub fn is_pressed(&self, pad: usize, button: GamepadButton) -> bool {
        self.slot(pad).is_some_and(|s| s.pressed.contains(&button))
    }

    /// Returns `true` if `button` was pressed this frame in slot `pad`.
    pub fn just_pressed(&self, pad: usize, button: GamepadButton) -> bool {
        self.slot(pad)
            .is_some_and(|s| s.just_pressed.contains(&button))
    }

    /// Returns `true` if `button` was released this frame in slot `pad`.
    pub fn just_released(&self, pad: usize, button: GamepadButton) -> bool {
        self.slot(pad)
            .is_some_and(|s| s.just_released.contains(&button))
    }

    /// Returns the `axis` value for slot `pad` (−1.0 ~ 1.0).
    ///
    /// A dead zone is already applied, by one formula on every backend: radial over each stick and
    /// the D-pad, per axis for the triggers, the remaining range rescaled to reach 1.0. Its size is
    /// the device's own where `gilrs` reports one, otherwise 0.1 (always 0.1 on macOS).
    pub fn axis(&self, pad: usize, axis: GamepadAxis) -> f32 {
        self.slot(pad)
            .map_or(0.0, |s| filtered(&s.axes, &s.zones, axis))
    }

    /// The value `axis` had at the end of the previous frame (`0.0` if unknown). Used by
    /// [`InputMap`](crate::InputMap) to detect an axis binding crossing its threshold.
    pub(crate) fn previous_axis(&self, pad: usize, axis: GamepadAxis) -> f32 {
        self.slot(pad)
            .map_or(0.0, |s| filtered(&s.prev_axes, &s.zones, axis))
    }

    fn slot(&self, pad: usize) -> Option<&Slot> {
        self.slots.get(pad)?.as_ref()
    }

    // ── Slot assignment (shared by every backend) ──────────────────────────────

    /// The slot of device `id`, giving it the lowest free one on first sight. `None` when all
    /// four are taken. A device keeps its slot until it is disconnected, whatever the others do.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn connect_pad(&mut self, id: usize) -> Option<usize> {
        if let Some(idx) = self.slot_of(id) {
            return Some(idx);
        }
        let idx = self.slots.iter().position(|s| s.is_none())?;
        self.slots[idx] = Some(Slot::new());
        self.ids[idx] = Some(id);
        Some(idx)
    }

    /// Connects the devices that were already there when the backend started: `gilrs` sends no
    /// `Connected` event for them on Linux, and input from a pad with no slot is dropped.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn seed_pads(&mut self, ids: impl IntoIterator<Item = usize>) {
        for id in ids {
            self.connect_pad(id);
        }
    }

    /// Frees the slot of every device `present` no longer reports.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn retain_pads(&mut self, present: impl Fn(usize) -> bool) {
        for (slot, id) in self.slots.iter_mut().zip(&mut self.ids) {
            if id.is_some_and(|id| !present(id)) {
                *slot = None;
                *id = None;
            }
        }
    }

    /// One poll of a snapshot backend. `current` lists the devices present now and `held` the ones
    /// of the previous poll, which is what keeps them alive until the comparison is over: an id
    /// that is an object address cannot be reused by a newcomer while the old object lives.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn sync_pads<T>(
        &mut self,
        held: &mut Vec<T>,
        current: &mut Vec<T>,
        id_of: impl Fn(&T) -> usize,
        mut apply: impl FnMut(&mut Self, &T),
    ) {
        // Free the unplugged slots first, so a newcomer can take one in the same poll.
        self.retain_pads(|id| current.iter().any(|c| id_of(c) == id));
        for device in current.iter() {
            apply(self, device);
        }
        // Swapped, not reallocated: this runs on every event-loop wake.
        std::mem::swap(held, current);
        current.clear();
    }

    /// An analog value from an event backend. `jitter` drops a change smaller than [`JITTER`] from
    /// the value the game currently reads (after the dead zone), the comparison `gilrs` makes. It
    /// compares a raw value with an output, so it does not bound the raw step: with a 0.1 zone,
    /// 0.554 → 0.505 is dropped, because 0.505 is next to the 0.504 being read.
    #[cfg(not(target_arch = "wasm32"))]
    fn set_analog(&mut self, id: usize, axis: GamepadAxis, value: f32, zone: f32, jitter: bool) {
        if let Some(slot) = self.slot_mut(id) {
            let read = filtered(&slot.axes, &slot.zones, axis);
            if jitter && value != 0.0 && (value - read).abs() < JITTER {
                return;
            }
            slot.zones.insert(axis, zone);
            slot.axes.insert(axis, value);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn slot_of(&self, id: usize) -> Option<usize> {
        self.ids.iter().position(|&held| held == Some(id))
    }

    // ── Internal event handling (called only from App) ─────────────────────────

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn process_event(&mut self, event: gilrs::Event, zone: f32) {
        use gilrs::EventType;

        let gid = usize::from(event.id);

        match event.event {
            EventType::Connected => {
                self.connect_pad(gid);
            }
            EventType::Disconnected => self.retain_pads(|id| id != gid),
            EventType::ButtonPressed(btn, _) => {
                if let Some(gb) = map_button(btn) {
                    if let Some(slot) = self.slot_mut(gid) {
                        slot.pressed.insert(gb);
                        slot.just_pressed.insert(gb);
                    }
                }
            }
            EventType::ButtonReleased(btn, _) => {
                if let Some(gb) = map_button(btn) {
                    if let Some(slot) = self.slot_mut(gid) {
                        slot.pressed.remove(&gb);
                        slot.just_released.insert(gb);
                    }
                }
            }
            EventType::AxisChanged(axis, value, _) => {
                if let Some(ga) = map_axis(axis) {
                    self.set_analog(gid, ga, value, zone, true);
                }
            }
            // Analog triggers arrive as button values, not as axes.
            EventType::ButtonChanged(btn, value, _) => {
                if let Some(ga) = map_trigger(btn) {
                    self.set_analog(gid, ga, value, zone, false);
                }
            }
            _ => {}
        }
    }

    /// Disconnects every pad, after the gamepad backend has been switched off.
    ///
    /// Without this, a button or stick held at the moment gilrs panicked stays held for the rest
    /// of the session: no release event can ever arrive once the backend is gone. Clearing the
    /// slots also makes `is_connected` tell the truth — the pads are no longer being read. Every
    /// slot is the backend's here: gilrs is never initialised on macOS, whose GameController
    /// backend fills the slots instead, so the gilrs panic path cannot clear one of its pads.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn disconnect_all(&mut self) {
        self.slots = Default::default();
        self.ids = Default::default();
    }

    pub(crate) fn flush(&mut self) {
        for slot in self.slots.iter_mut().flatten() {
            slot.flush();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn slot_mut(&mut self, id: usize) -> Option<&mut Slot> {
        let idx = self.slot_of(id)?;
        self.slots[idx].as_mut()
    }

    /// Apply a poll-based snapshot of one device (the macOS GameController backend; see
    /// `input::gamepad_macos`). Unlike the event-driven gilrs path, this gets the full held-button
    /// set + axis values each frame, so `just_pressed`/`just_released` are derived by diffing the
    /// new held set against the previous one (`pressed` persists across [`flush`], which only clears
    /// the `just_*` edges). Connects the device on first sight.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn apply_pad_snapshot(
        &mut self,
        id: usize,
        buttons: &[(GamepadButton, bool)],
        axes: &[(GamepadAxis, f32)],
    ) {
        self.connect_pad(id);
        if let Some(slot) = self.slot_mut(id) {
            slot.apply_snapshot(buttons, axes);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn map_button(btn: gilrs::Button) -> Option<GamepadButton> {
    use gilrs::Button;
    Some(match btn {
        Button::South => GamepadButton::South,
        Button::East => GamepadButton::East,
        Button::North => GamepadButton::North,
        Button::West => GamepadButton::West,
        Button::LeftTrigger => GamepadButton::LeftBumper,
        Button::RightTrigger => GamepadButton::RightBumper,
        Button::LeftTrigger2 => GamepadButton::LeftTrigger,
        Button::RightTrigger2 => GamepadButton::RightTrigger,
        Button::Select => GamepadButton::Select,
        Button::Start => GamepadButton::Start,
        Button::LeftThumb => GamepadButton::LeftThumb,
        Button::RightThumb => GamepadButton::RightThumb,
        Button::DPadUp => GamepadButton::DPadUp,
        Button::DPadDown => GamepadButton::DPadDown,
        Button::DPadLeft => GamepadButton::DPadLeft,
        Button::DPadRight => GamepadButton::DPadRight,
        _ => return None,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn map_trigger(btn: gilrs::Button) -> Option<GamepadAxis> {
    match btn {
        gilrs::Button::LeftTrigger2 => Some(GamepadAxis::LeftTrigger),
        gilrs::Button::RightTrigger2 => Some(GamepadAxis::RightTrigger),
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn map_axis(axis: gilrs::Axis) -> Option<GamepadAxis> {
    use gilrs::Axis;
    Some(match axis {
        Axis::LeftStickX => GamepadAxis::LeftStickX,
        Axis::LeftStickY => GamepadAxis::LeftStickY,
        Axis::RightStickX => GamepadAxis::RightStickX,
        Axis::RightStickY => GamepadAxis::RightStickY,
        Axis::LeftZ => GamepadAxis::LeftTrigger,
        Axis::RightZ => GamepadAxis::RightTrigger,
        Axis::DPadX => GamepadAxis::DPadX,
        Axis::DPadY => GamepadAxis::DPadY,
        _ => return None,
    })
}

#[cfg(test)]
impl GamepadState {
    /// Test-only: connect `pad` (if needed) and mark `button` as just-pressed + held, as if a
    /// `ButtonPressed` event had arrived this frame. Lets non-`gilrs` tests drive gamepad input.
    pub(crate) fn test_press(&mut self, pad: usize, button: GamepadButton) {
        let slot = self.slots[pad].get_or_insert_with(Slot::new);
        slot.pressed.insert(button);
        slot.just_pressed.insert(button);
    }

    /// Test-only: connect `pad` (if needed) and set `axis` to `value`, as if an `AxisChanged` event
    /// had arrived. Lets non-`gilrs` tests drive analog input (e.g. analog-stick UI navigation).
    pub(crate) fn test_axis(&mut self, pad: usize, axis: GamepadAxis, value: f32) {
        let slot = self.slots[pad].get_or_insert_with(Slot::new);
        slot.axes.insert(axis, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A snapshot backend must **accumulate** press/release edges until the frame's [`flush`],
    /// exactly like the event-driven `gilrs` path does.
    ///
    /// `apply_macos_snapshot` used to *assign* `slot.just_pressed = <diff>`. `flush()` runs once
    /// per frame (`app/schedule.rs`), but the snapshot is taken in `about_to_wait`, which runs
    /// once per event-loop **iteration** — and input events wake the loop, so during any mouse
    /// movement several snapshots land between two frames. The second one sees the button already
    /// in `pressed`, computes an empty diff, and wipes the edge before the frame ever read it:
    /// button presses vanish on macOS whenever the player is also moving the mouse.
    ///
    /// This drives that exact interleaving. It runs on every platform because the edge policy
    /// lives in the un-gated `Slot::apply_snapshot`; a `#[cfg(target_os = "macos")]` test would
    /// never run in CI, since the macOS job only builds.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn snapshot_accumulates_edges_until_flush() {
        let mut slot = Slot::new();

        // Event-loop iteration 1: the button goes down.
        slot.apply_snapshot(&[(GamepadButton::South, true)], &[]);
        assert!(slot.just_pressed.contains(&GamepadButton::South));

        // Iteration 2 — still held, and still no frame boundary, so no flush has run.
        slot.apply_snapshot(&[(GamepadButton::South, true)], &[]);
        assert!(
            slot.just_pressed.contains(&GamepadButton::South),
            "press edge dropped by a second snapshot taken before the frame read it"
        );

        // The frame reads input and only then flushes.
        slot.flush();
        assert!(slot.just_pressed.is_empty(), "flush must clear the edge");
        assert!(
            slot.pressed.contains(&GamepadButton::South),
            "flush must NOT clear the held set"
        );

        // The release edge has the same property.
        slot.apply_snapshot(&[(GamepadButton::South, false)], &[]);
        assert!(slot.just_released.contains(&GamepadButton::South));
        slot.apply_snapshot(&[(GamepadButton::South, false)], &[]);
        assert!(
            slot.just_released.contains(&GamepadButton::South),
            "release edge dropped by a second snapshot taken before the frame read it"
        );
    }

    /// The gilrs panic path: a pad held at that moment must not stay held forever.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn disconnecting_all_pads_releases_what_they_held() {
        let mut gs = GamepadState::default();
        gs.test_press(1, GamepadButton::South);
        gs.test_axis(1, GamepadAxis::LeftStickX, 0.9);

        gs.disconnect_all();

        assert!(!gs.any_connected());
        assert!(!gs.is_pressed(1, GamepadButton::South));
        assert_eq!(gs.axis(1, GamepadAxis::LeftStickX), 0.0);
    }

    /// Unplugging pad A must not move pad B into A's slot (P2 would drive P1).
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn unplugging_one_pad_leaves_the_other_in_its_slot_without_edges() {
        const A: usize = 70;
        const B: usize = 80;
        let held = [(GamepadButton::South, true)];
        let mut gs = GamepadState::default();
        gs.apply_pad_snapshot(A, &[], &[]);
        gs.apply_pad_snapshot(B, &held, &[]);
        gs.flush();

        // A is unplugged: the backend now lists only B.
        gs.retain_pads(|id| id == B);
        gs.apply_pad_snapshot(B, &held, &[]);

        assert!(!gs.is_connected(0));
        assert!(gs.is_pressed(1, GamepadButton::South));
        assert!(!gs.just_pressed(1, GamepadButton::South), "fake press");
        assert!(!gs.just_released(1, GamepadButton::South), "fake release");

        // The next device takes the freed slot.
        assert_eq!(gs.connect_pad(90), Some(0));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn every_backend_reads_axes_through_one_dead_zone() {
        use GamepadAxis as A;
        let mut gs = GamepadState::default();
        gs.apply_pad_snapshot(
            0,
            &[],
            &[
                (A::LeftStickX, 0.05),
                (A::LeftStickY, -0.05),
                (A::RightStickX, DEADZONE),
                (A::LeftTrigger, 0.05),
                (A::RightTrigger, 1.0),
                (A::DPadX, -1.0),
            ],
        );
        for axis in [A::LeftStickX, A::LeftStickY, A::RightStickX, A::LeftTrigger] {
            assert_eq!(gs.axis(0, axis), 0.0, "{axis:?}");
        }
        assert_eq!(gs.axis(0, A::RightTrigger), 1.0);
        assert_eq!(gs.axis(0, A::DPadX), -1.0);

        // Radial: a small Y survives while the stick as a whole is out of the zone.
        gs.apply_pad_snapshot(0, &[], &[(A::LeftStickX, 0.6), (A::LeftStickY, 0.08)]);
        assert!(gs.axis(0, A::LeftStickY) > 0.0);
        // The previous-frame value is filtered too.
        gs.apply_pad_snapshot(0, &[], &[(A::LeftStickX, 0.55)]);
        gs.flush();
        assert!((gs.previous_axis(0, A::LeftStickX) - 0.5).abs() < 1e-6);
    }

    /// A pad plugged in before start sends no `Connected` event, so it is connected by hand.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn analog_triggers_reported_as_button_values_reach_the_trigger_axes() {
        use gilrs::Button;
        let mut gs = GamepadState::default();
        gs.connect_pad(1);
        for button in [Button::LeftTrigger2, Button::RightTrigger2] {
            let axis = map_trigger(button).expect("an analog trigger");
            gs.set_analog(1, axis, 0.55, DEADZONE, false);
            assert!((gs.axis(0, axis) - 0.5).abs() < 1e-6, "{axis:?}");
        }
        assert_eq!(map_trigger(Button::South), None);
    }

    /// 0.554 reads 0.504 and 0.546 reads 0.496: a 0.008 raw step that releases a 0.5 binding.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_small_step_back_across_a_threshold_is_not_jitter() {
        let mut gs = GamepadState::default();
        gs.connect_pad(1);
        let x = GamepadAxis::LeftStickX;
        gs.set_analog(1, x, 0.554, DEADZONE, true);
        assert!(gs.axis(0, x) >= 0.5);
        gs.set_analog(1, x, 0.546, DEADZONE, true);
        assert!(gs.axis(0, x) < 0.5);
        // Within 0.01 of what the game reads is still dropped.
        gs.set_analog(1, x, gs.axis(0, x) + 0.005, DEADZONE, true);
        assert!((gs.axis(0, x) - 0.496).abs() < 0.001);
    }

    /// `gilrs` would pair the new Y with X's previous *filtered* 0.489 and give about 0.533.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_diagonal_is_computed_from_both_latest_raw_values() {
        let mut gs = GamepadState::default();
        gs.connect_pad(1);
        gs.set_analog(1, GamepadAxis::LeftStickX, 0.54, DEADZONE, true);
        gs.set_analog(1, GamepadAxis::LeftStickY, 0.8, DEADZONE, true);
        assert!((gs.axis(0, GamepadAxis::LeftStickX) - 0.538).abs() < 0.001);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn each_device_keeps_its_own_dead_zone() {
        /// `XINPUT_GAMEPAD_LEFT_THUMB_DEADZONE / u16::MAX * 2`, as gilrs derives it.
        const XINPUT: f32 = 7849.0 / 65535.0 * 2.0;
        let mut gs = GamepadState::default();
        gs.connect_pad(1);
        gs.apply_pad_snapshot(2, &[], &[(GamepadAxis::LeftStickX, 0.15)]);
        gs.set_analog(1, GamepadAxis::LeftStickX, 0.15, XINPUT, true);
        assert_eq!(gs.axis(0, GamepadAxis::LeftStickX), 0.0, "drift");
        assert!(gs.axis(1, GamepadAxis::LeftStickX) > 0.0, "macOS uses 0.1");
        gs.set_analog(1, GamepadAxis::LeftStickX, XINPUT, XINPUT, true);
        assert_eq!(gs.axis(0, GamepadAxis::LeftStickX), 0.0, "boundary");
        gs.apply_pad_snapshot(2, &[], &[(GamepadAxis::LeftStickX, DEADZONE)]);
        assert_eq!(gs.axis(1, GamepadAxis::LeftStickX), 0.0, "boundary");
    }

    /// The previous poll's devices must still be alive while slots are compared.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_poll_keeps_the_previous_devices_alive_until_it_has_compared_them() {
        use std::rc::Rc;
        let id_of = |c: &Rc<()>| Rc::as_ptr(c) as usize;
        let mut gs = GamepadState::default();
        let (mut held, mut current) = (Vec::new(), Vec::new());
        let first = Rc::new(());
        let old = Rc::downgrade(&first);
        current.push(first);
        gs.sync_pads(&mut held, &mut current, id_of, |g, c| {
            g.apply_pad_snapshot(id_of(c), &[], &[]);
        });
        assert!(old.upgrade().is_some(), "held between polls");

        current.push(Rc::new(()));
        gs.sync_pads(&mut held, &mut current, id_of, |g, c| {
            assert!(old.upgrade().is_some(), "released before the comparison");
            g.apply_pad_snapshot(id_of(c), &[], &[]);
        });
        assert!(old.upgrade().is_none(), "released afterwards");
        assert!(gs.is_connected(0) && !gs.is_connected(1));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_pad_seeded_at_startup_takes_input_without_a_connected_event() {
        let mut gs = GamepadState::default();
        gs.seed_pads([3, 5]);
        gs.seed_pads([3]); // A late `Connected` for the same device takes no second slot.
        assert!(gs.is_connected(0) && gs.is_connected(1) && !gs.is_connected(2));
        assert!(gs.slot_mut(5).is_some());
    }

    #[test]
    fn default_is_disconnected() {
        let gs = GamepadState::default();
        assert!(!gs.any_connected());
        assert!(gs.primary().is_none());
    }

    #[test]
    fn axis_returns_zero_when_disconnected() {
        let gs = GamepadState::default();
        assert_eq!(gs.axis(0, GamepadAxis::LeftStickX), 0.0);
    }
}
