use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    AppSettings, RdpClipboardFileMode, RdpClipboardMode, RdpDefaultsSettings, ResolvedLanguage,
};
use pipit_ui_controls::Button;

use super::panes::section_header;
use super::search::SettingItem;
use super::{
    BannerTone, SETTINGS_MENU_WIDTH_PX, SETTINGS_SELECT_WIDTH_PX, SettingsWindow, settings_input,
    settings_select,
};
use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2};
use crate::i18n::tr;
use crate::ui_kit::{inset_group_card, inset_group_divider, setting_group_title, small_switch};
use crate::ui_theme::UiSemanticPalette;

pub(crate) fn rdp_clipboard_mode_label(
    lang: ResolvedLanguage,
    mode: RdpClipboardMode,
) -> &'static str {
    match mode {
        RdpClipboardMode::Bidirectional => tr(lang, "Bidirectional", "双向同步"),
        RdpClipboardMode::LocalToRemoteOnly => tr(lang, "Local → Remote Only", "仅本地 → 远端"),
        RdpClipboardMode::Disabled => tr(lang, "Disabled", "禁用"),
    }
}

pub(crate) fn rdp_clipboard_file_mode_label(
    lang: ResolvedLanguage,
    mode: RdpClipboardFileMode,
) -> &'static str {
    match mode {
        RdpClipboardFileMode::Disabled => tr(lang, "Disabled", "禁用"),
        RdpClipboardFileMode::LocalToRemoteOnly => tr(lang, "Local → Remote Only", "仅本地 → 远端"),
        RdpClipboardFileMode::Bidirectional => tr(lang, "Bidirectional", "双向同步"),
    }
}

#[derive(Clone)]
struct RdpModeOption<T: Clone + PartialEq + 'static> {
    value: T,
    label: String,
}

impl<T: Clone + PartialEq + 'static> SelectItem for RdpModeOption<T> {
    type Value = T;

    fn title(&self) -> SharedString {
        self.label.clone().into()
    }

    fn value(&self) -> &T {
        &self.value
    }
}

type RdpClipboardChoices = SearchableVec<RdpModeOption<RdpClipboardMode>>;
type RdpFileChoices = SearchableVec<RdpModeOption<RdpClipboardFileMode>>;

fn build_clipboard_mode_choices(lang: ResolvedLanguage) -> RdpClipboardChoices {
    SearchableVec::new(
        [
            RdpClipboardMode::Bidirectional,
            RdpClipboardMode::LocalToRemoteOnly,
            RdpClipboardMode::Disabled,
        ]
        .into_iter()
        .map(|value| RdpModeOption {
            value,
            label: rdp_clipboard_mode_label(lang, value).to_string(),
        })
        .collect::<Vec<_>>(),
    )
}

