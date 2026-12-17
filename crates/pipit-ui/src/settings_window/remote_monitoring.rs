use gpui_kit::component::v_flex;
use gpui_kit::*;

use super::SettingsWindow;
use super::search::SettingItem;
use crate::i18n::tr;
use crate::ui_kit::{
    inset_group_card, inset_group_divider, segmented_option, segmented_shell, setting_group_title,
};
use crate::ui_theme::UiSemanticPalette;

impl SettingsWindow {
    /// Embedded inside `SSH, SFTP & Monitoring` so remote telemetry polling shares the SSH pane.
    pub(super) fn render_remote_monitoring_card(
        &self,
        is_narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let settings = &self.settings.remote_monitoring;
        let rows = [
            (
                SettingItem::MonitorMetricsInterval,
                "",
                settings.metrics_secs,
            ),
            (
                SettingItem::MonitorContainersInterval,
                "",
                settings.containers_secs,
            ),
            (
                SettingItem::MonitorProcessesInterval,
                "",
                settings.processes_secs,
            ),
            (
                SettingItem::MonitorAcceleratorsInterval,
                "",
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
                is_narrow,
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
            .child(setting_group_title(
                tr(lang, "Remote Monitoring Polling", "远程监控采样频率"),
                &palette,
            ))
            .child(card)
    }
}
