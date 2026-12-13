//! Timeline/cutscene system — keyframe-driven entity animation.
//!
//! # Example
//! ```rust,ignore
//! use engine::{Timeline, TimelineSystem, Easing};
//! use glam::Vec2;
//!
//! let mut tl = Timeline::new(2.0);
//! tl.position.add(0.0, Vec2::ZERO, Easing::Linear);
//! tl.position.add(1.0, Vec2::new(200.0, 0.0), Easing::EaseInOut);
//! tl.position.add(2.0, Vec2::new(200.0, 200.0), Easing::EaseOut);
//! world.add_component(entity, tl);
//! app.add_system(TimelineSystem);
//! ```

use serde::{Deserialize, Serialize};

use crate::tween::{Easing, Lerp};

// ── Keyframe<T> ──────────────────────────────────────────────────────────────

/// A keyframe that sets a specific value at a specific time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Keyframe<T: Clone> {
    pub time: f32,
    pub value: T,
    pub easing: Easing,
}

// ── Track<T> ─────────────────────────────────────────────────────────────────

/// A sequence of keyframes of the same type, kept sorted by time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Track<T: Clone + Lerp> {
    keyframes: Vec<Keyframe<T>>,
}

impl<T: Clone + Lerp> Track<T> {
    pub fn new() -> Self {
        Self {
            keyframes: Vec::new(),
        }
    }

    pub fn with_keyframes(keyframes: Vec<Keyframe<T>>) -> Self {
        let mut track = Self { keyframes };
        track.keyframes.sort_by(|a, b| a.time.total_cmp(&b.time));
        track
    }

    /// Adds a keyframe and re-sorts by time.
    pub fn add(&mut self, time: f32, value: T, easing: Easing) -> &mut Self {
        self.keyframes.push(Keyframe {
            time,
            value,
            easing,
        });
        self.keyframes.sort_by(|a, b| a.time.total_cmp(&b.time));
        self
    }

    /// Returns the interpolated value at time `t`.
    /// Returns `None` if there are no keyframes; clamps to the first/last value outside range.
    pub fn sample(&self, t: f32) -> Option<T> {
        if t.is_nan() {
            return None;
        }
        if self.keyframes.is_empty() {
            return None;
        }

        // Skip NaN-time keyframes. `total_cmp` sorts them to the ends (+NaN last, -NaN first),
        // where one became a segment endpoint with a NaN span and leaked its value
        // (`[0→0, 1→1, NaN→99]` sampled at 1.5 gave 99). A track of only NaN times falls
        // back to the first value rather than panicking.
        let start = self.keyframes.iter().position(|kf| !kf.time.is_nan());
        let Some(start) = start else {
            return Some(self.keyframes[0].value.clone());
        };
        let end = self
            .keyframes
            .iter()
            .rposition(|kf| !kf.time.is_nan())
            .unwrap()
            + 1;
        let keys = &self.keyframes[start..end];

        // Before first keyframe — clamp to first value
        if t <= keys[0].time {
            return Some(keys[0].value.clone());
        }

        // After last keyframe — clamp to last value
        let last = keys.last().unwrap();
        if t >= last.time {
            return Some(last.value.clone());
        }

        // Find the last keyframe with time <= t. `keys[0].time < t < last.time`, so it exists
        // and is not the last one.
        let idx = keys.iter().rposition(|kf| kf.time <= t).unwrap();
        let a = &keys[idx];
        let b = &keys[idx + 1];

        let span = b.time - a.time;
        let local_t = if span > 1e-6 {
            (t - a.time) / span
        } else {
            1.0
        };
        let eased_t = a.easing.apply(local_t);

        Some(T::lerp(&a.value, &b.value, eased_t))
    }

    /// Total duration of the track (the time of the last keyframe).
    pub fn duration(&self) -> f32 {
        self.keyframes.last().map(|kf| kf.time).unwrap_or(0.0)
    }

    pub fn is_empty(&self) -> bool {
        self.keyframes.is_empty()
    }

    // ── Keyframe inspection / editing (editor / tooling) ───────────────────────

    /// The keyframes, sorted by time (read-only). For an editor/timeline view.
    pub fn keyframes(&self) -> &[Keyframe<T>] {
        &self.keyframes
    }