fn build_file_mode_choices(
    lang: ResolvedLanguage,
    clipboard_mode: RdpClipboardMode,
) -> RdpFileChoices {
    let modes: &[RdpClipboardFileMode] = match clipboard_mode {
        RdpClipboardMode::Disabled => &[RdpClipboardFileMode::Disabled],
        RdpClipboardMode::LocalToRemoteOnly => &[
            RdpClipboardFileMode::Disabled,
            RdpClipboardFileMode::LocalToRemoteOnly,
        ],
        RdpClipboardMode::Bidirectional => &[
            RdpClipboardFileMode::Disabled,
            RdpClipboardFileMode::LocalToRemoteOnly,
            RdpClipboardFileMode::Bidirectional,
        ],
    };
    SearchableVec::new(
        modes
            .iter()
            .copied()
            .map(|value| RdpModeOption {
                value,
                label: rdp_clipboard_file_mode_label(lang, value).to_string(),
            })
            .collect::<Vec<_>>(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RdpLimitField {
    MaxTextKib,
    MaxImageMib,
    MaxFileCount,
    MaxFileTotalMib,
    MaxTypeClipboardChars,
}

impl RdpLimitField {
    const ALL: [Self; 5] = [
        Self::MaxTextKib,
        Self::MaxImageMib,
        Self::MaxFileCount,
        Self::MaxFileTotalMib,
        Self::MaxTypeClipboardChars,
    ];

    fn index(self) -> usize {
        self as usize
    }

    fn item(self) -> SettingItem {
        match self {
            Self::MaxTextKib => SettingItem::RdpMaxTextKib,
            Self::MaxImageMib => SettingItem::RdpMaxImageMib,
            Self::MaxFileCount => SettingItem::RdpMaxFileCount,
            Self::MaxFileTotalMib => SettingItem::RdpMaxFileTotalMib,
            Self::MaxTypeClipboardChars => SettingItem::RdpMaxTypeClipboardChars,
        }
    }

    fn element_id(self) -> &'static str {
        match self {
            Self::MaxTextKib => "rdp-limit-max-text-kib",
            Self::MaxImageMib => "rdp-limit-max-image-mib",
            Self::MaxFileCount => "rdp-limit-max-file-count",
            Self::MaxFileTotalMib => "rdp-limit-max-file-total-mib",
            Self::MaxTypeClipboardChars => "rdp-limit-max-type-chars",
        }
    }

    fn unit(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::MaxTextKib => "KiB",
            Self::MaxImageMib | Self::MaxFileTotalMib => "MiB",
            Self::MaxFileCount => tr(lang, "files", "个"),
            Self::MaxTypeClipboardChars => tr(lang, "chars", "字符"),
        }
    }

    fn bounds(self) -> (u32, u32) {
        match self {
            Self::MaxTextKib => (
                RdpDefaultsSettings::MIN_MAX_TEXT_KIB,
                RdpDefaultsSettings::MAX_MAX_TEXT_KIB,
            ),
            Self::MaxImageMib => (
                RdpDefaultsSettings::MIN_MAX_IMAGE_MIB,
                RdpDefaultsSettings::MAX_MAX_IMAGE_MIB,
            ),
            Self::MaxFileCount => (
                RdpDefaultsSettings::MIN_MAX_FILE_COUNT,
                RdpDefaultsSettings::MAX_MAX_FILE_COUNT,
            ),
            Self::MaxFileTotalMib => (
                RdpDefaultsSettings::MIN_MAX_FILE_TOTAL_MIB,
                RdpDefaultsSettings::MAX_MAX_FILE_TOTAL_MIB,
            ),
            Self::MaxTypeClipboardChars => (
                RdpDefaultsSettings::MIN_MAX_TYPE_CLIPBOARD_CHARS,
                RdpDefaultsSettings::MAX_MAX_TYPE_CLIPBOARD_CHARS,
            ),
        }
    }

    fn description(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::MaxTextKib => tr(
                lang,
                "Range: 256–16384 KiB (default: 2048 KiB / 2 MiB)",
                "有效范围：256–16384 KiB（默认：2048 KiB / 2 MiB）",
            ),
            Self::MaxImageMib => tr(
                lang,
                "Range: 1–64 MiB (default: 16 MiB)",
                "有效范围：1–64 MiB（默认：16 MiB）",
            ),
            Self::MaxFileCount => tr(
                lang,
                "Range: 10–5000 files (default: 500)",
                "有效范围：10–5000 个文件（默认：500）",
            ),
            Self::MaxFileTotalMib => tr(
                lang,
                "Range: 10–2048 MiB (default: 256 MiB)",
                "有效范围：10–2048 MiB（默认：256 MiB）",
            ),
            Self::MaxTypeClipboardChars => tr(
                lang,
                "Range: 256–65536 chars (default: 4096)",
                "有效范围：256–65536 字符（默认：4096）",
            ),
        }
    }

    fn read_clamped(self, rdp: &RdpDefaultsSettings) -> u32 {
        match self {
            Self::MaxTextKib => rdp.clamped_max_text_kib(),
            Self::MaxImageMib => rdp.clamped_max_image_mib(),
            Self::MaxFileCount => rdp.clamped_max_file_count(),
            Self::MaxFileTotalMib => rdp.clamped_max_file_total_mib(),
            Self::MaxTypeClipboardChars => rdp.clamped_max_type_clipboard_chars(),
        }
    }

    fn write_and_clamp(self, rdp: &mut RdpDefaultsSettings, raw: i128) -> (u32, bool) {
        let (min, max) = self.bounds();
        let clamped_i = raw.clamp(i128::from(min), i128::from(max));
        let clamped = clamped_i as u32;
        let was_clamped = clamped_i != raw;
        match self {
            Self::MaxTextKib => rdp.max_text_kib = clamped,
            Self::MaxImageMib => rdp.max_image_mib = clamped,
            Self::MaxFileCount => rdp.max_file_count = clamped,
            Self::MaxFileTotalMib => rdp.max_file_total_mib = clamped,
            Self::MaxTypeClipboardChars => rdp.max_type_clipboard_chars = clamped,
        }
        rdp.sanitize();
        (clamped, was_clamped)
    }
}

