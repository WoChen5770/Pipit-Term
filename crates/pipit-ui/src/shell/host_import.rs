//! Unified GPUI third-party host migration & PortableBundle import/export wizard.

use std::collections::HashMap;
use std::path::PathBuf;
use uuid::Uuid;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    DuplicatePolicy, ImportAction, ImportInputMode, ImportOptions, ImportPlan, ImportReport,
    ImportSourceKind, ImportTarget, ImportTextEncoding, ResolvedLanguage, SecretText, VaultStatus,
    host_has_password, import_from_path,
};
use pipit_ui_controls::Button;
use pipit_vault::{VaultError, VaultImportRequest, VaultService};

use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3};
use crate::i18n::tr;
use crate::ui_kit::{
    StatusChip, form_input, inset_group_card, modal_header_title, modal_shell, protocol_badge,
    reset_secret_input, segmented_shell, small_switch, status_chip,
};
use crate::ui_theme::UiSemanticPalette;

use super::{ActiveModal, AppShell};

const MODAL_IMPORT_WIDTH_PX: f32 = 760.0;
const MAX_PREVIEW_ROWS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostImportStep {
    SelectSource,
    Preview,
}

pub(crate) struct HostImportModal {
    pub(crate) step: HostImportStep,
    pub(crate) source: ImportSourceKind,
    pub(crate) selected_path: Option<PathBuf>,
    pub(crate) secondary_path: Option<PathBuf>,
    pub(crate) encoding: ImportTextEncoding,
    pub(crate) master_password_input: Entity<InputState>,
    pub(crate) parsing: bool,
    request_id: Uuid,
    plan: ImportPlan,
    pub(crate) error: Option<String>,
    pub(crate) report: Option<ImportReport>,
    pub(crate) duplicate_policy: DuplicatePolicy,
    pub(crate) wrap_in_root_group: bool,
    pub(crate) save_passwords: bool,
}

impl HostImportModal {
    pub(crate) fn new(
        lang: ResolvedLanguage,
        window: &mut Window,
        cx: &mut Context<AppShell>,
    ) -> Self {
        let master_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(
                    lang,
                    "Master or export password (optional)",
                    "主密码或导出密码（可选）",
                ))
                .masked(true)
        });
        Self {
            step: HostImportStep::SelectSource,
            source: ImportSourceKind::OpenSsh,
            selected_path: None,
            secondary_path: None,
            encoding: ImportTextEncoding::Auto,
            master_password_input,
            parsing: false,
            request_id: Uuid::new_v4(),
            plan: ImportPlan::default(),
            error: None,
            report: None,
            duplicate_policy: DuplicatePolicy::Skip,
            wrap_in_root_group: false,
            save_passwords: true,
        }
    }

    pub(crate) fn clear_secrets(&mut self, window: &mut Window, cx: &mut App) {
        self.invalidate_parse();
        reset_secret_input(&self.master_password_input, "", window, cx);
    }

    fn invalidate_parse(&mut self) {
        self.request_id = Uuid::new_v4();
        self.parsing = false;
        self.step = HostImportStep::SelectSource;
        self.error = None;
        self.clear_report();
    }

    fn clear_report(&mut self) {
        self.plan = ImportPlan::default();
        if let Some(mut report) = self.report.take() {
            report.zeroize_secrets();
        }
    }

    fn begin_parse(&mut self) -> Uuid {
        self.request_id = Uuid::new_v4();
        self.parsing = true;
        self.error = None;
        self.request_id
    }

    fn finish_parse(
        &mut self,
        request_id: Uuid,
        parsed: Result<ImportReport, tokio::task::JoinError>,
        lang: ResolvedLanguage,
        vault: &VaultService,
    ) {
        if !self.parsing || self.request_id != request_id {
            return;
        }
        self.parsing = false;
        match parsed {
            Ok(report) => {
                if report.hosts.is_empty() && !report.requires_master_password {
                    self.error = Some(
                        report
                            .warnings
                            .first()
                            .map(|w| format!("{}: {}", w.source_item, w.reason))
                            .unwrap_or_else(|| {
                                tr(
                                    lang,
                                    "No importable hosts were found in the selected path.",
                                    "所选路径中未解析到可导入的主机。",
                                )
                                .to_string()
                            }),
                    );
                    self.clear_report();
                    self.step = HostImportStep::SelectSource;
                } else {
                    self.show_report(report, vault);
                }
            }
            Err(err) => {
                self.invalidate_parse();
                self.error = Some(format!("Import task failed: {err}"));
            }
        }
    }

    fn show_report(&mut self, mut report: ImportReport, vault: &VaultService) {
        self.clear_report();
        for host in &mut report.hosts {
            host.tags.clear();
        }
        self.report = Some(report);
        self.step = HostImportStep::Preview;
        self.refresh_plan(vault, &HashMap::new());
    }

    fn refresh_plan(&mut self, vault: &VaultService, choices: &HashMap<usize, ImportTarget>) {
        let Some(report) = &self.report else { return };
        match vault.preview_host_import(report, self.duplicate_policy, choices) {
            Ok(plan) => {
                self.plan = plan;
                self.error = None;
            }
            Err(err) => {
                self.invalidate_parse();
                self.error = Some(err.to_string());
            }
        }
    }
}

impl Drop for HostImportModal {
    fn drop(&mut self) {
        self.clear_report();
    }
}

