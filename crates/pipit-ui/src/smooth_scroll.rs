//! Smooth mouse-wheel scrolling paired with `gpui-kit`'s `ScrollBounce` and overlay `Scrollbar`.
//!
//! GPUI applies discrete mouse-wheel events (`ScrollDelta::Lines`) in a single frame with no
//! interpolation, and on macOS a slow notched wheel click can emit fractional line deltas as small
//! as `0.1` lines. Wrapping vertical scroll containers in `SmoothScrollArea` / `SmoothScrollExt`:
//! - smoothly glides discrete mouse-wheel impulses across display frames using an exponential
//!   ease-out curve (respecting both system and in-app Reduce Motion preferences);
//! - passes precise trackpad / Magic Mouse streams (`ScrollDelta::Pixels`) straight through to
//!   `ScrollBounce` at full native frame rate with authentic boundary elasticity;
//! - isolates nested scrollable regions via `ScrollBounce`'s ownership protocol so scrolling an
//!   inner menu or code block never drags the outer page with it;
//! - cancels any active wheel glide immediately if the user drags the scrollbar thumb, switches to
//!   trackpad input, or scrolls programmatically;
//! - overlays a theme-projected vertical scrollbar without altering container layout width.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::{ScrollBounce, ScrollbarHandle};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// Exponential time constant for discrete mouse-wheel gliding (~95% settled in ~165ms).
const SMOOTH_WHEEL_TAU_SECS: f32 = 0.055;
/// Snap to the exact target offset once remaining travel drops below this logical pixel threshold.
const SETTLE_EPSILON_PX: f32 = 0.35;
/// Minimum immediate advance on the very first frame after a wheel impulse so input feels instant.
const FIRST_FRAME_DT_SECS: f32 = 1.0 / 60.0;
const MIN_DT_SECS: f32 = 1.0 / 240.0;
const MAX_DT_SECS: f32 = 1.0 / 20.0;
/// Threshold for detecting an external scroll offset change (thumb drag, programmatic scroll, etc.).
const EXTERNAL_SYNC_TOLERANCE_PX: f32 = 0.75;
/// Multiplier for macOS non-precise mouse wheel line deltas (`!hasPreciseScrollingDeltas`).
const MACOS_WHEEL_MULTIPLIER: f32 = 1.8;
/// Minimum per-notch distance on macOS when a slow discrete wheel click emits tiny fractional lines.
const MACOS_SLOW_NOTCH_MIN_PX: f32 = 28.0;
/// Only apply the macOS slow-notch floor to separated clicks, never to high-frequency streams.
const MACOS_SLOW_NOTCH_GAP: Duration = Duration::from_millis(25);

/// Global mirror of `AppSettings::reduce_motion` so every scroll container honors both OS and
/// in-app reduced-motion preferences without threading settings through every call site.
#[derive(Default, Clone, Copy)]
struct SmoothScrollMotionPref {
    reduce_motion: bool,
}

impl Global for SmoothScrollMotionPref {}

/// Synchronize the in-app reduced-motion preference with smooth scroll containers.
pub(crate) fn set_reduced_motion(reduce_motion: bool, cx: &mut App) {
    if cx
        .try_global::<SmoothScrollMotionPref>()
        .is_some_and(|pref| pref.reduce_motion == reduce_motion)
    {
        return;
    }
    cx.set_global(SmoothScrollMotionPref { reduce_motion });
}

fn is_reduced_motion(cx: &App) -> bool {
    cx.reduce_motion()
        || cx
            .try_global::<SmoothScrollMotionPref>()
            .is_some_and(|pref| pref.reduce_motion)
}

