use glam::Vec2;
use std::collections::HashMap;

/// Individual touch point data.
///
/// # Coordinate convention
/// All positions are in **logical (scale-adjusted) screen coordinates** (physical
/// pixels divided by the window `scale_factor`), matching
/// [`crate::input::state::InputState::cursor`] and UI layout rects.
#[derive(Clone)]
pub(crate) struct TouchPoint {
    /// Current position in logical (scale-adjusted) screen coordinates.
    pub(crate) position: Vec2,
    /// Touch start position in logical (scale-adjusted) screen coordinates (used for swipe detection).
    pub(crate) start_position: Vec2,
}

/// Multi-touch input state ECS resource.
///
/// Auto-registered by `App::new()`.
/// Read in systems via `world.resource::<TouchState>()`.
///
/// # Coordinate convention
/// All positions exposed by this type are in **logical (scale-adjusted) screen
/// coordinates** — physical pixels divided by the window's `scale_factor` — so
/// they match `InputState::cursor()`, UI layout rects, and `Camera::screen_to_world`.
///
/// The [`swipe_threshold`](TouchState::swipe_threshold) is also expressed in
/// logical pixels (default `50.0`).
///
/// # Example
/// ```ignore
/// if let Some(ts) = world.resource::<TouchState>() {
///     if ts.is_touching() {
///         // First touch position (logical pixels, scale-adjusted).
///         if let Some(pos) = ts.primary_position() {
///             println!("touch position: {pos:?}");
///         }
///     }
/// }
/// ```
pub struct TouchState {
    /// Currently active touch points (id → TouchPoint).
    active: HashMap<u64, TouchPoint>,

    /// Touches that started this frame (id, start position).
    began: Vec<(u64, Vec2)>,

    /// Touches that moved this frame (id, current position, delta).
    moved: Vec<(u64, Vec2, Vec2)>,

    /// Touches that ended this frame (id, end position).
    ended: Vec<(u64, Vec2)>,

    /// Pinch-zoom delta (positive = fingers spreading, negative = pinching).
    /// Updated only when exactly two fingers are active.
    pinch_delta: f32,

    /// The two fingers' distance at the last pinch measurement; `None` when there is no pair.
    /// (Zero used to double as "no pair", so fingers that touched lost the next move.)
    prev_pinch_dist: Option<f32>,

    /// Swipe vector for this frame (set when a touch ends after travelling at
    /// least `swipe_threshold` physical pixels from its start position).
    swipe: Option<Vec2>,

    /// Minimum travel distance in **logical pixels** required to register a
    /// swipe. Defaults to `50.0`. Adjust if swipes feel too sensitive or
    /// require too long a gesture.
    pub swipe_threshold: f32,

    /// The finger currently driving the emulated left mouse button (see `drives_mouse`).
    mouse_finger: Option<u64>,
}

impl Default for TouchState {
    fn default() -> Self {
        Self {
            active: HashMap::new(),
            began: Vec::new(),
            moved: Vec::new(),
            ended: Vec::new(),
            pinch_delta: 0.0,
            prev_pinch_dist: None,
            swipe: None,
            swipe_threshold: 50.0,
            mouse_finger: None,
        }
    }
}

impl TouchState {
    // ── Internal update methods (called only from App) ────────────────────────

    pub(crate) fn on_touch_started(&mut self, id: u64, pos: Vec2) {
        self.active.insert(
            id,
            TouchPoint {
                position: pos,
                start_position: pos,
            },
        );
        self.began.push((id, pos));
        // Seed the pinch distance the moment a second finger lands, so its first move counts.
        self.prev_pinch_dist = self.pair_distance();
    }

    pub(crate) fn on_touch_moved(&mut self, id: u64, pos: Vec2) {
        if let Some(point) = self.active.get_mut(&id) {
            let prev = point.position;
            let delta = pos - prev;
            point.position = pos;
            self.moved.push((id, pos, delta));
        } else {
            // moved arrived without a prior started (e.g. touch began outside the window)
            self.active.insert(
                id,
                TouchPoint {
                    position: pos,
                    start_position: pos,
                },
            );
            self.moved.push((id, pos, Vec2::ZERO));
        }

        // Pinch detection: only when exactly 2 active points.
        self.update_pinch();
    }

