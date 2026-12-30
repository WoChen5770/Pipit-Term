use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::base::Disableable;
use gpui_kit::base::text::{TextView, TextViewStyle};
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{ResolvedLanguage, SettingsStore};
use pipit_ui_controls::Button;
use pipit_updater::{AvailableRelease, DownloadProgress, PendingUpdate, Updater};
use tokio::runtime::Handle;

use crate::design_tokens::SPACE_2;
use crate::i18n::tr;
use crate::smooth_scroll::SmoothScrollExt;
use crate::ui_kit::{
    StatusChip, inset_group_card, inset_group_divider, segmented_option_with_state,
    segmented_shell, setting_group_title, setting_row, small_switch, status_chip,
};
use crate::ui_theme::UiSemanticPalette;

const AUTO_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);

enum State {
    Idle,
    Restoring,
    Checking,
    Current,
    Available(AvailableRelease),
    Downloading,
    Downloaded(PendingUpdate),
    Installing,
    Failed(String),
}

enum ChangelogState {
    Hidden,
    Loading,
    Loaded { version: String, notes: String },
    Failed(String),
}

pub(crate) enum UpdateNotice {
    Available(String),
    Downloading,
    Ready(String),
}

impl UpdateNotice {
    pub(crate) fn label(&self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::Available(_) => tr(lang, "Update Available", "有新版本"),
            Self::Downloading => tr(lang, "Downloading…", "下载中…"),
            Self::Ready(_) => tr(lang, "Update Ready", "更新就绪"),
        }
    }

    pub(crate) fn tooltip(&self, lang: ResolvedLanguage) -> String {
        match self {
            Self::Available(version) | Self::Ready(version) => format!(
                "{} v{} · {}",
                self.label(lang),
                version,
                tr(lang, "View Software Updates", "查看软件更新"),
            ),
            Self::Downloading => tr(
                lang,
                "Downloading update · View Software Updates",
                "正在下载更新 · 查看软件更新",
            )
            .into(),
        }
    }
}

pub(crate) struct UpdatePanel {
    settings: Arc<SettingsStore>,
    runtime: Handle,
    updater: Option<Arc<Updater>>,
    state: State,
    config_error: Option<String>,
    last_check: Option<Instant>,
    progress: DownloadProgress,
    failures: u32,
    download_abort: Option<tokio::task::AbortHandle>,
    generation: u64,
    changelog: ChangelogState,
    changelog_generation: u64,
}

struct UpdatePanelGlobal(Entity<UpdatePanel>);

impl Global for UpdatePanelGlobal {}

