use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use image::{Frame, RgbaImage};
use pipit_core::{
    DesktopFrameFormat, DesktopInputEvent, DesktopScalingMode, DesktopSessionHandle,
    ResolvedLanguage, SessionId, SessionRegistry, SessionState, detect_system_language,
};
use pipit_desktop::DesktopFrameBuffer;

/// Native GPUI Remote Desktop view bound to a `SessionId` resolved from `SessionRegistry`.
///
/// Renders live BGRA8888 frames from `DesktopTransport::take_frame_rx()` using GPU-backed
/// `RenderImage` textures, maps pane pointer coordinates to remote desktop coordinates,
/// translates full keyboard + mouse input into XT scancodes/pointer events, and displays
/// real connection/error state from `SessionRegistry`.
pub struct DesktopView {
    session_id: SessionId,
    registry: Arc<SessionRegistry>,
    scaling_mode: DesktopScalingMode,
    language: ResolvedLanguage,
    framebuffer: Arc<DesktopFrameBuffer>,
    has_frame: bool,
    rendered_generation: u64,
    cached_image: Option<Arc<RenderImage>>,
    canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    last_pointer_pos: Option<(i32, i32)>,
    focus_handle: FocusHandle,
    _tasks: Vec<Task<()>>,
}

impl DesktopView {
    pub fn new(
        session_id: SessionId,
        registry: Arc<SessionRegistry>,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_geom = registry
            .get(session_id)
            .and_then(|h| h.desktop_handle())
            .map(|h| h.geometry())
            .unwrap_or(pipit_core::DesktopGeometry {
                width: 1280,
                height: 720,
                scale_factor: 1,
            });
        let framebuffer = DesktopFrameBuffer::new(initial_geom.width, initial_geom.height);
        let mut tasks = Vec::new();

        // Pump live framebuffer updates from DesktopTransport::take_frame_rx()
        if let Some(mut rx) = registry
            .get(session_id)
            .and_then(|h| h.desktop_handle())
            .and_then(|h| h.transport().take_frame_rx())
        {
            let fb = Arc::clone(&framebuffer);
            let is_android = registry
                .get(session_id)
                .is_some_and(|handle| handle.metadata().protocol_label == "ADB");
            tasks.push(cx.spawn(async move |this, cx| {
                while let Some(update) = rx.recv().await {
                    // Drain any burst of queued dirty rects before waking GPUI once
                    let mut batch = vec![update];
                    while let Ok(more) = rx.try_recv() {
                        batch.push(more);
                    }
                    for upd in batch {
                        let geom = fb.geometry();
                        if upd.x == 0
                            && upd.y == 0
                            && (upd.width > geom.width
                                || upd.height > geom.height
                                || is_android
                                    && (upd.width != geom.width || upd.height != geom.height))
                        {
                            fb.resize(upd.width, upd.height);
                        }
                        match upd.format {
                            DesktopFrameFormat::Bgra8 => {
                                fb.blit_bgra(upd.x, upd.y, upd.width, upd.height, &upd.pixels);
                            }
                            DesktopFrameFormat::Rgba8 => {
                                fb.blit_rgba_as_bgra(
                                    upd.x,
                                    upd.y,
                                    upd.width,
                                    upd.height,
                                    &upd.pixels,
                                );
                            }
                        }
                    }
                    let alive = this.update(cx, |view, cx| {
                        view.has_frame = true;
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }));
        }

        // Observe SessionRegistry lifecycle transitions (Connecting -> Running / Disconnected)
        let mut state_rx = registry.subscribe();
        tasks.push(cx.spawn(async move |this, cx| {
            loop {
                let ev = match state_rx.recv().await {
                    Ok(ev) => ev,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                let ev_sid = match &ev {
                    pipit_core::SessionEvent::Registered(m)
                    | pipit_core::SessionEvent::MetadataUpdated(m) => m.id,
                    pipit_core::SessionEvent::StateChanged { id, .. }
                    | pipit_core::SessionEvent::Closed { id } => *id,
                };
                if ev_sid == session_id {
                    let alive = this.update(cx, |view, cx| {
                        if let Some(h) = view.handle() {
                            let g = h.geometry();
                            let cur = view.framebuffer.geometry();
                            if g.width != cur.width || g.height != cur.height {
                                view.framebuffer.resize(g.width, g.height);
                            }
                        }
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }
        }));

        Self {
            session_id,
            registry,
            scaling_mode: DesktopScalingMode::FitToPane,
            language: detect_system_language(),
            framebuffer,
            has_frame: false,
            rendered_generation: 0,
            cached_image: None,
            canvas_bounds: Rc::new(Cell::new(Bounds::default())),
            last_pointer_pos: None,
            focus_handle: cx.focus_handle(),
            _tasks: tasks,
        }
    }

    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub fn framebuffer(&self) -> Arc<DesktopFrameBuffer> {
        Arc::clone(&self.framebuffer)
    }

    pub fn set_language(&mut self, language: ResolvedLanguage, cx: &mut Context<Self>) {
        if self.language != language {
            self.language = language;
            cx.notify();
        }
    }

    fn handle(&self) -> Option<DesktopSessionHandle> {
        self.registry
            .get(self.session_id)
            .and_then(|h| h.desktop_handle())
    }

    fn map_pointer(&self, pos: Point<Pixels>) -> (i32, i32) {
        let geom = self
            .handle()
            .map(|h| h.geometry())
            .unwrap_or_else(|| self.framebuffer.geometry());
        let bounds = self.canvas_bounds.get();
        let bw = f32::from(bounds.size.width).max(1.0);
        let bh = f32::from(bounds.size.height).max(1.0);
        let local_x = f32::from(pos.x) - f32::from(bounds.origin.x);
        let local_y = f32::from(pos.y) - f32::from(bounds.origin.y);

        let gw = geom.width.max(1) as f32;
        let gh = geom.height.max(1) as f32;
        let (rx, ry) = match self.scaling_mode {
            DesktopScalingMode::Actual1to1 => {
                let off_x = (bw - gw) * 0.5;
                let off_y = (bh - gh) * 0.5;
                (local_x - off_x, local_y - off_y)
            }
            DesktopScalingMode::FitToPane | DesktopScalingMode::DynamicResize => {
                // Compute ObjectFit::Contain letterboxed rect inside canvas_bounds
                let scale = (bw / gw).min(bh / gh);
                let draw_w = gw * scale;
                let draw_h = gh * scale;
                let off_x = (bw - draw_w) * 0.5;
                let off_y = (bh - draw_h) * 0.5;
                (
                    (local_x - off_x) / scale.max(0.001),
                    (local_y - off_y) / scale.max(0.001),
                )
            }
        };

        let cx = rx.clamp(0.0, geom.width.saturating_sub(1) as f32) as i32;
        let cy = ry.clamp(0.0, geom.height.saturating_sub(1) as f32) as i32;
        (cx, cy)
    }

    fn send_macro_ctrl_alt_del(&self) {
        if let Some(h) = self.handle() {
            // XT scancodes: Ctrl (0x1D), Alt (0x38), Delete (0xE053)
            for (scancode, pressed) in [
                (0x1D, true),
                (0x38, true),
                (0xE053, true),
                (0xE053, false),
                (0x38, false),
                (0x1D, false),
            ] {
                let _ = h.send_input(DesktopInputEvent::Key { scancode, pressed });
            }
        }
    }

    fn send_macro_win_key(&self) {
        if let Some(h) = self.handle() {
            let _ = h.send_input(DesktopInputEvent::Key {
                scancode: 0xE05B,
                pressed: true,
            });
            let _ = h.send_input(DesktopInputEvent::Key {
                scancode: 0xE05B,
                pressed: false,
            });
        }
    }

    fn handle_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if let Some(h) = self.handle() {
            let pos = self.map_pointer(ev.position);
            if self.last_pointer_pos == Some(pos) {
                return;
            }
            self.last_pointer_pos = Some(pos);
            let _ = h.send_input(DesktopInputEvent::PointerMove { x: pos.0, y: pos.1 });
        }
    }

    fn handle_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.framebuffer.record_user_input();
        window.focus(&self.focus_handle, cx);
        if let Some(h) = self.handle()
            && let Some(button) = gpui_mouse_button_code(ev.button)
        {
            let (x, y) = self.map_pointer(ev.position);
            self.last_pointer_pos = Some((x, y));
            let _ = h.send_input(DesktopInputEvent::PointerButton {
                button,
                pressed: true,
                x,
                y,
            });
        }
    }

    fn handle_mouse_up(
        &mut self,
        ev: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.framebuffer.record_user_input();
        if let Some(h) = self.handle()
            && let Some(button) = gpui_mouse_button_code(ev.button)
        {
            let (x, y) = self.map_pointer(ev.position);
            self.last_pointer_pos = Some((x, y));
            let _ = h.send_input(DesktopInputEvent::PointerButton {
                button,
                pressed: false,
                x,
                y,
            });
        }
    }

    fn handle_scroll(&mut self, ev: &ScrollEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.framebuffer.record_user_input();
        if let Some(h) = self.handle() {
            let (dx, dy) = match ev.delta {
                ScrollDelta::Lines(pt) => (pt.x.round() as i32, pt.y.round() as i32),
                ScrollDelta::Pixels(pt) => (
                    (f32::from(pt.x) / 16.0).round() as i32,
                    (f32::from(pt.y) / 16.0).round() as i32,
                ),
            };
            if dx != 0 || dy != 0 {
                let _ = h.send_input(DesktopInputEvent::PointerScroll {
                    delta_x: dx,
                    delta_y: dy,
                });
            }
        }
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if ev.keystroke.modifiers.platform {
            return;
        }
        self.framebuffer.record_user_input();
        let Some(h) = self.handle() else {
            return;
        };
        let Some(scancode) = gpui_key_to_xt_scancode(&ev.keystroke.key) else {
            return;
        };
        let mods = ev.keystroke.modifiers;
        if mods.control {
            let _ = h.send_input(DesktopInputEvent::Key {
                scancode: 0x1D,
                pressed: true,
            });
        }
        if mods.alt {
            let _ = h.send_input(DesktopInputEvent::Key {
                scancode: 0x38,
                pressed: true,
            });
        }
        if mods.shift {
            let _ = h.send_input(DesktopInputEvent::Key {
                scancode: 0x2A,
                pressed: true,
            });
        }

        let _ = h.send_input(DesktopInputEvent::Key {
            scancode,
            pressed: true,
        });
        let _ = h.send_input(DesktopInputEvent::Key {
            scancode,
            pressed: false,
        });

        if mods.shift {
            let _ = h.send_input(DesktopInputEvent::Key {
                scancode: 0x2A,
                pressed: false,
            });
        }
        if mods.alt {
            let _ = h.send_input(DesktopInputEvent::Key {
                scancode: 0x38,
                pressed: false,
            });
        }
        if mods.control {
            let _ = h.send_input(DesktopInputEvent::Key {
                scancode: 0x1D,
                pressed: false,
            });
        }
        cx.stop_propagation();
    }

    fn refresh_render_image(&mut self, window: &mut Window) -> Option<Arc<RenderImage>> {
        if !self.has_frame {
            return None;
        }
        if self.cached_image.is_some() && self.framebuffer.generation() == self.rendered_generation
        {
            return self.cached_image.clone();
        }
        let snap = self.framebuffer.snapshot();
        if snap.generation != self.rendered_generation || self.cached_image.is_none() {
            if let Some(old) = self.cached_image.take() {
                let _ = window.drop_image(old);
            }
            if let Some(buf) = RgbaImage::from_raw(snap.width, snap.height, snap.bgra) {
                let frame = Frame::new(buf);
                let render_img = Arc::new(RenderImage::new(vec![frame]));
                self.rendered_generation = snap.generation;
                self.cached_image = Some(render_img);
            }
        }
        self.cached_image.clone()
    }
}

fn gpui_mouse_button_code(button: gpui_kit::MouseButton) -> Option<u8> {
    match button {
        gpui_kit::MouseButton::Left => Some(1),
        gpui_kit::MouseButton::Right => Some(2),
        gpui_kit::MouseButton::Middle => Some(3),
        _ => None,
    }
}

impl Focusable for DesktopView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DesktopView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_zh = self.language.is_zh();
        let font_base = f32::from(theme.font_size);
        let font_body = px(font_base.max(12.0));
        let font_caption = px((font_base - 1.0).max(11.0));
        let font_micro = px((font_base - 2.0).max(11.0));
        let radius = theme.radius;
        let meta = self.registry.get(self.session_id).map(|h| h.metadata());
        let (proto, title, state) = meta
            .map(|m| (m.protocol_label, m.title, m.state))
            .unwrap_or_else(|| {
                (
                    if is_zh {
                        "桌面".to_string()
                    } else {
                        "Desktop".to_string()
                    },
                    if is_zh {
                        "远程桌面".to_string()
                    } else {
                        "Remote Desktop".to_string()
                    },
                    SessionState::Connecting,
                )
            });
        let geom_struct = self
            .handle()
            .map(|h| h.geometry())
            .unwrap_or_else(|| self.framebuffer.geometry());
        let geom = format!("{}×{}", geom_struct.width, geom_struct.height);

        let controls = self
            .handle()
            .map_or(&[][..], |handle| handle.transport().controls());
        let image_opt = self.refresh_render_image(window);
        let interactive = matches!(state, SessionState::Running) && image_opt.is_some();
        let bounds_cell = Rc::clone(&self.canvas_bounds);

        let surface: AnyElement = match (&state, image_opt) {
            (SessionState::Disconnected { reason }, _) => v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .px(px(24.0))
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .size(px(24.0))
                        .text_color(theme.danger),
                )
                .child(
                    div()
                        .text_size(font_body)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.danger)
                        .text_center()
                        .child(if is_zh {
                            format!("{proto} 已断开")
                        } else {
                            format!("{proto} Disconnected")
                        }),
                )
                .child(
                    div()
                        .max_w(px(520.0))
                        .text_size(font_caption)
                        .text_color(theme.muted_foreground)
                        .text_center()
                        .child(reason.clone().unwrap_or_else(|| {
                            if is_zh {
                                "连接已关闭".to_string()
                            } else {
                                "Connection closed".to_string()
                            }
                        })),
                )
                .into_any_element(),
            (SessionState::Exited { code }, _) => {
                let ended = match (code, is_zh) {
                    (Some(c), true) => format!("{proto} 会话已结束（退出码：{c}）"),
                    (Some(c), false) => format!("{proto} session ended (exit code {c})"),
                    (None, true) => format!("{proto} 会话已结束"),
                    (None, false) => format!("{proto} session ended"),
                };
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .px(px(24.0))
                    .child(
                        Icon::new(IconName::Info)
                            .size(px(20.0))
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        div()
                            .text_size(font_caption)
                            .text_color(theme.muted_foreground)
                            .text_center()
                            .child(ended),
                    )
                    .into_any_element()
            }
            (_, Some(render_img)) => {
                let image_el = match self.scaling_mode {
                    DesktopScalingMode::Actual1to1 => img(render_img)
                        .w(px(geom_struct.width as f32))
                        .h(px(geom_struct.height as f32))
                        .object_fit(ObjectFit::None),
                    DesktopScalingMode::FitToPane | DesktopScalingMode::DynamicResize => {
                        img(render_img).size_full().object_fit(ObjectFit::Contain)
                    }
                };
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .bg(theme.background)
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_move(cx.listener(Self::handle_mouse_move))
                    .on_mouse_down(
                        gpui_kit::MouseButton::Left,
                        cx.listener(Self::handle_mouse_down),
                    )
                    .on_mouse_up(
                        gpui_kit::MouseButton::Left,
                        cx.listener(Self::handle_mouse_up),
                    )
                    .on_mouse_down(
                        gpui_kit::MouseButton::Right,
                        cx.listener(Self::handle_mouse_down),
                    )
                    .on_mouse_up(
                        gpui_kit::MouseButton::Right,
                        cx.listener(Self::handle_mouse_up),
                    )
                    .on_mouse_down(
                        gpui_kit::MouseButton::Middle,
                        cx.listener(Self::handle_mouse_down),
                    )
                    .on_mouse_up(
                        gpui_kit::MouseButton::Middle,
                        cx.listener(Self::handle_mouse_up),
                    )
                    .on_scroll(cx.listener(Self::handle_scroll))
                    .child(image_el)
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                bounds_cell.set(bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .into_any_element()
            }
            (SessionState::Connecting, None) => v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .px(px(24.0))
                .text_size(font_caption)
                .text_color(theme.muted_foreground)
                .child(Spinner::new().small().color(theme.accent))
                .child(div().text_center().child(if is_zh {
                    format!("正在连接 {proto}（{title}）…")
                } else {
                    format!("Connecting to {proto} ({title})…")
                }))
                .child(
                    div()
                        .text_size(font_micro)
                        .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
                        .text_center()
                        .child(if is_zh {
                            format!("请求分辨率：{geom}")
                        } else {
                            format!("Requested viewport: {geom}")
                        }),
                )
                .into_any_element(),
            (SessionState::Running, None) => v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .px(px(24.0))
                .text_size(font_caption)
                .text_color(theme.muted_foreground)
                .child(Spinner::new().small().color(theme.accent))
                .child(div().text_center().child(if is_zh {
                    format!("已连接 {proto}（{title}），正在等待首帧画面…")
                } else {
                    format!("Connected to {proto} ({title}), waiting for initial frame…")
                }))
                .into_any_element(),
        };

        let scale_mode_label = match (self.scaling_mode, is_zh) {
            (DesktopScalingMode::FitToPane, true) => "自适应",
            (DesktopScalingMode::Actual1to1, true) => "1:1",
            (DesktopScalingMode::DynamicResize, true) => "动态分辨率",
            _ => self.scaling_mode.label(),
        };

        v_flex()
            .id("rdp-toolbar")
            .test_support()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(theme.background)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .h(px(30.0))
                    .px(px(10.0))
                    .gap(px(8.0))
                    .overflow_hidden()
                    .items_center()
                    .justify_between()
                    .bg(theme.title_bar)
                    .border_b_1()
                    .border_color(theme.border)
                    .text_size(font_caption)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(radius)
                                    .bg(theme.secondary)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_size(font_micro)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .whitespace_nowrap()
                                    .child(proto),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_color(theme.foreground)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .font_family(theme.mono_font_family.clone())
                                    .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
                                    .text_size(font_micro)
                                    .text_color(theme.muted_foreground)
                                    .child(geom),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap(px(6.0))
                            .items_center()
                            .when(controls.is_empty(), |toolbar| {
                                toolbar
                                    .child(
                                        Button::new((
                                            "rdp-macro-cad",
                                            self.session_id.0.as_u128() as usize,
                                        ))
                                        .outline()
                                        .xsmall()
                                        .disabled(!interactive)
                                        .label("Ctrl+Alt+Del")
                                        .tooltip(if is_zh {
                                            "发送 Ctrl+Alt+Del"
                                        } else {
                                            "Send Ctrl+Alt+Del"
                                        })
                                        .on_click(cx.listener(|this, _, _, _| {
                                            this.send_macro_ctrl_alt_del();
                                        })),
                                    )
                                    .child(
                                        Button::new((
                                            "rdp-macro-win",
                                            self.session_id.0.as_u128() as usize,
                                        ))
                                        .outline()
                                        .xsmall()
                                        .disabled(!interactive)
                                        .label("Win")
                                        .tooltip(if is_zh {
                                            "发送 Win 键"
                                        } else {
                                            "Send Windows key"
                                        })
                                        .on_click(cx.listener(|this, _, _, _| {
                                            this.send_macro_win_key();
                                        })),
                                    )
                            })
                            .children(controls.iter().copied().enumerate().map(
                                |(index, control)| {
                                    use pipit_core::DesktopControl::*;
                                    let control_id = (
                                        "desktop-control",
                                        (self.session_id.0.as_u128() as usize)
                                            .wrapping_mul(31)
                                            .wrapping_add(index),
                                    );
                                    let btn = Button::new(control_id)
                                        .ghost()
                                        .xsmall()
                                        .disabled(!interactive)
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            if let Some(handle) = this.handle() {
                                                let _ =
                                                    handle.transport().activate_control(control);
                                            }
                                        }));
                                    match control {
                                        VolumeDown => {
                                            let tip = if is_zh { "音量-" } else { "Volume Down" };
                                            btn.icon(LucideIcon::Volume1)
                                                .tooltip(tip)
                                                .accessibility_label(tip)
                                        }
                                        VolumeUp => {
                                            let tip = if is_zh { "音量+" } else { "Volume Up" };
                                            btn.icon(LucideIcon::Volume2)
                                                .tooltip(tip)
                                                .accessibility_label(tip)
                                        }
                                        Back => btn.label(if is_zh { "返回" } else { "Back" }),
                                        Home => btn.label(if is_zh { "主页" } else { "Home" }),
                                        Recents => {
                                            btn.label(if is_zh { "多任务" } else { "Recents" })
                                        }
                                        Power => btn.label(if is_zh { "电源" } else { "Power" }),
                                    }
                                },
                            ))
                            .child(
                                div()
                                    .id("rdp-scale-toggle")
                                    .flex_shrink_0()
                                    .child(
                                        Button::new("rdp-scale-toggle-button")
                                            .outline()
                                            .xsmall()
                                            .label(if is_zh {
                                                scale_mode_label.to_owned()
                                            } else {
                                                format!("Scale: {scale_mode_label}")
                                            })
                                            .tooltip(if is_zh {
                                                "切换画面缩放模式"
                                            } else {
                                                "Switch viewport scaling mode"
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.scaling_mode = this.scaling_mode.cycle_next();
                                                cx.notify();
                                            })),
                                    )
                                    .test_support(),
                            ),
                    ),
            )
            .child(surface)
    }
}

