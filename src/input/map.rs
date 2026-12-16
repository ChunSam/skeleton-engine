use std::collections::HashMap;
use std::hash::Hash;

use winit::keyboard::KeyCode;

use crate::input::gamepad::{GamepadAxis, GamepadButton, GamepadState};
use crate::input::state::InputState;

/// Portable binding stored using stable names rather than platform enum discriminants.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Binding {
    Key(String),
    Button(String),
    Axis {
        name: String,
        positive: bool,
        threshold: f32,
    },
}

/// A partial profile: only listed actions replace their defaults. Use stable action IDs.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BindingProfile<A> {
    pub actions: Vec<(A, Vec<Binding>)>,
}

/// Invalid or ambiguous profile. Applying a rejected profile never changes the map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingError(pub String);

impl std::fmt::Display for BindingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for BindingError {}

const BUTTONS: &[GamepadButton] = &[
    GamepadButton::South,
    GamepadButton::East,
    GamepadButton::North,
    GamepadButton::West,
    GamepadButton::LeftBumper,
    GamepadButton::RightBumper,
    GamepadButton::LeftTrigger,
    GamepadButton::RightTrigger,
    GamepadButton::Select,
    GamepadButton::Start,
    GamepadButton::LeftThumb,
    GamepadButton::RightThumb,
    GamepadButton::DPadUp,
    GamepadButton::DPadDown,
    GamepadButton::DPadLeft,
    GamepadButton::DPadRight,
];
const AXES: &[GamepadAxis] = &[
    GamepadAxis::LeftStickX,
    GamepadAxis::LeftStickY,
    GamepadAxis::RightStickX,
    GamepadAxis::RightStickY,
    GamepadAxis::LeftTrigger,
    GamepadAxis::RightTrigger,
    GamepadAxis::DPadX,
    GamepadAxis::DPadY,
];

/// Captures one fresh key/button after all opener inputs have been released.
/// Escape is reserved for cancellation by the caller. Simultaneous edges are ignored.
pub struct BindingCapture {
    armed: bool,
    keys: Vec<(&'static str, KeyCode)>,
}
impl Default for BindingCapture {
    fn default() -> Self {
        Self {
            armed: false,
            keys: crate::input_script::key_names()
                .into_iter()
                .filter_map(|name| crate::input_script::key_from_name(name).map(|key| (name, key)))
                .collect(),
        }
    }
}
impl BindingCapture {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn poll(&mut self, input: &InputState, pads: &GamepadState) -> Option<Binding> {
        let keys = || self.keys.iter().copied();
        if !self.armed {
            self.armed = !keys().any(|(_, k)| input.is_pressed(k))
                && !(0..4).any(|slot| BUTTONS.iter().any(|&b| pads.is_pressed(slot, b)));
            return None;
        }
        let mut found = None;
        let mut count = 0;
        for (name, key) in keys() {
            if key != KeyCode::Escape && input.just_pressed(key) {
                count += 1;
                found = Some(Binding::Key(name.to_owned()));
            }
        }
        for slot in 0..4 {
            for &button in BUTTONS {
                if pads.just_pressed(slot, button) {
                    count += 1;
                    found = Some(Binding::Button(format!("{button:?}")));
                }
            }
        }
        if count == 1 {
            self.armed = false;
            found
        } else {
            None
        }
    }
}

/// Direction/threshold used when mapping a gamepad axis to a digital action.
///
/// `Positive` fires when the axis value exceeds `threshold` (default 0.5).
/// `Negative` fires when the axis value is below `-threshold`.
#[derive(Debug, Clone, Copy)]
pub struct AxisBinding {
    pub axis: GamepadAxis,
    /// Which side of zero triggers the action.
    pub positive: bool,
    /// Magnitude threshold (0.0–1.0). Default is `0.5`.
    pub threshold: f32,
}

impl AxisBinding {
    /// Convenience constructor: axis fires when value exceeds `+threshold`.
    pub fn positive(axis: GamepadAxis, threshold: f32) -> Self {
        Self {
            axis,
            positive: true,
            threshold,
        }
    }

