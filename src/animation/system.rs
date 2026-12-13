use crate::animation::events::{AnimationEvent, AnimationEvents};
use crate::animation::player::{AnimationPlayer, BlendWeight};
use crate::ecs::{Entity, Events, System, World};
use crate::renderer::uv::BlendUv;

/// Advances the `AnimationPlayer` timer every frame and synchronizes
/// `UvRect` / `BlendWeight` / `BlendUv` components.
///
/// During a crossfade both clips (from and to) advance in parallel.
/// The from-frame is written to `UvRect` and the to-frame UV plus progress (weight)
/// to `BlendUv`. The shader blends them with `mix(from, to, weight)` for a
/// smooth crossfade. `BlendWeight` is always updated (1.0 when not transitioning)
/// and can be read by game code.
///
/// The `scratch` buffer is reused across frames to avoid a per-frame allocation.
/// Create with `AnimationSystem::new()` or `AnimationSystem::default()`.
#[derive(Default)]
pub struct AnimationSystem {
    scratch: Vec<Entity>,
    /// Frames the current (outgoing) clip's playhead entered this tick, for one entity at a time.
    /// Scratch: cleared per entity, so the hot path allocates nothing after warm-up.
    entered: Vec<usize>,
    /// The same for the incoming clip of a crossfade.
    entered_to: Vec<usize>,
    /// Set once after warning that `AnimationEvents` are present but `Events<AnimationEvent>` was
    /// never registered, so the warning is not repeated every frame.
    warned_no_event_bus: bool,
}

impl AnimationSystem {
    /// Creates a new `AnimationSystem` with a pre-allocated scratch buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Schedule label. Other systems can request execution after this one via
    /// `SystemConfig::new().after(AnimationSystem::LABEL)`
    /// (e.g. StateMachineSystem must run after; BlendTreeSystem must run before).
    pub const LABEL: crate::ecs::schedule::SystemLabel = "engine::animation";
}

/// Returns the duration of a single frame for the given `fps`.
///
/// When `fps <= 0` (stopped or invalid) the result is `+∞` so that `while
/// timer >= frame_dur` never fires, preventing an infinite loop on negative
/// fps values.
#[inline]
fn frame_dur(fps: f32) -> f32 {
    if fps > 0.0 {
        1.0 / fps
    } else {
        f32::INFINITY
    }
}

/// `add_component`, but overwriting an existing value where it sits: a replacing
/// `add_component` boxes every value anew, three times per entity per frame here. Both record
/// the write as a change.
fn write<T: Send + Sync + 'static>(world: &mut World, entity: Entity, value: T) {
    match world.get_mut_tracked::<T>(entity) {
        Some(slot) => *slot = value,
        None => world.add_component(entity, value),
    }
}