impl AppShell {
    pub(crate) fn open_host_import_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.displayed_vault_status() != VaultStatus::Unlocked {
            return;
        }
        self.active_context_menu = None;
        let modal = HostImportModal::new(self.lang(), window, cx);
        self.active_modal = Some(ActiveModal::HostImport(Box::new(modal)));
        self.closing_modal = None;
        cx.notify();
    }

    fn select_import_source(
        &mut self,
        source: ImportSourceKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        let Some(ActiveModal::HostImport(modal)) = self.active_modal.as_mut() else {
            return;
        };
        if modal.source == source {
            return;
        }
        modal.source = source;
        modal.selected_path = None;
        modal.secondary_path = None;
        modal.encoding = ImportTextEncoding::Auto;
        modal.invalidate_parse();
        let placeholder = master_password_placeholder(source, lang);
        reset_secret_input(&modal.master_password_input, placeholder, window, cx);
        cx.notify();
    }

    fn pick_import_path(
        &mut self,
        directories: bool,
        secondary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        let Some(ActiveModal::HostImport(modal)) = self.active_modal.as_mut() else {
            return;
        };
        modal.invalidate_parse();
        let picker_id = modal.request_id;
        cx.notify();
        let prompt_text = if secondary {
            tr(
                lang,
                "Choose MobaXterm Stored Passwords.txt",
                "选择 MobaXterm 密码导出文件 (Stored Passwords.txt)",
            )
        } else if directories {
            tr(lang, "Choose source directory", "选择客户端配置目录")
        } else {
            tr(lang, "Choose export file", "选择客户端导出文件")
        };

        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: false,
            prompt: Some(prompt_text.into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let Some(path) = dialog
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|paths| paths.into_iter().next())
            else {
                return;
            };
            let _ = view.update_in(cx, |this, _, cx| {
                let Some(ActiveModal::HostImport(modal)) = this.active_modal.as_mut() else {
                    return;
                };
                if modal.request_id != picker_id {
                    return;
                }
                modal.invalidate_parse();
                if secondary {
                    modal.secondary_path = Some(path);
                } else {
                    modal.selected_path = Some(path);
                    modal.error = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn use_default_openssh_path(&mut self, cx: &mut Context<Self>) {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let default_path = home.join(".ssh").join("config");
        let lang = self.lang();
        let Some(ActiveModal::HostImport(modal)) = self.active_modal.as_mut() else {
            return;
        };
        modal.invalidate_parse();
        if default_path.is_file() {
            modal.selected_path = Some(default_path);
            modal.error = None;
        } else {
            modal.error = Some(
                tr(
                    lang,
                    "Default ~/.ssh/config was not found; pick a file manually.",
                    "未找到默认 ~/.ssh/config 文件，请手动选择文件。",
                )
                .to_string(),
            );
        }
        cx.notify();
    }

    pub(crate) fn run_host_import_parse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.lang();
        let (source, path, secondary_path, encoding, master_secret, request_id) = {
            let Some(ActiveModal::HostImport(modal)) = self.active_modal.as_mut() else {
                return;
            };
            let Some(path) = modal.selected_path.clone() else {
                modal.error = Some(
                    tr(
                        lang,
                        "Select a file or folder before previewing.",
                        "请先选择要导入的文件或目录。",
                    )
                    .to_string(),
                );
                cx.notify();
                return;
            };
            let raw_master = modal.master_password_input.read(cx).value().to_string();
            let master_secret = (!raw_master.is_empty()).then(|| SecretText::new(raw_master));
            let request_id = modal.begin_parse();
            (
                modal.source,
                path,
                modal.secondary_path.clone(),
                modal.encoding,
                master_secret,
                request_id,
            )
        };
        cx.notify();

        let runtime = self.tokio_handle.clone();
        cx.spawn_in(window, async move |view, cx| {
            let parsed = runtime
                .spawn_blocking(move || {
                    let options = ImportOptions {
                        master_password: master_secret.as_ref(),
                        secondary_path: secondary_path.as_deref(),
                        encoding,
                    };
                    import_from_path(source, &path, &options)
                })
                .await;

            let _ = view.update_in(cx, |this, _, cx| {
                let Some(ActiveModal::HostImport(modal)) = this.active_modal.as_mut() else {
                    return;
                };
                modal.finish_parse(request_id, parsed, lang, &this.vault);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn commit_host_import_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.displayed_vault_status() != VaultStatus::Unlocked {
            self.dismiss_modal(window, cx);
            return;
        }
        let lang = self.lang();
        let result = {
            let Some(ActiveModal::HostImport(modal)) = self.active_modal.as_mut() else {
                return;
            };
            if modal.parsing || modal.plan.conflict.is_some() {
                return;
            }
            let Some(report) = modal.report.take() else {
                return;
            };
            let spec = modal.source.spec();
            let wrap_in_root_group = modal.wrap_in_root_group.then(|| match lang {
                ResolvedLanguage::En => format!("Imported · {}", spec.name_en),
                ResolvedLanguage::ZhCn => format!("导入 · {}", spec.name_zh),
            });
            let request = VaultImportRequest {
                report,
                duplicate_policy: modal.duplicate_policy,
                save_passwords: modal.save_passwords,
                wrap_in_root_group,
            };
            let result = self
                .vault
                .commit_reviewed_host_import(&request, Some(&modal.plan));
            modal.report = Some(request.report);
            result
        };

        match result {
            Ok(summary) => {
                self.dismiss_modal(window, cx);
                let msg = match lang {
                    ResolvedLanguage::En => {
                        let mut parts = Vec::new();
                        if summary.hosts_added > 0 {
                            parts.push(format!("{} added", summary.hosts_added));
                        }
                        if summary.hosts_overwritten > 0 {
                            parts.push(format!("{} overwritten", summary.hosts_overwritten));
                        }
                        if summary.hosts_skipped > 0 {
                            parts.push(format!("{} skipped", summary.hosts_skipped));
                        }
                        if summary.groups_created > 0 {
                            parts.push(format!("{} groups", summary.groups_created));
                        }
                        if summary.passwords_saved > 0 {
                            parts.push(format!("{} passwords saved", summary.passwords_saved));
                        }
                        if parts.is_empty() {
                            "Import finished with no changes".to_string()
                        } else {
                            format!("Imported: {}", parts.join(", "))
                        }
                    }
                    ResolvedLanguage::ZhCn => {
                        let mut parts = Vec::new();
                        if summary.hosts_added > 0 {
                            parts.push(format!("新增 {} 台", summary.hosts_added));
                        }
                        if summary.hosts_overwritten > 0 {
                            parts.push(format!("覆盖 {} 台", summary.hosts_overwritten));
                        }
                        if summary.hosts_skipped > 0 {
                            parts.push(format!("跳过 {} 台", summary.hosts_skipped));
                        }
                        if summary.groups_created > 0 {
                            parts.push(format!("新建 {} 个分组", summary.groups_created));
                        }
                        if summary.passwords_saved > 0 {
                            parts.push(format!("保存 {} 条密码", summary.passwords_saved));
                        }
                        if parts.is_empty() {
                            "导入完成，无新增变更".to_string()
                        } else {
                            format!("导入完成：{}", parts.join("，"))
                        }
                    }
                };
                self.toast_message = Some(msg);
                cx.notify();
            }
            Err(err) => {
                if let Some(ActiveModal::HostImport(modal)) = self.active_modal.as_mut() {
                    if matches!(err, VaultError::RecordChanged) {
                        modal.refresh_plan(&self.vault, &HashMap::new());
                        modal.error = Some(
                            tr(
                                lang,
                                "Hosts changed. Review the updated preview before importing.",
                                "主机已变更，请核对更新后的预览再导入。",
                            )
                            .to_owned(),
                        );
                    } else if let VaultError::InvalidImportJump(name) = err {
                        modal.error = Some(match lang {
                            ResolvedLanguage::En => format!(
                                "Cannot resolve the jump host for {name}. Check the bundle or choose Rename to keep both hosts."
                            ),
                            ResolvedLanguage::ZhCn => format!(
                                "无法匹配 {name} 的跳板机，请检查导出包或选择“重命名保留”。"
                            ),
                        });
                    } else {
                        modal.error = Some(err.to_string());
                    }
                }
                cx.notify();
            }
        }
    }

    fn export_portable_hosts_json(&mut self, cx: &mut Context<Self>) {
        if self.displayed_vault_status() != VaultStatus::Unlocked {
            return;
        }
        let lang = self.lang();
        let bundle = match self.vault.export_portable_bundle() {
            Ok(b) => b,
            Err(err) => {
                self.toast_message = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        let start = dirs::download_dir().unwrap_or_default();
        let path_prompt = cx.prompt_for_new_path(&start, Some("pipit-hosts-portable.json"));
        let runtime = self.tokio_handle.clone();
        let vault = self.vault.clone();
        cx.spawn(async move |this, cx| {
            let Some(path) = path_prompt.await.ok().and_then(Result::ok).flatten() else {
                return;
            };
            let result = runtime
                .spawn_blocking(move || -> Result<usize, String> {
                    if vault.status() != VaultStatus::Unlocked {
                        return Err("Vault locked before export".to_string());
                    }
                    let count = bundle.hosts.len();
                    let json = serde_json::to_vec_pretty(&bundle)
                        .map_err(|e| format!("Failed to serialize portable bundle: {e}"))?;
                    std::fs::write(&path, json)
                        .map_err(|e| format!("Failed to write export file: {e}"))?;
                    Ok(count)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.toast_message = Some(match result {
                    Ok(Ok(count)) => match lang {
                        ResolvedLanguage::En => {
                            format!("Exported {count} host(s) without credentials")
                        }
                        ResolvedLanguage::ZhCn => {
                            format!("已导出 {count} 台主机（不含密码与私钥）")
                        }
                    },
                    Ok(Err(e)) => e,
                    Err(e) => e.to_string(),
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn render_host_import_modal(
        &self,
        modal: &HostImportModal,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let spec = modal.source.spec();

        let step_subtitle = match modal.step {
            HostImportStep::SelectSource => tr(
                lang,
                "Step 1 of 2 · Choose client source, export path, and optional master password",
                "第 1/2 步 · 选择客户端来源、导入文件或目录，以及可选解密密码",
            ),
            HostImportStep::Preview => tr(
                lang,
                "Step 2 of 2 · Review parsed hosts, groups, passwords, and conflict policy",
                "第 2/2 步 · 预览解析结果、分组树、密码与冲突策略",
            ),
        };

        let header = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(px(SPACE_2))
            .child(
                v_flex()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(modal_header_title(
                        tr(lang, "Import Hosts", "导入主机配置"),
                        &palette,
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(step_subtitle),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        Button::new("import-wizard-export-portable")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(LucideIcon::Upload).size(px(13.0)))
                            .label(tr(lang, "Export JSON", "导出无凭证包"))
                            .tooltip(tr(
                                lang,
                                "Export saved hosts and groups without passwords or private keys",
                                "导出已保存主机与分组（不含密码与私钥）",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_portable_hosts_json(cx);
                            })),
                    )
                    .child(
                        Button::new("import-wizard-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dismiss_modal(window, cx);
                            })),
                    ),
            );

        let (body, footer) = match modal.step {
            HostImportStep::SelectSource => {
                let body = self.render_import_select_source_body(modal, spec, &palette, lang, cx);
                let can_parse = modal.selected_path.is_some() && !modal.parsing;
                let footer = h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(
                                lang,
                                "Local read-only parsing · never contacts remote hosts",
                                "纯本地只读解析，不会主动联网或执行脚本",
                            )),
                    )
                    .child(
                        h_flex()
                            .gap(px(SPACE_2))
                            .child(
                                Button::new("import-wizard-cancel")
                                    .ghost()
                                    .small()
                                    .label(tr(lang, "Cancel", "取消"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.dismiss_modal(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("import-wizard-parse")
                                    .primary()
                                    .small()
                                    .disabled(!can_parse)
                                    .label(if modal.parsing {
                                        tr(lang, "Parsing…", "正在解析…")
                                    } else {
                                        tr(lang, "Parse & Preview", "解析并预览")
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.run_host_import_parse(window, cx);
                                    })),
                            ),
                    )
                    .into_any_element();
                (body, footer)
            }
            HostImportStep::Preview => {
                let (body, options, actionable_count) =
                    self.render_import_preview_body(modal, &palette, lang, cx);
                let commit_label = match lang {
                    ResolvedLanguage::En => format!("Import {actionable_count} Host(s)"),
                    ResolvedLanguage::ZhCn => format!("确认导入 {actionable_count} 台主机"),
                };
                let actions = h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .child(
                        Button::new("import-wizard-back")
                            .ghost()
                            .small()
                            .icon(IconName::ChevronLeft)
                            .label(tr(lang, "Back", "上一步"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(ActiveModal::HostImport(modal)) =
                                    this.active_modal.as_mut()
                                {
                                    modal.invalidate_parse();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        h_flex()
                            .gap(px(SPACE_2))
                            .child(
                                Button::new("import-wizard-cancel")
                                    .ghost()
                                    .small()
                                    .label(tr(lang, "Cancel", "取消"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.dismiss_modal(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("import-wizard-commit")
                                    .primary()
                                    .small()
                                    .disabled(
                                        actionable_count == 0
                                            || modal.parsing
                                            || modal.plan.conflict.is_some(),
                                    )
                                    .label(commit_label)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.commit_host_import_modal(window, cx);
                                    })),
                            ),
                    )
                    .into_any_element();
                let footer = v_flex()
                    .id("import-preview-footer")
                    .w_full()
                    .gap(px(SPACE_3))
                    .child(options)
                    .child(actions)
                    .test_support()
                    .into_any_element();
                (body, footer)
            }
        };

        modal_shell(
            "host-import-scroll",
            px(MODAL_IMPORT_WIDTH_PX),
            viewport,
            &palette,
            header,
            body,
            Some(footer),
        )
        .into_any_element()
    }

    fn render_import_select_source_body(
        &self,
        modal: &HostImportModal,
        spec: pipit_core::ImportSourceSpec,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut tiles = h_flex().w_full().flex_wrap().gap(px(SPACE_2));
        for kind in ImportSourceKind::ALL {
            let item = kind.spec();
            let active = kind == modal.source;
            let name = match lang {
                ResolvedLanguage::En => item.name_en,
                ResolvedLanguage::ZhCn => item.name_zh,
            };
            let hint = match lang {
                ResolvedLanguage::En => item.format_hint_en,
                ResolvedLanguage::ZhCn => item.format_hint_zh,
            };
            let tile_id = SharedString::from(format!("import-source-{}", item.id));
            tiles = tiles.child(
                div()
                    .id(tile_id)
                    .w(px(164.0))
                    .px(px(SPACE_3))
                    .py(px(SPACE_2))
                    .rounded(palette.radius_control())
                    .bg(if active {
                        palette.accent_soft
                    } else {
                        palette.card
                    })
                    .border_1()
                    .border_color(if active {
                        palette.accent_line
                    } else {
                        palette.border_subtle
                    })
                    .cursor_pointer()
                    .hover(|s| s.border_color(palette.accent_line))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_import_source(kind, window, cx);
                    }))
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap(px(3.0))
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(SPACE_1))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(palette.font_body())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if active {
                                                palette.accent_ink(palette.accent_soft)
                                            } else {
                                                palette.text_primary
                                            })
                                            .child(name),
                                    )
                                    .when(item.supports_master_password, |row| {
                                        row.child(status_chip(
                                            tr(lang, "Decrypt", "解密"),
                                            StatusChip::Accent,
                                            palette,
                                        ))
                                    })
                                    .when(
                                        !item.supports_master_password
                                            && item.supports_password_import,
                                        |row| {
                                            row.child(status_chip(
                                                tr(lang, "Pwd", "含密码"),
                                                StatusChip::Ok,
                                                palette,
                                            ))
                                        },
                                    ),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_muted)
                                    .child(hint),
                            ),
                    )
                    .test_support(),
            );
        }

        let selected_label = modal
            .selected_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| {
                tr(
                    lang,
                    "No file or directory selected yet",
                    "尚未选择文件或目录",
                )
                .to_string()
            });

        let mut pick_buttons = h_flex().flex_shrink_0().items_center().gap(px(SPACE_2));
        if modal.source == ImportSourceKind::OpenSsh {
            pick_buttons = pick_buttons.child(
                Button::new("import-use-default-openssh")
                    .ghost()
                    .xsmall()
                    .label(tr(lang, "Use ~/.ssh/config", "使用 ~/.ssh/config"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.use_default_openssh_path(cx);
                    })),
            );
        }
        match spec.input_mode {
            ImportInputMode::File => {
                pick_buttons = pick_buttons.child(
                    Button::new("import-pick-file")
                        .outline()
                        .small()
                        .icon(IconName::FolderOpen)
                        .label(tr(lang, "Choose File…", "选择文件…"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.pick_import_path(false, false, window, cx);
                        })),
                );
            }
            ImportInputMode::Directory => {
                pick_buttons = pick_buttons.child(
                    Button::new("import-pick-folder")
                        .outline()
                        .small()
                        .icon(IconName::Folder)
                        .label(tr(lang, "Choose Folder…", "选择目录…"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.pick_import_path(true, false, window, cx);
                        })),
                );
            }
            ImportInputMode::FileOrDirectory => {
                pick_buttons = pick_buttons
                    .child(
                        Button::new("import-pick-file")
                            .outline()
                            .small()
                            .icon(IconName::FolderOpen)
                            .label(tr(lang, "Choose File…", "选择文件…"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_import_path(false, false, window, cx);
                            })),
                    )
                    .child(
                        Button::new("import-pick-folder")
                            .outline()
                            .small()
                            .icon(IconName::Folder)
                            .label(tr(lang, "Choose Folder…", "选择目录…"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_import_path(true, false, window, cx);
                            })),
                    );
            }
        }

        let mut config_card = inset_group_card(palette)
            .id("import-source-settings")
            .p(px(SPACE_3))
            .gap(px(SPACE_3))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .size(px(28.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(palette.radius_control())
                            .bg(palette.bg_2)
                            .text_color(palette.text_secondary)
                            .child(Icon::new(LucideIcon::FolderOpen).size(px(15.0))),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(palette.font_item())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(match lang {
                                        ResolvedLanguage::En => spec.name_en,
                                        ResolvedLanguage::ZhCn => spec.name_zh,
                                    }),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_muted)
                                    .child(match lang {
                                        ResolvedLanguage::En => spec.format_hint_en,
                                        ResolvedLanguage::ZhCn => spec.format_hint_zh,
                                    }),
                            ),
                    ),
            )
            .child(import_form_row(
                tr(lang, "Import path", "导入路径"),
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(import_path_value(
                        "import-selected-path",
                        selected_label,
                        modal.selected_path.is_some(),
                        palette,
                    ))
                    .child(pick_buttons),
                palette,
            ));

        if spec.supports_secondary_passwords_file {
            let sec_label = modal
                .secondary_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| {
                    tr(
                        lang,
                        "Optional · auto-detected in the same folder",
                        "可选，同目录下会自动识别",
                    )
                    .to_string()
                });
            config_card = config_card.child(import_form_row(
                tr(lang, "Passwords file", "密码文件"),
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(import_path_value(
                        "import-secondary-path",
                        sec_label,
                        modal.secondary_path.is_some(),
                        palette,
                    ))
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap(px(SPACE_1))
                            .when(modal.secondary_path.is_some(), |row| {
                                row.child(
                                    Button::new("import-clear-secondary")
                                        .ghost()
                                        .xsmall()
                                        .label(tr(lang, "Clear", "清除"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(ActiveModal::HostImport(m)) =
                                                this.active_modal.as_mut()
                                            {
                                                m.invalidate_parse();
                                                m.secondary_path = None;
                                            }
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                Button::new("import-pick-secondary")
                                    .outline()
                                    .xsmall()
                                    .label(tr(lang, "Passwords File…", "选择密码文件…"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_import_path(false, true, window, cx);
                                    })),
                            ),
                    ),
                palette,
            ));
        }

        if spec.supports_master_password {
            config_card = config_card.child(import_form_row(
                tr(lang, "Decrypt password", "解密密码"),
                v_flex()
                    .w_full()
                    .gap(px(SPACE_1))
                    .child(
                        div()
                            .id("import-master-password")
                            .w_full()
                            .child(form_input(&modal.master_password_input, palette).mask_toggle())
                            .test_support(),
                    )
                    .child(
                        div()
                            .text_size(palette.font_micro())
                            .text_color(palette.text_muted)
                            .child(if modal.source == ImportSourceKind::NyaTerm {
                                tr(
                                    lang,
                                    "Required for encrypted backups. Saved credentials are not migrated.",
                                    "加密备份需填写备份密码，已保存凭据不迁移。",
                                )
                            } else if modal.source == ImportSourceKind::Motty {
                                tr(
                                    lang,
                                    "Use the export password for encrypted files. Review recovered login passwords in the next step.",
                                    "加密文件填写导出密码，下一步可选择是否保存恢复的登录密码。",
                                )
                            } else {
                                tr(
                                    lang,
                                    "Optional for unencrypted exports. You can also unlock passwords in the next step.",
                                    "明文导出可留空，也可在下一步解锁已保存的密码。",
                                )
                            }),
                    ),
                palette,
            ));
        }

        if spec.supports_encoding_override {
            let enc = modal.encoding;
            config_card = config_card.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .pt(px(SPACE_2))
                    .border_t_1()
                    .border_color(palette.border_hairline)
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_secondary)
                            .child(tr(lang, "Text Encoding", "文件字符编码")),
                    )
                    .child(
                        segmented_shell(palette).children(
                            [
                                (
                                    "import-enc-auto",
                                    tr(lang, "Auto", "自动"),
                                    ImportTextEncoding::Auto,
                                ),
                                ("import-enc-utf8", "UTF-8", ImportTextEncoding::Utf8),
                                ("import-enc-gb18030", "GB18030", ImportTextEncoding::Gb18030),
                            ]
                            .into_iter()
                            .map(|(id, label, value)| {
                                let active = enc == value;
                                Button::new(id)
                                    .xsmall()
                                    .ghost()
                                    .bg(if active {
                                        palette.card
                                    } else {
                                        transparent_black()
                                    })
                                    .text_color(if active {
                                        palette.text_primary
                                    } else {
                                        palette.text_muted
                                    })
                                    .label(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(ActiveModal::HostImport(m)) =
                                            this.active_modal.as_mut()
                                        {
                                            m.invalidate_parse();
                                            m.encoding = value;
                                        }
                                        cx.notify();
                                    }))
                            }),
                        ),
                    ),
            );
        }

        v_flex()
            .w_full()
            .gap(px(SPACE_3))
            .child(tiles)
            .child(config_card.test_support())
            .when_some(modal.error.clone(), |body, err| {
                body.child(
                    div()
                        .id("import-wizard-error")
                        .w_full()
                        .px(px(SPACE_3))
                        .py(px(SPACE_2))
                        .rounded(palette.radius_control())
                        .bg(palette.danger_bg)
                        .border_1()
                        .border_color(palette.danger_fg.opacity(0.3))
                        .text_size(palette.font_caption())
                        .text_color(palette.danger_fg)
                        .child(err)
                        .test_support(),
                )
            })
            .into_any_element()
    }

    fn render_import_preview_body(
        &self,
        modal: &HostImportModal,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> (AnyElement, AnyElement, usize) {
        let Some(report) = modal.report.as_ref() else {
            return (div().into_any_element(), div().into_any_element(), 0);
        };

        let actions = &modal.plan.actions;
        let new_count = modal.plan.added;
        let actionable_count = new_count + modal.plan.overwritten;
        let dup_count = modal.plan.duplicates;
        let password_count = modal.plan.passwords;

        let summary_strip = h_flex()
            .id("import-preview-summary")
            .w_full()
            .flex_wrap()
            .gap(px(SPACE_2))
            .child(status_chip(
                match lang {
                    ResolvedLanguage::En => format!("{} parsed", report.hosts.len()),
                    ResolvedLanguage::ZhCn => format!("已解析 {} 台", report.hosts.len()),
                },
                StatusChip::Neutral,
                palette,
            ))
            .child(status_chip(
                match lang {
                    ResolvedLanguage::En => format!("{new_count} new"),
                    ResolvedLanguage::ZhCn => format!("新增 {new_count}"),
                },
                StatusChip::Ok,
                palette,
            ))
            .when(dup_count > 0, |row| {
                row.child(status_chip(
                    match lang {
                        ResolvedLanguage::En => format!("{dup_count} duplicate"),
                        ResolvedLanguage::ZhCn => format!("重复 {dup_count}"),
                    },
                    StatusChip::Warn,
                    palette,
                ))
            })
            .when(!report.groups.is_empty(), |row| {
                row.child(status_chip(
                    match lang {
                        ResolvedLanguage::En => format!("{} groups", report.groups.len()),
                        ResolvedLanguage::ZhCn => format!("{} 个分组", report.groups.len()),
                    },
                    StatusChip::Neutral,
                    palette,
                ))
            })
            .when(password_count > 0, |row| {
                row.child(status_chip(
                    match lang {
                        ResolvedLanguage::En => {
                            format!("{} passwords", password_count)
                        }
                        ResolvedLanguage::ZhCn => {
                            format!("可导入密码 {}", password_count)
                        }
                    },
                    StatusChip::Accent,
                    palette,
                ))
            })
            .when(
                report.skipped_count > 0 || !report.warnings.is_empty(),
                |row| {
                    let warn_total = report.skipped_count.max(report.warnings.len());
                    row.child(status_chip(
                        match lang {
                            ResolvedLanguage::En => format!("{warn_total} warnings/skipped"),
                            ResolvedLanguage::ZhCn => format!("警告/跳过 {warn_total}"),
                        },
                        StatusChip::Warn,
                        palette,
                    ))
                },
            )
            .test_support();

        let unlock_banner = report.requires_master_password.then(|| {
            inset_group_card(palette)
                .id("import-unlock-banner")
                .p(px(SPACE_3))
                .gap(px(SPACE_2))
                .border_color(palette.warning_fg.opacity(0.4))
                .bg(palette.warning_bg)
                .child(
                    div()
                        .text_size(palette.font_caption())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.warning_fg)
                        .child(tr(
                            lang,
                            "Encrypted credentials detected — enter master/export password to decrypt passwords",
                            "检测到加密凭据 — 输入主密码/导出密码即可解密保存的密码",
                        )),
                )
                .when_some(report.master_password_error.clone(), |card, err| {
                    card.child(
                        div()
                            .id("import-master-password-error")
                            .text_size(palette.font_micro())
                            .text_color(palette.danger_fg)
                            .child(err)
                            .test_support(),
                    )
                })
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(SPACE_2))
                        .items_center()
                        .child(
                            div()
                                .id("import-preview-master-password")
                                .flex_1()
                                .min_w_0()
                                .child(
                                    form_input(&modal.master_password_input, palette).mask_toggle(),
                                )
                                .test_support(),
                        )
                        .child(
                            Button::new("import-unlock-reparse")
                                .primary()
                                .small()
                                .disabled(modal.parsing)
                                .label(if modal.parsing {
                                    tr(lang, "Unlocking…", "解密中…")
                                } else {
                                    tr(lang, "Unlock & Re-parse", "解密并重新解析")
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.run_host_import_parse(window, cx);
                                })),
                        ),
                )
                .test_support()
        });

        let encoding_banner = report.ambiguous_encoding.then(|| {
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(SPACE_2))
                .px(px(SPACE_3))
                .py(px(SPACE_2))
                .rounded(palette.radius_control())
                .bg(palette.warning_bg)
                .child(
                    div()
                        .text_size(palette.font_caption())
                        .text_color(palette.warning_fg)
                        .child(tr(
                            lang,
                            "Chinese names garbled? Switch encoding and re-parse:",
                            "如果中文目录/名称乱码，可切换编码重新解析：",
                        )),
                )
                .child(
                    h_flex()
                        .gap(px(SPACE_1))
                        .child(
                            Button::new("import-reparse-utf8")
                                .outline()
                                .xsmall()
                                .label("UTF-8")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(ActiveModal::HostImport(m)) =
                                        this.active_modal.as_mut()
                                    {
                                        m.encoding = ImportTextEncoding::Utf8;
                                    }
                                    this.run_host_import_parse(window, cx);
                                })),
                        )
                        .child(
                            Button::new("import-reparse-gb18030")
                                .outline()
                                .xsmall()
                                .label("GB18030")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(ActiveModal::HostImport(m)) =
                                        this.active_modal.as_mut()
                                    {
                                        m.encoding = ImportTextEncoding::Gb18030;
                                    }
                                    this.run_host_import_parse(window, cx);
                                })),
                        ),
                )
        });

        let policy = modal.duplicate_policy;
        let policy_card = inset_group_card(palette)
            .id("import-options")
            .p(px(SPACE_3))
            .gap(px(SPACE_2))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_secondary)
                            .child(tr(lang, "Duplicate handling", "重复主机处理策略")),
                    )
                    .child(
                        segmented_shell(palette).children(
                            [
                                (
                                    "import-policy-skip",
                                    tr(lang, "Skip", "跳过重复"),
                                    DuplicatePolicy::Skip,
                                ),
                                (
                                    "import-policy-rename",
                                    tr(lang, "Rename", "重命名保留"),
                                    DuplicatePolicy::Rename,
                                ),
                                (
                                    "import-policy-overwrite",
                                    tr(lang, "Overwrite", "覆盖已有"),
                                    DuplicatePolicy::Overwrite,
                                ),
                            ]
                            .into_iter()
                            .map(|(id, label, value)| {
                                let active = policy == value;
                                Button::new(id)
                                    .xsmall()
                                    .ghost()
                                    .bg(if active {
                                        palette.card
                                    } else {
                                        transparent_black()
                                    })
                                    .text_color(if active {
                                        palette.text_primary
                                    } else {
                                        palette.text_muted
                                    })
                                    .label(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(ActiveModal::HostImport(m)) =
                                            this.active_modal.as_mut()
                                        {
                                            m.duplicate_policy = value;
                                            m.refresh_plan(&this.vault, &HashMap::new());
                                        }
                                        cx.notify();
                                    }))
                            }),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .pt(px(SPACE_2))
                    .border_t_1()
                    .border_color(palette.border_hairline)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(div().text_size(palette.font_item()).text_color(palette.text_primary)
                                .child(tr(lang, "Create an import group", "归入新建分组")))
                            .child(div().text_size(palette.font_micro()).text_color(palette.text_muted).child(match lang {
                                ResolvedLanguage::En => {
                                    format!("Imported · {}", modal.source.spec().name_en)
                                }
                                ResolvedLanguage::ZhCn => {
                                    format!("导入 · {}", modal.source.spec().name_zh)
                                }
                            })),
                    )
                    .child(
                        small_switch("import-toggle-wrap-group")
                            .checked(modal.wrap_in_root_group)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(ActiveModal::HostImport(m)) = this.active_modal.as_mut()
                                {
                                    m.wrap_in_root_group = *checked;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .when(report.password_candidates > 0, |card| {
                card.child(h_flex()
                    .w_full().items_center().justify_between().gap(px(SPACE_2))
                    .pt(px(SPACE_2)).border_t_1().border_color(palette.border_hairline)
                    .child(v_flex().flex_1().min_w_0().gap(px(2.0))
                        .child(div().text_size(palette.font_item()).text_color(palette.text_primary)
                            .child(tr(lang, "Save login passwords", "保存登录密码")))
                        .child(div().text_size(palette.font_micro()).text_color(palette.text_muted)
                            .child(match lang {
                                ResolvedLanguage::En => format!("{password_count} password(s) available to save in the encrypted Vault"),
                                ResolvedLanguage::ZhCn => format!("可保存 {password_count} 条密码至加密保险库"),
                            })))
                    .child(small_switch("import-toggle-save-passwords")
                        .checked(modal.save_passwords)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            if let Some(ActiveModal::HostImport(m)) = this.active_modal.as_mut() {
                                m.save_passwords = *checked;
                            }
                            cx.notify();
                        }))))
            });

        let conflict = modal.plan.conflict.as_ref().map(|(row, candidates)| {
            let row = *row;
            let host = &report.hosts[row];
            let mut card = inset_group_card(palette)
                .id("import-overwrite-conflict")
                .p(px(SPACE_3))
                .gap(px(SPACE_2))
                .child(
                    div()
                        .text_size(palette.font_caption())
                        .text_color(palette.warning_fg)
                        .child(format!(
                            "{} · {} · {}",
                            tr(lang, "Choose a host to overwrite", "请选择要覆盖的主机"),
                            host.name,
                            host.connection_address()
                        )),
                );
            for (index, candidate) in candidates.iter().enumerate() {
                let target = candidate.target;
                let identity = match target {
                    ImportTarget::Existing(id) => id.to_string()[..8].to_owned(),
                    ImportTarget::New(index) => {
                        format!("{} {}", tr(lang, "Import row", "导入行"), index + 1)
                    }
                };
                card = card.child(
                    Button::new(SharedString::from(format!(
                        "import-overwrite-target-{index}"
                    )))
                    .outline()
                    .small()
                    .label(format!("{} · {identity}", candidate.label))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(ActiveModal::HostImport(m)) = this.active_modal.as_mut() {
                            let mut choices = m.plan.choices.clone();
                            choices.insert(row, target);
                            m.refresh_plan(&this.vault, &choices);
                            cx.notify();
                        }
                    })),
                );
            }
            card.test_support()
        });

        // Host preview table
        let mut preview_list = inset_group_card(palette)
            .id("import-preview-list")
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px(px(SPACE_3))
                    .py(px(SPACE_2))
                    .bg(palette.bg_2)
                    .border_b_1()
                    .border_color(palette.border_hairline)
                    .text_size(palette.font_micro())
                    .text_color(palette.text_muted)
                    .child(tr(lang, "Host / Address", "主机 / 地址"))
                    .child(tr(lang, "Import result / Group", "导入结果 / 分组")),
            );
        for (idx, (host, status)) in report
            .hosts
            .iter()
            .zip(actions)
            .take(MAX_PREVIEW_ROWS)
            .enumerate()
        {
            let group_label = host
                .group_id
                .and_then(|gid| report.group_paths.get(&gid))
                .map(|segs| segs.join(" / "));
            let will_save_pwd =
                status.writes_host() && modal.save_passwords && host_has_password(&host.protocol);
            let (status_label, status_tone) = match status {
                ImportAction::Add => (tr(lang, "New", "新增").to_owned(), StatusChip::Ok),
                ImportAction::Skip => (tr(lang, "Skip", "跳过").to_owned(), StatusChip::Neutral),
                ImportAction::Superseded => (
                    tr(lang, "Replaced by later row", "由后续记录替代").to_owned(),
                    StatusChip::Neutral,
                ),
                ImportAction::Conflict => (
                    tr(lang, "Select target", "待选择").to_owned(),
                    StatusChip::Warn,
                ),
                ImportAction::Rename(_) => (
                    tr(lang, "Rename", "重命名保留").to_owned(),
                    StatusChip::Warn,
                ),
                ImportAction::Overwrite(_) => (
                    tr(lang, "Overwrite", "覆盖已有").to_owned(),
                    StatusChip::Warn,
                ),
            };
            let status_detail = match status {
                ImportAction::Overwrite(candidate) => candidate.label.clone(),
                ImportAction::Rename(name) => name.clone(),
                _ => host.connection_address(),
            };
            preview_list = preview_list.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .px(px(SPACE_3))
                    .py(px(10.0))
                    .when(idx > 0, |row| {
                        row.border_t_1().border_color(palette.border_hairline)
                    })
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(protocol_badge(host.protocol.protocol_label(), palette))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "import-host-name-{idx}"
                                            )))
                                            .min_w_0()
                                            .truncate()
                                            .text_size(palette.font_item())
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(host.name.clone())
                                            .test_support(),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(ui_mono_font())
                                            .text_size(palette.font_micro())
                                            .text_color(palette.text_muted)
                                            .child(host.connection_address()),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_shrink_0()
                            .w(px(218.0))
                            .min_w_0()
                            .items_end()
                            .gap(px(SPACE_1))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(SPACE_1))
                                    .when(will_save_pwd, |row| {
                                        row.child(
                                            Icon::new(LucideIcon::KeyRound)
                                                .size(px(12.0))
                                                .text_color(palette.accent),
                                        )
                                    })
                                    .child(
                                        status_chip(status_label, status_tone, palette)
                                            .id(SharedString::from(format!(
                                                "import-row-result-{idx}"
                                            )))
                                            .max_w(px(218.0))
                                            .truncate()
                                            .tooltip(move |window, cx| {
                                                gpui_kit::component::tooltip::Tooltip::new(
                                                    status_detail.clone(),
                                                )
                                                .build(window, cx)
                                            }),
                                    ),
                            )
                            .when_some(group_label, |column, group| {
                                column.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .truncate()
                                        .text_right()
                                        .text_size(palette.font_micro())
                                        .text_color(palette.text_muted)
                                        .child(group),
                                )
                            }),
                    ),
            );
        }
        if report.hosts.len() > MAX_PREVIEW_ROWS {
            let remaining = report.hosts.len() - MAX_PREVIEW_ROWS;
            preview_list = preview_list.child(
                div()
                    .px(px(SPACE_3))
                    .py(px(SPACE_2))
                    .border_t_1()
                    .border_color(palette.border_hairline)
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(match lang {
                        ResolvedLanguage::En => format!("+{remaining} more hosts not shown"),
                        ResolvedLanguage::ZhCn => format!("其余 {remaining} 台主机未展开显示"),
                    }),
            );
        }

        let notes_and_warnings =
            (!report.notes.is_empty() || !report.warnings.is_empty()).then(|| {
                let mut box_el = v_flex()
                    .w_full()
                    .p(px(SPACE_3))
                    .gap(px(SPACE_1))
                    .rounded(palette.radius_control())
                    .bg(palette.bg_2)
                    .border_1()
                    .border_color(palette.border_hairline);
                for note in &report.notes {
                    box_el = box_el.child(
                        div()
                            .text_size(palette.font_micro())
                            .text_color(palette.text_secondary)
                            .child(format!("• {note}")),
                    );
                }
                for warn in report.warnings.iter().take(6) {
                    box_el = box_el.child(
                        div()
                            .text_size(palette.font_micro())
                            .text_color(palette.warning_fg)
                            .child(format!("! {}: {}", warn.source_item, warn.reason)),
                    );
                }
                if report.warnings.len() > 6 {
                    let extra = report.warnings.len() - 6;
                    box_el = box_el.child(
                        div()
                            .text_size(palette.font_micro())
                            .text_color(palette.text_muted)
                            .child(match lang {
                                ResolvedLanguage::En => format!("+{extra} more warnings"),
                                ResolvedLanguage::ZhCn => format!("另有 {extra} 条警告"),
                            }),
                    );
                }
                box_el
            });

        let body = v_flex()
            .w_full()
            .gap(px(SPACE_3))
            .child(summary_strip)
            .children(unlock_banner)
            .children(encoding_banner)
            .children(conflict)
            .when_some(modal.error.clone(), |el, err| {
                el.child(
                    div()
                        .id("import-commit-error")
                        .px(px(SPACE_3))
                        .py(px(SPACE_2))
                        .rounded(palette.radius_control())
                        .bg(palette.danger_bg)
                        .text_size(palette.font_caption())
                        .text_color(palette.danger_fg)
                        .child(err)
                        .test_support(),
                )
            })
            .when(!report.hosts.is_empty(), |el| {
                el.child(preview_list.test_support())
            })
            .children(notes_and_warnings)
            .into_any_element();

        (
            body,
            policy_card.test_support().into_any_element(),
            actionable_count,
        )
    }
}

