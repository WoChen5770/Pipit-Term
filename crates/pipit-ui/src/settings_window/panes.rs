use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::select::Select;
use gpui_kit::component::{Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    AppLanguage, AppSettings, AppearanceMode, BellMode, CornerStyle, HighlightRule,
    MiddleClickAction, OptionAsMeta, ResolvedLanguage, RgbColor, RightClickAction, SecretText,
    SidebarMode, TerminalCursorStyle, UiDensity, VaultStatus,
};
use pipit_terminal::HighlightMatcher;
use uuid::Uuid;

use super::icons::SettingsIcon;
use super::search::SettingItem;
use super::{BannerTone, SettingsSection, SettingsWindow};
use crate::actions::{shortcut_label, ui_mono_font};
use crate::design_tokens::{
    ACCENT_PRESETS, FONT_CAPTION_PX, FONT_ITEM_PX, FONT_MICRO_PX, PREFS_SIDEBAR_WIDTH_PX, SPACE_1,
    SPACE_2, SPACE_3, SPACE_6,
};
use crate::i18n::{
    app_language_label, appearance_mode_label, bell_mode_label, corner_style_label,
    cursor_style_label, density_label, middle_click_label, right_click_label, sidebar_mode_label,
    tr,
};
use crate::ui_kit::{
    StatusChip, inset_group_card, inset_group_divider, kbd_cap, modal_shell, segmented_option,
    segmented_shell, setting_group_title, setting_row, small_input, small_switch, status_chip,
    stepper, truncate_text,
};
use crate::ui_theme::UiSemanticPalette;

/// Maximum reading width for any pane header/summary column.
const PANE_MAX_WIDTH_PX: f32 = 760.0;

/// Minimum height for a theme preview card so the multiline preview never clips.
const THEME_PREVIEW_MIN_H_PX: f32 = 78.0;

fn rgb_hex(c: RgbColor) -> Rgba {
    rgb(c.to_u32())
}

fn password_strength_score(pw: &str) -> u8 {
    if pw.is_empty() {
        return 0;
    }
    let len = pw.chars().count();
    let has_upper = pw.chars().any(|c| c.is_uppercase());
    let has_lower = pw.chars().any(|c| c.is_lowercase());
    let has_digit = pw.chars().any(|c| c.is_ascii_digit());
    let has_symbol = pw.chars().any(|c| !c.is_alphanumeric());
    let variety = [has_upper, has_lower, has_digit, has_symbol]
        .into_iter()
        .filter(|&b| b)
        .count();
    if len >= 12 && variety >= 3 {
        4
    } else if len >= 8 && variety >= 2 {
        3
    } else if len >= 6 {
        2
    } else {
        1
    }
}

fn localize_vault_error(err: &pipit_vault::VaultError, lang: ResolvedLanguage) -> String {
    match err {
        pipit_vault::VaultError::InvalidPassword => tr(
            lang,
            "Current master password is incorrect.",
            "当前主密码不正确。",
        )
        .into(),
        pipit_vault::VaultError::Locked => tr(
            lang,
            "Vault is locked. Unlock it first.",
            "保险库已锁定，请先解锁。",
        )
        .into(),
        pipit_vault::VaultError::BiometricUnavailable => tr(
            lang,
            "Biometric verification failed or is unavailable.",
            "生物识别验证失败或当前设备不可用。",
        )
        .into(),
        pipit_vault::VaultError::Canceled => tr(lang, "Operation canceled.", "操作已取消。").into(),
        other => format!(
            "{}: {other}",
            tr(lang, "Vault operation failed", "保险库操作失败")
        ),
    }
}

pub(super) fn section_header(
    title: &str,
    subtitle: &str,
    palette: &UiSemanticPalette,
) -> impl IntoElement {
    v_flex()
        .w_full()
        .max_w(px(PANE_MAX_WIDTH_PX))
        .min_w_0()
        .gap(px(SPACE_1))
        .pb(px(SPACE_1))
        .child(
            div()
                .text_size(palette.font_page_title())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child(title.to_string()),
        )
        .child(
            truncate_text(subtitle.to_string())
                .text_size(palette.font_item())
                .text_color(palette.text_muted),
        )
}

