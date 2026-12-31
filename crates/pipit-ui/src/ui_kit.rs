//! Shared pure-Rust UI safety utilities and consistent GPUI layout primitives.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{ButtonVariant, ButtonVariants};
use pipit_ui_controls::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pipit_core::ResolvedLanguage;

use crate::actions::ui_mono_font;
use crate::design_tokens::{
    CONTROL_HEIGHT_PRIMARY_PX, MODAL_WIDTH_MD_PX, PROGRESS_BAR_HEIGHT_PX, SPACE_1, SPACE_2,
    SPACE_3, SPACE_4, SPACE_8, environment_colors, protocol_badge_colors,
};
use crate::i18n::tr;
use crate::smooth_scroll::SmoothScrollExt;
use crate::ui_theme::UiSemanticPalette;

/// Start a fresh secret entry, discarding its mask, preedit and edit history too.
pub(crate) fn reset_secret_input(
    input: &Entity<InputState>,
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    input.update(cx, |state, cx| {
        *state = InputState::new(window, cx)
            .placeholder(placeholder)
            .masked(true);
    });
}

pub(crate) fn vault_setup_password_placeholder(lang: ResolvedLanguage) -> &'static str {
    tr(
        lang,
        "Enter Master Password (min 6 chars)",
        "输入主密码（至少 6 位）",
    )
}

pub(crate) fn vault_setup_confirm_placeholder(lang: ResolvedLanguage) -> &'static str {
    tr(lang, "Confirm Master Password", "确认主密码")
}