    /// Convenience constructor: axis fires when value goes below `-threshold`.
    pub fn negative(axis: GamepadAxis, threshold: f32) -> Self {
        Self {
            axis,
            positive: false,
            threshold,
        }
    }

    fn is_active(&self, value: f32) -> bool {
        if self.positive {
            value >= self.threshold
        } else {
            value <= -self.threshold
        }
    }
}

/// Per-action binding set.
struct ActionBindings {
    keys: Vec<KeyCode>,
    gamepad_buttons: Vec<GamepadButton>,
    gamepad_axes: Vec<AxisBinding>,
}

impl ActionBindings {
    fn new() -> Self {
        Self {
            keys: Vec::new(),
            gamepad_buttons: Vec::new(),
            gamepad_axes: Vec::new(),
        }
    }
}

/// Resource that maps game actions to input bindings (keyboard keys, gamepad
/// buttons, and gamepad axes).
///
/// Bindings are additive: an action can be driven by any combination of
/// keyboard keys, gamepad buttons, and gamepad axes simultaneously. The action
/// is active when **any** bound input is active (logical OR).
///
/// # Keyboard-only (unchanged API)
/// ```rust,no_run
/// use engine::InputMap;
/// use winit::keyboard::KeyCode;
///
/// #[derive(Clone, Copy, PartialEq, Eq, Hash)]
/// enum Action { Jump, Left, Right }
///
/// let mut map = InputMap::new();
/// map.bind(Action::Jump, KeyCode::Space);
/// ```
///
/// # Gamepad bindings
/// ```rust,no_run
/// use engine::InputMap;
/// use engine::{GamepadButton, GamepadAxis};
/// use engine::AxisBinding;
/// use winit::keyboard::KeyCode;
///
/// #[derive(Clone, Copy, PartialEq, Eq, Hash)]
/// enum Action { Jump, MoveLeft }
///
/// let mut map = InputMap::new();
/// // Keyboard + gamepad button for the same action (additive).
/// map.bind(Action::Jump, KeyCode::Space);
/// map.bind_gamepad_button(Action::Jump, GamepadButton::South);
/// // Axis-driven digital action (left stick left OR right stick left).
/// map.bind_gamepad_axis(Action::MoveLeft, AxisBinding::negative(GamepadAxis::LeftStickX, 0.5));
/// ```
pub struct InputMap<A: Eq + Hash> {
    bindings: HashMap<A, ActionBindings>,
}

impl<A: Eq + Hash + Clone> InputMap<A> {
    pub fn new() -> Self {
        Self {
            bindings: HashMap::new(),
        }
    }

    /// Snapshot all bindings. Unsupported key names are reported rather than silently lost.
    pub fn profile(&self) -> Result<BindingProfile<A>, BindingError> {
        let names = crate::input_script::key_names();
        let mut actions = Vec::new();
        for (action, bindings) in &self.bindings {
            let mut list = Vec::new();
            for &key in &bindings.keys {
                let name = names
                    .iter()
                    .find(|n| crate::input_script::key_from_name(n) == Some(key))
                    .ok_or_else(|| BindingError(format!("unsupported key: {key:?}")))?;
                list.push(Binding::Key((*name).to_owned()));
            }
            list.extend(
                bindings
                    .gamepad_buttons
                    .iter()
                    .map(|b| Binding::Button(format!("{b:?}"))),
            );
            if bindings
                .gamepad_axes
                .iter()
                .any(|a| !a.threshold.is_finite() || a.threshold <= 0.0 || a.threshold > 1.0)
            {
                return Err(BindingError("axis threshold must be in (0, 1]".into()));
            }
            list.extend(bindings.gamepad_axes.iter().map(|a| Binding::Axis {
                name: format!("{:?}", a.axis),
                positive: a.positive,
                threshold: a.threshold,
            }));
            actions.push((action.clone(), list));
        }
        Ok(BindingProfile { actions })
    }