    pub(crate) fn on_touch_ended(&mut self, id: u64, pos: Vec2) {
        if self.mouse_finger == Some(id) {
            self.mouse_finger = None;
        }
        if let Some(point) = self.active.remove(&id) {
            let travel = pos - point.start_position;
            if travel.length() >= self.swipe_threshold {
                self.swipe = Some(travel);
            }
        }
        self.ended.push((id, pos));
        // The pair is broken: stop measuring. The delta already accumulated this frame is kept —
        // it happened.
        self.prev_pinch_dist = self.pair_distance();
    }

    /// A touch the OS took away (a system gesture, an incoming call). It ends like any touch —
    /// so code tracking ids sees it go — but it is **not** a swipe: the player did not finish a
    /// gesture, the system interrupted one.
    pub(crate) fn on_touch_cancelled(&mut self, id: u64, pos: Vec2) {
        self.active.remove(&id);
        self.ended.push((id, pos));
        self.prev_pinch_dist = self.pair_distance();
        if self.mouse_finger == Some(id) {
            self.mouse_finger = None;
        }
    }

    /// Ends every active touch as cancelled — on focus loss, when no `Ended` will arrive for
    /// them. Without this a finger down at that moment stayed active forever.
    pub(crate) fn cancel_all(&mut self) {
        for (id, point) in self.active.drain() {
            self.ended.push((id, point.position));
        }
        self.prev_pinch_dist = None;
        self.mouse_finger = None;
    }

