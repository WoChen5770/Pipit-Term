//! Unified GPUI third-party host migration & PortableBundle import/export wizard.

use std::collections::HashMap;
use std::path::PathBuf;
use uuid::Uuid;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    DuplicatePolicy, ImportAction, ImportInputMode, ImportOptions, ImportPlan, ImportReport,
    ImportSourceKind, ImportSourceSpec, ImportTarget, ImportTextEncoding, ResolvedLanguage,
    SecretText, VaultStatus, host_has_password, import_from_path,
};
use pipit_ui_controls::Button;
use pipit_vault::{VaultError, VaultImportRequest, VaultService};

use crate::actions::ui_mono_font;
use crate::design_tokens::{AMBER, IRIS, MINT, ROSE, SKY, SPACE_1, SPACE_2, SPACE_3, SPACE_4, SPACE_8};
use crate::i18n::tr;
use crate::ui_kit::{
    StatusChip, form_input, inset_group_card, modal_header_title, protocol_badge,
    reset_secret_input, segmented_option, segmented_shell, small_input, small_switch, status_chip,
};
use crate::ui_theme::UiSemanticPalette;

use super::{ActiveModal, AppShell};

const MODAL_IMPORT_WIDTH_PX: f32 = 820.0;
const MODAL_IMPORT_HEIGHT_PX: f32 = 600.0;
const SOURCE_SIDEBAR_WIDTH_PX: f32 = 248.0;
const SOURCE_SIDEBAR_NARROW_WIDTH_PX: f32 = 208.0;
const MAX_PREVIEW_ROWS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostImportStep {
    SelectSource,
    Preview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum PreviewFilter {
    #[default]
    All,
    New,
    Duplicate,
    Password,
    Excluded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChoiceTarget {
    Existing(Uuid),
    OrigRow(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectionBoxState {
    Unchecked,
    Mixed,
    Checked,
}

pub(crate) struct HostImportModal {
    pub(crate) step: HostImportStep,
    pub(crate) source: ImportSourceKind,
    pub(crate) source_search_input: Entity<InputState>,
    pub(crate) selected_path: Option<PathBuf>,
    pub(crate) secondary_path: Option<PathBuf>,
    pub(crate) encoding: ImportTextEncoding,
    pub(crate) master_password_input: Entity<InputState>,
    pub(crate) parsing: bool,
    request_id: Uuid,
    plan: ImportPlan,
    pub(crate) selected_rows: Vec<bool>,
    filtered_to_orig: Vec<usize>,
    orig_to_filtered: HashMap<usize, usize>,
    overwrite_choices: HashMap<usize, ChoiceTarget>,
    pub(crate) preview_search_input: Entity<InputState>,
    pub(crate) preview_filter: PreviewFilter,
    pub(crate) warnings_expanded: bool,
    pub(crate) error: Option<String>,
    pub(crate) report: Option<ImportReport>,
    pub(crate) duplicate_policy: DuplicatePolicy,
    pub(crate) wrap_in_root_group: bool,
    pub(crate) save_passwords: bool,
    _subscriptions: Vec<Subscription>,
}

impl HostImportModal {
    pub(crate) fn new(
        lang: ResolvedLanguage,
        window: &mut Window,
        cx: &mut Context<AppShell>,
    ) -> Self {
        let source_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Search clients or formats…",
                "搜索客户端或格式…",
            ))
        });
        let preview_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Search hosts, address, group…",
                "搜索主机名、地址或分组…",
            ))
        });
        let master_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(master_password_placeholder(ImportSourceKind::OpenSsh, lang))
                .masked(true)
        });

        let subscriptions = vec![
            cx.subscribe(&source_search_input, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&preview_search_input, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &master_password_input,
                window,
                |this, _, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        let ready = matches!(
                            &this.active_modal,
                            Some(ActiveModal::HostImport(modal))
                                if modal.selected_path.is_some() && !modal.parsing
                        );
                        if ready {
                            this.run_host_import_parse(window, cx);
                        }
                    }
                },
            ),
        ];

        Self {
            step: HostImportStep::SelectSource,
            source: ImportSourceKind::OpenSsh,
            source_search_input,
            selected_path: None,
            secondary_path: None,
            encoding: ImportTextEncoding::Auto,
            master_password_input,
            parsing: false,
            request_id: Uuid::new_v4(),
            plan: ImportPlan::default(),
            selected_rows: Vec::new(),
            filtered_to_orig: Vec::new(),
            orig_to_filtered: HashMap::new(),
            overwrite_choices: HashMap::new(),
            preview_search_input,
            preview_filter: PreviewFilter::All,
            warnings_expanded: false,
            error: None,
            report: None,
            duplicate_policy: DuplicatePolicy::Skip,
            wrap_in_root_group: false,
            save_passwords: true,
            _subscriptions: subscriptions,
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
        self.selected_rows.clear();
        self.filtered_to_orig.clear();
        self.orig_to_filtered.clear();
        self.overwrite_choices.clear();
        self.preview_filter = PreviewFilter::All;
        self.warnings_expanded = false;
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
        let host_count = report.hosts.len();
        self.selected_rows = vec![true; host_count];
        self.warnings_expanded =
            (!report.warnings.is_empty() || !report.notes.is_empty()) && host_count <= 6;
        self.report = Some(report);
        self.step = HostImportStep::Preview;
        self.refresh_plan(vault);
    }

    /// Build a temporary `ImportReport` containing only the user-checked hosts,
    /// along with index maps back to the original report.
    fn build_selected_report(&self) -> Option<(ImportReport, Vec<usize>, HashMap<usize, usize>)> {
        let report = self.report.as_ref()?;
        let mut filtered = ImportReport {
            source_name: report.source_name.clone(),
            groups: report.groups.clone(),
            group_paths: report.group_paths.clone(),
            hosts: Vec::new(),
            warnings: report.warnings.clone(),
            skipped_count: report.skipped_count,
            password_candidates: 0,
            requires_master_password: report.requires_master_password,
            master_password_error: report.master_password_error.clone(),
            ambiguous_encoding: report.ambiguous_encoding,
            key_reference_count: report.key_reference_count,
            notes: report.notes.clone(),
        };
        let mut filtered_to_orig = Vec::new();
        let mut orig_to_filtered = HashMap::new();
        for (orig_idx, host) in report.hosts.iter().enumerate() {
            if self.selected_rows.get(orig_idx).copied().unwrap_or(true) {
                let f_idx = filtered.hosts.len();
                filtered_to_orig.push(orig_idx);
                orig_to_filtered.insert(orig_idx, f_idx);
                filtered.hosts.push(host.clone());
            }
        }
        filtered.refresh_password_count();
        Some((filtered, filtered_to_orig, orig_to_filtered))
    }

    fn refresh_plan(&mut self, vault: &VaultService) {
        let Some((mut filtered_report, filtered_to_orig, orig_to_filtered)) =
            self.build_selected_report()
        else {
            return;
        };

        let mut plan_choices = HashMap::new();
        for (&orig_row, &choice) in &self.overwrite_choices {
            let Some(&filtered_row) = orig_to_filtered.get(&orig_row) else {
                continue;
            };
            let target = match choice {
                ChoiceTarget::Existing(id) => Some(ImportTarget::Existing(id)),
                ChoiceTarget::OrigRow(target_orig) => orig_to_filtered
                    .get(&target_orig)
                    .copied()
                    .map(ImportTarget::New),
            };
            if let Some(target) = target {
                plan_choices.insert(filtered_row, target);
            }
        }

        let result =
            vault.preview_host_import(&filtered_report, self.duplicate_policy, &plan_choices);
        filtered_report.zeroize_secrets();

        match result {
            Ok(plan) => {
                self.plan = plan;
                self.filtered_to_orig = filtered_to_orig;
                self.orig_to_filtered = orig_to_filtered;
                self.error = None;
            }
            Err(err) => {
                self.invalidate_parse();
                self.error = Some(err.to_string());
            }
        }
    }

    fn action_for_orig(&self, orig_idx: usize) -> Option<&ImportAction> {
        let &f_idx = self.orig_to_filtered.get(&orig_idx)?;
        self.plan.actions.get(f_idx)
    }

    fn is_row_selected(&self, orig_idx: usize) -> bool {
        self.selected_rows.get(orig_idx).copied().unwrap_or(true)
    }

    fn selected_count(&self) -> usize {
        self.selected_rows.iter().filter(|&&v| v).count()
    }

    fn excluded_count(&self) -> usize {
        self.selected_rows.iter().filter(|&&v| !v).count()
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

            let _ = view.update_in(cx, |this, window, cx| {
                let Some(ActiveModal::HostImport(modal)) = this.active_modal.as_mut() else {
                    return;
                };
                modal.preview_search_input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                });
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
            let Some((filtered_report, _, _)) = modal.build_selected_report() else {
                return;
            };
            if filtered_report.hosts.is_empty() {
                return;
            }
            let spec = modal.source.spec();
            let wrap_in_root_group = modal.wrap_in_root_group.then(|| match lang {
                ResolvedLanguage::En => format!("Imported · {}", spec.name_en),
                ResolvedLanguage::ZhCn => format!("导入 · {}", spec.name_zh),
            });
            let mut request = VaultImportRequest {
                report: filtered_report,
                duplicate_policy: modal.duplicate_policy,
                save_passwords: modal.save_passwords,
                wrap_in_root_group,
            };
            let result = self
                .vault
                .commit_reviewed_host_import(&request, Some(&modal.plan));
            request.report.zeroize_secrets();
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
                        modal.overwrite_choices.clear();
                        modal.refresh_plan(&self.vault);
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
                                "Cannot resolve the jump host for {name}. Ensure its jump host is selected or choose Rename."
                            ),
                            ResolvedLanguage::ZhCn => format!(
                                "无法匹配 {name} 的跳板机，请确认已勾选其跳板机或选择“重命名保留”。"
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

    pub(crate) fn export_portable_hosts_json(&mut self, cx: &mut Context<Self>) {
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

    #[inline(never)]
    pub(crate) fn render_host_import_modal(
        &self,
        modal: &HostImportModal,
        viewport: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let spec = modal.source.spec();

        let dialog_width =
            px(MODAL_IMPORT_WIDTH_PX).min(px((f32::from(viewport.width) - SPACE_8).max(320.0)));
        let dialog_height = px(MODAL_IMPORT_HEIGHT_PX)
            .min(px((f32::from(viewport.height) - SPACE_4 * 3.0).max(360.0)));
        let narrow = f32::from(dialog_width) < 680.0;

        let header = self.render_import_header(modal.step, narrow, &palette, lang, cx);
        let (body, footer) = match modal.step {
            HostImportStep::SelectSource => {
                let body = self.render_import_select_source_body(
                    modal, spec, narrow, &palette, lang, window, cx,
                );
                let footer = self.render_import_step1_footer(modal, &palette, lang, cx);
                (body, footer)
            }
            HostImportStep::Preview => {
                let (body, options, actionable_count) =
                    self.render_import_preview_body(modal, narrow, &palette, lang, window, cx);
                let footer = self.render_import_step2_footer(
                    modal,
                    options,
                    actionable_count,
                    &palette,
                    lang,
                    cx,
                );
                (body, footer)
            }
        };

        v_flex()
            .id("host-import-dialog")
            .test_support()
            .w(dialog_width)
            .h(dialog_height)
            .min_w_0()
            .overflow_hidden()
            .rounded(palette.radius_sheet())
            .bg(palette.canvas)
            .border_1()
            .border_color(palette.border_subtle)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(body)
            .child(footer)
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_header(
        &self,
        step: HostImportStep,
        narrow: bool,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let step1_done = step == HostImportStep::Preview;
        let step1_active = step == HostImportStep::SelectSource;
        let step2_active = step == HostImportStep::Preview;

        let stepper = (!narrow).then(|| {
            h_flex()
                .items_center()
                .gap(px(4.0))
                .child(self.render_import_step_pill(
                    "import-step-1",
                    "1",
                    tr(lang, "Select Source", "选择来源"),
                    step1_active,
                    step1_done,
                    palette,
                    cx,
                ))
                .child(
                    Icon::new(LucideIcon::ChevronRight)
                        .size(px(12.0))
                        .text_color(palette.text_faint),
                )
                .child(self.render_import_step_pill(
                    "import-step-2",
                    "2",
                    tr(lang, "Preview & Confirm", "预览与确认"),
                    step2_active,
                    false,
                    palette,
                    cx,
                ))
        });

        h_flex()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(px(SPACE_3))
            .px(px(SPACE_4))
            .py(px(SPACE_3))
            .border_b_1()
            .border_color(palette.border_hairline)
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_2 + 2.0))
                    .child(
                        h_flex()
                            .size(px(28.0))
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .rounded(palette.radius_control())
                            .bg(palette.accent_soft)
                            .child(
                                Icon::new(LucideIcon::Download)
                                    .size(px(14.0))
                                    .text_color(palette.accent_ink(palette.accent_soft)),
                            ),
                    )
                    .child(modal_header_title(
                        tr(lang, "Import Hosts", "导入主机配置"),
                        palette,
                    )),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .children(stepper)
                    .child(
                        Button::new("import-wizard-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .accessibility_label(tr(lang, "Close", "关闭"))
                            .tooltip(tr(lang, "Close", "关闭"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dismiss_modal(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_import_step_pill(
        &self,
        id: &'static str,
        number: &'static str,
        label: &'static str,
        active: bool,
        done: bool,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hover_bg = palette.hover;
        let badge = h_flex()
            .size(px(18.0))
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(if done {
                palette.success_bg
            } else if active {
                palette.accent
            } else {
                palette.bg_4
            })
            .child(if done {
                Icon::new(LucideIcon::Check)
                    .size(px(10.0))
                    .text_color(palette.success_fg)
                    .into_any_element()
            } else {
                div()
                    .text_size(palette.font_micro())
                    .font_weight(FontWeight::BOLD)
                    .text_color(if active {
                        palette.accent_fg
                    } else {
                        palette.text_muted
                    })
                    .child(number)
                    .into_any_element()
            });

        h_flex()
            .id(id)
            .items_center()
            .gap(px(6.0))
            .px(px(8.0))
            .py(px(4.0))
            .rounded(palette.radius_pill())
            .bg(if active {
                palette.accent_soft
            } else {
                transparent_black()
            })
            .when(done, |pill| {
                pill.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(ActiveModal::HostImport(m)) = this.active_modal.as_mut() {
                            m.invalidate_parse();
                        }
                        cx.notify();
                    }))
            })
            .child(badge)
            .child(
                div()
                    .text_size(palette.font_caption())
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active {
                        palette.accent_ink(palette.accent_soft)
                    } else if done {
                        palette.text_secondary
                    } else {
                        palette.text_muted
                    })
                    .whitespace_nowrap()
                    .child(label),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_step1_footer(
        &self,
        modal: &HostImportModal,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let can_parse = modal.selected_path.is_some() && !modal.parsing;
        h_flex()
            .flex_shrink_0()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(SPACE_2))
            .px(px(SPACE_4))
            .py(px(SPACE_3))
            .border_t_1()
            .border_color(palette.border_hairline)
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(
                        Icon::new(LucideIcon::ShieldCheck)
                            .size(px(13.0))
                            .flex_shrink_0()
                            .text_color(palette.success_fg),
                    )
                    .child(div().min_w_0().truncate().child(tr(
                        lang,
                        "Local read-only parsing · never contacts remote hosts",
                        "纯本地只读解析，不会主动联网或修改原文件",
                    ))),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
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
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_step2_footer(
        &self,
        modal: &HostImportModal,
        options: AnyElement,
        actionable_count: usize,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
                        if let Some(ActiveModal::HostImport(modal)) = this.active_modal.as_mut() {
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
            );

        v_flex()
            .id("import-preview-footer")
            .flex_shrink_0()
            .w_full()
            .px(px(SPACE_4))
            .py(px(10.0))
            .gap(px(SPACE_2))
            .border_t_1()
            .border_color(palette.border_hairline)
            .child(options)
            .child(actions)
            .test_support()
            .into_any_element()
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_import_select_source_body(
        &self,
        modal: &HostImportModal,
        spec: ImportSourceSpec,
        narrow: bool,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let left = self.render_import_source_sidebar(modal, narrow, palette, lang, window, cx);
        let right = self.render_import_source_detail(modal, spec, palette, lang, cx);
        h_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(left)
            .child(right)
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_source_sidebar(
        &self,
        modal: &HostImportModal,
        narrow: bool,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let query = modal
            .source_search_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let search_focused = modal
            .source_search_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);

        let matches_query = |kind: ImportSourceKind| -> bool {
            if query.is_empty() {
                return true;
            }
            let item = kind.spec();
            item.name_en.to_lowercase().contains(&query)
                || item.name_zh.to_lowercase().contains(&query)
                || item.id.to_lowercase().contains(&query)
                || item.format_hint_en.to_lowercase().contains(&query)
                || item.format_hint_zh.to_lowercase().contains(&query)
        };

        let popular: Vec<ImportSourceKind> = ImportSourceKind::ALL
            .into_iter()
            .filter(|k| k.spec().tier == 1 && matches_query(*k))
            .collect();
        let more: Vec<ImportSourceKind> = ImportSourceKind::ALL
            .into_iter()
            .filter(|k| {
                k.spec().tier == 2 && *k != ImportSourceKind::PipitPortable && matches_query(*k)
            })
            .collect();
        let native: Vec<ImportSourceKind> = [ImportSourceKind::PipitPortable]
            .into_iter()
            .filter(|k| matches_query(*k))
            .collect();

        let mut source_list = v_flex()
            .id("import-source-list-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .px(px(SPACE_2))
            .py(px(SPACE_2))
            .gap(px(2.0));

        let sections = [
            (tr(lang, "POPULAR CLIENTS", "常用客户端"), popular.as_slice()),
            (tr(lang, "MORE CLIENTS", "更多客户端"), more.as_slice()),
            (tr(lang, "PIPIT NATIVE", "Pipit 原生"), native.as_slice()),
        ];

        let mut first = true;
        for (title, items) in sections {
            if items.is_empty() {
                continue;
            }
            source_list = source_list.child(
                div()
                    .w_full()
                    .px(px(SPACE_2))
                    .pt(px(if first { 2.0 } else { 10.0 }))
                    .pb(px(4.0))
                    .text_size(palette.font_micro())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_faint)
                    .child(title),
            );
            first = false;
            for &kind in items {
                source_list =
                    source_list.child(self.render_import_source_row(kind, modal.source, palette, lang, cx));
            }
        }

        if first {
            source_list = source_list.child(
                v_flex()
                    .w_full()
                    .py(px(SPACE_4))
                    .px(px(SPACE_2))
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .text_center()
                            .child(tr(lang, "No matching clients", "未找到匹配的客户端")),
                    )
                    .child(
                        Button::new("import-source-search-reset")
                            .ghost()
                            .xsmall()
                            .label(tr(lang, "Clear search", "清空搜索"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(ActiveModal::HostImport(m)) =
                                    this.active_modal.as_mut()
                                {
                                    m.source_search_input.update(cx, |input, cx| {
                                        input.set_value("", window, cx);
                                    });
                                }
                                cx.notify();
                            })),
                    ),
            );
        }

        let sidebar_width = if narrow {
            px(SOURCE_SIDEBAR_NARROW_WIDTH_PX)
        } else {
            px(SOURCE_SIDEBAR_WIDTH_PX)
        };

        v_flex()
            .w(sidebar_width)
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .bg(palette.sidebar)
            .border_r_1()
            .border_color(palette.border_hairline)
            .child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .p(px(SPACE_2 + 2.0))
                    .border_b_1()
                    .border_color(palette.border_hairline)
                    .child(search_field_box(
                        "import-source-search",
                        &modal.source_search_input,
                        search_focused,
                        palette,
                    )),
            )
            .child(source_list.test_support())
            .child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .p(px(SPACE_2))
                    .border_t_1()
                    .border_color(palette.border_hairline)
                    .child(
                        Button::new("import-wizard-export-portable")
                            .ghost()
                            .xsmall()
                            .w_full()
                            .icon(Icon::new(LucideIcon::Upload).size(px(13.0)))
                            .label(tr(lang, "Export Portable JSON…", "导出无凭证配置包…"))
                            .tooltip(tr(
                                lang,
                                "Export saved hosts and groups without passwords or private keys",
                                "导出已保存主机与分组（不含密码与私钥）",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_portable_hosts_json(cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_source_row(
        &self,
        kind: ImportSourceKind,
        current: ImportSourceKind,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let item = kind.spec();
        let active = kind == current;
        let name = match lang {
            ResolvedLanguage::En => item.name_en,
            ResolvedLanguage::ZhCn => item.name_zh,
        };
        let tile_id = SharedString::from(format!("import-source-{}", item.id));
        let hover_bg = palette.hover;

        let trailing = if item.supports_master_password {
            let tip = tr(
                lang,
                "Supports master/export password decryption",
                "支持主密码或导出密码解密",
            );
            Some(
                div()
                    .id(SharedString::from(format!("import-src-lock-{}", item.id)))
                    .flex_shrink_0()
                    .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                    .child(
                        Icon::new(LucideIcon::LockKeyhole)
                            .size(px(12.0))
                            .text_color(if active {
                                palette.accent_ink(palette.active_pill)
                            } else {
                                palette.text_muted
                            }),
                    )
                    .into_any_element(),
            )
        } else if item.supports_password_import {
            let tip = tr(
                lang,
                "Supports importing saved passwords",
                "支持导入已保存密码",
            );
            Some(
                div()
                    .id(SharedString::from(format!("import-src-key-{}", item.id)))
                    .flex_shrink_0()
                    .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                    .child(
                        Icon::new(LucideIcon::KeyRound)
                            .size(px(12.0))
                            .text_color(if active {
                                palette.success_fg
                            } else {
                                palette.text_muted
                            }),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        h_flex()
            .id(tile_id)
            .w_full()
            .h(px(34.0))
            .px(px(SPACE_2))
            .gap(px(SPACE_2))
            .items_center()
            .rounded(palette.radius_control())
            .bg(if active {
                palette.active_pill
            } else {
                transparent_black()
            })
            .border_1()
            .border_color(if active {
                palette.accent_line.opacity(0.45)
            } else {
                transparent_black()
            })
            .cursor_pointer()
            .hover(move |s| if active { s } else { s.bg(hover_bg) })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_import_source(kind, window, cx);
            }))
            .child(source_monogram_badge(kind, px(22.0), palette))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(palette.font_item())
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active {
                        palette.text_primary
                    } else {
                        palette.text_secondary
                    })
                    .child(name),
            )
            .children(trailing)
            .test_support()
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_source_detail(
        &self,
        modal: &HostImportModal,
        spec: ImportSourceSpec,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hero = render_import_source_hero(modal.source, spec, palette, lang);
        let config_card = self.render_import_source_config_card(modal, spec, palette, lang, cx);
        let error_banner = modal
            .error
            .clone()
            .map(|err| render_import_error_banner("import-wizard-error", err, palette));

        v_flex()
            .id("import-source-detail-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .p(px(SPACE_4))
            .gap(px(SPACE_4))
            .child(hero)
            .child(config_card)
            .children(error_banner)
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_source_config_card(
        &self,
        modal: &HostImportModal,
        spec: ImportSourceSpec,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let primary_row = self.render_import_primary_path_row(modal, spec, palette, lang, cx);
        let secondary_row = spec
            .supports_secondary_passwords_file
            .then(|| self.render_import_secondary_path_row(modal, palette, lang, cx));
        let password_row = spec
            .supports_master_password
            .then(|| render_import_master_password_row(modal, palette, lang));
        let encoding_row = spec
            .supports_encoding_override
            .then(|| self.render_import_encoding_row(modal.encoding, palette, lang, cx));

        inset_group_card(palette)
            .id("import-source-settings")
            .p(px(SPACE_4))
            .gap(px(SPACE_3))
            .child(primary_row)
            .children(secondary_row)
            .children(password_row)
            .children(encoding_row)
            .test_support()
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_primary_path_row(
        &self,
        modal: &HostImportModal,
        spec: ImportSourceSpec,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected_label = modal
            .selected_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| {
                match spec.input_mode {
                    ImportInputMode::File => tr(lang, "No file selected yet", "尚未选择文件"),
                    ImportInputMode::Directory => {
                        tr(lang, "No folder selected yet", "尚未选择目录")
                    }
                    ImportInputMode::FileOrDirectory => tr(
                        lang,
                        "No file or folder selected yet",
                        "尚未选择文件或目录",
                    ),
                }
                .to_string()
            });
        let selected_is_dir = modal.selected_path.as_ref().is_some_and(|p| p.is_dir())
            || (modal.selected_path.is_none() && spec.input_mode == ImportInputMode::Directory);
        let default_openssh_exists = modal.source == ImportSourceKind::OpenSsh
            && dirs::home_dir().is_some_and(|h| h.join(".ssh").join("config").is_file());

        let mut pick_buttons = h_flex().flex_wrap().items_center().gap(px(SPACE_2));
        if modal.source == ImportSourceKind::OpenSsh {
            pick_buttons = pick_buttons.child(
                Button::new("import-use-default-openssh")
                    .outline()
                    .small()
                    .icon(Icon::new(LucideIcon::FileText).size(px(13.0)))
                    .label(if default_openssh_exists {
                        tr(lang, "Use ~/.ssh/config", "一键使用 ~/.ssh/config")
                    } else {
                        tr(lang, "Use ~/.ssh/config", "使用 ~/.ssh/config")
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.use_default_openssh_path(cx);
                    })),
            );
        }
        if matches!(
            spec.input_mode,
            ImportInputMode::File | ImportInputMode::FileOrDirectory
        ) {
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
        if matches!(
            spec.input_mode,
            ImportInputMode::Directory | ImportInputMode::FileOrDirectory
        ) {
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
        if modal.selected_path.is_some() {
            pick_buttons = pick_buttons.child(
                Button::new("import-clear-primary")
                    .ghost()
                    .xsmall()
                    .label(tr(lang, "Clear", "清除"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(ActiveModal::HostImport(m)) = this.active_modal.as_mut() {
                            m.invalidate_parse();
                            m.selected_path = None;
                        }
                        cx.notify();
                    })),
            );
        }

        import_form_row(
            tr(lang, "Import path", "导入路径"),
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(SPACE_2))
                .child(import_path_value(
                    "import-selected-path",
                    selected_label,
                    modal.selected_path.is_some(),
                    selected_is_dir,
                    palette,
                ))
                .child(pick_buttons),
            palette,
        )
        .into_any_element()
    }

    #[inline(never)]
    fn render_import_secondary_path_row(
        &self,
        modal: &HostImportModal,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sec_label = modal
            .secondary_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| {
                tr(
                    lang,
                    "Optional · auto-detected in the same folder",
                    "可选，同目录下会自动识别 Stored Passwords.txt",
                )
                .to_string()
            });
        div()
            .w_full()
            .pt(px(SPACE_3))
            .border_t_1()
            .border_color(palette.border_hairline)
            .child(import_form_row(
                tr(lang, "Passwords file", "密码文件"),
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .child(import_path_value(
                        "import-secondary-path",
                        sec_label,
                        modal.secondary_path.is_some(),
                        false,
                        palette,
                    ))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(
                                Button::new("import-pick-secondary")
                                    .outline()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::KeyRound).size(px(12.0)))
                                    .label(tr(lang, "Choose Passwords File…", "选择密码文件…"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_import_path(false, true, window, cx);
                                    })),
                            )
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
                            }),
                    ),
                palette,
            ))
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_encoding_row(
        &self,
        enc: ImportTextEncoding,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .w_full()
            .pt(px(SPACE_3))
            .border_t_1()
            .border_color(palette.border_hairline)
            .child(import_form_row(
                tr(lang, "Text encoding", "文件字符编码"),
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
                        segmented_option(id, label, enc == value, palette)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(ActiveModal::HostImport(m)) =
                                    this.active_modal.as_mut()
                                {
                                    m.invalidate_parse();
                                    m.encoding = value;
                                }
                                cx.notify();
                            }))
                            .test_support()
                    }),
                ),
                palette,
            ))
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_preview_body(
        &self,
        modal: &HostImportModal,
        narrow: bool,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, AnyElement, usize) {
        let Some(report) = modal.report.as_ref() else {
            return (div().into_any_element(), div().into_any_element(), 0);
        };

        let actionable_count = modal.plan.added + modal.plan.overwritten;
        let has_notices = !report.notes.is_empty() || !report.warnings.is_empty();
        let preview_query = modal
            .preview_search_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let wrap_prefix = modal.wrap_in_root_group.then(|| match lang {
            ResolvedLanguage::En => format!("Imported · {}", modal.source.spec().name_en),
            ResolvedLanguage::ZhCn => format!("导入 · {}", modal.source.spec().name_zh),
        });

        let matching_indices = compute_matching_preview_indices(
            modal,
            report,
            wrap_prefix.as_deref(),
            &preview_query,
        );

        let top_toolbar =
            self.render_import_preview_toolbar(modal, report, narrow, palette, lang, window, cx);
        let unlock_banner = report
            .requires_master_password
            .then(|| self.render_import_unlock_banner(modal, report, palette, lang, cx));
        let encoding_banner = report
            .ambiguous_encoding
            .then(|| self.render_import_encoding_banner(palette, lang, cx));
        let warnings_panel = (has_notices && modal.warnings_expanded)
            .then(|| render_import_warnings_panel(report, palette, lang));
        let conflict = self.render_import_overwrite_conflict(modal, report, palette, lang, cx);
        let error_banner = modal
            .error
            .clone()
            .map(|err| render_import_error_banner("import-commit-error", err, palette));
        let preview_list = (!report.hosts.is_empty()).then(|| {
            self.render_import_preview_table(
                modal,
                report,
                &matching_indices,
                wrap_prefix.as_deref(),
                narrow,
                palette,
                lang,
                cx,
            )
        });
        let policy_card = self.render_import_options_bar(modal, report, palette, lang, cx);

        let body = v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .px(px(SPACE_4))
            .pt(px(SPACE_3))
            .pb(px(SPACE_3))
            .gap(px(SPACE_2 + 2.0))
            .child(top_toolbar)
            .children(unlock_banner)
            .children(encoding_banner)
            .children(warnings_panel)
            .children(conflict)
            .children(error_banner)
            .children(preview_list)
            .into_any_element();

        (body, policy_card, actionable_count)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_import_preview_toolbar(
        &self,
        modal: &HostImportModal,
        report: &ImportReport,
        narrow: bool,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let total_parsed = report.hosts.len();
        let new_count = modal.plan.added;
        let dup_count = modal.plan.duplicates;
        let excluded_count = modal.excluded_count();
        let warn_total = report.skipped_count.max(report.warnings.len());
        let has_notices = !report.notes.is_empty() || !report.warnings.is_empty();
        let search_focused = modal
            .preview_search_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);

        let mut summary_pills = h_flex()
            .id("import-preview-summary")
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(self.render_preview_filter_pill(
                "import-filter-all",
                match lang {
                    ResolvedLanguage::En => format!("All {total_parsed}"),
                    ResolvedLanguage::ZhCn => format!("全部 {total_parsed}"),
                },
                PreviewFilter::All,
                modal.preview_filter,
                None,
                palette,
                cx,
            ))
            .child(self.render_preview_filter_pill(
                "import-filter-new",
                match lang {
                    ResolvedLanguage::En => format!("New {new_count}"),
                    ResolvedLanguage::ZhCn => format!("新增 {new_count}"),
                },
                PreviewFilter::New,
                modal.preview_filter,
                Some(palette.success_dot),
                palette,
                cx,
            ));

        if dup_count > 0 {
            summary_pills = summary_pills.child(self.render_preview_filter_pill(
                "import-filter-duplicate",
                match lang {
                    ResolvedLanguage::En => format!("Duplicate {dup_count}"),
                    ResolvedLanguage::ZhCn => format!("重复 {dup_count}"),
                },
                PreviewFilter::Duplicate,
                modal.preview_filter,
                Some(palette.warning_dot),
                palette,
                cx,
            ));
        }
        if report.password_candidates > 0 {
            summary_pills = summary_pills.child(self.render_preview_filter_pill(
                "import-filter-password",
                match lang {
                    ResolvedLanguage::En => format!("Passwords {}", report.password_candidates),
                    ResolvedLanguage::ZhCn => format!("含密码 {}", report.password_candidates),
                },
                PreviewFilter::Password,
                modal.preview_filter,
                Some(palette.accent),
                palette,
                cx,
            ));
        }
        if excluded_count > 0 {
            summary_pills = summary_pills.child(self.render_preview_filter_pill(
                "import-filter-excluded",
                match lang {
                    ResolvedLanguage::En => format!("Excluded {excluded_count}"),
                    ResolvedLanguage::ZhCn => format!("已排除 {excluded_count}"),
                },
                PreviewFilter::Excluded,
                modal.preview_filter,
                Some(palette.text_muted),
                palette,
                cx,
            ));
        }
        if !report.groups.is_empty() {
            summary_pills = summary_pills.child(status_chip(
                match lang {
                    ResolvedLanguage::En => format!("{} groups", report.groups.len()),
                    ResolvedLanguage::ZhCn => format!("{} 个分组", report.groups.len()),
                },
                StatusChip::Neutral,
                palette,
            ));
        }
        if has_notices {
            summary_pills = summary_pills.child(self.render_warnings_toggle_pill(
                warn_total,
                report.notes.len(),
                modal.warnings_expanded,
                palette,
                lang,
                cx,
            ));
        }

        h_flex()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(SPACE_2))
            .child(summary_pills.test_support())
            .when(!report.hosts.is_empty(), |row| {
                row.child(
                    div()
                        .w(if narrow { px(180.0) } else { px(216.0) })
                        .flex_shrink_0()
                        .child(search_field_box(
                            "import-preview-search",
                            &modal.preview_search_input,
                            search_focused,
                            palette,
                        )),
                )
            })
            .into_any_element()
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_preview_filter_pill(
        &self,
        id: &'static str,
        label: String,
        filter_kind: PreviewFilter,
        active_filter: PreviewFilter,
        dot_color: Option<Hsla>,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = active_filter == filter_kind;
        let hover_bg = palette.hover;
        h_flex()
            .id(id)
            .role(Role::Button)
            .h(px(26.0))
            .px(px(9.0))
            .gap(px(5.0))
            .items_center()
            .rounded(palette.radius_pill())
            .bg(if active {
                palette.active_pill
            } else {
                palette.card
            })
            .border_1()
            .border_color(if active {
                palette.accent_line
            } else {
                palette.border_subtle
            })
            .text_size(palette.font_micro())
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if active {
                palette.text_primary
            } else {
                palette.text_secondary
            })
            .cursor_pointer()
            .hover(move |s| if active { s } else { s.bg(hover_bg) })
            .when_some(dot_color, |pill, color| {
                pill.child(div().size(px(6.0)).rounded_full().bg(color))
            })
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(ActiveModal::HostImport(m)) = this.active_modal.as_mut() {
                    m.preview_filter = if m.preview_filter == filter_kind {
                        PreviewFilter::All
                    } else {
                        filter_kind
                    };
                }
                cx.notify();
            }))
            .test_support()
            .into_any_element()
    }

    #[inline(never)]
    fn render_warnings_toggle_pill(
        &self,
        warn_total: usize,
        notes_len: usize,
        expanded: bool,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let notice_count = warn_total + notes_len;
        let has_warns = warn_total > 0;
        let label = match lang {
            ResolvedLanguage::En => {
                if has_warns {
                    format!("{warn_total} warnings")
                } else {
                    format!("{notice_count} notes")
                }
            }
            ResolvedLanguage::ZhCn => {
                if has_warns {
                    format!("警告 {warn_total}")
                } else {
                    format!("提示 {notice_count}")
                }
            }
        };
        h_flex()
            .id("import-toggle-warnings")
            .role(Role::Button)
            .h(px(26.0))
            .px(px(9.0))
            .gap(px(5.0))
            .items_center()
            .rounded(palette.radius_pill())
            .bg(if has_warns {
                palette.warning_bg
            } else {
                palette.info_bg
            })
            .border_1()
            .border_color(if has_warns {
                palette.warning_fg.opacity(0.35)
            } else {
                palette.info_fg.opacity(0.35)
            })
            .text_size(palette.font_micro())
            .font_weight(FontWeight::MEDIUM)
            .text_color(if has_warns {
                palette.warning_fg
            } else {
                palette.info_fg
            })
            .cursor_pointer()
            .child(
                Icon::new(if has_warns {
                    LucideIcon::TriangleAlert
                } else {
                    LucideIcon::Info
                })
                .size(px(11.0)),
            )
            .child(label)
            .child(
                Icon::new(if expanded {
                    LucideIcon::ChevronDown
                } else {
                    LucideIcon::ChevronRight
                })
                .size(px(11.0)),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(ActiveModal::HostImport(m)) = this.active_modal.as_mut() {
                    m.warnings_expanded = !m.warnings_expanded;
                }
                cx.notify();
            }))
            .test_support()
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_unlock_banner(
        &self,
        modal: &HostImportModal,
        report: &ImportReport,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        inset_group_card(palette)
            .id("import-unlock-banner")
            .flex_shrink_0()
            .p(px(SPACE_3))
            .gap(px(SPACE_2))
            .border_1()
            .border_color(palette.warning_fg.opacity(0.4))
            .bg(palette.warning_bg)
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        Icon::new(LucideIcon::LockKeyhole)
                            .size(px(13.0))
                            .text_color(palette.warning_fg),
                    )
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
                    ),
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
                            .child(form_input(&modal.master_password_input, palette).mask_toggle())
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
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_encoding_banner(
        &self,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .flex_shrink_0()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(SPACE_2))
            .px(px(SPACE_3))
            .py(px(SPACE_2))
            .rounded(palette.radius_control())
            .bg(palette.warning_bg)
            .border_1()
            .border_color(palette.warning_fg.opacity(0.35))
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
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_overwrite_conflict(
        &self,
        modal: &HostImportModal,
        report: &ImportReport,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (f_row, candidates) = modal.plan.conflict.as_ref()?;
        let orig_row = modal.filtered_to_orig.get(*f_row).copied()?;
        let host = &report.hosts[orig_row];
        let mut targets_row = h_flex().w_full().flex_wrap().gap(px(SPACE_2));
        for (index, candidate) in candidates.iter().enumerate() {
            let choice_target = match candidate.target {
                ImportTarget::Existing(id) => ChoiceTarget::Existing(id),
                ImportTarget::New(target_f_idx) => ChoiceTarget::OrigRow(
                    modal
                        .filtered_to_orig
                        .get(target_f_idx)
                        .copied()
                        .unwrap_or(target_f_idx),
                ),
            };
            let identity = match candidate.target {
                ImportTarget::Existing(id) => id.to_string()[..8].to_owned(),
                ImportTarget::New(target_f_idx) => {
                    let disp = modal
                        .filtered_to_orig
                        .get(target_f_idx)
                        .copied()
                        .unwrap_or(target_f_idx)
                        + 1;
                    format!("{} {disp}", tr(lang, "Import row", "导入行"))
                }
            };
            targets_row = targets_row.child(
                Button::new(SharedString::from(format!(
                    "import-overwrite-target-{index}"
                )))
                .outline()
                .xsmall()
                .label(format!("{} · {identity}", candidate.label))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(ActiveModal::HostImport(m)) = this.active_modal.as_mut() {
                        m.overwrite_choices.insert(orig_row, choice_target);
                        m.refresh_plan(&this.vault);
                        cx.notify();
                    }
                })),
            );
        }

        Some(
            v_flex()
                .id("import-overwrite-conflict")
                .flex_shrink_0()
                .w_full()
                .p(px(SPACE_3))
                .gap(px(SPACE_2))
                .rounded(palette.radius_control())
                .bg(palette.warning_bg)
                .border_1()
                .border_color(palette.warning_fg.opacity(0.45))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            Icon::new(LucideIcon::TriangleAlert)
                                .size(px(13.0))
                                .text_color(palette.warning_fg),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(palette.font_caption())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.warning_fg)
                                .child(format!(
                                    "{} · {} ({})",
                                    tr(lang, "Choose host to overwrite", "请选择要覆盖的目标主机"),
                                    host.name,
                                    host.connection_address()
                                )),
                        ),
                )
                .child(targets_row)
                .test_support()
                .into_any_element(),
        )
    }

    #[inline(never)]
    fn render_import_options_bar(
        &self,
        modal: &HostImportModal,
        report: &ImportReport,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let policy = modal.duplicate_policy;
        let password_count = modal.plan.passwords;
        let wrap_group_name = match lang {
            ResolvedLanguage::En => format!("Imported · {}", modal.source.spec().name_en),
            ResolvedLanguage::ZhCn => format!("导入 · {}", modal.source.spec().name_zh),
        };

        inset_group_card(palette)
            .id("import-options")
            .px(px(SPACE_3))
            .py(px(SPACE_2))
            .gap(px(SPACE_2))
            .border_1()
            .border_color(palette.border_hairline)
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
                            .child(tr(lang, "Duplicate handling", "重复主机处理")),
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
                                segmented_option(id, label, policy == value, palette)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(ActiveModal::HostImport(m)) =
                                            this.active_modal.as_mut()
                                        {
                                            m.duplicate_policy = value;
                                            m.overwrite_choices.clear();
                                            m.refresh_plan(&this.vault);
                                        }
                                        cx.notify();
                                    }))
                                    .test_support()
                            }),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_3))
                    .pt(px(SPACE_2))
                    .border_t_1()
                    .border_color(palette.border_hairline)
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(
                                small_switch("import-toggle-wrap-group")
                                    .checked(modal.wrap_in_root_group)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        if let Some(ActiveModal::HostImport(m)) =
                                            this.active_modal.as_mut()
                                        {
                                            m.wrap_in_root_group = *checked;
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_size(palette.font_caption())
                                    .text_color(palette.text_primary)
                                    .child(tr(lang, "Wrap in group", "归入新建分组")),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(palette.radius_badge())
                                    .bg(palette.bg_2)
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_muted)
                                    .child(wrap_group_name),
                            ),
                    )
                    .when(report.password_candidates > 0, |row| {
                        row.child(
                            h_flex()
                                .items_center()
                                .gap(px(SPACE_2))
                                .child(
                                    small_switch("import-toggle-save-passwords")
                                        .checked(modal.save_passwords)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            if let Some(ActiveModal::HostImport(m)) =
                                                this.active_modal.as_mut()
                                            {
                                                m.save_passwords = *checked;
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    div()
                                        .text_size(palette.font_caption())
                                        .text_color(palette.text_primary)
                                        .child(tr(lang, "Save passwords", "保存登录密码")),
                                )
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(palette.radius_badge())
                                        .bg(palette.accent_soft)
                                        .font_family(ui_mono_font())
                                        .text_size(palette.font_micro())
                                        .text_color(palette.accent_ink(palette.accent_soft))
                                        .child(format!("{password_count}")),
                                ),
                        )
                    }),
            )
            .test_support()
            .into_any_element()
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_import_preview_table(
        &self,
        modal: &HostImportModal,
        report: &ImportReport,
        matching_indices: &[usize],
        wrap_prefix: Option<&str>,
        narrow: bool,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let table_header = self.render_import_preview_table_header(
            modal,
            report.hosts.len(),
            matching_indices,
            palette,
            lang,
            cx,
        );

        let conflict_orig_row = modal
            .plan
            .conflict
            .as_ref()
            .and_then(|(f_row, _)| modal.filtered_to_orig.get(*f_row).copied());
        let right_col_w = if narrow { px(164.0) } else { px(206.0) };

        let mut rows_scroll = v_flex()
            .id("import-preview-rows-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .overflow_x_hidden();

        if matching_indices.is_empty() {
            rows_scroll = rows_scroll.child(
                v_flex()
                    .w_full()
                    .py(px(SPACE_8))
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(
                                lang,
                                "No hosts match the current filter",
                                "当前筛选条件下没有匹配的主机",
                            )),
                    )
                    .child(
                        Button::new("import-preview-reset-filter")
                            .outline()
                            .xsmall()
                            .label(tr(lang, "Reset Filter", "重置筛选"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(ActiveModal::HostImport(m)) =
                                    this.active_modal.as_mut()
                                {
                                    m.preview_filter = PreviewFilter::All;
                                    m.preview_search_input.update(cx, |input, cx| {
                                        input.set_value("", window, cx);
                                    });
                                }
                                cx.notify();
                            })),
                    ),
            );
        } else {
            for (display_pos, &orig_idx) in
                matching_indices.iter().take(MAX_PREVIEW_ROWS).enumerate()
            {
                rows_scroll = rows_scroll.child(self.render_import_preview_row(
                    modal,
                    report,
                    orig_idx,
                    display_pos,
                    conflict_orig_row == Some(orig_idx),
                    wrap_prefix,
                    right_col_w,
                    palette,
                    lang,
                    cx,
                ));
            }
            if matching_indices.len() > MAX_PREVIEW_ROWS {
                let remaining = matching_indices.len() - MAX_PREVIEW_ROWS;
                rows_scroll = rows_scroll.child(
                    div()
                        .px(px(SPACE_3))
                        .py(px(SPACE_2))
                        .border_t_1()
                        .border_color(palette.border_hairline)
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(match lang {
                            ResolvedLanguage::En => {
                                format!("+{remaining} more hosts not shown — use search to filter")
                            }
                            ResolvedLanguage::ZhCn => {
                                format!("其余 {remaining} 台主机未展开显示，可使用搜索筛选查看")
                            }
                        }),
                );
            }
        }

        inset_group_card(palette)
            .id("import-preview-list")
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .border_1()
            .border_color(palette.border_hairline)
            .child(table_header)
            .child(rows_scroll.test_support())
            .test_support()
            .into_any_element()
    }

    #[inline(never)]
    fn render_import_preview_table_header(
        &self,
        modal: &HostImportModal,
        total_parsed: usize,
        matching_indices: &[usize],
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let visible_selected_count = matching_indices
            .iter()
            .filter(|&&idx| modal.is_row_selected(idx))
            .count();
        let select_all_state = if matching_indices.is_empty() || visible_selected_count == 0 {
            SelectionBoxState::Unchecked
        } else if visible_selected_count == matching_indices.len() {
            SelectionBoxState::Checked
        } else {
            SelectionBoxState::Mixed
        };
        let all_visible_checked = select_all_state == SelectionBoxState::Checked;
        let selected_total = modal.selected_count();
        let selection_summary = if matching_indices.len() == total_parsed {
            match lang {
                ResolvedLanguage::En => format!("{selected_total}/{total_parsed} selected"),
                ResolvedLanguage::ZhCn => format!("已选 {selected_total}/{total_parsed}"),
            }
        } else {
            match lang {
                ResolvedLanguage::En => format!(
                    "{} shown · {selected_total}/{total_parsed} selected",
                    matching_indices.len()
                ),
                ResolvedLanguage::ZhCn => format!(
                    "匹配 {} · 已选 {selected_total}/{total_parsed}",
                    matching_indices.len()
                ),
            }
        };

        let ids_for_all = matching_indices.to_vec();
        let ids_for_invert = matching_indices.to_vec();

        h_flex()
            .flex_shrink_0()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(SPACE_2))
            .px(px(SPACE_3))
            .py(px(SPACE_2))
            .bg(palette.bg_2)
            .border_b_1()
            .border_color(palette.border_hairline)
            .child(
                h_flex()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        h_flex()
                            .id("import-select-all")
                            .role(Role::CheckBox)
                            .aria_label(tr(lang, "Select all visible hosts", "全选当前显示主机"))
                            .items_center()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(ActiveModal::HostImport(m)) =
                                    this.active_modal.as_mut()
                                {
                                    let target_state = !all_visible_checked;
                                    for &orig_idx in &ids_for_all {
                                        if let Some(slot) = m.selected_rows.get_mut(orig_idx) {
                                            *slot = target_state;
                                        }
                                    }
                                    m.refresh_plan(&this.vault);
                                }
                                cx.notify();
                            }))
                            .child(selection_checkbox_box(select_all_state, palette))
                            .child(
                                div()
                                    .text_size(palette.font_micro())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .child(selection_summary),
                            )
                            .test_support(),
                    )
                    .when(matching_indices.len() > 1, |row| {
                        row.child(
                            Button::new("import-invert-selection")
                                .ghost()
                                .xsmall()
                                .label(tr(lang, "Invert", "反选"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(ActiveModal::HostImport(m)) =
                                        this.active_modal.as_mut()
                                    {
                                        for &orig_idx in &ids_for_invert {
                                            if let Some(slot) = m.selected_rows.get_mut(orig_idx) {
                                                *slot = !*slot;
                                            }
                                        }
                                        m.refresh_plan(&this.vault);
                                    }
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(palette.font_micro())
                    .text_color(palette.text_muted)
                    .child(tr(lang, "Result / Group", "导入结果 / 分组")),
            )
            .into_any_element()
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_import_preview_row(
        &self,
        modal: &HostImportModal,
        report: &ImportReport,
        orig_idx: usize,
        display_pos: usize,
        is_conflict_row: bool,
        wrap_prefix: Option<&str>,
        right_col_w: Pixels,
        palette: &UiSemanticPalette,
        lang: ResolvedLanguage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let host = &report.hosts[orig_idx];
        let checked = modal.is_row_selected(orig_idx);
        let action = modal.action_for_orig(orig_idx);
        let group_label = format_effective_group(host, report, wrap_prefix);
        let will_save_pwd = checked
            && action.is_some_and(ImportAction::writes_host)
            && modal.save_passwords
            && host_has_password(&host.protocol);

        let (status_label, status_tone, dimmed) =
            preview_row_status_badge(checked, action, lang);

        let rename_to = match action {
            Some(ImportAction::Rename(name)) if checked => Some(name.clone()),
            _ => None,
        };
        let overwrite_target = match action {
            Some(ImportAction::Overwrite(candidate)) if checked => Some(candidate.label.clone()),
            _ => None,
        };
        let status_detail = overwrite_target
            .clone()
            .or_else(|| rename_to.clone())
            .unwrap_or_else(|| host.connection_address());

        let checkbox = h_flex()
            .id(SharedString::from(format!("import-host-check-{orig_idx}")))
            .role(Role::CheckBox)
            .aria_label(host.name.clone())
            .flex_shrink_0()
            .p(px(2.0))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(ActiveModal::HostImport(m)) = this.active_modal.as_mut() {
                    if let Some(slot) = m.selected_rows.get_mut(orig_idx) {
                        *slot = !*slot;
                    }
                    m.refresh_plan(&this.vault);
                }
                cx.notify();
            }))
            .child(selection_checkbox_box(
                if checked {
                    SelectionBoxState::Checked
                } else {
                    SelectionBoxState::Unchecked
                },
                palette,
            ))
            .test_support();

        let identity = render_preview_row_identity(
            host,
            orig_idx,
            rename_to,
            overwrite_target,
            dimmed,
            palette,
            lang,
        );
        let result_col = render_preview_row_result(
            orig_idx,
            status_label,
            status_tone,
            status_detail,
            will_save_pwd,
            group_label,
            modal.wrap_in_root_group,
            dimmed,
            right_col_w,
            palette,
            lang,
        );

        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(px(SPACE_2))
            .px(px(SPACE_3))
            .py(px(8.0))
            .when(display_pos > 0, |row| {
                row.border_t_1().border_color(palette.border_hairline)
            })
            .when(is_conflict_row, |row| {
                row.bg(palette.warning_bg.opacity(0.45))
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(checkbox)
                    .child(identity),
            )
            .child(result_col)
            .into_any_element()
    }
}

fn format_effective_group(
    host: &pipit_core::HostProfile,
    report: &ImportReport,
    wrap_prefix: Option<&str>,
) -> Option<String> {
    let base = host
        .group_id
        .and_then(|gid| report.group_paths.get(&gid))
        .map(|segs| segs.join(" / "));
    match (wrap_prefix, base) {
        (Some(root), Some(sub)) => Some(format!("{root} / {sub}")),
        (Some(root), None) => Some(root.to_owned()),
        (None, Some(sub)) => Some(sub),
        (None, None) => None,
    }
}

fn compute_matching_preview_indices(
    modal: &HostImportModal,
    report: &ImportReport,
    wrap_prefix: Option<&str>,
    query: &str,
) -> Vec<usize> {
    report
        .hosts
        .iter()
        .enumerate()
        .filter(|(orig_idx, host)| {
            let checked = modal.is_row_selected(*orig_idx);
            let action = modal.action_for_orig(*orig_idx);
            let filter_ok = match modal.preview_filter {
                PreviewFilter::All => true,
                PreviewFilter::New => {
                    matches!(action, Some(ImportAction::Add | ImportAction::Rename(_)))
                }
                PreviewFilter::Duplicate => {
                    action.is_some_and(|a| !matches!(a, ImportAction::Add))
                }
                PreviewFilter::Password => host_has_password(&host.protocol),
                PreviewFilter::Excluded => !checked,
            };
            if !filter_ok {
                return false;
            }
            if query.is_empty() {
                return true;
            }
            let addr = host.connection_address().to_lowercase();
            let group = format_effective_group(host, report, wrap_prefix)
                .unwrap_or_default()
                .to_lowercase();
            host.name.to_lowercase().contains(query)
                || addr.contains(query)
                || group.contains(query)
                || host
                    .protocol
                    .protocol_label()
                    .to_lowercase()
                    .contains(query)
        })
        .map(|(orig_idx, _)| orig_idx)
        .collect()
}

fn preview_row_status_badge(
    checked: bool,
    action: Option<&ImportAction>,
    lang: ResolvedLanguage,
) -> (String, StatusChip, bool) {
    if !checked {
        return (
            tr(lang, "Excluded", "已排除").to_owned(),
            StatusChip::Neutral,
            true,
        );
    }
    match action {
        Some(ImportAction::Add) => (tr(lang, "New", "新增").to_owned(), StatusChip::Ok, false),
        Some(ImportAction::Skip) => (
            tr(lang, "Skip", "跳过重复").to_owned(),
            StatusChip::Neutral,
            true,
        ),
        Some(ImportAction::Superseded) => (
            tr(lang, "Superseded", "由后续替代").to_owned(),
            StatusChip::Neutral,
            true,
        ),
        Some(ImportAction::Conflict) => (
            tr(lang, "Select target", "待选目标").to_owned(),
            StatusChip::Warn,
            false,
        ),
        Some(ImportAction::Rename(_)) => (
            tr(lang, "Rename", "重命名").to_owned(),
            StatusChip::Warn,
            false,
        ),
        Some(ImportAction::Overwrite(_)) => (
            tr(lang, "Overwrite", "覆盖已有").to_owned(),
            StatusChip::Warn,
            false,
        ),
        None => (
            tr(lang, "Excluded", "已排除").to_owned(),
            StatusChip::Neutral,
            true,
        ),
    }
}

#[inline(never)]
fn render_import_source_hero(
    source: ImportSourceKind,
    spec: ImportSourceSpec,
    palette: &UiSemanticPalette,
    lang: ResolvedLanguage,
) -> AnyElement {
    let input_mode_label = match spec.input_mode {
        ImportInputMode::File => tr(lang, "File", "文件"),
        ImportInputMode::Directory => tr(lang, "Folder", "目录"),
        ImportInputMode::FileOrDirectory => tr(lang, "File or Folder", "文件或目录"),
    };

    let mut badges = h_flex()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(status_chip(input_mode_label, StatusChip::Neutral, palette))
        .child(status_chip(
            match lang {
                ResolvedLanguage::En => spec.format_hint_en,
                ResolvedLanguage::ZhCn => spec.format_hint_zh,
            },
            StatusChip::Neutral,
            palette,
        ));
    if spec.supports_master_password && spec.supports_password_import {
        badges = badges.child(status_chip(
            tr(lang, "Password decryption", "支持主密码解密"),
            StatusChip::Accent,
            palette,
        ));
    } else if spec.supports_master_password {
        badges = badges.child(status_chip(
            tr(lang, "Encrypted backup", "支持加密备份解密"),
            StatusChip::Accent,
            palette,
        ));
    } else if spec.supports_password_import {
        badges = badges.child(status_chip(
            tr(lang, "Includes passwords", "可导入登录密码"),
            StatusChip::Ok,
            palette,
        ));
    }

    v_flex()
        .w_full()
        .min_w_0()
        .gap(px(SPACE_2 + 2.0))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .gap(px(SPACE_3))
                .child(source_monogram_badge(source, px(38.0), palette))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.0))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(palette.font_subtitle())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(match lang {
                                    ResolvedLanguage::En => spec.name_en,
                                    ResolvedLanguage::ZhCn => spec.name_zh,
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(palette.font_caption())
                                .line_height(palette.style.line_height(17.5))
                                .text_color(palette.text_muted)
                                .child(source_export_guide(source, lang)),
                        ),
                ),
        )
        .child(badges)
        .into_any_element()
}