impl System for AnimationSystem {
    fn run(&mut self, world: &mut World, dt: f32) {
        self.scratch.clear();
        self.scratch
            .extend(world.query::<AnimationPlayer>().map(|(e, _)| e));

        // Frame events entered this tick, flushed into `Events<AnimationEvent>` after the loop.
        // Local, and stays empty — therefore unallocated — on the hot path where no event matches.
        let mut pending: Vec<AnimationEvent> = Vec::new();

        for i in 0..self.scratch.len() {
            let entity = self.scratch[i];
            // Frames the playhead *entered* (transitioned onto) this tick, per side, and the clip
            // each belongs to. Captured during the borrowed advance below, matched against
            // `AnimationEvents` once the borrow is released.
            self.entered.clear();
            self.entered_to.clear();
            let mut active_clip = 0usize;
            let mut to_clip_index = 0usize;

            let (uv, weight, blend_uv) = {
                let Some(player) = world.get_mut::<AnimationPlayer>(entity) else {
                    continue;
                };

                // ── Advance current (outgoing) clip ──────────────────────────
                //
                // During a crossfade the outgoing clip advances only by the part of `dt` that
                // falls inside the fade. On the completion tick it used to be skipped entirely,
                // so a frame it entered before the fade ended never emitted its event. The
                // incoming clip's `to_timer` then replaces `player.timer` at the swap below, so
                // nothing is counted twice.
                let out_dt = match &player.crossfade {
                    Some(cf) => (cf.duration - cf.elapsed).max(0.0).min(dt),
                    None => dt,
                };
                let has_frames = player
                    .clips
                    .get(player.current_clip)
                    .is_some_and(|c| !c.frames.is_empty());
                if !has_frames && player.crossfade.is_none() {
                    // Nothing to show or advance. During a crossfade, though, fall through: a
                    // `continue` here skipped the incoming clip's advance and event dispatch
                    // for the whole fade out of an empty clip.
                    continue;
                }
                if has_frames {
                    let clip = &player.clips[player.current_clip];
                    // fps <= 0 → frame_dur = +inf — do not advance frames (0 = paused,
                    // negative = prevent infinite loop).
                    let dur = frame_dur(clip.fps);
                    let n = clip.frames.len();
                    let looping = clip.looping;
                    active_clip = player.current_clip;
                    player.timer += out_dt;
                    while player.timer >= dur {
                        player.timer -= dur;
                        let prev_frame = player.current_frame;
                        if looping {
                            player.current_frame = (player.current_frame + 1) % n;
                            // Record only a genuine transition (a 1-frame loop, n == 1, stays put
                            // and emits nothing); a looping clip re-records frame 0 each wrap.
                            if player.current_frame != prev_frame {
                                self.entered.push(player.current_frame);
                            }
                        } else {
                            player.current_frame = (player.current_frame + 1).min(n - 1);
                            // Record the entry, but not a held last frame (prev == current), so a
                            // finished clip does not re-emit its last-frame event every tick.
                            if player.current_frame != prev_frame {
                                self.entered.push(player.current_frame);
                            }
                            // Non-looping: once the last frame is reached the timer has
                            // already been clamped to that frame; stop draining to avoid
                            // an infinite loop (dur is finite but frame never advances).
                            if player.current_frame + 1 >= n {
                                player.timer = 0.0;
                                // Mark the clip as finished now that AnimationSystem has
                                // advanced the playhead to the last frame. `is_finished()`
                                // reads this flag rather than comparing frame indices, so a
                                // 1-frame clip is NOT finished at construction time (before
                                // any dt has elapsed) — it becomes finished only here.
                                player.finished = true;
                                break;
                            }
                        }
                    }
                }

                // ── Advance crossfade (incoming clip) ────────────────────────
                if let Some(cf) = player.crossfade.as_mut() {
                    cf.elapsed += dt;

                    if let Some(to_clip) = player.clips.get(cf.to_clip) {
                        if !to_clip.frames.is_empty() {
                            // Same rules as the current clip above, including `finished`, which
                            // is kept per side (`to_finished`) and carried over at the swap.
                            let dur = frame_dur(to_clip.fps);
                            let n = to_clip.frames.len();
                            let looping = to_clip.looping;
                            cf.to_timer += dt;
                            to_clip_index = cf.to_clip;
                            while cf.to_timer >= dur {
                                cf.to_timer -= dur;
                                let prev_frame = cf.to_frame;
                                if looping {
                                    cf.to_frame = (cf.to_frame + 1) % n;
                                } else {
                                    cf.to_frame = (cf.to_frame + 1).min(n - 1);
                                }
                                if cf.to_frame != prev_frame {
                                    self.entered_to.push(cf.to_frame);
                                }
                                if !looping && cf.to_frame + 1 >= n {
                                    cf.to_timer = 0.0;
                                    cf.to_finished = true;
                                    break;
                                }
                            }
                        }
                    }

                    // The transition has finished: the incoming clip becomes current, carrying
                    // its timer (so the first post-blend frame lasts `frame_dur - to_timer`, no
                    // low-fps stutter) and its own `finished` flag.
                    if cf.elapsed >= cf.duration {
                        player.current_clip = cf.to_clip;
                        player.current_frame = cf.to_frame;
                        player.timer = cf.to_timer;
                        player.finished = cf.to_finished;
                        player.crossfade = None;
                    }
                }

                // ── Determine output UV ───────────────────────────────────────
                // Always write the from-frame to UvRect; if crossfading, also pass the
                // to-frame UV + progress (weight) via BlendUv. The shader blends the two.
                let weight = player.blend_weight();
                let uv = player.current_uv();
                let blend_uv = if let Some(cf) = &player.crossfade {
                    let to = player.clips[cf.to_clip]
                        .frames
                        .get(cf.to_frame)
                        .copied()
                        .unwrap_or(crate::renderer::uv::UvRect::FULL);
                    BlendUv { to, weight }
                } else {
                    // Not transitioning — weight 0 so the renderer treats it as a single frame.
                    BlendUv {
                        to: uv,
                        weight: 0.0,
                    }
                };

                (uv, weight, blend_uv)
            };

            // Write components after the AnimationPlayer borrow is released
            write(world, entity, uv);
            write(world, entity, BlendWeight(weight));
            write(world, entity, blend_uv);

            // Match the frames entered this tick against the entity's event defs (if any).
            // Outgoing (current) clip first, then the incoming clip of a crossfade.
            if !self.entered.is_empty() || !self.entered_to.is_empty() {
                if let Some(defs) = world.get::<AnimationEvents>(entity) {
                    let sides = [
                        (active_clip, &self.entered),
                        (to_clip_index, &self.entered_to),
                    ];
                    for (clip, frames) in sides {
                        for &frame in frames {
                            for def in &defs.events {
                                if def.clip == clip && def.frame == frame {
                                    pending.push(AnimationEvent {
                                        entity,
                                        clip,
                                        frame,
                                        tag: def.tag.clone(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        // Flush the frame events once, after every player has advanced. Dropping them when the bus
        // is unregistered (with a single warning) keeps `AnimationEvents` opt-in without forcing a
        // game that ignores events to register a bus.
        if !pending.is_empty() {
            if let Some(bus) = world.resource_mut::<Events<AnimationEvent>>() {
                for ev in pending {
                    bus.send(ev);
                }
            } else if !self.warned_no_event_bus {
                self.warned_no_event_bus = true;
                log::warn!(
                    "AnimationEvents are present but Events<AnimationEvent> is not registered, so \
                     animation events are being dropped. Call \
                     App::register_event::<AnimationEvent>() during setup."
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::player::{AnimationClip, AnimationPlayer};
    use crate::ecs::World;
    use crate::renderer::uv::UvRect;

    fn make_clip(n_frames: usize, fps: f32, looping: bool) -> AnimationClip {
        AnimationClip {
            frames: vec![UvRect::FULL; n_frames],
            fps,
            looping,
        }
    }

    // ── Bug #2: to_timer must be carried on crossfade completion ─────────────────

    /// Low-fps stutter test: after crossfade completion the first post-blend frame
    /// must consume only `frame_dur - to_timer_remainder`, not a full `frame_dur`.
    ///
    /// Setup: two clips at 5 fps (frame_dur = 200 ms).  Advance the crossfade so it
    /// completes in a tick where `to_timer = 80 ms`.  The next tick (dt = 100 ms) must
    /// NOT advance to the next frame — `timer` after that tick must be 180 ms, not ≥ 200 ms.
    #[test]
    fn completion_carries_to_timer_no_double_dt() {
        let frame_dur_ms = 200.0_f32; // fps = 5.0
        let fps = 1000.0 / frame_dur_ms;
        let mut world = World::new();
        let e = world.spawn();
        world.add_component(
            e,
            AnimationPlayer::new(vec![
                make_clip(4, fps, true), // clip 0 (A)
                make_clip(4, fps, true), // clip 1 (B)
            ]),
        );

        let mut sys = AnimationSystem::new();

        // Start A→B crossfade with duration = 0.3 s
        world
            .get_mut::<AnimationPlayer>(e)
            .unwrap()
            .play_with_crossfade(1, 0.3);

        // Advance until just before completion (elapsed < 0.3)
        // Tick 1: dt = 0.15 s → elapsed = 0.15, to_timer = 0.15 (< 0.2, no frame advance yet)
        sys.run(&mut world, 0.15);
        {
            let p = world.get::<AnimationPlayer>(e).unwrap();
            assert!(p.is_crossfading(), "crossfade should still be in progress");
        }

        // Tick 2: dt = 0.18 s → elapsed = 0.33 ≥ 0.3 → completes this tick
        // to_timer = 0.15 + 0.18 = 0.33 → wraps once (0.33 - 0.20 = 0.13), so to_timer = 0.13 s
        // After completion, player.timer must equal 0.13 s (not 0.0, not 0.13 + 0.18)
        sys.run(&mut world, 0.18);
        {
            let p = world.get::<AnimationPlayer>(e).unwrap();
            assert!(!p.is_crossfading(), "crossfade must have completed");
            assert_eq!(p.current_clip, 1, "must have switched to clip B");
            // to_timer after wrap: 0.15 + 0.18 = 0.33 → 0.33 - 0.20 = 0.13
            let expected_timer = 0.13_f32;
            assert!(
                (p.timer - expected_timer).abs() < 1e-4,
                "timer must carry to_timer remainder ({expected_timer:.4}), got {:.4}",
                p.timer
            );
        }

        // Tick 3: dt = 0.1 s → timer = 0.13 + 0.10 = 0.23 ≥ 0.20 → one frame advance
        // This tick should advance ONE frame (0.23 wraps once), leaving timer = 0.03
        let frame_before = world.get::<AnimationPlayer>(e).unwrap().current_frame;
        sys.run(&mut world, 0.10);
        {
            let p = world.get::<AnimationPlayer>(e).unwrap();
            let expected_frame = (frame_before + 1) % 4;
            assert_eq!(
                p.current_frame, expected_frame,
                "frame should advance exactly once after one full frame_dur"
            );
        }
    }

    /// Regression: with the old code (timer = 0.0 on completion), the first
    /// post-blend tick would advance the frame if dt ≥ frame_dur.  Verify the fixed
    /// code does NOT advance when dt < frame_dur and to_timer is non-zero.
    #[test]
    fn old_timer_zero_bug_is_fixed() {
        // fps = 5, frame_dur = 200 ms
        let fps = 5.0_f32;
        let mut world = World::new();
        let e = world.spawn();
        world.add_component(
            e,
            AnimationPlayer::new(vec![make_clip(4, fps, true), make_clip(4, fps, true)]),
        );

        let mut sys = AnimationSystem::new();
        world
            .get_mut::<AnimationPlayer>(e)
            .unwrap()
            .play_with_crossfade(1, 0.05);

        // Single tick larger than duration so crossfade completes immediately.
        // dt = 0.10 s > duration 0.05 → completes; to_timer = 0.10 s → wraps once,
        // to_timer remainder = 0.10 - 0.20 = negative... use smaller dt.
        // dt = 0.06: elapsed = 0.06 ≥ 0.05 → completes; to_timer = 0.06 < 0.20, no frame wrap.
        // With the old bug timer = 0.0 + 0.06 = 0.06 (ok, but wrong origin).
        // The important check: timer = to_timer = 0.06, not 0.0 and not 0.12.
        sys.run(&mut world, 0.06);
        let p = world.get::<AnimationPlayer>(e).unwrap();
        assert!(!p.is_crossfading(), "must have completed");
        assert!(
            (p.timer - 0.06).abs() < 1e-5,
            "timer must equal to_timer=0.06, got {:.5}",
            p.timer
        );
    }

    // ── Bug #1 + #2 combined: interrupt then complete ────────────────────────────

    /// A→B interrupted to C; C then completes — verify no revert to A and frame
    /// timing is consistent throughout.
    #[test]
    fn interrupt_then_complete_no_revert_and_consistent_timing() {
        let fps = 5.0_f32; // frame_dur = 200 ms
        let mut world = World::new();
        let e = world.spawn();
        world.add_component(
            e,
            AnimationPlayer::new(vec![
                make_clip(4, fps, true), // A = 0
                make_clip(4, fps, true), // B = 1
                make_clip(4, fps, true), // C = 2
            ]),
        );

        let mut sys = AnimationSystem::new();

        // Start A→B crossfade (duration 0.3 s)
        world
            .get_mut::<AnimationPlayer>(e)
            .unwrap()
            .play_with_crossfade(1, 0.3);

        // Advance to ~70% of A→B (elapsed = 0.21 s)
        sys.run(&mut world, 0.21);
        {
            let p = world.get::<AnimationPlayer>(e).unwrap();
            assert!(p.is_crossfading(), "A→B should still be in progress");
            assert_eq!(p.current_clip, 0, "FROM should still be A");
        }

        // Interrupt: switch to C (duration 0.2 s) — B must become the new FROM
        world
            .get_mut::<AnimationPlayer>(e)
            .unwrap()
            .play_with_crossfade(2, 0.2);
        {
            let p = world.get::<AnimationPlayer>(e).unwrap();
            assert_eq!(
                p.current_clip, 1,
                "B must be promoted to FROM (no revert to A)"
            );
            let cf = p.crossfade.as_ref().expect("B→C crossfade must exist");
            assert_eq!(cf.to_clip, 2);
        }

        // Run until B→C completes (>0.2 s remaining)
        for _ in 0..5 {
            sys.run(&mut world, 0.05);
        }
        {
            let p = world.get::<AnimationPlayer>(e).unwrap();
            assert!(!p.is_crossfading(), "B→C should have completed");
            assert_eq!(
                p.current_clip, 2,
                "must have settled on clip C (not A, not B)"
            );
            // Timer must be in range [0, frame_dur)
            assert!(
                p.timer >= 0.0 && p.timer < 0.2,
                "timer must be in [0, frame_dur) after completion, got {}",
                p.timer
            );
        }
    }

    // ── Scratch buffer reuse ─────────────────────────────────────────────────────

    /// The scratch buffer must not leak entity references across frames.
    ///
    /// Run the system twice: first with entity `a` alive, then despawn `a` and
    /// spawn `b`.  The second run must process exactly `b` and not touch `a`.
    /// If the scratch buffer leaks (e.g. old entities are still present after
    /// `clear()`), the second run would attempt to update `a` which no longer
    /// has an `AnimationPlayer` — the `world.get_mut` would return `None` and the
    /// entity would silently be skipped rather than panicking, so we instead
    /// verify by checking that `b`'s player was advanced while `a` was not.
    #[test]
    fn scratch_does_not_leak_entities_across_frames() {
        let mut world = World::new();
        let mut sys = AnimationSystem::new();

        let fps = 10.0_f32; // frame_dur = 100 ms
        let clip = make_clip(4, fps, true);

        // First frame: only entity `a`.
        let a = world.spawn();
        world.add_component(a, AnimationPlayer::new(vec![clip.clone()]));
        sys.run(&mut world, 0.0); // no-op tick to populate scratch with `a`

        // Despawn `a` and spawn `b` — the world no longer contains `a`'s component.
        // (Despawn by removing the component so queries don't find it.)
        world.remove_component::<AnimationPlayer>(a);

        let b = world.spawn();
        world.add_component(b, AnimationPlayer::new(vec![clip.clone()]));

        // Advance enough to flip a frame on `b` (> 100 ms).
        sys.run(&mut world, 0.15);

        // `b` must have been processed — its timer advanced.
        let b_player = world.get::<AnimationPlayer>(b).unwrap();
        assert!(
            b_player.timer > 0.0 || b_player.current_frame > 0,
            "b's player must have been advanced by the second run"
        );

        // `a`'s component was removed — the world should have no stale data for it.
        assert!(
            world.get::<AnimationPlayer>(a).is_none(),
            "entity a must no longer have an AnimationPlayer"
        );
    }

    // ── Animation events ─────────────────────────────────────────────────────────

    use crate::animation::events::AnimationEvents;

    /// Spawns a looping 4-frame, 10-fps (100 ms/frame) player with the given event defs and a
    /// registered `Events<AnimationEvent>` bus.
    fn world_with_events(defs: AnimationEvents) -> (World, crate::ecs::Entity) {
        let mut world = World::new();
        world.insert_resource(Events::<AnimationEvent>::default());
        let e = world.spawn();
        world.add_component(e, AnimationPlayer::new(vec![make_clip(4, 10.0, true)]));
        world.add_component(e, defs);
        (world, e)
    }

    fn drain_events(world: &World) -> Vec<AnimationEvent> {
        world
            .resource::<Events<AnimationEvent>>()
            .unwrap()
            .read()
            .to_vec()
    }

    #[test]
    fn event_fires_when_playhead_enters_event_frame() {
        // Event on frame 2 of clip 0.
        let (mut world, e) = world_with_events(AnimationEvents::new().on(0, 2, "step"));
        let mut sys = AnimationSystem::new();

        // 250 ms advances 0→1→2 (frame 2 entered) in a single tick — also covers multi-frame jumps.
        sys.run(&mut world, 0.25);

        let events = drain_events(&world);
        assert_eq!(events.len(), 1, "exactly one event for the single match");
        assert_eq!(events[0].tag, "step");
        assert_eq!(events[0].frame, 2);
        assert_eq!(events[0].clip, 0);
        assert_eq!(events[0].entity, e);
    }

    /// Frames the **incoming** clip enters during a crossfade emit their events. Only the
    /// outgoing clip used to emit, so a "hit" on frame 1 of a short attack faded in over longer
    /// than one frame was lost entirely — the clip was already past frame 1 when it became
    /// current. Each frame fires once: not again when the fade completes.
    #[test]
    fn incoming_clip_emits_events_during_crossfade() {
        let (mut world, e) = world_with_events(AnimationEvents::new().on(1, 1, "hit"));
        world
            .get_mut::<AnimationPlayer>(e)
            .unwrap()
            .clips
            .push(make_clip(3, 10.0, false));
        world
            .get_mut::<AnimationPlayer>(e)
            .unwrap()
            .play_with_crossfade(1, 0.3);
        let mut sys = AnimationSystem::new();
        let mut hits = 0;
        for _ in 0..10 {
            sys.run(&mut world, 0.05);
            hits += drain_events(&world)
                .iter()
                .filter(|ev| ev.clip == 1 && ev.frame == 1 && ev.tag == "hit")
                .count();
            world
                .resource_mut::<Events<AnimationEvent>>()
                .unwrap()
                .flush();
        }
        assert!(!world.get::<AnimationPlayer>(e).unwrap().is_crossfading());
        assert_eq!(
            hits, 1,
            "the incoming clip's frame-1 event fires exactly once"
        );
    }

    /// Collects every event over `ticks` ticks of `dt`, flushing the bus between ticks.
    fn run_collect(
        world: &mut World,
        sys: &mut AnimationSystem,
        ticks: usize,
        dt: f32,
    ) -> Vec<AnimationEvent> {
        let mut all = Vec::new();
        for _ in 0..ticks {
            sys.run(world, dt);
            all.extend(drain_events(world));
            world
                .resource_mut::<Events<AnimationEvent>>()
                .unwrap()
                .flush();
        }
        all
    }

    /// Crossfading out of an EMPTY clip: the outgoing advance hit `continue`, which skipped
    /// event dispatch for the whole entity, so the incoming clip's frame-1 event was recorded
    /// and then dropped — and later ticks never re-enter frame 1.
    #[test]
    fn incoming_events_fire_when_outgoing_clip_is_empty() {
        let (mut world, e) = world_with_events(AnimationEvents::new().on(1, 1, "hit"));
        {
            let p = world.get_mut::<AnimationPlayer>(e).unwrap();
            p.clips[0] = make_clip(0, 10.0, true);
            p.clips.push(make_clip(3, 10.0, false));
            p.play_with_crossfade(1, 0.3);
        }
        let mut sys = AnimationSystem::new();
        let hits = run_collect(&mut world, &mut sys, 10, 0.05)
            .iter()
            .filter(|ev| ev.clip == 1 && ev.frame == 1)
            .count();
        assert_eq!(hits, 1, "the incoming frame-1 event must fire once");
    }

    /// On the tick a fade completes, the outgoing clip did not advance at all, so a frame it
    /// enters inside the fade's remaining time never emitted. Fade elapsed 0.15 of 0.2,
    /// outgoing timer 0.06 at 10 fps, tick 0.1: the outgoing clip reaches its next frame at
    /// +0.04 — inside the fade's remaining 0.05 — and that frame's event must fire. (A timer of
    /// exactly 0.05 lands on the fade's end, where f32 rounding decides either way.)
    #[test]
    fn outgoing_events_fire_on_the_fade_completion_tick() {
        let (mut world, e) = world_with_events(AnimationEvents::new().on(0, 1, "out"));
        {
            let p = world.get_mut::<AnimationPlayer>(e).unwrap();
            p.clips.push(make_clip(4, 10.0, true));
            p.play_with_crossfade(1, 0.2);
            p.timer = 0.06;
            p.crossfade.as_mut().unwrap().elapsed = 0.15;
        }
        let mut sys = AnimationSystem::new();
        let evs = run_collect(&mut world, &mut sys, 1, 0.1);
        assert!(!world.get::<AnimationPlayer>(e).unwrap().is_crossfading());
        assert_eq!(
            evs.iter()
                .filter(|ev| ev.clip == 0 && ev.frame == 1)
                .count(),
            1,
            "the outgoing frame entered inside the fade must emit"
        );
    }

    /// A short one-shot finishing during its fade into a longer one-shot set `finished`, and
    /// promotion kept the flag: the incoming clip reported finished the moment it became current.
    #[test]
    fn incoming_clip_does_not_inherit_outgoing_finished() {
        let mut world = World::new();
        let e = world.spawn();
        let mut p =
            AnimationPlayer::new(vec![make_clip(2, 10.0, false), make_clip(8, 10.0, false)]);
        p.play_with_crossfade(1, 0.3);
        world.add_component(e, p);
        let mut sys = AnimationSystem::new();
        for _ in 0..4 {
            sys.run(&mut world, 0.1);
        }
        let p = world.get::<AnimationPlayer>(e).unwrap();
        assert!(!p.is_crossfading());
        assert_eq!(p.current_clip, 1);
        assert!(
            !p.is_clip_finished(1),
            "an 8-frame clip at frame {} is not finished",
            p.current_frame
        );
    }

    #[test]
    fn non_matching_frame_emits_nothing() {
        // Event only on frame 3, but we advance only to frame 1.
        let (mut world, _e) = world_with_events(AnimationEvents::new().on(0, 3, "x"));
        let mut sys = AnimationSystem::new();
        sys.run(&mut world, 0.15); // 150 ms → frame 1 only
        assert!(
            drain_events(&world).is_empty(),
            "no event should fire for a frame with no def"
        );
    }

    #[test]
    fn initial_frame_does_not_fire_but_loop_wrap_does() {
        // Event on frame 0: must not fire at spawn (frame 0 is never "entered"), only on wrap-around.
        let (mut world, _e) = world_with_events(AnimationEvents::new().on(0, 0, "loop"));
        let mut sys = AnimationSystem::new();

        // 50 ms < frame_dur → no transition; the starting frame 0 must not fire.
        sys.run(&mut world, 0.05);
        assert!(
            drain_events(&world).is_empty(),
            "the initial frame must not emit (it is never transitioned onto)"
        );
        world
            .resource_mut::<Events<AnimationEvent>>()
            .unwrap()
            .flush();

        // Advance a further 400 ms (450 ms total): 0→1→2→3→0 (four transitions) — the wrap
        // re-enters frame 0. (350 ms would stop at frame 3, one transition short of the wrap.)
        sys.run(&mut world, 0.40);
        let events = drain_events(&world);
        assert_eq!(events.len(), 1, "the wrap back to frame 0 fires once");
        assert_eq!(events[0].frame, 0);
        assert_eq!(events[0].tag, "loop");
    }

    #[test]
    fn unregistered_bus_drops_events_and_warns_once_without_panic() {
        // Player with event defs but NO Events<AnimationEvent> resource registered.
        let mut world = World::new();
        let e = world.spawn();
        world.add_component(e, AnimationPlayer::new(vec![make_clip(4, 10.0, true)]));
        world.add_component(e, AnimationEvents::new().on(0, 1, "step"));
        let mut sys = AnimationSystem::new();

        sys.run(&mut world, 0.15); // would emit for frame 1 — must not panic, just drop.
        assert!(
            sys.warned_no_event_bus,
            "missing bus should set the one-time warning flag"
        );
    }

    #[test]
    fn entity_without_events_component_emits_nothing() {
        // A plain animated entity (no AnimationEvents) must produce no events even with a bus present.
        let mut world = World::new();
        world.insert_resource(Events::<AnimationEvent>::default());
        let e = world.spawn();
        world.add_component(e, AnimationPlayer::new(vec![make_clip(4, 10.0, true)]));
        let mut sys = AnimationSystem::new();
        sys.run(&mut world, 0.25);
        assert!(
            drain_events(&world).is_empty(),
            "no AnimationEvents component → no events"
        );
        let _ = e;
    }
}
