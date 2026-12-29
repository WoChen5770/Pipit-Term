use gpui_kit::component::v_flex;
use gpui_kit::*;

use super::SettingsWindow;
use super::panes::section_header;
use super::search::SettingItem;
use crate::i18n::tr;
use crate::ui_kit::{
    inset_group_card, inset_group_divider, segmented_option, segmented_shell, setting_group_title,
};
use crate::ui_theme::UiSemanticPalette;

impl SettingsWindow {
    /// Dedicated `Remote Monitoring` section under `Connections` for telemetry polling intervals.
    pub(super) fn render_remote_monitoring(
        &self,
        stacked: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let settings = &self.settings.remote_monitoring;
        let rows = [
            (
                SettingItem::MonitorMetricsInterval,
                tr(
                    lang,
                    "Host resource overview refresh interval.",
                    "主机资源概览刷新频率。",
                ),
                settings.metrics_secs,
            ),
            (
                SettingItem::MonitorContainersInterval,
                tr(
                    lang,
                    "Docker / Podman container status refresh interval.",
                    "Docker / Podman 容器状态刷新频率。",
                ),
                settings.containers_secs,
            ),
            (
                SettingItem::MonitorProcessesInterval,
                tr(
                    lang,
                    "Process list and listening sockets refresh interval.",
                    "进程列表与监听端口刷新频率。",
                ),
                settings.processes_secs,
            ),
            (
                SettingItem::MonitorAcceleratorsInterval,
                tr(
                    lang,
                    "GPU and NPU telemetry refresh interval.",
                    "显卡与加速器遥测刷新频率。",
                ),
                settings.accelerators_secs,
            ),
        ];

        let mut card = inset_group_card(&palette);
        for (index, (item, desc, current)) in rows.into_iter().enumerate() {
            if index > 0 {
                card = card.child(inset_group_divider(&palette));
            }
            card = card.child(self.searchable_inset_row(
                item,
                desc,
                &palette,
                stacked,
                segmented_shell(&palette).children([1_u64, 3, 5, 10, 30, 60].map(|secs| {
                    let active = current == secs;
                    segmented_option(
                        ("remote-interval", index * 100 + secs as usize),
                        format!("{secs}s"),
                        active,
                        &palette,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.mutate_settings(cx, |s| match index {
                            0 => s.remote_monitoring.metrics_secs = secs,
                            1 => s.remote_monitoring.containers_secs = secs,
                            2 => s.remote_monitoring.processes_secs = secs,
                            _ => s.remote_monitoring.accelerators_secs = secs,
                        });
                    }))
                })),
            ));
        }

        v_flex()
            .w_full()
            .min_w_0()
            .gap(palette.style.section_gap())
            .child(section_header(
                tr(lang, "Remote Monitoring", "远程监控"),
                tr(
                    lang,
                    "Polling intervals for remote host metrics, containers, processes, and accelerators.",
                    "远程主机的系统资源、容器、进程与显卡监控采样频率。",
                ),
                &palette,
            ))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Polling Intervals", "采样频率"),
                        &palette,
                    ))
                    .child(card),
            )
    }
}