pub(super) struct RemoteDesktopControls {
    clipboard_mode_picker: Entity<SelectState<RdpClipboardChoices>>,
    file_mode_picker: Entity<SelectState<RdpFileChoices>>,
    limits: [Entity<InputState>; 5],
    language: ResolvedLanguage,
    last_clipboard_mode: RdpClipboardMode,
    last_file_mode: RdpClipboardFileMode,
    last_limits: [u32; 5],
    _subscriptions: Vec<Subscription>,
}

impl RemoteDesktopControls {
    pub fn new(
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) -> Self {
        let language = settings.language.resolve();
        let rdp = &settings.rdp_defaults;
        let initial_clipboard_mode = rdp.default_clipboard_mode;
        let initial_file_mode = rdp
            .default_clipboard_file_transfer
            .clamped_for_mode(initial_clipboard_mode);

        let clipboard_mode_picker = cx.new(|cx| {
            let mut state =
                SelectState::new(build_clipboard_mode_choices(language), None, window, cx);
            state.set_selected_value(&initial_clipboard_mode, window, cx);
            state
        });
        let file_mode_picker = cx.new(|cx| {
            let mut state = SelectState::new(
                build_file_mode_choices(language, initial_clipboard_mode),
                None,
                window,
                cx,
            );
            state.set_selected_value(&initial_file_mode, window, cx);
            state
        });
        let limits = RdpLimitField::ALL.map(|field| {
            let initial = field.read_clamped(rdp).to_string();
            cx.new(|cx| InputState::new(window, cx).default_value(initial))
        });

        let mut subscriptions = vec![
            cx.subscribe_in(
                &clipboard_mode_picker,
                window,
                |this, _, event: &SelectEvent<RdpClipboardChoices>, window, cx| {
                    if let SelectEvent::Confirm(Some(mode)) = event {
                        let next_mode = *mode;
                        let mut clamped_file = None;
                        if this.mutate_settings(cx, |cfg| {
                            cfg.rdp_defaults.default_clipboard_mode = next_mode;
                            let prev_file = cfg.rdp_defaults.default_clipboard_file_transfer;
                            let effective_file = prev_file.clamped_for_mode(next_mode);
                            if effective_file != prev_file {
                                cfg.rdp_defaults.default_clipboard_file_transfer = effective_file;
                                clamped_file = Some(effective_file);
                            }
                        }) {
                            this.remote_desktop
                                .sync_from_settings(&this.settings, window, cx);
                            if clamped_file.is_some() {
                                let lang = this.lang();
                                this.show_toast(
                                    BannerTone::Info,
                                    tr(
                                        lang,
                                        "File copy policy adjusted to match clipboard sync mode",
                                        "已同步调整文件复制策略以匹配剪贴板模式",
                                    ),
                                    cx,
                                );
                            }
                        }
                    }
                },
            ),
            cx.subscribe_in(
                &file_mode_picker,
                window,
                |this, _, event: &SelectEvent<RdpFileChoices>, window, cx| {
                    if let SelectEvent::Confirm(Some(file_mode)) = event {
                        let requested = *file_mode;
                        if this.mutate_settings(cx, |cfg| {
                            let mode = cfg.rdp_defaults.default_clipboard_mode;
                            cfg.rdp_defaults.default_clipboard_file_transfer =
                                requested.clamped_for_mode(mode);
                        }) {
                            this.remote_desktop
                                .sync_from_settings(&this.settings, window, cx);
                        }
                    }
                },
            ),
        ];

        for field in RdpLimitField::ALL {
            subscriptions.push(cx.subscribe_in(
                &limits[field.index()],
                window,
                move |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        this.apply_rdp_limit(field, window, cx);
                    }
                },
            ));
        }

        Self {
            clipboard_mode_picker,
            file_mode_picker,
            limits,
            language,
            last_clipboard_mode: initial_clipboard_mode,
            last_file_mode: initial_file_mode,
            last_limits: RdpLimitField::ALL.map(|field| field.read_clamped(rdp)),
            _subscriptions: subscriptions,
        }
    }

    pub fn sync_from_settings(
        &mut self,
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut App,
    ) {
        let lang = settings.language.resolve();
        let rdp = &settings.rdp_defaults;
        let mode = rdp.default_clipboard_mode;
        let effective_file = rdp.default_clipboard_file_transfer.clamped_for_mode(mode);
        let lang_changed = self.language != lang;
        let mode_changed = self.last_clipboard_mode != mode;

        if lang_changed {
            self.clipboard_mode_picker.update(cx, |state, cx| {
                state.set_items(build_clipboard_mode_choices(lang), window, cx);
                state.set_selected_value(&mode, window, cx);
            });
            self.language = lang;
        } else if mode_changed
            || self.clipboard_mode_picker.read(cx).selected_value() != Some(&mode)
        {
            self.clipboard_mode_picker
                .update(cx, |state, cx| state.set_selected_value(&mode, window, cx));
        }

        if lang_changed || mode_changed {
            self.file_mode_picker.update(cx, |state, cx| {
                state.set_items(build_file_mode_choices(lang, mode), window, cx);
                state.set_selected_value(&effective_file, window, cx);
            });
        } else if self.last_file_mode != effective_file
            || self.file_mode_picker.read(cx).selected_value() != Some(&effective_file)
        {
            self.file_mode_picker.update(cx, |state, cx| {
                state.set_selected_value(&effective_file, window, cx)
            });
        }

        self.last_clipboard_mode = mode;
        self.last_file_mode = effective_file;

        for field in RdpLimitField::ALL {
            let value = field.read_clamped(rdp);
            if self.last_limits[field.index()] != value {
                let text = value.to_string();
                self.limits[field.index()].update(cx, |input, cx| {
                    input.set_value(text, window, cx);
                });
                self.last_limits[field.index()] = value;
            }
        }
    }
}