    /// Atomically apply overrides to known actions, retaining defaults for omitted actions.
    pub fn apply_profile(&mut self, profile: &BindingProfile<A>) -> Result<(), BindingError> {
        let mut replacements = HashMap::new();
        for (action, list) in &profile.actions {
            if !self.bindings.contains_key(action) || replacements.contains_key(action) {
                return Err(BindingError("unknown or duplicate action".into()));
            }
            let mut b = ActionBindings::new();
            for binding in list {
                match binding {
                    Binding::Key(name) => b.keys.push(
                        crate::input_script::key_from_name(name)
                            .ok_or_else(|| BindingError(format!("unknown key: {name}")))?,
                    ),
                    Binding::Button(name) => b.gamepad_buttons.push(
                        *BUTTONS
                            .iter()
                            .find(|v| format!("{v:?}") == *name)
                            .ok_or_else(|| BindingError(format!("unknown button: {name}")))?,
                    ),
                    Binding::Axis {
                        name,
                        positive,
                        threshold,
                    } => {
                        if !threshold.is_finite() || *threshold <= 0.0 || *threshold > 1.0 {
                            return Err(BindingError("axis threshold must be in (0, 1]".into()));
                        }
                        let axis = *AXES
                            .iter()
                            .find(|v| format!("{v:?}") == *name)
                            .ok_or_else(|| BindingError(format!("unknown axis: {name}")))?;
                        b.gamepad_axes.push(AxisBinding {
                            axis,
                            positive: *positive,
                            threshold: *threshold,
                        });
                    }
                }
            }
            replacements.insert(action.clone(), b);
        }
        self.bindings.extend(replacements);
        Ok(())
    }

    /// Replace keyboard bindings only, preserving button and axis bindings.
    pub fn replace_key(&mut self, action: A, key: KeyCode) {
        let b = self.bindings_for(action);
        b.keys.clear();
        b.keys.push(key);
    }

    /// Returns (or inserts) the [`ActionBindings`] entry for `action`.
    fn bindings_for(&mut self, action: A) -> &mut ActionBindings {
        self.bindings
            .entry(action)
            .or_insert_with(ActionBindings::new)
    }

    // ── Keyboard bindings (unchanged API) ────────────────────────────────────

    /// Bind a keyboard key to an action. Additive: repeated calls add more keys
    /// for the same action, and the action is active when any bound key is held.
    pub fn bind(&mut self, action: A, key: KeyCode) {
        self.bindings_for(action).keys.push(key);
    }

    /// Remove **all** bindings (keyboard + gamepad) for an action.
    pub fn unbind(&mut self, action: &A) {
        self.bindings.remove(action);
    }

    /// Returns the first keyboard key bound to `action`, if any.
    ///
    /// For actions with multiple keyboard keys, use [`keys_for`](Self::keys_for).
    pub fn key_for(&self, action: &A) -> Option<KeyCode> {
        self.bindings
            .get(action)
            .and_then(|b| b.keys.first().copied())
    }

    /// Returns all keyboard keys bound to `action`.
    pub fn keys_for(&self, action: &A) -> &[KeyCode] {
        self.bindings
            .get(action)
            .map(|b| b.keys.as_slice())
            .unwrap_or(&[])
    }

    // ── Gamepad bindings ──────────────────────────────────────────────────────

    /// Bind a gamepad button to an action (additive — does not remove existing
    /// keyboard or other gamepad bindings).
    pub fn bind_gamepad_button(&mut self, action: A, button: GamepadButton) {
        self.bindings_for(action).gamepad_buttons.push(button);
    }

    /// Bind a gamepad axis (with direction/threshold) to a digital action.
    ///
    /// Use [`AxisBinding::positive`] / [`AxisBinding::negative`] for ergonomic
    /// construction, or build the struct directly for custom thresholds.
    pub fn bind_gamepad_axis(&mut self, action: A, binding: AxisBinding) {
        self.bindings_for(action).gamepad_axes.push(binding);
    }

