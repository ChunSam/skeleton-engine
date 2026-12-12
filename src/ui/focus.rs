//! Keyboard focus for UI widgets.
//!
//! [`UiFocus`] is a `World` resource holding the currently keyboard-focused widget. [`UiSystem`]'s
//! focus pass cycles it with **Tab / Shift+Tab** and draws a focus ring around it. Clicking a
//! widget also moves focus to it, so Tab resumes from there.
//!
//! **Ten widget kinds are focusable**, each one stop: [`Button`], [`TextInput`], [`Slider`],
//! [`CheckBox`], [`Dropdown`], [`RadioGroup`], [`TabBar`], [`ListBox`], [`Stepper`] and
//! [`Switch`] — a widget with no visible [`UiNode`] is skipped, as is a [`Button`] in
//! [`ButtonState::Disabled`]; the order is by entity index.
//! What the keys then do depends on the kind:
//!
//! - **Enter/Space** (gamepad **A**) activates a [`Button`], toggles a [`CheckBox`] or a
//!   [`Switch`], and opens/closes a [`Dropdown`]. The other kinds have no activate action.
//! - **Left/Right** adjusts a [`Slider`], sets a [`Switch`] off/on absolutely, and steps the
//!   selection of a [`Dropdown`], [`RadioGroup`], [`TabBar`], [`ListBox`] or [`Stepper`] —
//!   clamped, never wrapping.
//! - **Up/Down** (keyboard only, since a gamepad's Up/Down cycle focus) also steps a [`ListBox`].
//! - A focused [`TextInput`] takes none of the above: Enter/Space/arrows are text editing there,
//!   handled by the text-input pass.
//!
//! It is inserted automatically (see `insert_core_resources`); read it to know what's focused.
//! The ring's appearance is configurable via the [`FocusRingStyle`] resource (also auto-inserted).
//!
//! [`UiSystem`]: crate::ui::UiSystem
//! [`Button`]: crate::ui::Button
//! [`TextInput`]: crate::ui::TextInput
//! [`Slider`]: crate::ui::Slider
//! [`CheckBox`]: crate::ui::CheckBox
//! [`Dropdown`]: crate::ui::Dropdown
//! [`RadioGroup`]: crate::ui::RadioGroup
//! [`TabBar`]: crate::ui::TabBar
//! [`ListBox`]: crate::ui::ListBox
//! [`Stepper`]: crate::ui::Stepper
//! [`Switch`]: crate::ui::Switch
//! [`UiNode`]: crate::ui::UiNode
//! [`ButtonState::Disabled`]: crate::ui::ButtonState::Disabled

use crate::color::Color;
use crate::ecs::Entity;

/// The currently keyboard-focused UI widget, or `None` when nothing is focused.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct UiFocus {
    /// The focused widget entity (`None` = no focus).
    pub entity: Option<Entity>,
}

impl UiFocus {
    /// Convenience: whether `entity` is the focused widget.
    pub fn is_focused(&self, entity: Entity) -> bool {
        self.entity == Some(entity)
    }
}