#[inline(never)]
fn render_import_master_password_row(
    modal: &HostImportModal,
    palette: &UiSemanticPalette,
    lang: ResolvedLanguage,
) -> AnyElement {
    let helper = if modal.source == ImportSourceKind::NyaTerm {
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
    };

    div()
        .w_full()
        .pt(px(SPACE_3))
        .border_t_1()
        .border_color(palette.border_hairline)
        .child(import_form_row(
            tr(lang, "Decrypt password", "解密密码"),
            v_flex()
                .w_full()
                .gap(px(SPACE_1 + 2.0))
                .child(
                    div()
                        .id("import-master-password")
                        .w_full()
                        .child(
                            form_input(&modal.master_password_input, palette)
                                .bg(palette.bg_2)
                                .mask_toggle(),
                        )
                        .test_support(),
                )
                .child(
                    div()
                        .text_size(palette.font_micro())
                        .text_color(palette.text_muted)
                        .child(helper),
                ),
            palette,
        ))
        .into_any_element()
}

#[inline(never)]
fn render_import_error_banner(
    id: &'static str,
    err: String,
    palette: &UiSemanticPalette,
) -> AnyElement {
    h_flex()
        .id(id)
        .flex_shrink_0()
        .w_full()
        .items_start()
        .gap(px(SPACE_2))
        .px(px(SPACE_3))
        .py(px(SPACE_2 + 2.0))
        .rounded(palette.radius_control())
        .bg(palette.danger_bg)
        .border_1()
        .border_color(palette.danger_fg.opacity(0.3))
        .child(
            Icon::new(LucideIcon::CircleAlert)
                .size(px(14.0))
                .flex_shrink_0()
                .mt(px(1.0))
                .text_color(palette.danger_fg),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(palette.font_caption())
                .text_color(palette.danger_fg)
                .child(err),
        )
        .test_support()
        .into_any_element()
}