/// Shared "Set Master Password" dialog used by the Hosts list, Cloud Sync, and Workspace Security.
#[allow(clippy::too_many_arguments)]
pub(crate) fn vault_setup_dialog_shell(
    scroll_id: impl Into<ElementId>,
    viewport: Size<Pixels>,
    lang: ResolvedLanguage,
    palette: &UiSemanticPalette,
    password_input: &Entity<InputState>,
    confirm_input: &Entity<InputState>,
    error: Option<&str>,
    busy: bool,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_submit: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let password_val = password_input.read(cx).value();
    let confirm_val = confirm_input.read(cx).value();
    let passwords_match = !confirm_val.is_empty() && password_val == confirm_val;
    let passwords_mismatch = !confirm_val.is_empty() && password_val != confirm_val;
    let icon_fg = palette.accent_ink(palette.card.blend(palette.accent_soft));

    let header = h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap(px(SPACE_3))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(30.0))
                        .rounded(palette.radius_control())
                        .bg(palette.accent_soft)
                        .border_1()
                        .border_color(palette.accent_line)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(LucideIcon::ShieldCheck)
                                .xsmall()
                                .text_color(icon_fg),
                        ),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(1.0))
                        .child(modal_header_title(
                            tr(lang, "Set Master Password", "设置主密码"),
                            palette,
                        ))
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(palette.text_muted)
                                .child(tr(
                                    lang,
                                    "Protected with Argon2id + AES-256-GCM envelope encryption.",
                                    "采用 Argon2id + AES-256-GCM 信封加密保护本地保险库。",
                                )),
                        ),
                ),
        )
        .child(
            Button::new("vault-setup-close")
                .ghost()
                .xsmall()
                .disabled(busy)
                .icon(Icon::new(IconName::Close).xsmall())
                .accessibility_label(tr(lang, "Close", "关闭"))
                .on_click(on_close),
        );

    let body = v_flex()
        .w_full()
        .min_w_0()
        .gap(px(SPACE_3))
        .child(
            h_flex()
                .id("vault-setup-why")
                .w_full()
                .min_w_0()
                .px(px(10.0))
                .py(px(9.0))
                .gap(px(SPACE_2))
                .items_start()
                .rounded(palette.radius_control())
                .bg(palette.info_bg)
                .border_1()
                .border_color(palette.info_fg.opacity(0.25))
                .child(
                    div()
                        .flex_shrink_0()
                        .pt(px(2.0))
                        .child(Icon::new(LucideIcon::Info).xsmall().text_color(palette.info_fg)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.info_fg)
                                .child(tr(
                                    lang,
                                    "Why set a Master Password?",
                                    "为什么要设置主密码？",
                                )),
                        )
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .line_height(palette.style.line_height(17.5))
                                .text_color(palette.text_secondary)
                                .child(tr(
                                    lang,
                                    "Your Master Password encrypts saved host connections, passwords & keys, cloud sync credentials, snippets, and notes locally on this device. It stays on this device, is never uploaded, and is required before enabling cloud sync.",
                                    "主密码用于将主机连接信息、登录密码与私钥、云同步凭据、快捷片段和笔记加密存储在本地保险库中。主密码仅保存在本机、不会上传云端，也是启用云同步的前提。",
                                )),
                        ),
                )
                .test_support(),
        )
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(SPACE_1))
                .child(
                    div()
                        .text_size(palette.font_caption())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .child(tr(lang, "Master Password", "主密码")),
                )
                .child(
                    form_input(password_input, palette)
                        .id("vault-setup-password")
                        .mask_toggle()
                        .disabled(busy),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(SPACE_1))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_secondary)
                                .child(tr(lang, "Confirm Master Password", "确认主密码")),
                        )
                        .when(passwords_match, |row| {
                            row.child(
                                div()
                                    .text_size(palette.font_micro())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.success_fg)
                                    .child(tr(lang, "Matches", "两次输入一致")),
                            )
                        })
                        .when(passwords_mismatch, |row| {
                            row.child(
                                div()
                                    .text_size(palette.font_micro())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.danger_fg)
                                    .child(tr(lang, "Mismatch", "两次输入不一致")),
                            )
                        }),
                )
                .child(
                    form_input(confirm_input, palette)
                        .id("vault-setup-confirm")
                        .mask_toggle()
                        .disabled(busy),
                ),
        )
        .when_some(error.map(str::to_owned), |col, msg| {
            col.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(palette.font_caption())
                    .text_color(palette.danger_fg)
                    .child(
                        Icon::new(LucideIcon::CircleAlert)
                            .size(px(13.0))
                            .flex_shrink_0(),
                    )
                    .child(div().flex_1().min_w_0().child(msg)),
            )
        });

    let footer = h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap(px(SPACE_2))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(palette.font_caption())
                .text_color(palette.text_muted)
                .child(tr(
                    lang,
                    "Min 6 chars; 12+ mixed recommended.",
                    "至少 6 位，建议 12 位以上组合。",
                )),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .gap(px(SPACE_2))
                .child(
                    Button::new("vault-setup-cancel")
                        .ghost()
                        .small()
                        .disabled(busy)
                        .label(tr(lang, "Cancel", "取消"))
                        .on_click(on_cancel),
                )
                .child(
                    Button::new("vault-setup-submit")
                        .primary()
                        .small()
                        .loading(busy)
                        .disabled(busy)
                        .label(tr(lang, "Set Master Password", "设置密码"))
                        .on_click(on_submit),
                ),
        )
        .into_any_element();

    modal_shell(
        scroll_id,
        px(MODAL_WIDTH_MD_PX),
        viewport,
        palette,
        header,
        body,
        Some(footer),
    )
}

/// Strip ANSI / VT100 escape sequences (CSI, OSC, DCS/APC/PM/SOS, and 2-byte ESC sequences)
/// while preserving UTF-8 text, `\n`, and `\t`.
pub fn strip_ansi_escapes(input: &str) -> String {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Ground,
        Esc,
        Csi,
        Osc,
        OscEsc,
        StringSeq,
        StringSeqEsc,
        Charset,
    }

    let mut out = String::with_capacity(input.len());
    let mut state = State::Ground;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match state {
            State::Ground => match ch {
                '\x1b' => state = State::Esc,
                '\r' => {
                    // Normalize CRLF -> LF and drop standalone CR overwrites.
                    if chars.peek() != Some(&'\n') {
                        // Ignore bare carriage returns used by terminal progress redraws.
                    }
                }
                '\n' | '\t' => out.push(ch),
                c if c.is_control() => {
                    // Drop stray non-printable control characters (BEL, BS, etc.).
                }
                c => out.push(c),
            },
            State::Esc => match ch {
                '[' => state = State::Csi,
                ']' => state = State::Osc,
                'P' | '_' | '^' | 'X' => state = State::StringSeq,
                '(' | ')' | '*' | '+' | '-' | '.' | '/' => state = State::Charset,
                _ => state = State::Ground,
            },
            State::Csi => {
                // CSI parameter/intermediate bytes are 0x20..=0x3F; final byte is 0x40..=0x7E.
                if ('\x40'..='\x7e').contains(&ch) {
                    state = State::Ground;
                }
            }
            State::Osc => match ch {
                '\x07' => state = State::Ground,
                '\x1b' => state = State::OscEsc,
                _ => {}
            },
            State::OscEsc => {
                if ch == '\\' {
                    state = State::Ground;
                } else if ch != '\x1b' {
                    state = State::Osc;
                }
            }
            State::StringSeq => {
                if ch == '\x1b' {
                    state = State::StringSeqEsc;
                }
            }
            State::StringSeqEsc => {
                if ch == '\\' {
                    state = State::Ground;
                } else if ch != '\x1b' {
                    state = State::StringSeq;
                }
            }
            State::Charset => {
                state = State::Ground;
            }
        }
    }

    out
}

