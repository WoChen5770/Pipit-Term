use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::select::{
    SearchableVec, Select, SelectEvent, SelectGroup, SelectItem, SelectState,
};
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{AppSettings, ResolvedLanguage, TerminalCursorStyle, TerminalSize};
use pipit_terminal::TerminalEngine;
use pipit_terminal_gpui::TerminalView;
use pipit_terminal_gpui::fonts::{
    TerminalFontInfo, register_terminal_fonts, resolve_terminal_font, terminal_font_catalog,
};

use super::icons::SettingsIcon;
use super::search::SettingItem;
use super::{
    BannerTone, SETTINGS_MENU_WIDTH_PX, SETTINGS_SELECT_WIDTH_PX, SettingsWindow, settings_input,
    settings_select,
};
use crate::actions::ui_mono_font;
use crate::i18n::tr;
use crate::ui_kit::{
    inset_group_card, inset_group_divider, segmented_option, segmented_shell, setting_group_title,
    small_switch, stepper_button, truncate_text,
};
use crate::ui_theme::UiSemanticPalette;

#[derive(Clone)]
struct FontChoice(String);

impl SelectItem for FontChoice {
    type Value = String;

    fn title(&self) -> SharedString {
        self.0.clone().into()
    }
    fn value(&self) -> &String {
        &self.0
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        h_flex()
            .w_full()
            .min_w_0()
            .gap(px(12.0))
            .child(truncate_text(self.0.clone()).flex_1())
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(self.0.clone())
                    .text_size(palette.font_item())
                    .text_color(palette.text_muted)
                    .child("0O 1l Aa"),
            )
    }

    fn matches(&self, query: &str) -> bool {
        let compact = |text: &str| {
            text.chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
                .to_lowercase()
        };
        compact(&self.0).contains(&compact(query))
    }
}

type FontChoices = SearchableVec<SelectGroup<FontChoice>>;