    /// Number of keyframes.
    pub fn len(&self) -> usize {
        self.keyframes.len()
    }

    /// Remove the keyframe at `index`, returning it. `None` if out of range.
    pub fn remove(&mut self, index: usize) -> Option<Keyframe<T>> {
        if index < self.keyframes.len() {
            Some(self.keyframes.remove(index))
        } else {
            None
        }
    }

    /// Set the time of the keyframe at `index` and re-sort the track. Returns `false` if `index`
    /// is out of range. (Indices may change after the re-sort — re-read [`keyframes`](Self::keyframes).)
    pub fn set_time(&mut self, index: usize, time: f32) -> bool {
        if index >= self.keyframes.len() {
            return false;
        }
        self.keyframes[index].time = time;
        self.keyframes.sort_by(|a, b| a.time.total_cmp(&b.time));
        true
    }

    /// Set the value of the keyframe at `index`. Returns `false` if out of range.
    /// Does not re-sort — the value does not affect keyframe ordering (time does).
    pub fn set_value(&mut self, index: usize, value: T) -> bool {
        if let Some(kf) = self.keyframes.get_mut(index) {
            kf.value = value;
            true
        } else {
            false
        }
    }

    /// Set the easing of the keyframe at `index`. Returns `false` if out of range.
    pub fn set_easing(&mut self, index: usize, easing: Easing) -> bool {
        if let Some(kf) = self.keyframes.get_mut(index) {
            kf.easing = easing;
            true
        } else {
            false
        }
    }

    /// Remove all keyframes.
    pub fn clear(&mut self) {
        self.keyframes.clear();
    }
}

impl<T: Clone + Lerp> Default for Track<T> {
    fn default() -> Self {
        Self::new()
    }
}

// ── CameraTarget marker ─────────────────────────────────────────────────────────

/// Marker that redirects a [`Timeline`] from the entity's own `Transform`/`Sprite`
/// to the global [`Camera`](crate::camera::Camera) resource. With this component
/// present, [`TimelineSystem`] writes the `position` track to `Camera::position`
/// and the `zoom` track to `Camera::zoom`, letting a `Timeline` author camera
/// pans/zooms for cutscenes. The entity is a virtual camera rig: its other tracks
/// (rotation/scale/color/alpha) are ignored, and no `Transform` is required.
///
/// ```rust,ignore
/// let mut cam_tl = Timeline::new(3.0);
/// cam_tl.position.add(0.0, Vec2::new(0.0, 0.0), Easing::EaseInOut);
/// cam_tl.position.add(3.0, Vec2::new(400.0, 0.0), Easing::EaseInOut);
/// cam_tl.zoom.add(0.0, 1.0, Easing::Linear);
/// cam_tl.zoom.add(3.0, 1.5, Easing::EaseOut);
/// let rig = world.spawn();
/// world.add_component(rig, cam_tl);
/// world.add_component(rig, CameraTarget);
/// ```
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct CameraTarget;

// ── Timeline component ─────────────────────────────────────────────────────────

/// Timeline component attached to an entity. `TimelineSystem` drives it every frame.
///
/// # Example
/// ```rust,ignore
/// let mut tl = Timeline::new(2.0); // 2-second timeline
/// tl.position.add(0.0, Vec2::new(0., 0.), Easing::Linear);
/// tl.position.add(1.0, Vec2::new(200., 0.), Easing::EaseInOut);
/// tl.position.add(2.0, Vec2::new(200., 200.), Easing::EaseOut);
/// world.add_component(entity, tl);
/// app.add_system(TimelineSystem);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Timeline {
    /// Total playback duration in seconds.
    pub duration: f32,
    /// Current playback position in seconds.
    pub time: f32,
    /// Whether the timeline loops.
    pub looping: bool,
    /// Whether the timeline is playing (the system does not advance time when false).
    pub playing: bool,

    // ── Tracks ──────────────────────────────────────────────────────────────────
    pub position: Track<glam::Vec2>,
    pub rotation: Track<f32>,
    pub scale: Track<glam::Vec2>,
    pub color: Track<crate::color::Color>,
    pub alpha: Track<f32>,
    /// Camera zoom track. Only applied when the entity also carries
    /// [`CameraTarget`]; empty (inert) by default, so ordinary timelines that
    /// drive a `Transform`/`Sprite` are unaffected.
    pub zoom: Track<f32>,
}