/// Clamp a floating popup / context-menu origin `(x, y)` inside `(viewport_w, viewport_h)`
/// with a uniform edge `margin`. If the popup is larger than the viewport minus margins,
/// falls back cleanly to `margin`.
pub fn clamp_popup_origin(
    click: (f32, f32),
    popup: (f32, f32),
    viewport: (f32, f32),
    margin: f32,
) -> (f32, f32) {
    let m = margin.max(0.0);
    let max_x = (viewport.0 - popup.0 - m).max(m);
    let max_y = (viewport.1 - popup.1 - m).max(m);
    (click.0.clamp(m, max_x), click.1.clamp(m, max_y))
}

/// Flex-safe single-line truncating text container (`flex_1().min_w_0().overflow_hidden().whitespace_nowrap().truncate()`).
pub fn truncate_text(text: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .truncate()
        .child(text.into())
}

pub(crate) fn workspace_page_title(
    title: impl Into<SharedString>,
    palette: &UiSemanticPalette,
) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(palette.font_title())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.text_primary)
        .child(title.into())
}

/// Standardized modal dialog shell with bounded height, pinned header/footer, and scrollable body.
#[allow(clippy::too_many_arguments)]
pub fn modal_shell(
    scroll_id: impl Into<ElementId>,
    width: Pixels,
    viewport: Size<Pixels>,
    palette: &UiSemanticPalette,
    header: impl IntoElement,
    body: impl IntoElement,
    footer: Option<AnyElement>,
) -> Div {
    let scroll_id: ElementId = scroll_id.into();
    let max_w = px((f32::from(viewport.width) - SPACE_8).max(280.0));
    let max_h = px((f32::from(viewport.height) - SPACE_4 * 3.0).max(220.0));

    let mut shell = v_flex()
        .w(width)
        .max_w(max_w)
        .max_h(max_h)
        .overflow_hidden()
        .rounded(palette.radius_sheet())
        .bg(palette.canvas)
        .border_1()
        .border_color(palette.border_subtle)
        .shadow_lg()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex_shrink_0()
                .w_full()
                .px(px(SPACE_4))
                .py(px(SPACE_3))
                .border_b_1()
                .border_color(palette.border_hairline)
                .child(header),
        )
        .child(
            v_flex()
                .id(scroll_id.clone())
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .overflow_x_hidden()
                .px(px(SPACE_4))
                .py(px(SPACE_3))
                .gap(px(SPACE_3))
                .child(body)
                .smooth_y_scroll(scroll_id),
        );

    if let Some(footer_el) = footer {
        shell = shell.child(
            div()
                .flex_shrink_0()
                .w_full()
                .px(px(SPACE_4))
                .py(px(SPACE_3))
                .border_t_1()
                .border_color(palette.border_hairline)
                .child(footer_el),
        );
    }

    shell
}

/// Visual tone for a themed confirmation dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfirmTone {
    Primary,
    Warning,
    Danger,
}

/// Content shared by the workspace shell and Preferences confirmation dialogs.
#[derive(Debug, Clone)]
pub(crate) struct ConfirmAction {
    pub(crate) title: SharedString,
    pub(crate) message: Option<SharedString>,
    pub(crate) code: Option<SharedString>,
    pub(crate) confirm_label: SharedString,
    pub(crate) tone: ConfirmTone,
    pub(crate) allow_disable_close_confirmation: bool,
}