    // ── Keyboard-only resolution (backward-compatible) ────────────────────────

    /// Returns `true` if any keyboard key bound to `action` is currently held.
    ///
    /// Does **not** consult gamepad state; use
    /// [`is_pressed_with_gamepad`](Self::is_pressed_with_gamepad) to include gamepad bindings.
    pub fn is_pressed(&self, action: &A, input: &InputState) -> bool {
        self.bindings
            .get(action)
            .map(|b| b.keys.iter().any(|&k| input.is_pressed(k)))
            .unwrap_or(false)
    }

    /// Returns `true` if any keyboard key bound to `action` was pressed this frame.
    pub fn just_pressed(&self, action: &A, input: &InputState) -> bool {
        self.bindings
            .get(action)
            .map(|b| b.keys.iter().any(|&k| input.just_pressed(k)))
            .unwrap_or(false)
    }

    /// Returns `true` if any keyboard key bound to `action` was released this frame.
    pub fn just_released(&self, action: &A, input: &InputState) -> bool {
        self.bindings
            .get(action)
            .map(|b| b.keys.iter().any(|&k| input.just_released(k)))
            .unwrap_or(false)
    }

    // ── Combined keyboard + gamepad resolution ────────────────────────────────

    /// Returns `true` if **any** binding (keyboard key, gamepad button, or
    /// gamepad axis) for `action` is currently active.
    ///
    /// `pad` is the gamepad slot index (0 = first connected controller).
    pub fn is_pressed_with_gamepad(
        &self,
        action: &A,
        input: &InputState,
        gamepad: &GamepadState,
        pad: usize,
    ) -> bool {
        let Some(b) = self.bindings.get(action) else {
            return false;
        };
        b.keys.iter().any(|&k| input.is_pressed(k))
            || b.gamepad_buttons
                .iter()
                .any(|&btn| gamepad.is_pressed(pad, btn))
            || b.gamepad_axes
                .iter()
                .any(|ab| ab.is_active(gamepad.axis(pad, ab.axis)))
    }

    /// Returns `true` if **any** binding for `action` was newly activated this frame.
    ///
    /// Axis bindings count on the frame the axis **crosses** its threshold — inactive at the end
    /// of the previous frame, active now — exactly like a key. They used to count on every frame
    /// the axis was held past the threshold, so a stick-bound menu "down" moved 60 rows a second
    /// where the same action on a key moved one.
    pub fn just_pressed_with_gamepad(
        &self,
        action: &A,
        input: &InputState,
        gamepad: &GamepadState,
        pad: usize,
    ) -> bool {
        let Some(b) = self.bindings.get(action) else {
            return false;
        };
        b.keys.iter().any(|&k| input.just_pressed(k))
            || b.gamepad_buttons
                .iter()
                .any(|&btn| gamepad.just_pressed(pad, btn))
            || b.gamepad_axes.iter().any(|ab| {
                ab.is_active(gamepad.axis(pad, ab.axis))
                    && !ab.is_active(gamepad.previous_axis(pad, ab.axis))
            })
    }

    /// Returns `true` if **any** binding for `action` was released this frame — a key, a
    /// gamepad button, or an axis binding crossing back below its threshold.
    pub fn just_released_with_gamepad(
        &self,
        action: &A,
        input: &InputState,
        gamepad: &GamepadState,
        pad: usize,
    ) -> bool {
        let Some(b) = self.bindings.get(action) else {
            return false;
        };
        b.keys.iter().any(|&k| input.just_released(k))
            || b.gamepad_buttons
                .iter()
                .any(|&btn| gamepad.just_released(pad, btn))
            || b.gamepad_axes.iter().any(|ab| {
                !ab.is_active(gamepad.axis(pad, ab.axis))
                    && ab.is_active(gamepad.previous_axis(pad, ab.axis))
            })
    }