impl SettingsWindow {
    fn apply_rdp_limit(
        &mut self,
        field: RdpLimitField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.remote_desktop.limits[field.index()].clone();
        let raw_text = input.read(cx).value().trim().to_owned();
        let current = field.read_clamped(&self.settings.rdp_defaults);
        let lang = self.lang();

        let Ok(raw_value) = raw_text.parse::<i128>() else {
            // Revert non-numeric input back to the last persisted valid value.
            input.update(cx, |inp, cx| inp.set_value(current.to_string(), window, cx));
            let (min, max) = field.bounds();
            self.show_toast(
                BannerTone::Warning,
                if lang.is_zh() {
                    format!("请输入 {min}–{max} 之间的整数")
                } else {
                    format!("Enter a whole number between {min} and {max}")
                },
                cx,
            );
            return;
        };

        let mut final_value = current;
        let mut was_clamped = false;
        if self.mutate_settings(cx, |cfg| {
            let (clamped, clamped_flag) = field.write_and_clamp(&mut cfg.rdp_defaults, raw_value);
            final_value = clamped;
            was_clamped = clamped_flag;
        }) {
            input.update(cx, |inp, cx| {
                inp.set_value(final_value.to_string(), window, cx);
            });
            self.remote_desktop.last_limits[field.index()] = final_value;
            if was_clamped {
                let (min, max) = field.bounds();
                let unit = field.unit(lang);
                self.show_toast(
                    BannerTone::Info,
                    if lang.is_zh() {
                        format!("已自动限制在有效范围：{min}–{max} {unit}")
                    } else {
                        format!("Clamped to valid range: {min}–{max} {unit}")
                    },
                    cx,
                );
            }
        }
    }