fn localize_update_error(raw: &str, lang: ResolvedLanguage) -> String {
    if !lang.is_zh() {
        return raw.to_owned();
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("no configured") || lower.contains("signing key") {
        "当前构建未配置更新签名密钥，无法检查更新。".into()
    } else if lower.contains("source is invalid") {
        "更新源地址配置无效，请联系维护者或检查构建配置。".into()
    } else if lower.contains("unavailable") || lower.contains("not configured") {
        "当前更新源不可用，请稍后重试或切换镜像源。".into()
    } else if lower.contains("manifest is invalid")
        || lower.contains("does not include this platform")
    {
        "更新清单无效，或当前版本未包含此平台的安装包。".into()
    } else if lower.contains("signature") || lower.contains("verify") {
        "更新包签名校验失败，已中止安装。".into()
    } else if lower.contains("sha-256")
        || lower.contains("integrity")
        || lower.contains("size does not match")
    {
        "更新包完整性校验失败，已中止安装。".into()
    } else if lower.contains("release has changed") {
        "远程发布版本已变更，请重新检查更新。".into()
    } else if lower.contains("could not be prepared") {
        "新版本安装包准备失败，请稍后重试。".into()
    } else if lower.contains("disk space") {
        "磁盘剩余空间不足，请清理空间后重试。".into()
    } else if lower.contains("external mcp") {
        "请先关闭其他 Pipit Term 窗口和外部 MCP 客户端，再重试更新。".into()
    } else if lower.contains("another update") {
        "另一个更新操作正在进行，请稍后重试。".into()
    } else if lower.contains("timeout") || lower.contains("timed out") {
        "检查更新超时，请检查网络连接。".into()
    } else if lower.contains("unsupported") || lower.contains("cannot be replaced") {
        "当前安装方式不支持自动替换，请前往发布页手动下载。".into()
    } else {
        format!("更新操作失败：{raw}")
    }
}

impl UpdatePanel {
    pub fn init(settings: Arc<SettingsStore>, runtime: Handle, cx: &mut App) {
        let (updater, config_error) = match Updater::configured() {
            Ok(updater) => (Some(Arc::new(updater)), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let has_updater = updater.is_some();
        let panel = cx.new(|_| Self {
            settings,
            runtime,
            updater,
            state: State::Idle,
            config_error,
            last_check: None,
            progress: DownloadProgress::default(),
            failures: 0,
            download_abort: None,
            generation: 0,
            changelog: ChangelogState::Hidden,
            changelog_generation: 0,
        });
        cx.set_global(UpdatePanelGlobal(panel.clone()));
        if has_updater {
            panel.update(cx, |panel, cx| panel.restore(cx));
            let panel = panel.downgrade();
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_secs(60))
                        .await;
                    let alive = panel.update(cx, |panel, cx| {
                        if panel.settings.snapshot().update_auto_check
                            && panel
                                .last_check
                                .is_none_or(|last| last.elapsed() >= panel.check_interval())
                        {
                            panel.check(cx);
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    pub fn get(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<UpdatePanelGlobal>()
            .map(|global| global.0.clone())
    }

    pub(crate) fn titlebar_notice(&self) -> Option<UpdateNotice> {
        if !self.settings.snapshot().update_auto_check {
            return None;
        }
        match &self.state {
            State::Available(release) => Some(UpdateNotice::Available(release.version.to_string())),
            State::Downloading => Some(UpdateNotice::Downloading),
            State::Downloaded(package) => Some(UpdateNotice::Ready(package.version.to_string())),
            State::Idle
            | State::Restoring
            | State::Checking
            | State::Current
            | State::Installing
            | State::Failed(_) => None,
        }
    }

    fn check_interval(&self) -> Duration {
        if self.failures == 0 {
            AUTO_INTERVAL
        } else {
            Duration::from_secs((60 * 2u64.saturating_pow(self.failures.min(6) - 1)).min(3600))
        }
    }

    fn restore(&mut self, cx: &mut Context<Self>) {
        let Some(updater) = self.updater.clone() else {
            return;
        };
        self.state = State::Restoring;
        let task = self
            .runtime
            .spawn_blocking(move || updater.restore_pending());
        cx.spawn(async move |panel, cx| {
            let result = task.await;
            let _ = panel.update(cx, |panel, cx| {
                panel.state = match result {
                    Ok(Ok(Some(pending))) => State::Downloaded(pending),
                    Ok(Ok(None)) => State::Idle,
                    Ok(Err(error)) => State::Failed(error.to_string()),
                    Err(error) => State::Failed(error.to_string()),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        let Some(updater) = self.updater.clone() else {
            return;
        };
        if matches!(
            self.state,
            State::Restoring
                | State::Checking
                | State::Downloading
                | State::Downloaded(_)
                | State::Installing
        ) {
            return;
        }
        self.last_check = Some(Instant::now());
        self.state = State::Checking;
        let prefer_mirror = self.settings.snapshot().update_prefer_mirror;
        let task = self
            .runtime
            .spawn(async move { updater.check(prefer_mirror).await });
        cx.spawn(async move |panel, cx| {
            let next = match task.await {
                Ok(Ok(Some(release))) => State::Available(release),
                Ok(Ok(None)) => State::Current,
                Ok(Err(error)) => State::Failed(error.to_string()),
                Err(error) => State::Failed(error.to_string()),
            };
            let _ = panel.update(cx, |panel, cx| {
                panel.state = next;
                if matches!(panel.state, State::Failed(_)) {
                    panel.failures = panel.failures.saturating_add(1);
                } else if !matches!(panel.state, State::Available(_))
                    || !panel.settings.snapshot().update_auto_download
                {
                    panel.failures = 0;
                }
                if matches!(panel.state, State::Available(_))
                    && panel.settings.snapshot().update_auto_download
                {
                    panel.download(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn download(&mut self, cx: &mut Context<Self>) {
        let (Some(updater), State::Available(release)) = (self.updater.clone(), &self.state) else {
            return;
        };
        let release = release.clone();
        self.generation += 1;
        let generation = self.generation;
        self.progress = DownloadProgress::default();
        self.state = State::Downloading;
        let (progress, mut updates) = tokio::sync::watch::channel(DownloadProgress::default());
        let task = self.runtime.spawn(async move {
            updater
                .download_with_progress(&release, Some(progress))
                .await
        });
        self.download_abort = Some(task.abort_handle());
        cx.spawn(async move |panel, cx| {
            while updates.changed().await.is_ok() {
                let progress = *updates.borrow_and_update();
                if panel
                    .update(cx, |panel, cx| {
                        if panel.generation == generation
                            && matches!(panel.state, State::Downloading)
                        {
                            panel.progress = progress;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
        })
        .detach();
        cx.spawn(async move |panel, cx| {
            let next = match task.await {
                Ok(Ok(package)) => State::Downloaded(package),
                Ok(Err(error)) => State::Failed(error.to_string()),
                Err(error) => State::Failed(error.to_string()),
            };
            let _ = panel.update(cx, |panel, cx| {
                if panel.generation != generation {
                    return;
                }
                panel.download_abort = None;
                panel.state = next;
                if matches!(panel.state, State::Failed(_)) {
                    panel.failures = panel.failures.saturating_add(1);
                    panel.last_check = Some(Instant::now());
                } else {
                    panel.failures = 0;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn load_changelog(&mut self, cx: &mut Context<Self>) {
        let Some(updater) = self.updater.clone() else {
            return;
        };
        self.changelog_generation += 1;
        let generation = self.changelog_generation;
        self.changelog = ChangelogState::Loading;
        let prefer_mirror = self.settings.snapshot().update_prefer_mirror;
        let task = self
            .runtime
            .spawn(async move { updater.latest_release(prefer_mirror).await });
        cx.spawn(async move |panel, cx| {
            let result = task.await;
            let _ = panel.update(cx, |panel, cx| {
                if panel.changelog_generation != generation {
                    return;
                }
                panel.changelog = match result {
                    Ok(Ok(release)) => ChangelogState::Loaded {
                        version: release.version.to_string(),
                        notes: release.notes,
                    },
                    Ok(Err(error)) => ChangelogState::Failed(error.to_string()),
                    Err(error) => ChangelogState::Failed(error.to_string()),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn close_changelog(&mut self, cx: &mut Context<Self>) {
        self.changelog_generation += 1;
        self.changelog = ChangelogState::Hidden;
        cx.notify();
    }

    fn confirm_install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.settings.snapshot().language.resolve();
        let answer = window.prompt(
            PromptLevel::Warning,
            tr(lang, "Restart to install the update?", "立即重启并安装更新？"),
            Some(tr(lang,
                "Restarting closes all connections and interrupts file transfers and commands. Save all edits before continuing. You can cancel and install automatically on the next launch.",
                "重启将关闭所有连接，中断文件传输及正在运行的命令。请先保存所有编辑内容。取消后可在下次启动时自动安装。")),
            &[tr(lang, "Cancel", "取消"), tr(lang, "Restart and Update", "重启更新")], cx,
        );
        cx.spawn(async move |panel, cx| {
            if answer.await.ok() == Some(1) {
                let _ = panel.update(cx, |panel, cx| panel.install(cx));
            }
        })
        .detach();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Downloaded(_)) {
            return;
        }
        let State::Downloaded(package) = std::mem::replace(&mut self.state, State::Installing)
        else {
            return;
        };
        let task = self.runtime.spawn_blocking(move || package.install());
        cx.spawn(async move |panel, cx| {
            let result = task.await;
            let _ = panel.update(cx, |panel, cx| {
                match result {
                    Ok(Ok(())) => cx.quit(),
                    Ok(Err(error)) => panel.state = State::Failed(error.to_string()),
                    Err(error) => panel.state = State::Failed(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for UpdatePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = self.settings.snapshot();
        let lang = settings.language.resolve();
        let palette = UiSemanticPalette::current(cx);
        let is_narrow = f32::from(window.viewport_size().width) < 810.0;
        let section = v_flex().w_full().min_w_0().child(setting_group_title(
            tr(lang, "Software Updates", "软件更新"),
            &palette,
        ));
        if let Some(error) = &self.config_error {
            return section.child(
                inset_group_card(&palette).child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .px(palette.style.inset_row_px())
                        .py(palette.style.inset_row_py())
                        .gap(px(SPACE_2))
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap(px(SPACE_2))
                                .child(
                                    div()
                                        .text_size(palette.font_item())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(tr(lang, "Signed Update Feed", "签名更新源")),
                                )
                                .child(status_chip(
                                    tr(lang, "Unavailable", "不可用"),
                                    StatusChip::Neutral,
                                    &palette,
                                )),
                        )
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(palette.text_muted)
                                .child(if lang.is_zh() && self.updater.is_none() {
                                    "此本地构建未配置签名更新源。".into()
                                } else {
                                    error.clone()
                                }),
                        ),
                ),
            );
        }

        let can_mirror = self
            .updater
            .as_ref()
            .is_some_and(|updater| updater.mirror_available());
        let checking = matches!(self.state, State::Checking);
        let busy = matches!(
            self.state,
            State::Restoring
                | State::Checking
                | State::Downloading
                | State::Downloaded(_)
                | State::Installing
        );
        let is_failed = matches!(self.state, State::Failed(_));
        let changelog_loading = matches!(self.changelog, ChangelogState::Loading);
        let actions = h_flex()
            .flex_wrap()
            .gap(px(SPACE_2))
            .items_center()
            .child(
                Button::new("update-changelog")
                    .small()
                    .outline()
                    .loading(changelog_loading)
                    .disabled(changelog_loading)
                    .label(tr(lang, "Changelog", "更新日志"))
                    .on_click(cx.listener(|panel, _, _, cx| panel.load_changelog(cx))),
            )
            .child(
                Button::new("check-for-updates")
                    .small()
                    .outline()
                    .loading(checking)
                    .disabled(busy)
                    .label(tr(lang, "Check for Updates", "检查更新"))
                    .on_click(cx.listener(|panel, _, _, cx| panel.check(cx))),
            );
        let (actions, state_chip, status) = match &self.state {
            State::Restoring | State::Installing => (
                actions,
                status_chip(
                    tr(lang, "Preparing…", "准备中…"),
                    StatusChip::Accent,
                    &palette,
                ),
                Some(tr(lang, "Verifying the saved update…", "正在校验已保存的更新…").into()),
            ),
            State::Idle => (
                actions,
                status_chip(tr(lang, "Ready", "就绪"), StatusChip::Neutral, &palette),
                None,
            ),
            State::Checking => (
                actions,
                status_chip(
                    tr(lang, "Checking…", "正在检查…"),
                    StatusChip::Accent,
                    &palette,
                ),
                Some(
                    tr(
                        lang,
                        "Checking for signed releases…",
                        "正在检查签名发布版本…",
                    )
                    .into(),
                ),
            ),
            State::Current => (
                actions,
                status_chip(tr(lang, "Up to Date", "已是最新"), StatusChip::Ok, &palette),
                None,
            ),
            State::Available(release) => (
                actions.child(
                    Button::new("update-download")
                        .small()
                        .primary()
                        .label(tr(lang, "Download Update", "下载更新"))
                        .on_click(cx.listener(|panel, _, _, cx| panel.download(cx))),
                ),
                status_chip(
                    format!("v{}", release.version),
                    StatusChip::Accent,
                    &palette,
                ),
                Some(format!("v{}\n{}", release.version, release.notes)),
            ),
            State::Downloading => (
                actions
                    .child(
                        Button::new("update-download")
                            .small()
                            .primary()
                            .loading(true)
                            .disabled(true)
                            .label(tr(lang, "Downloading…", "下载中…")),
                    )
                    .child(
                        Button::new("update-cancel-download")
                            .small()
                            .outline()
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(cx.listener(|panel, _, _, cx| {
                                if let Some(task) = panel.download_abort.take() {
                                    task.abort();
                                }
                                panel.generation += 1;
                                panel.state = State::Idle;
                                cx.notify();
                            })),
                    ),
                status_chip(
                    tr(lang, "Downloading…", "下载中…"),
                    StatusChip::Accent,
                    &palette,
                ),
                Some(if self.progress.total == 0 {
                    tr(lang, "Preparing download…", "正在准备下载…").into()
                } else {
                    format!(
                        "{} {:.0}% · {:.1} / {:.1} MiB",
                        tr(lang, "Downloading and verifying", "下载并校验中"),
                        self.progress.downloaded as f64 * 100.0 / self.progress.total as f64,
                        self.progress.downloaded as f64 / 1048576.0,
                        self.progress.total as f64 / 1048576.0
                    )
                }),
            ),
            State::Downloaded(package) => (
                actions.child(
                    Button::new("update-install")
                        .small()
                        .primary()
                        .label(tr(lang, "Install and Restart", "安装重启"))
                        .on_click(
                            cx.listener(|panel, _, window, cx| panel.confirm_install(window, cx)),
                        ),
                ),
                status_chip(format!("v{}", package.version), StatusChip::Ok, &palette),
                Some(format!(
                    "{} v{}",
                    tr(
                        lang,
                        "Verified update · Installs on next launch",
                        "已校验更新 · 下次启动时自动安装"
                    ),
                    package.version
                )),
            ),
            State::Failed(error) => (
                actions,
                status_chip(tr(lang, "Failed", "失败"), StatusChip::Error, &palette),
                Some(localize_update_error(error, lang)),
            ),
        };

        let card = inset_group_card(&palette)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(palette.style.inset_row_px())
                    .py(palette.style.inset_row_py())
                    .child(setting_row(
                        tr(lang, "Check Automatically", "自动检查更新"),
                        "",
                        &palette,
                        false,
                        small_switch("auto-update")
                            .checked(settings.update_auto_check)
                            .on_click(cx.listener(|panel, enabled: &bool, _, cx| {
                                if let Err(error) = panel.settings.update(|settings| {
                                    settings.update_auto_check = *enabled;
                                    if !*enabled {
                                        settings.update_auto_download = false;
                                    }
                                })
                                {
                                    panel.state = State::Failed(error.to_string());
                                }
                                cx.notify();
                            })),
                    )),
            )
            .child(inset_group_divider(&palette))
            .child(div().w_full().min_w_0().px(palette.style.inset_row_px()).py(palette.style.inset_row_py())
                .child(setting_row(
                    tr(lang, "Download Automatically", "自动下载更新"),
                    if settings.update_auto_check {
                        tr(lang, "Verified updates install on the next launch. The app never restarts automatically.", "校验通过后将在下次启动时安装，不会自动重启应用。")
                    } else {
                        tr(lang, "Turn on automatic update checks first.", "请先开启“自动检查更新”。")
                    },
                    &palette, is_narrow,
                    small_switch("auto-download-update")
                        .checked(settings.update_auto_check && settings.update_auto_download)
                        .disabled(!settings.update_auto_check)
                        .on_click(cx.listener(|panel, enabled: &bool, _, cx| {
                            if !panel.settings.snapshot().update_auto_check {
                                cx.notify();
                                return;
                            }
                            if let Err(error) = panel.settings.update(|settings| settings.update_auto_download = *enabled) {
                                panel.state = State::Failed(error.to_string());
                            } else if *enabled && matches!(panel.state, State::Available(_)) {
                                panel.download(cx);
                            }
                            cx.notify();
                        })),
                )))
            .when(can_mirror, |card| {
                card.child(inset_group_divider(&palette)).child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px(palette.style.inset_row_px())
                        .py(palette.style.inset_row_py())
                        .child(setting_row(
                            tr(lang, "Update Source", "更新源"),
                            "",
                            &palette,
                            is_narrow,
                            segmented_shell(&palette).children(
                                [
                                    (false, tr(lang, "Official", "官方源")),
                                    (true, tr(lang, "Mirror", "国内镜像")),
                                ]
                                .map(|(mirror, label)| {
                                    let opt = segmented_option_with_state(
                                        ("update-source", usize::from(mirror)),
                                        label,
                                        mirror == settings.update_prefer_mirror,
                                        busy,
                                        &palette,
                                    );
                                    if busy {
                                        opt
                                    } else {
                                        opt.on_click(cx.listener(move |panel, _, _, cx| {
                                            if let Err(error) = panel.settings.update(|settings| {
                                                settings.update_prefer_mirror = mirror
                                            }) {
                                                panel.state = State::Failed(error.to_string());
                                            } else if matches!(panel.state, State::Available(_)) {
                                                panel.state = State::Idle;
                                            }
                                            cx.notify();
                                        }))
                                    }
                                }),
                            ),
                        )),
                )
            })
            .child(inset_group_divider(&palette))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .px(palette.style.inset_row_px())
                    .py(palette.style.inset_row_py())
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(SPACE_2))
                            .child(state_chip.id("update-state-chip").test_support())
                            .child(actions),
                    )
                    .when_some(status, |box_el, status| {
                        box_el.child(
                            v_flex()
                                .id("update-notes")
                                .w_full()
                                .min_w_0()
                                .max_h(px(180.0))
                                .overflow_y_scroll()
                                .p(px(SPACE_2))
                                .rounded(palette.radius_control())
                                .bg(if is_failed {
                                    palette.danger_bg
                                } else {
                                    palette.bg_2
                                })
                                .border_1()
                                .border_color(if is_failed {
                                    palette.danger_dot.opacity(0.45)
                                } else {
                                    palette.border_hairline
                                })
                                .text_size(palette.font_caption())
                                .text_color(if is_failed {
                                    palette.danger_fg
                                } else {
                                    palette.text_secondary
                                })
                                .child(status)
                                .smooth_y_scroll("update-notes"),
                        )
                    })
                    .when(!matches!(self.changelog, ChangelogState::Hidden), |box_el| {
                        box_el.child(
                            v_flex()
                                .id("update-changelog-panel")
                                .test_support()
                                .w_full()
                                .min_w_0()
                                .gap(px(SPACE_2))
                                .p(px(SPACE_2))
                                .rounded(palette.radius_control())
                                .bg(palette.bg_2)
                                .border_1()
                                .border_color(palette.border_hairline)
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .items_center()
                                        .gap(px(SPACE_2))
                                        .child(
                                            div()
                                                .text_size(palette.font_caption())
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(tr(lang, "Changelog", "更新日志")),
                                        )
                                        .when_some(
                                            match &self.changelog {
                                                ChangelogState::Loaded { version, .. } => {
                                                    Some(version.clone())
                                                }
                                                _ => None,
                                            },
                                            |row, version| {
                                                row.child(status_chip(
                                                    format!("v{version}"),
                                                    StatusChip::Accent,
                                                    &palette,
                                                ))
                                            },
                                        )
                                        .child(div().flex_1())
                                        .child(
                                            Button::new("update-changelog-close")
                                                .small()
                                                .ghost()
                                                .label(tr(lang, "Close", "关闭"))
                                                .on_click(cx.listener(|panel, _, _, cx| {
                                                    panel.close_changelog(cx)
                                                })),
                                        ),
                                )
                                .child(match &self.changelog {
                                    ChangelogState::Hidden => div().into_any_element(),
                                    ChangelogState::Loading => div()
                                        .text_size(palette.font_caption())
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            lang,
                                            "Fetching the latest release notes…",
                                            "正在获取最新版本的更新日志…",
                                        ))
                                        .into_any_element(),
                                    ChangelogState::Failed(error) => div()
                                        .w_full()
                                        .min_w_0()
                                        .text_size(palette.font_caption())
                                        .text_color(palette.danger_fg)
                                        .child(localize_update_error(error, lang))
                                        .into_any_element(),
                                    ChangelogState::Loaded { notes, .. } => {
                                        let notes = notes.trim();
                                        if notes.is_empty() {
                                            div()
                                                .text_size(palette.font_caption())
                                                .text_color(palette.text_muted)
                                                .child(tr(
                                                    lang,
                                                    "No release notes are available for this version.",
                                                    "该版本暂未提供更新日志。",
                                                ))
                                                .into_any_element()
                                        } else {
                                            v_flex()
                                                .id("update-changelog-notes")
                                                .test_support()
                                                .w_full()
                                                .min_w_0()
                                                .max_h(px(320.0))
                                                .overflow_y_scroll()
                                                .child(release_notes_markdown(
                                                    "update-changelog-markdown",
                                                    notes,
                                                    &palette,
                                                ))
                                                .into_any_element()
                                        }
                                    }
                                }),
                        )
                    }),
            );
        section.child(card)
    }
}

fn release_notes_markdown(id: &'static str, notes: &str, palette: &UiSemanticPalette) -> TextView {
    let fg = palette.text_primary;
    let muted = palette.text_muted;
    let accent = palette.accent_ink(palette.canvas);
    let border = palette.border_hairline;
    let code_bg = palette.bg_4;
    let is_dark = palette.is_dark;
    let h1_size = palette.font_subtitle();
    let h2_size = palette.font_body();
    let h3_size = palette.font_item();
    TextView::markdown(id, notes.replace("![", "["))
        .selectable(true)
        .style(
            TextViewStyle::default()
                .with_foreground(fg)
                .with_muted_foreground(muted)
                .with_link(accent)
                .with_border(border)
                .with_code_background(code_bg)
                .with_inline_code(HighlightStyle {
                    color: Some(fg),
                    background_color: Some(code_bg),
                    ..Default::default()
                })
                .with_dark(is_dark)
                .with_paragraph_gap(rems(0.45))
                .with_heading(move |level| {
                    StyleRefinement::default()
                        .text_color(fg)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(match level {
                            1 => h1_size,
                            2 => h2_size,
                            _ => h3_size,
                        })
                }),
        )
        .text_size(palette.font_item())
        .line_height(palette.style.line_height(18.5))
        .markdown_raw_html(false)
        .link(|_, _| None)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Bounds, TestAppContext, WindowBounds, px, size};
    use parking_lot::RwLock;
    use pipit_core::{SessionRegistry, SettingsStore};
    use pipit_updater::DownloadProgress;
    use pipit_vault::VaultService;

    use super::{ChangelogState, State, UpdatePanel, UpdatePanelGlobal};
    use crate::settings_window::SettingsSection;
    use crate::shell::{ActiveWorkspaceView, AppShell};
    use crate::themes::ThemeRegistry;

    #[gpui_kit::test]
    fn titlebar_update_notice_follows_state_and_opens_update_settings(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| settings.update_auto_check = true)
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let panel = cx.new(|_| UpdatePanel {
            settings: settings.clone(),
            runtime: runtime.handle().clone(),
            updater: None,
            state: State::Idle,
            config_error: None,
            last_check: None,
            progress: DownloadProgress::default(),
            failures: 0,
            download_abort: None,
            generation: 0,
            changelog: ChangelogState::Hidden,
            changelog_generation: 0,
        });
        cx.update(|cx| cx.set_global(UpdatePanelGlobal(panel.clone())));
        let (handle, shell) = cx.update(|cx| {
            let mut options = gpui_kit::component::TitleBar::window_options();
            options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1000.0), px(720.0)),
                cx,
            )));
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault.clone(),
                        settings.clone(),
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
            assert!(window.try_find("titlebar-software-update").is_none());
        })
        .unwrap();

        panel.update(cx, |panel, cx| {
            panel.state = State::Downloading;
            cx.notify();
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let assistant = window.find("titlebar-ai-assistant");
            let notice = window.find("titlebar-software-update");
            assert!(notice.visible());
            assert!(notice.bounds().left() >= assistant.bounds().right());
            assert!(notice.bounds().right() <= window.viewport_size().width);
            window.click("titlebar-software-update", cx);
            window.render_frame(cx);
            let shell = shell.read(cx);
            assert_eq!(shell.active_view, ActiveWorkspaceView::Settings);
            assert_eq!(
                shell.settings_tab.as_ref().unwrap().read(cx).active_section,
                SettingsSection::About,
            );
        })
        .unwrap();

        settings
            .update(|settings| settings.update_auto_check = false)
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("titlebar-software-update").is_none());
        })
        .unwrap();

        settings
            .update(|settings| settings.update_auto_check = true)
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("titlebar-software-update").visible());
        })
        .unwrap();
        panel.update(cx, |panel, cx| {
            panel.state = State::Failed("offline".into());
            cx.notify();
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("titlebar-software-update").is_none());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn auto_download_requires_auto_check_and_current_version_hides_status_hint(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.language = pipit_core::AppLanguage::ZhCn;
                settings.update_auto_check = true;
                settings.update_auto_download = false;
            })
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, panel) = cx.update(|cx| {
            let options = gpui_kit::WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(900.0), px(900.0)),
                    cx,
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |_, cx| {
                cx.new(|_| UpdatePanel {
                    settings: settings.clone(),
                    runtime: runtime.handle().clone(),
                    updater: None,
                    state: State::Idle,
                    config_error: None,
                    last_check: None,
                    progress: DownloadProgress::default(),
                    failures: 0,
                    download_abort: None,
                    generation: 0,
                    changelog: ChangelogState::Hidden,
                    changelog_generation: 0,
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("auto-update").checked(), Some(true));
            assert_eq!(window.find("auto-download-update").checked(), Some(false));
            assert_ne!(window.find("auto-download-update").disabled(), Some(true));

            window.click("auto-update", cx);
            window.render_frame(cx);
            assert!(!settings.snapshot().update_auto_check);
            assert!(!settings.snapshot().update_auto_download);
            assert_eq!(window.find("auto-download-update").checked(), Some(false));
            assert_eq!(window.find("auto-download-update").disabled(), Some(true));

            window.click("auto-download-update", cx);
            window.render_frame(cx);
            assert!(!settings.snapshot().update_auto_download);

            window.click("auto-update", cx);
            window.render_frame(cx);
            assert!(settings.snapshot().update_auto_check);
            assert!(!settings.snapshot().update_auto_download);
            assert_ne!(window.find("auto-download-update").disabled(), Some(true));
            assert_eq!(window.find("auto-download-update").checked(), Some(false));

            window.click("auto-download-update", cx);
            window.render_frame(cx);
            assert!(settings.snapshot().update_auto_download);
            assert_eq!(window.find("auto-download-update").checked(), Some(true));

            window.click("auto-update", cx);
            window.render_frame(cx);
            assert!(!settings.snapshot().update_auto_check);
            assert!(!settings.snapshot().update_auto_download);
            assert_eq!(window.find("auto-download-update").checked(), Some(false));
            assert_eq!(window.find("auto-download-update").disabled(), Some(true));

            panel.update(cx, |panel, cx| {
                panel.state = State::Current;
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("update-notes").is_none());
            panel.update(cx, |panel, cx| {
                panel.state = State::Failed("offline".into());
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("update-notes").is_some());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn update_actions_align_right_with_changelog_before_check(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| settings.language = pipit_core::AppLanguage::ZhCn)
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, panel) = cx.update(|cx| {
            let options = gpui_kit::WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(900.0), px(900.0)),
                    cx,
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |_, cx| {
                cx.new(|_| UpdatePanel {
                    settings: settings.clone(),
                    runtime: runtime.handle().clone(),
                    updater: None,
                    state: State::Current,
                    config_error: None,
                    last_check: None,
                    progress: DownloadProgress::default(),
                    failures: 0,
                    download_abort: None,
                    generation: 0,
                    changelog: ChangelogState::Hidden,
                    changelog_generation: 0,
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let chip = window.find("update-state-chip");
            let changelog = window.find("update-changelog");
            let check = window.find("check-for-updates");
            assert!(chip.visible());
            assert!(changelog.visible());
            assert!(check.visible());
            assert!(chip.bounds().right() <= changelog.bounds().left());
            assert!(changelog.bounds().right() <= check.bounds().left());
            assert!(check.bounds().right() > window.viewport_size().width * 0.7);
            assert!(window.try_find("update-changelog-panel").is_none());

            panel.update(cx, |panel, cx| {
                panel.changelog = ChangelogState::Loading;
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find("update-changelog-panel").visible());
            assert_eq!(window.find("update-changelog").disabled(), Some(true));

            panel.update(cx, |panel, cx| {
                panel.changelog = ChangelogState::Loaded {
                    version: "0.5.6".into(),
                    notes: "## 新功能\n\n- 修复若干问题".into(),
                };
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find("update-changelog-panel").visible());
            assert!(window.find("update-changelog-notes").visible());
            assert_ne!(window.find("update-changelog").disabled(), Some(true));

            window.click("update-changelog-close", cx);
            window.render_frame(cx);
            assert!(window.try_find("update-changelog-panel").is_none());

            panel.update(cx, |panel, cx| {
                panel.changelog = ChangelogState::Failed("offline".into());
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find("update-changelog-panel").visible());
            window.remove_window();
        })
        .unwrap();
    }
}