#[inline(never)]
fn render_import_warnings_panel(
    report: &ImportReport,
    palette: &UiSemanticPalette,
    lang: ResolvedLanguage,
) -> AnyElement {
    let mut box_el = v_flex()
        .id("import-warnings-panel")
        .flex_shrink_0()
        .w_full()
        .max_h(px(116.0))
        .overflow_y_scroll()
        .overflow_x_hidden()
        .px(px(SPACE_3))
        .py(px(SPACE_2))
        .gap(px(4.0))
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
    for warn in report.warnings.iter().take(20) {
        box_el = box_el.child(
            div()
                .text_size(palette.font_micro())
                .text_color(palette.warning_fg)
                .child(format!("! {}: {}", warn.source_item, warn.reason)),
        );
    }
    if report.warnings.len() > 20 {
        let extra = report.warnings.len() - 20;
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
    box_el.test_support().into_any_element()
}

#[inline(never)]
fn render_preview_row_identity(
    host: &pipit_core::HostProfile,
    orig_idx: usize,
    rename_to: Option<String>,
    overwrite_target: Option<String>,
    dimmed: bool,
    palette: &UiSemanticPalette,
    lang: ResolvedLanguage,
) -> AnyElement {
    let title_row = h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap(px(5.0))
        .child(
            div()
                .id(SharedString::from(format!("import-host-name-{orig_idx}")))
                .min_w_0()
                .when(rename_to.is_none(), |d| d.flex_1())
                .truncate()
                .text_size(palette.font_item())
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_primary)
                .child(host.name.clone())
                .test_support(),
        )
        .when_some(rename_to, |row, new_name| {
            row.child(
                div()
                    .flex_shrink_0()
                    .text_size(palette.font_micro())
                    .text_color(palette.text_faint)
                    .child("→"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(palette.font_micro())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.warning_fg)
                    .child(new_name),
            )
        });

    let addr_row = h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap(px(6.0))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(ui_mono_font())
                .text_size(palette.font_micro())
                .text_color(palette.text_muted)
                .child(host.connection_address()),
        )
        .when_some(overwrite_target, |row, target_label| {
            row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(palette.font_micro())
                    .text_color(palette.warning_fg)
                    .child(format!(
                        "{} {}",
                        tr(lang, "overwrites", "将覆盖"),
                        target_label
                    )),
            )
        });

    h_flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(px(SPACE_2))
        .when(dimmed, |el| el.opacity(0.55))
        .child(protocol_badge(host.protocol.protocol_label(), palette))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.0))
                .child(title_row)
                .child(addr_row),
        )
        .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_preview_row_result(
    orig_idx: usize,
    status_label: String,
    status_tone: StatusChip,
    status_detail: String,
    will_save_pwd: bool,
    group_label: Option<String>,
    wrap_in_root_group: bool,
    dimmed: bool,
    right_col_w: Pixels,
    palette: &UiSemanticPalette,
    lang: ResolvedLanguage,
) -> AnyElement {
    let pwd_tip = tr(
        lang,
        "Password will be saved to encrypted Vault",
        "将保存登录密码至加密保险库",
    );

    v_flex()
        .flex_shrink_0()
        .w(right_col_w)
        .min_w_0()
        .items_end()
        .gap(px(3.0))
        .when(dimmed, |el| el.opacity(0.65))
        .child(
            h_flex()
                .items_center()
                .gap(px(SPACE_1))
                .when(will_save_pwd, |row| {
                    row.child(
                        div()
                            .id(SharedString::from(format!("import-row-pwd-{orig_idx}")))
                            .tooltip(move |window, cx| Tooltip::new(pwd_tip).build(window, cx))
                            .child(
                                Icon::new(LucideIcon::KeyRound)
                                    .size(px(12.0))
                                    .text_color(palette.accent),
                            ),
                    )
                })
                .child(
                    status_chip(status_label, status_tone, palette)
                        .id(SharedString::from(format!("import-row-result-{orig_idx}")))
                        .max_w(right_col_w)
                        .truncate()
                        .tooltip(move |window, cx| {
                            Tooltip::new(status_detail.clone()).build(window, cx)
                        }),
                ),
        )
        .when_some(group_label, |column, group| {
            column.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .justify_end()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        Icon::new(LucideIcon::Folder)
                            .size(px(10.0))
                            .flex_shrink_0()
                            .text_color(if wrap_in_root_group {
                                palette.accent_ink(palette.card)
                            } else {
                                palette.text_faint
                            }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_right()
                            .text_size(palette.font_micro())
                            .text_color(if wrap_in_root_group {
                                palette.text_secondary
                            } else {
                                palette.text_muted
                            })
                            .child(group),
                    ),
            )
        })
        .into_any_element()
}