    /// Returns the maximum-magnitude active axis value across all `AxisBinding`s
    /// for `action`, or `0.0` if none are active.
    ///
    /// This is the analog equivalent of `is_pressed_with_gamepad`: instead of a
    /// boolean "is the axis past the threshold?", you get the raw axis magnitude
    /// (−1.0 ~ 1.0) of the dominant active binding. Useful for smooth analog
    /// movement without bypassing `InputMap`.
    ///
    /// `pad` is the gamepad slot index (0 = first connected controller).
    pub fn axis_value(&self, action: &A, gamepad: &GamepadState, pad: usize) -> f32 {
        let Some(b) = self.bindings.get(action) else {
            return 0.0;
        };
        b.gamepad_axes
            .iter()
            .map(|ab| {
                let v = gamepad.axis(pad, ab.axis);
                if ab.is_active(v) {
                    v
                } else {
                    0.0
                }
            })
            .max_by(|a, b| {
                a.abs()
                    .partial_cmp(&b.abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap_or(0.0)
    }
}

impl<A: Eq + Hash + Clone> Default for InputMap<A> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::gamepad::GamepadState;
    use winit::keyboard::KeyCode;

    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    enum Act {
        Jump,
        Left,
    }

    #[test]
    fn profile_is_atomic_and_preserves_omitted_defaults() {
        let mut map = InputMap::new();
        map.bind(Act::Jump, KeyCode::Space);
        map.bind(Act::Left, KeyCode::KeyA);
        let invalid = BindingProfile {
            actions: vec![
                (Act::Jump, vec![Binding::Key("KeyQ".into())]),
                (Act::Left, vec![Binding::Key("NoSuchKey".into())]),
            ],
        };
        assert!(map.apply_profile(&invalid).is_err());
        assert_eq!(map.key_for(&Act::Jump), Some(KeyCode::Space));
        map.apply_profile(&BindingProfile {
            actions: vec![(Act::Jump, vec![Binding::Key("KeyQ".into())])],
        })
        .unwrap();
        assert_eq!(map.key_for(&Act::Left), Some(KeyCode::KeyA));
        let roundtrip = map.profile().unwrap();
        map.apply_profile(&roundtrip).unwrap();
        assert_eq!(map.key_for(&Act::Jump), Some(KeyCode::KeyQ));
    }

    #[test]
    fn key_replacement_retains_axes_and_invalid_axis_cannot_export() {
        let mut map = InputMap::new();
        map.bind(Act::Jump, KeyCode::Space);
        map.bind_gamepad_axis(
            Act::Jump,
            AxisBinding::positive(GamepadAxis::LeftStickX, 0.5),
        );
        map.replace_key(Act::Jump, KeyCode::KeyQ);
        let mut pads = GamepadState::default();
        pads.test_axis(0, GamepadAxis::LeftStickX, 0.8);
        assert!(map.is_pressed_with_gamepad(&Act::Jump, &InputState::default(), &pads, 0));
        map.bind_gamepad_axis(
            Act::Left,
            AxisBinding::positive(GamepadAxis::LeftStickX, f32::NAN),
        );
        assert!(map.profile().is_err());
    }

    #[test]
    fn capture_ignores_opener_and_ambiguous_edges() {
        let mut capture = BindingCapture::new();
        let pads = GamepadState::default();
        let mut input = pressed_input(KeyCode::Enter);
        assert!(capture.poll(&input, &pads).is_none());
        input.release(KeyCode::Enter);
        input.flush();
        assert!(capture.poll(&input, &pads).is_none());
        input.press(KeyCode::KeyQ);
        input.press(KeyCode::KeyR);
        assert!(capture.poll(&input, &pads).is_none());
        input.release(KeyCode::KeyQ);
        input.release(KeyCode::KeyR);
        input.flush();
        input.press(KeyCode::KeyQ);
        assert_eq!(
            capture.poll(&input, &pads),
            Some(Binding::Key("KeyQ".into()))
        );
    }

    #[test]
    fn capture_accepts_fresh_pad_button_and_profile_reloads_it() {
        let mut capture = BindingCapture::new();
        let mut pads = GamepadState::default();
        let input = InputState::default();
        assert!(capture.poll(&input, &pads).is_none());
        pads.test_press(2, GamepadButton::West);
        let binding = capture.poll(&input, &pads).unwrap();
        assert_eq!(binding, Binding::Button("West".into()));
        let mut map = InputMap::new();
        map.bind(Act::Jump, KeyCode::Space);
        map.apply_profile(&BindingProfile {
            actions: vec![(Act::Jump, vec![binding])],
        })
        .unwrap();
        assert!(map.just_pressed_with_gamepad(&Act::Jump, &input, &pads, 2));
    }

    // ── helpers ────────────────────────────────────────────────────────────────

    fn pressed_input(key: KeyCode) -> InputState {
        let mut s = InputState::default();
        s.press(key);
        s
    }

    fn just_pressed_input(key: KeyCode) -> InputState {
        // `press` inserts into both `pressed` and `just_pressed`
        pressed_input(key)
    }

    fn released_input(key: KeyCode) -> InputState {
        let mut s = InputState::default();
        s.press(key);
        s.release(key);
        s
    }

    // ── GamepadState test helpers ──────────────────────────────────────────────
    // `GamepadState` slots are `Option<Slot>` and `Slot` is private, so we
    // cannot construct a real pressed-button state without going through
    // `process_event` (which requires `gilrs` and only compiles on native).
    // Instead we test the gamepad-button path by verifying the "no gamepad
    // connected" fallback returns false, and the keyboard path still works when
    // a gamepad binding is also present.

    // ── Keyboard-only (backward-compat) ───────────────────────────────────────

    #[test]
    fn keyboard_bind_is_pressed() {
        let mut map: InputMap<Act> = InputMap::new();
        map.bind(Act::Jump, KeyCode::Space);

        let input = pressed_input(KeyCode::Space);
        assert!(map.is_pressed(&Act::Jump, &input));
        assert!(!map.is_pressed(&Act::Left, &input));
    }

    #[test]
    fn keyboard_just_pressed() {
        let mut map: InputMap<Act> = InputMap::new();
        map.bind(Act::Jump, KeyCode::Space);

        let input = just_pressed_input(KeyCode::Space);
        assert!(map.just_pressed(&Act::Jump, &input));
    }

    #[test]
    fn keyboard_just_released() {
        let mut map: InputMap<Act> = InputMap::new();
        map.bind(Act::Jump, KeyCode::Space);

        let input = released_input(KeyCode::Space);
        assert!(map.just_released(&Act::Jump, &input));
    }

    #[test]
    fn keyboard_unbind_clears_all() {
        let mut map: InputMap<Act> = InputMap::new();
        map.bind(Act::Jump, KeyCode::Space);
        map.unbind(&Act::Jump);

        let input = pressed_input(KeyCode::Space);
        assert!(!map.is_pressed(&Act::Jump, &input));
    }

    #[test]
    fn key_for_returns_first_key() {
        let mut map: InputMap<Act> = InputMap::new();
        map.bind(Act::Jump, KeyCode::Space);
        map.bind(Act::Jump, KeyCode::ArrowUp);
        assert_eq!(map.key_for(&Act::Jump), Some(KeyCode::Space));
    }

    #[test]
    fn keys_for_returns_all_keys() {
        let mut map: InputMap<Act> = InputMap::new();
        map.bind(Act::Jump, KeyCode::Space);
        map.bind(Act::Jump, KeyCode::ArrowUp);
        let keys = map.keys_for(&Act::Jump);
        assert_eq!(keys.len(), 2);
        assert!(keys.contains(&KeyCode::Space));
        assert!(keys.contains(&KeyCode::ArrowUp));
    }

    // ── Gamepad bindings — button ──────────────────────────────────────────────

    #[test]
    fn gamepad_button_no_pad_connected_is_false() {
        let mut map: InputMap<Act> = InputMap::new();
        map.bind_gamepad_button(Act::Jump, GamepadButton::South);

        let input = InputState::default();
        let gs = GamepadState::default(); // no pads connected
        assert!(!map.is_pressed_with_gamepad(&Act::Jump, &input, &gs, 0));
        assert!(!map.just_pressed_with_gamepad(&Act::Jump, &input, &gs, 0));
        assert!(!map.just_released_with_gamepad(&Act::Jump, &input, &gs, 0));
    }

    #[test]
    fn keyboard_path_still_works_alongside_gamepad_button() {
        let mut map: InputMap<Act> = InputMap::new();
        map.bind(Act::Jump, KeyCode::Space);
        map.bind_gamepad_button(Act::Jump, GamepadButton::South);

        let input = pressed_input(KeyCode::Space);
        let gs = GamepadState::default();
        // Keyboard binding resolves even without a connected gamepad.
        assert!(map.is_pressed_with_gamepad(&Act::Jump, &input, &gs, 0));
    }

    #[test]
    fn keyboard_only_method_unaffected_by_gamepad_binding() {
        let mut map: InputMap<Act> = InputMap::new();
        map.bind(Act::Jump, KeyCode::Space);
        map.bind_gamepad_button(Act::Jump, GamepadButton::South);

        let input = pressed_input(KeyCode::Space);
        // The original is_pressed / just_pressed / just_released still work.
        assert!(map.is_pressed(&Act::Jump, &input));
        assert!(map.just_pressed(&Act::Jump, &input));
    }

    // ── Gamepad bindings — axis ────────────────────────────────────────────────

    #[test]
    fn axis_binding_not_active_when_no_gamepad() {
        let mut map: InputMap<Act> = InputMap::new();
        map.bind_gamepad_axis(
            Act::Left,
            AxisBinding::negative(GamepadAxis::LeftStickX, 0.5),
        );

        let input = InputState::default();
        let gs = GamepadState::default();
        // No pad connected → axis returns 0.0 → negative-side threshold not met.
        assert!(!map.is_pressed_with_gamepad(&Act::Left, &input, &gs, 0));
    }

    #[test]
    fn axis_binding_positive_threshold() {
        // Even with no pad, axis() returns 0.0 (below +0.5 threshold) → false.
        let mut map: InputMap<Act> = InputMap::new();
        map.bind_gamepad_axis(
            Act::Left,
            AxisBinding::positive(GamepadAxis::LeftStickX, 0.5),
        );
        let gs = GamepadState::default();
        let input = InputState::default();
        assert!(!map.is_pressed_with_gamepad(&Act::Left, &input, &gs, 0));
    }

    #[test]
    fn axis_is_active_logic_positive() {
        let ab = AxisBinding::positive(GamepadAxis::LeftStickX, 0.5);
        assert!(ab.is_active(0.6));
        assert!(ab.is_active(0.5));
        assert!(!ab.is_active(0.4));
        assert!(!ab.is_active(-0.8));
    }

    #[test]
    fn axis_is_active_logic_negative() {
        let ab = AxisBinding::negative(GamepadAxis::LeftStickX, 0.5);
        assert!(ab.is_active(-0.6));
        assert!(ab.is_active(-0.5));
        assert!(!ab.is_active(-0.4));
        assert!(!ab.is_active(0.8));
    }

    // ── No binding → false ────────────────────────────────────────────────────

    #[test]
    fn unbound_action_always_false() {
        let map: InputMap<Act> = InputMap::new();
        let input = pressed_input(KeyCode::Space);
        let gs = GamepadState::default();
        assert!(!map.is_pressed(&Act::Jump, &input));
        assert!(!map.is_pressed_with_gamepad(&Act::Jump, &input, &gs, 0));
    }

    // ── just_pressed_with_gamepad includes axis bindings ──────────────────────

    #[test]
    fn just_pressed_includes_axis_when_no_gamepad() {
        // With no gamepad connected, axis() returns 0.0, so a positive-threshold
        // axis binding should NOT fire — confirms the axis clause was added without
        // false-positives.
        let mut map: InputMap<Act> = InputMap::new();
        map.bind_gamepad_axis(
            Act::Left,
            AxisBinding::positive(GamepadAxis::LeftStickX, 0.5),
        );
        let input = InputState::default();
        let gs = GamepadState::default();
        assert!(!map.just_pressed_with_gamepad(&Act::Left, &input, &gs, 0));
    }

    #[test]
    fn just_pressed_axis_only_action_false_with_keyboard_press() {
        // An action bound ONLY to an axis never fires from keyboard just_pressed
        // (regression guard: previously axis-only actions always returned false
        // from just_pressed_with_gamepad even with an active axis value).
        let mut map: InputMap<Act> = InputMap::new();
        map.bind_gamepad_axis(
            Act::Left,
            AxisBinding::negative(GamepadAxis::LeftStickX, 0.5),
        );
        // No keyboard bindings; keyboard just-pressed should still be false.
        let mut input = InputState::default();
        input.press(KeyCode::ArrowLeft);
        let gs = GamepadState::default();
        // Keyboard path irrelevant (not bound); axis 0.0 → inactive → false.
        assert!(!map.just_pressed_with_gamepad(&Act::Left, &input, &gs, 0));
    }

    /// A stick held past the threshold is one press, not one per frame — the same as a key.
    #[test]
    fn a_held_axis_is_just_pressed_once_and_just_released_once() {
        let mut map: InputMap<Act> = InputMap::new();
        map.bind_gamepad_axis(
            Act::Left,
            AxisBinding::positive(GamepadAxis::LeftStickX, 0.5),
        );
        let input = InputState::default();
        let mut gs = GamepadState::default();

        gs.test_axis(0, GamepadAxis::LeftStickX, 0.8);
        assert!(map.just_pressed_with_gamepad(&Act::Left, &input, &gs, 0));
        gs.flush();

        // Still held at 0.8 on the next frame: held, but not a new press.
        assert!(map.is_pressed_with_gamepad(&Act::Left, &input, &gs, 0));
        assert!(
            !map.just_pressed_with_gamepad(&Act::Left, &input, &gs, 0),
            "a held axis fired again on the second frame"
        );
        assert!(!map.just_released_with_gamepad(&Act::Left, &input, &gs, 0));
        gs.flush();

        gs.test_axis(0, GamepadAxis::LeftStickX, 0.1);
        assert!(map.just_released_with_gamepad(&Act::Left, &input, &gs, 0));
        gs.flush();
        assert!(!map.just_released_with_gamepad(&Act::Left, &input, &gs, 0));
    }

    // ── axis_value ────────────────────────────────────────────────────────────

    #[test]
    fn axis_value_zero_when_no_gamepad() {
        let mut map: InputMap<Act> = InputMap::new();
        map.bind_gamepad_axis(
            Act::Left,
            AxisBinding::negative(GamepadAxis::LeftStickX, 0.5),
        );
        let gs = GamepadState::default();
        assert_eq!(map.axis_value(&Act::Left, &gs, 0), 0.0);
    }

    #[test]
    fn axis_value_zero_for_unbound_action() {
        let map: InputMap<Act> = InputMap::new();
        let gs = GamepadState::default();
        assert_eq!(map.axis_value(&Act::Left, &gs, 0), 0.0);
    }

    #[test]
    fn axis_value_inactive_binding_returns_zero() {
        // A positive-threshold binding with axis at 0.0 (below threshold) → 0.0.
        let mut map: InputMap<Act> = InputMap::new();
        map.bind_gamepad_axis(
            Act::Left,
            AxisBinding::positive(GamepadAxis::LeftStickX, 0.5),
        );
        let gs = GamepadState::default(); // axis == 0.0 < 0.5 threshold
        assert_eq!(map.axis_value(&Act::Left, &gs, 0), 0.0);
    }
}