fn import_form_row(
    label: &'static str,
    control: impl IntoElement,
    palette: &UiSemanticPalette,
) -> Div {
    h_flex()
        .w_full()
        .min_w_0()
        .items_start()
        .gap(px(SPACE_3))
        .child(
            div()
                .w(px(88.0))
                .flex_shrink_0()
                .h(palette.style.control_h_sm())
                .flex()
                .items_center()
                .text_size(palette.font_item())
                .text_color(palette.text_secondary)
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(control))
}

fn import_path_value(
    id: &'static str,
    label: String,
    selected: bool,
    palette: &UiSemanticPalette,
) -> AnyElement {
    let tooltip = label.clone();
    h_flex()
        .id(id)
        .flex_1()
        .min_w_0()
        .h(palette.style.control_h_sm())
        .px(px(10.0))
        .gap(px(SPACE_2))
        .items_center()
        .rounded(palette.radius_control())
        .bg(palette.card)
        .border_1()
        .border_color(palette.border_subtle)
        .text_color(if selected {
            palette.text_primary
        } else {
            palette.text_muted
        })
        .child(
            Icon::new(LucideIcon::FolderOpen)
                .size(px(13.0))
                .flex_shrink_0(),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(palette.font_item())
                .child(label),
        )
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
        })
        .test_support()
        .into_any_element()
}