/// Appearance of the focus ring [`UiSystem`]'s focus pass draws around the focused widget.
///
/// A `World` resource (auto-inserted with the default amber 3px ring, see `insert_core_resources`).
/// Insert your own to restyle it, e.g. a thicker cyan ring:
///
/// ```
/// # use engine::{Color, FocusRingStyle};
/// let style = FocusRingStyle {
///     color: Color::rgb(0.3, 0.9, 1.0),
///     thickness: 5.0,
///     corner_radius: 8.0,   // round the ring's corners (0.0 = sharp, the default)
///     pulse_hz: 1.5,        // gently "breathe" the ring 1.5×/sec
///     pulse_min_alpha: 0.4, // fading to 40% of `color`'s alpha at the trough
///     ..Default::default()
/// };
/// assert!(style.is_visible());
/// ```
///
/// Set `enabled = false` (or `thickness <= 0.0`) to suppress the engine ring entirely — useful when
/// a game draws its own focus indicator. The default matches the historical hardcoded ring exactly
/// (`pulse_hz = 0.0` → no pulse).
///
/// [`UiSystem`]: crate::ui::UiSystem
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FocusRingStyle {
    /// Ring border color.
    pub color: Color,
    /// Border thickness in screen pixels. `<= 0.0` draws no ring.
    pub thickness: f32,
    /// Corner radius in screen pixels. `0.0` (the default) draws the historical sharp ring as four
    /// axis-aligned bars; a positive value draws a single rounded outline quad (SDF-rendered),
    /// clamped to half the widget's smaller side.
    pub corner_radius: f32,
    /// Whether to draw the ring at all. `false` draws no ring (the focus logic still runs).
    pub enabled: bool,
    /// Pulse ("breathing") frequency in cycles/second. `0.0` (the default) disables the pulse: the
    /// ring draws at a constant alpha, byte-identical to a non-pulsing ring. A small value such as
    /// `1.0`–`2.0` gives a gentle fade that draws the eye to the focused widget.
    pub pulse_hz: f32,
    /// Ring alpha at the pulse's dimmest point, as a fraction of `color`'s own alpha (`1.0` = no
    /// dimming, `0.0` = fully transparent at the trough). Clamped to `[0, 1]`. Only has an effect
    /// when `pulse_hz > 0.0`.
    pub pulse_min_alpha: f32,
}

impl Default for FocusRingStyle {
    fn default() -> Self {
        Self {
            color: Color::rgba(1.0, 0.931, 0.584, 1.0),
            thickness: 3.0,
            corner_radius: 0.0,
            enabled: true,
            pulse_hz: 0.0,
            pulse_min_alpha: 1.0,
        }
    }
}

impl FocusRingStyle {
    /// Whether a ring should actually be drawn (enabled, with a positive thickness).
    pub fn is_visible(&self) -> bool {
        self.enabled && self.thickness > 0.0
    }

    /// Alpha multiplier (in `[pulse_min_alpha, 1.0]`) for the ring at elapsed time `t` seconds.
    ///
    /// Returns `1.0` when no pulse is configured (`pulse_hz <= 0.0` or `pulse_min_alpha >= 1.0`), so
    /// a default style is left completely unmodulated. Otherwise it oscillates smoothly — a raised
    /// sine, peaking at `1.0` and dipping to `pulse_min_alpha` — at `pulse_hz` cycles per second.
    pub fn pulse_alpha(&self, t: f32) -> f32 {
        if self.pulse_hz <= 0.0 || self.pulse_min_alpha >= 1.0 {
            return 1.0;
        }
        let min = self.pulse_min_alpha.clamp(0.0, 1.0);
        let phase = 0.5 + 0.5 * (std::f32::consts::TAU * self.pulse_hz * t).sin();
        min + (1.0 - min) * phase
    }
}

/// Default activation threshold for [`StickNavConfig`] — a left-stick push past `±0.6` latches a
/// focus step. The historical hardcoded value.
pub const DEFAULT_STICK_ACTIVATE: f32 = 0.6;
/// Default release threshold for [`StickNavConfig`] — the stick must fall back inside `±0.35` before
/// it can fire another step. The historical hardcoded value.
pub const DEFAULT_STICK_RELEASE: f32 = 0.35;

/// Analog-stick → discrete-focus-navigation thresholds used by [`UiSystem`]'s focus pass.
///
/// When a gamepad is connected, the left stick drives the same focus navigation as Tab / the D-pad:
/// pushing it Down/Up steps focus, Left/Right nudges a focused [`Slider`]. To turn the continuous
/// axis into discrete steps it is edge-detected with hysteresis — a push past `activate` fires
/// **one** step, and the stick must fall back inside `release` (the neutral band) before it can fire
/// again. The gap between the two stops a held or jittering stick from auto-repeating.
///
/// A `World` resource (auto-inserted with the historical defaults, see `insert_core_resources`),
/// so the default behavior is byte-identical to the old hardcoded thresholds. Insert your own to
/// retune the deadzone — e.g. a tighter, more responsive stick:
///
/// ```
/// # use engine::StickNavConfig;
/// let cfg = StickNavConfig {
///     activate: 0.4, // fire as soon as the stick is pushed 40%
///     release: 0.2,  // re-arm once it relaxes back inside 20%
/// };
/// assert_eq!(cfg.resolved(), (0.4, 0.2));
/// ```
///
/// [`UiSystem`]: crate::ui::UiSystem
/// [`Slider`]: crate::ui::Slider
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StickNavConfig {
    /// A stick axis past `±activate` latches a step. Clamped to `[0, 1]` by [`resolved`].
    ///
    /// [`resolved`]: StickNavConfig::resolved
    pub activate: f32,
    /// The stick must relax back inside `±release` before it can fire again — the neutral band.
    /// Clamped to `[0, activate]` by [`resolved`] so the hysteresis band can never invert.
    ///
    /// [`resolved`]: StickNavConfig::resolved
    pub release: f32,
}