impl ConfirmAction {
    pub(crate) fn new(
        title: impl Into<SharedString>,
        confirm_label: impl Into<SharedString>,
        tone: ConfirmTone,
    ) -> Self {
        Self {
            title: title.into(),
            message: None,
            code: None,
            confirm_label: confirm_label.into(),
            tone,
            allow_disable_close_confirmation: false,
        }
    }

    pub(crate) fn message(mut self, message: impl Into<SharedString>) -> Self {
        self.message = Some(message.into());
        self
    }

    pub(crate) fn code(mut self, code: impl Into<SharedString>) -> Self {
        self.code = Some(code.into());
        self
    }

    pub(crate) fn allow_disable_close_confirmation(mut self) -> Self {
        self.allow_disable_close_confirmation = true;
        self
    }
}

/// Render the standard themed confirmation dialog header and body.
pub(crate) fn confirm_dialog_shell(
    scroll_id: impl Into<ElementId>,
    viewport: Size<Pixels>,
    palette: &UiSemanticPalette,
    action: &ConfirmAction,
    footer: AnyElement,
) -> Div {
    let (icon, icon_bg, icon_fg) = match action.tone {
        ConfirmTone::Primary => (
            LucideIcon::Info,
            palette.accent_soft,
            palette.accent_ink(palette.accent_soft),
        ),
        ConfirmTone::Warning => (
            LucideIcon::TriangleAlert,
            palette.warning_bg,
            palette.warning_fg,
        ),
        ConfirmTone::Danger => (
            LucideIcon::TriangleAlert,
            palette.danger_bg,
            palette.danger_fg,
        ),
    };

    let header = h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap(px(SPACE_2))
        .child(
            div()
                .flex_shrink_0()
                .size(px(22.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(palette.radius_badge())
                .bg(icon_bg)
                .child(Icon::new(icon).xsmall().text_color(icon_fg)),
        )
        .child(modal_header_title(action.title.clone(), palette));

    let mut body = v_flex().w_full().min_w_0().gap(px(SPACE_2));
    if let Some(message) = action.message.as_ref() {
        body = body.child(
            div()
                .w_full()
                .min_w_0()
                .text_size(palette.font_item())
                .line_height(palette.style.line_height(18.0))
                .text_color(palette.text_secondary)
                .child(message.clone()),
        );
    }
    if let Some(code) = action.code.as_ref() {
        body = body.child(
            v_flex()
                .id("confirm-dialog-code-scroll")
                .w_full()
                .min_w_0()
                .max_h(px(132.0))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .p(px(SPACE_2))
                .rounded(palette.radius_control())
                .bg(palette.card)
                .font_family(ui_mono_font())
                .text_size(palette.font_caption())
                .line_height(palette.style.line_height(17.5))
                .text_color(palette.text_primary)
                .child(code.clone())
                .smooth_y_scroll("confirm-dialog-code-scroll"),
        );
    }

    modal_shell(
        scroll_id,
        px(MODAL_WIDTH_MD_PX),
        viewport,
        palette,
        header,
        body,
        Some(footer),
    )
}

/// Elevated setting card styled from `UiSemanticPalette`.
pub fn setting_card(palette: &UiSemanticPalette) -> Div {
    surface_card(palette)
        .w_full()
        .p(px(SPACE_4))
        .gap(px(SPACE_3))
}

/// Inset grouped card with flush rows and hairline dividers.
pub fn inset_group_card(palette: &UiSemanticPalette) -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded(palette.radius_card())
        .bg(palette.card)
        .when(palette.card == palette.canvas, |card| {
            card.border_1().border_color(palette.border_hairline)
        })
}

/// Hairline `1px` internal horizontal divider between rows inside an `inset_group_card`.
pub fn inset_group_divider(palette: &UiSemanticPalette) -> Div {
    div()
        .w_full()
        .px(palette.style.inset_row_px())
        .child(
            div()
                .w_full()
                .h(px(1.0))
                .bg(palette.border_hairline.opacity(0.65)),
        )
}

/// Compact segmented control container with a recessed well so the active option clearly elevates.
pub fn segmented_shell(palette: &UiSemanticPalette) -> Div {
    h_flex()
        .flex_shrink_0()
        .items_center()
        .p(px(2.0))
        .gap(px(2.0))
        .rounded(palette.radius_control())
        .bg(palette.bg_2)
}

/// Interactive option inside a `segmented_shell`, visually distinct from primary action buttons.
pub fn segmented_option(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    palette: &UiSemanticPalette,
) -> Stateful<Div> {
    segmented_option_with_state(id, label, active, false, palette)
}

/// Interactive option inside a `segmented_shell` with optional disabled state.
pub fn segmented_option_with_state(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    disabled: bool,
    palette: &UiSemanticPalette,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    let active_surface = if palette.is_dark {
        palette.hover
    } else {
        palette.card
    };
    let hover_bg = palette.hover.opacity(if palette.is_dark { 0.65 } else { 0.75 });
    let mut opt = h_flex()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .h(palette.style.control_h_sm() - px(4.0))
        .px(px(SPACE_2))
        .rounded(palette.radius_control_inner())
        .items_center()
        .justify_center()
        .text_size(palette.font_item())
        .whitespace_nowrap()
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .bg(if active {
            active_surface
        } else {
            transparent_black()
        })
        .text_color(if active {
            palette.text_primary
        } else {
            palette.text_secondary
        })
        .when(active && !palette.is_dark, |el| el.shadow_xs())
        .child(label);

    if disabled {
        opt = opt.cursor_default().opacity(0.5);
    } else {
        opt = opt
            .cursor_pointer()
            .hover(move |s| if active { s } else { s.bg(hover_bg) });
    }
    opt
}

/// Subtle uppercase/section group header placed directly above an `inset_group_card`.
pub fn setting_group_title(title: &str, palette: &UiSemanticPalette) -> Div {
    div()
        .w_full()
        .px(px(SPACE_1))
        .pb(px(SPACE_1))
        .text_size(palette.font_caption())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.text_secondary)
        .child(title.to_string())
}