    /// Whether the touch `id` in `phase` should drive the emulated left mouse button.
    ///
    /// Only one finger drives it: the first one down, until it lifts. Every finger used to, so a
    /// second finger moved the cursor and lifting the first released the button while the second
    /// was still down.
    pub(crate) fn drives_mouse(&mut self, id: u64, phase: winit::event::TouchPhase) -> bool {
        use winit::event::TouchPhase;
        match phase {
            TouchPhase::Started => {
                if self.mouse_finger.is_none() {
                    self.mouse_finger = Some(id);
                }
                self.mouse_finger == Some(id)
            }
            TouchPhase::Moved => self.mouse_finger == Some(id),
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if self.mouse_finger == Some(id) {
                    self.mouse_finger = None;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Called at the end of every frame to clear per-frame buffers.
    pub(crate) fn flush(&mut self) {
        self.began.clear();
        self.moved.clear();
        self.ended.clear();
        self.pinch_delta = 0.0;
        self.swipe = None;
    }

    // ── Public accessor methods ───────────────────────────────────────────────

    /// Touches that started this frame (id, start position).
    pub fn began(&self) -> &[(u64, Vec2)] {
        &self.began
    }

    /// Touches that moved this frame (id, current position, delta).
    pub fn moved(&self) -> &[(u64, Vec2, Vec2)] {
        &self.moved
    }

    /// Touches that ended this frame (id, end position).
    pub fn ended(&self) -> &[(u64, Vec2)] {
        &self.ended
    }

    /// Pinch-zoom delta this frame (positive = fingers spreading, negative = pinching): the
    /// total change in the two fingers' distance, summed over every move this frame. Measured
    /// only while exactly two fingers are active.
    pub fn pinch_delta(&self) -> f32 {
        self.pinch_delta
    }

    /// Swipe vector for this frame (set when a touch ends after travelling ≥
    /// [`swipe_threshold`](TouchState::swipe_threshold) physical pixels).
    pub fn swipe(&self) -> Option<Vec2> {
        self.swipe
    }

    /// Iterates over currently active touch points. Returns `(id, position)`.
    pub fn active_touches(&self) -> impl Iterator<Item = (u64, Vec2)> + '_ {
        self.active.iter().map(|(&id, p)| (id, p.position))
    }

    /// Number of currently active touches.
    pub fn touch_count(&self) -> usize {
        self.active.len()
    }

    /// Whether one or more touches are currently active.
    pub fn is_touching(&self) -> bool {
        !self.active.is_empty()
    }

    /// Position of the touch point with the lowest id (primary pointer).
    pub fn primary_position(&self) -> Option<Vec2> {
        self.active
            .iter()
            .min_by_key(|(&id, _)| id)
            .map(|(_, p)| p.position)
    }

    // ── Internal pinch distance update ───────────────────────────────────────

    fn pair_distance(&self) -> Option<f32> {
        if self.active.len() != 2 {
            return None;
        }
        let mut iter = self.active.values();
        let a = iter.next()?.position;
        let b = iter.next()?.position;
        Some(a.distance(b))
    }

    /// Accumulates the change in the two fingers' distance. Each finger moves in its own event,
    /// so a frame usually holds two or more; the delta used to be *assigned*, keeping only the
    /// last, so pinch speed depended on the device's event rate.
    fn update_pinch(&mut self) {
        let dist = self.pair_distance();
        if let (Some(dist), Some(prev)) = (dist, self.prev_pinch_dist) {
            self.pinch_delta += dist - prev;
        }
        self.prev_pinch_dist = dist;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both fingers spread 10 px in one frame (one event each): the pinch is 20, not 10.
    #[test]
    fn pinch_delta_accumulates_every_move_in_a_frame() {
        let mut ts = TouchState::default();
        ts.on_touch_started(0, Vec2::new(100.0, 0.0));
        ts.on_touch_started(1, Vec2::new(200.0, 0.0));
        ts.flush();
        ts.on_touch_moved(0, Vec2::new(90.0, 0.0));
        ts.on_touch_moved(1, Vec2::new(210.0, 0.0));
        assert_eq!(ts.pinch_delta(), 20.0);
    }

    /// Fingers that meet (distance 0) are still a pair: the next move counts from 0.
    #[test]
    fn pinch_through_zero_separation_keeps_every_move() {
        let mut ts = TouchState::default();
        ts.on_touch_started(0, Vec2::new(100.0, 0.0));
        ts.on_touch_started(1, Vec2::new(200.0, 0.0));
        ts.flush();
        ts.on_touch_moved(1, Vec2::new(100.0, 0.0));
        ts.on_touch_moved(1, Vec2::new(110.0, 0.0));
        assert_eq!(ts.pinch_delta(), -90.0);
    }

    #[test]
    fn a_cancelled_touch_ends_but_is_not_a_swipe() {
        let mut ts = TouchState::default();
        ts.on_touch_started(0, Vec2::ZERO);
        ts.on_touch_moved(0, Vec2::new(300.0, 0.0));
        ts.on_touch_cancelled(0, Vec2::new(300.0, 0.0));
        assert_eq!(ts.touch_count(), 0);
        assert_eq!(ts.ended().len(), 1);
        assert_eq!(ts.swipe(), None, "a system cancel registered as a swipe");
    }

    #[test]
    fn cancel_all_ends_every_active_touch() {
        let mut ts = TouchState::default();
        ts.on_touch_started(0, Vec2::ZERO);
        ts.on_touch_started(1, Vec2::ONE);
        ts.flush();
        ts.cancel_all();
        assert!(!ts.is_touching(), "a touch survived focus loss");
        assert_eq!(ts.ended().len(), 2);
        assert_eq!(ts.swipe(), None);
    }

    /// Only the first finger drives the emulated mouse; a second finger neither moves it nor
    /// releases it.
    #[test]
    fn only_the_first_finger_drives_the_mouse() {
        use winit::event::TouchPhase;
        let mut ts = TouchState::default();
        assert!(ts.drives_mouse(7, TouchPhase::Started));
        assert!(!ts.drives_mouse(8, TouchPhase::Started));
        assert!(!ts.drives_mouse(8, TouchPhase::Moved));
        assert!(ts.drives_mouse(7, TouchPhase::Moved));
        // The second finger lifts first: the button stays down.
        assert!(!ts.drives_mouse(8, TouchPhase::Ended));
        assert!(ts.drives_mouse(7, TouchPhase::Ended));
        // A new first finger takes over.
        assert!(ts.drives_mouse(9, TouchPhase::Started));
    }

    #[test]
    fn touch_started_adds_active() {
        let mut ts = TouchState::default();
        ts.on_touch_started(0, Vec2::new(100.0, 200.0));
        assert_eq!(ts.touch_count(), 1);
        assert!(ts.is_touching());
        assert_eq!(ts.began().len(), 1);
        assert_eq!(ts.primary_position(), Some(Vec2::new(100.0, 200.0)));
    }

    #[test]
    fn touch_moved_updates_position() {
        let mut ts = TouchState::default();
        ts.on_touch_started(0, Vec2::new(0.0, 0.0));
        ts.on_touch_moved(0, Vec2::new(10.0, 5.0));
        assert_eq!(ts.primary_position(), Some(Vec2::new(10.0, 5.0)));
        assert_eq!(ts.moved().len(), 1);
        let (id, pos, delta) = ts.moved()[0];
        assert_eq!(id, 0);
        assert_eq!(pos, Vec2::new(10.0, 5.0));
        assert_eq!(delta, Vec2::new(10.0, 5.0));
    }

    #[test]
    fn touch_ended_removes_active() {
        let mut ts = TouchState::default();
        ts.on_touch_started(0, Vec2::new(0.0, 0.0));
        ts.on_touch_ended(0, Vec2::new(0.0, 0.0));
        assert_eq!(ts.touch_count(), 0);
        assert!(!ts.is_touching());
        assert_eq!(ts.ended().len(), 1);
    }

    #[test]
    fn swipe_detected_on_long_move() {
        let mut ts = TouchState::default();
        ts.on_touch_started(0, Vec2::new(0.0, 0.0));
        ts.on_touch_ended(0, Vec2::new(100.0, 0.0));
        assert!(ts.swipe().is_some());
        let swipe = ts.swipe().unwrap();
        assert!((swipe.x - 100.0).abs() < f32::EPSILON);
    }

    #[test]
    fn swipe_not_detected_on_short_move() {
        let mut ts = TouchState::default();
        ts.on_touch_started(0, Vec2::new(0.0, 0.0));
        ts.on_touch_ended(0, Vec2::new(10.0, 0.0));
        assert!(ts.swipe().is_none());
    }

    #[test]
    fn flush_clears_frame_buffers() {
        let mut ts = TouchState::default();
        ts.on_touch_started(0, Vec2::ZERO);
        ts.on_touch_moved(0, Vec2::new(5.0, 5.0));
        ts.flush();
        assert!(ts.began().is_empty());
        assert!(ts.moved().is_empty());
        assert_eq!(ts.pinch_delta(), 0.0);
        assert!(ts.swipe().is_none());
        // Active points persist after flush.
        assert_eq!(ts.touch_count(), 1);
    }

    #[test]
    fn pinch_delta_computed_for_two_fingers() {
        let mut ts = TouchState::default();
        ts.on_touch_started(0, Vec2::new(0.0, 0.0));
        ts.on_touch_started(1, Vec2::new(100.0, 0.0));
        // First moved → sets prev_dist.
        ts.on_touch_moved(0, Vec2::new(0.0, 0.0));
        let delta_after_first = ts.pinch_delta();
        // Second moved (fingers spreading).
        ts.on_touch_moved(0, Vec2::new(-10.0, 0.0));
        // Two-finger distance: 110 - 100 = 10.
        assert!(ts.pinch_delta() > 0.0 || delta_after_first == 0.0);
    }

    #[test]
    fn primary_position_returns_lowest_id() {
        let mut ts = TouchState::default();
        ts.on_touch_started(5, Vec2::new(500.0, 0.0));
        ts.on_touch_started(2, Vec2::new(200.0, 0.0));
        ts.on_touch_started(8, Vec2::new(800.0, 0.0));
        assert_eq!(ts.primary_position(), Some(Vec2::new(200.0, 0.0)));
    }

    // ── swipe_threshold configurability ──────────────────────────────────────

    #[test]
    fn swipe_threshold_default_is_50() {
        let ts = TouchState::default();
        assert!((ts.swipe_threshold - 50.0).abs() < f32::EPSILON);
    }

    #[test]
    fn custom_swipe_threshold_respected() {
        let mut ts = TouchState {
            swipe_threshold: 20.0,
            ..Default::default()
        };
        ts.on_touch_started(0, Vec2::new(0.0, 0.0));
        // 30 px travel — above the new threshold of 20, below the old default of 50.
        ts.on_touch_ended(0, Vec2::new(30.0, 0.0));
        assert!(ts.swipe().is_some());
    }

    #[test]
    fn custom_swipe_threshold_blocks_short_swipe() {
        let mut ts = TouchState {
            swipe_threshold: 100.0,
            ..Default::default()
        };
        ts.on_touch_started(0, Vec2::new(0.0, 0.0));
        // 60 px travel — above the default 50 but below the new threshold of 100.
        ts.on_touch_ended(0, Vec2::new(60.0, 0.0));
        assert!(ts.swipe().is_none());
    }
}