/// Convert a discrete `ScrollDelta::Lines` vertical delta into logical pixels.
pub(crate) fn wheel_impulse_px(
    lines_y: f32,
    line_height_px: f32,
    gap_since_last: Option<Duration>,
    is_macos: bool,
) -> f32 {
    if !lines_y.is_finite() || lines_y.abs() < 1e-4 {
        return 0.0;
    }
    let line_px = line_height_px.clamp(18.0, 32.0);
    if is_macos {
        let sign = lines_y.signum();
        let mag = lines_y.abs();
        let scaled = mag * line_px * MACOS_WHEEL_MULTIPLIER;
        let discrete_gap = gap_since_last.is_none_or(|gap| gap >= MACOS_SLOW_NOTCH_GAP);
        let px_mag = if discrete_gap && mag < 1.0 {
            scaled.max(MACOS_SLOW_NOTCH_MIN_PX)
        } else {
            scaled
        };
        sign * px_mag
    } else {
        lines_y * line_px
    }
}

fn max_scroll_extent(handle: &dyn ScrollbarHandle) -> f32 {
    f32::from((handle.content_size().height - handle.viewport_bounds().size.height).max(px(0.0)))
}

#[derive(Clone)]
struct CapturedWheel {
    event: ScrollEvent,
    line_height_px: f32,
    offset_before: Point<Pixels>,
}

#[derive(Default)]
struct SmoothScrollState {
    target_y: Option<f32>,
    last_applied_y: f32,
    last_step_at: Option<Instant>,
    fresh_impulse: bool,
    last_wheel_at: Option<Instant>,
    pending_event: Option<CapturedWheel>,
}

impl SmoothScrollState {
    fn cancel(&mut self) {
        self.target_y = None;
        self.last_step_at = None;
        self.fresh_impulse = false;
    }

    fn queue_wheel_impulse(
        &mut self,
        current_y: f32,
        impulse_px: f32,
        max_y: f32,
        now: Instant,
    ) -> f32 {
        let base = match self.target_y {
            Some(prev_target) => {
                let remaining = prev_target - current_y;
                if remaining.abs() > SETTLE_EPSILON_PX && remaining.signum() == impulse_px.signum()
                {
                    prev_target
                } else {
                    current_y
                }
            }
            None => current_y,
        };
        let target = (base + impulse_px).clamp(-max_y, 0.0);
        self.target_y = Some(target);
        self.last_applied_y = current_y;
        self.last_step_at = Some(now);
        self.fresh_impulse = true;
        target
    }

    /// Advance the active wheel glide to `now`.
    /// Returns `(Some(next_y), keep_animating)` when the offset should be updated.
    fn step(
        &mut self,
        current_y: f32,
        max_y: f32,
        now: Instant,
        reduced_motion: bool,
    ) -> (Option<f32>, bool) {
        let Some(raw_target) = self.target_y else {
            return (None, false);
        };

        // External scroll (thumb drag, trackpad, programmatic scroll_to) overrides any active glide.
        if (current_y - self.last_applied_y).abs() > EXTERNAL_SYNC_TOLERANCE_PX {
            self.cancel();
            return (None, false);
        }

        let target = raw_target.clamp(-max_y, 0.0);
        self.target_y = Some(target);

        let remaining = target - current_y;
        if reduced_motion || remaining.abs() <= SETTLE_EPSILON_PX {
            self.cancel();
            self.last_applied_y = target;
            return ((remaining.abs() > 1e-4).then_some(target), false);
        }

        let raw_dt = self
            .last_step_at
            .replace(now)
            .map_or(FIRST_FRAME_DT_SECS, |prev| {
                now.saturating_duration_since(prev).as_secs_f32()
            });
        let dt = if self.fresh_impulse {
            self.fresh_impulse = false;
            raw_dt.clamp(FIRST_FRAME_DT_SECS, MAX_DT_SECS)
        } else {
            raw_dt.clamp(MIN_DT_SECS, MAX_DT_SECS)
        };

        let alpha = 1.0 - (-dt / SMOOTH_WHEEL_TAU_SECS).exp();
        let next_y = current_y + remaining * alpha;
        if (target - next_y).abs() <= SETTLE_EPSILON_PX {
            self.cancel();
            self.last_applied_y = target;
            (Some(target), false)
        } else {
            self.last_applied_y = next_y;
            (Some(next_y), true)
        }
    }
}