fn font_choices(catalog: &[TerminalFontInfo], lang: ResolvedLanguage) -> FontChoices {
    let mut groups = Vec::new();
    for (bundled, title) in [
        (true, tr(lang, "Built-in fonts", "内置字体")),
        (false, tr(lang, "Installed monospace fonts", "本机等宽字体")),
    ] {
        let items: Vec<_> = catalog
            .iter()
            .filter(|font| font.bundled == bundled)
            .map(|font| FontChoice(font.family.clone()))
            .collect();
        if !items.is_empty() {
            groups.push(SelectGroup::new(format!("{title} · {}", items.len())).items(items));
        }
    }
    SearchableVec::new(groups)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TypographyValue {
    Size,
    Height,
    Width,
    Padding,
}

impl TypographyValue {
    const ALL: [Self; 4] = [Self::Size, Self::Height, Self::Width, Self::Padding];

    fn index(self) -> usize {
        Self::ALL.iter().position(|field| *field == self).unwrap()
    }
    fn item(self) -> SettingItem {
        match self {
            Self::Size => SettingItem::FontSize,
            Self::Height => SettingItem::LineHeightMultiplier,
            Self::Width => SettingItem::CellWidthMultiplier,
            Self::Padding => SettingItem::TerminalPadding,
        }
    }
    fn range(self) -> (f32, f32, f32) {
        match self {
            Self::Size => (AppSettings::MIN_FONT_SIZE, AppSettings::MAX_FONT_SIZE, 0.5),
            Self::Height => (
                AppSettings::MIN_LINE_HEIGHT,
                AppSettings::MAX_LINE_HEIGHT,
                0.05,
            ),
            Self::Width => (
                AppSettings::MIN_CELL_WIDTH * 100.0,
                AppSettings::MAX_CELL_WIDTH * 100.0,
                5.0,
            ),
            Self::Padding => (0.0, AppSettings::MAX_TERMINAL_PADDING, 2.0),
        }
    }
    fn unit(self) -> &'static str {
        match self {
            Self::Size | Self::Padding => "px",
            Self::Height => "×",
            Self::Width => "%",
        }
    }
    fn read(self, settings: &AppSettings) -> f32 {
        match self {
            Self::Size => settings.font_size,
            Self::Height => settings.line_height_multiplier,
            Self::Width => settings.cell_width_multiplier * 100.0,
            Self::Padding => settings.terminal_padding_px,
        }
    }
    fn write(self, settings: &mut AppSettings, value: f32) {
        match self {
            Self::Size => settings.font_size = value,
            Self::Height => settings.line_height_multiplier = value,
            Self::Width => settings.cell_width_multiplier = value / 100.0,
            Self::Padding => settings.terminal_padding_px = value,
        }
    }
    fn format(self, value: f32) -> String {
        match self {
            Self::Size => format!("{value:.1}"),
            Self::Height => format!("{value:.2}"),
            Self::Width | Self::Padding => format!("{value:.0}"),
        }
    }
    fn parse(self, text: &str) -> Option<f32> {
        let value: f32 = text.trim().parse().ok()?;
        if !value.is_finite() {
            return None;
        }
        let (min, max, _) = self.range();
        let factor = match self {
            Self::Size => 10.0,
            Self::Height => 100.0,
            Self::Width | Self::Padding => 1.0,
        };
        Some((value.clamp(min, max) * factor).round() / factor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreviewSample {
    Code,
    Text,
    Grid,
}

impl PreviewSample {
    const ALL: [Self; 3] = [Self::Code, Self::Text, Self::Grid];
    fn label(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::Code => tr(lang, "Code", "代码"),
            Self::Text => tr(lang, "Text", "文字"),
            Self::Grid => tr(lang, "Alignment", "对齐"),
        }
    }
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Code => "\x1b[32mpipit@workspace\x1b[0m \x1b[34m~/project\x1b[0m $ cargo test\r\n\x1b[32m✓\x1b[0m build completed in 0.42s\r\n\x1b[33mfn\x1b[0m connect(host: &str) -> Result<()> {\r\n    let ready = count != 0 && status == \"OK\";\r\n}\r\n\x1b[32m$\x1b[0m ".as_bytes(),
            Self::Text => "Aa Bb Cc  0123456789  0O 1lI\r\nRegular · \x1b[1mBold\x1b[0m · \x1b[3mItalic\x1b[0m\r\n中文终端 · 日本語 · 한국어\r\n连接成功  latency: 12ms  ✓\r\nNerd / Powerline      \r\n$ ".as_bytes(),
            Self::Grid => "┌──────────────┬──────────┐\r\n│ HOST         │ STATUS   │\r\n├──────────────┼──────────┤\r\n│ production   │ online   │\r\n│ staging      │ ready    │\r\n└──────────────┴──────────┘".as_bytes(),
        }
    }
}

fn preview_engine(settings: &AppSettings, sample: PreviewSample) -> Arc<TerminalEngine> {
    let engine = Arc::new(TerminalEngine::new_offline(
        TerminalSize::new(52, 8),
        0,
        settings.palette.clone(),
    ));
    engine.set_cursor_style_override(Some(match settings.cursor_style {
        TerminalCursorStyle::Block => pipit_terminal::CursorStyle::Block,
        TerminalCursorStyle::Beam => pipit_terminal::CursorStyle::Beam,
        TerminalCursorStyle::Underline => pipit_terminal::CursorStyle::Underline,
    }));
    engine.feed_bytes(sample.bytes());
    engine
}

pub(super) struct TypographyControls {
    catalog: Vec<TerminalFontInfo>,
    available_names: Vec<String>,
    font_picker: Entity<SelectState<FontChoices>>,
    values: [Entity<InputState>; 4],
    committed: [f32; 4],
    language: ResolvedLanguage,
    preview: Entity<TerminalView>,
    preview_settings: AppSettings,
    sample: PreviewSample,
    error: Option<TypographyValue>,
    _subscriptions: Vec<Subscription>,
}