impl Timeline {
    pub fn new(duration: f32) -> Self {
        Self {
            duration,
            time: 0.0,
            looping: false,
            playing: true,
            position: Track::new(),
            rotation: Track::new(),
            scale: Track::new(),
            color: Track::new(),
            alpha: Track::new(),
            zoom: Track::new(),
        }
    }

    /// Enables looping and returns self (builder pattern).
    pub fn looping(mut self) -> Self {
        self.looping = true;
        self
    }

    pub fn play(&mut self) {
        self.playing = true;
    }
    pub fn pause(&mut self) {
        self.playing = false;
    }
    pub fn restart(&mut self) {
        self.time = 0.0;
        self.playing = true;
    }

    /// Returns `true` if a non-looping timeline has played to the end.
    pub fn is_finished(&self) -> bool {
        !self.looping && self.time >= self.duration
    }
}

impl Default for Timeline {
    fn default() -> Self {
        Self::new(1.0)
    }
}

// ── TimelineSystem ────────────────────────────────────────────────────────────

pub struct TimelineSystem;

impl TimelineSystem {
    /// Schedule label for ordering via `add_system_labeled`.
    pub const LABEL: crate::ecs::schedule::SystemLabel = "engine::timeline";
}

impl crate::ecs::System for TimelineSystem {
    fn name(&self) -> &'static str {
        "TimelineSystem"
    }

    fn run(&mut self, world: &mut crate::ecs::World, dt: f32) {
        use crate::camera::Camera;
        use crate::components::{Sprite, Transform};

        // Collect entities with Timeline first to avoid borrow conflicts
        let entities: Vec<crate::ecs::Entity> = world.query::<Timeline>().map(|(e, _)| e).collect();

        for entity in entities {
            // Advance and sample under one borrow, then apply: everything sampled is `Copy`.
            let Some(tl) = world.get_mut::<Timeline>(entity) else {
                continue;
            };

            // Advance time
            if tl.playing && !tl.is_finished() {
                tl.time += dt;
                if tl.looping && tl.time > tl.duration {
                    // Wrap with modulo (not a single subtract) so a `dt` larger than
                    // `duration` — e.g. resuming after a long stall — lands inside
                    // [0, duration) in one frame instead of stuttering toward it.
                    // Guard against `duration == 0` (`% 0.0` is NaN).
                    if tl.duration > 0.0 {
                        tl.time %= tl.duration;
                    }
                } else {
                    tl.time = tl.time.min(tl.duration);
                }
            }

            let t = tl.time;
            let position = tl.position.sample(t);
            let rotation = tl.rotation.sample(t);
            let scale = tl.scale.sample(t);
            let color = tl.color.sample(t);
            let alpha = tl.alpha.sample(t);
            let zoom = tl.zoom.sample(t);
            world.mark_rewritten::<Timeline>(entity);

            // A `CameraTarget` entity drives the `Camera` resource (a virtual
            // rig) instead of its own Transform/Sprite: position → camera
            // position, zoom → camera zoom. Its other tracks are ignored.
            if world.get::<CameraTarget>(entity).is_some() {
                if let Some(cam) = world.resource_mut::<Camera>() {
                    if let Some(pos) = position {
                        cam.position = pos;
                    }
                    if let Some(zoom) = zoom {
                        cam.zoom = zoom;
                    }
                }
                continue;
            }

            if let Some(transform) = world.get_mut::<Transform>(entity) {
                if let Some(pos) = position {
                    transform.position = pos;
                }
                if let Some(rot) = rotation {
                    transform.rotation = rot;
                }
                if let Some(scale) = scale {
                    transform.scale = scale;
                }
            }

            if let Some(sprite) = world.get_mut::<Sprite>(entity) {
                if let Some(color) = color {
                    sprite.color = color;
                }
                // Alpha overrides sprite.color.a
                if let Some(alpha) = alpha {
                    sprite.color.a = alpha;
                }
            }
        }
    }
}