#[inline(never)]
fn search_field_box(
    id: &'static str,
    state: &Entity<InputState>,
    focused: bool,
    palette: &UiSemanticPalette,
) -> AnyElement {
    h_flex()
        .id(id)
        .w_full()
        .min_w_0()
        .h(palette.style.control_h_sm())
        .px(px(8.0))
        .gap(px(6.0))
        .items_center()
        .rounded(palette.radius_control())
        .bg(palette.input_bg)
        .border_1()
        .border_color(if focused {
            palette.accent_line
        } else {
            palette.border_subtle
        })
        .when(focused, |el| {
            el.shadow(vec![
                BoxShadow::new(px(0.0), px(0.0), palette.accent_soft).spread_radius(px(2.0)),
            ])
        })
        .child(
            Icon::new(LucideIcon::Search)
                .size(px(13.0))
                .flex_shrink_0()
                .text_color(if focused {
                    palette.accent_ink(palette.input_bg)
                } else {
                    palette.text_muted
                }),
        )
        .child(
            div().flex_1().min_w_0().child(
                small_input(state)
                    .appearance(false)
                    .cleanable(true)
                    .p_0(),
            ),
        )
        .test_support()
        .into_any_element()
}

fn selection_checkbox_box(state: SelectionBoxState, palette: &UiSemanticPalette) -> Div {
    let checked = state != SelectionBoxState::Unchecked;
    h_flex()
        .size(px(15.0))
        .flex_shrink_0()
        .rounded(palette.radius_badge())
        .items_center()
        .justify_center()
        .border_1()
        .border_color(if checked {
            palette.accent
        } else {
            palette.border_strong
        })
        .bg(if checked {
            palette.accent
        } else {
            transparent_black()
        })
        .when(state == SelectionBoxState::Mixed, |box_el| {
            box_el.child(
                div()
                    .w(px(8.0))
                    .h(px(2.0))
                    .rounded_full()
                    .bg(palette.accent_fg),
            )
        })
        .when(state == SelectionBoxState::Checked, |box_el| {
            box_el.child(
                Icon::new(IconName::Check)
                    .size(px(10.0))
                    .text_color(palette.accent_fg),
            )
        })
}