/// A protocol label with its semantic tint and polarity-specific ink.
pub fn protocol_badge(protocol_label: &str, palette: &UiSemanticPalette) -> Div {
    let colors = protocol_badge_colors(protocol_label, palette.is_dark);
    badge_label(protocol_label.to_ascii_uppercase(), palette)
        .bg(colors.bg)
        .text_color(colors.fg)
        .font_family(ui_mono_font())
        .font_weight(FontWeight::SEMIBOLD)
}

/// Elevated card surface. Callers can provide their own padding and interaction.
pub fn surface_card(palette: &UiSemanticPalette) -> Div {
    v_flex()
        .min_w_0()
        .overflow_hidden()
        .rounded(palette.radius_card())
        .bg(palette.card)
        .when(palette.card == palette.canvas, |card| {
            card.border_1().border_color(palette.border_hairline)
        })
        .shadow_sm()
}

/// Shared floating menu / popover surface matching context menus across the app.
pub(crate) fn menu_card(palette: &UiSemanticPalette) -> Div {
    v_flex()
        .p(px(5.0))
        .gap(px(1.0))
        .rounded(palette.radius_control())
        .bg(palette.popover)
        .border_1()
        .border_color(palette.border_subtle)
        .shadow_lg()
        .occlude()
}

/// Thin horizontal divider separating groups inside a `menu_card`.
pub(crate) fn menu_divider(palette: &UiSemanticPalette) -> AnyElement {
    div()
        .w_full()
        .px(px(6.0))
        .py(px(3.0))
        .child(div().w_full().h(px(1.0)).bg(palette.border_hairline))
        .into_any_element()
}