impl Default for StickNavConfig {
    fn default() -> Self {
        Self {
            activate: DEFAULT_STICK_ACTIVATE,
            release: DEFAULT_STICK_RELEASE,
        }
    }
}

impl StickNavConfig {
    /// The `(activate, release)` thresholds clamped to a sane range: `activate` into `[0, 1]` and
    /// `release` into `[0, activate]`, so a misconfigured `release >= activate` can never invert the
    /// hysteresis band (it collapses to a hard threshold with no hold band instead).
    pub fn resolved(&self) -> (f32, f32) {
        let activate = self.activate.clamp(0.0, 1.0);
        let release = self.release.clamp(0.0, activate);
        (activate, release)
    }
}

#[cfg(test)]
mod tests {
    use super::FocusRingStyle;

    /// The default (and any `pulse_min_alpha >= 1.0`) style is never modulated — `pulse_alpha`
    /// is a flat `1.0` for all `t`, so a non-pulsing ring is byte-identical to before.
    #[test]
    fn pulse_alpha_unity_when_disabled() {
        let def = FocusRingStyle::default();
        for &t in &[0.0, 0.25, 1.0, 12.34] {
            assert_eq!(def.pulse_alpha(t), 1.0);
        }
        // pulse_hz set but min_alpha == 1.0 → still no visible pulse.
        let no_dim = FocusRingStyle {
            pulse_hz: 2.0,
            pulse_min_alpha: 1.0,
            ..Default::default()
        };
        assert_eq!(no_dim.pulse_alpha(0.3), 1.0);
    }

    /// A configured pulse is a raised sine: midpoint at `t=0`, peak at a quarter period, trough at
    /// three-quarters, and always within `[pulse_min_alpha, 1.0]`.
    #[test]
    fn pulse_alpha_oscillates_in_range() {
        let s = FocusRingStyle {
            pulse_hz: 1.0,
            pulse_min_alpha: 0.2,
            ..Default::default()
        };
        // t=0     → sin 0   = 0  → phase 0.5 → 0.2 + 0.8*0.5 = 0.6
        assert!((s.pulse_alpha(0.0) - 0.6).abs() < 1e-5);
        // t=0.25  → sin π/2 = 1  → phase 1.0 → 1.0 (peak)
        assert!((s.pulse_alpha(0.25) - 1.0).abs() < 1e-5);
        // t=0.75  → sin 3π/2=-1  → phase 0.0 → 0.2 (trough = min)
        assert!((s.pulse_alpha(0.75) - 0.2).abs() < 1e-5);
        for i in 0..200 {
            let a = s.pulse_alpha(i as f32 * 0.013);
            assert!((0.2..=1.0).contains(&a), "pulse_alpha out of range: {a}");
        }
    }

    /// A negative `pulse_min_alpha` is clamped to `0.0` rather than driving alpha negative.
    #[test]
    fn pulse_alpha_clamps_negative_min() {
        let s = FocusRingStyle {
            pulse_hz: 1.0,
            pulse_min_alpha: -0.5,
            ..Default::default()
        };
        // trough clamps to 0.0, not -0.5
        assert!((s.pulse_alpha(0.75) - 0.0).abs() < 1e-5);
        assert!(s.pulse_alpha(0.5) >= 0.0);
    }
}
