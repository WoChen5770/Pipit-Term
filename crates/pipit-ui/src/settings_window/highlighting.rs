use gpui_kit::{Context, Focusable, Window};
use pipit_core::{HighlightRule, RgbColor};
use pipit_terminal::HighlightMatcher;
use uuid::Uuid;

use super::{BannerTone, SettingsWindow};
use crate::i18n::tr;

impl SettingsWindow {
    pub(crate) fn open_highlight_rule_editor(
        &mut self,
        rule: Option<HighlightRule>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hl_editing_rule_id = rule.as_ref().map(|rule| rule.id);
        self.hl_name_input.update(cx, |input, cx| {
            input.set_value(
                rule.as_ref()
                    .map_or_else(String::new, |rule| rule.name.clone()),
                window,
                cx,
            )
        });
        self.hl_pattern_input.update(cx, |input, cx| {
            input.set_value(
                rule.as_ref()
                    .map_or_else(String::new, |rule| rule.pattern.clone()),
                window,
                cx,
            )
        });
        self.hl_fg_input.update(cx, |input, cx| {
            input.set_value(
                rule.as_ref().map_or_else(
                    || "#F87171".to_string(),
                    |rule| {
                        rule.fg
                            .map_or_else(String::new, |color| color.to_hex_string())
                    },
                ),
                window,
                cx,
            )
        });
        self.hl_bg_input.update(cx, |input, cx| {
            input.set_value(
                rule.as_ref()
                    .and_then(|rule| rule.bg)
                    .map_or_else(|| "#101820".to_string(), |color| color.to_hex_string()),
                window,
                cx,
            )
        });
        self.hl_bg_enabled = rule.as_ref().is_some_and(|rule| rule.bg.is_some());
        self.hl_bold = rule.as_ref().is_none_or(|rule| rule.bold);
        self.hl_underline = rule.as_ref().is_some_and(|rule| rule.underline);
        self.hl_editor_open = true;
        self.hl_error = None;
        window.focus(&self.hl_name_input.focus_handle(cx), cx);
        cx.notify();
    }

    pub(crate) fn close_highlight_rule_editor(&mut self, cx: &mut Context<Self>) {
        self.hl_editor_open = false;
        self.hl_editing_rule_id = None;
        self.hl_error = None;
        cx.notify();
    }

    fn save_highlight_rule(&mut self, mut rule: HighlightRule, cx: &mut Context<Self>) -> bool {
        let editing_id = self.hl_editing_rule_id;
        let mut saved = false;
        let persisted = self.mutate_settings(cx, |settings| {
            if let Some(editing_id) = editing_id
                && let Some(existing) = settings
                    .highlighting
                    .rules
                    .iter_mut()
                    .find(|existing| existing.id == editing_id)
            {
                rule.id = existing.id;
                rule.enabled = existing.enabled;
                *existing = rule;
                saved = true;
            } else if editing_id.is_none() {
                settings.highlighting.rules.push(rule);
                saved = true;
            }
        });
        if persisted && !saved {
            self.hl_error = Some(
                tr(
                    self.lang(),
                    "This rule no longer exists. Close the editor and select another rule.",
                    "此规则已被删除，请关闭编辑器并重新选择规则。",
                )
                .to_string(),
            );
            cx.notify();
        }
        persisted && saved
    }