/// Unified header row (leading mark + truncated semibold title + bottom divider) for `menu_card`.
pub(crate) fn menu_header(
    mark: AnyElement,
    title: impl Into<SharedString>,
    palette: &UiSemanticPalette,
) -> AnyElement {
    v_flex()
        .w_full()
        .gap(px(4.0))
        .pb(px(3.0))
        .child(
            h_flex()
                .w_full()
                .px(px(8.0))
                .py(px(4.0))
                .gap(px(7.0))
                .items_center()
                .child(
                    div()
                        .w(px(14.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .child(mark),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .truncate()
                        .text_size(palette.font_caption())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_secondary)
                        .child(title.into()),
                ),
        )
        .child(div().w_full().h(px(1.0)).bg(palette.border_hairline))
        .into_any_element()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusChip {
    Neutral,
    Ok,
    Warn,
    Error,
    Accent,
}

pub fn status_chip(
    label: impl Into<SharedString>,
    status: StatusChip,
    p: &UiSemanticPalette,
) -> Div {
    let (fill, ink) = match status {
        StatusChip::Neutral => (p.bg_4, p.text_secondary),
        StatusChip::Ok => (p.success_bg, p.success_fg),
        StatusChip::Warn => (p.warning_bg, p.warning_fg),
        StatusChip::Error => (p.danger_bg, p.danger_fg),
        StatusChip::Accent => {
            let accent_ink = p.accent_ink(p.card.blend(p.accent_soft));
            (p.accent_soft, accent_ink)
        }
    };
    badge_label(label, p)
        .px(px(SPACE_2))
        .py(px(2.0))
        .text_size(p.font_micro())
        .bg(fill)
        .text_color(ink)
}

pub fn env_badge(label: &str, p: &UiSemanticPalette) -> Div {
    let Some(colors) = environment_colors(label, p.is_dark) else {
        return badge_label(label.to_owned(), p)
            .bg(p.bg_4)
            .text_color(p.text_secondary);
    };
    badge_label(label.to_owned(), p)
        .bg(colors.edge.opacity(0.12))
        .text_color(colors.foreground)
}

pub fn kbd_cap(label: impl Into<SharedString>, on_primary: bool, p: &UiSemanticPalette) -> Div {
    let (fill, ink, border) = if on_primary {
        (p.accent_hover, p.accent_fg, p.accent_fg.opacity(0.40))
    } else {
        (p.bg_4, p.text_secondary, p.border_hairline)
    };
    badge_label(label, p)
        .font_family(ui_mono_font())
        .bg(fill)
        .text_color(ink)
        .border_1()
        .border_color(border)
}

fn badge_label(label: impl Into<SharedString>, p: &UiSemanticPalette) -> Div {
    h_flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .px(px(SPACE_1))
        .py(px(2.0))
        .rounded(p.radius_badge())
        .text_size(p.font_micro())
        .whitespace_nowrap()
        .child(label.into())
}

pub fn filter_pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    palette: &UiSemanticPalette,
) -> Stateful<Div> {
    let hover_bg = palette.hover;
    let label: SharedString = label.into();
    h_flex()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .h(palette.style.control_h_sm())
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .px(px(10.0))
        .rounded(palette.radius_control())
        .bg(if active {
            palette.text_primary
        } else {
            palette.bg_2
        })
        .text_color(if active {
            palette.bg_0
        } else {
            palette.text_secondary
        })
        .text_size(palette.font_item())
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |style| {
            if active {
                style
            } else {
                style.bg(hover_bg)
            }
        })
        .child(label)
}

pub fn section_header_rule(label: &str, count: usize, p: &UiSemanticPalette) -> Div {
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap(px(SPACE_2))
        .text_size(p.font_caption())
        .text_color(p.text_secondary)
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(label.to_uppercase()),
        )
        .child(
            div()
                .flex_shrink_0()
                .font_family(ui_mono_font())
                .child(count.to_string()),
        )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressTone {
    Default,
    Ok,
    Warn,
    Error,
}

pub fn progress_bar(fraction: f32, tone: ProgressTone, p: &UiSemanticPalette) -> Div {
    let fill = match tone {
        ProgressTone::Default => linear_gradient(
            90.0,
            linear_color_stop(p.accent, 0.0),
            linear_color_stop(p.accent_secondary, 1.0),
        ),
        ProgressTone::Ok => p.success_dot.into(),
        ProgressTone::Warn => p.warning_fg.into(),
        ProgressTone::Error => p.danger_dot.into(),
    };
    let fraction = if fraction.is_nan() {
        0.0
    } else {
        fraction.clamp(0.0, 1.0)
    };
    div()
        .w_full()
        .h(px(PROGRESS_BAR_HEIGHT_PX))
        .rounded(p.radius_badge())
        .bg(p.bg_4)
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(relative(fraction))
                .rounded(p.radius_badge())
                .bg(fill),
        )
}