fn source_monogram_badge(
    source: ImportSourceKind,
    size: Pixels,
    palette: &UiSemanticPalette,
) -> Div {
    let (code, dark_tint, dark_fg, light_bg, light_fg) = match source {
        ImportSourceKind::OpenSsh => ("OS", 0x94A3B8, 0xCBD5E1, 0xE2E8F0, 0x334155),
        ImportSourceKind::Xshell => ("XS", SKY, 0xA7CFFF, 0xDBEAFE, 0x1E40AF),
        ImportSourceKind::MobaXterm => ("MX", 0x2DD4BF, 0x75E5D7, 0xCCFBF1, 0x115E59),
        ImportSourceKind::WindTerm => ("WT", IRIS, 0xC4BCFF, 0xEDE9FE, 0x5B21B6),
        ImportSourceKind::FinalShell => ("FS", SKY, 0xA7CFFF, 0xE0F2FE, 0x0369A1),
        ImportSourceKind::SecureCrt => ("SC", 0x818CF8, 0xC0C8FF, 0xE0E7FF, 0x3730A3),
        ImportSourceKind::Putty => ("PT", AMBER, 0xFCD34D, 0xFEF3C7, 0x92400E),
        ImportSourceKind::Electerm => ("EL", MINT, 0x99F6E4, 0xD1FAE5, 0x065F46),
        ImportSourceKind::Termius => ("TM", 0x818CF8, 0xC0C8FF, 0xE0E7FF, 0x4338CA),
        ImportSourceKind::Tabby => ("TB", 0xC084FC, 0xDEC6FF, 0xF3E8FF, 0x7E22CE),
        ImportSourceKind::WinScp => ("WS", 0x4ADE80, 0x86EFAC, 0xDCFCE7, 0x166534),
        ImportSourceKind::Rdm => ("RD", AMBER, 0xFCD34D, 0xFFEDD5, 0x9A3412),
        ImportSourceKind::FileZilla => ("FZ", ROSE, 0xF9A8D4, 0xFCE7F3, 0x9D174D),
        ImportSourceKind::MRemoteNg => ("MR", 0x2DD4BF, 0x75E5D7, 0xCCFBF1, 0x0F766E),
        ImportSourceKind::Xterminal => ("XT", SKY, 0xA7CFFF, 0xDBEAFE, 0x1D4ED8),
        ImportSourceKind::Netcatty => ("NC", IRIS, 0xC4BCFF, 0xEDE9FE, 0x5B21B6),
        ImportSourceKind::XPipe => ("XP", 0x4ADE80, 0x86EFAC, 0xDCFCE7, 0x166534),
        ImportSourceKind::UniTerm => ("UT", 0xC084FC, 0xDEC6FF, 0xF3E8FF, 0x7E22CE),
        ImportSourceKind::Motty => ("MT", SKY, 0xA7CFFF, 0xE0F2FE, 0x0369A1),
        ImportSourceKind::NyaTerm => ("NT", ROSE, 0xF9A8D4, 0xFCE7F3, 0x9D174D),
        ImportSourceKind::PipitPortable => ("PP", IRIS, 0xC4BCFF, 0xE0E7FF, 0x3730A3),
    };
    let (bg, fg) = if source == ImportSourceKind::PipitPortable {
        (palette.accent_soft, palette.accent_ink(palette.accent_soft))
    } else if palette.is_dark {
        let tint: Hsla = rgb(dark_tint).into();
        (tint.opacity(0.18), rgb(dark_fg).into())
    } else {
        (rgb(light_bg).into(), rgb(light_fg).into())
    };
    let font_size = if f32::from(size) >= 32.0 {
        palette.font_body()
    } else {
        px(10.0)
    };
    let radius = if f32::from(size) >= 32.0 {
        palette.radius_control()
    } else {
        palette.radius_badge()
    };

    h_flex()
        .size(size)
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded(radius)
        .bg(bg)
        .font_family(ui_mono_font())
        .text_size(font_size)
        .font_weight(FontWeight::BOLD)
        .text_color(fg)
        .child(code)
}

