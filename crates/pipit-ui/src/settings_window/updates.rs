use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{ResolvedLanguage, SettingsStore};
use pipit_updater::{AvailableRelease, PendingUpdate, Updater};
use tokio::runtime::Handle;

use crate::design_tokens::SPACE_2;
use crate::i18n::tr;
use crate::ui_kit::{
    StatusChip, inset_group_card, inset_group_divider, segmented_option_with_state,
    segmented_shell, setting_group_title, setting_row, small_switch, status_chip,
};
use crate::ui_theme::UiSemanticPalette;

const AUTO_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);

enum State {
    Idle,
    Checking,
    Current,
    Available(AvailableRelease),
    Downloading,
    Downloaded(PendingUpdate),
    Failed(String),
}

pub(super) struct UpdatePanel {
    settings: Arc<SettingsStore>,
    runtime: Handle,
    updater: Option<Arc<Updater>>,
    state: State,
    config_error: Option<String>,
    last_check: Option<Instant>,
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
    } else if lower.contains("manifest is invalid") || lower.contains("does not include this platform") {
        "更新清单无效，或当前版本未包含此平台的安装包。".into()
    } else if lower.contains("signature") || lower.contains("verify") {
        "更新包签名校验失败，已中止安装。".into()
    } else if lower.contains("sha-256") || lower.contains("integrity") || lower.contains("size does not match") {
        "更新包完整性校验失败，已中止安装。".into()
    } else if lower.contains("release has changed") {
        "远程发布版本已变更，请重新检查更新。".into()
    } else if lower.contains("could not be prepared") {
        "新版本安装包准备失败，请稍后重试。".into()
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
        });
        cx.set_global(UpdatePanelGlobal(panel.clone()));
        if has_updater {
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
                                .is_none_or(|last| last.elapsed() >= AUTO_INTERVAL)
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

    fn check(&mut self, cx: &mut Context<Self>) {
        let Some(updater) = self.updater.clone() else {
            return;
        };
        if matches!(
            self.state,
            State::Checking | State::Downloading | State::Downloaded(_)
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
        self.state = State::Downloading;
        let task = self
            .runtime
            .spawn(async move { updater.download(&release).await });
        cx.spawn(async move |panel, cx| {
            let next = match task.await {
                Ok(Ok(package)) => State::Downloaded(package),
                Ok(Err(error)) => State::Failed(error.to_string()),
                Err(error) => State::Failed(error.to_string()),
            };
            let _ = panel.update(cx, |panel, cx| {
                panel.state = next;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Downloaded(_)) {
            return;
        }
        let State::Downloaded(package) = std::mem::replace(&mut self.state, State::Idle) else {
            return;
        };
        match package.install() {
            Ok(()) => cx.quit(),
            Err(error) => self.state = State::Failed(error.to_string()),
        }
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
            State::Checking | State::Downloading | State::Downloaded(_)
        );
        let is_failed = matches!(self.state, State::Failed(_));
        let actions = h_flex().flex_wrap().gap(px(SPACE_2)).items_center().child(
            Button::new("check-for-updates")
                .small()
                .outline()
                .loading(checking)
                .disabled(busy)
                .label(tr(lang, "Check for Updates", "检查更新"))
                .on_click(cx.listener(|panel, _, _, cx| panel.check(cx))),
        );
        let (actions, state_chip, status) = match &self.state {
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
                Some(tr(lang, "This version is up to date.", "当前已是最新版本。").into()),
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
                actions.child(
                    Button::new("update-download")
                        .small()
                        .primary()
                        .loading(true)
                        .disabled(true)
                        .label(tr(lang, "Downloading…", "下载中…")),
                ),
                status_chip(
                    tr(lang, "Downloading…", "下载中…"),
                    StatusChip::Accent,
                    &palette,
                ),
                Some(
                    tr(
                        lang,
                        "Downloading and verifying the signed update. Exact percentage progress is unavailable.",
                        "正在下载并校验签名更新，当前无法获取精确百分比。",
                    )
                    .into(),
                ),
            ),
            State::Downloaded(package) => (
                actions.child(
                    Button::new("update-install")
                        .small()
                        .primary()
                        .label(tr(lang, "Install and Restart", "安装重启"))
                        .on_click(cx.listener(|panel, _, _, cx| panel.install(cx))),
                ),
                status_chip(format!("v{}", package.version), StatusChip::Ok, &palette),
                Some(format!(
                    "{} v{}",
                    tr(lang, "Verified update", "已校验更新"),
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
                                if let Err(error) = panel
                                    .settings
                                    .update(|settings| settings.update_auto_check = *enabled)
                                {
                                    panel.state = State::Failed(error.to_string());
                                }
                                cx.notify();
                            })),
                    )),
            )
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
                            .child(actions)
                            .child(state_chip),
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
                                .child(status),
                        )
                    }),
            );
        section.child(card)
    }
}