pub fn avatar_badge(initials: impl Into<SharedString>, size: Pixels, p: &UiSemanticPalette) -> Div {
    h_flex()
        .items_center()
        .justify_center()
        .size(size)
        .flex_shrink_0()
        .rounded(p.radius_control())
        .bg(p.bg_4)
        .font_family(ui_mono_font())
        .font_weight(FontWeight::BOLD)
        .text_size(p.font_item())
        .text_color(p.text_secondary)
        .child(div().truncate().whitespace_nowrap().child(initials.into()))
}

/// Standard action geometry with GPUI button semantics and theme-backed variants.
pub fn action_button(id: impl Into<ElementId>, variant: ButtonVariant) -> Button {
    Button::new(id)
        .with_variant(variant)
        .with_size(px(CONTROL_HEIGHT_PRIMARY_PX))
}

/// Unified theme-accent primary creation button for Hosts, Notes, and Snippets.
pub fn library_create_button(
    id: impl Into<ElementId>,
    palette: &UiSemanticPalette,
    _cx: &App,
) -> Button {
    Button::new(id)
        .primary()
        .small()
        .rounded(palette.radius_control())
}

/// Standardized modal header typography for consistent dialog titles.
pub fn modal_header_title(title: impl Into<SharedString>, palette: &UiSemanticPalette) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(palette.font_subtitle())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.text_primary)
        .child(title.into())
}

/// Responsive setting row: renders label/description + compact control inline when `stacked == false`,
/// or stacks label above wide/multi-button controls when `stacked == true` so controls never clip at 720px.
pub fn setting_row(
    label: &str,
    desc: &str,
    palette: &UiSemanticPalette,
    stacked: bool,
    control: impl IntoElement,
) -> AnyElement {
    let mut label_col = v_flex().min_w_0().gap(px(2.0)).child(
        div()
            .w_full()
            .min_w_0()
            .text_size(palette.font_item())
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text_primary)
            .child(label.to_string()),
    );
    if !desc.is_empty() {
        label_col = label_col.child(
            div()
                .w_full()
                .min_w_0()
                .text_size(palette.font_caption())
                .text_color(palette.text_muted)
                .child(desc.to_string()),
        );
    }

    if stacked {
        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_2))
            .child(label_col)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(control),
            )
            .into_any_element()
    } else {
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(px(SPACE_3))
            .child(label_col.flex_1())
            .child(div().flex_shrink_0().child(control))
            .into_any_element()
    }
}

/// Uniform centered numeric stepper control (`−` | centered value | `+`).
pub fn stepper<F1, F2>(
    id_prefix: &'static str,
    value_text: impl Into<SharedString>,
    dec_label: impl Into<SharedString>,
    inc_label: impl Into<SharedString>,
    palette: &UiSemanticPalette,
    on_dec: F1,
    on_inc: F2,
) -> Div
where
    F1: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    F2: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
{
    stepper_bounded(
        id_prefix, value_text, dec_label, inc_label, false, false, palette, on_dec, on_inc,
    )
}

/// Numeric stepper with explicit boundary disabled states and Lucide icons.
pub fn stepper_bounded<F1, F2>(
    id_prefix: &'static str,
    value_text: impl Into<SharedString>,
    dec_label: impl Into<SharedString>,
    inc_label: impl Into<SharedString>,
    dec_disabled: bool,
    inc_disabled: bool,
    palette: &UiSemanticPalette,
    on_dec: F1,
    on_inc: F2,
) -> Div
where
    F1: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    F2: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
{
    let min_val_w = px((76.0 * palette.style.font_scale.max(1.0)).round());
    h_flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(SPACE_1))
        .child(stepper_button(
            (id_prefix, 0usize),
            LucideIcon::Minus,
            dec_label,
            dec_disabled,
            palette,
            on_dec,
        ))
        .child(
            div()
                .h(palette.style.control_h_sm())
                .min_w(min_val_w)
                .px(px(SPACE_2))
                .rounded(palette.radius_control())
                .bg(palette.card)
                .border_1()
                .border_color(palette.border_subtle)
                .flex()
                .items_center()
                .justify_center()
                .text_size(palette.font_item())
                .font_family(ui_mono_font())
                .font_weight(FontWeight::MEDIUM)
                .text_center()
                .whitespace_nowrap()
                .text_color(palette.text_primary)
                .child(value_text.into()),
        )
        .child(stepper_button(
            (id_prefix, 1usize),
            LucideIcon::Plus,
            inc_label,
            inc_disabled,
            palette,
            on_inc,
        ))
}