fn source_export_guide(source: ImportSourceKind, lang: ResolvedLanguage) -> &'static str {
    match source {
        ImportSourceKind::OpenSsh => tr(
            lang,
            "Reads your local ~/.ssh/config and resolves Include files, ProxyJump, and IdentityFile.",
            "直接读取本地 ~/.ssh/config，自动递归解析 Include、ProxyJump 与 IdentityFile。",
        ),
        ImportSourceKind::Xshell => tr(
            lang,
            "Export a .xts archive via File → Export in Xshell, or choose a .xsh file or Sessions folder.",
            "在 Xshell 中点击「文件 → 导出」生成 .xts 归档包，或直接选择 .xsh 文件 / Sessions 目录。",
        ),
        ImportSourceKind::MobaXterm => tr(
            lang,
            "Export sessions as .mxtsessions / .ini. Attach Stored Passwords.txt and master password to recover saved credentials.",
            "在会话树右键导出 .mxtsessions / .ini；如需导入密码可附带 Stored Passwords.txt 与主密码。",
        ),
        ImportSourceKind::WindTerm => tr(
            lang,
            "Choose a WindTerm profile folder or user.sessions. Keep sibling user.config to decrypt master-password credentials.",
            "选择 WindTerm 配置目录或 user.sessions；同目录存在 user.config 时支持主密码解密。",
        ),
        ImportSourceKind::FinalShell => tr(
            lang,
            "Select FinalShell's conn or data directory to restore nested folders and connection details.",
            "选择 FinalShell 的 conn 目录或数据目录，自动还原多级分组与连接参数。",
        ),
        ImportSourceKind::SecureCrt => tr(
            lang,
            "Choose a SecureCRT .xml export file or your local Config/Sessions folder.",
            "选择 SecureCRT 导出的 .xml 文件，或直接选择本地 Config/Sessions 目录。",
        ),
        ImportSourceKind::Putty => tr(
            lang,
            "Select a Windows Registry .reg export or Unix/Linux PuTTY session file or folder.",
            "选择 Windows 注册表导出的 .reg 文件，或 Unix/Linux 下的 PuTTY 会话文件/目录。",
        ),
        ImportSourceKind::Electerm => tr(
            lang,
            "Export bookmarks as .json in Electerm to restore groups and optional plaintext SSH passwords.",
            "在 Electerm 中导出书签 .json 文件，支持还原分组及可选导入明文密码。",
        ),
        ImportSourceKind::Termius => tr(
            lang,
            "Export hosts from Termius in CSV or JSON format to import hosts and folder hierarchy.",
            "在 Termius 中导出 CSV 或 JSON 格式主机列表，支持还原分组与连接配置。",
        ),
        ImportSourceKind::Tabby => tr(
            lang,
            "Select Tabby's config.yaml. Supply your Tabby Vault passphrase if saved credentials are encrypted.",
            "选择 Tabby 的 config.yaml；若启用了 Vault 加密，填入主密码即可解密保存的凭据。",
        ),
        ImportSourceKind::WinScp => tr(
            lang,
            "Select WinSCP.ini or a .reg registry export to import folders and non-.ppk key paths.",
            "选择 WinSCP.ini 或 .reg 注册表导出文件，保留会话分组与私钥路径。",
        ),
        ImportSourceKind::Rdm => tr(
            lang,
            "Export a JSON or XML data source from Remote Desktop Manager for SSH and RDP entries.",
            "在 Remote Desktop Manager 中导出 JSON 或 XML 数据源，支持 SSH 与 RDP 会话。",
        ),
        ImportSourceKind::FileZilla => tr(
            lang,
            "Choose sitemanager.xml or recentservers.xml. SFTP entries are converted to SSH hosts.",
            "选择 sitemanager.xml 或 recentservers.xml，SFTP 站点将自动转换为 SSH 主机。",
        ),
        ImportSourceKind::MRemoteNg => tr(
            lang,
            "Select confCons.xml. Leave the password blank to try mRemoteNG's default key automatically.",
            "选择 confCons.xml；未设置自定义主密码时可留空，自动尝试默认密钥解密。",
        ),
        ImportSourceKind::Xterminal => tr(
            lang,
            "Reads Xterminal's local-store.db (or its parent folder) strictly read-only to restore folders.",
            "只读解析 Xterminal 的 local-store.db 或所在数据目录，还原目录树结构。",
        ),
        ImportSourceKind::Netcatty => tr(
            lang,
            "Export your Netcatty Vault as CSV to import nested paths and optional plaintext passwords.",
            "在 Netcatty 中导出 Vault CSV 文件，支持多级路径分组与可选明文密码。",
        ),
        ImportSourceKind::XPipe => tr(
            lang,
            "Select XPipe's storage directory or Git sync repository to reconstruct categories and stores.",
            "选择 XPipe 的 storage 数据目录或 Git 同步仓库目录，自动还原分类与连接。",
        ),
        ImportSourceKind::UniTerm => tr(
            lang,
            "Select a UniTerm .utm export file and enter the export password if protected.",
            "选择 UniTerm 导出的 .utm 文件，若已加密请填写导出密码以解锁凭据。",
        ),
        ImportSourceKind::Motty => tr(
            lang,
            "Select a MoTTY host catalog JSON. Enter the export password to recover saved login passwords.",
            "选择 MoTTY 主机目录 JSON；加密导出填写导出密码即可恢复已保存的登录密码。",
        ),
        ImportSourceKind::NyaTerm => tr(
            lang,
            "Select a NyaTerm .nya encrypted backup (with backup password) or a plaintext sessions JSON.",
            "选择 NyaTerm 的 .nya 加密备份（需填写备份密码）或明文 sessions JSON。",
        ),
        ImportSourceKind::PipitPortable => tr(
            lang,
            "Import a credential-free Pipit portable JSON bundle with groups, appearance, and ProxyJump links.",
            "导入由 Pipit 导出的无凭证便携配置包 (.json)，完整还原分组、外观与跳板机关系。",
        ),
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
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_secondary)
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(control))
}