/// Callback invoked after a smooth scroll container claims and processes a vertical scroll event.
/// Receives the original `ScrollEvent` and the effective vertical pixel delta (`Pixels`).
pub(crate) type SmoothScrollCallback = Rc<dyn Fn(&ScrollEvent, Pixels, &mut Window, &mut App)>;

struct SmoothScrollDriver<H: ScrollbarHandle + Clone + 'static> {
    handle: H,
    state: Rc<RefCell<SmoothScrollState>>,
    child: AnyElement,
}

impl<H: ScrollbarHandle + Clone + 'static> Element for SmoothScrollDriver<H> {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let now = cx.background_executor().now();
        let current = self.handle.offset();
        let max_y = max_scroll_extent(&self.handle);
        let reduced = is_reduced_motion(cx);
        let (next_y, keep_going) = {
            let mut state = self.state.borrow_mut();
            state.step(f32::from(current.y), max_y, now, reduced)
        };
        if let Some(y) = next_y {
            self.handle.set_offset(point(current.x, px(y)));
        }
        if keep_going {
            window.request_animation_frame();
        }
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        self.child.prepaint(window, cx);
        hitbox
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // Capture pre-hook registered BEFORE `ScrollBounce` paints so we record the exact
        // pre-event offset and cancel any leftover wheel glide when trackpad input arrives.
        let hitbox_id = hitbox.id;
        let state = self.state.clone();
        let handle = self.handle.clone();
        let line_height_px = f32::from(window.line_height());
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, _cx| {
            if phase != DispatchPhase::Capture || !hitbox_id.should_handle_scroll(window) {
                return;
            }
            let mut state = state.borrow_mut();
            if matches!(event.delta, ScrollDelta::Pixels(_)) {
                state.cancel();
            }
            state.pending_event = Some(CapturedWheel {
                event: event.clone(),
                line_height_px,
                offset_before: handle.offset(),
            });
        });

        self.child.paint(window, cx);
    }
}

/// Build the layout-transparent `SmoothScrollDriver` + `ScrollBounce` stack for any tracked
/// scrollable child (`div().track_scroll(...)` or `uniform_list(...).track_scroll(...)`).
#[derive(IntoElement)]
pub(crate) struct SmoothScrollStack<H: ScrollbarHandle + Clone + 'static> {
    key: ElementId,
    handle: H,
    child: AnyElement,
    on_scroll: Option<SmoothScrollCallback>,
}

impl<H: ScrollbarHandle + Clone + 'static> SmoothScrollStack<H> {
    pub(crate) fn new(key: impl Into<ElementId>, handle: &H, child: impl IntoElement) -> Self {
        Self {
            key: key.into(),
            handle: handle.clone(),
            child: child.into_any_element(),
            on_scroll: None,
        }
    }
}