    fn reset_remote_desktop_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mutate_settings(cx, |cfg| {
            cfg.rdp_defaults = RdpDefaultsSettings::default();
        }) {
            self.remote_desktop
                .sync_from_settings(&self.settings, window, cx);
            let lang = self.lang();
            self.show_toast(
                BannerTone::Success,
                tr(
                    lang,
                    "Remote Desktop defaults restored",
                    "已恢复远程桌面默认设置",
                ),
                cx,
            );
        }
    }

    pub(super) fn render_remote_desktop(
        &mut self,
        is_narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let rdp = self.settings.rdp_defaults.clone();
        let file_disabled = rdp.default_clipboard_mode == RdpClipboardMode::Disabled;
        let file_desc = match rdp.default_clipboard_mode {
            RdpClipboardMode::Disabled => tr(
                lang,
                "Disabled while default clipboard sync is off. Enable clipboard sync above to allow file copy & paste.",
                "剪贴板默认同步已禁用，因此文件复制粘贴不可用。请先在上方启用剪贴板同步。",
            ),
            RdpClipboardMode::LocalToRemoteOnly => tr(
                lang,
                "Capped at Local → Remote Only while general clipboard sync is one-way.",
                "当通用剪贴板仅允许本地 → 远端时，文件复制粘贴最高仅支持本地 → 远端。",
            ),
            RdpClipboardMode::Bidirectional => tr(
                lang,
                "Default policy for Ctrl+C / Ctrl+V file and folder transfers in RDP sessions.",
                "RDP 会话中通过 Ctrl+C / Ctrl+V 复制粘贴文件与文件夹的默认策略。",
            ),
        };

        let policy_card = inset_group_card(&palette)
            .child(self.searchable_inset_row(
                SettingItem::RdpDefaultClipboardMode,
                tr(
                    lang,
                    "Applies to new RDP connections and hosts set to Follow Global Default.",
                    "适用于新建 RDP 连接及设置为「跟随全局默认」的主机。",
                ),
                &palette,
                is_narrow,
                div()
                    .when(is_narrow, |d| d.w_full())
                    .when(!is_narrow, |d| d.w(px(SETTINGS_SELECT_WIDTH_PX)))
                    .min_w_0()
                    .child(
                        settings_select(
                            Select::new(&self.remote_desktop.clipboard_mode_picker)
                                .id("rdp-default-clipboard-mode")
                                .small()
                                .accessibility_label(
                                    SettingItem::RdpDefaultClipboardMode.label(lang),
                                ),
                            &palette,
                        )
                        .menu_width(px(SETTINGS_MENU_WIDTH_PX)),
                    ),
            ))
            .child(inset_group_divider(&palette))
            .child(self.searchable_inset_row(
                SettingItem::RdpDefaultFileTransfer,
                file_desc,
                &palette,
                is_narrow,
                div()
                    .when(is_narrow, |d| d.w_full())
                    .when(!is_narrow, |d| d.w(px(SETTINGS_SELECT_WIDTH_PX)))
                    .min_w_0()
                    .when(file_disabled, |d| d.opacity(0.55))
                    .child(
                        settings_select(
                            Select::new(&self.remote_desktop.file_mode_picker)
                                .id("rdp-default-file-transfer")
                                .small()
                                .disabled(file_disabled)
                                .accessibility_label(
                                    SettingItem::RdpDefaultFileTransfer.label(lang),
                                ),
                            &palette,
                        )
                        .menu_width(px(SETTINGS_MENU_WIDTH_PX)),
                    ),
            ))
            .child(inset_group_divider(&palette))
            .child(self.searchable_inset_row(
                SettingItem::RdpDefaultMapCmdShortcuts,
                tr(
                    lang,
                    "macOS RDP behavior: off by default so system Cmd shortcuts stay local. Turn on to send Cmd+C/X/V as remote Ctrl+C/X/V when the RDP canvas is focused.",
                    "macOS 远程桌面行为：默认关闭以保留系统 Cmd 快捷键；开启后仅在 RDP 画布聚焦时将 Cmd+C/X/V 发送为远端 Ctrl+C/X/V。",
                ),
                &palette,
                false,
                small_switch("rdp-default-map-cmd")
                    .checked(rdp.default_map_cmd_clipboard_shortcuts)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        let enabled = *checked;
                        this.mutate_settings(cx, |cfg| {
                            cfg.rdp_defaults.default_map_cmd_clipboard_shortcuts = enabled;
                        });
                    })),
            ));

        let mut limits_card = inset_group_card(&palette);
        for (idx, field) in RdpLimitField::ALL.into_iter().enumerate() {
            if idx > 0 {
                limits_card = limits_card.child(inset_group_divider(&palette));
            }
            let input_state = &self.remote_desktop.limits[field.index()];
            let unit = field.unit(lang);
            let control = h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(SPACE_2))
                .child(
                    div().w(px(116.0)).min_w_0().child(
                        settings_input(input_state, &palette)
                            .id(field.element_id())
                            .small()
                            .font_family(ui_mono_font())
                            .aria_label(field.item().label(lang)),
                    ),
                )
                .child(
                    div()
                        .w(px(36.0))
                        .flex_shrink_0()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(unit),
                );
            limits_card = limits_card.child(self.searchable_inset_row(
                field.item(),
                field.description(lang),
                &palette,
                is_narrow,
                control,
            ));
        }

        v_flex()
            .w_full()
            .min_w_0()
            .gap(palette.style.section_gap())
            .child(section_header(
                tr(lang, "Remote Desktop", "远程桌面"),
                tr(
                    lang,
                    "Default RDP clipboard policies, shortcut mapping, and safety limits.",
                    "RDP 默认剪贴板策略、快捷键映射与传输安全上限。",
                ),
                &palette,
            ))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Default Clipboard Policy", "默认剪贴板策略"),
                        &palette,
                    ))
                    .child(policy_card),
            )
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(
                            lang,
                            "Clipboard & Input Safety Limits",
                            "剪贴板与输入安全上限",
                        ),
                        &palette,
                    ))
                    .child(limits_card),
            )
            .child(
                h_flex().w_full().justify_end().pt(px(SPACE_1)).child(
                    Button::new("rdp-reset-defaults")
                        .outline()
                        .small()
                        .label(tr(
                            lang,
                            "Reset Remote Desktop Defaults",
                            "恢复远程桌面默认设置",
                        ))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.reset_remote_desktop_defaults(window, cx);
                        })),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};
    use parking_lot::RwLock;
    use pipit_core::{AppLanguage, RdpClipboardFileMode, RdpClipboardMode, SettingsStore};
    use pipit_vault::VaultService;

    use super::{RdpLimitField, SettingsWindow};
    use crate::settings_window::SettingsSection;
    use crate::settings_window::search::SettingItem;
    use crate::themes::ThemeRegistry;

    #[gpui_kit::test]
    fn remote_desktop_pane_updates_policy_clamps_limits_and_resets(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        store
            .update(|s| {
                s.language = AppLanguage::En;
                s.reduce_motion = true;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        let (handle, settings) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    SettingsWindow::new(
                        SettingsSection::RemoteDesktop,
                        store.clone(),
                        vault,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .find(SettingItem::RdpDefaultClipboardMode.id())
                    .visible()
            );
            assert!(
                window
                    .find(SettingItem::RdpDefaultFileTransfer.id())
                    .visible()
            );
            assert!(window.find(SettingItem::RdpMaxFileTotalMib.id()).visible());

            // Toggle macOS Cmd+C/X/V mapping switch
            window.click("rdp-default-map-cmd", cx);
            window.render_frame(cx);
            assert!(
                store
                    .snapshot()
                    .rdp_defaults
                    .default_map_cmd_clipboard_shortcuts
            );

            // Set clipboard mode to LocalToRemoteOnly and file copy to Bidirectional via select confirm
            settings.update(cx, |win, cx| {
                win.remote_desktop
                    .file_mode_picker
                    .update(cx, |picker, cx| {
                        picker.set_selected_value(&RdpClipboardFileMode::Bidirectional, window, cx);
                    });
                win.mutate_settings(cx, |cfg| {
                    cfg.rdp_defaults.default_clipboard_file_transfer =
                        RdpClipboardFileMode::Bidirectional;
                });
                win.remote_desktop
                    .sync_from_settings(&win.settings, window, cx);
            });
            window.render_frame(cx);
            assert_eq!(
                store
                    .snapshot()
                    .rdp_defaults
                    .default_clipboard_file_transfer,
                RdpClipboardFileMode::Bidirectional
            );

            // Switching general clipboard mode to LocalToRemoteOnly clamps Bidirectional file mode down
            settings.update(cx, |win, cx| {
                win.mutate_settings(cx, |cfg| {
                    cfg.rdp_defaults.default_clipboard_mode = RdpClipboardMode::LocalToRemoteOnly;
                    cfg.rdp_defaults.default_clipboard_file_transfer = cfg
                        .rdp_defaults
                        .default_clipboard_file_transfer
                        .clamped_for_mode(RdpClipboardMode::LocalToRemoteOnly);
                });
                win.remote_desktop
                    .sync_from_settings(&win.settings, window, cx);
            });
            window.render_frame(cx);
            assert_eq!(
                store
                    .snapshot()
                    .rdp_defaults
                    .default_clipboard_file_transfer,
                RdpClipboardFileMode::LocalToRemoteOnly
            );

            // Out-of-range limit input is clamped on Enter and synced back into the InputState
            let total_input = settings.read(cx).remote_desktop.limits
                [RdpLimitField::MaxFileTotalMib.index()]
            .clone();
            total_input.update(cx, |inp, cx| inp.set_value("99999", window, cx));
            settings.update(cx, |win, cx| {
                win.apply_rdp_limit(RdpLimitField::MaxFileTotalMib, window, cx);
            });
            window.render_frame(cx);
            assert_eq!(store.snapshot().rdp_defaults.max_file_total_mib, 2048);
            assert_eq!(total_input.read(cx).value().as_ref(), "2048");

            // Below-minimum negative value clamps up to min
            total_input.update(cx, |inp, cx| inp.set_value("-5", window, cx));
            settings.update(cx, |win, cx| {
                win.apply_rdp_limit(RdpLimitField::MaxFileTotalMib, window, cx);
            });
            window.render_frame(cx);
            assert_eq!(store.snapshot().rdp_defaults.max_file_total_mib, 10);
            assert_eq!(total_input.read(cx).value().as_ref(), "10");

            // Reset Remote Desktop Defaults restores every field immediately
            window.click("rdp-reset-defaults", cx);
            window.render_frame(cx);
            let reset = store.snapshot().rdp_defaults.clone();
            assert_eq!(
                reset.default_clipboard_mode,
                RdpClipboardMode::Bidirectional
            );
            assert_eq!(
                reset.default_clipboard_file_transfer,
                RdpClipboardFileMode::Disabled
            );
            assert!(!reset.default_map_cmd_clipboard_shortcuts);
            assert_eq!(reset.max_file_total_mib, 256);
            assert_eq!(total_input.read(cx).value().as_ref(), "256");

            // Searching "文件复制" navigates directly to RemoteDesktop and highlights control
            window.click("settings-search", cx);
            window.input("文件复制", cx);
            window.render_frame(cx);
            window.press("enter", cx);
            window.render_frame(cx);
            assert_eq!(
                settings.read(cx).active_section,
                SettingsSection::RemoteDesktop
            );
            assert_eq!(
                settings.read(cx).located_setting,
                Some(SettingItem::RdpDefaultFileTransfer)
            );

            // Searching "RDP" also locates RemoteDesktop
            window.press("escape", cx);
            window.input("RDP", cx);
            window.render_frame(cx);
            window.press("enter", cx);
            window.render_frame(cx);
            assert_eq!(
                settings.read(cx).active_section,
                SettingsSection::RemoteDesktop
            );
        })
        .unwrap();
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
    }
}