fn import_path_value(
    id: &'static str,
    label: String,
    selected: bool,
    is_dir: bool,
    palette: &UiSemanticPalette,
) -> AnyElement {
    let tooltip = label.clone();
    let icon = if is_dir {
        LucideIcon::Folder
    } else if selected {
        LucideIcon::FileText
    } else {
        LucideIcon::FolderOpen
    };
    h_flex()
        .id(id)
        .w_full()
        .min_w_0()
        .h(palette.style.control_h_sm())
        .px(px(10.0))
        .gap(px(SPACE_2))
        .items_center()
        .rounded(palette.radius_control())
        .bg(palette.bg_2)
        .border_1()
        .border_color(if selected {
            palette.border_strong.opacity(0.55)
        } else {
            palette.border_subtle
        })
        .text_color(if selected {
            palette.text_primary
        } else {
            palette.text_muted
        })
        .child(
            Icon::new(icon)
                .size(px(13.0))
                .flex_shrink_0()
                .text_color(if selected {
                    palette.accent_ink(palette.bg_2)
                } else {
                    palette.text_muted
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(selected, |d| d.font_family(ui_mono_font()))
                .text_size(if selected {
                    palette.font_caption()
                } else {
                    palette.font_item()
                })
                .child(label),
        )
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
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

        let editor_input_height = cx
            .update_window(*window_handle, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.find("home-import-hosts").visible());
                assert!(window.try_find("home-export-hosts").is_none());
                window.click("home-new-host", cx);
                window.render_frame(cx);
                let h = window
                    .within("host-editor-address-field")
                    .find("input-state")
                    .bounds()
                    .size
                    .height;
                window.click("host-editor-close", cx);
                window.render_frame(cx);
                window.click("home-import-hosts", cx);
                window.render_frame(cx);
                assert!(window.find("import-wizard-export-portable").visible());

                for kind in ImportSourceKind::ALL {
                    let id = format!("import-source-{}", kind.spec().id);
                    assert!(
                        window.try_find(SharedString::from(id.clone())).is_some(),
                        "missing source item {id}"
                    );
                }
                h
            })
            .unwrap();

        // Filter sidebar via search to reveal & click lower-tier sources cleanly.
        for (query, source) in [
            ("motty", "import-source-motty"),
            ("nyaterm", "import-source-nyaterm"),
        ] {
            window_handle
                .update(cx, |shell, window, cx| {
                    if let Some(ActiveModal::HostImport(modal)) = shell.active_modal.as_mut() {
                        modal.source_search_input.update(cx, |input, cx| {
                            input.set_value(query, window, cx);
                        });
                    }
                    cx.notify();
                })
                .unwrap();
            cx.update_window(*window_handle, |_, window, cx| {
                window.render_frame(cx);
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
            })
            .unwrap();
        }

        window_handle
            .update(cx, |shell, window, cx| {
                if let Some(ActiveModal::HostImport(modal)) = shell.active_modal.as_mut() {
                    modal.source_search_input.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                    });
                }
                cx.notify();
            })
            .unwrap();

        cx.update_window(*window_handle, |_, window, cx| {
            window.render_frame(cx);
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
            assert!(window.try_find("import-wizard-export-portable").is_none());
            window.click("import-wizard-commit", cx);
            window.render_frame(cx);
            assert!(window.find("home-export-hosts").visible());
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
            assert!(window.try_find("home-export-hosts").is_none());
            assert!(window.try_find("import-unlock-banner").is_none());
        })
        .unwrap();

        window_handle
            .update(cx, |shell, _, _| {
                assert!(shell.active_modal.is_none());
            })
            .unwrap();
    }

    #[gpui_kit::test]
    fn host_import_preview_supports_per_host_selection_search_and_filter(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (vault, _runtime, window_handle) = open_test_shell(cx, dir.path());

        let path = dir.path().join("electerm-multi.json");
        std::fs::write(
            &path,
            r#"{
                "bookmarkGroups":[],
                "bookmarks":[
                    {"id":"b1","title":"alpha-web","host":"10.0.1.1","port":22,"username":"ops","password":"pw1"},
                    {"id":"b2","title":"beta-db","host":"10.0.1.2","port":22,"username":"ops"},
                    {"id":"b3","title":"gamma-cache","host":"10.0.1.3","port":22,"username":"ops","password":"pw3"}
                ]
            }"#,
        )
        .unwrap();

        window_handle
            .update(cx, |shell, window, cx| {
                shell.open_host_import_modal(window, cx);
                shell.select_import_source(ImportSourceKind::Electerm, window, cx);
                let Some(ActiveModal::HostImport(modal)) = shell.active_modal.as_mut() else {
                    unreachable!()
                };
                let report = import_from_path(
                    ImportSourceKind::Electerm,
                    &path,
                    &ImportOptions::default(),
                );
                modal.selected_path = Some(path.clone());
                modal.show_report(report, &vault);
                cx.notify();
            })
            .unwrap();

        cx.update_window(*window_handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("import-host-name-0").visible());
            assert!(window.find("import-host-name-1").visible());
            assert!(window.find("import-host-name-2").visible());

            window.click("import-filter-password", cx);
            window.render_frame(cx);
            assert!(window.find("import-host-name-0").visible());
            assert!(window.try_find("import-host-name-1").is_none());
            assert!(window.find("import-host-name-2").visible());

            // Uncheck gamma-cache (orig_idx = 2)
            window.click("import-host-check-2", cx);
            window.render_frame(cx);
            assert!(window.find("import-filter-excluded").visible());

            // Reset to all and search for "beta"
            window.click("import-filter-all", cx);
            window.render_frame(cx);
        })
        .unwrap();

        window_handle
            .update(cx, |shell, window, cx| {
                if let Some(ActiveModal::HostImport(modal)) = shell.active_modal.as_mut() {
                    modal.preview_search_input.update(cx, |input, cx| {
                        input.set_value("beta", window, cx);
                    });
                }
                cx.notify();
            })
            .unwrap();

        cx.update_window(*window_handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("import-host-name-0").is_none());
            assert!(window.find("import-host-name-1").visible());
            assert!(window.try_find("import-host-name-2").is_none());

            // Commit imports alpha-web and beta-db (excluding unchecked gamma-cache).
            window.click("import-wizard-commit", cx);
            window.render_frame(cx);
            assert!(window.try_find("import-preview-summary").is_none());
        })
        .unwrap();

        let mut names: Vec<String> = vault
            .list_hosts()
            .unwrap()
            .into_iter()
            .map(|h| h.name)
            .collect();
        names.sort();
        assert_eq!(names, vec!["alpha-web", "beta-db"]);
    }
}