impl SettingsWindow {
    pub(super) fn clear_master_password_inputs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        for (input, placeholder) in [
            (
                &self.current_pw_input,
                tr(lang, "Current Master Password", "当前主密码"),
            ),
            (
                &self.new_pw_input,
                tr(
                    lang,
                    "New Master Password (min 4 chars)",
                    "新主密码（至少 4 个字符）",
                ),
            ),
            (
                &self.confirm_pw_input,
                tr(lang, "Confirm New Master Password", "确认新主密码"),
            ),
            (
                &self.biometric_pw_input,
                tr(lang, "Confirm current master password", "确认当前主密码"),
            ),
        ] {
            super::reset_secret_input(input, placeholder, window, cx);
        }
    }

    pub(crate) fn render_active_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let viewport_w = f32::from(window.viewport_size().width);
        let host_rail_w = if self.embedded { 176.0 } else { 0.0 };
        let available_w = (viewport_w - host_rail_w).max(520.0);
        let content_width = (available_w - PREFS_SIDEBAR_WIDTH_PX - SPACE_6 * 2.0).max(320.0);
        let is_narrow = available_w < 810.0;
        match self.active_section {
            SettingsSection::General => self.render_general(is_narrow, cx).into_any_element(),
            SettingsSection::Appearance => self
                .render_appearance(is_narrow, content_width, cx)
                .into_any_element(),
            SettingsSection::Terminal => self
                .render_terminal(is_narrow, window, cx)
                .into_any_element(),
            SettingsSection::Highlighting => self.render_highlighting(cx).into_any_element(),
            SettingsSection::Interaction => {
                self.render_interaction(is_narrow, cx).into_any_element()
            }
            SettingsSection::SshNetwork => {
                self.render_ssh_network(is_narrow, cx).into_any_element()
            }
            SettingsSection::VaultSecurity => {
                self.render_vault_security(is_narrow, cx).into_any_element()
            }
            SettingsSection::Cloud => self.render_cloud(is_narrow, cx).into_any_element(),
            SettingsSection::SessionHistory => self
                .render_session_history(is_narrow, cx)
                .into_any_element(),
            SettingsSection::Ai => self.render_ai_settings(is_narrow, cx).into_any_element(),
            SettingsSection::Mcp => self.render_mcp_settings(is_narrow, cx).into_any_element(),
            SettingsSection::KeybindingsAbout => self
                .render_keybindings_about(is_narrow, cx)
                .into_any_element(),
        }
    }

    fn choose_external_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.lang();
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: cfg!(target_os = "macos"),
            multiple: false,
            prompt: Some(
                tr(
                    lang,
                    "Select External Editor Application",
                    "选择外部编辑器应用程序",
                )
                .into(),
            ),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = choice
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|mut files| files.pop())
            else {
                return;
            };
            let _ = this.update_in(cx, |this, _, cx| {
                let raw = path.to_string_lossy().into_owned();
                let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_owned();
                let l = this.lang();
                if this.mutate_settings(cx, |cfg| {
                    cfg.ssh_defaults.external_editor_command = clean;
                }) {
                    this.set_banner(
                        BannerTone::Success,
                        tr(l, "External editor updated.", "外部编辑器已更新。"),
                    );
                }
            });
        })
        .detach();
    }

    pub(super) fn enroll_biometric_unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.biometric_enrollment_attempt.is_some()
            || self.biometric_pw_input.read(cx).is_composing()
        {
            return;
        }
        let password = SecretText::new(self.biometric_pw_input.read(cx).value().to_string());
        if password.is_empty() {
            self.set_banner(
                BannerTone::Warning,
                tr(
                    self.lang(),
                    "Confirm your current master password first.",
                    "请先输入当前主密码以确认身份。",
                ),
            );
            window.focus(&self.biometric_pw_input.focus_handle(cx), cx);
            cx.notify();
            return;
        }
        self.clear_master_password_inputs(window, cx);
        let attempt = self.vault.begin_unlock_attempt();
        self.biometric_enrollment_attempt = Some(attempt);
        let vault = Arc::clone(&self.vault);
        let task = self
            .tokio_handle
            .spawn_blocking(move || vault.enable_biometric_unlock(attempt, password.expose()));
        cx.spawn_in(window, async move |this, cx| {
            let result = task
                .await
                .unwrap_or(Err(pipit_vault::VaultError::BiometricUnavailable));
            let _ = this.update_in(cx, |this, window, cx| {
                if this.biometric_enrollment_attempt != Some(attempt) {
                    return;
                }
                this.biometric_enrollment_attempt = None;
                this.clear_master_password_inputs(window, cx);
                let lang = this.lang();
                match result {
                    Ok(()) => {
                        this.set_banner(
                            BannerTone::Success,
                            tr(
                                lang,
                                "Biometric quick unlock enabled.",
                                "已启用生物识别快捷解锁。",
                            ),
                        );
                    }
                    Err(err) => {
                        this.set_banner(BannerTone::Danger, localize_vault_error(&err, lang));
                        window.focus(&this.biometric_pw_input.focus_handle(cx), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn submit_change_master_password(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pw_change_busy
            || [
                &self.current_pw_input,
                &self.new_pw_input,
                &self.confirm_pw_input,
            ]
            .iter()
            .any(|input| input.read(cx).is_composing())
        {
            return;
        }
        let lang = self.lang();
        let cur = SecretText::new(self.current_pw_input.read(cx).value().to_string());
        let n1 = SecretText::new(self.new_pw_input.read(cx).value().to_string());
        let n2 = SecretText::new(self.confirm_pw_input.read(cx).value().to_string());

        // Validate BEFORE clearing inputs so typos don't force re-typing all 3 fields.
        if cur.is_empty() {
            self.set_banner(
                BannerTone::Warning,
                tr(
                    lang,
                    "Enter your current master password.",
                    "请输入当前主密码。",
                ),
            );
            window.focus(&self.current_pw_input.focus_handle(cx), cx);
            cx.notify();
            return;
        }
        if n1.expose().chars().count() < 4 {
            self.set_banner(
                BannerTone::Warning,
                tr(
                    lang,
                    "New password must be at least 4 characters.",
                    "新主密码长度至少为 4 个字符。",
                ),
            );
            window.focus(&self.new_pw_input.focus_handle(cx), cx);
            cx.notify();
            return;
        }
        if n1 != n2 {
            self.set_banner(
                BannerTone::Warning,
                tr(
                    lang,
                    "New passwords do not match.",
                    "两次输入的新密码不一致。",
                ),
            );
            window.focus(&self.confirm_pw_input.focus_handle(cx), cx);
            cx.notify();
            return;
        }

        self.clear_master_password_inputs(window, cx);
        self.pw_change_busy = true;
        let vault = Arc::clone(&self.vault);
        let task = self
            .tokio_handle
            .spawn_blocking(move || vault.change_master_password(cur.expose(), n1.expose()));
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.pw_change_busy = false;
                let l = this.lang();
                match result {
                    Ok(Ok(())) => {
                        this.pw_change_open = false;
                        this.set_banner(
                            BannerTone::Success,
                            tr(
                                l,
                                "Master Password updated without re-encrypting records.",
                                "主密码已更新（无需重加密所有记录）。",
                            ),
                        );
                    }
                    Ok(Err(err)) => {
                        this.set_banner(BannerTone::Danger, localize_vault_error(&err, l));
                    }
                    Err(_) => {
                        this.set_banner(
                            BannerTone::Danger,
                            tr(l, "Password change was interrupted.", "主密码修改已中断。"),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // 1. General
    // -----------------------------------------------------------------------
    fn render_general(&mut self, is_narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let s = self.settings.clone();
        let lang = self.lang();

        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(16.0))
            .child(section_header(
                tr(lang, "General", "常规"),
                tr(
                    lang,
                    "Language, layout, and default shell.",
                    "界面语言、布局与默认终端。",
                ),
                &palette,
            ))
            // Group 1: Language & Workspace
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Language & Workspace", "语言与工作区"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(self.searchable_inset_row(
                                SettingItem::Language,
                                tr(lang, "Takes effect immediately.", "切换后立即生效。"),
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children(AppLanguage::ALL.map(|opt| {
                                    let active = s.language == opt;
                                    segmented_option(
                                        SharedString::from(format!("gen-lang-{}", opt.label())),
                                        app_language_label(lang, opt),
                                        active,
                                        &palette,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.apply_language(opt, window, cx);
                                        },
                                    ))
                                })),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::SidebarMode,
                                    tr(
                                        lang,
                                        "Left navigation bar display.",
                                        "左侧导航栏显示方式。",
                                    ),
                                    &palette,
                                    is_narrow,
                                    segmented_shell(&palette).children(
                                        [
                                            SidebarMode::Expanded,
                                            SidebarMode::IconRail,
                                            SidebarMode::Hidden,
                                        ]
                                        .map(|mode| {
                                            let active = s.sidebar_mode == mode;
                                            segmented_option(
                                                SharedString::from(format!(
                                                    "gen-sidebar-{}",
                                                    mode.label()
                                                )),
                                                sidebar_mode_label(lang, mode),
                                                active,
                                                &palette,
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    this.mutate_settings(cx, |cfg| {
                                                        cfg.sidebar_mode = mode
                                                    });
                                                }),
                                            )
                                        }),
                                    ),
                                ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::ShowTerminalStatusStrip,
                                    tr(
                                        lang,
                                        "Show status bar below terminal.",
                                        "在终端底部显示状态栏。",
                                    ),
                                    &palette,
                                    false,
                                    small_switch("gen-show-status-bar")
                                        .checked(s.show_terminal_status_bar)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            let v = *checked;
                                            this.mutate_settings(cx, |cfg| {
                                                cfg.show_terminal_status_bar = v
                                            });
                                        })),
                                ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::ConfirmBeforeClosingActiveSession,
                                    tr(
                                        lang,
                                        "Confirm before closing active tabs.",
                                        "关闭活跃标签前弹出确认。",
                                    ),
                                    &palette,
                                    false,
                                    small_switch("gen-confirm-close")
                                        .checked(s.confirm_close_active_session)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            let val = *checked;
                                            this.mutate_settings(cx, |cfg| {
                                                cfg.confirm_close_active_session = val;
                                            });
                                        })),
                                ),
                            ),
                    ),
            )
            // Group 2: Local Terminal (Dropdown selector, Default first)
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Local Terminal", "本地终端"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette).child(
                            self.searchable_inset_row(
                                SettingItem::DefaultLocalShell,
                                tr(
                                    lang,
                                    "Shell for new local terminals.",
                                    "新建本地终端使用的 Shell。",
                                ),
                                &palette,
                                is_narrow,
                                div()
                                    .when(is_narrow, |d| d.w_full())
                                    .when(!is_narrow, |d| d.w(px(236.0)))
                                    .min_w_0()
                                    .child(
                                        Select::new(&self.shell_picker)
                                            .id("gen-shell-select")
                                            .small()
                                            .w_full()
                                            .placeholder(tr(lang, "Default", "默认"))
                                            .accessibility_label(tr(
                                                lang,
                                                "Local Terminal",
                                                "本地终端",
                                            ))
                                            .menu_width(px(340.0))
                                            .menu_max_h(px(260.0)),
                                    ),
                            ),
                        ),
                    ),
            )
    }

    // -----------------------------------------------------------------------
    // 2. Appearance
    // -----------------------------------------------------------------------
    fn render_appearance(
        &mut self,
        is_narrow: bool,
        content_width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let border = palette.border_subtle;
        let accent = palette.accent;
        let s = self.settings.clone();
        let (all_themes, selected_dark, selected_light) = {
            let themes = self.themes.read();
            (
                themes.list().to_vec(),
                themes.paired_theme_id(&s.dark_theme_id, true).to_owned(),
                themes.paired_theme_id(&s.light_theme_id, false).to_owned(),
            )
        };

        let dark_id = s.dark_theme_id.clone();
        let light_id = s.light_theme_id.clone();
        let cur_mode = s.appearance_mode;
        let lang = self.lang();

        // Responsive 2-column (default 860px) or 4-column (>=660px content width) with zero overflow.
        let per_row = if content_width < 660.0 { 2 } else { 4 };
        let mut cards: Vec<AnyElement> = Vec::new();
        for spec in all_themes {
            let tid = spec.id.clone();
            let is_paired = if spec.is_dark {
                tid == selected_dark
            } else {
                tid == selected_light
            };
            let is_current_active = is_paired && spec.is_dark == palette.is_dark;
            let target_mode = if spec.is_dark {
                AppearanceMode::Dark
            } else {
                AppearanceMode::Light
            };
            let next_dark = if spec.is_dark {
                tid.clone()
            } else {
                dark_id.clone()
            };
            let next_light = if !spec.is_dark {
                tid.clone()
            } else {
                light_id.clone()
            };
            let badge_label = if is_current_active {
                Some(tr(lang, "Active", "当前使用"))
            } else if is_paired {
                Some(if spec.is_dark {
                    tr(lang, "Dark Pair", "深色配对")
                } else {
                    tr(lang, "Light Pair", "浅色配对")
                })
            } else {
                None
            };

            cards.push(
                v_flex()
                    .id(SharedString::from(format!("theme-swatch-{}", spec.id)))
                    .flex_1()
                    .min_w_0()
                    .min_h(px(THEME_PREVIEW_MIN_H_PX))
                    .p(px(10.0))
                    .gap(px(5.0))
                    .rounded(palette.radius_control())
                    .cursor_pointer()
                    .bg(rgb_hex(spec.palette.background))
                    .border_1()
                    .border_color(if is_current_active {
                        accent
                    } else if is_paired {
                        palette.border_strong
                    } else {
                        border
                    })
                    .hover(move |st| st.border_color(accent))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.apply_appearance_and_theme(
                            target_mode,
                            next_dark.clone(),
                            next_light.clone(),
                            window,
                            cx,
                        );
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .justify_between()
                            .items_center()
                            .child(
                                truncate_text(spec.name.clone())
                                    .text_size(px(FONT_ITEM_PX))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb_hex(spec.palette.foreground)),
                            )
                            .when(is_current_active, |el| {
                                el.child(
                                    div().flex_shrink_0().child(
                                        SettingsIcon::Check
                                            .icon()
                                            .xsmall()
                                            .text_color(rgb_hex(spec.palette.cursor)),
                                    ),
                                )
                            }),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                truncate_text("$ ssh ops@prod-01")
                                    .font_family(ui_mono_font())
                                    .text_size(px(FONT_CAPTION_PX))
                                    .text_color(rgb_hex(spec.palette.ansi[2])),
                            )
                            .child(
                                truncate_text("~ app.log  \u{2713} 128 hosts")
                                    .font_family(ui_mono_font())
                                    .text_size(px(FONT_CAPTION_PX))
                                    .text_color(rgb_hex(spec.palette.ansi[4])),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(4.0))
                            .items_center()
                            .justify_between()
                            .child(
                                h_flex()
                                    .gap(px(3.0))
                                    .children([1, 2, 3, 4, 5, 6].map(|idx| {
                                        div()
                                            .size(px(8.0))
                                            .rounded_full()
                                            .bg(rgb_hex(spec.palette.ansi[idx]))
                                    })),
                            )
                            .when_some(badge_label, |el, lbl| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(10.0))
                                        .font_weight(if is_current_active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(if is_current_active {
                                            rgb_hex(spec.palette.foreground)
                                        } else {
                                            rgb_hex(spec.palette.foreground).opacity(0.65)
                                        })
                                        .child(lbl),
                                )
                            }),
                    )
                    .into_any_element(),
            );
        }

        let mut gallery_rows: Vec<Div> = Vec::new();
        let mut remaining = cards.into_iter().peekable();
        while remaining.peek().is_some() {
            let chunk: Vec<AnyElement> = remaining.by_ref().take(per_row).collect();
            let missing = per_row.saturating_sub(chunk.len());
            gallery_rows.push(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .gap(px(SPACE_2))
                    .children(chunk)
                    .children((0..missing).map(|_| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(px(THEME_PREVIEW_MIN_H_PX))
                            .into_any_element()
                    })),
            );
        }

        // Persisted Accent Color swatches (Theme Default + 5 curated presets).
        let current_accent = s.accent_color;
        let mut accent_swatches: Vec<AnyElement> = Vec::new();
        {
            let is_default = current_accent.is_none();
            let d = dark_id.clone();
            let l = light_id.clone();
            accent_swatches.push(
                h_flex()
                    .id("accent-preset-default")
                    .px(px(10.0))
                    .py(px(6.0))
                    .gap(px(6.0))
                    .items_center()
                    .rounded(palette.radius_control())
                    .cursor_pointer()
                    .border_1()
                    .border_color(if is_default {
                        palette.accent
                    } else {
                        palette.border_subtle
                    })
                    .bg(if is_default {
                        palette.accent_soft
                    } else {
                        palette.bg_2
                    })
                    .hover(move |st| st.border_color(palette.border_strong))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.apply_appearance_theme_and_accent(
                            cur_mode,
                            d.clone(),
                            l.clone(),
                            None,
                            window,
                            cx,
                        );
                    }))
                    .child(
                        div()
                            .size(px(12.0))
                            .rounded_full()
                            .bg(palette.accent)
                            .border_1()
                            .border_color(palette.border_hairline),
                    )
                    .child(
                        div()
                            .text_size(px(FONT_CAPTION_PX))
                            .font_weight(if is_default {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(palette.text_primary)
                            .child(tr(lang, "Theme Default", "跟随主题")),
                    )
                    .into_any_element(),
            );
        }
        for (name, hex) in ACCENT_PRESETS {
            let color = RgbColor::from_hex(hex);
            let is_active = current_accent == Some(color);
            let d = dark_id.clone();
            let l = light_id.clone();
            accent_swatches.push(
                h_flex()
                    .id(SharedString::from(format!("accent-preset-{name}")))
                    .px(px(10.0))
                    .py(px(6.0))
                    .gap(px(6.0))
                    .items_center()
                    .rounded(palette.radius_control())
                    .cursor_pointer()
                    .border_1()
                    .border_color(if is_active {
                        palette.accent
                    } else {
                        palette.border_subtle
                    })
                    .bg(if is_active {
                        palette.accent_soft
                    } else {
                        palette.bg_2
                    })
                    .hover(move |st| st.border_color(palette.border_strong))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.apply_appearance_theme_and_accent(
                            cur_mode,
                            d.clone(),
                            l.clone(),
                            Some(color),
                            window,
                            cx,
                        );
                    }))
                    .child(
                        div()
                            .size(px(12.0))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(rgb(hex))
                            .border_1()
                            .border_color(palette.border_hairline),
                    )
                    .child(
                        div()
                            .text_size(px(FONT_CAPTION_PX))
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(palette.text_primary)
                            .child(name),
                    )
                    .into_any_element(),
            );
        }

        let has_custom_interface_style = !s.ui_font_family.trim().is_empty()
            || (s.ui_font_size - AppSettings::DEFAULT_UI_FONT_SIZE).abs() > 0.01
            || s.corner_style != CornerStyle::Rounded
            || s.ui_density != UiDensity::Comfortable;
        let ui_font_pct = (s.ui_font_scale() * 100.0).round() as i32;
        let ui_font_size_label = format!("{:.0}px ({ui_font_pct}%)", s.ui_font_size);

        // Order: 1. Appearance Mode -> 2. Color Schemes & Accent -> 3. Interface Typography & Corners -> 4. Motion
        v_flex()
            .w_full()
            .min_w_0()
            .gap(palette.style.section_gap())
            .child(section_header(
                tr(lang, "Appearance", "外观"),
                tr(
                    lang,
                    "Appearance mode, color schemes, interface typography, corners, and density.",
                    "显示模式、主题配色、全局界面字体、边角样式与间距密度。",
                ),
                &palette,
            ))
            // 1. Appearance Mode
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Appearance Mode", "显示模式"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette).child(self.searchable_inset_row(
                            SettingItem::AppearanceMode,
                            tr(lang, "Follow system or lock Dark / Light.", "跟随系统或固定深色 / 浅色。"),
                            &palette,
                            is_narrow,
                            segmented_shell(&palette).children(
                                [
                                    AppearanceMode::System,
                                    AppearanceMode::Dark,
                                    AppearanceMode::Light,
                                ]
                                .map(|m| {
                                    let active = cur_mode == m;
                                    let d = dark_id.clone();
                                    let l = light_id.clone();
                                    segmented_option(
                                        SharedString::from(format!("app-mode-{}", m.label())),
                                        appearance_mode_label(lang, m),
                                        active,
                                        &palette,
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.apply_appearance_and_theme(
                                            m,
                                            d.clone(),
                                            l.clone(),
                                            window,
                                            cx,
                                        );
                                    }))
                                }),
                            ),
                        )),
                    ),
            )
            // 2. Color Schemes & Accent Color (unified flat inset_group_card)
            .child(self.searchable_block(
                SettingItem::ThemeGallery,
                &palette,
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Color Schemes & Accent", "主题配色与强调色"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .px(px(14.0))
                                    .py(px(12.0))
                                    .gap(px(SPACE_2))
                                    .child(
                                        truncate_text(tr(
                                            lang,
                                            "Click a theme to switch scheme and appearance mode.",
                                            "点击主题立即切换，并自动联动深浅色模式。",
                                        ))
                                        .text_size(px(FONT_CAPTION_PX))
                                        .text_color(palette.text_muted),
                                    )
                                    .children(gallery_rows),
                            )
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::AccentColor,
                                tr(lang, "Global highlight color for controls.", "按钮与选中态全局强调色。"),
                                &palette,
                                true,
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .flex_wrap()
                                    .gap(px(SPACE_2))
                                    .children(accent_swatches),
                            )),
                    ),
            ))
            // 3. Interface Typography, Corners & Density
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(setting_group_title(
                                tr(
                                    lang,
                                    "Interface Typography & Style",
                                    "界面字体与样式",
                                ),
                                &palette,
                            ))
                            .when(has_custom_interface_style, |hdr| {
                                hdr.child(
                                    Button::new("appearance-reset-interface-style")
                                        .ghost()
                                        .xsmall()
                                        .label(tr(lang, "Reset", "恢复默认"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.apply_ui_appearance(
                                                |cfg| cfg.reset_ui_appearance(),
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            }),
                    )
                    .child(
                        inset_group_card(&palette)
                            .child(self.searchable_inset_row(
                                SettingItem::UiFontFamily,
                                tr(
                                    lang,
                                    "Font used for all screens outside the terminal.",
                                    "应用于终端以外的所有界面文字。",
                                ),
                                &palette,
                                is_narrow,
                                div()
                                    .when(is_narrow, |d| d.w_full())
                                    .when(!is_narrow, |d| d.w(px(236.0)))
                                    .min_w_0()
                                    .child(
                                        Select::new(&self.ui_font_picker)
                                            .id("appearance-ui-font-select")
                                            .small()
                                            .w_full()
                                            .placeholder(tr(lang, "Follow System", "跟随系统"))
                                            .accessibility_label(tr(
                                                lang,
                                                "Interface Font",
                                                "界面字体",
                                            ))
                                            .menu_width(px(320.0))
                                            .menu_max_h(px(280.0)),
                                    ),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::UiFontSize,
                                tr(
                                    lang,
                                    "Scale text size across hosts, snippets, notes, and chrome.",
                                    "统一调整主机、快捷片段、笔记库与系统栏字号。",
                                ),
                                &palette,
                                is_narrow,
                                stepper(
                                    "appearance-ui-font-size",
                                    ui_font_size_label,
                                    &palette,
                                    cx.listener(|this, _, window, cx| {
                                        this.apply_ui_appearance(
                                            |cfg| {
                                                cfg.ui_font_size = (cfg.ui_font_size - 1.0).max(
                                                    AppSettings::MIN_UI_FONT_SIZE,
                                                );
                                            },
                                            window,
                                            cx,
                                        );
                                    }),
                                    cx.listener(|this, _, window, cx| {
                                        this.apply_ui_appearance(
                                            |cfg| {
                                                cfg.ui_font_size = (cfg.ui_font_size + 1.0).min(
                                                    AppSettings::MAX_UI_FONT_SIZE,
                                                );
                                            },
                                            window,
                                            cx,
                                        );
                                    }),
                                ),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::CornerStyle,
                                tr(
                                    lang,
                                    "Unify corner geometry for all cards, inputs, badges, and buttons.",
                                    "统一所有卡片、输入框、标签与按钮的边角风格。",
                                ),
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children(CornerStyle::ALL.map(|opt| {
                                    let active = s.corner_style == opt;
                                    segmented_option(
                                        SharedString::from(format!(
                                            "appearance-corner-{}",
                                            opt.label()
                                        )),
                                        corner_style_label(lang, opt),
                                        active,
                                        &palette,
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.apply_ui_appearance(
                                            move |cfg| cfg.corner_style = opt,
                                            window,
                                            cx,
                                        );
                                    }))
                                    .test_support()
                                })),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::UiDensity,
                                tr(
                                    lang,
                                    "Adjust row height and surface padding across lists and forms.",
                                    "调整侧栏、列表与表单的行高及内边距密度。",
                                ),
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children(UiDensity::ALL.map(|opt| {
                                    let active = s.ui_density == opt;
                                    segmented_option(
                                        SharedString::from(format!(
                                            "appearance-density-{}",
                                            opt.label()
                                        )),
                                        density_label(lang, opt),
                                        active,
                                        &palette,
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.apply_ui_appearance(
                                            move |cfg| cfg.ui_density = opt,
                                            window,
                                            cx,
                                        );
                                    }))
                                    .test_support()
                                })),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(
                                // Compact live preview showing unified corners, typography, and density.
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .px(palette.style.inset_row_px())
                                    .py(palette.style.inset_row_py())
                                    .gap(px(SPACE_3))
                                    .items_center()
                                    .justify_between()
                                    .bg(palette.sidebar)
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.0))
                                            .child(
                                                truncate_text(tr(
                                                    lang,
                                                    "Live Style Preview · prod-web-01",
                                                    "样式实时预览 · prod-web-01",
                                                ))
                                                .text_size(palette.font_body())
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary),
                                            )
                                            .child(
                                                truncate_text(tr(
                                                    lang,
                                                    "Applies consistently across Hosts, Snippets, Notes, and Settings.",
                                                    "同步作用于主机列表、快捷片段、笔记库与偏好设置。",
                                                ))
                                                .text_size(palette.font_caption())
                                                .text_color(palette.text_muted),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap(px(SPACE_2))
                                            .child(status_chip(
                                                "SSH",
                                                StatusChip::Accent,
                                                &palette,
                                            ))
                                            .child(
                                                div()
                                                    .px(px(10.0))
                                                    .py(px(5.0))
                                                    .rounded(palette.radius_control())
                                                    .bg(palette.accent)
                                                    .text_color(palette.accent_fg)
                                                    .text_size(palette.font_item())
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(tr(lang, "Connect", "连接")),
                                            ),
                                    ),
                            ),
                    ),
            )
            // 4. Motion
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Accessibility & Motion", "辅助功能与动态效果"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette).child(self.searchable_inset_row(
                            SettingItem::ReduceMotion,
                            tr(lang, "Disable interface transition animations.", "关闭界面过渡动画。"),
                            &palette,
                            false,
                            small_switch("appearance-reduce-motion")
                                .checked(s.reduce_motion)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.mutate_settings(cx, |cfg| cfg.reduce_motion = *checked);
                                })),
                        )),
                    ),
            )
    }

    // -----------------------------------------------------------------------
    // 3. Terminal (Typography + Padding + Display + Buffer + Preview + Highlighting)
    // -----------------------------------------------------------------------
    fn render_terminal(
        &mut self,
        is_narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let s = self.settings.clone();
        let lang = self.lang();
        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(16.0))
            .child(section_header(
                tr(lang, "Terminal", "终端"),
                tr(
                    lang,
                    "Typography, display, cursor, and scrollback.",
                    "字体排版、显示样式、光标与缓冲区。",
                ),
                &palette,
            ))
            .child(self.render_typography(is_narrow, window, cx))
            // Display & Cursor
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Display & Cursor", "显示与光标"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::LineTimestamps,
                                    tr(
                                        lang,
                                        "Show local time next to terminal rows.",
                                        "行首显示本地时区时间。",
                                    ),
                                    &palette,
                                    false,
                                    small_switch("term-timestamps")
                                        .checked(s.terminal_timestamps)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.mutate_settings(cx, |settings| {
                                                settings.terminal_timestamps = *checked
                                            });
                                        })),
                                ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::ZebraStripes,
                                    tr(
                                        lang,
                                        "Subtle alternating row background.",
                                        "相邻行交替浅色底纹。",
                                    ),
                                    &palette,
                                    false,
                                    small_switch("term-zebra-stripes")
                                        .checked(s.terminal_zebra_stripes)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.mutate_settings(cx, |settings| {
                                                settings.terminal_zebra_stripes = *checked
                                            });
                                        })),
                                ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::CursorStyle,
                                    tr(
                                        lang,
                                        "Default terminal cursor shape.",
                                        "默认终端光标形状。",
                                    ),
                                    &palette,
                                    is_narrow,
                                    segmented_shell(&palette).children(
                                        [
                                            TerminalCursorStyle::Block,
                                            TerminalCursorStyle::Beam,
                                            TerminalCursorStyle::Underline,
                                        ]
                                        .map(|cs| {
                                            let active = s.cursor_style == cs;
                                            segmented_option(
                                                SharedString::from(format!(
                                                    "term-cur-{}",
                                                    cs.label()
                                                )),
                                                cursor_style_label(lang, cs),
                                                active,
                                                &palette,
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    this.mutate_settings(cx, |cfg| {
                                                        cfg.cursor_style = cs
                                                    });
                                                }),
                                            )
                                        }),
                                    ),
                                ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::CursorBlink,
                                    tr(lang, "Blink cursor when focused.", "聚焦时光标闪烁。"),
                                    &palette,
                                    false,
                                    small_switch("term-cursor-blink")
                                        .checked(s.cursor_blink)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            let v = *checked;
                                            this.mutate_settings(cx, |cfg| cfg.cursor_blink = v);
                                        })),
                                ),
                            ),
                    ),
            )
            // Buffer & Feedback
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Scrollback & Bell", "缓冲区与响铃"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(self.searchable_inset_row(
                                SettingItem::ScrollbackBuffer,
                                tr(
                                    lang,
                                    "History lines kept per session.",
                                    "单会话保留历史行数。",
                                ),
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children(
                                    [2_000usize, 10_000, 50_000, 100_000].map(|lines| {
                                        let active = s.scrollback_lines == lines;
                                        segmented_option(
                                            SharedString::from(format!("term-sb-{lines}")),
                                            format!("{}k", lines / 1000),
                                            active,
                                            &palette,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.mutate_settings(cx, |cfg| {
                                                    cfg.scrollback_lines = lines
                                                });
                                            }),
                                        )
                                    }),
                                ),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::TerminalBell,
                                tr(
                                    lang,
                                    "Feedback on terminal BEL signal.",
                                    "收到响铃信号时的提示方式。",
                                ),
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children(
                                    [BellMode::Visual, BellMode::None].map(|bm| {
                                        let active = s.bell_mode == bm;
                                        segmented_option(
                                            SharedString::from(format!("term-bell-{}", bm.label())),
                                            bell_mode_label(lang, bm),
                                            active,
                                            &palette,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.mutate_settings(cx, |cfg| cfg.bell_mode = bm);
                                            }),
                                        )
                                    }),
                                ),
                            )),
                    ),
            )
    }

    fn render_highlighting(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let fg = palette.text_primary;
        let muted = palette.text_muted;
        let hl = self.settings.highlighting.clone();
        let lang = self.lang();

        let mut rules_card = inset_group_card(&palette).child(
            self.searchable_inset_row(
                SettingItem::EnableKeywordHighlighting,
                tr(
                    lang,
                    "Highlight matching logs, IPs, and tokens in terminal.",
                    "按正则高亮终端内的日志、IP 与关键词。",
                ),
                &palette,
                false,
                small_switch("hl-master-toggle")
                    .checked(hl.enabled)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        let v = *checked;
                        this.mutate_settings(cx, |cfg| cfg.highlighting.enabled = v);
                    })),
            ),
        );

        if hl.rules.is_empty() {
            rules_card = rules_card.child(inset_group_divider(&palette)).child(
                div()
                    .w_full()
                    .px(px(14.0))
                    .py(px(12.0))
                    .text_size(px(FONT_CAPTION_PX))
                    .text_color(muted)
                    .child(tr(
                        lang,
                        "No highlight rules configured. Add a rule below or restore the built-in defaults.",
                        "暂无高亮规则，可在下方添加自定义规则或恢复默认内置规则。",
                    )),
            );
        } else {
            for rule in &hl.rules {
                let rid = rule.id;
                let enabled = rule.enabled;
                let swatch_color = rule
                    .fg
                    .or(rule.bg)
                    .map(rgb_hex)
                    .unwrap_or_else(|| rgb(0x60A5FA));
                rules_card = rules_card.child(inset_group_divider(&palette)).child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .px(px(14.0))
                        .py(px(9.0))
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(10.0))
                                .items_center()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .size(px(10.0))
                                        .rounded_full()
                                        .bg(swatch_color),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .child(
                                            truncate_text(rule.name.clone())
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(fg),
                                        )
                                        .child(
                                            truncate_text(rule.pattern.clone())
                                                .text_size(px(FONT_CAPTION_PX))
                                                .font_family(ui_mono_font())
                                                .text_color(muted),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap(px(6.0))
                                .items_center()
                                .child(
                                    small_switch(SharedString::from(format!("hl-tog-{rid}")))
                                        .checked(enabled)
                                        .on_click(cx.listener(
                                            move |this, checked: &bool, _, cx| {
                                                let v = *checked;
                                                this.mutate_settings(cx, |cfg| {
                                                    if let Some(r) = cfg
                                                        .highlighting
                                                        .rules
                                                        .iter_mut()
                                                        .find(|r| r.id == rid)
                                                    {
                                                        r.enabled = v;
                                                    }
                                                });
                                            },
                                        )),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("hl-del-{rid}")))
                                        .ghost()
                                        .xsmall()
                                        .icon(SettingsIcon::Delete.icon())
                                        .accessibility_label(tr(lang, "Delete rule", "删除规则"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.mutate_settings(cx, |cfg| {
                                                cfg.highlighting.rules.retain(|r| r.id != rid);
                                            });
                                        })),
                                ),
                        ),
                );
            }
        }

        // Footer row: Add Rule & Regex Tester modal button + Restore Default Rules
        rules_card = rules_card.child(inset_group_divider(&palette)).child(
            h_flex()
                .w_full()
                .px(px(14.0))
                .py(px(10.0))
                .items_center()
                .justify_between()
                .gap(px(SPACE_2))
                .child(
                    Button::new("hl-toggle-editor")
                        .small()
                        .primary()
                        .label(tr(
                            lang,
                            "+ Add Highlight Rule & Regex Tester",
                            "+ 添加高亮规则与正则测试",
                        ))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.hl_editor_open = true;
                            this.hl_error = None;
                            window.focus(&this.hl_name_input.focus_handle(cx), cx);
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("hl-restore-defaults")
                        .xsmall()
                        .outline()
                        .label(tr(lang, "Restore Default Rules", "恢复默认规则"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let l = this.lang();
                            let answer = window.prompt(
                                PromptLevel::Warning,
                                tr(
                                    l,
                                    "Restore built-in highlight rules?",
                                    "恢复内置关键词高亮规则？",
                                ),
                                Some(tr(
                                    l,
                                    "This replaces your current custom highlight rules with the default set.",
                                    "此操作将用默认规则替换当前所有自定义高亮规则。",
                                )),
                                &[tr(l, "Cancel", "取消"), tr(l, "Restore", "恢复")],
                                cx,
                            );
                            cx.spawn_in(window, async move |this, cx| {
                                if answer.await.ok() != Some(1) {
                                    return;
                                }
                                let _ = this.update_in(cx, |this, _, cx| {
                                    let defaults =
                                        pipit_core::HighlightRuleSet::default_logs_and_ops().rules;
                                    if this.mutate_settings(cx, |cfg| {
                                        cfg.highlighting.rules = defaults;
                                    }) {
                                        this.set_banner(
                                            BannerTone::Success,
                                            tr(
                                                this.lang(),
                                                "Restored built-in highlight rules.",
                                                "已恢复内置关键词高亮规则。",
                                            ),
                                        );
                                    }
                                });
                            })
                            .detach();
                        })),
                ),
        );

        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(16.0))
            .child(section_header(
                tr(lang, "Keyword Highlighting", "关键词高亮"),
                tr(
                    lang,
                    "Regex highlight rules for terminal output.",
                    "终端输出关键词正则高亮规则。",
                ),
                &palette,
            ))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Highlight Rules", "高亮规则"),
                        &palette,
                    ))
                    .child(rules_card),
            )
    }

    pub(super) fn render_highlight_rule_modal(
        &self,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let fg = palette.text_primary;
        let muted = palette.text_muted;
        let hl = &self.settings.highlighting;
        let lang = self.lang();
        let can_add = !self.hl_name_input.read(cx).value().trim().is_empty()
            && !self.hl_pattern_input.read(cx).value().trim().is_empty();
        let fg_preview = RgbColor::parse_hex(self.hl_fg_input.read(cx).value().trim())
            .map(rgb_hex)
            .unwrap_or_else(|| rgb(0x60A5FA));

        const MAX_HL_SAMPLE_BYTES: usize = 4096;
        const MAX_HL_REGEX_SIZE: usize = 2 * 1024 * 1024;
        let raw_sample = self.hl_sample_input.read(cx).value().to_string();
        let sample_slice = if raw_sample.len() > MAX_HL_SAMPLE_BYTES {
            let mut end = MAX_HL_SAMPLE_BYTES;
            while end > 0 && !raw_sample.is_char_boundary(end) {
                end -= 1;
            }
            &raw_sample[..end]
        } else {
            raw_sample.as_str()
        };

        let draft_name = self.hl_name_input.read(cx).value().trim().to_string();
        let draft_pattern = self.hl_pattern_input.read(cx).value().trim().to_string();
        let draft_regex_status = if draft_pattern.is_empty() {
            None
        } else {
            match regex::RegexBuilder::new(&draft_pattern)
                .size_limit(MAX_HL_REGEX_SIZE)
                .build()
            {
                Ok(re) => Some(Ok(re.find_iter(sample_slice).count())),
                Err(err) => Some(Err(err.to_string())),
            }
        };

        let matched_rules: Vec<(String, Rgba)> = if hl.enabled {
            hl.rules
                .iter()
                .filter(|r| r.enabled)
                .filter(|r| {
                    regex::RegexBuilder::new(&r.pattern)
                        .size_limit(MAX_HL_REGEX_SIZE)
                        .build()
                        .map(|re| re.is_match(sample_slice))
                        .unwrap_or(false)
                })
                .map(|r| {
                    (
                        r.name.clone(),
                        r.fg.or(r.bg).map(rgb_hex).unwrap_or_else(|| rgb(0x60A5FA)),
                    )
                })
                .collect()
        } else {
            Vec::new()
        };

        let color_presets: [(&str, u32); 7] = [
            ("#F87171", 0xF87171),
            ("#FBBF24", 0xFBBF24),
            ("#4ADE80", 0x4ADE80),
            ("#2DD4BF", 0x2DD4BF),
            ("#60A5FA", 0x60A5FA),
            ("#C084FC", 0xC084FC),
            ("#F472B6", 0xF472B6),
        ];
        let current_hex = self.hl_fg_input.read(cx).value().trim().to_uppercase();
        let preview_hsla: Hsla = fg_preview.into();
        let preview_label = if draft_name.is_empty() {
            tr(lang, "Sample Token", "预览标签").to_string()
        } else {
            draft_name.clone()
        };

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
                                SettingsIcon::Highlighting
                                    .icon()
                                    .xsmall()
                                    .text_color(palette.accent),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .text_size(px(FONT_ITEM_PX + 1.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(fg)
                                    .child(tr(
                                        lang,
                                        "Add Highlight Rule & Regex Tester",
                                        "添加高亮规则与正则测试",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(FONT_CAPTION_PX))
                                    .text_color(muted)
                                    .child(tr(
                                        lang,
                                        "Define a regex rule, pick a swatch, and verify live matches.",
                                        "配置规则名称、正则表达式与高亮色，并在下方实时验证匹配效果。",
                                    )),
                            ),
                    ),
            )
            .child(
                Button::new("hl-close-editor")
                    .ghost()
                    .xsmall()
                    .icon(SettingsIcon::Close.icon())
                    .accessibility_label(tr(lang, "Close", "关闭"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.hl_editor_open = false;
                        this.hl_error = None;
                        cx.notify();
                    })),
            );

        let body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(14.0))
            .when_some(self.render_status_banner(&palette, cx), |col, b| {
                col.child(b)
            })
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_3))
                    .items_start()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .child(
                                div()
                                    .text_size(px(FONT_CAPTION_PX))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .child(tr(lang, "Rule Name", "规则名称")),
                            )
                            .child(small_input(&self.hl_name_input)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(FONT_CAPTION_PX))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_secondary)
                                            .child(tr(lang, "Regular Expression", "正则表达式")),
                                    )
                                    .when_some(draft_regex_status.clone(), |row, res| match res {
                                        Ok(n) if n > 0 => row.child(status_chip(
                                            if lang.is_zh() {
                                                format!("命中 {n} 处")
                                            } else {
                                                format!("{n} match(es)")
                                            },
                                            StatusChip::Ok,
                                            &palette,
                                        )),
                                        Ok(_) => row.child(status_chip(
                                            tr(lang, "Valid regex", "语法有效"),
                                            StatusChip::Neutral,
                                            &palette,
                                        )),
                                        Err(_) => row.child(status_chip(
                                            tr(lang, "Invalid regex", "正则语法错误"),
                                            StatusChip::Error,
                                            &palette,
                                        )),
                                    }),
                            )
                            .child(small_input(&self.hl_pattern_input)),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(FONT_CAPTION_PX))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_secondary)
                            .child(tr(lang, "Highlight Color", "高亮颜色")),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(SPACE_2))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .children(color_presets.into_iter().enumerate().map(
                                        |(idx, (hex_str, hex_val))| {
                                            let selected = current_hex == hex_str;
                                            let hex_owned = hex_str.to_string();
                                            div()
                                                .id(("hl-swatch", idx))
                                                .size(px(22.0))
                                                .rounded_full()
                                                .cursor_pointer()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .border_2()
                                                .border_color(if selected {
                                                    palette.text_primary
                                                } else {
                                                    transparent_black()
                                                })
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.hl_error = None;
                                                        this.hl_fg_input.update(cx, |st, cx| {
                                                            st.set_value(
                                                                hex_owned.clone(),
                                                                window,
                                                                cx,
                                                            )
                                                        });
                                                        cx.notify();
                                                    },
                                                ))
                                                .child(
                                                    div()
                                                        .size(px(14.0))
                                                        .rounded_full()
                                                        .bg(rgb(hex_val)),
                                                )
                                        },
                                    ))
                                    .child(
                                        div()
                                            .w(px(92.0))
                                            .ml(px(4.0))
                                            .child(small_input(&self.hl_fg_input)),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(palette.radius_badge())
                                    .bg(preview_hsla.opacity(0.14))
                                    .border_1()
                                    .border_color(preview_hsla.opacity(0.38))
                                    .child(div().size(px(8.0)).rounded_full().bg(fg_preview))
                                    .child(
                                        div()
                                            .font_family(ui_mono_font())
                                            .text_size(px(FONT_CAPTION_PX))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(fg_preview)
                                            .child(preview_label),
                                    ),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .p(px(12.0))
                    .gap(px(SPACE_2))
                    .rounded(palette.radius_card())
                    .bg(palette.bg_2)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(FONT_MICRO_PX))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_secondary)
                                    .child(tr(lang, "LIVE REGEX TESTER", "实时正则测试沙盒")),
                            )
                            .child(
                                div()
                                    .text_size(px(FONT_MICRO_PX))
                                    .text_color(muted)
                                    .child(tr(
                                        lang,
                                        "Tests draft pattern & active rules",
                                        "同步检测草稿正则与已启用规则",
                                    )),
                            ),
                    )
                    .child(small_input(&self.hl_sample_input))
                    .child(if !hl.enabled {
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr(
                                lang,
                                "Keyword highlighting is currently turned off.",
                                "关键词高亮总开关当前已关闭。",
                            ))
                            .into_any_element()
                    } else if matched_rules.is_empty()
                        && !matches!(draft_regex_status, Some(Ok(n)) if n > 0)
                    {
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr(
                                lang,
                                "No rules matched this sample line yet.",
                                "当前测试文本暂未命中任何高亮规则。",
                            ))
                            .into_any_element()
                    } else {
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .child(div().text_xs().text_color(muted).child(tr(
                                lang,
                                "Matched:",
                                "命中结果：",
                            )))
                            .when(matches!(draft_regex_status, Some(Ok(n)) if n > 0), |row| {
                                row.child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(palette.radius_badge())
                                        .bg(preview_hsla.opacity(0.18))
                                        .border_1()
                                        .border_color(preview_hsla.opacity(0.55))
                                        .child(div().size(px(7.0)).rounded_full().bg(fg_preview))
                                        .child(
                                            div()
                                                .text_size(px(FONT_CAPTION_PX))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .child(format!(
                                                    "{} ({})",
                                                    if draft_name.is_empty() {
                                                        tr(lang, "Draft", "草稿")
                                                    } else {
                                                        draft_name.as_str()
                                                    },
                                                    tr(lang, "New", "新建")
                                                )),
                                        ),
                                )
                            })
                            .children(matched_rules.into_iter().map(|(name, color)| {
                                let hsla_color: Hsla = color.into();
                                h_flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(palette.radius_badge())
                                    .bg(hsla_color.opacity(0.14))
                                    .border_1()
                                    .border_color(hsla_color.opacity(0.32))
                                    .child(div().size(px(7.0)).rounded_full().bg(color))
                                    .child(
                                        div()
                                            .text_size(px(FONT_CAPTION_PX))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(name),
                                    )
                            }))
                            .into_any_element()
                    }),
            )
            .when_some(self.hl_error.clone(), |col, err| {
                col.child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(palette.radius_control())
                        .bg(palette.danger_bg)
                        .text_xs()
                        .text_color(palette.danger_fg)
                        .child(err),
                )
            });

        let footer = h_flex()
            .w_full()
            .items_center()
            .justify_end()
            .gap(px(SPACE_2))
            .child(
                Button::new("hl-cancel-btn")
                    .small()
                    .ghost()
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.hl_editor_open = false;
                        this.hl_error = None;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("hl-add-btn")
                    .small()
                    .primary()
                    .disabled(!can_add)
                    .label(tr(lang, "Add Rule", "添加规则"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        let lang = this.lang();
                        let name = this.hl_name_input.read(cx).value().trim().to_string();
                        let pattern = this.hl_pattern_input.read(cx).value().trim().to_string();
                        let fg_hex = this.hl_fg_input.read(cx).value().trim().to_string();

                        if name.is_empty() || pattern.is_empty() {
                            this.hl_error = Some(
                                tr(
                                    lang,
                                    "Rule name and regex pattern are required.",
                                    "规则名称与正则表达式不能为空。",
                                )
                                .to_string(),
                            );
                            cx.notify();
                            return;
                        }
                        let parsed_fg = if fg_hex.is_empty() {
                            Some(RgbColor::from_hex(0x60A5FA))
                        } else {
                            match RgbColor::parse_hex(&fg_hex) {
                                Some(c) => Some(c),
                                None => {
                                    this.hl_error = Some(
                                        tr(
                                            lang,
                                            "Invalid hex color (expected e.g. #F87171).",
                                            "颜色格式无效（请输入如 #F87171 的十六进制颜色）。",
                                        )
                                        .to_string(),
                                    );
                                    cx.notify();
                                    return;
                                }
                            }
                        };
                        let candidate = HighlightRule {
                            id: Uuid::new_v4(),
                            name,
                            pattern,
                            fg: parsed_fg,
                            bg: None,
                            bold: true,
                            underline: false,
                            enabled: true,
                        };
                        if let Err(err) = HighlightMatcher::compile(vec![candidate.clone()]) {
                            this.hl_error = Some(format!(
                                "{}: {err}",
                                tr(lang, "Invalid regex", "无效正则表达式")
                            ));
                            cx.notify();
                            return;
                        }
                        this.hl_error = None;
                        this.push_highlight_rule(candidate, cx);
                        this.hl_name_input
                            .update(cx, |st, cx| st.set_value(String::new(), window, cx));
                        this.hl_pattern_input
                            .update(cx, |st, cx| st.set_value(String::new(), window, cx));
                        this.hl_editor_open = false;
                        this.set_banner(
                            BannerTone::Success,
                            tr(lang, "Highlight rule added.", "已添加关键词高亮规则。"),
                        );
                    })),
            )
            .into_any_element();

        modal_shell(
            "pref-hl-rule-modal",
            px(560.0),
            viewport,
            &palette,
            header,
            body,
            Some(footer),
        )
        .into_any_element()
    }

    // -----------------------------------------------------------------------
    // 4. Interaction & Command Helpers
    // -----------------------------------------------------------------------
    fn render_interaction(&mut self, is_narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let s = self.settings.clone();
        let lang = self.lang();
        let option_is_meta = s.option_as_meta != OptionAsMeta::None;

        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(16.0))
            .child(section_header(
                tr(lang, "Interaction", "交互与命令助手"),
                tr(
                    lang,
                    "Mouse actions, paste safety, and command helpers.",
                    "鼠标行为、粘贴保护与命令辅助。",
                ),
                &palette,
            ))
            // Group 1: Clipboard & Paste
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Clipboard & Paste", "剪贴板与粘贴"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::CopyOnSelect,
                                    tr(
                                        lang,
                                        "Copy selected text automatically.",
                                        "选中文本后自动复制。",
                                    ),
                                    &palette,
                                    false,
                                    small_switch("int-copy-select")
                                        .checked(s.copy_on_select)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            let v = *checked;
                                            this.mutate_settings(cx, |cfg| cfg.copy_on_select = v);
                                        })),
                                ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::MiddleClickAction,
                                    tr(
                                        lang,
                                        "Action on middle-clicking terminal.",
                                        "终端中键点击行为。",
                                    ),
                                    &palette,
                                    is_narrow,
                                    segmented_shell(&palette).children(
                                        [
                                            MiddleClickAction::Paste,
                                            MiddleClickAction::ContextMenu,
                                            MiddleClickAction::None,
                                        ]
                                        .map(|act| {
                                            let active = s.middle_click_action == act;
                                            segmented_option(
                                                SharedString::from(format!(
                                                    "int-mclick-{}",
                                                    act.label()
                                                )),
                                                middle_click_label(lang, act),
                                                active,
                                                &palette,
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    this.mutate_settings(cx, |cfg| {
                                                        cfg.middle_click_action = act
                                                    });
                                                }),
                                            )
                                        }),
                                    ),
                                ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::RightClickAction,
                                tr(
                                    lang,
                                    "Action on right-clicking terminal.",
                                    "终端右键点击行为。",
                                ),
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children(
                                    [RightClickAction::ContextMenu, RightClickAction::Paste].map(
                                        |act| {
                                            let active = s.right_click_action == act;
                                            segmented_option(
                                                SharedString::from(format!(
                                                    "int-rclick-{}",
                                                    act.label()
                                                )),
                                                right_click_label(lang, act),
                                                active,
                                                &palette,
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    this.mutate_settings(cx, |cfg| {
                                                        cfg.right_click_action = act
                                                    });
                                                }),
                                            )
                                        },
                                    ),
                                ),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::MultiLinePasteProtection,
                                    tr(
                                        lang,
                                        "Confirm before pasting multiple lines.",
                                        "粘贴多行内容前弹出确认。",
                                    ),
                                    &palette,
                                    false,
                                    small_switch("int-multiline-guard")
                                        .checked(s.multiline_paste_guard)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            let v = *checked;
                                            this.mutate_settings(cx, |cfg| {
                                                cfg.multiline_paste_guard = v
                                            });
                                        })),
                                ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::PerLinePasteDelay,
                                tr(
                                    lang,
                                    "Interval between pasted lines.",
                                    "多行粘贴时的行间间隔。",
                                ),
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children([0u64, 5, 20, 50].map(|ms| {
                                    let active = s.paste_line_delay_ms == ms;
                                    let lbl = if ms == 0 {
                                        tr(lang, "Instant", "无延迟").to_string()
                                    } else {
                                        format!("{ms}ms")
                                    };
                                    segmented_option(
                                        SharedString::from(format!("int-delay-{ms}")),
                                        lbl,
                                        active,
                                        &palette,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.mutate_settings(cx, |cfg| {
                                                cfg.paste_line_delay_ms = ms
                                            });
                                        },
                                    ))
                                })),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::ClipboardImages,
                                    tr(
                                        lang,
                                        "Save pasted images and insert file path.",
                                        "保存剪贴板图片并粘贴路径。",
                                    ),
                                    &palette,
                                    false,
                                    small_switch("term-clipboard-images")
                                        .checked(s.paste_local_images_as_paths)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.mutate_settings(cx, |settings| {
                                                settings.paste_local_images_as_paths = *checked
                                            });
                                        })),
                                ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::AllowOsc52ClipboardWrites,
                                    tr(
                                        lang,
                                        "Allow remote apps to write clipboard.",
                                        "允许远端应用写入本地剪贴板。",
                                    ),
                                    &palette,
                                    false,
                                    small_switch("int-osc52")
                                        .checked(s.allow_osc52_clipboard)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            let v = *checked;
                                            this.mutate_settings(cx, |cfg| {
                                                cfg.allow_osc52_clipboard = v
                                            });
                                        })),
                                ),
                            ),
                    ),
            )
            // Group 2: Unified Command Assistance (both suggestion modes together + OSC 133 blocks)
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Command Assistance", "命令助手与提示"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::ShowCommandSuggestions,
                                    tr(
                                        lang,
                                        "Popup SSH history and snippet suggestions.",
                                        "弹出历史命令与片段候选。",
                                    ),
                                    &palette,
                                    false,
                                    small_switch("pref-history-show-suggestions")
                                        .checked(s.session_history.show_suggestions)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            let v = *checked;
                                            this.mutate_settings(cx, |cfg| {
                                                cfg.session_history.show_suggestions = v;
                                            });
                                        })),
                                ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::LocalHistorySuggestions,
                                    tr(
                                        lang,
                                        "Inline ghost completion from local history.",
                                        "输入时显示内联历史补全。",
                                    ),
                                    &palette,
                                    false,
                                    small_switch("term-local-history")
                                        .checked(s.local_history_suggestions)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.mutate_settings(cx, |settings| {
                                                settings.local_history_suggestions = *checked
                                            });
                                        })),
                                ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::ShellCommandBlocks,
                                    tr(
                                        lang,
                                        "OSC 133 command block markers.",
                                        "启用 OSC 133 命令块标记。",
                                    ),
                                    &palette,
                                    false,
                                    small_switch("term-command-blocks")
                                        .checked(s.shell_command_blocks)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.mutate_settings(cx, |settings| {
                                                settings.shell_command_blocks = *checked
                                            });
                                        })),
                                ),
                            ),
                    ),
            )
            // Group 3: Keyboard & Links
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Keyboard & Links", "按键与链接"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .when(cfg!(target_os = "macos"), |card| {
                                card.child(
                                    self.searchable_inset_row(
                                        SettingItem::MacOSOptionKeyAsMeta,
                                        tr(
                                            lang,
                                            "Send Option key as ESC Meta.",
                                            "将 Option 键作为 Meta 发送。",
                                        ),
                                        &palette,
                                        is_narrow,
                                        segmented_shell(&palette).children(
                                            [
                                                (false, tr(lang, "Off", "关闭")),
                                                (true, tr(lang, "Meta (ESC)", "作为 Meta")),
                                            ]
                                            .into_iter()
                                            .enumerate()
                                            .map(
                                                |(idx, (as_meta, label))| {
                                                    segmented_option(
                                                        ("int-opt-meta", idx),
                                                        label,
                                                        option_is_meta == as_meta,
                                                        &palette,
                                                    )
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.mutate_settings(cx, |cfg| {
                                                            cfg.option_as_meta = if as_meta {
                                                                OptionAsMeta::Both
                                                            } else {
                                                                OptionAsMeta::None
                                                            };
                                                        });
                                                    }))
                                                },
                                            ),
                                        ),
                                    ),
                                )
                                .child(inset_group_divider(&palette))
                            })
                            .child(
                                self.searchable_inset_row(
                                    SettingItem::CmdClickUrls,
                                    if cfg!(target_os = "macos") {
                                        tr(
                                            lang,
                                            "Open terminal URLs on ⌘+Click.",
                                            "按住 ⌘ 点击打开终端链接。",
                                        )
                                    } else {
                                        tr(
                                            lang,
                                            "Open terminal URLs on Ctrl+Click.",
                                            "按住 Ctrl 点击打开终端链接。",
                                        )
                                    },
                                    &palette,
                                    false,
                                    small_switch("int-cmd-url")
                                        .checked(s.cmd_click_urls)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            let v = *checked;
                                            this.mutate_settings(cx, |cfg| cfg.cmd_click_urls = v);
                                        })),
                                ),
                            ),
                    ),
            )
    }

    // -----------------------------------------------------------------------
    // 5. SSH, SFTP & Monitoring
    // -----------------------------------------------------------------------
    fn render_ssh_network(&mut self, is_narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let ssh = self.settings.ssh_defaults.clone();
        let auto_sftp = self.settings.auto_open_sftp_on_ssh;
        let lang = self.lang();
        let editor_cmd = ssh.external_editor_command.trim().to_string();
        let editor_display_name = if editor_cmd.is_empty() {
            None
        } else {
            Some(
                Path::new(&editor_cmd)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&editor_cmd)
                    .to_string(),
            )
        };

        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(16.0))
            .child(section_header(
                tr(lang, "SSH, SFTP & Monitoring", "SSH 与监控"),
                tr(lang, "SSH defaults, SFTP editor, and telemetry intervals.", "SSH 默认项、SFTP 编辑器与监控频率。"),
                &palette,
            ))
            // Group 1: SSH Defaults
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "SSH Defaults", "SSH 连接默认项"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(self.searchable_inset_row(
                                SettingItem::DefaultKeepaliveInterval,
                                tr(lang, "SSH heartbeat interval for new hosts.", "新建 SSH 连接的心跳间隔。"),
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children([0u64, 15, 30, 60].map(|secs| {
                                    let active = ssh.default_keepalive_secs == secs;
                                    let lbl = if secs == 0 {
                                        tr(lang, "Off", "关闭").to_string()
                                    } else {
                                        format!("{secs}s")
                                    };
                                    segmented_option(
                                        SharedString::from(format!("ssh-ka-{secs}")),
                                        lbl,
                                        active,
                                        &palette,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.mutate_settings(cx, |cfg| {
                                                cfg.ssh_defaults.default_keepalive_secs = secs;
                                            });
                                        },
                                    ))
                                })),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::DefaultAutoReconnect,
                                tr(lang, "Reconnect automatically on network drop.", "断线时自动尝试重连。"),
                                &palette,
                                false,
                                small_switch("ssh-auto-reconnect")
                                    .checked(ssh.default_auto_reconnect)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        let v = *checked;
                                        this.mutate_settings(cx, |cfg| {
                                            cfg.ssh_defaults.default_auto_reconnect = v;
                                        });
                                    })),
                            )),
                    ),
            )
            // Group 2: All SFTP & External Editor controls together
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "SFTP & External Editor", "SFTP 与外部编辑器"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(self.searchable_inset_row(
                                SettingItem::AutoOpenLeftSftpOnSsh,
                                tr(lang, "Open SFTP sidebar automatically on SSH.", "连接 SSH 时自动展开左侧 SFTP。"),
                                &palette,
                                false,
                                small_switch("gen-auto-left-sftp")
                                    .checked(auto_sftp)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        let v = *checked;
                                        this.mutate_settings(cx, |cfg| {
                                            cfg.auto_open_sftp_on_ssh = v
                                        });
                                    })),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::SftpAutoUploadOnLocalSave,
                                tr(lang, "Auto-upload edited SFTP files on save.", "本地保存后自动回传远程文件。"),
                                &palette,
                                false,
                                small_switch("ssh-sftp-autoupload")
                                    .checked(ssh.sftp_auto_upload_on_save)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        let v = *checked;
                                        this.mutate_settings(cx, |cfg| {
                                            cfg.ssh_defaults.sftp_auto_upload_on_save = v;
                                        });
                                    })),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::ExternalEditorCommand,
                                tr(lang, "App used to open SFTP files externally.", "外部打开远程文件使用的应用。"),
                                &palette,
                                false,
                                h_flex()
                                    .items_center()
                                    .gap(px(SPACE_2))
                                    .child(
                                        Button::new("ssh-editor-choose")
                                            .small()
                                            .outline()
                                            .label(tr(lang, "Choose Editor…", "选择编辑器…"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.choose_external_editor(window, cx);
                                            })),
                                    )
                                    .when(!editor_cmd.is_empty(), |row| {
                                        row.child(
                                            Button::new("ssh-editor-reset")
                                                .small()
                                                .ghost()
                                                .label(tr(lang, "Use Default", "恢复默认"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if this.mutate_settings(cx, |cfg| {
                                                        cfg.ssh_defaults
                                                            .external_editor_command
                                                            .clear();
                                                    }) {
                                                        let l = this.lang();
                                                        this.set_banner(
                                                            BannerTone::Success,
                                                            tr(
                                                                l,
                                                                "External editor reset to system default.",
                                                                "已恢复使用系统默认编辑器。",
                                                            ),
                                                        );
                                                    }
                                                })),
                                        )
                                    }),
                            ))
                            .child(
                                div().w_full().px(px(14.0)).pb(px(12.0)).child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .gap(px(SPACE_2))
                                        .items_center()
                                        .rounded(palette.radius_control())
                                        .bg(palette.bg_2)
                                        .border_1()
                                        .border_color(palette.border_hairline)
                                        .child(status_chip(
                                            editor_display_name.unwrap_or_else(|| {
                                                tr(lang, "System Default", "系统默认").to_string()
                                            }),
                                            if editor_cmd.is_empty() {
                                                StatusChip::Neutral
                                            } else {
                                                StatusChip::Accent
                                            },
                                            &palette,
                                        ))
                                        .child(
                                            truncate_text(if editor_cmd.is_empty() {
                                                tr(
                                                    lang,
                                                    "Opens with your OS default associated app",
                                                    "使用系统文件类型关联的默认应用程序打开",
                                                )
                                                .to_string()
                                            } else {
                                                editor_cmd.clone()
                                            })
                                            .font_family(ui_mono_font())
                                            .text_size(px(FONT_CAPTION_PX))
                                            .text_color(palette.text_muted),
                                        ),
                                ),
                            ),
                    ),
            )
            // Group 3: Remote Monitoring Polling Intervals
            .child(self.render_remote_monitoring_card(is_narrow, cx))
    }

    // -----------------------------------------------------------------------
    // 6. Vault & Security (unified flat inset_group_card across all groups)
    // -----------------------------------------------------------------------
    fn render_vault_security(
        &mut self,
        is_narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let fg = palette.text_primary;
        let muted = palette.text_muted;
        let vsec = self.settings.vault_security.clone();
        let status = self.vault.status();
        let lang = self.lang();

        let (status_text, status_tone) = match status {
            VaultStatus::Unlocked => (tr(lang, "Unlocked", "已解锁"), StatusChip::Ok),
            VaultStatus::Locked => (tr(lang, "Locked", "已锁定"), StatusChip::Warn),
            VaultStatus::Uninitialized => (tr(lang, "Not Set Up", "未初始化"), StatusChip::Neutral),
        };

        let known_hosts_group = {
            let mut card = inset_group_card(&palette);
            if status == VaultStatus::Unlocked {
                let raw_filter = self.known_host_filter_input.read(cx).value().to_string();
                let filter = raw_filter.trim().to_lowercase();
                let all_hosts = self.vault.list_known_hosts().unwrap_or_default();
                let total_count = all_hosts.len();
                let list: Vec<_> = all_hosts
                    .into_iter()
                    .filter(|k| {
                        filter.is_empty()
                            || k.host.to_lowercase().contains(&filter)
                            || k.fingerprint_sha256.to_lowercase().contains(&filter)
                    })
                    .collect();

                card = card.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .px(px(14.0))
                        .py(px(11.0))
                        .flex_wrap()
                        .gap(px(8.0))
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(SPACE_2))
                                .child(
                                    div()
                                        .text_size(px(FONT_ITEM_PX))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .child(tr(lang, "Pinned Host Keys", "已信任主机密钥")),
                                )
                                .child(status_chip(
                                    total_count.to_string(),
                                    StatusChip::Neutral,
                                    &palette,
                                )),
                        )
                        .child(
                            div().w(px(220.0)).max_w_full().child(
                                small_input(&self.known_host_filter_input)
                                    .prefix(
                                        SettingsIcon::Search
                                            .icon()
                                            .xsmall()
                                            .text_color(palette.text_muted),
                                    )
                                    .cleanable(true),
                            ),
                        ),
                );

                if let Some(pipit_core::HostKeyChallenge::Mismatch {
                    host,
                    port,
                    key_type,
                    expected_fingerprint,
                    received_fingerprint,
                    ..
                }) = self.known_host_replacement.as_ref()
                {
                    card = card.child(inset_group_divider(&palette)).child(
                        div().w_full().px(px(14.0)).py(px(11.0)).child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.0))
                                .p(px(12.0))
                                .rounded(palette.radius_control())
                                .bg(palette.danger_bg)
                                .border_1()
                                .border_color(palette.danger_dot.opacity(0.45))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.danger_fg)
                                        .child(format!(
                                            "{}: {host}:{port} ({key_type})",
                                            tr(lang, "Host Key Changed", "主机密钥已变更")
                                        )),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_size(px(FONT_CAPTION_PX))
                                        .font_family(ui_mono_font())
                                        .text_color(palette.text_secondary)
                                        .child(format!(
                                            "{}: {expected_fingerprint}",
                                            tr(lang, "Previous", "旧指纹")
                                        )),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_size(px(FONT_CAPTION_PX))
                                        .font_family(ui_mono_font())
                                        .text_color(palette.danger_fg)
                                        .child(format!(
                                            "{}: {received_fingerprint}",
                                            tr(lang, "Received", "新指纹")
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .flex_wrap()
                                        .gap(px(SPACE_2))
                                        .pt(px(2.0))
                                        .child(
                                            Button::new("known-host-accept-replacement")
                                                .danger()
                                                .xsmall()
                                                .label(tr(
                                                    lang,
                                                    "Trust Verified Replacement",
                                                    "信任已核实的新密钥",
                                                ))
                                                .on_click(cx.listener(|settings, _, _, cx| {
                                                    let Some(
                                                        pipit_core::HostKeyChallenge::Mismatch {
                                                            host,
                                                            port,
                                                            key_type,
                                                            expected_vault_pin,
                                                            expected_fingerprint,
                                                            received_fingerprint,
                                                            public_key_base64,
                                                        },
                                                    ) = settings.known_host_replacement.clone()
                                                    else {
                                                        return;
                                                    };
                                                    let l = settings.lang();
                                                    match settings.vault.replace_known_host(
                                                        host,
                                                        port,
                                                        key_type,
                                                        public_key_base64,
                                                        received_fingerprint,
                                                        expected_vault_pin.then_some(
                                                            expected_fingerprint.as_str(),
                                                        ),
                                                    ) {
                                                        Ok(_) => {
                                                            settings.known_host_replacement = None;
                                                            settings.set_banner(
                                                                BannerTone::Success,
                                                                tr(
                                                                    l,
                                                                    "Updated trusted host key. Retry the connection from its tab.",
                                                                    "已更新信任密钥，请从原标签页重新连接。",
                                                                ),
                                                            );
                                                        }
                                                        Err(error) => {
                                                            settings.set_banner(
                                                                BannerTone::Danger,
                                                                localize_vault_error(&error, l),
                                                            );
                                                        }
                                                    }
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("known-host-keep-old")
                                                .ghost()
                                                .xsmall()
                                                .label(tr(lang, "Keep Existing Key", "保留旧密钥"))
                                                .on_click(cx.listener(|settings, _, _, cx| {
                                                    settings.known_host_replacement = None;
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                        ),
                    );
                }

                if list.is_empty() {
                    card = card.child(inset_group_divider(&palette)).child(
                        div()
                            .w_full()
                            .px(px(14.0))
                            .py(px(12.0))
                            .text_xs()
                            .text_color(muted)
                            .child(if !filter.is_empty() && total_count > 0 {
                                tr(
                                    lang,
                                    "No trusted host keys match this filter.",
                                    "没有匹配当前筛选条件的已知主机密钥。",
                                )
                            } else {
                                tr(
                                    lang,
                                    "No trusted SSH host keys recorded yet.",
                                    "暂无已信任的 SSH 主机密钥记录。",
                                )
                            }),
                    );
                } else {
                    for kh in list {
                        let kid = kh.meta.id;
                        let host_display = format!("{}:{}", kh.host, kh.port);
                        card = card.child(inset_group_divider(&palette)).child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .overflow_hidden()
                                .gap(px(10.0))
                                .px(px(14.0))
                                .py(px(10.0))
                                .items_center()
                                .justify_between()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .gap(px(2.0))
                                        .child(
                                            truncate_text(format!(
                                                "{}:{} ({})",
                                                kh.host, kh.port, kh.key_type
                                            ))
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(fg),
                                        )
                                        .child(
                                            truncate_text(kh.fingerprint_sha256)
                                                .text_size(px(FONT_CAPTION_PX))
                                                .font_family(ui_mono_font())
                                                .text_color(muted),
                                        )
                                        .when_some(
                                            chrono::DateTime::from_timestamp_millis(
                                                kh.meta.updated_at_ms,
                                            ),
                                            |row, updated| {
                                                row.child(
                                                    div()
                                                        .text_size(px(10.0))
                                                        .text_color(muted)
                                                        .child(format!(
                                                            "{} {}",
                                                            tr(lang, "Trusted", "信任时间"),
                                                            updated.format("%Y-%m-%d %H:%M UTC")
                                                        )),
                                                )
                                            },
                                        ),
                                )
                                .child(
                                    div().flex_shrink_0().child(
                                        Button::new(SharedString::from(format!("kh-revoke-{kid}")))
                                            .ghost()
                                            .xsmall()
                                            .label(tr(lang, "Revoke", "撤销信任"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let l = this.lang();
                                                let prompt_msg = if l.is_zh() {
                                                    format!("确定撤销对 {host_display} 的主机密钥信任吗？下次连接需重新确认指纹。")
                                                } else {
                                                    format!("Revoke trusted host key for {host_display}? You will be prompted to verify it on next connect.")
                                                };
                                                let answer = window.prompt(
                                                    PromptLevel::Warning,
                                                    tr(
                                                        l,
                                                        "Revoke trusted SSH host key?",
                                                        "撤销 SSH 主机密钥信任？",
                                                    ),
                                                    Some(&prompt_msg),
                                                    &[
                                                        tr(l, "Cancel", "取消"),
                                                        tr(l, "Revoke", "撤销信任"),
                                                    ],
                                                    cx,
                                                );
                                                cx.spawn_in(window, async move |this, cx| {
                                                    if answer.await.ok() != Some(1) {
                                                        return;
                                                    }
                                                    let _ = this.update_in(cx, |this, _, cx| {
                                                        let l = this.lang();
                                                        match this.vault.delete_known_host(kid) {
                                                            Ok(()) => this.set_banner(
                                                                BannerTone::Success,
                                                                tr(
                                                                    l,
                                                                    "Revoked trusted host key.",
                                                                    "已撤销该主机的密钥信任。",
                                                                ),
                                                            ),
                                                            Err(error) => this.set_banner(
                                                                BannerTone::Danger,
                                                                localize_vault_error(&error, l),
                                                            ),
                                                        }
                                                        cx.notify();
                                                    });
                                                })
                                                .detach();
                                            })),
                                    ),
                                ),
                        );
                    }
                }
            } else {
                // Vault locked/uninitialized: surface pending mismatch warning clearly if present!
                if let Some(pipit_core::HostKeyChallenge::Mismatch { host, port, .. }) =
                    self.known_host_replacement.as_ref()
                {
                    card = card
                        .child(
                            div()
                                .w_full()
                                .px(px(14.0))
                                .py(px(10.0))
                                .bg(palette.warning_bg)
                                .text_size(px(FONT_CAPTION_PX))
                                .text_color(palette.warning_fg)
                                .child(if lang.is_zh() {
                                    format!("有一项待审阅的主机密钥变更（{host}:{port}）。请在主窗口解锁保险库后查看并处理。")
                                } else {
                                    format!("A host key change for {host}:{port} is waiting for review. Unlock the Vault in the main window to inspect it.")
                                }),
                        )
                        .child(inset_group_divider(&palette));
                }
                card = card.child(
                    div()
                        .w_full()
                        .px(px(14.0))
                        .py(px(12.0))
                        .text_xs()
                        .text_color(muted)
                        .child(tr(
                            lang,
                            "Unlock the Vault in the main window to change the Master Password or manage trusted SSH Known Hosts.",
                            "请在主窗口解锁保险库后再修改主密码或管理已信任的 SSH 主机密钥。",
                        )),
                );
            }

            self.searchable_block(
                SettingItem::KnownHosts,
                &palette,
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Trusted SSH Known Hosts", "受信任的 SSH 主机密钥"),
                        &palette,
                    ))
                    .child(card),
            )
        };

        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(16.0))
            .child(section_header(
                tr(lang, "Vault & Security", "安全与保险库"),
                tr(
                    lang,
                    "Workspace locking, biometrics, master password, and SSH keys.",
                    "工作台锁定、生物识别、主密码与主机密钥。",
                ),
                &palette,
            ))
            // Group 1: Vault Protection
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Vault Protection", "保险库保护"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(self.searchable_inset_row(
                                SettingItem::VaultStatus,
                                tr(
                                    lang,
                                    "Locking hides the workspace while MCP and background tasks keep running. Quitting the app clears decrypted secrets from memory.",
                                    "锁定界面会隐藏工作台，MCP 与后台任务继续运行；退出应用后内存中的明文密钥会被清除。",
                                ),
                                &palette,
                                false,
                                h_flex()
                                    .gap(px(8.0))
                                    .items_center()
                                    .child(status_chip(status_text, status_tone, &palette))
                                    .when(status == VaultStatus::Unlocked, |el| {
                                        el.child(
                                            Button::new("sec-lock-now")
                                                .xsmall()
                                                .outline()
                                                .label(tr(lang, "Lock Workspace Now", "立即锁定界面"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    if crate::shell::WorkspaceServices::has_attached_shell(cx) {
                                                        window.defer(cx, |window, cx| {
                                                            crate::shell::WorkspaceServices::lock_ui_in_window(window, cx);
                                                        });
                                                    } else {
                                                        this.vault.lock();
                                                        cx.notify();
                                                    }
                                                })),
                                        )
                                    }),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::AutoLockAfterInactivity,
                                tr(lang, "Lock the workspace automatically when idle; background tasks continue.", "空闲超时后自动锁定工作台，后台任务继续运行。"),
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children(
                                    [0u32, 5, 15, 30, 60].map(|mins| {
                                        let active = vsec.auto_lock_minutes == mins;
                                        let lbl = if mins == 0 {
                                            tr(lang, "Never", "永不").to_string()
                                        } else {
                                            format!("{mins}m")
                                        };
                                        segmented_option(
                                            SharedString::from(format!("sec-lock-{mins}")),
                                            lbl,
                                            active,
                                            &palette,
                                        )
                                        .on_click(cx.listener(
                                            move |this, _, _, cx| {
                                                let dur = if mins == 0 {
                                                    None
                                                } else {
                                                    Some(Duration::from_secs(u64::from(mins) * 60))
                                                };
                                                this.vault.set_idle_lock_timeout(dur);
                                                this.mutate_settings(cx, |cfg| {
                                                    cfg.vault_security.auto_lock_minutes = mins;
                                                });
                                            },
                                        ))
                                    }),
                                ),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::LockOnSystemSleepAndWake,
                                tr(lang, "Lock the workspace on sleep or wake.", "系统休眠或唤醒时自动锁定工作台。"),
                                &palette,
                                false,
                                small_switch("sec-lock-on-sleep")
                                    .checked(vsec.lock_on_sleep)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.mutate_settings(cx, |cfg| {
                                            cfg.vault_security.lock_on_sleep = *checked
                                        });
                                    })),
                            ))
                            .when(
                                status == VaultStatus::Unlocked
                                    && pipit_vault::biometric_platform_supported(),
                                |el| {
                                    let enabled = self.vault.has_biometric_unlock();
                                    let enrolling = self.biometric_enrollment_attempt.is_some();
                                    el.child(inset_group_divider(&palette)).child(
                                        self.searchable_inset_row(
                                            SettingItem::BiometricUnlock,
                                            tr(lang, "Touch ID / Windows Hello quick unlock.", "使用 Touch ID / Windows Hello 解锁。"),
                                            &palette,
                                            true,
                                            h_flex()
                                                .w_full()
                                                .min_w_0()
                                                .items_center()
                                                .gap(px(8.0))
                                                .when(!enabled, |row| {
                                                    row.child(
                                                        div().flex_1().min_w_0().child(
                                                            small_input(&self.biometric_pw_input)
                                                                .mask_toggle()
                                                                .disabled(enrolling),
                                                        ),
                                                    )
                                                })
                                                .when(enabled, |row| {
                                                    row.child(status_chip(
                                                        format!(
                                                            "{} · {}",
                                                            pipit_vault::biometric_label(),
                                                            tr(lang, "Enabled", "已启用")
                                                        ),
                                                        StatusChip::Ok,
                                                        &palette,
                                                    ))
                                                })
                                                .child(
                                                    Button::new("sec-biometric-enroll")
                                                        .small()
                                                        .map(|b| {
                                                            if enabled {
                                                                b.outline()
                                                            } else {
                                                                b.primary()
                                                            }
                                                        })
                                                        .loading(enrolling)
                                                        .disabled(enrolling)
                                                        .label(if enabled {
                                                            tr(lang, "Disable", "停用")
                                                        } else {
                                                            tr(lang, "Enable", "启用")
                                                        })
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                let l = this.lang();
                                                                if enabled {
                                                                    match this
                                                                        .vault
                                                                        .revoke_biometric_unlock()
                                                                    {
                                                                        Ok(()) => this.set_banner(
                                                                            BannerTone::Info,
                                                                            tr(
                                                                                l,
                                                                                "Biometric quick unlock disabled.",
                                                                                "已停用生物识别快捷解锁。",
                                                                            ),
                                                                        ),
                                                                        Err(err) => this.set_banner(
                                                                            BannerTone::Danger,
                                                                            localize_vault_error(
                                                                                &err, l,
                                                                            ),
                                                                        ),
                                                                    }
                                                                    this.clear_master_password_inputs(
                                                                        window, cx,
                                                                    );
                                                                    cx.notify();
                                                                } else {
                                                                    this.enroll_biometric_unlock(
                                                                        window, cx,
                                                                    );
                                                                }
                                                            },
                                                        )),
                                                ),
                                        ),
                                    )
                                },
                            ),
                    ),
            )
            // Group 2: Change Master Password (button-triggered modal)
            .when(status == VaultStatus::Unlocked, |el| {
                el.child(self.searchable_block(
                    SettingItem::ChangeMasterPassword,
                    &palette,
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .child(setting_group_title(
                            tr(lang, "Master Password", "主密码管理"),
                            &palette,
                        ))
                        .child(
                            inset_group_card(&palette).child(
                                div().w_full().min_w_0().px(px(14.0)).py(px(11.0)).child(
                                    setting_row(
                                        tr(lang, "Change Master Password", "修改主密码"),
                                        tr(lang, "Update your Vault master password.", "更换保险库主密码。"),
                                        &palette,
                                        false,
                                        Button::new("sec-toggle-pw-form")
                                            .small()
                                            .primary()
                                            .label(tr(lang, "Change Password…", "修改主密码…"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.pw_change_open = true;
                                                window.focus(
                                                    &this.current_pw_input.focus_handle(cx),
                                                    cx,
                                                );
                                                cx.notify();
                                            })),
                                    ),
                                ),
                            ),
                        ),
                ))
            })
            // Group 3: Trusted SSH Known Hosts
            .child(known_hosts_group)
    }

    pub(super) fn render_change_master_password_modal(
        &self,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let fg = palette.text_primary;
        let muted = palette.text_muted;
        let lang = self.lang();
        let new_pw_val = self.new_pw_input.read(cx).value().to_string();
        let confirm_pw_val = self.confirm_pw_input.read(cx).value().to_string();
        let score = password_strength_score(&new_pw_val);
        let passwords_match = !confirm_pw_val.is_empty() && new_pw_val == confirm_pw_val;
        let passwords_mismatch = !confirm_pw_val.is_empty() && new_pw_val != confirm_pw_val;
        let (strength_label, strength_color) = match score {
            0 => ("", palette.border_subtle),
            1 => (tr(lang, "Weak", "较弱"), palette.danger_dot),
            2 => (tr(lang, "Fair", "一般"), palette.warning_dot),
            3 => (tr(lang, "Good", "良好"), palette.info_dot),
            _ => (tr(lang, "Strong", "高强度"), palette.success_dot),
        };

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
                            .child(SettingsIcon::Vault.icon().xsmall().text_color(palette.accent)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .text_size(px(FONT_ITEM_PX + 1.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(fg)
                                    .child(tr(
                                        lang,
                                        "Update Vault Master Password",
                                        "更新保险库主密码",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(FONT_CAPTION_PX))
                                    .text_color(muted)
                                    .child(tr(
                                        lang,
                                        "Argon2id key derivation & AES-256-GCM wrapping; stored records stay intact.",
                                        "采用 Argon2id 密钥派生与 AES-256-GCM 封装，已保存记录无需重加密。",
                                    )),
                            ),
                    ),
            )
            .child(
                Button::new("sec-close-pw-form")
                    .ghost()
                    .xsmall()
                    .icon(SettingsIcon::Close.icon())
                    .accessibility_label(tr(lang, "Close", "关闭"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.pw_change_open = false;
                        this.clear_master_password_inputs(window, cx);
                        cx.notify();
                    })),
            );

        let body =
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(14.0))
                .when_some(self.render_status_banner(&palette, cx), |col, b| {
                    col.child(b)
                })
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(SPACE_1))
                        .child(
                            div()
                                .text_size(px(FONT_CAPTION_PX))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_secondary)
                                .child(tr(lang, "Current Master Password", "当前主密码")),
                        )
                        .child(
                            small_input(&self.current_pw_input)
                                .mask_toggle()
                                .disabled(self.pw_change_busy),
                        ),
                )
                .child(inset_group_divider(&palette))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(SPACE_3))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(SPACE_1))
                                .child(
                                    div()
                                        .text_size(px(FONT_CAPTION_PX))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary)
                                        .child(tr(lang, "New Master Password", "新主密码")),
                                )
                                .child(
                                    small_input(&self.new_pw_input)
                                        .mask_toggle()
                                        .disabled(self.pw_change_busy),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(SPACE_1))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(FONT_CAPTION_PX))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.text_secondary)
                                                .child(tr(
                                                    lang,
                                                    "Confirm New Password",
                                                    "确认新主密码",
                                                )),
                                        )
                                        .when(passwords_match, |r| {
                                            r.child(
                                                div()
                                                    .text_size(px(FONT_MICRO_PX))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(palette.success_fg)
                                                    .child(tr(lang, "Matches", "两次输入一致")),
                                            )
                                        })
                                        .when(passwords_mismatch, |r| {
                                            r.child(
                                                div()
                                                    .text_size(px(FONT_MICRO_PX))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(palette.danger_fg)
                                                    .child(tr(lang, "Mismatch", "两次输入不一致")),
                                            )
                                        }),
                                )
                                .child(
                                    small_input(&self.confirm_pw_input)
                                        .mask_toggle()
                                        .disabled(self.pw_change_busy),
                                ),
                        ),
                )
                .when(score > 0, |col| {
                    col.child(
                        v_flex()
                            .w_full()
                            .gap(px(5.0))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(FONT_MICRO_PX))
                                            .text_color(muted)
                                            .child(tr(lang, "Password Strength", "密码强度")),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(FONT_MICRO_PX))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(strength_color)
                                            .child(strength_label),
                                    ),
                            )
                            .child(h_flex().w_full().gap(px(4.0)).children((1u8..=4).map(
                                |step| {
                                    div()
                                        .flex_1()
                                        .h(px(4.0))
                                        .rounded_full()
                                        .bg(if step <= score {
                                            strength_color
                                        } else {
                                            palette.bg_4
                                        })
                                },
                            ))),
                    )
                });

        let footer = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(SPACE_2))
            .child(
                div()
                    .text_size(px(FONT_CAPTION_PX))
                    .text_color(muted)
                    .child(tr(
                        lang,
                        "Min 4 chars; 12+ mixed recommended.",
                        "至少 4 位字符，建议 12 位以上组合。",
                    )),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(SPACE_2))
                    .child(
                        Button::new("sec-cancel-pw")
                            .small()
                            .ghost()
                            .disabled(self.pw_change_busy)
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pw_change_open = false;
                                this.clear_master_password_inputs(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("sec-rotate-pw")
                            .small()
                            .primary()
                            .loading(self.pw_change_busy)
                            .disabled(self.pw_change_busy)
                            .label(tr(lang, "Update Master Password", "更新主密码"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_change_master_password(window, cx);
                            })),
                    ),
            )
            .into_any_element();

        modal_shell(
            "pref-change-pw-modal",
            px(500.0),
            viewport,
            &palette,
            header,
            body,
            Some(footer),
        )
        .into_any_element()
    }

    // -----------------------------------------------------------------------
    // 7. Session History & Recording (standalone top-level section)
    // -----------------------------------------------------------------------
    pub(super) fn render_session_history(
        &self,
        is_narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let hist = self.settings.session_history.clone();

        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(16.0))
            .child(section_header(
                tr(lang, "Session History & Recording", "会话历史与录制"),
                tr(lang, "Local command history and .cast session recording.", "本地命令历史与 .cast 会话录制。"),
                &palette,
            ))
            // Card 1: Command History
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Command History", "命令历史记录"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(self.searchable_inset_row(
                                SettingItem::SaveVerifiedCommands,
                                tr(lang, "Keep verified SSH commands locally.", "仅在本机记录已核实 SSH 命令。"),
                                &palette,
                                false,
                                small_switch("pref-history-save-commands")
                                    .checked(hist.save_commands)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        let v = *checked;
                                        this.mutate_settings(cx, |cfg| {
                                            cfg.session_history.save_commands = v;
                                        });
                                    })),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::CommandHistoryLimit,
                                tr(lang, "Max commands kept per host.", "单主机保留命令上限。"),
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children(
                                    [1_000usize, 5_000, 10_000].map(|limit| {
                                        let active = hist.command_max_count == limit;
                                        segmented_option(
                                            SharedString::from(format!(
                                                "pref-history-limit-{limit}"
                                            )),
                                            format!("{}k", limit / 1000),
                                            active,
                                            &palette,
                                        )
                                        .on_click(cx.listener(
                                            move |this, _, _, cx| {
                                                this.mutate_settings(cx, |cfg| {
                                                    cfg.session_history.command_max_count = limit;
                                                });
                                            },
                                        ))
                                    }),
                                ),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::CommandRetentionDays,
                                tr(lang, "Auto-delete older command history.", "自动清理过期命令历史。"),
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children(
                                    [30u32, 90, 180, 365].map(|days| {
                                        let active = hist.command_retention_days == days;
                                        let label = if lang.is_zh() {
                                            format!("{days} 天")
                                        } else {
                                            format!("{days}d")
                                        };
                                        segmented_option(
                                            SharedString::from(format!(
                                                "pref-history-cmd-days-{days}"
                                            )),
                                            label,
                                            active,
                                            &palette,
                                        )
                                        .on_click(cx.listener(
                                            move |this, _, _, cx| {
                                                this.mutate_settings(cx, |cfg| {
                                                    cfg.session_history.command_retention_days =
                                                        days;
                                                });
                                            },
                                        ))
                                    }),
                                ),
                            )),
                    ),
            )
            // Card 2: Session Recording
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Session Recording (.cast)", "会话录制 (.cast)"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(
                                h_flex()
                                    .w_full()
                                    .px(px(14.0))
                                    .py(px(10.0))
                                    .gap(px(SPACE_2))
                                    .items_start()
                                    .bg(palette.bg_2.opacity(0.65))
                                    .child(
                                        div().flex_shrink_0().pt(px(1.0)).child(
                                            SettingsIcon::Info
                                                .icon()
                                                .xsmall()
                                                .text_color(palette.text_muted),
                                        ),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(FONT_CAPTION_PX))
                                            .text_color(palette.text_muted)
                                            .child(tr(
                                                lang,
                                                "Optional .cast session recordings are saved as local plaintext files and are NOT encrypted by Vault locking.",
                                                "可选的 .cast 终端录像以明文文件保存在本机磁盘，不参与云同步，也不受保险库锁定加密保护。",
                                            )),
                                    ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::AutoRecordSessions,
                                tr(lang, "Record new sessions to local .cast files.", "自动录制新会话为本地 .cast 文件。"),
                                &palette,
                                false,
                                small_switch("pref-history-auto-record")
                                    .checked(hist.auto_record)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        let enable = *checked;
                                        if enable
                                            && !this
                                                .settings
                                                .session_history
                                                .recording_notice_accepted
                                        {
                                            this.pending_auto_record_consent = true;
                                            cx.notify();
                                        } else {
                                            this.pending_auto_record_consent = false;
                                            this.mutate_settings(cx, |cfg| {
                                                cfg.session_history.auto_record = enable;
                                            });
                                        }
                                    })),
                            ))
                            .when(self.pending_auto_record_consent, |card| {
                                card.child(inset_group_divider(&palette)).child(
                                    v_flex()
                                        .w_full()
                                        .min_w_0()
                                        .px(px(14.0))
                                        .py(px(11.0))
                                        .gap(px(SPACE_2))
                                        .bg(palette.warning_bg)
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.warning_fg)
                                                .child(tr(
                                                    lang,
                                                    "Confirm Plaintext Session Recording",
                                                    "确认开启明文会话录制",
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(FONT_CAPTION_PX))
                                                .text_color(palette.text_secondary)
                                                .child(tr(
                                                    lang,
                                                    "Terminal recordings (.cast) capture screen output in plaintext on local disk and may contain sensitive command output. Continue?",
                                                    "终端录像（.cast）会以明文形式保存屏幕输出到本地磁盘，可能包含敏感日志或凭据。确认继续开启吗？",
                                                )),
                                        )
                                        .child(
                                            h_flex()
                                                .gap(px(SPACE_2))
                                                .child(
                                                    Button::new("confirm-auto-record-consent")
                                                        .small()
                                                        .primary()
                                                        .label(tr(
                                                            lang,
                                                            "I Understand, Enable",
                                                            "已知晓，确认开启",
                                                        ))
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.pending_auto_record_consent =
                                                                false;
                                                            this.mutate_settings(cx, |cfg| {
                                                                cfg.session_history
                                                                    .recording_notice_accepted =
                                                                    true;
                                                                cfg.session_history.auto_record =
                                                                    true;
                                                            });
                                                        })),
                                                )
                                                .child(
                                                    Button::new("cancel-auto-record-consent")
                                                        .small()
                                                        .ghost()
                                                        .label(tr(lang, "Cancel", "取消"))
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.pending_auto_record_consent =
                                                                false;
                                                            cx.notify();
                                                        })),
                                                ),
                                        ),
                                )
                            })
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::RecordingRetentionDays,
                                tr(lang, "Auto-delete older recordings.", "自动清理过期录像文件。"),
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children(
                                    [7u32, 30, 90].map(|days| {
                                        let active = hist.recording_retention_days == days;
                                        let label = if lang.is_zh() {
                                            format!("{days} 天")
                                        } else {
                                            format!("{days}d")
                                        };
                                        segmented_option(
                                            SharedString::from(format!(
                                                "pref-history-rec-days-{days}"
                                            )),
                                            label,
                                            active,
                                            &palette,
                                        )
                                        .on_click(cx.listener(
                                            move |this, _, _, cx| {
                                                this.mutate_settings(cx, |cfg| {
                                                    cfg.session_history.recording_retention_days =
                                                        days;
                                                });
                                            },
                                        ))
                                    }),
                                ),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::RecordingCapacityLimit,
                                tr(lang, "Max disk space for recordings.", "录像最大磁盘占用。"),
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children(
                                    [(512u32, "512 MiB"), (2048, "2 GiB"), (8192, "8 GiB")].map(
                                        |(mib, label)| {
                                            let active = hist.recording_max_mib == mib;
                                            segmented_option(
                                                SharedString::from(format!(
                                                    "pref-history-rec-cap-{mib}"
                                                )),
                                                label,
                                                active,
                                                &palette,
                                            )
                                            .on_click(cx.listener(
                                                move |this, _, _, cx| {
                                                    this.mutate_settings(cx, |cfg| {
                                                        cfg.session_history.recording_max_mib = mib;
                                                    });
                                                },
                                            ))
                                        },
                                    ),
                                ),
                            )),
                    ),
            )
    }

    // -----------------------------------------------------------------------
    // 8. Keybindings & About
    // -----------------------------------------------------------------------
    fn render_keybindings_about(
        &mut self,
        is_narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let fg = palette.text_primary;
        let muted = palette.text_muted;
        let lang = self.lang();

        let bindings = [
            (
                shortcut_label("⌘,", "Ctrl+,"),
                tr(lang, "Open Preferences Window", "打开独立偏好设置窗口"),
            ),
            (
                shortcut_label("⌘K", "Ctrl+Shift+K"),
                tr(lang, "Quick Connect Fuzzy Palette", "快速连接模糊搜索"),
            ),
            (
                shortcut_label("⌘⇧P", "Ctrl+Shift+P"),
                tr(lang, "Command Palette", "打开命令面板"),
            ),
            (
                shortcut_label("⌘⇧H", "Ctrl+Shift+H"),
                tr(lang, "Switch to Hosts Home Page", "切换到主机首页"),
            ),
            (
                shortcut_label("⌘1–⌘9", "Alt+1–Alt+9"),
                tr(lang, "Select Session Tab", "切换会话标签"),
            ),
            (
                shortcut_label("⌘T", "Ctrl+Shift+T"),
                tr(lang, "New Local Terminal Tab", "新建本地终端标签页"),
            ),
            (
                shortcut_label("⌘D", "Ctrl+Shift+D"),
                tr(lang, "Split Pane Horizontally", "向右水平分屏"),
            ),
            (
                shortcut_label("⌘⇧D", "Alt+Shift+D"),
                tr(lang, "Split Pane Vertically", "向下垂直分屏"),
            ),
            (
                shortcut_label("⌘W", "Ctrl+Shift+W"),
                tr(lang, "Close Active Tab / Pane", "关闭当前标签页 / 窗格"),
            ),
            (
                shortcut_label("⌘B", "Ctrl+Shift+B"),
                tr(
                    lang,
                    "Toggle Left Panel (Groups / SFTP)",
                    "开关左侧面板（分组 / SFTP）",
                ),
            ),
            (
                shortcut_label("⌘⇧S", "Ctrl+Shift+S"),
                tr(lang, "Toggle Left SFTP Panel", "开关左侧 SFTP 面板"),
            ),
            (
                shortcut_label("⌘F", "Ctrl+Shift+F"),
                tr(lang, "Find in Active Terminal", "在当前终端内查找"),
            ),
            (
                shortcut_label("⌘C / ⌘V", "Ctrl+Shift+C / V"),
                tr(lang, "Copy / Paste in Terminal", "终端内复制 / 粘贴"),
            ),
            (
                shortcut_label("⌘⌥P", "Ctrl+Alt+P"),
                tr(lang, "Fill Saved Credential from Vault", "从保险库填充凭据"),
            ),
            (
                shortcut_label("⌘⇧J", "Ctrl+Shift+J"),
                tr(lang, "Open Snippets Library", "打开代码片段库"),
            ),
            (
                shortcut_label("⌘⇧R", "Ctrl+Shift+R"),
                tr(lang, "Toggle Session Recording", "开始 / 停止会话录制"),
            ),
            (
                shortcut_label("Ctrl+Shift+Space", "Ctrl+Shift+Space"),
                tr(lang, "Show Command Suggestions", "呼出命令候选提示"),
            ),
            (
                shortcut_label("⌥⇧↑ / ⌥⇧↓", "Alt+Shift+↑ / ↓"),
                tr(
                    lang,
                    "Jump Between Shell Command Blocks",
                    "在 Shell 命令块间跳转",
                ),
            ),
            (
                shortcut_label("⌘⇧L", "Ctrl+Shift+L"),
                tr(
                    lang,
                    "Lock Workspace / Unlock Vault",
                    "锁定工作台 / 解锁保险库",
                ),
            ),
            (
                shortcut_label("⌘⇧I", "Ctrl+Shift+I"),
                tr(
                    lang,
                    "Toggle Multi-Pane Broadcast Input",
                    "切换多窗格广播输入",
                ),
            ),
            (
                shortcut_label("⌘= / ⌘- / ⌘0", "Ctrl+= / - / 0"),
                tr(
                    lang,
                    "Zoom In / Zoom Out / Reset Zoom",
                    "放大 / 缩小 / 重置字号",
                ),
            ),
            (
                shortcut_label("⌘Q", "Alt+F4"),
                tr(lang, "Quit Pipit Term", "退出 Pipit Term"),
            ),
        ];

        let mut kb_card = inset_group_card(&palette);
        for (idx, (shortcut, desc)) in bindings.into_iter().enumerate() {
            if idx > 0 {
                kb_card = kb_card.child(inset_group_divider(&palette));
            }
            kb_card = kb_card.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(10.0))
                    .justify_between()
                    .items_center()
                    .px(px(14.0))
                    .py(px(8.0))
                    .child(truncate_text(desc).text_xs().text_color(fg))
                    .child(kbd_cap(shortcut, false, &palette)),
            );
        }

        let cfg_dir = self
            .settings_store
            .path()
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| ".".to_string());
        let cfg_dir_open = cfg_dir.clone();

        let action_buttons = h_flex()
            .flex_wrap()
            .gap(px(SPACE_2))
            .items_center()
            .child(
                Button::new("about-open-cfg")
                    .small()
                    .outline()
                    .icon(SettingsIcon::ExternalLink.icon())
                    .label(if cfg!(target_os = "windows") {
                        tr(lang, "Reveal in Explorer", "在资源管理器中显示")
                    } else if cfg!(target_os = "macos") {
                        tr(lang, "Reveal in Finder", "在访达中显示")
                    } else {
                        tr(lang, "Reveal Folder", "在文件管理器中显示")
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let _ = std::fs::create_dir_all(&cfg_dir_open);
                        #[cfg(target_os = "macos")]
                        let mut cmd = std::process::Command::new("/usr/bin/open");
                        #[cfg(target_os = "windows")]
                        let mut cmd = std::process::Command::new("explorer");
                        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                        let mut cmd = std::process::Command::new("xdg-open");
                        match cmd.arg(&cfg_dir_open).spawn() {
                            Ok(mut child) => {
                                std::thread::spawn(move || {
                                    let _ = child.wait();
                                });
                            }
                            Err(err) => {
                                let l = this.lang();
                                this.set_banner(
                                    BannerTone::Danger,
                                    format!(
                                        "{}: {err}",
                                        tr(
                                            l,
                                            "Could not open configuration directory",
                                            "无法打开配置目录"
                                        )
                                    ),
                                );
                                cx.notify();
                            }
                        }
                    })),
            )
            .child(
                Button::new("about-diagnostics")
                    .small()
                    .outline()
                    .label(tr(lang, "Connection Diagnostics", "连接诊断"))
                    .on_click(|_, _, cx| {
                        crate::AppShell::open_connection_logs_from_preferences(cx)
                    }),
            )
            .child(
                Button::new("about-reset-defaults")
                    .small()
                    .danger()
                    .label(tr(lang, "Reset Defaults", "恢复默认"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        let l = this.lang();
                        let answer = window.prompt(
                            PromptLevel::Warning,
                            tr(
                                l,
                                "Restore factory default settings?",
                                "恢复所有偏好设置为默认值？",
                            ),
                            Some(tr(
                                l,
                                "This resets appearance, terminal, highlighting, SSH, monitoring, cloud sync destination, AI providers, MCP, and update settings. Saved hosts and credentials inside your Vault are kept.",
                                "将重置外观、终端、高亮规则、SSH、远程监控、云同步目标、AI 模型服务、MCP 与更新设置。保险库中保存的主机与凭据会保留。",
                            )),
                            &[tr(l, "Cancel", "取消"), tr(l, "Reset Defaults", "恢复默认")],
                            cx,
                        );
                        cx.spawn_in(window, async move |this, cx| {
                            if answer.await.ok() != Some(1) {
                                return;
                            }
                            let _ = this.update_in(cx, |this, window, cx| {
                                let sync = crate::cloud_sync::CloudSyncRuntime::shared_or_detached(cx);
                                let Ok(_guard) = sync.sync_lock.try_lock() else {
                                    this.set_banner(BannerTone::Info, tr(this.lang(), "Wait for the current cloud operation before resetting settings.", "请等待当前云同步操作完成后再恢复默认设置。"));
                                    cx.notify();
                                    return;
                                };
                                if let Ok(next) = this.settings_store.reset_defaults() {
                                    this.settings = (*next).clone();
                                    let mins = next.vault_security.auto_lock_minutes;
                                    this.vault.set_idle_lock_timeout(if mins == 0 {
                                        None
                                    } else {
                                        Some(Duration::from_secs(u64::from(mins) * 60))
                                    });
                                    gpui_kit::component::set_locale(
                                        next.language.resolve().gpui_locale(),
                                    );
                                    this.apply_appearance_theme_and_accent(
                                        next.appearance_mode,
                                        next.dark_theme_id.clone(),
                                        next.light_theme_id.clone(),
                                        next.accent_color,
                                        window,
                                        cx,
                                    );
                                    this.sync_inputs_from_settings(window, cx);
                                    crate::cloud_sync::CloudSyncRuntime::shared_or_detached(cx)
                                        .clear_for_removed_destination();
                                    let l = this.lang();
                                    this.set_banner(
                                        BannerTone::Success,
                                        tr(
                                            l,
                                            "Restored factory default settings.",
                                            "已恢复全部默认设置。",
                                        ),
                                    );
                                    cx.refresh_windows();
                                    cx.notify();
                                } else {
                                    this.set_banner(BannerTone::Danger, tr(this.lang(), "Failed to restore default settings.", "恢复默认设置失败。"));
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    })),
            );

        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(16.0))
            .child(section_header(
                tr(lang, "Keybindings & About", "快捷键与关于"),
                tr(
                    lang,
                    "Shortcuts, updates, and diagnostics.",
                    "快捷键、软件更新与诊断工具。",
                ),
                &palette,
            ))
            .child(
                self.searchable_block(
                    SettingItem::KeyboardShortcuts,
                    &palette,
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .child(setting_group_title(
                            tr(lang, "Keyboard Shortcuts", "键盘快捷键"),
                            &palette,
                        ))
                        .child(kb_card),
                ),
            )
            .when_some(super::updates::UpdatePanel::get(cx), |view, update| {
                view.child(self.searchable_block(SettingItem::SoftwareUpdates, &palette, update))
            })
            .child(
                self.searchable_block(
                    SettingItem::AboutAndDiagnostics,
                    &palette,
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .child(setting_group_title(
                            tr(lang, "About & Diagnostics", "关于与诊断"),
                            &palette,
                        ))
                        .child(
                            inset_group_card(&palette)
                                .child(div().w_full().min_w_0().px(px(14.0)).py(px(11.0)).child(
                                    setting_row(
                                        "Pipit Term",
                                        tr(
                                            lang,
                                            "Native GPU SSH & SFTP workspace.",
                                            "原生 GPU 加速 SSH 与 SFTP 工作区。",
                                        ),
                                        &palette,
                                        false,
                                        status_chip(
                                            format!("v{}", pipit_updater::build_version()),
                                            StatusChip::Neutral,
                                            &palette,
                                        ),
                                    ),
                                ))
                                .child(inset_group_divider(&palette))
                                .child(
                                    v_flex()
                                        .w_full()
                                        .min_w_0()
                                        .px(px(14.0))
                                        .py(px(11.0))
                                        .gap(px(SPACE_3))
                                        .child(
                                            v_flex()
                                                .w_full()
                                                .min_w_0()
                                                .gap(px(2.0))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(fg)
                                                        .child(tr(
                                                            lang,
                                                            "Configuration Directory",
                                                            "配置文件目录",
                                                        )),
                                                )
                                                .child(
                                                    truncate_text(cfg_dir)
                                                        .text_size(px(FONT_CAPTION_PX))
                                                        .font_family(ui_mono_font())
                                                        .text_color(muted),
                                                ),
                                        )
                                        .child(if is_narrow {
                                            action_buttons
                                        } else {
                                            h_flex().w_full().justify_start().child(action_buttons)
                                        }),
                                ),
                        ),
                ),
            )
    }
}
