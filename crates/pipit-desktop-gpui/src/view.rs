use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Popover;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use image::{Frame, RgbaImage};
use pipit_core::{
    DesktopClipboardChannelState, DesktopClipboardDirection, DesktopClipboardEvent,
    DesktopClipboardNoticeSeverity, DesktopClipboardStatus, DesktopClipboardTransferPhase,
    DesktopClipboardTransferState, DesktopFrameFormat, DesktopInputEvent, DesktopScalingMode,
    DesktopSessionHandle, RdpClipboardFileMode, RdpClipboardMode, ResolvedLanguage, SessionId,
    SessionRegistry, SessionState, detect_system_language,
};
use pipit_desktop::DesktopFrameBuffer;
use pipit_ui_controls::Button;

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
    scroll_remainder_x: f32,
    scroll_remainder_y: f32,
    last_scroll_at: Option<Instant>,
    clipboard_status: Option<DesktopClipboardStatus>,
    active_transfer: Option<DesktopClipboardTransferState>,
    clipboard_notice: Option<(DesktopClipboardNoticeSeverity, String)>,
    clipboard_menu_open: bool,
    remote_policy_notice_dismissed: bool,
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

        let initial_clipboard_status = registry
            .get(session_id)
            .and_then(|h| h.desktop_handle())
            .and_then(|h| h.clipboard_status());
        let initial_transfer = initial_clipboard_status
            .as_ref()
            .and_then(|s| s.active_transfer.clone())
            .filter(|t| t.phase == DesktopClipboardTransferPhase::InProgress);

        // Observe RDP clipboard channel status, transfer progress, and non-blocking notices
        if let Some(mut clip_rx) = registry
            .get(session_id)
            .and_then(|h| h.desktop_handle())
            .and_then(|h| h.take_clipboard_event_rx())
        {
            tasks.push(cx.spawn(async move |this, cx| {
                while let Some(ev) = clip_rx.recv().await {
                    let alive = this.update(cx, |view, cx| {
                        match ev {
                            DesktopClipboardEvent::StatusChanged(status) => {
                                if let Some(transfer) = status.active_transfer.clone() {
                                    if transfer.phase == DesktopClipboardTransferPhase::InProgress {
                                        view.active_transfer = Some(transfer);
                                    } else {
                                        view.active_transfer = None;
                                    }
                                }
                                if status.channel_state
                                    != DesktopClipboardChannelState::UnavailableByRemotePolicy
                                {
                                    view.remote_policy_notice_dismissed = false;
                                }
                                view.clipboard_status = Some(status);
                            }
                            DesktopClipboardEvent::TransferUpdated(transfer) => {
                                match transfer.phase {
                                    DesktopClipboardTransferPhase::InProgress => {
                                        view.active_transfer = Some(transfer);
                                    }
                                    DesktopClipboardTransferPhase::Completed => {
                                        view.active_transfer = None;
                                    }
                                    DesktopClipboardTransferPhase::Cancelled => {
                                        view.active_transfer = None;
                                        let msg = transfer.message.unwrap_or_else(|| {
                                            if view.language.is_zh() {
                                                "剪贴板文件传输已取消".to_string()
                                            } else {
                                                "Clipboard file transfer cancelled".to_string()
                                            }
                                        });
                                        view.clipboard_notice =
                                            Some((DesktopClipboardNoticeSeverity::Info, msg));
                                    }
                                    DesktopClipboardTransferPhase::Failed => {
                                        view.active_transfer = None;
                                        let msg = transfer.message.unwrap_or_else(|| {
                                            if view.language.is_zh() {
                                                "剪贴板文件传输失败".to_string()
                                            } else {
                                                "Clipboard file transfer failed".to_string()
                                            }
                                        });
                                        view.clipboard_notice =
                                            Some((DesktopClipboardNoticeSeverity::Error, msg));
                                    }
                                }
                            }
                            DesktopClipboardEvent::Notice { severity, message } => {
                                view.clipboard_notice = Some((severity, message));
                            }
                        }
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }));
        }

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
            scroll_remainder_x: 0.0,
            scroll_remainder_y: 0.0,
            last_scroll_at: None,
            clipboard_status: initial_clipboard_status,
            active_transfer: initial_transfer,
            clipboard_notice: None,
            clipboard_menu_open: false,
            remote_policy_notice_dismissed: false,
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

    fn handle_scroll(&mut self, ev: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        self.framebuffer.record_user_input();
        if let Some(h) = self.handle() {
            let now = cx.background_executor().now();
            let prev_at = self.last_scroll_at.replace(now);
            let elapsed = prev_at.map(|prev| now.saturating_duration_since(prev));
            let idle_reset = elapsed.is_some_and(|gap| gap > Duration::from_millis(250));
            if idle_reset || ev.touch_phase == gpui_kit::TouchPhase::Started {
                self.scroll_remainder_x = 0.0;
                self.scroll_remainder_y = 0.0;
            }
            let discrete_gap = elapsed.is_none_or(|gap| gap >= Duration::from_millis(25));
            let (raw_x, raw_y) = match ev.delta {
                ScrollDelta::Lines(pt) => {
                    let boost = |v: f32| {
                        if cfg!(target_os = "macos")
                            && discrete_gap
                            && v.abs() >= 0.01
                            && v.abs() < 1.0
                        {
                            v.signum()
                        } else {
                            v
                        }
                    };
                    (boost(pt.x), boost(pt.y))
                }
                ScrollDelta::Pixels(pt) => (f32::from(pt.x) / 16.0, f32::from(pt.y) / 16.0),
            };
            let accumulate = |rem: &mut f32, delta: f32| -> i32 {
                if !delta.is_finite() || delta == 0.0 {
                    return 0;
                }
                if *rem != 0.0 && rem.signum() != delta.signum() {
                    *rem = 0.0;
                }
                *rem += delta;
                let whole = rem.trunc() as i32;
                *rem -= whole as f32;
                whole
            };
            let dx = accumulate(&mut self.scroll_remainder_x, raw_x);
            let dy = accumulate(&mut self.scroll_remainder_y, raw_y);
            if dx != 0 || dy != 0 {
                let _ = h.send_input(DesktopInputEvent::PointerScroll {
                    delta_x: dx,
                    delta_y: dy,
                });
            }
        }
    }

    fn handle_type_clipboard(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.language.is_zh();
        let Some(handle) = self.handle() else {
            return;
        };
        let Some(text) = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|t| !t.is_empty())
        else {
            self.clipboard_notice = Some((
                DesktopClipboardNoticeSeverity::Info,
                if is_zh {
                    "本地剪贴板中没有纯文本内容。".to_string()
                } else {
                    "Local clipboard does not contain plain text.".to_string()
                },
            ));
            cx.notify();
            return;
        };
        if let Err(err) = handle.type_clipboard_text(text) {
            self.clipboard_notice =
                Some((DesktopClipboardNoticeSeverity::Warning, err.to_string()));
            cx.notify();
        }
    }

    fn apply_clipboard_mode(&mut self, mode: RdpClipboardMode, cx: &mut Context<Self>) {
        self.clipboard_menu_open = false;
        let is_zh = self.language.is_zh();
        let Some(current) = self.clipboard_status.clone() else {
            return;
        };
        if current.channel_state == DesktopClipboardChannelState::Disabled {
            self.clipboard_notice = Some((
                DesktopClipboardNoticeSeverity::Info,
                if is_zh {
                    "剪贴板通道在连接时已禁用，请在主机或「远程桌面」设置中启用后重新连接。"
                        .to_string()
                } else {
                    "Clipboard channel was disabled at connect time. Enable it in Host or Remote Desktop Settings and reconnect.".to_string()
                },
            ));
            cx.notify();
            return;
        }
        let next_file_mode = current.clipboard_file_transfer.clamped_for_mode(mode);
        let Some(handle) = self.handle() else {
            return;
        };
        match handle.set_clipboard_policy(mode, next_file_mode) {
            Ok(()) => {
                if let Some(status) = self.clipboard_status.as_mut() {
                    status.clipboard_mode = mode;
                    status.clipboard_file_transfer = next_file_mode;
                }
            }
            Err(err) => {
                self.clipboard_notice =
                    Some((DesktopClipboardNoticeSeverity::Warning, err.to_string()));
            }
        }
        cx.notify();
    }

    fn handle_cancel_transfer(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.handle() {
            match handle.cancel_clipboard_transfer() {
                Ok(()) => {
                    self.active_transfer = None;
                }
                Err(err) => {
                    self.clipboard_notice =
                        Some((DesktopClipboardNoticeSeverity::Warning, err.to_string()));
                }
            }
        } else {
            self.active_transfer = None;
        }
        cx.notify();
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if ev.keystroke.modifiers.platform {
            let mods = ev.keystroke.modifiers;
            let mapped_scancode = if !mods.control
                && !mods.alt
                && !mods.shift
                && self
                    .clipboard_status
                    .as_ref()
                    .is_some_and(|s| s.map_cmd_clipboard_shortcuts)
            {
                match ev.keystroke.key.to_ascii_lowercase().as_str() {
                    "c" => Some(0x2E),
                    "x" => Some(0x2D),
                    "v" => Some(0x2F),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(scancode) = mapped_scancode {
                self.framebuffer.record_user_input();
                if let Some(h) = self.handle() {
                    for (code, pressed) in [
                        (0x1D, true),
                        (scancode, true),
                        (scancode, false),
                        (0x1D, false),
                    ] {
                        let _ = h.send_input(DesktopInputEvent::Key {
                            scancode: code,
                            pressed,
                        });
                    }
                }
                cx.stop_propagation();
            }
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

        let clipboard_controls: Option<(AnyElement, AnyElement)> =
            self.clipboard_status.as_ref().map(|status| {
                let is_remote_blocked = status.channel_state
                    == DesktopClipboardChannelState::UnavailableByRemotePolicy;
                let is_conn_disabled =
                    status.channel_state == DesktopClipboardChannelState::Disabled;
                let mode_text = clipboard_mode_badge_label(status.clipboard_mode, is_zh);
                let has_files = status.clipboard_mode != RdpClipboardMode::Disabled
                    && status.clipboard_file_transfer != RdpClipboardFileMode::Disabled;
                let badge_label = if is_remote_blocked {
                    if is_zh {
                        "剪贴板不可用".to_string()
                    } else {
                        "Clipboard Unavailable".to_string()
                    }
                } else if has_files {
                    if is_zh {
                        format!("{mode_text} · 文件")
                    } else {
                        format!("{mode_text} · Files")
                    }
                } else {
                    mode_text.to_string()
                };
                let badge_fg = if is_remote_blocked {
                    theme.warning
                } else if status.clipboard_mode == RdpClipboardMode::Disabled {
                    theme.muted_foreground
                } else {
                    theme.foreground
                };
                let badge_border = if is_remote_blocked {
                    theme.warning
                } else {
                    theme.border
                };
                let menu_open = !is_conn_disabled && self.clipboard_menu_open;
                let badge_trigger = h_flex()
                    .id("rdp-clipboard-policy-button")
                    .role(Role::Button)
                    .tab_stop(true)
                    .focusable()
                    .h(px(22.0))
                    .px(px(7.0))
                    .gap(px(4.0))
                    .items_center()
                    .rounded(radius)
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(badge_border)
                    .text_size(font_micro)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(badge_fg)
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .when(is_remote_blocked, |el| {
                        el.child(
                            Icon::new(IconName::TriangleAlert)
                                .size(px(11.0))
                                .text_color(theme.warning),
                        )
                    })
                    .child(badge_label)
                    .when(is_conn_disabled, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| {
                            let is_zh = this.language.is_zh();
                            this.clipboard_notice = Some((
                                DesktopClipboardNoticeSeverity::Info,
                                if is_zh {
                                    "剪贴板通道在连接时已禁用，请在主机或「远程桌面」设置中启用后重新连接。"
                                        .to_string()
                                } else {
                                    "Clipboard channel was disabled at connect time. Enable it in Host or Remote Desktop Settings and reconnect.".to_string()
                                },
                            ));
                            cx.notify();
                        }))
                    })
                    .test_support();

                let policy_switcher: AnyElement = if is_conn_disabled {
                    badge_trigger.into_any_element()
                } else {
                    let current_mode = status.clipboard_mode;
                    let popover_bg = theme.popover;
                    let popover_border = theme.border;
                    let popover_fg = theme.foreground;
                    let popover_muted = theme.muted_foreground;
                    let popover_hover = theme.secondary;
                    let popover_accent = theme.accent;
                    Popover::new("rdp-clipboard-policy-popover")
                        .anchor(Anchor::BottomRight)
                        .offset(px(4.0))
                        .open(menu_open)
                        .trigger_with(move |_, _, _| badge_trigger.into_any_element())
                        .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                            this.clipboard_menu_open = *open;
                            cx.notify();
                        }))
                        .when(menu_open, |popover| {
                            let mut list = v_flex()
                                .id("rdp-clipboard-policy-menu")
                                .w(px(192.0))
                                .p(px(4.0))
                                .gap(px(2.0))
                                .rounded(radius)
                                .bg(popover_bg)
                                .border_1()
                                .border_color(popover_border)
                                .shadow_sm()
                                .child(
                                    div()
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .text_size(font_micro)
                                        .text_color(popover_muted)
                                        .child(if is_zh {
                                            "剪贴板同步模式"
                                        } else {
                                            "Clipboard Sync Mode"
                                        }),
                                );
                            for (mode, id_key) in [
                                (RdpClipboardMode::Bidirectional, "bidirectional"),
                                (RdpClipboardMode::LocalToRemoteOnly, "local-to-remote"),
                                (RdpClipboardMode::Disabled, "disabled"),
                            ] {
                                let selected = current_mode == mode;
                                list = list.child(
                                    h_flex()
                                        .id(SharedString::from(format!(
                                            "rdp-clipboard-mode-{id_key}"
                                        )))
                                        .role(Role::Button)
                                        .w_full()
                                        .h(px(26.0))
                                        .px(px(8.0))
                                        .items_center()
                                        .justify_between()
                                        .rounded(radius)
                                        .cursor_pointer()
                                        .text_size(font_caption)
                                        .text_color(if selected {
                                            popover_accent
                                        } else {
                                            popover_fg
                                        })
                                        .when(selected, |el| el.bg(popover_hover))
                                        .hover(move |el| el.bg(popover_hover))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.apply_clipboard_mode(mode, cx);
                                        }))
                                        .child(clipboard_mode_badge_label(mode, is_zh))
                                        .test_support(),
                                );
                            }
                            popover.content(move |_, _, _| list.test_support())
                        })
                        .into_any_element()
                };

                let type_btn: AnyElement = Button::new((
                    "rdp-type-clipboard-button",
                    self.session_id.0.as_u128() as usize,
                ))
                .outline()
                .xsmall()
                .icon(Icon::new(LucideIcon::Keyboard).xsmall())
                .disabled(!interactive)
                .label(if is_zh { "模拟键入" } else { "Type Clipboard" })
                .tooltip(if is_zh {
                    "将本地剪贴板纯文本作为键盘输入发送（不依赖远端剪贴板通道）"
                } else {
                    "Type local plain-text clipboard as keystrokes (bypasses CLIPRDR)"
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.handle_type_clipboard(cx);
                }))
                .into_any_element();

                (policy_switcher, type_btn)
            });

        let transfer_strip: Option<AnyElement> = self
            .active_transfer
            .as_ref()
            .filter(|t| t.phase == DesktopClipboardTransferPhase::InProgress)
            .map(|t| {
                let dir_label = match (t.direction, is_zh) {
                    (DesktopClipboardDirection::LocalToRemote, true) => "本地 → 远端",
                    (DesktopClipboardDirection::LocalToRemote, false) => "Local → Remote",
                    (DesktopClipboardDirection::RemoteToLocal, true) => "远端 → 本地",
                    (DesktopClipboardDirection::RemoteToLocal, false) => "Remote → Local",
                };
                let ratio = if t.total_bytes > 0 {
                    (t.transferred_bytes as f32 / t.total_bytes as f32).clamp(0.0, 1.0)
                } else if t.total_files > 0 {
                    (t.completed_files as f32 / t.total_files as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let bytes_text = format!(
                    "{} / {}",
                    format_transfer_bytes(t.transferred_bytes),
                    format_transfer_bytes(t.total_bytes)
                );
                let count_text = format!("{}/{}", t.completed_files, t.total_files);
                h_flex()
                    .id("rdp-clipboard-transfer-strip")
                    .flex_shrink_0()
                    .w_full()
                    .min_h(px(28.0))
                    .px(px(10.0))
                    .py(px(4.0))
                    .gap(px(8.0))
                    .items_center()
                    .justify_between()
                    .bg(theme.secondary)
                    .border_b_1()
                    .border_color(theme.border)
                    .text_size(font_micro)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(dir_label),
                            )
                            .when(!t.current_name.is_empty(), |el| {
                                el.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(theme.foreground)
                                        .child(t.current_name.clone()),
                                )
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(theme.mono_font_family.clone())
                                    .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
                                    .text_color(theme.muted_foreground)
                                    .child(if is_zh {
                                        format!("{count_text} 个文件 · {bytes_text}")
                                    } else {
                                        format!("{count_text} files · {bytes_text}")
                                    }),
                            )
                            .child(
                                div()
                                    .w(px(88.0))
                                    .h(px(4.0))
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .rounded(px(2.0))
                                    .bg(theme.border)
                                    .child(div().h_full().w(relative(ratio)).bg(theme.accent)),
                            ),
                    )
                    .child(
                        Button::new("rdp-clipboard-cancel-button")
                            .outline()
                            .xsmall()
                            .label(if is_zh { "取消" } else { "Cancel" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.handle_cancel_transfer(cx);
                            })),
                    )
                    .test_support()
                    .into_any_element()
            });

        let remote_policy_fallback_notice = if self.clipboard_notice.is_none()
            && !self.remote_policy_notice_dismissed
            && self.clipboard_status.as_ref().is_some_and(|s| {
                s.channel_state == DesktopClipboardChannelState::UnavailableByRemotePolicy
            }) {
            Some((
                DesktopClipboardNoticeSeverity::Warning,
                if is_zh {
                    "远端策略未就绪或禁用了剪贴板通道，可使用顶栏「模拟键入」发送本地文本。"
                        .to_string()
                } else {
                    "Remote policy disabled or did not initialize CLIPRDR. Use \"Type Clipboard\" in the toolbar to send local text.".to_string()
                },
            ))
        } else {
            None
        };

        let notice_strip: Option<AnyElement> = self
            .clipboard_notice
            .clone()
            .or(remote_policy_fallback_notice)
            .map(|(severity, message)| {
                let (icon_name, fg_color) = match severity {
                    DesktopClipboardNoticeSeverity::Info => (IconName::Info, theme.foreground),
                    DesktopClipboardNoticeSeverity::Warning => {
                        (IconName::TriangleAlert, theme.warning)
                    }
                    DesktopClipboardNoticeSeverity::Error => {
                        (IconName::TriangleAlert, theme.danger)
                    }
                };
                h_flex()
                    .id("rdp-clipboard-notice-strip")
                    .flex_shrink_0()
                    .w_full()
                    .min_h(px(26.0))
                    .px(px(10.0))
                    .py(px(3.0))
                    .gap(px(6.0))
                    .items_center()
                    .justify_between()
                    .bg(theme.secondary)
                    .border_b_1()
                    .border_color(theme.border)
                    .text_size(font_micro)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(6.0))
                            .items_center()
                            .child(Icon::new(icon_name).size(px(12.0)).text_color(fg_color))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(fg_color)
                                    .child(message),
                            ),
                    )
                    .child(
                        Button::new("rdp-clipboard-notice-dismiss")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Close).xsmall())
                            .accessibility_label(if is_zh { "关闭提示" } else { "Dismiss" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.clipboard_notice.take().is_none() {
                                    this.remote_policy_notice_dismissed = true;
                                }
                                cx.notify();
                            })),
                    )
                    .test_support()
                    .into_any_element()
            });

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
                                        .on_click(
                                            cx.listener(|this, _, _, _| {
                                                this.send_macro_ctrl_alt_del();
                                            }),
                                        ),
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
                                        .on_click(
                                            cx.listener(|this, _, _, _| {
                                                this.send_macro_win_key();
                                            }),
                                        ),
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
                            .when_some(
                                clipboard_controls,
                                |toolbar, (policy_switcher, type_btn)| {
                                    toolbar.child(policy_switcher).child(type_btn)
                                },
                            )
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
            .when_some(transfer_strip, |root, strip| root.child(strip))
            .when_some(notice_strip, |root, strip| root.child(strip))
            .child(surface)
    }
}