impl TypographyControls {
    pub fn new(
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) -> Self {
        register_terminal_fonts(cx);
        let available_names = pipit_terminal_gpui::fonts::refresh_font_names(window, cx);
        let catalog = terminal_font_catalog(window, cx);
        let language = settings.language.resolve();
        let font_picker = cx.new(|cx| {
            let mut state = SelectState::new(font_choices(&catalog, language), None, window, cx)
                .searchable(true);
            state.set_selected_value(&settings.font_family, window, cx);
            state
        });
        let values = TypographyValue::ALL.map(|field| {
            cx.new(|cx| {
                InputState::new(window, cx).default_value(field.format(field.read(settings)))
            })
        });
        let mut subscriptions = vec![cx.subscribe_in(
            &font_picker,
            window,
            |this, _, event: &SelectEvent<FontChoices>, window, cx| {
                if let SelectEvent::Confirm(Some(family)) = event {
                    let family = family.clone();
                    if this.mutate_settings(cx, |settings| settings.font_family = family) {
                        this.sync_typography(window, cx);
                    }
                }
            },
        )];
        for field in TypographyValue::ALL {
            subscriptions.push(cx.subscribe_in(
                &values[field.index()],
                window,
                move |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } | InputEvent::Blur => {
                        this.apply_typography_value(field, window, cx);
                    }
                    InputEvent::Change => {
                        if this.typography.error == Some(field) {
                            this.typography.error = None;
                        }
                        cx.notify();
                    }
                    _ => {}
                },
            ));
        }
        let sample = PreviewSample::Code;
        let engine = preview_engine(settings, sample);
        let preview = cx.new(|cx| TerminalView::new_typography_preview(engine, settings, cx));
        Self {
            available_names,
            catalog,
            font_picker,
            values,
            committed: TypographyValue::ALL.map(|field| field.read(settings)),
            language,
            preview,
            preview_settings: settings.clone(),
            sample,
            error: None,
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
        if self.language != lang {
            self.font_picker.update(cx, |state, cx| {
                state.set_items(font_choices(&self.catalog, lang), window, cx)
            });
            self.language = lang;
        }
        if self.font_picker.read(cx).selected_value() != Some(&settings.font_family) {
            self.font_picker.update(cx, |state, cx| {
                state.set_selected_value(&settings.font_family, window, cx)
            });
        }
        for field in TypographyValue::ALL {
            let value = field.read(settings);
            if self.committed[field.index()] != value {
                self.values[field.index()].update(cx, |input, cx| {
                    input.set_value(field.format(value), window, cx)
                });
                self.committed[field.index()] = value;
            }
        }
        self.update_preview(settings, cx);
    }

    pub fn update_preview(&mut self, settings: &AppSettings, cx: &mut App) {
        if self.preview_settings != *settings {
            self.preview.update(cx, |preview, cx| {
                preview.apply_settings(settings, cx);
                if let Some(engine) = preview.engine() {
                    engine.set_palette(settings.palette.clone());
                    engine.set_cursor_style_override(Some(match settings.cursor_style {
                        TerminalCursorStyle::Block => pipit_terminal::CursorStyle::Block,
                        TerminalCursorStyle::Beam => pipit_terminal::CursorStyle::Beam,
                        TerminalCursorStyle::Underline => pipit_terminal::CursorStyle::Underline,
                    }));
                }
            });
            self.preview_settings = settings.clone();
        }
    }
}

impl SettingsWindow {
    fn sync_typography(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.typography
            .sync_from_settings(&self.settings, window, cx);
    }

    fn apply_typography_value(
        &mut self,
        field: TypographyValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.typography.values[field.index()].clone();
        let text = input.read(cx).value().trim().to_owned();
        if text == field.format(field.read(&self.settings)) {
            return;
        }
        let Some(value) = field.parse(&text) else {
            self.typography.error = Some(field);
            cx.notify();
            return;
        };
        if self.mutate_settings(cx, |settings| field.write(settings, value)) {
            input.update(cx, |input, cx| {
                input.set_value(field.format(value), window, cx)
            });
            self.typography.error = None;
            self.sync_typography(window, cx);
        }
    }

    fn adjust_typography(
        &mut self,
        field: TypographyValue,
        direction: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (min, max, step) = field.range();
        let next = ((field.read(&self.settings) + direction * step).clamp(min, max) * 100.0)
            .round()
            / 100.0;
        if self.mutate_settings(cx, |settings| field.write(settings, next)) {
            self.typography.values[field.index()].update(cx, |input, cx| {
                input.set_value(field.format(next), window, cx)
            });
            self.typography.error = None;
            self.sync_typography(window, cx);
        }
    }