/// Shared square icon button used by numeric steppers throughout Preferences.
pub fn stepper_button<F>(
    id: impl Into<ElementId>,
    icon: LucideIcon,
    accessibility_label: impl Into<SharedString>,
    disabled: bool,
    palette: &UiSemanticPalette,
    on_click: F,
) -> Button
where
    F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
{
    Button::new(id)
        .small()
        .outline()
        .h(palette.style.control_h_sm())
        .w(palette.style.control_h_sm())
        .rounded(palette.radius_control())
        .disabled(disabled)
        .icon(Icon::new(icon).xsmall())
        .accessibility_label(accessibility_label)
        .on_click(on_click)
}

/// Uniform `Size::Small` (24px) form input so `.mask_toggle()` and labels align cleanly.
pub fn small_input(state: &Entity<InputState>) -> Input {
    Input::new(state).small()
}

pub(crate) fn form_input(state: &Entity<InputState>, palette: &UiSemanticPalette) -> Input {
    Input::new(state)
        .appearance(false)
        .bordered(false)
        .w_full()
        .h(palette.style.control_h_sm())
        .px(px(10.0))
        .py_0()
        .text_size(palette.font_item())
        .text_color(palette.text_primary)
        .bg(palette.card)
        .border_1()
        .border_color(palette.border_subtle)
        .rounded(palette.radius_control())
}

/// Uniform `Size::Small` compact toggle switch for settings and modal forms.
pub fn small_switch(id: impl Into<ElementId>) -> Switch {
    Switch::new(id).small()
}

#[cfg(test)]
mod tests {
    use super::{clamp_popup_origin, strip_ansi_escapes};

    #[test]
    fn strip_ansi_escapes_handles_csi_osc_and_utf8() {
        let raw = "\x1b[2J\x1b[H\x1b]0;shell title\x07\x1b[32mOK\x1b[0m: 连接成功\r\n\x1b]8;;https://example.com\x1b\\Link\x1b]8;;\x1b\\\n\tTab\x1b(B!";
        let cleaned = strip_ansi_escapes(raw);
        assert_eq!(cleaned, "OK: 连接成功\nLink\n\tTab!");
        assert!(!cleaned.contains('\x1b'));
        assert!(!cleaned.contains('\x07'));
    }

    #[test]
    fn strip_ansi_escapes_handles_dcs_and_plain_text() {
        let plain = "Hello, 世界 🚀\nLine 2";
        assert_eq!(strip_ansi_escapes(plain), plain);

        let dcs = "before\x1bP1$r0m\x1b\\after";
        assert_eq!(strip_ansi_escapes(dcs), "beforeafter");
    }

    #[test]
    fn clamp_popup_origin_respects_all_four_edges() {
        let viewport = (720.0, 480.0);
        let popup = (200.0, 180.0);
        let margin = 8.0;

        // Bottom-right overflow
        let (x, y) = clamp_popup_origin((690.0, 450.0), popup, viewport, margin);
        assert!(x >= margin && x + popup.0 <= viewport.0 - margin);
        assert!(y >= margin && y + popup.1 <= viewport.1 - margin);
        assert_eq!((x, y), (512.0, 292.0));

        // Top-left underflow
        let (x, y) = clamp_popup_origin((-10.0, 2.0), popup, viewport, margin);
        assert_eq!((x, y), (8.0, 8.0));

        // Interior pass-through
        let (x, y) = clamp_popup_origin((120.0, 90.0), popup, viewport, margin);
        assert_eq!((x, y), (120.0, 90.0));

        // Right-only overflow
        let (x, y) = clamp_popup_origin((650.0, 100.0), popup, viewport, margin);
        assert_eq!((x, y), (512.0, 100.0));

        // Bottom-only overflow
        let (x, y) = clamp_popup_origin((100.0, 420.0), popup, viewport, margin);
        assert_eq!((x, y), (100.0, 292.0));

        // Oversized popup falls back to margin
        let (x, y) = clamp_popup_origin((300.0, 300.0), (900.0, 700.0), viewport, margin);
        assert_eq!((x, y), (8.0, 8.0));
    }
}