fn clipboard_mode_badge_label(mode: RdpClipboardMode, is_zh: bool) -> &'static str {
    match (mode, is_zh) {
        (RdpClipboardMode::Bidirectional, true) => "双向",
        (RdpClipboardMode::Bidirectional, false) => "Bidirectional",
        (RdpClipboardMode::LocalToRemoteOnly, true) => "仅本地→远端",
        (RdpClipboardMode::LocalToRemoteOnly, false) => "Local → Remote",
        (RdpClipboardMode::Disabled, true) => "已禁用",
        (RdpClipboardMode::Disabled, false) => "Disabled",
    }
}

fn format_transfer_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use bytes::Bytes;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, ClipboardItem, Context, KeyDownEvent, Keystroke, Modifiers,
        TestAppContext, WindowBounds, WindowOptions, px, size,
    };
    use pipit_core::{
        CoreResult, DesktopClipboardChannelState, DesktopClipboardDirection, DesktopClipboardEvent,
        DesktopClipboardStatus, DesktopClipboardTransferPhase, DesktopClipboardTransferState,
        DesktopFrameFormat, DesktopFrameUpdate, DesktopGeometry, DesktopInputEvent,
        DesktopSessionHandle, DesktopTransport, RdpClipboardFileMode, RdpClipboardMode,
        ResolvedLanguage, SessionId, SessionMetadata, SessionRegistry, SessionState,
    };
    use tokio::sync::mpsc;

    use super::DesktopView;

    struct MockDesktopTransport {
        geometry: DesktopGeometry,
        initial_status: DesktopClipboardStatus,
        frame_rx: Mutex<Option<mpsc::Receiver<DesktopFrameUpdate>>>,
        clip_rx: Mutex<Option<mpsc::Receiver<DesktopClipboardEvent>>>,
        policy_calls: Mutex<Vec<(RdpClipboardMode, RdpClipboardFileMode)>>,
        typed_calls: Mutex<Vec<String>>,
        cancel_calls: Mutex<usize>,
        inputs: Mutex<Vec<DesktopInputEvent>>,
    }

    impl MockDesktopTransport {
        fn new(
            status: DesktopClipboardStatus,
        ) -> (
            Arc<Self>,
            mpsc::Sender<DesktopFrameUpdate>,
            mpsc::Sender<DesktopClipboardEvent>,
        ) {
            let (frame_tx, frame_rx) = mpsc::channel(8);
            let (clip_tx, clip_rx) = mpsc::channel(8);
            let transport = Arc::new(Self {
                geometry: DesktopGeometry {
                    width: 64,
                    height: 64,
                    scale_factor: 1,
                },
                initial_status: status,
                frame_rx: Mutex::new(Some(frame_rx)),
                clip_rx: Mutex::new(Some(clip_rx)),
                policy_calls: Mutex::new(Vec::new()),
                typed_calls: Mutex::new(Vec::new()),
                cancel_calls: Mutex::new(0),
                inputs: Mutex::new(Vec::new()),
            });
            (transport, frame_tx, clip_tx)
        }
    }

    impl DesktopTransport for MockDesktopTransport {
        fn clipboard_status(&self) -> Option<DesktopClipboardStatus> {
            Some(self.initial_status.clone())
        }

        fn take_clipboard_event_rx(&self) -> Option<mpsc::Receiver<DesktopClipboardEvent>> {
            self.clip_rx.lock().unwrap().take()
        }

        fn set_clipboard_policy(
            &self,
            mode: RdpClipboardMode,
            file_mode: RdpClipboardFileMode,
        ) -> CoreResult<()> {
            self.policy_calls.lock().unwrap().push((mode, file_mode));
            Ok(())
        }

        fn cancel_clipboard_transfer(&self) -> CoreResult<()> {
            *self.cancel_calls.lock().unwrap() += 1;
            Ok(())
        }

        fn type_clipboard_text(&self, text: String) -> CoreResult<()> {
            self.typed_calls.lock().unwrap().push(text);
            Ok(())
        }

        fn geometry(&self) -> DesktopGeometry {
            self.geometry
        }

        fn resize(&self, _geometry: DesktopGeometry) -> CoreResult<()> {
            Ok(())
        }

        fn send_input(&self, event: DesktopInputEvent) -> CoreResult<()> {
            self.inputs.lock().unwrap().push(event);
            Ok(())
        }

        fn take_frame_rx(&self) -> Option<mpsc::Receiver<DesktopFrameUpdate>> {
            self.frame_rx.lock().unwrap().take()
        }

        fn close(&self) -> CoreResult<()> {
            Ok(())
        }

        fn protocol_label(&self) -> &'static str {
            "RDP"
        }
    }

    fn setup_desktop_view(
        cx: &mut TestAppContext,
        status: DesktopClipboardStatus,
    ) -> (
        gpui_kit::AnyWindowHandle,
        gpui_kit::Entity<DesktopView>,
        Arc<MockDesktopTransport>,
        mpsc::Sender<DesktopClipboardEvent>,
        pipit_core::SessionId,
    ) {
        cx.update(gpui_kit::init);
        let registry = Arc::new(SessionRegistry::new());
        let (transport, frame_tx, clip_tx) = MockDesktopTransport::new(status);
        let sid = SessionId::new();
        let meta = SessionMetadata::new_desktop(sid, "test-rdp", "RDP");
        registry
            .register_desktop(meta, DesktopSessionHandle::new(transport.clone()))
            .unwrap();
        registry.set_state(sid, SessionState::Running).unwrap();
        let _ = frame_tx.try_send(DesktopFrameUpdate {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            format: DesktopFrameFormat::Bgra8,
            pixels: Bytes::from_static(&[0, 0, 0, 255]),
        });

        let (handle, view) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(900.0), px(600.0)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |_, cx| {
                    cx.new(|cx| {
                        let mut v = DesktopView::new(sid, registry.clone(), cx);
                        v.set_language(ResolvedLanguage::En, cx);
                        v
                    })
                },
            )
            .unwrap()
        });
        cx.run_until_parked();
        (handle, view, transport, clip_tx, sid)
    }

    #[gpui_kit::test]
    fn rdp_desktop_view_clipboard_badge_switch_and_type_clipboard(cx: &mut TestAppContext) {
        let initial = DesktopClipboardStatus {
            channel_state: DesktopClipboardChannelState::Ready,
            clipboard_mode: RdpClipboardMode::Bidirectional,
            clipboard_file_transfer: RdpClipboardFileMode::Bidirectional,
            map_cmd_clipboard_shortcuts: false,
            max_type_clipboard_chars: 4096,
            active_transfer: None,
        };
        let (handle, view, transport, _clip_tx, _sid) = setup_desktop_view(cx, initial);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |v, _| v.has_frame = true);
            window.render_frame(cx);
            assert!(window.find("rdp-clipboard-policy-button").visible());

            // Switch clipboard policy via quick switcher popover
            window.click("rdp-clipboard-policy-button", cx);
            window.render_frame(cx);
            window.click("rdp-clipboard-mode-local-to-remote", cx);
            window.render_frame(cx);
            assert_eq!(
                *transport.policy_calls.lock().unwrap(),
                vec![(
                    RdpClipboardMode::LocalToRemoteOnly,
                    RdpClipboardFileMode::LocalToRemoteOnly
                )]
            );
            assert_eq!(
                view.read(cx)
                    .clipboard_status
                    .as_ref()
                    .unwrap()
                    .clipboard_mode,
                RdpClipboardMode::LocalToRemoteOnly
            );

            // Trigger Type Clipboard reading GPUI clipboard plain text
            cx.write_to_clipboard(ClipboardItem::new_string("hello-rdp".to_string()));
            view.update(cx, |v, cx| v.handle_type_clipboard(cx));
            assert_eq!(
                *transport.typed_calls.lock().unwrap(),
                vec!["hello-rdp".to_string()]
            );

            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn rdp_desktop_view_transfer_progress_cancel_and_remote_policy_notice(cx: &mut TestAppContext) {
        let initial = DesktopClipboardStatus {
            channel_state: DesktopClipboardChannelState::Ready,
            clipboard_mode: RdpClipboardMode::Bidirectional,
            clipboard_file_transfer: RdpClipboardFileMode::Bidirectional,
            map_cmd_clipboard_shortcuts: false,
            max_type_clipboard_chars: 4096,
            active_transfer: None,
        };
        let (handle, view, transport, clip_tx, _sid) = setup_desktop_view(cx, initial);
        clip_tx
            .try_send(DesktopClipboardEvent::TransferUpdated(
                DesktopClipboardTransferState {
                    transfer_id: 7,
                    direction: DesktopClipboardDirection::LocalToRemote,
                    phase: DesktopClipboardTransferPhase::InProgress,
                    current_name: "archive.tar.gz".into(),
                    completed_files: 1,
                    total_files: 3,
                    transferred_bytes: 512 * 1024,
                    total_bytes: 2 * 1024 * 1024,
                    message: None,
                },
            ))
            .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("rdp-clipboard-transfer-strip").visible());
            view.update(cx, |v, cx| v.handle_cancel_transfer(cx));
            window.render_frame(cx);
            assert_eq!(*transport.cancel_calls.lock().unwrap(), 1);
            assert!(window.try_find("rdp-clipboard-transfer-strip").is_none());
        })
        .unwrap();

        clip_tx
            .try_send(DesktopClipboardEvent::StatusChanged(
                DesktopClipboardStatus {
                    channel_state: DesktopClipboardChannelState::UnavailableByRemotePolicy,
                    clipboard_mode: RdpClipboardMode::Bidirectional,
                    clipboard_file_transfer: RdpClipboardFileMode::Disabled,
                    map_cmd_clipboard_shortcuts: false,
                    max_type_clipboard_chars: 4096,
                    active_transfer: None,
                },
            ))
            .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("rdp-clipboard-notice-strip").visible());
            window.remove_window();
        })
        .unwrap();
    }

    #[cfg(target_os = "macos")]
    #[gpui_kit::test]
    fn rdp_desktop_view_macos_cmd_clipboard_mapping_is_opt_in(cx: &mut TestAppContext) {
        let initial = DesktopClipboardStatus {
            channel_state: DesktopClipboardChannelState::Ready,
            clipboard_mode: RdpClipboardMode::Bidirectional,
            clipboard_file_transfer: RdpClipboardFileMode::Disabled,
            map_cmd_clipboard_shortcuts: false,
            max_type_clipboard_chars: 4096,
            active_transfer: None,
        };
        let (handle, view, transport, clip_tx, _sid) = setup_desktop_view(cx, initial);

        let cmd_key = |k: &str| KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers {
                    platform: true,
                    ..Modifiers::default()
                },
                key: k.to_string(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        };

        cx.update_window(handle, |_, window, cx| {
            // Opt-in disabled: Cmd+V sends nothing
            view.update(cx, |v, cx: &mut Context<DesktopView>| {
                v.handle_key_down(&cmd_key("v"), window, cx);
            });
            assert!(transport.inputs.lock().unwrap().is_empty());
        })
        .unwrap();

        clip_tx
            .try_send(DesktopClipboardEvent::StatusChanged(
                DesktopClipboardStatus {
                    channel_state: DesktopClipboardChannelState::Ready,
                    clipboard_mode: RdpClipboardMode::Bidirectional,
                    clipboard_file_transfer: RdpClipboardFileMode::Disabled,
                    map_cmd_clipboard_shortcuts: true,
                    max_type_clipboard_chars: 4096,
                    active_transfer: None,
                },
            ))
            .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |v, cx: &mut Context<DesktopView>| {
                v.handle_key_down(&cmd_key("v"), window, cx);
            });
            assert_eq!(
                *transport.inputs.lock().unwrap(),
                vec![
                    DesktopInputEvent::Key {
                        scancode: 0x1D,
                        pressed: true
                    },
                    DesktopInputEvent::Key {
                        scancode: 0x2F,
                        pressed: true
                    },
                    DesktopInputEvent::Key {
                        scancode: 0x2F,
                        pressed: false
                    },
                    DesktopInputEvent::Key {
                        scancode: 0x1D,
                        pressed: false
                    },
                ]
            );
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn desktop_view_scroll_accumulates_fractional_pixels(cx: &mut TestAppContext) {
        let initial = DesktopClipboardStatus {
            channel_state: DesktopClipboardChannelState::Ready,
            clipboard_mode: RdpClipboardMode::Bidirectional,
            clipboard_file_transfer: RdpClipboardFileMode::Disabled,
            map_cmd_clipboard_shortcuts: false,
            max_type_clipboard_chars: 4096,
            active_transfer: None,
        };
        let (handle, view, transport, _clip_tx, _sid) = setup_desktop_view(cx, initial);
        let pixel_scroll = |dy: f32| gpui_kit::ScrollEvent {
            position: gpui_kit::point(px(100.0), px(100.0)),
            delta: gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.0), px(dy))),
            touch_phase: gpui_kit::TouchPhase::Moved,
            ..Default::default()
        };

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |v, cx: &mut Context<DesktopView>| {
                v.handle_scroll(&pixel_scroll(-6.0), window, cx);
                v.handle_scroll(&pixel_scroll(-6.0), window, cx);
                v.handle_scroll(&pixel_scroll(-6.0), window, cx);
            });
            assert_eq!(
                *transport.inputs.lock().unwrap(),
                vec![DesktopInputEvent::PointerScroll {
                    delta_x: 0,
                    delta_y: -1,
                }]
            );
            window.remove_window();
        })
        .unwrap();
    }
}