/// Map GPUI logical key names to XT / RDP scancodes.
pub fn gpui_key_to_xt_scancode(key: &str) -> Option<u32> {
    match key.to_ascii_lowercase().as_str() {
        "escape" => Some(0x01),
        "1" | "!" => Some(0x02),
        "2" | "@" => Some(0x03),
        "3" | "#" => Some(0x04),
        "4" | "$" => Some(0x05),
        "5" | "%" => Some(0x06),
        "6" | "^" => Some(0x07),
        "7" | "&" => Some(0x08),
        "8" | "*" => Some(0x09),
        "9" | "(" => Some(0x0A),
        "0" | ")" => Some(0x0B),
        "-" | "_" => Some(0x0C),
        "=" | "+" => Some(0x0D),
        "backspace" => Some(0x0E),
        "tab" => Some(0x0F),
        "q" => Some(0x10),
        "w" => Some(0x11),
        "e" => Some(0x12),
        "r" => Some(0x13),
        "t" => Some(0x14),
        "y" => Some(0x15),
        "u" => Some(0x16),
        "i" => Some(0x17),
        "o" => Some(0x18),
        "p" => Some(0x19),
        "[" | "{" => Some(0x1A),
        "]" | "}" => Some(0x1B),
        "enter" => Some(0x1C),
        "a" => Some(0x1E),
        "s" => Some(0x1F),
        "d" => Some(0x20),
        "f" => Some(0x21),
        "g" => Some(0x22),
        "h" => Some(0x23),
        "j" => Some(0x24),
        "k" => Some(0x25),
        "l" => Some(0x26),
        ";" | ":" => Some(0x27),
        "'" | "\"" => Some(0x28),
        "`" | "~" => Some(0x29),
        "\\" | "|" => Some(0x2B),
        "z" => Some(0x2C),
        "x" => Some(0x2D),
        "c" => Some(0x2E),
        "v" => Some(0x2F),
        "b" => Some(0x30),
        "n" => Some(0x31),
        "m" => Some(0x32),
        "," | "<" => Some(0x33),
        "." | ">" => Some(0x34),
        "/" | "?" => Some(0x35),
        "space" => Some(0x39),
        "f1" => Some(0x3B),
        "f2" => Some(0x3C),
        "f3" => Some(0x3D),
        "f4" => Some(0x3E),
        "f5" => Some(0x3F),
        "f6" => Some(0x40),
        "f7" => Some(0x41),
        "f8" => Some(0x42),
        "f9" => Some(0x43),
        "f10" => Some(0x44),
        "f11" => Some(0x57),
        "f12" => Some(0x58),
        "home" => Some(0xE047),
        "up" => Some(0xE048),
        "pageup" => Some(0xE049),
        "left" => Some(0xE04B),
        "right" => Some(0xE04D),
        "end" => Some(0xE04F),
        "down" => Some(0xE050),
        "pagedown" => Some(0xE051),
        "insert" => Some(0xE052),
        "delete" => Some(0xE053),
        _ => None,
    }
}