    pub(crate) fn submit_highlight_rule(&mut self, cx: &mut Context<Self>) {
        let lang = self.lang();
        let name = self.hl_name_input.read(cx).value().trim().to_string();
        let pattern = self.hl_pattern_input.read(cx).value().trim().to_string();
        if name.is_empty() || pattern.is_empty() {
            self.hl_error = Some(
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

        let fg_hex = self.hl_fg_input.read(cx).value().trim().to_string();
        let bg_hex = self.hl_bg_input.read(cx).value().trim().to_string();
        let fg = RgbColor::parse_hex(&fg_hex);
        let bg = RgbColor::parse_hex(&bg_hex);
        if (!fg_hex.is_empty() && fg.is_none()) || (self.hl_bg_enabled && bg.is_none()) {
            self.hl_error = Some(
                tr(
                    lang,
                    "Invalid hex color (expected e.g. #91B800).",
                    "颜色格式无效（请输入如 #91B800 的十六进制颜色）。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let candidate = HighlightRule {
            id: self.hl_editing_rule_id.unwrap_or_else(Uuid::new_v4),
            name,
            pattern,
            fg,
            bg: if self.hl_bg_enabled { bg } else { None },
            bold: self.hl_bold,
            underline: self.hl_underline,
            // Validate even a disabled rule; saving preserves its current enabled state.
            enabled: true,
        };
        if let Err(err) = HighlightMatcher::compile(vec![candidate.clone()]) {
            self.hl_error = Some(format!(
                "{}: {err}",
                tr(lang, "Invalid regex", "无效正则表达式")
            ));
            cx.notify();
            return;
        }
        let editing = self.hl_editing_rule_id.is_some();
        if self.save_highlight_rule(candidate, cx) {
            self.close_highlight_rule_editor(cx);
            self.show_toast(
                BannerTone::Success,
                if editing {
                    tr(lang, "Rule updated", "已更新规则")
                } else {
                    tr(lang, "Rule added", "已添加规则")
                },
                cx,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};
    use parking_lot::RwLock;
    use pipit_core::{RgbColor, SettingsStore};
    use pipit_vault::VaultService;

    use super::*;
    use crate::settings_window::SettingsSection;
    use crate::themes::ThemeRegistry;

    #[gpui_kit::test]
    fn built_in_rules_can_be_edited_in_place_through_the_settings_ui(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings_store = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        let disabled_id = settings_store.snapshot().highlighting.rules[2].id;
        settings_store
            .update(|settings| {
                settings
                    .highlighting
                    .rules
                    .iter_mut()
                    .find(|rule| rule.id == disabled_id)
                    .unwrap()
                    .enabled = false;
            })
            .unwrap();
        let original_rules = settings_store.snapshot().highlighting.rules.clone();
        assert_eq!(original_rules.len(), 8);
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        let (handle, settings) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    SettingsWindow::new(
                        SettingsSection::Highlighting,
                        Arc::clone(&settings_store),
                        Arc::clone(&vault),
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });

        for (index, original) in original_rules.iter().enumerate() {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.click(format!("hl-edit-{}", original.id), cx);
                window.render_frame(cx);
            })
            .unwrap();

            let prefilled = cx.update(|cx| {
                let view = settings.read(cx);
                (
                    view.hl_editing_rule_id,
                    view.hl_name_input.read(cx).value().to_string(),
                    view.hl_pattern_input.read(cx).value().to_string(),
                    view.hl_bold,
                    view.hl_underline,
                )
            });
            assert_eq!(prefilled.0, Some(original.id));
            assert_eq!(prefilled.1, original.name);
            assert_eq!(prefilled.2, original.pattern);
            assert_eq!(prefilled.3, original.bold);
            assert_eq!(prefilled.4, original.underline);

            cx.update_window(handle, |_, window, cx| {
                settings.update(cx, |view, cx| {
                    view.hl_name_input.update(cx, |input, cx| {
                        input.set_value(format!("Preset {index} edited"), window, cx)
                    });
                    view.hl_pattern_input.update(cx, |input, cx| {
                        input.set_value(format!("EDITED_{index}"), window, cx)
                    });
                    view.hl_fg_input
                        .update(cx, |input, cx| input.set_value("#123456", window, cx));
                    view.hl_bg_input
                        .update(cx, |input, cx| input.set_value("#101820", window, cx));
                });
                if original.bold {
                    window.click("hl-bold-toggle", cx);
                }
                if !original.underline {
                    window.click("hl-underline-toggle", cx);
                }
                window.click("hl-bg-toggle", cx);
                window.render_frame(cx);
                window.click("hl-save-btn", cx);
                window.render_frame(cx);
            })
            .unwrap();

            let saved = settings_store.snapshot();
            let edited = &saved.highlighting.rules[index];
            assert_eq!(edited.id, original.id);
            assert_eq!(edited.name, format!("Preset {index} edited"));
            assert_eq!(edited.pattern, format!("EDITED_{index}"));
            assert_eq!(edited.fg, Some(RgbColor::from_hex(0x123456)));
            assert_eq!(edited.bg, Some(RgbColor::from_hex(0x101820)));
            assert!(!edited.bold);
            assert!(edited.underline);
            assert_eq!(edited.enabled, original.enabled);
            assert_eq!(saved.highlighting.rules.len(), original_rules.len());
        }

        let reloaded = SettingsStore::open(dir.path().join("settings.json"));
        assert_eq!(
            reloaded.snapshot().highlighting.rules,
            settings_store.snapshot().highlighting.rules
        );
    }
}
