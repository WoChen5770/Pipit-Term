use std::time::{Duration, Instant};

use gpui_kit::base::motion::{Easing, Presence, PresencePhase, PresenceSample, Transition};
use gpui_kit::*;

pub(crate) const MOTION_MICRO_MS: u64 = 110;
pub(crate) const MOTION_OVERLAY_IN_MS: u64 = 220;
pub(crate) const MOTION_OVERLAY_OUT_MS: u64 = 120;
pub(crate) const MOTION_PANEL_MS: u64 = 220;
pub(crate) const MOTION_SURFACE_MS: u64 = 220;
const CARD_STAGGER_MS: u64 = 10;
const STAGGER_LIMIT: usize = 8;
const AURORA_EASING: Easing = Easing::CubicBezier {
    x1: 0.2,
    y1: 0.7,
    x2: 0.2,
    y2: 1.0,
};

pub(crate) const MOTION_SURFACE_OFFSET_PX: f32 = 6.0;
pub(crate) const MOTION_OVERLAY_OFFSET_PX: f32 = 10.0;

#[derive(Clone, Copy)]
pub(crate) enum PresenceKind {
    Overlay,
    Menu,
    Panel,
}

pub(crate) fn reduced_motion(app_preference: bool, cx: &App) -> bool {
    cx.reduce_motion() || app_preference
}

fn duration(ms: u64, reduced: bool) -> Duration {
    if reduced {
        Duration::ZERO
    } else {
        Duration::from_millis(ms)
    }
}

fn ease_out(progress: f32) -> f32 {
    1.0 - (1.0 - progress).powi(3)
}

fn transition(kind: PresenceKind, present: bool, reduced: bool) -> Transition {
    match (kind, present) {
        (PresenceKind::Overlay, true) => {
            Transition::new(duration(MOTION_OVERLAY_IN_MS, reduced)).easing(AURORA_EASING)
        }
        (PresenceKind::Overlay, false) => Transition::new(duration(MOTION_OVERLAY_OUT_MS, reduced))
            .ease(|progress| progress.powi(3)),
        (PresenceKind::Menu, _) => {
            Transition::new(duration(MOTION_MICRO_MS, reduced)).ease(ease_out)
        }
        (PresenceKind::Panel, _) => {
            Transition::new(duration(MOTION_PANEL_MS, reduced)).easing(AURORA_EASING)
        }
    }
}

pub(crate) fn presence(
    id: impl Into<ElementId>,
    present: bool,
    kind: PresenceKind,
    reduced: bool,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    Presence::new(id.into(), present)
        .transition(transition(kind, present, reduced))
        .sample(window, cx)
}

pub(crate) fn exiting_shield() -> Div {
    div().absolute().inset_0().occlude()
}

/// Hold the session viewport at its last settled size during chrome animation.
pub(crate) fn settle_panel_width(width: &mut Pixels, target: Pixels, phase: PresencePhase) {
    match phase {
        PresencePhase::Present => *width = target,
        PresencePhase::Absent => *width = px(0.0),
        PresencePhase::Entering | PresencePhase::Exiting => {}
    }
}

#[derive(Clone, Copy)]
struct SurfaceState<K> {
    current: K,
    previous: Option<K>,
    started: Instant,
}

pub(crate) struct SurfaceSample<K> {
    pub(crate) previous: Option<K>,
    pub(crate) opacity: f32,
    elapsed: Option<Duration>,
}

impl<K> SurfaceSample<K> {
    pub(crate) fn card_opacity(&self, index: usize) -> f32 {
        if index >= STAGGER_LIMIT {
            return 1.0;
        }
        self.elapsed.map_or(1.0, |elapsed| {
            surface_progress(elapsed.saturating_sub(stagger_delay(index, false)), false)
        })
    }
}

fn stagger_delay(index: usize, reduced: bool) -> Duration {
    duration(
        CARD_STAGGER_MS * index.min(STAGGER_LIMIT - 1) as u64,
        reduced,
    )
}

fn surface_progress(elapsed: Duration, reduced: bool) -> f32 {
    let duration = duration(MOTION_SURFACE_MS, reduced);
    if duration.is_zero() {
        return 1.0;
    }
    AURORA_EASING.sample((elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0))
}

/// A keyed cross-fade that can keep scheduling frames for a bounded card stagger.
pub(crate) fn surface<K: Copy + Eq + 'static>(
    id: impl Into<ElementId>,
    current: K,
    card_count: usize,
    reduced: bool,
    window: &mut Window,
    cx: &mut App,
) -> SurfaceSample<K> {
    let now = cx.background_executor().now();
    let state = window.use_keyed_state(id, cx, |_, _| SurfaceState {
        current,
        previous: None,
        started: now,
    });
    let mut snapshot = *state.read(cx);
    if snapshot.current != current {
        snapshot = SurfaceState {
            current,
            previous: Some(snapshot.current),
            started: now,
        };
        state.update(cx, |state, _| *state = snapshot);
    }
    if snapshot.previous.is_some() {
        let elapsed = now.saturating_duration_since(snapshot.started);
        let fade = duration(MOTION_SURFACE_MS, reduced);
        let deadline = fade + stagger_delay(card_count.saturating_sub(1), reduced);
        if elapsed < deadline {
            window.request_animation_frame();
            return SurfaceSample {
                previous: snapshot.previous.filter(|_| elapsed < fade),
                opacity: surface_progress(elapsed, reduced),
                elapsed: Some(elapsed),
            };
        }
        state.update(cx, |state, _| state.previous = None);
    }
    SurfaceSample {
        previous: None,
        opacity: 1.0,
        elapsed: None,
    }
}