// ── Unit tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::Camera;
    use crate::components::Transform;
    use crate::ecs::{System, World};
    use crate::tween::Easing;
    use glam::Vec2;

    /// A timeline added and then replaced in the same tick is in both tracking sets; running the
    /// system leaves it reported as added only, as the old take + re-add did.
    #[test]
    fn same_tick_added_timeline_is_not_reported_as_changed() {
        let mut world = World::new();
        let e = world.spawn();
        world.add_component(e, Timeline::new(1.0));
        world.add_component(e, Timeline::new(2.0));
        assert_eq!(world.query_changed::<Timeline>().count(), 1);
        TimelineSystem.run(&mut world, 0.1);
        assert_eq!(world.query_added::<Timeline>().count(), 1);
        assert_eq!(world.query_changed::<Timeline>().count(), 0);
    }

    #[test]
    fn track_sample_before_first_keyframe() {
        let mut track: Track<f32> = Track::new();
        track.add(1.0, 10.0, Easing::Linear);
        assert_eq!(track.sample(0.0), Some(10.0));
    }

    #[test]
    fn track_sample_after_last_keyframe() {
        let mut track: Track<f32> = Track::new();
        track.add(0.0, 0.0, Easing::Linear);
        track.add(1.0, 100.0, Easing::Linear);
        assert_eq!(track.sample(2.0), Some(100.0));
    }

    #[test]
    fn track_linear_interpolation() {
        let mut track: Track<f32> = Track::new();
        track.add(0.0, 0.0, Easing::Linear);
        track.add(1.0, 100.0, Easing::Linear);
        let v = track.sample(0.5).unwrap();
        assert!((v - 50.0).abs() < 1e-4, "expected ~50, got {v}");
    }

    #[test]
    fn track_empty_returns_none() {
        let track: Track<f32> = Track::new();
        assert!(track.sample(0.5).is_none());
    }

    #[test]
    fn all_nan_keyframe_times_do_not_panic() {
        // Degenerate track where all keyframe times are NaN: rposition returns None,
        // which previously caused a .unwrap() panic. Now falls back to the first value.
        let mut track: Track<f32> = Track::new();
        track.add(f32::NAN, 1.0, Easing::Linear);
        track.add(f32::NAN, 2.0, Easing::Linear);
        let v = track.sample(0.5);
        assert!(v.is_some(), "all-NaN track should fall back, not panic");
    }

    #[test]
    fn timeline_is_finished_when_time_reached() {
        let mut tl = Timeline::new(1.0);
        tl.time = 1.0;
        assert!(tl.is_finished());
    }

    #[test]
    fn timeline_looping_not_finished() {
        let mut tl = Timeline::new(1.0).looping();
        tl.time = 1.5;
        assert!(!tl.is_finished());
    }

    #[test]
    fn track_vec2_lerp() {
        let mut track: Track<Vec2> = Track::new();
        track.add(0.0, Vec2::ZERO, Easing::Linear);
        track.add(1.0, Vec2::new(100.0, 0.0), Easing::Linear);
        let v = track.sample(0.25).unwrap();
        assert!((v.x - 25.0).abs() < 1e-4, "expected x≈25, got {}", v.x);
    }

    #[test]
    fn track_with_keyframes_sorted() {
        // Insert keyframes out of order — should still sort correctly
        let kfs = vec![
            Keyframe {
                time: 1.0,
                value: 100.0_f32,
                easing: Easing::Linear,
            },
            Keyframe {
                time: 0.0,
                value: 0.0_f32,
                easing: Easing::Linear,
            },
        ];
        let track = Track::with_keyframes(kfs);
        let v = track.sample(0.5).unwrap();
        assert!((v - 50.0).abs() < 1e-4, "expected ~50, got {v}");
    }

    #[test]
    fn track_sample_nan_returns_none() {
        let mut track: Track<f32> = Track::new();
        track.add(0.0, 0.0, Easing::Linear);
        track.add(1.0, 1.0, Easing::Linear);
        assert_eq!(track.sample(f32::NAN), None);
    }

    #[test]
    fn track_nan_keyframe_does_not_panic_normal_sample() {
        let mut track: Track<f32> = Track::new();
        track.add(f32::NAN, 99.0, Easing::Linear);
        track.add(0.0, 0.0, Easing::Linear);
        track.add(1.0, 1.0, Easing::Linear);
        // Normal time sampling should return a value without panicking even with a NaN keyframe
        let v = track.sample(0.5);
        assert!(
            v.is_some(),
            "normal sample must not panic with NaN keyframe"
        );
    }

    /// A NaN-time keyframe sorts last (`total_cmp`) and became the segment's `b`: the span was
    /// NaN, `local_t` fell back to 1.0, and its value leaked. A negative NaN sorts first and
    /// leaked the same way below the first real key. NaN-time keys are now skipped.
    #[test]
    fn nan_time_keyframe_value_does_not_leak() {
        let mut track: Track<f32> = Track::new();
        track.add(0.0, 0.0, Easing::Linear);
        track.add(1.0, 1.0, Easing::Linear);
        track.add(f32::NAN, 99.0, Easing::Linear);
        track.add(-f32::NAN, -99.0, Easing::Linear);
        assert_eq!(track.sample(1.5), Some(1.0), "after the last real key");
        assert_eq!(track.sample(0.5), Some(0.5), "between real keys");
        assert_eq!(track.sample(-1.0), Some(0.0), "before the first real key");
    }

    #[test]
    fn track_sorting_accepts_nan_times() {
        let mut track: Track<f32> = Track::new();
        track.add(f32::NAN, 1.0, Easing::Linear);
        track.add(0.0, 2.0, Easing::Linear);
        track.add(0.0, 3.0, Easing::Linear);

        assert_eq!(track.sample(0.0), Some(2.0));
        assert!(track.duration().is_nan());
    }

    #[test]
    fn track_duration() {
        let mut track: Track<f32> = Track::new();
        assert_eq!(track.duration(), 0.0);
        track.add(0.5, 1.0, Easing::Linear);
        track.add(2.0, 5.0, Easing::Linear);
        assert!((track.duration() - 2.0).abs() < 1e-6);
    }

    #[test]
    fn timeline_default_playing() {
        let tl = Timeline::new(1.0);
        assert!(tl.playing);
        assert!(!tl.looping);
        assert!(!tl.is_finished());
    }

    #[test]
    fn timeline_restart_resets_time() {
        let mut tl = Timeline::new(1.0);
        tl.time = 0.9;
        tl.pause();
        tl.restart();
        assert_eq!(tl.time, 0.0);
        assert!(tl.playing);
    }

    // ── CameraTarget camera driving ──────────────────────────────────────────────

    fn pan_timeline() -> Timeline {
        let mut tl = Timeline::new(2.0);
        tl.position.add(0.0, Vec2::new(0.0, 0.0), Easing::Linear);
        tl.position.add(2.0, Vec2::new(200.0, 0.0), Easing::Linear);
        tl
    }

    #[test]
    fn camera_target_timeline_drives_camera_position() {
        let mut world = World::new();
        world.insert_resource(Camera::default());
        let rig = world.spawn();
        world.add_component(rig, pan_timeline());
        world.add_component(rig, CameraTarget);

        // advance 1.0s into a 2.0s linear pan 0→200 → midpoint 100
        TimelineSystem.run(&mut world, 1.0);
        let cam = world.resource::<Camera>().unwrap();
        assert!(
            (cam.position.x - 100.0).abs() < 1e-3,
            "expected camera.x≈100, got {}",
            cam.position.x
        );
    }

    #[test]
    fn camera_target_timeline_drives_camera_zoom() {
        let mut world = World::new();
        world.insert_resource(Camera::default());
        let mut tl = Timeline::new(2.0);
        tl.zoom.add(0.0, 1.0, Easing::Linear);
        tl.zoom.add(2.0, 2.0, Easing::Linear);
        let rig = world.spawn();
        world.add_component(rig, tl);
        world.add_component(rig, CameraTarget);

        TimelineSystem.run(&mut world, 1.0);
        let cam = world.resource::<Camera>().unwrap();
        assert!(
            (cam.zoom - 1.5).abs() < 1e-3,
            "expected zoom≈1.5, got {}",
            cam.zoom
        );
    }

    #[test]
    fn camera_target_ignores_own_transform() {
        let mut world = World::new();
        world.insert_resource(Camera::default());
        let rig = world.spawn();
        world.add_component(rig, pan_timeline());
        world.add_component(rig, CameraTarget);
        world.add_component(
            rig,
            Transform {
                position: Vec2::new(7.0, 9.0),
                ..Default::default()
            },
        );

        TimelineSystem.run(&mut world, 1.0);
        // Camera moved …
        assert!((world.resource::<Camera>().unwrap().position.x - 100.0).abs() < 1e-3);
        // … but the rig's own Transform is left untouched (it's a virtual rig).
        assert_eq!(
            world.get::<Transform>(rig).unwrap().position,
            Vec2::new(7.0, 9.0)
        );
    }

    #[test]
    fn non_camera_timeline_leaves_camera_untouched() {
        let mut world = World::new();
        world.insert_resource(Camera::default());
        let e = world.spawn();
        world.add_component(e, pan_timeline());
        world.add_component(e, Transform::default());

        TimelineSystem.run(&mut world, 1.0);
        // Camera resource is untouched without the CameraTarget marker …
        let cam = world.resource::<Camera>().unwrap();
        assert_eq!(cam.position, Vec2::ZERO);
        assert_eq!(cam.zoom, 1.0);
        // … and the entity's own Transform is driven as before.
        assert!((world.get::<Transform>(e).unwrap().position.x - 100.0).abs() < 1e-3);
    }

    #[test]
    fn looping_timeline_wraps_large_dt_with_modulo() {
        let mut world = World::new();
        let e = world.spawn();
        // duration 1.0, looping; advance by dt (2.5) larger than one period.
        world.add_component(e, Timeline::new(1.0).looping());
        TimelineSystem.run(&mut world, 2.5);
        let t = world.get::<Timeline>(e).unwrap().time;
        // Modulo wrap lands inside [0, duration) in one frame: 2.5 % 1.0 = 0.5.
        // (Single-subtract would leave 1.5 — still past the end.)
        assert!(
            (t - 0.5).abs() < 1e-5,
            "looping timeline should wrap with modulo, got {t}"
        );
    }

    // ── Track editor accessors + edit ops ──────────────────────────────────────

    fn three_kf_track() -> Track<f32> {
        let mut track: Track<f32> = Track::new();
        track
            .add(0.0, 0.0, Easing::Linear)
            .add(1.0, 10.0, Easing::Linear)
            .add(2.0, 20.0, Easing::Linear);
        track
    }

    #[test]
    fn track_keyframes_accessor_is_sorted() {
        let track = three_kf_track();
        let kfs = track.keyframes();
        assert_eq!(track.len(), 3);
        assert_eq!(kfs.len(), 3);
        assert_eq!(kfs[0].time, 0.0);
        assert_eq!(kfs[1].time, 1.0);
        assert_eq!(kfs[2].time, 2.0);
    }

    #[test]
    fn track_remove_keyframe() {
        let mut track = three_kf_track();
        let removed = track.remove(1).expect("removed middle keyframe");
        assert_eq!(removed.time, 1.0);
        assert_eq!(track.len(), 2);
        assert_eq!(track.keyframes()[1].time, 2.0);
        assert!(track.remove(9).is_none(), "out-of-range remove is None");
    }

    #[test]
    fn track_set_time_resorts() {
        let mut track = three_kf_track();
        // Move the first keyframe (t=0, value=0) past the others.
        assert!(track.set_time(0, 5.0));
        let kfs = track.keyframes();
        // Re-sorted: 1.0, 2.0, 5.0; the moved keyframe (value 0) is now last.
        assert_eq!(kfs[0].time, 1.0);
        assert_eq!(kfs[2].time, 5.0);
        assert_eq!(kfs[2].value, 0.0, "the moved keyframe kept its value");
        assert!(!track.set_time(9, 1.0), "out-of-range set_time is false");
    }

    #[test]
    fn track_clear() {
        let mut track = three_kf_track();
        track.clear();
        assert!(track.is_empty());
        assert_eq!(track.len(), 0);
    }

    #[test]
    fn track_set_value_and_easing() {
        let mut track = three_kf_track();
        // Keyframe 1 is (t=1.0, value=10.0). set_value changes value without re-sorting.
        assert!(track.set_value(1, 99.0));
        assert_eq!(track.keyframes()[1].value, 99.0);
        assert_eq!(
            track.keyframes()[1].time,
            1.0,
            "set_value must not move the keyframe"
        );
        // set_easing updates the easing in place.
        assert!(track.set_easing(0, Easing::EaseInOut));
        assert!(matches!(track.keyframes()[0].easing, Easing::EaseInOut));
        // Out-of-range index is a no-op false.
        assert!(!track.set_value(9, 0.0));
        assert!(!track.set_easing(9, Easing::Linear));
    }

    // ── Serde round-trip tests ─────────────────────────────────────────────────

    fn rich_timeline() -> Timeline {
        let mut tl = Timeline::new(3.0);
        tl.position
            .add(0.0, Vec2::ZERO, Easing::Linear)
            .add(1.5, Vec2::new(100.0, 50.0), Easing::EaseInOut)
            .add(3.0, Vec2::new(200.0, 100.0), Easing::EaseOut);
        tl.rotation.add(0.0, 0.0_f32, Easing::Linear).add(
            3.0,
            std::f32::consts::PI,
            Easing::EaseIn,
        );
        tl.color.add(
            0.0,
            crate::color::Color::rgba(1.0, 0.0, 0.0, 1.0),
            Easing::Linear,
        );
        tl.zoom
            .add(0.0, 1.0_f32, Easing::Linear)
            .add(3.0, 2.0_f32, Easing::EaseOut);
        tl.looping = true;
        tl
    }

    #[test]
    fn timeline_serde_round_trip_ron() {
        let original = rich_timeline();
        let serialized = ron::to_string(&original).expect("serialize must succeed");
        let deserialized: Timeline = ron::from_str(&serialized).expect("deserialize must succeed");

        // Keyframe counts survive.
        assert_eq!(
            deserialized.position.len(),
            original.position.len(),
            "position keyframe count must survive round-trip"
        );
        assert_eq!(
            deserialized.rotation.len(),
            original.rotation.len(),
            "rotation keyframe count must survive round-trip"
        );
        assert_eq!(
            deserialized.color.len(),
            original.color.len(),
            "color keyframe count must survive round-trip"
        );
        assert_eq!(
            deserialized.zoom.len(),
            original.zoom.len(),
            "zoom keyframe count must survive round-trip"
        );

        // A sampled value survives (position at t=1.5 should be ~(100, 50)).
        let pos = deserialized.position.sample(1.5).unwrap();
        assert!(
            (pos.x - 100.0).abs() < 1e-3 && (pos.y - 50.0).abs() < 1e-3,
            "sampled position at t=1.5 must be ~(100, 50), got {:?}",
            pos
        );

        // Metadata fields survive.
        assert!((deserialized.duration - 3.0).abs() < 1e-6);
        assert!(deserialized.looping);
    }

    #[test]
    fn camera_target_serde_round_trip_ron() {
        let ct = CameraTarget;
        let s = ron::to_string(&ct).expect("CameraTarget serialize must succeed");
        let _rt: CameraTarget = ron::from_str(&s).expect("CameraTarget deserialize must succeed");
    }

    #[test]
    fn timeline_serde_registry_round_trip() {
        use crate::ecs::World;
        use crate::prefab::SerdeComponentRegistry;

        let mut registry = SerdeComponentRegistry::default();
        registry.register::<Timeline>("Timeline", None);
        registry.register::<CameraTarget>("CameraTarget", None);

        // Build world with both components.
        let mut world = World::new();
        let e = world.spawn();
        world.add_component(e, rich_timeline());
        world.add_component(e, CameraTarget);

        // Serialize.
        let components = registry.serialize_entity(&world, e);
        assert!(
            components.contains_key("Timeline"),
            "registry must serialize Timeline"
        );
        assert!(
            components.contains_key("CameraTarget"),
            "registry must serialize CameraTarget"
        );

        // Deserialize into a fresh entity.
        let mut world2 = World::new();
        let e2 = world2.spawn();
        registry.deserialize_into(&mut world2, e2, &components);

        let tl = world2
            .get::<Timeline>(e2)
            .expect("Timeline must be present after registry round-trip");
        assert_eq!(tl.position.len(), 3, "position keyframes must survive");
        assert!(tl.looping, "looping flag must survive");

        assert!(
            world2.get::<CameraTarget>(e2).is_some(),
            "CameraTarget must be present after registry round-trip"
        );
    }
}