impl<H: ScrollbarHandle + Clone + 'static> RenderOnce for SmoothScrollStack<H> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window
            .use_keyed_state((self.key.clone(), "smooth-scroll-state"), cx, |_, _| {
                Rc::new(RefCell::new(SmoothScrollState::default()))
            })
            .read(cx)
            .clone();

        let state_for_scroll = state.clone();
        let handle_for_scroll = self.handle.clone();
        let user_on_scroll = self.on_scroll;
        let view = window.current_view();
        let bounce = ScrollBounce::new((self.key, "bounce"), &self.handle, self.child).on_scroll(
            move |window, cx| {
                let captured = state_for_scroll.borrow_mut().pending_event.take();
                let Some(captured) = captured else {
                    return;
                };
                let effective_delta_y = match captured.event.delta {
                    ScrollDelta::Lines(lines) => {
                        let now = cx.background_executor().now();
                        let max_y = max_scroll_extent(&handle_for_scroll);
                        let (target_y, animate) = {
                            let mut st = state_for_scroll.borrow_mut();
                            let gap = st
                                .last_wheel_at
                                .replace(now)
                                .map(|prev| now.saturating_duration_since(prev));
                            let impulse = wheel_impulse_px(
                                lines.y,
                                captured.line_height_px,
                                gap,
                                cfg!(target_os = "macos"),
                            );
                            if !is_reduced_motion(cx) && impulse.abs() > 0.0 && max_y > 0.0 {
                                let target = st.queue_wheel_impulse(
                                    f32::from(captured.offset_before.y),
                                    impulse,
                                    max_y,
                                    now,
                                );
                                (target, true)
                            } else {
                                st.cancel();
                                let snapped = (f32::from(captured.offset_before.y) + impulse)
                                    .clamp(-max_y, 0.0);
                                (snapped, false)
                            }
                        };
                        if animate {
                            // Undo ScrollBounce's single-frame teleport; SmoothScrollDriver::prepaint
                            // advances smoothly starting on the immediately scheduled frame.
                            handle_for_scroll.set_offset(captured.offset_before);
                            cx.notify(view);
                            px(target_y - f32::from(captured.offset_before.y))
                        } else {
                            if max_y > 0.0 {
                                handle_for_scroll
                                    .set_offset(point(captured.offset_before.x, px(target_y)));
                            }
                            px(0.0)
                        }
                    }
                    ScrollDelta::Pixels(_) => px(0.0),
                };
                if let Some(callback) = &user_on_scroll {
                    callback(&captured.event, effective_delta_y, window, cx);
                }
            },
        );

        SmoothScrollDriver {
            handle: self.handle,
            state,
            child: bounce.into_any_element(),
        }
    }
}

/// Wrap any already-tracked vertical scroll element (`div` or `uniform_list`) in a flex-filling
/// relative container with smooth mouse-wheel gliding, `ScrollBounce`, and an overlay scrollbar.
pub(crate) fn smooth_scroll_area<H: ScrollbarHandle + Clone + 'static>(
    key: impl Into<ElementId>,
    handle: &H,
    child: impl IntoElement,
) -> impl IntoElement {
    let key = key.into();
    v_flex()
        .id((key.clone(), "smooth-scroll-wrapper"))
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .child(SmoothScrollStack::new(key, handle, child))
        .vertical_scrollbar(handle)
}

/// Fluent wrapper upgrading a `Stateful<Div>` scroll container (`.id(...).overflow_y_scroll()`)
/// with smooth mouse-wheel gliding, macOS boundary bounce, nested scroll isolation, and an overlay
/// vertical scrollbar — while preserving the inner element's exact `ElementId` and layout.
#[derive(IntoElement)]
pub(crate) struct SmoothScrollView {
    key: ElementId,
    element: Stateful<Div>,
    handle: Option<ScrollHandle>,
    show_scrollbar: bool,
    on_scroll: Option<SmoothScrollCallback>,
}

impl SmoothScrollView {
    /// Hide the overlay vertical scrollbar (e.g. for narrow icon rails).
    pub(crate) fn without_scrollbar(mut self) -> Self {
        self.show_scrollbar = false;
        self
    }