    fn refresh_terminal_fonts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Invalidate cached resolutions so newly installed fonts can replace fallbacks.
        if pipit_terminal_gpui::fonts::refresh_terminal_fonts(cx).is_err() {
            self.show_toast(
                BannerTone::Warning,
                tr(self.lang(), "Font refresh failed", "字体刷新失败"),
                cx,
            );
            return;
        }
        self.typography.available_names =
            pipit_terminal_gpui::fonts::refresh_font_names(window, cx);
        self.typography.catalog = terminal_font_catalog(window, cx);
        self.typography.font_picker.update(cx, |state, cx| {
            state.set_items(
                font_choices(&self.typography.catalog, self.lang()),
                window,
                cx,
            );
            state.set_selected_value(&self.settings.font_family, window, cx);
        });
        self.typography
            .preview
            .update(cx, |preview, cx| preview.apply_settings(&self.settings, cx));
        cx.refresh_windows();
        cx.notify();
    }

    fn typography_number_control(
        &self,
        field: TypographyValue,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let value = field.read(&self.settings);
        let (min, max, _) = field.range();
        let label = field.item().label(self.lang());
        h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.0))
            .child(stepper_button(
                ("typography-decrease", field.index()),
                LucideIcon::Minus,
                format!("{} {label}", tr(self.lang(), "Decrease", "减小")),
                value <= min + f32::EPSILON,
                palette,
                cx.listener(move |this, _, window, cx| {
                    this.adjust_typography(field, -1.0, window, cx)
                }),
            ))
            .child(
                settings_input(&self.typography.values[field.index()], palette)
                    .id(SharedString::from(format!(
                        "typography-number-{}",
                        field.index()
                    )))
                    .w(px(78.0))
                    .aria_label(label)
                    .font_family(ui_mono_font())
                    .suffix(
                        div()
                            .text_size(palette.font_micro())
                            .text_color(palette.text_muted)
                            .child(field.unit()),
                    ),
            )
            .child(stepper_button(
                ("typography-increase", field.index()),
                LucideIcon::Plus,
                format!("{} {label}", tr(self.lang(), "Increase", "增大")),
                value >= max - f32::EPSILON,
                palette,
                cx.listener(move |this, _, window, cx| {
                    this.adjust_typography(field, 1.0, window, cx)
                }),
            ))
    }

    pub(super) fn render_typography(
        &mut self,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let settings = self.settings.clone();
        let resolved =
            resolve_terminal_font(&settings.font_family, &self.typography.available_names)
                .unwrap_or_else(|| settings.font_family.clone());
        let selected = self
            .typography
            .catalog
            .iter()
            .find(|font| font.family.eq_ignore_ascii_case(&settings.font_family));
        let source = match selected {
            Some(font) if font.bundled => tr(
                lang,
                "Built-in font · No installation needed",
                "内置字体 · 无需安装",
            )
            .to_owned(),
            Some(_) => tr(lang, "Installed on this device", "本机已安装").to_owned(),
            None if resolved != settings.font_family => format!(
                "{} {resolved}",
                tr(
                    lang,
                    "Unavailable on this device · Using",
                    "此设备未安装 · 当前使用"
                )
            ),
            None => tr(
                lang,
                "This font is not monospace. Choose a monospace font for clearer alignment.",
                "当前字体不是等宽字体，建议选择等宽字体以获得更清晰的排列。",
            )
            .to_owned(),
        };
        let picker_width = if narrow {
            (f32::from(window.viewport_size().width) - 286.0)
                .clamp(180.0, SETTINGS_MENU_WIDTH_PX)
        } else {
            SETTINGS_MENU_WIDTH_PX
        };
        let choose = h_flex()
            .min_w_0()
            .gap(px(5.0))
            .when(narrow, |row| row.w_full())
            .child(
                div()
                    .min_w_0()
                    .when(narrow, |control| control.flex_1())
                    .when(!narrow, |control| {
                        control.w(px(SETTINGS_SELECT_WIDTH_PX))
                    })
                    .child(
                        settings_select(
                            Select::new(&self.typography.font_picker)
                                .id("typography-font-picker")
                                .small()
                                .placeholder(settings.font_family.clone())
                                .accessibility_label(tr(lang, "Terminal font", "终端字体"))
                                .search_placeholder(tr(
                                    lang,
                                    "Search font names…",
                                    "搜索字体名称…",
                                ))
                                .empty(move |_, cx| {
                                    let p = UiSemanticPalette::current(cx);
                                    v_flex()
                                        .p(px(16.0))
                                        .gap(px(4.0))
                                        .child(tr(lang, "No matching fonts", "没有匹配的字体"))
                                        .child(div().text_size(p.font_caption()).child(tr(
                                            lang,
                                            "Install a monospace font, then refresh the list.",
                                            "安装等宽字体后，刷新列表。",
                                        )))
                                }),
                            &palette,
                        )
                            .menu_width(px(picker_width))
                            .menu_max_h(px(300.0)),
                    ),
            )
            .child(
                Button::new("typography-refresh-fonts")
                    .small()
                    .outline()
                    .icon(SettingsIcon::Refresh.icon())
                    .accessibility_label(tr(lang, "Refresh installed fonts", "刷新本机字体"))
                    .tooltip(tr(
                        lang,
                        "Install a font, then refresh",
                        "安装新字体后点击刷新",
                    ))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.refresh_terminal_fonts(window, cx)),
                    ),
            );
        let font_details = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(36.0))
                    .h(px(36.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(palette.radius_control())
                    .bg(palette.bg_2)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .text_color(palette.accent_ink(palette.bg_2))
                    .font_family(resolved.clone())
                    .text_size(palette.font_subtitle())
                    .child("Aa"),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(
                        truncate_text(settings.font_family.clone())
                            .text_size(palette.font_body())
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(if selected.is_some() {
                                palette.text_muted
                            } else {
                                palette.warning_fg
                            })
                            .child(source),
                    ),
            );
        let font_control = v_flex().w_full().min_w_0().gap(px(10.0)).child(if narrow {
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(10.0))
                .child(font_details)
                .child(choose)
                .into_any_element()
        } else {
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(12.0))
                .child(font_details.flex_1())
                .child(choose)
                .into_any_element()
        });
        let mut numbers = v_flex().w_full();
        for pair in TypographyValue::ALL.chunks(2) {
            let mut row = h_flex()
                .w_full()
                .min_w_0()
                .when(narrow, |row| row.flex_col());
            for (idx, &field) in pair.iter().enumerate() {
                if narrow && idx > 0 {
                    row = row.child(inset_group_divider(&palette));
                }
                let (min, max, _) = field.range();
                let description = match field {
                    TypographyValue::Size => format!("{min:.0}–{max:.0} px"),
                    TypographyValue::Height => format!("{min:.2}–{max:.2}×"),
                    TypographyValue::Width => "75–150%".to_owned(),
                    TypographyValue::Padding => format!("0–{max:.0} px"),
                };
                let control = self.typography_number_control(field, &palette, cx);
                row = row.child(
                    div()
                        .min_w_0()
                        .when(narrow, |cell| cell.w_full())
                        .when(!narrow, |cell| cell.w(relative(0.5)))
                        .child(self.searchable_inset_row(
                            field.item(),
                            &description,
                            &palette,
                            false,
                            control,
                        )),
                );
            }
            numbers = numbers.child(inset_group_divider(&palette)).child(row);
        }
        let preview_height = ((settings.font_size * settings.line_height_multiplier * 8.0)
            + 2.0 * settings.terminal_padding_px
            + 1.0)
            .max(160.0);
        let scale = window.scale_factor().max(1.0);
        let line_pixels =
            (settings.font_size * settings.line_height_multiplier * scale).round() / scale;
        let row_px = palette.style.inset_row_px();
        v_flex().w_full().min_w_0()
            .child(h_flex().w_full().min_w_0().items_center().justify_between().gap(px(8.0))
                .child(div().flex_1().min_w_0().child(setting_group_title(tr(lang, "Typography & Layout", "字体与排版"), &palette)))
                .child(div().flex_shrink_0().whitespace_nowrap().text_size(palette.font_caption()).text_color(palette.text_muted).child(tr(lang, "Live · Auto-saved", "即时生效 · 自动保存"))))
            .child(inset_group_card(&palette)
                .child(self.searchable_inset_row(SettingItem::FontFamily, "", &palette, true, font_control))
                .child(div().w_full().px(row_px).pb(px(10.0)).text_size(palette.font_caption()).text_color(palette.text_muted)
                    .child(tr(lang, "CJK: automatic system fallback · Nerd / Powerline symbols: included", "中文：系统自动回退 · Nerd / Powerline 符号：内置支持")))
                .child(inset_group_divider(&palette))
                .child(h_flex().w_full().min_w_0().px(row_px).py(px(10.0)).items_center().justify_between().gap(px(8.0))
                    .child(div().text_size(palette.font_item()).font_weight(FontWeight::MEDIUM).child(tr(lang, "Terminal Preview", "终端预览")))
                    .child(segmented_shell(&palette).children(PreviewSample::ALL.map(|sample| {
                        segmented_option(("typography-sample", sample as usize), sample.label(lang), self.typography.sample == sample, &palette)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.typography.sample != sample {
                                    this.typography.sample = sample;
                                    let engine = preview_engine(&this.settings, sample);
                                    this.typography.preview.update(cx, |preview, cx| preview.set_offline_engine(engine, cx));
                                    cx.notify();
                                }
                            }))
                    }))))
                .child(div().w_full().min_w_0().px(row_px).child(div().id("typography-terminal-preview").role(Role::Group)
                    .aria_label(tr(lang, "Terminal preview", "终端预览")).w_full().h(px(preview_height.min(240.0)))
                    .overflow_scroll().rounded(palette.radius_control()).border_1().border_color(palette.border_subtle).bg(rgb(settings.palette.background.to_u32()))
                    .child(div().w_full().h(px(preview_height)).child(self.typography.preview.clone())).test_support()))
                .child(v_flex().w_full().min_w_0().px(row_px).py(px(9.0)).gap(px(2.0)).text_size(palette.font_caption()).text_color(palette.text_muted)
                    .child(format!("{:.1} px · {} {line_pixels:.1} px · {} {:.0}%", settings.font_size, tr(lang, "Line height", "行高"), tr(lang, "Cell width", "字符宽度"), settings.cell_width_multiplier * 100.0))
                    .child(tr(lang, "Shown at actual size. Scroll to view overflowing content.", "按实际字号显示，超出时可滚动查看。")))
                .child(numbers)
                .when_some(self.typography.error, |card, field| {
                    let (min, max, _) = field.range();
                    card.child(div().px(row_px).pb(px(8.0)).text_size(palette.font_caption()).text_color(palette.danger_fg)
                        .child(format!("{}: {} ({min}–{max} {})", field.item().label(lang), tr(lang, "Enter a valid number", "请输入有效数值"), field.unit())))
                })
                .child(inset_group_divider(&palette))
                .child(self.searchable_inset_row(SettingItem::FontLigatures, "", &palette, false,
                    small_switch("typography-ligatures").checked(settings.font_ligatures).on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.mutate_settings(cx, |settings| settings.font_ligatures = *checked);
                    }))))
                .child(h_flex().w_full().min_w_0().px(row_px).pb(px(11.0)).gap(px(8.0)).flex_wrap().items_center().justify_between()
                    .child(div().text_size(palette.font_caption()).text_color(palette.text_muted).child(tr(lang, "Enter a value, then press Enter or leave the field.", "输入数值后按 Enter 或离开输入框生效。")))
                    .child(Button::new("typography-reset").xsmall().ghost().label(tr(lang, "Reset Typography & Layout", "恢复默认"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.mutate_settings(cx, AppSettings::reset_terminal_typography) {
                                this.typography.error = None;
                                this.sync_typography(window, cx);
                                for field in TypographyValue::ALL {
                                    this.typography.values[field.index()].update(cx, |input, cx| input.set_value(field.format(field.read(&this.settings)), window, cx));
                                }
                            }
                        })))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::select::SelectItem;
    use gpui_kit::test::TestWindowExt;
    use std::prelude::rust_2024::test;

    #[test]
    fn font_search_ignores_spaces_and_case() {
        assert!(FontChoice("JetBrains Mono".into()).matches("jetbrainsmono"));
        assert!(FontChoice("Source Code Pro".into()).matches(" CODE PRO "));
        assert!(!FontChoice("Hack".into()).matches("Fira"));
    }

    #[test]
    fn typed_values_reject_nonfinite_and_obey_display_units() {
        for text in ["", "NaN", "inf", "-inf", "abc"] {
            assert_eq!(TypographyValue::Width.parse(text), None);
        }
        assert_eq!(TypographyValue::Width.parse("250"), Some(150.0));
        assert_eq!(TypographyValue::Height.parse("1.275"), Some(1.28));
        let mut settings = pipit_core::AppSettings::default();
        TypographyValue::Width.write(&mut settings, 120.0);
        assert_eq!(settings.cell_width_multiplier, 1.2);
    }

    #[gpui_kit::test]
    fn preferences_typography_applies_input_and_keeps_preview_at_actual_size(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(pipit_core::SettingsStore::open(
            directory.path().join("settings.json"),
        ));
        store
            .update(|settings| {
                settings.reduce_motion = true;
                settings.cursor_style = TerminalCursorStyle::Beam;
                settings.language = pipit_core::AppLanguage::En;
            })
            .unwrap();
        let vault =
            Arc::new(pipit_vault::VaultService::open(&directory.path().join("vault.db")).unwrap());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let themes = Arc::new(parking_lot::RwLock::new(crate::ThemeRegistry::new()));
        let (handle, preferences) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(860.0), px(620.0)),
                        cx,
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        SettingsWindow::new(
                            super::super::SettingsSection::Terminal,
                            store.clone(),
                            vault,
                            themes,
                            runtime.handle().clone(),
                            window,
                            cx,
                        )
                    })
                },
            )
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("typography-font-picker").visible());
            assert!(window.find("typography-terminal-preview").visible());
            preferences.update(cx, |settings, cx| {
                settings.typography.values[0].update(cx, |input, cx| {
                    input.set_value("32", window, cx);
                    input.focus(window, cx);
                });
            });
            window.render_frame(cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(store.snapshot().font_size, 32.0);
            assert_eq!(
                preferences.read(cx).typography.preview.read(cx).font_size(),
                32.0
            );
            preferences.update(cx, |settings, cx| {
                settings.typography.values[2]
                    .update(cx, |input, cx| input.set_value("NaN", window, cx));
                settings.apply_typography_value(TypographyValue::Width, window, cx);
                assert_eq!(settings.typography.error, Some(TypographyValue::Width));
                assert_eq!(settings.settings.cell_width_multiplier, 1.0);
                settings.typography.values[2]
                    .update(cx, |input, cx| input.set_value("120", window, cx));
                settings.apply_typography_value(TypographyValue::Width, window, cx);
                assert_eq!(settings.settings.cell_width_multiplier, 1.2);
                assert_eq!(
                    settings
                        .typography
                        .preview
                        .read(cx)
                        .engine()
                        .unwrap()
                        .size()
                        .cols,
                    52
                );
                settings.mutate_settings(cx, AppSettings::reset_terminal_typography);
                settings.sync_typography(window, cx);
            });
            window.render_frame(cx);
            assert_eq!(store.snapshot().cursor_style, TerminalCursorStyle::Beam);
            assert_eq!(store.snapshot().language, pipit_core::AppLanguage::En);
            assert_eq!(store.snapshot().font_size, AppSettings::DEFAULT_FONT_SIZE);
            assert_eq!(
                preferences.read(cx).typography.preview.read(cx).font_size(),
                AppSettings::DEFAULT_FONT_SIZE
            );
        })
        .unwrap();
        cx.simulate_window_resize(handle.into(), size(px(720.0), px(480.0)));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let bounds = window.find("typography-font-picker").bounds();
            assert!(bounds.size.width > px(150.0));
            assert!(bounds.right() <= window.viewport_size().width);
            let target = window.find(SettingItem::CellWidthMultiplier.id()).bounds();
            let scroll = &preferences.read(cx).setting_scroll;
            scroll.set_offset(point(px(0.0), scroll.bounds().origin.y - target.origin.y));
            window.render_frame(cx);
            assert!(window.find(SettingItem::CellWidthMultiplier.id()).visible());
            assert!(window.find("typography-number-2").visible());
            window.remove_window();
        })
        .unwrap();
        drop(preferences);
    }
}