fn master_password_placeholder(source: ImportSourceKind, lang: ResolvedLanguage) -> &'static str {
    match source {
        ImportSourceKind::WindTerm => tr(
            lang,
            "WindTerm master password (optional if none set)",
            "WindTerm 主密码（如未设置可留空）",
        ),
        ImportSourceKind::MobaXterm => tr(
            lang,
            "MobaXterm master password for Stored Passwords",
            "MobaXterm 主密码（用于解密已保存凭据）",
        ),
        ImportSourceKind::Tabby => tr(lang, "Tabby Vault passphrase", "Tabby Vault 主密码"),
        ImportSourceKind::UniTerm => tr(
            lang,
            "UniTerm .utm export password",
            "UniTerm .utm 导出密码",
        ),
        ImportSourceKind::MRemoteNg => tr(
            lang,
            "mRemoteNG master password (leave blank for default key)",
            "mRemoteNG 主密码（未自定义主密码可留空）",
        ),
        ImportSourceKind::Motty => tr(
            lang,
            "MoTTY host catalog export password",
            "MoTTY 主机目录导出密码",
        ),
        ImportSourceKind::NyaTerm => tr(
            lang,
            "NyaTerm .nya backup password",
            "NyaTerm .nya 备份密码",
        ),
        _ => tr(lang, "Password (optional)", "密码（可选）"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext as _, Bounds, SharedString, TestAppContext, WindowBounds, WindowHandle,
        WindowOptions, point, px, size,
    };
    use parking_lot::RwLock;
    use pipit_core::{
        AuthMethod, ImportOptions, ImportSourceKind, SecretText, SessionRegistry, SettingsStore,
        import_from_path,
    };
    use pipit_vault::VaultService;

    use crate::shell::{ActiveModal, AppShell};

    fn open_test_shell(
        cx: &mut TestAppContext,
        dir: &std::path::Path,
    ) -> (
        Arc<VaultService>,
        Arc<tokio::runtime::Runtime>,
        WindowHandle<AppShell>,
    ) {
        cx.update(gpui_kit::init);
        let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let vault = Arc::new(VaultService::open(&dir.join("vault.db")).unwrap());
        vault.initialize("vault-pass").unwrap();
        let settings = Arc::new(SettingsStore::open(dir.join("settings.json")));
        let handle = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.0), px(0.0)),
                    size(px(1200.0), px(820.0)),
                ))),
                ..Default::default()
            };
            cx.open_window(options, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault.clone(),
                        settings,
                        Arc::new(RwLock::new(crate::ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        (vault, runtime, handle)
    }

    #[gpui_kit::test]
    fn host_import_rejects_stale_parse_and_retries_reviewed_overwrite(cx: &mut TestAppContext) {
        use pipit_core::{ConfigImporter, ImportTarget, TermiusImporter};
        let dir = tempfile::tempdir().unwrap();
        let (vault, _runtime, window_handle) = open_test_shell(cx, dir.path());
        for host in TermiusImporter.parse(b"A,one,22,ops\nB,two,22,ops").hosts {
            vault.save_host(host).unwrap();
        }
        let original = vault.list_hosts().unwrap();
        window_handle
            .update(cx, |shell, window, cx| {
                let lang = shell.lang();
                shell.open_host_import_modal(window, cx);
                let Some(ActiveModal::HostImport(first)) = shell.active_modal.as_mut() else {
                    unreachable!()
                };
                let stale = first.begin_parse();
                shell.dismiss_modal(window, cx);
                shell.open_host_import_modal(window, cx);
                let Some(ActiveModal::HostImport(modal)) = shell.active_modal.as_mut() else {
                    unreachable!()
                };
                let replaced = modal.begin_parse();
                modal.invalidate_parse();
                let active = modal.begin_parse();
                for old in [stale, replaced] {
                    modal.finish_parse(
                        old,
                        Ok(TermiusImporter.parse(b"old,old,22,ops")),
                        lang,
                        &vault,
                    );
                    assert!(modal.parsing && modal.report.is_none());
                }
                modal.finish_parse(
                    active,
                    Ok(TermiusImporter.parse(b"A,two,22,ops")),
                    lang,
                    &vault,
                );
                assert!(!modal.parsing);
                cx.notify();
            })
            .unwrap();
        cx.update_window(*window_handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("import-policy-overwrite", cx);
            window.render_frame(cx);
            assert!(window.find("import-overwrite-conflict").visible());
            window.click("import-wizard-commit", cx);
            assert_eq!(vault.list_hosts().unwrap(), original);
        })
        .unwrap();
        let selected = window_handle
            .update(cx, |shell, _, _| {
                let Some(ActiveModal::HostImport(modal)) = &shell.active_modal else {
                    unreachable!()
                };
                let (_, candidates) = modal.plan.conflict.as_ref().unwrap();
                candidates
                    .iter()
                    .position(|c| c.target == ImportTarget::Existing(original[0].meta.id))
                    .unwrap()
            })
            .unwrap();
        let db = rusqlite::Connection::open(dir.path().join("vault.db")).unwrap();
        db.execute_batch("CREATE TRIGGER fail_import BEFORE INSERT ON vault_records BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;").unwrap();
        cx.update_window(*window_handle, |_, window, cx| {
            window.click(
                SharedString::from(format!("import-overwrite-target-{selected}")),
                cx,
            );
            window.render_frame(cx);
            assert!(window.try_find("import-overwrite-conflict").is_none());
            window.click("import-wizard-commit", cx);
            window.render_frame(cx);
            assert!(window.find("import-commit-error").visible());
            assert!(window.find("import-preview-summary").visible());
            assert_eq!(vault.list_hosts().unwrap(), original);
            db.execute_batch("DROP TRIGGER fail_import").unwrap();
            window.click("import-wizard-commit", cx);
            window.render_frame(cx);
            assert!(window.try_find("import-preview-summary").is_none());
        })
        .unwrap();
        assert_eq!(
            vault
                .get_host(original[0].meta.id)
                .unwrap()
                .ssh_config()
                .hostname,
            "two"
        );
        assert_eq!(vault.get_host(original[1].meta.id).unwrap(), original[1]);
    }

    #[gpui_kit::test]
    fn host_import_preview_keeps_options_visible_when_host_list_overflows(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (vault, _runtime, window_handle) = open_test_shell(cx, dir.path());
        let bookmarks: Vec<_> = (0..40)
            .map(|index| {
                serde_json::json!({
                    "id": format!("host-{index}"),
                    "title": format!("Imported host {index}"),
                    "host": format!("192.0.2.{}", index + 1),
                    "port": 22,
                    "username": "ops",
                    "password": "test-password"
                })
            })
            .collect();
        let path = dir.path().join("electerm.json");
        std::fs::write(
            &path,
            &serde_json::to_vec(&serde_json::json!({
                "bookmarkGroups": [],
                "bookmarks": bookmarks
            }))
            .unwrap(),
        )
        .unwrap();
        let report = import_from_path(ImportSourceKind::Electerm, &path, &ImportOptions::default());
        assert_eq!(report.hosts.len(), 40);
        assert_eq!(report.password_candidates, 40);
        window_handle
            .update(cx, |shell, window, cx| {
                shell.open_host_import_modal(window, cx);
                shell.select_import_source(ImportSourceKind::Electerm, window, cx);
                let Some(ActiveModal::HostImport(modal)) = shell.active_modal.as_mut() else {
                    unreachable!()
                };
                modal.show_report(report, &vault);
                cx.notify();
            })
            .unwrap();

        for viewport in [size(px(1200.0), px(820.0)), size(px(760.0), px(600.0))] {
            cx.simulate_window_resize((*window_handle).into(), viewport);
            cx.update_window(*window_handle, |_, window, cx| {
                window.render_frame(cx);
                let footer = window.find("import-preview-footer").bounds();
                let options = window.find("import-options").bounds();
                let first_host = window.find("import-host-name-0").bounds();
                assert!(first_host.top() < footer.top());
                assert!(options.top() >= footer.top());
                assert!(options.bottom() <= footer.bottom());
                assert!(footer.bottom() < window.viewport_size().height);
                for id in [
                    "import-policy-overwrite",
                    "import-toggle-wrap-group",
                    "import-toggle-save-passwords",
                    "import-wizard-commit",
                ] {
                    let control = window.find(id);
                    assert!(control.visible(), "{id}");
                    assert!(control.bounds().top() >= footer.top(), "{id}");
                    assert!(control.bounds().bottom() <= footer.bottom(), "{id}");
                }
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn motty_encrypted_import_saves_passwords_and_honors_opt_out(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (vault, _runtime, window_handle) = open_test_shell(cx, dir.path());
        let path = dir.path().join("motty-hosts-encrypted.json");
        std::fs::write(
            &path,
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../pipit-core/tests/fixtures/motty-hosts-encrypted.json"
            )),
        )
        .unwrap();
        let password = SecretText::new("export-password");
        for save_passwords in [true, false] {
            window_handle
                .update(cx, |shell, window, cx| {
                    shell.open_host_import_modal(window, cx);
                    shell.select_import_source(ImportSourceKind::Motty, window, cx);
                    let Some(ActiveModal::HostImport(modal)) = shell.active_modal.as_mut() else {
                        unreachable!()
                    };
                    let report = import_from_path(
                        ImportSourceKind::Motty,
                        &path,
                        &ImportOptions {
                            master_password: Some(&password),
                            ..Default::default()
                        },
                    );
                    assert_eq!(report.password_candidates, 2);
                    modal.selected_path = Some(path.clone());
                    modal.show_report(report, &vault);
                    cx.notify();
                })
                .unwrap();
            cx.update_window(*window_handle, |_, window, cx| {
                window.render_frame(cx);
                if !save_passwords {
                    window.click("import-policy-overwrite", cx);
                    window.render_frame(cx);
                }
                assert!(window.find("import-toggle-save-passwords").visible());
                let options = window.find("import-options").bounds();
                let footer = window.find("import-preview-footer").bounds();
                assert!(options.top() >= window.find("import-preview-list").bounds().bottom());
                assert!(options.top() >= footer.top() && options.bottom() <= footer.bottom());
                assert!(window.find("import-host-name-0").bounds().size.width >= px(180.0));
                if !save_passwords {
                    window.click("import-toggle-save-passwords", cx);
                    window.render_frame(cx);
                }
                window.click("import-wizard-commit", cx);
                window.render_frame(cx);
                assert!(window.try_find("import-preview-summary").is_none());
            })
            .unwrap();
            let reopened = VaultService::open(&dir.path().join("vault.db")).unwrap();
            reopened.unlock_with_password("vault-pass").unwrap();
            let hosts = reopened.list_hosts().unwrap();
            assert_eq!(hosts.len(), 2);
            assert!(hosts.iter().all(|host| host.tags.is_empty()));
            for (name, expected) in [
                ("motty-own", "  own-test-password  "),
                ("motty-shared", "shared-test-password"),
            ] {
                let host = hosts.iter().find(|host| host.name == name).unwrap();
                if save_passwords {
                    let AuthMethod::Password { password } = &host.ssh_config().auth else {
                        panic!("expected saved MoTTY password");
                    };
                    assert_eq!(password.expose(), expected);
                } else {
                    assert!(matches!(host.ssh_config().auth, AuthMethod::Prompt));
                }
            }
        }
    }

    #[gpui_kit::test]
    fn host_import_wizard_lists_all_sources_unlocks_commits_and_clears_on_lock(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (vault, _runtime, window_handle) = open_test_shell(cx, dir.path());

        let electerm_path = dir.path().join("electerm.json");
        std::fs::write(
            &electerm_path,
            r#"{"bookmarkGroups":[{"id":"g1","title":"Prod","bookmarkIds":["b1"]}],"bookmarks":[{"id":"b1","title":"edge-01","host":"10.20.0.1","port":22,"username":"ops","password":"electerm-secret"}]}"#,
        )
        .unwrap();

        let electerm_opt_out = dir.path().join("electerm-optout.json");
        std::fs::write(
            &electerm_opt_out,
            r#"{"bookmarkGroups":[],"bookmarks":[{"id":"b2","title":"edge-02","host":"10.20.0.2","port":22,"username":"ops","password":"must-not-save"}]}"#,
        )
        .unwrap();

        cx.update_window(*window_handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("home-import-hosts").visible());
            window.click("home-new-host", cx);
            window.render_frame(cx);
            let editor_input_height = window
                .within("host-editor-address-field")
                .find("input-state")
                .bounds()
                .size
                .height;
            window.click("host-editor-close", cx);
            window.render_frame(cx);
            window.click("home-import-hosts", cx);
            window.render_frame(cx);

            for kind in ImportSourceKind::ALL {
                let id = format!("import-source-{}", kind.spec().id);
                assert!(
                    window.find(SharedString::from(id.clone())).visible(),
                    "missing source tile {id}"
                );
            }

            for source in ["import-source-motty", "import-source-nyaterm"] {
                window.click(source, cx);
                window.render_frame(cx);
                assert!(window.find("import-master-password").visible());
                let path = window.find("import-selected-path").bounds();
                let password = window.find("import-master-password").bounds();
                assert!(path.top() < password.top());
                assert_eq!(path.left(), password.left());
                assert_eq!(
                    window
                        .within("import-master-password")
                        .find("input-state")
                        .bounds()
                        .size
                        .height,
                    editor_input_height
                );
            }

            window.click("import-source-electerm", cx);
            window.render_frame(cx);
        })
        .unwrap();

        window_handle
            .update(cx, |shell, _, cx| {
                if let Some(ActiveModal::HostImport(modal)) = shell.active_modal.as_mut() {
                    modal.selected_path = Some(electerm_path.clone());
                    let report = import_from_path(
                        ImportSourceKind::Electerm,
                        &electerm_path,
                        &ImportOptions::default(),
                    );
                    modal.show_report(report, &vault);
                }
                cx.notify();
            })
            .unwrap();

        cx.update_window(*window_handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("import-preview-summary").visible());
            assert!(window.find("import-toggle-save-passwords").visible());
            window.click("import-wizard-commit", cx);
            window.render_frame(cx);
        })
        .unwrap();

        let hosts = vault.list_hosts().unwrap();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].name, "edge-01");
        let AuthMethod::Password { password } = &hosts[0].ssh_config().auth else {
            panic!("expected password saved to Vault");
        };
        assert_eq!(password.expose(), "electerm-secret");
        let groups = vault.list_groups().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "Prod");

        // Second import: explicitly toggle password saving OFF and verify secret is stripped.
        cx.update_window(*window_handle, |_, window, cx| {
            window.click("home-import-hosts", cx);
            window.render_frame(cx);
            window.click("import-source-electerm", cx);
            window.render_frame(cx);
        })
        .unwrap();

        window_handle
            .update(cx, |shell, _, cx| {
                if let Some(ActiveModal::HostImport(modal)) = shell.active_modal.as_mut() {
                    modal.selected_path = Some(electerm_opt_out.clone());
                    let report = import_from_path(
                        ImportSourceKind::Electerm,
                        &electerm_opt_out,
                        &ImportOptions::default(),
                    );
                    modal.show_report(report, &vault);
                }
                cx.notify();
            })
            .unwrap();

        cx.update_window(*window_handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("import-toggle-save-passwords", cx);
            window.render_frame(cx);
            window.click("import-wizard-commit", cx);
            window.render_frame(cx);
        })
        .unwrap();

        let hosts = vault.list_hosts().unwrap();
        assert_eq!(hosts.len(), 2);
        let edge2 = hosts.iter().find(|h| h.name == "edge-02").unwrap();
        assert!(matches!(edge2.ssh_config().auth, AuthMethod::Prompt));

        // Third check: encrypted WindTerm banner appears when locked, and locking Vault clears modal + secrets.
        let wt_path = dir.path().join("user.sessions");
        std::fs::write(
            dir.path().join("user.config"),
            r#"{"application.fingerprint":"fp-ui-test","application.masterPassword":true}"#,
        )
        .unwrap();
        std::fs::write(
            &wt_path,
            r#"[{"session.label":"wt-ui","session.protocol":"SSH","session.target":"10.20.0.3","session.port":22,"session.user":"root","session.autoLogin":"YWJjZGVmZ2hpamtsbW5vcA=="}]"#,
        )
        .unwrap();

        cx.update_window(*window_handle, |_, window, cx| {
            window.click("home-import-hosts", cx);
            window.render_frame(cx);
            window.click("import-source-windterm", cx);
            window.render_frame(cx);
        })
        .unwrap();

        window_handle
            .update(cx, |shell, window, cx| {
                if let Some(ActiveModal::HostImport(modal)) = shell.active_modal.as_mut() {
                    modal.selected_path = Some(wt_path.clone());
                    let report = import_from_path(
                        ImportSourceKind::WindTerm,
                        &wt_path,
                        &ImportOptions::default(),
                    );
                    assert!(report.requires_master_password);
                    modal.show_report(report, &vault);
                    modal.master_password_input.update(cx, |input, cx| {
                        input.set_value(SecretText::new("top-secret-master").expose(), window, cx);
                    });
                }
                cx.notify();
            })
            .unwrap();

        cx.update_window(*window_handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("import-unlock-banner").visible());
        })
        .unwrap();

        vault.lock();
        cx.update_window(*window_handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("home-import-hosts").is_none());
            assert!(window.try_find("import-unlock-banner").is_none());
        })
        .unwrap();

        window_handle
            .update(cx, |shell, _, _| {
                assert!(shell.active_modal.is_none());
            })
            .unwrap();
    }
}