/// Lightweight keyed Aurora enter animation (`0.0 -> 1.0`) whenever `current` changes.
///
/// Matches the SSH session / drawer Aurora curve (`220ms`, `CubicBezier(0.2, 0.7, 0.2, 1.0)`)
/// and collapses immediately to `1.0` when reduced motion is enabled.
pub(crate) fn enter_progress<K: Copy + Eq + 'static>(
    id: impl Into<ElementId>,
    current: K,
    reduced: bool,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    surface(id, current, 0, reduced, window, cx).opacity
}

/// Vertical glide offset paired with `enter_progress` for unified view/pane transitions.
#[inline]
pub(crate) fn surface_offset(progress: f32) -> Pixels {
    px(MOTION_SURFACE_OFFSET_PX * (1.0 - progress.clamp(0.0, 1.0)))
}

/// Vertical glide offset paired with `PresenceKind::Overlay` for unified modal/dialog transitions.
#[inline]
pub(crate) fn overlay_offset(progress: f32) -> Pixels {
    px(MOTION_OVERLAY_OFFSET_PX * (1.0 - progress.clamp(0.0, 1.0)))
}

/// Smoothly interpolate a scalar layout value (e.g. sidebar width) using the Aurora curve.
#[derive(Clone, Copy)]
struct ScalarState {
    from: f32,
    to: f32,
    current: f32,
    started: Instant,
}

pub(crate) fn animate_f32(
    id: impl Into<ElementId>,
    target: f32,
    reduced: bool,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let now = cx.background_executor().now();
    let state = window.use_keyed_state(id, cx, |_, _| ScalarState {
        from: target,
        to: target,
        current: target,
        started: now,
    });
    let mut snapshot = *state.read(cx);
    if (snapshot.to - target).abs() > 0.25 {
        if reduced {
            snapshot = ScalarState {
                from: target,
                to: target,
                current: target,
                started: now,
            };
        } else {
            snapshot = ScalarState {
                from: snapshot.current,
                to: target,
                current: snapshot.current,
                started: now,
            };
        }
        state.update(cx, |s, _| *s = snapshot);
    }
    if (snapshot.current - snapshot.to).abs() <= 0.25 {
        return snapshot.to;
    }
    let elapsed = now.saturating_duration_since(snapshot.started);
    let t = surface_progress(elapsed, reduced);
    let value = snapshot.from + (snapshot.to - snapshot.from) * t;
    let settled = t >= 1.0;
    let next_val = if settled { snapshot.to } else { value };
    state.update(cx, |s, _| s.current = next_val);
    if !settled {
        window.request_animation_frame();
    }
    next_val
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn stagger_is_bounded_to_eight_slots() {
        assert_eq!(stagger_delay(0, false), Duration::ZERO);
        assert_eq!(stagger_delay(1, false), Duration::from_millis(10));
        assert_eq!(stagger_delay(7, false), Duration::from_millis(70));
        assert_eq!(stagger_delay(usize::MAX, false), stagger_delay(7, false));
        assert!(
            duration(MOTION_SURFACE_MS, false) + stagger_delay(7, false)
                <= Duration::from_millis(290)
        );
    }

    #[::core::prelude::v1::test]
    fn reduced_motion_collapses_duration_stagger_and_progress() {
        for ms in [
            MOTION_MICRO_MS,
            MOTION_OVERLAY_IN_MS,
            MOTION_OVERLAY_OUT_MS,
            MOTION_PANEL_MS,
            MOTION_SURFACE_MS,
        ] {
            assert_eq!(duration(ms, true), Duration::ZERO);
        }
        assert_eq!(stagger_delay(7, true), Duration::ZERO);
        assert_eq!(surface_progress(Duration::ZERO, true), 1.0);
        assert_eq!(surface_offset(1.0), px(0.0));
        assert_eq!(surface_offset(0.0), px(MOTION_SURFACE_OFFSET_PX));
        assert_eq!(overlay_offset(1.0), px(0.0));
        assert_eq!(overlay_offset(0.0), px(MOTION_OVERLAY_OFFSET_PX));
    }

    #[::core::prelude::v1::test]
    fn terminal_viewport_width_changes_only_when_panel_settles() {
        let target = px(280.0);
        let mut reserved = px(0.0);
        settle_panel_width(&mut reserved, target, PresencePhase::Entering);
        assert_eq!(reserved, px(0.0));
        settle_panel_width(&mut reserved, target, PresencePhase::Present);
        assert_eq!(reserved, target);
        settle_panel_width(&mut reserved, target, PresencePhase::Exiting);
        assert_eq!(reserved, target);
        settle_panel_width(&mut reserved, target, PresencePhase::Entering);
        assert_eq!(reserved, target);
        settle_panel_width(&mut reserved, target, PresencePhase::Absent);
        assert_eq!(reserved, px(0.0));
    }
}