    /// Observe vertical scrolls claimed by this container.
    pub(crate) fn on_smooth_scroll(
        mut self,
        handler: impl Fn(&ScrollEvent, Pixels, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_scroll = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for SmoothScrollView {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = match self.handle {
            Some(handle) => handle,
            None => window
                .use_keyed_state((self.key.clone(), "smooth-scroll-handle"), cx, |_, _| {
                    ScrollHandle::new()
                })
                .read(cx)
                .clone(),
        };

        let outer_style = extract_outer_layout_style(self.element.style());
        let fills_outer = outer_style.flex_grow.is_some() || outer_style.size.height.is_some();

        let inner = self
            .element
            .track_scroll(&handle)
            .restrict_scroll_to_axis()
            .when(fills_outer, |el| el.flex_1().min_h_0().w_full())
            .when(!fills_outer, |el| el.w_full().min_w_0())
            .test_support();

        let mut stack = SmoothScrollStack::new(self.key.clone(), &handle, inner);
        if let Some(callback) = self.on_scroll {
            stack.on_scroll = Some(callback);
        }

        let mut wrapper = v_flex().id((self.key.clone(), "smooth-scroll-wrapper"));
        *wrapper.style() = outer_style;
        wrapper = wrapper.child(stack);
        if self.show_scrollbar {
            wrapper = wrapper.vertical_scrollbar(&handle);
        }
        wrapper
    }
}

/// Move box-in-parent layout properties from the scroll `div` to the outer `.relative()` wrapper
/// so the overlay scrollbar spans the exact clipped viewport without collapsing auto-height `max_h`
/// menus or shifting flex children.
fn extract_outer_layout_style(style: &mut StyleRefinement) -> StyleRefinement {
    let fills_outer = style.flex_grow.is_some() || style.size.height.is_some();
    let mut outer = StyleRefinement {
        display: Some(Display::Flex),
        flex_direction: Some(FlexDirection::Column),
        position: Some(style.position.unwrap_or(Position::Relative)),
        inset: style.inset.clone(),
        size: style.size.clone(),
        min_size: style.min_size.clone(),
        max_size: style.max_size.clone(),
        margin: style.margin.clone(),
        flex_grow: style.flex_grow,
        flex_shrink: style.flex_shrink,
        flex_basis: style.flex_basis,
        align_self: style.align_self,
        ..Default::default()
    };

    // Keep outer wrapper clipped to its flex slot when flex-growing or fixed-height.
    if fills_outer {
        outer.overflow.y = Some(Overflow::Hidden);
        if outer.min_size.height.is_none() {
            outer.min_size.height = Some(px(0.0).into());
        }
        style.size = Default::default();
        style.min_size.height = None;
        style.max_size.height = None;
    } else {
        // Auto-height container (typically bounded by `max_h(...)`): leave `max_size.height`
        // on the inner scroll div too so Taffy computes its natural content height up to `max_h`
        // instead of collapsing to 0.
        style.size.width = None;
    }

    if outer.min_size.width.is_none() {
        outer.min_size.width = Some(px(0.0).into());
    }

    style.position = None;
    style.inset = Default::default();
    style.margin = Default::default();
    style.flex_grow = None;
    style.flex_shrink = None;
    style.flex_basis = None;
    style.align_self = None;

    outer
}

/// Ergonomic extension trait to upgrade any `Stateful<Div>` vertical scroll container in place.
pub(crate) trait SmoothScrollExt: Sized {
    /// Wrap a vertical scroll container using a keyed `ScrollHandle`.
    fn smooth_y_scroll(self, key: impl Into<ElementId>) -> SmoothScrollView;

    /// Wrap a vertical scroll container backed by a caller-owned `ScrollHandle`.
    fn smooth_y_scroll_with(
        self,
        key: impl Into<ElementId>,
        handle: &ScrollHandle,
    ) -> SmoothScrollView;
}

impl SmoothScrollExt for Stateful<Div> {
    fn smooth_y_scroll(self, key: impl Into<ElementId>) -> SmoothScrollView {
        SmoothScrollView {
            key: key.into(),
            element: self,
            handle: None,
            show_scrollbar: true,
            on_scroll: None,
        }
    }

    fn smooth_y_scroll_with(
        self,
        key: impl Into<ElementId>,
        handle: &ScrollHandle,
    ) -> SmoothScrollView {
        SmoothScrollView {
            key: key.into(),
            element: self,
            handle: Some(handle.clone()),
            show_scrollbar: true,
            on_scroll: None,
        }
    }
}

/// Layout-transparent wrapper that observes every `ScrollEvent` in the capture phase before any
/// child `ScrollBounce` stops propagation (used to keep Vault idle-activity timers alive).
pub(crate) struct CaptureScrollActivity {
    child: AnyElement,
    on_scroll: Rc<dyn Fn(&mut Window, &mut App)>,
}

impl CaptureScrollActivity {
    pub(crate) fn new(
        child: impl IntoElement,
        on_scroll: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            child: child.into_any_element(),
            on_scroll: Rc::new(on_scroll),
        }
    }
}

impl Element for CaptureScrollActivity {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let on_scroll = self.on_scroll.clone();
        window.on_mouse_event(move |_: &ScrollEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                on_scroll(window, cx);
            }
        });
        self.child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui_kit::component::v_flex;
    use gpui_kit::{
        Context, InteractiveElement, IntoElement, ParentElement, Render, ScrollDelta, ScrollEvent,
        ScrollHandle, StatefulInteractiveElement, Styled, TestAppContext, Window, div, point, px,
    };

    use super::{
        MACOS_SLOW_NOTCH_MIN_PX, MACOS_WHEEL_MULTIPLIER, SmoothScrollExt, SmoothScrollState,
        set_reduced_motion, wheel_impulse_px,
    };

    #[test]
    fn macos_slow_notch_wheel_impulse_is_boosted_while_fast_streams_scale_linearly() {
        let slow = wheel_impulse_px(-0.1, 22.0, Some(Duration::from_millis(90)), true);
        assert!(
            slow <= -MACOS_SLOW_NOTCH_MIN_PX,
            "slow macOS wheel notch should not crawl at 2px, got {slow}"
        );

        let standard = wheel_impulse_px(-1.0, 22.0, Some(Duration::from_millis(80)), true);
        assert!((standard - (-22.0 * MACOS_WHEEL_MULTIPLIER)).abs() < 0.01);

        let rapid = wheel_impulse_px(-0.2, 22.0, Some(Duration::from_millis(8)), true);
        assert!(
            (rapid - (-0.2 * 22.0 * MACOS_WHEEL_MULTIPLIER)).abs() < 0.01,
            "high-frequency streams should not get an artificial floor, got {rapid}"
        );

        let non_macos = wheel_impulse_px(-3.0, 24.0, Some(Duration::from_millis(100)), false);
        assert!((non_macos - (-72.0)).abs() < 0.01);
    }

    #[test]
    fn smooth_scroll_glides_across_frames_and_reverses_immediately() {
        let t0 = Instant::now();
        let mut state = SmoothScrollState::default();
        let target = state.queue_wheel_impulse(0.0, -120.0, 600.0, t0);
        assert_eq!(target, -120.0);

        // First frame moves partway immediately (no single-frame teleport and no 0px lag).
        let (first, keep_going) = state.step(0.0, 600.0, t0 + Duration::from_millis(4), false);
        let y1 = first.expect("first frame advances immediately");
        assert!(y1 < -15.0 && y1 > -60.0, "unexpected first step: {y1}");
        assert!(keep_going);

        // Reversing direction discards the old downward target instead of fighting it.
        let rev_target = state.queue_wheel_impulse(y1, 80.0, 600.0, t0 + Duration::from_millis(20));
        assert!(rev_target > y1 && rev_target <= 0.0);

        // Advance until settled.
        let mut y = y1;
        let mut now = t0 + Duration::from_millis(20);
        let mut steps = 0;
        loop {
            now += Duration::from_millis(16);
            let (next, more) = state.step(y, 600.0, now, false);
            if let Some(next_y) = next {
                y = next_y;
            }
            steps += 1;
            if !more || steps > 60 {
                break;
            }
        }
        assert!(
            (y - rev_target).abs() < 0.01,
            "expected settle at {rev_target}, got {y}"
        );
    }

    #[test]
    fn external_offset_change_cancels_active_wheel_glide() {
        let t0 = Instant::now();
        let mut state = SmoothScrollState::default();
        state.queue_wheel_impulse(0.0, -200.0, 1000.0, t0);
        // Simulate scrollbar thumb drag moving offset directly to -450.
        let (next, keep_going) = state.step(-450.0, 1000.0, t0 + Duration::from_millis(16), false);
        assert!(next.is_none());
        assert!(!keep_going);
    }

    struct SmoothScrollFixture {
        outer: ScrollHandle,
        inner: ScrollHandle,
    }

    impl Render for SmoothScrollFixture {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            v_flex().size_full().child(
                v_flex()
                    .id("fixture-outer-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .id("fixture-inner-scroll")
                            .flex_shrink_0()
                            .w_full()
                            .h(px(140.0))
                            .overflow_y_scroll()
                            .children((0..20).map(|i| {
                                div()
                                    .flex_shrink_0()
                                    .h(px(30.0))
                                    .child(format!("inner-{i}"))
                            }))
                            .smooth_y_scroll_with("fixture-inner-scroll", &self.inner),
                    )
                    .children((0..40).map(|i| {
                        div()
                            .flex_shrink_0()
                            .h(px(36.0))
                            .child(format!("outer-{i}"))
                    }))
                    .smooth_y_scroll_with("fixture-outer-scroll", &self.outer),
            )
        }
    }

    #[gpui_kit::test]
    fn wheel_glides_smoothly_pixels_apply_immediately_and_nested_scroll_is_isolated(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            set_reduced_motion(false, cx);
        });
        let (view, cx) = cx.add_window_view(|_, _| SmoothScrollFixture {
            outer: ScrollHandle::new(),
            inner: ScrollHandle::new(),
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
        let (outer_max, inner_max, outer_bounds) = view.read_with(cx, |v, _| {
            (
                v.outer.max_offset().y,
                v.inner.max_offset().y,
                v.outer.bounds(),
            )
        });
        assert!(
            outer_max > px(200.0),
            "outer fixture should overflow, bounds={outer_bounds:?}, max={outer_max:?}"
        );
        assert!(
            inner_max > px(200.0),
            "inner fixture should overflow, max={inner_max:?}"
        );

        // 1. Trackpad / Pixels scroll applies immediately on the outer area.
        cx.simulate_event(ScrollEvent {
            position: point(px(100.0), px(260.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-80.0))),
            ..Default::default()
        });
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
        let after_pixels = view.read_with(cx, |v, _| f32::from(v.outer.offset().y));
        assert!(
            (after_pixels - (-80.0)).abs() < 1.0,
            "pixel deltas must apply immediately, got {after_pixels}"
        );

        // 2. Discrete mouse wheel (Lines) glides smoothly over multiple frames instead of jumping
        // to its full target on frame 1.
        cx.simulate_event(ScrollEvent {
            position: point(px(100.0), px(260.0)),
            delta: ScrollDelta::Lines(point(0.0, -3.0)),
            ..Default::default()
        });
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
        let frame_1 = view.read_with(cx, |v, _| f32::from(v.outer.offset().y));
        assert!(
            frame_1 < after_pixels - 10.0,
            "wheel scroll should move immediately on first frame: {frame_1} vs {after_pixels}"
        );
        cx.executor().advance_clock(Duration::from_millis(60));
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
        let frame_2 = view.read_with(cx, |v, _| f32::from(v.outer.offset().y));
        assert!(
            frame_2 < frame_1 - 5.0,
            "wheel scroll should continue gliding across frames: {frame_2} vs {frame_1}"
        );

        // 3. Scrolling over the nested inner container must not scroll the outer container.
        view.read_with(cx, |v, _| v.outer.set_offset(point(px(0.0), px(0.0))));
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
        cx.simulate_event(ScrollEvent {
            position: point(px(100.0), px(50.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-60.0))),
            ..Default::default()
        });
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
        let (inner_y, outer_y) = view.read_with(cx, |v, _| {
            (f32::from(v.inner.offset().y), f32::from(v.outer.offset().y))
        });
        assert!(
            inner_y < -40.0,
            "inner container should scroll, got {inner_y}"
        );
        assert!(
            outer_y.abs() < 0.5,
            "outer container must not scroll while inner container handles wheel, got {outer_y}"
        );
    }
}
