use std::{collections::HashSet, sync::Arc, time::Duration};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{HostProfile, ProtocolConfig, ResolvedLanguage};
use pipit_remote_ops::{Accelerator, HostProbeKey, OneShotSnapshot};
use pipit_transport::{HostMetricSample, MonitorStatus, RttProbeResult, SshConnectOptions};
use pipit_ui_controls::Button;
use uuid::Uuid;

use crate::actions::ui_mono_font;
use crate::design_tokens::{
    HOST_CARD_METER_HEIGHT_PX, HOST_CARD_METRICS_HEIGHT_PX, HOST_LIST_METER_SEGMENT_HEIGHT_PX,
    HOST_LIST_METER_SEGMENT_WIDTH_PX, HOST_METRIC_COLUMN_WIDTHS_PX, HOST_METRIC_LINE_HEIGHT_PX,
    SPACE_1, SPACE_2, SPACE_3,
};
use crate::i18n::tr;
use crate::ui_theme::UiSemanticPalette;
use crate::vault_bridge::VaultHostKeyStore;

use super::{AppShell, ShellAsyncMessage, drawers::RightRailTool, home_page::HostSortColumn};

const HOST_LIST_METRICS_HEIGHT_PX: f32 = 36.0;
const HOST_LIST_NETWORK_LINE_HEIGHT_PX: f32 = 15.0;
const HOST_CARD_NETWORK_LINE_HEIGHT_PX: f32 = 16.0;
const HOST_CARD_TICK_COUNT: usize = 10;
const HOST_LIST_METER_SEGMENT_COUNT: usize = 5;
const HOST_LIST_METER_SEGMENT_GAP_PX: f32 = 3.0;

fn resource_segment_levels(value: f32) -> [f32; HOST_LIST_METER_SEGMENT_COUNT] {
    let filled = valid_metric_value(value).unwrap_or_default().min(100.0) / 20.0;
    std::array::from_fn(|index| (filled - index as f32).clamp(0.0, 1.0))
}

fn render_resource_meter(
    key: Uuid,
    metric_index: usize,
    value: f32,
    palette: &UiSemanticPalette,
) -> impl IntoElement {
    let levels = resource_segment_levels(value);
    let current = levels.iter().rposition(|level| *level > 0.0);
    let fill_color = MetricTone::percentage(value).fill(palette);
    let track_color = palette
        .card
        .blend(
            palette
                .border_subtle
                .opacity(if palette.is_dark { 0.65 } else { 0.85 }),
        );
    let strength = 0.55 + 0.45 * (value / 100.0).clamp(0.0, 1.0);
    h_flex()
        .id(SharedString::from(format!(
            "host-metric-meter-{key}-{metric_index}"
        )))
        .w(px(HOST_LIST_METER_SEGMENT_COUNT as f32
            * HOST_LIST_METER_SEGMENT_WIDTH_PX
            + (HOST_LIST_METER_SEGMENT_COUNT - 1) as f32
                * HOST_LIST_METER_SEGMENT_GAP_PX))
        .h(px(HOST_LIST_METER_SEGMENT_HEIGHT_PX))
        .flex_shrink_0()
        .gap(px(HOST_LIST_METER_SEGMENT_GAP_PX))
        .aria_label(format!("{value:.0}%"))
        .children(levels.into_iter().enumerate().map(|(index, level)| {
            let intensity = strength;
            let fill_height = (HOST_LIST_METER_SEGMENT_HEIGHT_PX * level).max(1.2);
            let segment = v_flex()
                .id(SharedString::from(format!(
                    "host-metric-segment-{key}-{metric_index}-{index}"
                )))
                .w(px(HOST_LIST_METER_SEGMENT_WIDTH_PX))
                .h(px(HOST_LIST_METER_SEGMENT_HEIGHT_PX))
                .flex_shrink_0()
                .justify_end()
                .rounded(px(HOST_LIST_METER_SEGMENT_WIDTH_PX / 2.0))
                .bg(track_color)
                .when(level > 0.0, |segment| {
                    segment.child(
                        div()
                            .id(SharedString::from(format!(
                                "host-metric-segment-fill-{key}-{metric_index}-{index}"
                            )))
                            .w_full()
                            .h(px(fill_height))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(fill_color.opacity(intensity))
                            .test_support(),
                    )
                })
                .when(current == Some(index), |segment| {
                    segment.shadow(vec![
                        BoxShadow::new(px(0.0), px(0.0), fill_color.opacity(intensity * 0.18))
                            .blur_radius(px(3.0))
                            .spread_radius(px(0.5)),
                    ])
                })
                .aria_label(format!("{:.0}%", level * 20.0))
                .test_support();
            segment.into_any_element()
        }))
        .test_support()
}

fn tick_lit_count(value: Option<f32>, segments: usize) -> usize {
    match value.filter(|v| v.is_finite() && *v > 0.0) {
        Some(v) => (((v / 100.0) * segments as f32).round() as usize).clamp(1, segments),
        None => 0,
    }
}

fn render_segmented_ticks(
    id: SharedString,
    key: Uuid,
    metric_index: usize,
    value: Option<f32>,
    segments: usize,
    height_px: f32,
    gap_px: f32,
    radius_px: f32,
    palette: &UiSemanticPalette,
) -> impl IntoElement {
    let lit = tick_lit_count(value, segments);
    let fill_color = value
        .filter(|v| v.is_finite() && *v > 0.0)
        .map_or(palette.accent, |v| MetricTone::percentage(v).fill(palette));
    let off_color = palette
        .border_subtle
        .opacity(if palette.is_dark { 0.55 } else { 0.72 });
    h_flex()
        .id(id)
        .w_full()
        .h(px(height_px))
        .flex_shrink_0()
        .gap(px(gap_px))
        .aria_label(format!("{lit}/{segments}"))
        .children((0..segments).map(|index| {
            let active = index < lit;
            let segment = div()
                .flex_1()
                .h_full()
                .rounded(px(radius_px))
                .bg(if active { fill_color } else { off_color });
            if active {
                segment
                    .id(SharedString::from(format!(
                        "host-metric-meter-tick-{key}-{metric_index}-{index}"
                    )))
                    .test_support()
                    .into_any_element()
            } else {
                segment.into_any_element()
            }
        }))
        .test_support()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MetricTone {
    Muted,
    Regular,
    Success,
    Warning,
    Danger,
}

impl MetricTone {
    fn percentage(value: f32) -> Self {
        if value >= 90.0 {
            Self::Danger
        } else if value >= 75.0 {
            Self::Warning
        } else {
            Self::Regular
        }
    }

    fn foreground(self, palette: &UiSemanticPalette) -> Hsla {
        match self {
            Self::Muted => palette.text_muted,
            Self::Regular => palette.text_secondary,
            Self::Success => palette.success_fg,
            Self::Warning => palette.warning_fg,
            Self::Danger => palette.danger_fg,
        }
    }

    fn fill(self, palette: &UiSemanticPalette) -> Hsla {
        match self {
            Self::Warning => palette.warning_fg,
            Self::Danger => palette.danger_fg,
            _ => palette.accent,
        }
    }
}

fn rtt_signal_bars(result: Option<RttProbeResult>) -> usize {
    match result {
        Some(RttProbeResult::Reachable(duration)) => {
            let ms = duration.as_millis();
            if ms < 50 {
                4
            } else if ms < 150 {
                3
            } else if ms < 300 {
                2
            } else {
                1
            }
        }
        _ => 0,
    }
}

fn rtt_reading(result: Option<RttProbeResult>, lang: ResolvedLanguage) -> (String, MetricTone) {
    match result {
        Some(RttProbeResult::Reachable(duration)) => (
            if !duration.is_zero() && duration.as_millis() == 0 {
                "<1 ms".into()
            } else {
                format!("{} ms", duration.as_millis())
            },
            if duration >= Duration::from_millis(150) {
                MetricTone::Warning
            } else {
                MetricTone::Success
            },
        ),
        Some(RttProbeResult::Timeout) => (tr(lang, "Timeout", "超时").into(), MetricTone::Warning),
        Some(RttProbeResult::Unreachable) => {
            (tr(lang, "Unreachable", "不可达").into(), MetricTone::Danger)
        }
        Some(RttProbeResult::Indirect) => {
            (tr(lang, "Via jump", "经跳板").into(), MetricTone::Muted)
        }
        Some(RttProbeResult::Unsupported) => (tr(lang, "N/A", "不适用").into(), MetricTone::Muted),
        None => (tr(lang, "Checking…", "检测中").into(), MetricTone::Muted),
    }
}

fn valid_metric_value(value: f32) -> Option<f32> {
    (value.is_finite() && value >= 0.0).then(|| if value == 0.0 { 0.0 } else { value })
}

fn metric_sort_key(value: Option<f32>, descending: bool) -> (bool, u32) {
    match value.and_then(valid_metric_value) {
        Some(value) => (
            false,
            if descending {
                u32::MAX - value.to_bits()
            } else {
                value.to_bits()
            },
        ),
        None => (true, 0),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HostMetric {
    Rtt,
    Cpu,
    Memory,
    Disk,
    Load,
    Network,
    Accelerators,
}

impl HostMetric {
    const ALL: [Self; 7] = [
        Self::Rtt,
        Self::Cpu,
        Self::Memory,
        Self::Disk,
        Self::Load,
        Self::Network,
        Self::Accelerators,
    ];
    const LIST: &[Self] = Self::ALL.split_at(HOST_METRIC_COLUMN_WIDTHS_PX.len()).0;

    pub(super) fn label(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::Rtt => tr(lang, "RTT", "延迟"),
            Self::Cpu => "CPU",
            Self::Memory => tr(lang, "Memory", "内存"),
            Self::Disk => tr(lang, "Disk", "硬盘"),
            Self::Load => tr(lang, "Load 1m", "负载"),
            Self::Network => tr(lang, "Network", "网络"),
            Self::Accelerators => "GPU/NPU",
        }
    }

    fn sample(self, sample: &HostMetricSample, accelerators: &[Accelerator]) -> Option<f32> {
        let value = match self {
            Self::Rtt => None,
            Self::Cpu => sample.available.cpu.then_some(sample.cpu_percent),
            Self::Memory => (sample.available.memory && sample.mem_total_mib > 0)
                .then(|| 100.0 * sample.mem_used_mib as f32 / sample.mem_total_mib as f32),
            Self::Disk => sample.available.disk.then_some(sample.disk_used_percent),
            Self::Load => sample.available.load.then_some(sample.load_1m),
            Self::Network => sample.available.network.then(|| {
                sample
                    .net_rx_bytes_per_sec
                    .saturating_add(sample.net_tx_bytes_per_sec) as f32
            }),
            Self::Accelerators => accelerators
                .iter()
                .filter_map(|device| device.utilization)
                .filter(|value| value.is_finite() && *value >= 0.0)
                .max_by(f32::total_cmp),
        };
        value.and_then(valid_metric_value)
    }

    fn percentage(self) -> bool {
        matches!(
            self,
            Self::Cpu | Self::Memory | Self::Disk | Self::Accelerators
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TelemetryStateKind {
    Ready,
    Idle,
    Probing,
    RequiresSession,
    Unsupported,
    NonSsh,
    Error,
}

pub(super) struct HostTelemetry {
    sample: Option<HostMetricSample>,
    accelerators: Vec<Accelerator>,
    accelerator_absent: bool,

    kind: TelemetryStateKind,
    label: String,
    explanation: Option<String>,
    actionable: bool,
    show_status: bool,
    refresh_snapshot: bool,
}

impl HostTelemetry {
    fn new(label: impl Into<String>) -> Self {
        Self {
            sample: None,
            accelerators: Vec::new(),
            accelerator_absent: false,

            kind: TelemetryStateKind::Ready,
            label: label.into(),
            explanation: None,
            actionable: false,
            show_status: true,
            refresh_snapshot: false,
        }
    }

    fn from_snapshot(snapshot: OneShotSnapshot, lang: ResolvedLanguage) -> Self {
        let (kind, label, actionable, explanation) = match snapshot {
            OneShotSnapshot::Ready {
                sample,
                accelerators,
                ..
            } => {
                let mut metrics = Self::new("");
                metrics.sample = Some(sample);
                metrics.accelerator_absent = accelerators.is_empty();
                metrics.accelerators = accelerators;
                metrics.show_status = false;
                metrics.refresh_snapshot = true;
                if ![HostMetric::Cpu, HostMetric::Memory, HostMetric::Disk]
                    .into_iter()
                    .any(|metric| metrics.can_refresh_metric(metric))
                {
                    metrics.label = tr(lang, "Refresh metrics", "重新获取").into();
                    metrics.explanation = Some(tr(lang, "Click to refresh", "点击重新获取").into());
                    metrics.actionable = true;
                    metrics.show_status = true;
                }
                return metrics;
            }
            OneShotSnapshot::Idle => (
                TelemetryStateKind::Idle,
                tr(lang, "Get metrics", "获取指标"),
                true,
                Some(
                    tr(
                        lang,
                        "Fetch one verified SSH snapshot",
                        "通过已验证的 SSH 连接获取一次快照",
                    )
                    .into(),
                ),
            ),
            OneShotSnapshot::Probing => (
                TelemetryStateKind::Probing,
                tr(lang, "Sampling…", "采样中…"),
                false,
                Some(tr(lang, "Fetching verified snapshot…", "正在获取主机指标…").into()),
            ),
            OneShotSnapshot::RequiresSession => (
                TelemetryStateKind::RequiresSession,
                tr(lang, "Connect to inspect", "连接后查看"),
                false,
                Some(
                    tr(
                        lang,
                        "Connect to authenticate or verify the host key",
                        "请先连接并完成身份或主机指纹验证",
                    )
                    .into(),
                ),
            ),
            OneShotSnapshot::Unsupported => (
                TelemetryStateKind::Unsupported,
                tr(lang, "Unsupported", "不支持"),
                false,
                Some(
                    tr(
                        lang,
                        "System telemetry is unavailable on this host",
                        "此主机不支持系统遥测",
                    )
                    .into(),
                ),
            ),
            OneShotSnapshot::Error(error) => (
                TelemetryStateKind::Error,
                tr(lang, "Retry sample", "重试采样"),
                true,
                Some(error),
            ),
        };
        let mut metrics = Self::new(label);
        metrics.kind = kind;
        metrics.actionable = actionable;
        metrics.explanation = explanation;
        metrics
    }

    fn can_refresh_metric(&self, metric: HostMetric) -> bool {
        self.refresh_snapshot
            && matches!(
                metric,
                HostMetric::Cpu | HostMetric::Memory | HostMetric::Disk
            )
            && self
                .sample
                .as_ref()
                .and_then(|sample| metric.sample(sample, &self.accelerators))
                .is_some()
    }
}

fn monitor_status_label(
    lang: ResolvedLanguage,
    status: &MonitorStatus,
    has_sample: bool,
    sample_is_fresh: bool,
) -> Option<&'static str> {
    match status {
        MonitorStatus::Unsupported => Some(tr(lang, "Unsupported", "不支持")),
        MonitorStatus::Error(_) => Some(tr(lang, "Sample failed", "采样失败")),
        MonitorStatus::Polling if has_sample && sample_is_fresh => None,
        _ if has_sample => Some(tr(lang, "Stale", "已过期")),
        _ => Some(tr(lang, "Sampling…", "采样中…")),
    }
}

fn probe_key(host: &HostProfile) -> HostProbeKey {
    HostProbeKey {
        host_id: host.meta.id,
        target: (&host.protocol).into(),
    }
}

impl AppShell {
    pub(super) fn host_inventory_available(&self) -> bool {
        self.is_hosts_inventory() && self.workspace_ui_unlocked()
    }

    pub(super) fn sync_hosts_telemetry(&mut self, visible: bool, cx: &App) -> HashSet<Uuid> {
        if !visible || !self.host_inventory_available() || self.recent_page_visible() {
            self.host_telemetry_probes.cancel();
            return HashSet::new();
        }

        let hosts =
            self.home_gallery_hosts(self.home_group_filter, self.displayed_vault_status(), cx);
        let (_, projection) = self.home_inventory_projection(self.home_group_filter, &hosts, cx);
        let visible_hosts: Vec<_> = projection
            .visible_indices
            .iter()
            .filter_map(|&index| hosts.get(index))
            .collect();
        let tx = self.host_telemetry_tx.clone();
        self.host_telemetry_probes.reconcile_rtt(
            visible_hosts.iter().map(|host| probe_key(host)).collect(),
            &self.tokio_handle,
            move |_| {
                let _ = tx.try_send(ShellAsyncMessage::HostTelemetryChanged);
            },
        );
        let ssh_hosts: HashSet<_> = visible_hosts
            .into_iter()
            .filter(|host| matches!(host.protocol, ProtocolConfig::Ssh(_)))
            .map(|host| host.meta.id)
            .collect();
        self.host_telemetry_probes
            .retain_pending_snapshots(|key| ssh_hosts.contains(key));
        ssh_hosts
    }

    pub(super) fn host_telemetry(&self, host: &HostProfile) -> HostTelemetry {
        let lang = self.lang();
        if !matches!(host.protocol, ProtocolConfig::Ssh(_)) {
            let mut metrics =
                HostTelemetry::new(tr(lang, "SSH metrics only", "仅 SSH 支持资源监控"));
            metrics.kind = TelemetryStateKind::NonSsh;
            metrics.explanation = Some(
                tr(
                    lang,
                    "System metrics are available on supported SSH hosts",
                    "系统指标适用于受支持的 SSH 主机",
                )
                .into(),
            );
            return metrics;
        }
        if self.live_host_session(host.meta.id).is_some() {
            let mut metrics = HostTelemetry::new(tr(lang, "Sampling…", "采样中…"));
            metrics.kind = TelemetryStateKind::Probing;
            metrics.actionable = true;
            if let Some(mut view) = self
                .remote_views
                .monitors
                .view_for_host_profile(host.meta.id)
            {
                let freshness =
                    self.settings.remote_monitoring.metrics_interval() * 2 + Duration::from_secs(1);
                if let MonitorStatus::Error(error) = &view.status {
                    metrics.kind = TelemetryStateKind::Error;
                    metrics.explanation = Some(error.clone());
                } else if view.status == MonitorStatus::Unsupported {
                    metrics.kind = TelemetryStateKind::Unsupported;
                }
                if let Some(label) = monitor_status_label(
                    lang,
                    &view.status,
                    !view.samples.is_empty(),
                    view.last_sample
                        .is_some_and(|time| time.elapsed() <= freshness),
                ) {
                    metrics.label = label.into();
                } else {
                    metrics.kind = TelemetryStateKind::Ready;
                    metrics.show_status = false;
                }
                if view.status != MonitorStatus::Unsupported {
                    metrics.sample = view.samples.pop();
                    metrics.accelerators = view.accelerators;
                    metrics.accelerator_absent = view.no_accelerators;
                }
            }
            return metrics;
        }

        HostTelemetry::from_snapshot(self.host_telemetry_probes.snapshot(&host.meta.id), lang)
    }

    fn request_host_metric(
        &mut self,
        host: &HostProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.host_inventory_available()
            || !(host.meta.id.is_nil() || self.workspace_ui_unlocked())
        {
            return;
        }
        if let Some(session) = self.live_host_session(host.meta.id) {
            self.select_session_tab(session, window, cx);
            self.active_right_tool = Some(RightRailTool::Monitor);
            cx.notify();
            return;
        }
        let ProtocolConfig::Ssh(config) = &host.protocol else {
            return;
        };
        let key = host.meta.id;
        let Ok((config, route)) = self.resolve_ssh_route(config.clone()) else {
            self.host_telemetry_probes.require_session(key);
            cx.notify();
            return;
        };
        let options = SshConnectOptions {
            config,
            initial_size: Default::default(),
            host_key_store: Arc::new(VaultHostKeyStore::new(self.vault.clone())),
            host_key_cb: Arc::new(|_| Box::pin(async { pipit_core::HostKeyDecision::Reject })),
            auth_prompt_cb: None,
            check_openssh_known_hosts: true,
            shell_integration: false,
        };
        let tx = self.host_telemetry_tx.clone();
        self.host_telemetry_probes
            .probe_once(key, options, route, &self.tokio_handle, move || {
                let _ = tx.try_send(ShellAsyncMessage::HostTelemetryChanged);
            });
        cx.notify();
    }

    fn render_telemetry_status(
        &self,
        host: &HostProfile,
        metrics: &HostTelemetry,
        inline: bool,
        prominent: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let label = SharedString::from(metrics.label.clone());
        let explanation = metrics.explanation.clone().unwrap_or_else(|| {
            if metrics.actionable {
                tr(lang, "Open detailed monitoring", "打开详细监控").into()
            } else {
                metrics.label.clone()
            }
        });
        let explanation = if inline && explanation != metrics.label {
            format!("{label} · {explanation}")
        } else {
            explanation
        };
        let key = host.meta.id;
        let line_h = palette.style.line_height(HOST_METRIC_LINE_HEIGHT_PX);
        let element = if inline {
            h_flex()
                .flex_shrink_0()
                .h(line_h)
                .items_center()
                .justify_center()
                .child(if metrics.actionable {
                    Icon::new(IconName::RefreshCw).size(px(11.0))
                } else {
                    Icon::new(LucideIcon::CircleAlert).size(px(11.0))
                })
                .into_any_element()
        } else {
            h_flex()
                .min_w_0()
                .h(line_h)
                .items_center()
                .gap(px(5.0))
                .when(metrics.actionable, |row| {
                    row.child(
                        Icon::new(IconName::RefreshCw)
                            .size(px(11.0))
                            .flex_shrink_0(),
                    )
                })
                .when(!metrics.actionable, |row| {
                    let icon = match metrics.kind {
                        TelemetryStateKind::RequiresSession => LucideIcon::LockKeyhole,
                        TelemetryStateKind::Probing => LucideIcon::Activity,
                        _ => LucideIcon::Info,
                    };
                    row.child(Icon::new(icon).size(px(12.0)).flex_shrink_0())
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .line_height(line_h)
                        .text_size(palette.font_micro())
                        .when(prominent, |text| text.font_weight(FontWeight::MEDIUM))
                        .child(label.clone()),
                )
                .into_any_element()
        };
        if metrics.actionable {
            let host = host.clone();
            let is_error = metrics.kind == TelemetryStateKind::Error;
            let (bg, border, ink) = if is_error {
                (
                    palette.danger_bg,
                    palette.danger_fg.opacity(0.30),
                    palette.danger_fg,
                )
            } else if prominent {
                (
                    palette.card,
                    palette.accent_line,
                    palette.accent_ink(palette.card),
                )
            } else {
                (
                    palette.accent_soft,
                    transparent_black(),
                    palette.accent_ink(palette.card.blend(palette.accent_soft)),
                )
            };
            Button::new(SharedString::from(format!("host-telemetry-action-{key}")))
                .preserve_layout()
                .ghost()
                .xsmall()
                .h(if prominent { px(26.0) } else { px(18.0) })
                .max_w_full()
                .rounded(palette.radius_pill())
                .bg(bg)
                .border_1()
                .border_color(border)
                .px(px(if prominent { 11.0 } else { 7.0 }))
                .py_0()
                .justify_center()
                .text_color(ink)
                .when(prominent, |button| button.shadow_xs())
                .accessibility_label(label)
                .tooltip(explanation)
                .tab_stop(true)
                .child(element)
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.request_host_metric(&host, window, cx);
                }))
                .into_any_element()
        } else {
            div()
                .id(SharedString::from(format!("host-telemetry-state-{key}")))
                .flex()
                .items_center()
                .min_w_0()
                .h(line_h)
                .aria_label(label)
                .text_color(
                    if inline || metrics.kind == TelemetryStateKind::RequiresSession {
                        palette.warning_fg
                    } else {
                        palette.text_muted
                    },
                )
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(explanation.clone())
                        .build(window, cx)
                })
                .child(element)
                .test_support()
                .into_any_element()
        }
    }

    fn metric_reading(
        &self,
        host: &HostProfile,
        metrics: &HostTelemetry,
        metric: HostMetric,
        palette: &UiSemanticPalette,
    ) -> (String, Hsla) {
        let lang = self.lang();
        if metric == HostMetric::Rtt {
            let (reading, tone) =
                rtt_reading(self.host_telemetry_probes.rtt(&probe_key(host)), lang);
            return (reading, tone.foreground(palette));
        }
        let value = metrics
            .sample
            .as_ref()
            .and_then(|sample| metric.sample(sample, &metrics.accelerators));
        let Some(value) = value else {
            return ("—".into(), palette.text_muted);
        };
        let reading = match metric {
            HostMetric::Network => {
                let sample = metrics
                    .sample
                    .as_ref()
                    .expect("network value requires a sample");
                format!(
                    "↑{} ↓{}",
                    compact_rate(sample.net_tx_bytes_per_sec),
                    compact_rate(sample.net_rx_bytes_per_sec)
                )
            }
            HostMetric::Load => format!("{value:.2}"),
            _ => format!("{value:.0}%"),
        };
        let tone = if metric.percentage() {
            MetricTone::percentage(value)
        } else {
            MetricTone::Regular
        };
        (reading, tone.foreground(palette))
    }

    pub(super) fn render_card_latency(
        &self,
        host: &HostProfile,
        metrics: &HostTelemetry,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        self.render_metric(
            host,
            metrics,
            HostMetric::Rtt,
            false,
            self.lang(),
            &palette,
            cx,
        )
        .flex_shrink_0()
    }

    pub(super) fn render_host_card_metrics(
        &self,
        host: &HostProfile,
        metrics: &HostTelemetry,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let metrics_height = palette
            .style
            .row_height(HOST_CARD_METRICS_HEIGHT_PX, HOST_CARD_METRICS_HEIGHT_PX);
        let well_radius = px((palette.style.radius_card - 4.0).max(4.0));
        let structured_state =
            metrics.sample.is_none() && !matches!(metrics.kind, TelemetryStateKind::Idle);
        let mut panel = v_flex()
            .id(SharedString::from(format!(
                "home-card-metrics-{}",
                host.meta.id
            )))
            .relative()
            .w_full()
            .min_w_0()
            .h(metrics_height)
            .min_h(metrics_height)
            .max_h(metrics_height)
            .flex_shrink_0()
            .when(structured_state, |plate| {
                plate
                    .px(px(12.0))
                    .py(px(8.0))
                    .justify_center()
                    .rounded(well_radius)
                    .bg(palette.bg_2)
                    .border_1()
                    .border_color(palette.border_hairline)
            })
            .when(!structured_state, |deck| deck.justify_between())
            .overflow_hidden();

        if structured_state {
            let (icon, icon_bg, icon_fg) = match metrics.kind {
                TelemetryStateKind::Error => (
                    LucideIcon::CircleAlert,
                    palette.danger_bg,
                    palette.danger_fg,
                ),
                TelemetryStateKind::RequiresSession => (
                    LucideIcon::LockKeyhole,
                    palette.warning_bg,
                    palette.warning_fg,
                ),
                TelemetryStateKind::Probing => (
                    LucideIcon::Activity,
                    palette.accent_soft,
                    palette.accent_ink(palette.bg_2.blend(palette.accent_soft)),
                ),
                _ => (LucideIcon::Monitor, palette.card, palette.text_muted),
            };
            let title_text = SharedString::from(metrics.label.clone());
            let sub_text = metrics.explanation.clone().unwrap_or_default();
            let action = metrics
                .actionable
                .then(|| self.render_telemetry_status(host, metrics, false, false, cx));
            let state_copy = h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(9.0))
                .child(
                    div()
                        .size(px(28.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(palette.radius_control())
                        .bg(icon_bg)
                        .border_1()
                        .border_color(palette.border_hairline)
                        .child(Icon::new(icon).size(px(14.0)).text_color(icon_fg)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(1.0))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(palette.font_item())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_secondary)
                                .child(title_text.clone()),
                        )
                        .when(!sub_text.is_empty(), |col| {
                            col.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_faint)
                                    .child(sub_text.clone()),
                            )
                        }),
                );
            let state_block = if action.is_some() {
                state_copy.into_any_element()
            } else {
                let tooltip_text = if sub_text.is_empty() {
                    metrics.label.clone()
                } else {
                    sub_text
                };
                div()
                    .id(SharedString::from(format!(
                        "host-telemetry-state-{}",
                        host.meta.id
                    )))
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .aria_label(title_text)
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tooltip_text.clone())
                            .build(window, cx)
                    })
                    .child(state_copy)
                    .test_support()
                    .into_any_element()
            };
            panel = panel.justify_center().child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .child(state_block)
                    .children(action),
            );
            return panel.test_support();
        }

        let is_idle_ghost = metrics.sample.is_none() && metrics.kind == TelemetryStateKind::Idle;
        let meters = [HostMetric::Cpu, HostMetric::Memory, HostMetric::Disk]
            .map(|metric| self.render_card_resource(host, metrics, metric, &palette, cx));
        let status = (!is_idle_ghost && metrics.show_status)
            .then(|| self.render_telemetry_status(host, metrics, false, false, cx));
        let gpu_value = metrics
            .sample
            .as_ref()
            .and_then(|sample| HostMetric::Accelerators.sample(sample, &metrics.accelerators));
        let load_and_gpu = h_flex()
            .flex_shrink_0()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .child(self.render_metric(host, metrics, HostMetric::Load, true, lang, &palette, cx))
            .when_some(gpu_value, |row, util| {
                row.child(
                    div()
                        .id(SharedString::from(format!(
                            "host-card-gpu-{}",
                            host.meta.id
                        )))
                        .flex_shrink_0()
                        .px(px(5.0))
                        .h(px(16.0))
                        .flex()
                        .items_center()
                        .rounded(px(4.0))
                        .bg(palette.accent_soft)
                        .font_family(ui_mono_font())
                        .text_size(palette.font_px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.accent_ink(palette.bg_2.blend(palette.accent_soft)))
                        .child(format!("GPU {util:.0}%")),
                )
            });

        let meters_row = h_flex()
            .w_full()
            .min_w_0()
            .gap(px(14.0))
            .items_start()
            .when(is_idle_ghost, |row| row.opacity(0.42))
            .children(meters);
        let load_row = h_flex()
            .id(SharedString::from(format!(
                "host-card-load-row-{}",
                host.meta.id
            )))
            .w_full()
            .min_w_0()
            .h(px(20.0))
            .flex_shrink_0()
            .gap(px(SPACE_1))
            .items_center()
            .justify_between()
            .when(is_idle_ghost, |row| row.opacity(0.42))
            .child(load_and_gpu)
            .children(status)
            .child(
                self.render_metric(host, metrics, HostMetric::Network, true, lang, &palette, cx)
                    .flex_1()
                    .justify_end(),
            )
            .test_support();

        panel = panel.child(meters_row).child(load_row);
        if is_idle_ghost {
            panel = panel.child(
                h_flex()
                    .id(SharedString::from(format!(
                        "host-telemetry-overlay-{}",
                        host.meta.id
                    )))
                    .absolute()
                    .inset_0()
                    .items_center()
                    .justify_center()
                    .bg(palette.card.opacity(0.54))
                    .child(self.render_telemetry_status(host, metrics, false, true, cx)),
            );
        }
        panel.test_support()
    }

    fn render_card_resource(
        &self,
        host: &HostProfile,
        metrics: &HostTelemetry,
        metric: HostMetric,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let value = metrics
            .sample
            .as_ref()
            .and_then(|sample| metric.sample(sample, &metrics.accelerators));
        v_flex()
            .id(SharedString::from(format!(
                "host-card-resource-{}-{}",
                host.meta.id, metric as usize
            )))
            .flex_shrink_0()
            .min_w_0()
            .gap(px(6.0))
            .flex_1()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_baseline()
                    .justify_between()
                    .gap(px(4.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(palette.font_px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_height(palette.style.line_height(14.0))
                            .text_color(palette.text_muted)
                            .child(metric.label(self.lang())),
                    )
                    .child(
                        self.render_metric(host, metrics, metric, true, self.lang(), palette, cx)
                            .flex_1()
                            .min_w_0()
                            .justify_end()
                            .font_weight(FontWeight::SEMIBOLD),
                    ),
            )
            .child(render_segmented_ticks(
                SharedString::from(format!(
                    "host-metric-meter-{}-{}",
                    host.meta.id, metric as usize
                )),
                host.meta.id,
                metric as usize,
                value,
                HOST_CARD_TICK_COUNT,
                HOST_CARD_METER_HEIGHT_PX,
                2.0,
                1.5,
                palette,
            ))
            .test_support()
            .into_any_element()
    }

    fn render_network_metric(
        &self,
        host: &HostProfile,
        metrics: &HostTelemetry,
        card: bool,
        palette: &UiSemanticPalette,
    ) -> Stateful<Div> {
        let lang = self.lang();
        let sample = metrics
            .sample
            .as_ref()
            .filter(|sample| sample.available.network);
        let readings = [
            (
                "upload",
                "↑",
                tr(lang, "Upload", "上传"),
                sample.map(|sample| sample.net_tx_bytes_per_sec),
                palette.accent_ink(palette.card),
            ),
            (
                "download",
                "↓",
                tr(lang, "Download", "下载"),
                sample.map(|sample| sample.net_rx_bytes_per_sec),
                palette.success_fg,
            ),
        ];
        let description = readings
            .map(|(_, arrow, _, bytes, _)| {
                format!(
                    "{arrow}{}",
                    bytes.map(compact_rate).unwrap_or_else(|| "—".into())
                )
            })
            .join(" ");
        let values = div()
            .id(SharedString::from(format!(
                "host-metric-value-{}-5",
                host.meta.id
            )))
            .min_w_0()
            .flex()
            .when(card, |row| row.items_center().justify_end().gap(px(6.0)))
            .when(!card, |col| {
                col.flex_col().items_end().justify_center().gap(px(1.0))
            })
            .aria_label(format!("{} {description}", HostMetric::Network.label(lang)))
            .children(readings.map(|(key, arrow, label, bytes, color)| {
                let rate = bytes.map(compact_rate).unwrap_or_else(|| "—".into());
                let line_height = if card {
                    HOST_CARD_NETWORK_LINE_HEIGHT_PX
                } else {
                    HOST_LIST_NETWORK_LINE_HEIGHT_PX
                };
                h_flex()
                    .id(SharedString::from(format!(
                        "host-metric-network-{key}-{}",
                        host.meta.id
                    )))
                    .h(px(line_height))
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(2.0))
                    .whitespace_nowrap()
                    .font_family(ui_mono_font())
                    .text_size(palette.font_micro())
                    .line_height(px(line_height))
                    .aria_label(format!("{label} {rate}"))
                    .child(div().text_color(color).child(arrow))
                    .child(
                        div()
                            .text_color(if bytes.is_some() {
                                palette.text_secondary
                            } else {
                                palette.text_muted
                            })
                            .child(rate),
                    )
                    .test_support()
            }))
            .test_support();
        h_flex()
            .id(HostMetric::Network as usize)
            .min_w_0()
            .items_center()
            .when(card, |row| row.justify_end())
            .when(!card, |row| row.justify_start())
            .h(px(if card {
                HOST_CARD_NETWORK_LINE_HEIGHT_PX
            } else {
                HOST_LIST_METRICS_HEIGHT_PX
            }))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(description.clone()).build(window, cx)
            })
            .child(values)
    }

    pub(super) fn host_metric_headers(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let lang = self.lang();
        h_flex()
            .gap(px(SPACE_1))
            .flex_shrink_0()
            .children(HostMetric::LIST.iter().copied().map(|metric| {
                self.render_host_column_header(
                    SharedString::from(format!("home-sort-metric-{}", metric as u8)),
                    metric.label(lang),
                    (metric == HostMetric::Rtt).then_some(HostSortColumn::Rtt),
                    cx,
                )
                .w(px(HOST_METRIC_COLUMN_WIDTHS_PX[metric as usize]))
                .flex_shrink_0()
                .when(metric == HostMetric::Network, |header| {
                    header.justify_start().pl(px(SPACE_3))
                })
                .when(metric != HostMetric::Network, |header| {
                    header.justify_center()
                })
                .test_support()
            }))
    }

    pub(super) fn render_host_metric_cells(
        &self,
        host: &HostProfile,
        metrics: &HostTelemetry,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let mut metric_cell = |metric: HostMetric| {
            let numeric_bar = matches!(
                metric,
                HostMetric::Cpu | HostMetric::Memory | HostMetric::Disk
            )
            .then(|| {
                metrics
                    .sample
                    .as_ref()
                    .and_then(|sample| metric.sample(sample, &metrics.accelerators))
            })
            .flatten();
            let reading = self.render_metric(host, metrics, metric, false, lang, &palette, cx);
            let reading = if metric == HostMetric::Network {
                reading
            } else {
                reading.justify_center()
            };
            if let Some(value) = numeric_bar {
                return v_flex()
                    .id(SharedString::from(format!(
                        "host-metric-cell-{}-{}",
                        host.meta.id, metric as usize
                    )))
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .gap(px(4.0))
                    .h(px(HOST_LIST_METRICS_HEIGHT_PX))
                    .w(px(HOST_METRIC_COLUMN_WIDTHS_PX[metric as usize]))
                    .child(reading)
                    .child(render_resource_meter(
                        host.meta.id,
                        metric as usize,
                        value,
                        &palette,
                    ))
                    .test_support()
                    .into_any_element();
            }
            h_flex()
                .id(SharedString::from(format!(
                    "host-metric-cell-{}-{}",
                    host.meta.id, metric as usize
                )))
                .items_center()
                .when(metric == HostMetric::Network, |cell| {
                    cell.justify_start().pl(px(SPACE_3))
                })
                .when(metric != HostMetric::Network, |cell| cell.justify_center())
                .flex_shrink_0()
                .gap(px(SPACE_1))
                .h(px(HOST_LIST_METRICS_HEIGHT_PX))
                .w(px(HOST_METRIC_COLUMN_WIDTHS_PX[metric as usize]))
                .child(reading)
                .when(
                    metric == HostMetric::Network && metrics.show_status,
                    |cell| cell.child(self.render_telemetry_status(host, metrics, true, false, cx)),
                )
                .test_support()
                .into_any_element()
        };
        let rtt = metric_cell(HostMetric::Rtt);
        let row = h_flex()
            .id(SharedString::from(format!(
                "home-list-metrics-{}",
                host.meta.id
            )))
            .items_center()
            .h(px(HOST_LIST_METRICS_HEIGHT_PX))
            .gap(px(SPACE_1))
            .flex_shrink_0()
            .child(rtt)
            .test_support();
        if metrics.sample.is_none() {
            let width = HOST_METRIC_COLUMN_WIDTHS_PX[1..].iter().sum::<f32>() + SPACE_1 * 4.;
            return row.child(
                h_flex()
                    .w(px(width))
                    .h(px(HOST_LIST_METRICS_HEIGHT_PX))
                    .flex_shrink_0()
                    .items_center()
                    .pl(px(SPACE_2))
                    .child(self.render_telemetry_status(host, metrics, false, false, cx)),
            );
        }
        row.children(HostMetric::LIST[1..].iter().copied().map(metric_cell))
    }

    fn render_metric(
        &self,
        host: &HostProfile,
        metrics: &HostTelemetry,
        metric: HostMetric,
        card: bool,
        lang: ResolvedLanguage,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if metric == HostMetric::Network {
            return self.render_network_metric(host, metrics, card, palette);
        }
        let (reading, color) = self.metric_reading(host, metrics, metric, palette);
        let label = metric.label(lang);
        let refreshable = metrics.can_refresh_metric(metric);
        let refresh_label = tr(lang, "Click to refresh", "点击重新获取");
        let accent = palette.accent_ink(palette.card);
        let rtt_bars = if metric == HostMetric::Rtt {
            rtt_signal_bars(self.host_telemetry_probes.rtt(&probe_key(host)))
        } else {
            0
        };
        let description = if metric == HostMetric::Accelerators && metrics.accelerator_absent {
            tr(
                lang,
                "No supported GPU/NPU detected",
                "未检测到受支持的 GPU/NPU",
            )
            .into()
        } else {
            format!("{label} {reading}")
        };
        let reading_element = div()
            .id(SharedString::from(format!(
                "host-metric-value-{}-{}",
                host.meta.id, metric as usize
            )))
            .min_w_0()
            .truncate()
            .font_family(ui_mono_font())
            .text_size(if metric == HostMetric::Rtt {
                palette.font_caption()
            } else if card && metric.percentage() {
                palette.font_px(14.5)
            } else {
                palette.font_item()
            })
            .line_height(palette.style.line_height(HOST_METRIC_LINE_HEIGHT_PX))
            .text_color(color)
            .aria_label(format!("{label} {reading}"))
            .when(refreshable, |value| {
                let click_host = host.clone();
                let keyboard_host = host.clone();
                value
                    .focusable()
                    .tab_stop(true)
                    .role(Role::Button)
                    .aria_label(format!("{label} {reading} · {refresh_label}"))
                    .cursor_pointer()
                    .hover(move |style| style.text_color(accent).underline())
                    .focus_visible(move |style| style.text_color(accent).underline())
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::element(move |_, _| {
                            div()
                                .id("host-metric-refresh-tooltip")
                                .aria_label(refresh_label)
                                .child(refresh_label)
                                .test_support()
                        })
                        .build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.request_host_metric(&click_host, window, cx);
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space")
                            && !event.keystroke.modifiers.modified()
                        {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.request_host_metric(&keyboard_host, window, cx);
                        }
                    }))
            })
            .child(reading)
            .test_support();
        h_flex()
            .id(metric as usize)
            .min_w_0()
            .h(px(HOST_METRIC_LINE_HEIGHT_PX))
            .overflow_hidden()
            .gap(px(2.0))
            .when(!refreshable, |cell| {
                cell.tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(description.clone())
                        .build(window, cx)
                })
            })
            .when(metric == HostMetric::Rtt, |cell| {
                cell.child(
                    h_flex()
                        .h(px(12.0))
                        .flex_shrink_0()
                        .items_end()
                        .gap(px(1.0))
                        .children([3.0, 6.0, 9.0, 12.0].into_iter().enumerate().map(
                            |(index, height)| {
                                div()
                                    .w(px(2.0))
                                    .h(px(height))
                                    .rounded(palette.radius_indicator())
                                    .bg(if index < rtt_bars {
                                        color
                                    } else {
                                        palette.border_subtle
                                    })
                            },
                        )),
                )
            })
            .when(card && !metric.percentage(), |cell| {
                cell.child(
                    div()
                        .flex_shrink_0()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(label),
                )
            })
            .child(reading_element)
    }

    pub(super) fn host_rtt_ms(&self, host: &HostProfile) -> Option<u64> {
        match self.host_telemetry_probes.rtt(&probe_key(host)) {
            Some(RttProbeResult::Reachable(duration)) => Some(duration.as_millis() as u64),
            _ => None,
        }
    }

    pub(super) fn sort_inventory_by_rtt(&self, hosts: &mut [HostProfile], descending: bool) {
        let value = |host: &HostProfile| match self.host_telemetry_probes.rtt(&probe_key(host)) {
            Some(RttProbeResult::Reachable(duration)) => Some(duration.as_secs_f32()),
            _ => None,
        };
        hosts.sort_by_cached_key(|host| metric_sort_key(value(host), descending));
    }
}

fn compact_rate(bytes: u64) -> String {
    const UNITS: [&str; 7] = ["B/s", "KiB/s", "MiB/s", "GiB/s", "TiB/s", "PiB/s", "EiB/s"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    match unit {
        0 => format!("{bytes}{}", UNITS[unit]),
        1 => format!("{value:.0}{}", UNITS[unit]),
        _ => format!("{value:.1}{}", UNITS[unit]),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    use gpui_kit::test::{TestSupportExt, TestWindowExt};
    use gpui_kit::{
        AppContext, Bounds, Context, Entity, InteractiveElement, IntoElement, ParentElement,
        Render, SharedString, StatefulInteractiveElement, Styled, TestAppContext, Window,
        WindowBounds, WindowOptions, px, size,
    };
    use parking_lot::RwLock;
    use pipit_core::{
        AppLanguage, HostProfile, ProtocolConfig, ProxyJumpSpec, SessionRegistry, SettingsStore,
        SshHostConfig, TelnetConfig, VaultRecordMeta,
    };
    use pipit_remote_ops::OneShotSnapshot;
    use pipit_transport::HostMetricSample;
    use pipit_transport::monitor::MetricAvailability;
    use pipit_vault::VaultService;
    use uuid::Uuid;

    use super::{
        AppShell, HOST_CARD_METRICS_HEIGHT_PX, HOST_LIST_METER_SEGMENT_COUNT,
        HOST_LIST_METRICS_HEIGHT_PX, HOST_METRIC_COLUMN_WIDTHS_PX, HostMetric, HostTelemetry,
        MetricTone, MonitorStatus, ResolvedLanguage, RttProbeResult, SPACE_2, compact_rate,
        metric_sort_key, monitor_status_label, resource_segment_levels, rtt_reading,
    };
    use crate::ThemeRegistry;
    use crate::design_tokens::{
        HOST_CARD_FOOTER_HEIGHT_PX, HOST_CARD_METER_HEIGHT_PX, HOST_LIST_METER_SEGMENT_HEIGHT_PX,
        HOST_LIST_METER_SEGMENT_WIDTH_PX, HOST_LIST_ROW_HEIGHT_PX,
    };

    fn sample() -> HostMetricSample {
        HostMetricSample {
            available: MetricAvailability {
                cpu: true,
                memory: true,
                disk: true,
                load: true,
                network: true,
            },
            cpu_percent: 31.,
            mem_used_mib: 50,
            mem_total_mib: 100,
            load_1m: 0.5,
            disk_used_percent: 72.,
            net_rx_bytes_per_sec: 100,
            net_tx_bytes_per_sec: 100,
            ..HostMetricSample::default()
        }
    }

    fn ready_snapshot(sample: HostMetricSample) -> OneShotSnapshot {
        OneShotSnapshot::Ready {
            sample,
            accelerators: Vec::new(),
            captured_at: SystemTime::now(),
        }
    }

    #[test]
    fn resource_meter_preserves_each_twenty_percent_band_and_partial_fill() {
        for (value, expected) in [
            (0.0, [0.0, 0.0, 0.0, 0.0, 0.0]),
            (4.0, [0.2, 0.0, 0.0, 0.0, 0.0]),
            (20.0, [1.0, 0.0, 0.0, 0.0, 0.0]),
            (40.0, [1.0, 1.0, 0.0, 0.0, 0.0]),
            (47.0, [1.0, 1.0, 0.35, 0.0, 0.0]),
            (60.0, [1.0, 1.0, 1.0, 0.0, 0.0]),
            (80.0, [1.0, 1.0, 1.0, 1.0, 0.0]),
            (87.0, [1.0, 1.0, 1.0, 1.0, 0.35]),
            (100.0, [1.0, 1.0, 1.0, 1.0, 1.0]),
            (125.0, [1.0, 1.0, 1.0, 1.0, 1.0]),
        ] {
            for (index, (actual, expected)) in resource_segment_levels(value)
                .into_iter()
                .zip(expected)
                .enumerate()
            {
                assert!(
                    (actual - expected).abs() < 0.00001,
                    "{value}% segment {index}: expected {expected}, got {actual}"
                );
            }
        }
        for value in [-1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                resource_segment_levels(value),
                [0.0; HOST_LIST_METER_SEGMENT_COUNT]
            );
        }
    }

    #[test]
    fn rtt_threshold_and_failure_states_use_the_actual_probe_result() {
        let lang = ResolvedLanguage::ZhCn;
        for (duration, text, tone) in [
            (Duration::ZERO, "0 ms", MetricTone::Success),
            (Duration::from_micros(1), "<1 ms", MetricTone::Success),
            (
                Duration::from_micros(149_999),
                "149 ms",
                MetricTone::Success,
            ),
            (Duration::from_millis(150), "150 ms", MetricTone::Warning),
            (Duration::from_millis(151), "151 ms", MetricTone::Warning),
        ] {
            assert_eq!(
                rtt_reading(Some(RttProbeResult::Reachable(duration)), lang),
                (text.into(), tone),
            );
        }
        for (result, text, tone) in [
            (Some(RttProbeResult::Timeout), "超时", MetricTone::Warning),
            (
                Some(RttProbeResult::Unreachable),
                "不可达",
                MetricTone::Danger,
            ),
            (Some(RttProbeResult::Indirect), "经跳板", MetricTone::Muted),
            (
                Some(RttProbeResult::Unsupported),
                "不适用",
                MetricTone::Muted,
            ),
            (None, "检测中", MetricTone::Muted),
        ] {
            assert_eq!(rtt_reading(result, lang), (text.into(), tone));
        }
        assert_eq!(
            rtt_reading(Some(RttProbeResult::Timeout), ResolvedLanguage::En).0,
            "Timeout",
        );
    }

    #[test]
    fn percentage_thresholds_do_not_use_rounded_display_values() {
        for (value, tone) in [
            (0.0, MetricTone::Regular),
            (74.0, MetricTone::Regular),
            (74.999, MetricTone::Regular),
            (75.0, MetricTone::Warning),
            (89.0, MetricTone::Warning),
            (89.999, MetricTone::Warning),
            (90.0, MetricTone::Danger),
            (125.0, MetricTone::Danger),
        ] {
            assert_eq!(MetricTone::percentage(value), tone);
        }
    }

    #[test]
    fn missing_invalid_and_measured_zero_fields_remain_distinct() {
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0] {
            let mut reading = sample();
            reading.cpu_percent = invalid;
            reading.disk_used_percent = invalid;
            reading.load_1m = invalid;
            for metric in [HostMetric::Cpu, HostMetric::Disk, HostMetric::Load] {
                assert_eq!(metric.sample(&reading, &[]), None);
            }
            reading.mem_total_mib = 0;
            let metrics =
                HostTelemetry::from_snapshot(ready_snapshot(reading), ResolvedLanguage::ZhCn);
            assert!(metrics.show_status && metrics.actionable);
            assert_eq!(metrics.label, "重新获取");
            assert!(!metrics.can_refresh_metric(HostMetric::Cpu));
            assert!(!metrics.can_refresh_metric(HostMetric::Disk));
        }

        let mut zero = sample();
        zero.cpu_percent = -0.0;
        zero.mem_used_mib = 0;
        zero.disk_used_percent = 0.0;
        zero.load_1m = 0.0;
        zero.net_rx_bytes_per_sec = 0;
        zero.net_tx_bytes_per_sec = 0;
        for metric in [
            HostMetric::Cpu,
            HostMetric::Memory,
            HostMetric::Disk,
            HostMetric::Load,
            HostMetric::Network,
        ] {
            let value = metric.sample(&zero, &[]).unwrap();
            assert_eq!(value, 0.0);
            assert!(!value.is_sign_negative());
        }
        zero.available.cpu = false;
        zero.available.memory = false;
        zero.available.disk = false;
        zero.available.load = false;
        zero.available.network = false;
        for metric in HostMetric::LIST[1..].iter().copied() {
            assert_eq!(metric.sample(&zero, &[]), None);
        }
    }

    #[test]
    fn metric_sort_keeps_missing_values_last_and_ties_stable_in_both_directions() {
        let readings = [
            (0, None),
            (1, Some(3.0)),
            (2, Some(1.0)),
            (3, Some(1.0)),
            (4, Some(f32::NAN)),
            (5, Some(-1.0)),
            (6, Some(f32::INFINITY)),
            (7, Some(0.0)),
        ];
        for (descending, expected) in [
            (false, [7, 2, 3, 1, 0, 4, 5, 6]),
            (true, [1, 2, 3, 7, 0, 4, 5, 6]),
        ] {
            let mut sorted = readings;
            sorted.sort_by_cached_key(|(_, value)| metric_sort_key(*value, descending));
            assert_eq!(sorted.map(|(index, _)| index), expected);
        }
        assert_eq!(
            metric_sort_key(Some(-0.0), false),
            metric_sort_key(Some(0.0), false)
        );
    }

    #[test]
    fn traffic_rates_keep_binary_units_and_per_second_suffix() {
        for (bytes, text) in [
            (0, "0B/s"),
            (1023, "1023B/s"),
            (1024, "1KiB/s"),
            (1_048_576, "1.0MiB/s"),
            (1_073_741_824, "1.0GiB/s"),
            (1_099_511_627_776, "1.0TiB/s"),
            (u64::MAX, "16.0EiB/s"),
        ] {
            assert_eq!(compact_rate(bytes), text);
        }
        let mut traffic = sample();
        traffic.net_tx_bytes_per_sec = u64::MAX;
        traffic.net_rx_bytes_per_sec = 1;
        assert_eq!(
            HostMetric::Network.sample(&traffic, &[]),
            Some(u64::MAX as f32)
        );
    }

    #[test]
    fn snapshot_refresh_targets_only_available_cpu_memory_and_disk_readings() {
        let lang = ResolvedLanguage::ZhCn;
        let metrics = HostTelemetry::from_snapshot(ready_snapshot(sample()), lang);
        assert!(!metrics.show_status);
        for metric in [HostMetric::Cpu, HostMetric::Memory, HostMetric::Disk] {
            assert!(metrics.can_refresh_metric(metric));
        }
        for metric in [HostMetric::Rtt, HostMetric::Load, HostMetric::Network] {
            assert!(!metrics.can_refresh_metric(metric));
        }

        let mut unavailable = sample();
        unavailable.available.cpu = false;
        unavailable.available.memory = false;
        unavailable.available.disk = false;
        let metrics = HostTelemetry::from_snapshot(ready_snapshot(unavailable), lang);
        assert!(metrics.show_status);
        assert_eq!(metrics.label, "重新获取");
        assert!(metrics.actionable);
        assert!(!metrics.can_refresh_metric(HostMetric::Cpu));

        let idle = HostTelemetry::from_snapshot(OneShotSnapshot::Idle, lang);
        assert_eq!(idle.label, "获取指标");
        assert!(idle.actionable);
        let probing = HostTelemetry::from_snapshot(OneShotSnapshot::Probing, lang);
        assert_eq!(probing.label, "采样中…");
        assert!(!probing.actionable);
        let error = HostTelemetry::from_snapshot(OneShotSnapshot::Error("failed".into()), lang);
        assert_eq!(error.label, "重试采样");
        assert!(error.actionable);
        assert_eq!(error.explanation.as_deref(), Some("failed"));
        for snapshot in [
            OneShotSnapshot::RequiresSession,
            OneShotSnapshot::Unsupported,
        ] {
            let metrics = HostTelemetry::from_snapshot(snapshot, lang);
            assert!(metrics.show_status);
            assert!(!metrics.actionable);
            assert!(metrics.sample.is_none());
            assert!(metrics.explanation.is_some());
        }
    }

    struct SnapshotFixture {
        shell: Entity<AppShell>,
        hosts: Vec<HostProfile>,
        snapshot: OneShotSnapshot,
        parent_clicks: usize,
    }

    impl Render for SnapshotFixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let children: Vec<_> = self
                .hosts
                .iter()
                .enumerate()
                .map(|(index, host)| {
                    let metrics =
                        HostTelemetry::from_snapshot(self.snapshot.clone(), ResolvedLanguage::ZhCn);
                    self.shell.update(cx, |shell, cx| {
                        if index < 3 {
                            shell
                                .render_host_metric_cells(host, &metrics, cx)
                                .into_any_element()
                        } else {
                            gpui_kit::component::v_flex()
                                .child(shell.render_card_latency(host, &metrics, cx))
                                .child(shell.render_host_card_metrics(host, &metrics, cx))
                                .into_any_element()
                        }
                    })
                })
                .collect();
            gpui_kit::component::v_flex()
                .id("snapshot-fixture-root")
                .size_full()
                .children(children)
                .on_click(cx.listener(|fixture, _, _, _| fixture.parent_clicks += 1))
        }
    }

    struct MetricLayoutFixture {
        shell: Entity<AppShell>,
        host: HostProfile,
        metrics: HostTelemetry,
    }

    impl Render for MetricLayoutFixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.shell.update(cx, |shell, cx| {
                gpui_kit::component::v_flex()
                    .size_full()
                    .gap(px(SPACE_2))
                    .child(shell.host_metric_headers(cx))
                    .child(
                        gpui_kit::component::h_flex()
                            .id("telemetry-layout-list")
                            .h(px(HOST_LIST_ROW_HEIGHT_PX))
                            .items_center()
                            .border_1()
                            .child(shell.render_host_metric_cells(&self.host, &self.metrics, cx))
                            .test_support(),
                    )
                    .child(
                        gpui_kit::component::v_flex()
                            .id("telemetry-layout-card")
                            .w(px(252.0))
                            .child(shell.render_host_card_metrics(&self.host, &self.metrics, cx))
                            .child(
                                gpui_kit::component::h_flex()
                                    .id("telemetry-layout-footer")
                                    .h(px(HOST_CARD_FOOTER_HEIGHT_PX))
                                    .child(shell.render_card_latency(&self.host, &self.metrics, cx))
                                    .test_support(),
                            )
                            .test_support(),
                    )
            })
        }
    }

    #[gpui_kit::test]
    fn telemetry_states_keep_six_columns_and_a_fixed_card_middle(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| settings.language = AppLanguage::ZhCn)
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        // No AppShell gallery is rendered, and this runtime remains dormant.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut ssh = SshHostConfig::new("127.0.0.1", 22, "test");
        ssh.proxy_jump.push(ProxyJumpSpec::HostId(Uuid::new_v4()));
        let host = HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: "isolated metric layout".into(),
            group_id: None,
            tags: Vec::new(),
            protocol: ProtocolConfig::Ssh(ssh),
            notes: None,
            appearance: Default::default(),
        };
        let (handle, fixture) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(900.0), px(600.0)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let shell = cx.new(|cx| {
                        AppShell::new(
                            Arc::new(SessionRegistry::new()),
                            vault,
                            settings,
                            Arc::new(RwLock::new(ThemeRegistry::new())),
                            runtime.handle().clone(),
                            window,
                            cx,
                        )
                    });
                    cx.new(|_| MetricLayoutFixture {
                        shell,
                        host: host.clone(),
                        metrics: HostTelemetry::from_snapshot(
                            OneShotSnapshot::Idle,
                            ResolvedLanguage::ZhCn,
                        ),
                    })
                },
            )
            .unwrap()
        });

        let lang = ResolvedLanguage::ZhCn;
        let mut states = vec![
            (
                "idle".to_owned(),
                HostTelemetry::from_snapshot(OneShotSnapshot::Idle, lang),
            ),
            (
                "probing".into(),
                HostTelemetry::from_snapshot(OneShotSnapshot::Probing, lang),
            ),
            (
                "requires-session".into(),
                HostTelemetry::from_snapshot(OneShotSnapshot::RequiresSession, lang),
            ),
            (
                "unsupported".into(),
                HostTelemetry::from_snapshot(OneShotSnapshot::Unsupported, lang),
            ),
            (
                "error".into(),
                HostTelemetry::from_snapshot(OneShotSnapshot::Error("isolated error".into()), lang),
            ),
        ];
        for value in [
            0.0, 4.0, 20.0, 47.0, 74.0, 75.0, 87.0, 89.0, 90.0, 100.0, 125.0,
        ] {
            let mut reading = sample();
            reading.cpu_percent = value;
            reading.mem_used_mib = value as u64;
            reading.disk_used_percent = value;
            states.push((
                format!("ready-{value}"),
                HostTelemetry::from_snapshot(ready_snapshot(reading), lang),
            ));
        }
        let mut partial = sample();
        partial.available.cpu = false;
        partial.mem_total_mib = 0;
        partial.available.network = false;
        states.push((
            "partial".into(),
            HostTelemetry::from_snapshot(ready_snapshot(partial), lang),
        ));
        let mut missing_resources = sample();
        missing_resources.available.cpu = false;
        missing_resources.available.memory = false;
        missing_resources.available.disk = false;
        states.push((
            "missing-resources-with-traffic".into(),
            HostTelemetry::from_snapshot(ready_snapshot(missing_resources), lang),
        ));
        let mut invalid = sample();
        invalid.cpu_percent = f32::NAN;
        invalid.load_1m = f32::INFINITY;
        invalid.disk_used_percent = -1.0;
        states.push((
            "invalid".into(),
            HostTelemetry::from_snapshot(ready_snapshot(invalid), lang),
        ));
        for (name, label) in [("stale", "已过期"), ("live-error", "采样失败")] {
            let mut metrics = HostTelemetry::new(label);
            metrics.sample = Some(sample());
            metrics.actionable = true;
            states.push((name.into(), metrics));
        }
        let mut fresh = HostTelemetry::new("");
        fresh.sample = Some(sample());
        fresh.actionable = true;
        fresh.show_status = false;
        states.push(("live-fresh".into(), fresh));
        let mut non_ssh_host = host.clone();
        non_ssh_host.protocol = ProtocolConfig::Telnet(TelnetConfig::new("127.0.0.1", 23));
        let non_ssh = cx.update(|cx| {
            fixture
                .read(cx)
                .shell
                .read(cx)
                .host_telemetry(&non_ssh_host)
        });
        assert_eq!(non_ssh.label, "仅 SSH 支持资源监控");
        assert!(!non_ssh.actionable);
        states.push(("non-ssh".into(), non_ssh));

        let id = host.meta.id;
        let element =
            |prefix: &str, metric: usize| SharedString::from(format!("{prefix}-{id}-{metric}"));
        let expected_band_width = HOST_METRIC_COLUMN_WIDTHS_PX.iter().sum::<f32>() + 4.0 * 5.0;
        let mut resource_height = None;
        for (name, metrics) in states {
            let sample = metrics.sample.clone();
            let status = metrics.show_status.then(|| metrics.label.clone());
            let actionable = metrics.actionable;
            let is_structured_no_sample = sample.is_none() && name != "idle";
            let is_idle_ghost = sample.is_none() && name == "idle";
            cx.update_window(handle, |_, window, cx| {
                fixture.update(cx, |fixture, cx| {
                    fixture.host.protocol = if name == "non-ssh" {
                        non_ssh_host.protocol.clone()
                    } else {
                        host.protocol.clone()
                    };
                    fixture.metrics = metrics;
                    cx.notify();
                });
                window.render_frame(cx);
                let list = window
                    .find(SharedString::from(format!("home-list-metrics-{id}")))
                    .bounds();
                assert_eq!(list.size.width, px(expected_band_width), "{name}");
                assert_eq!(list.size.height, px(HOST_LIST_METRICS_HEIGHT_PX), "{name}");
                let record = window.find("telemetry-layout-list").bounds();
                assert_eq!(record.size.height, px(HOST_LIST_ROW_HEIGHT_PX));
                assert!(list.top() >= record.top() + px(8.0), "{name}");
                assert!(list.bottom() <= record.bottom() - px(8.0), "{name}");
                let middle = window
                    .find(SharedString::from(format!("home-card-metrics-{id}")))
                    .bounds();
                let footer = window.find("telemetry-layout-footer").bounds();
                let expected_metrics_height = crate::ui_theme::UiSemanticPalette::current(cx)
                    .style
                    .row_height(HOST_CARD_METRICS_HEIGHT_PX, HOST_CARD_METRICS_HEIGHT_PX);
                assert_eq!(middle.size.height, expected_metrics_height, "{name}");
                assert_eq!(footer.size.height, px(HOST_CARD_FOOTER_HEIGHT_PX));
                assert_eq!(middle.bottom(), footer.top(), "{name}");
                assert!(
                    window
                        .within(SharedString::from(format!("home-card-metrics-{id}")))
                        .try_find(element("host-metric-value", 0))
                        .is_none()
                );
                let latency = window
                    .within("telemetry-layout-footer")
                    .find(element("host-metric-value", 0));
                assert!(latency.visible());
                assert_eq!(
                    latency.label(),
                    Some(if name == "non-ssh" {
                        "延迟 检测中"
                    } else {
                        "延迟 经跳板"
                    }),
                    "RTT is independent of resource state: {name}",
                );

                for scope in ["telemetry-layout-list", "telemetry-layout-card"] {
                    let state_id = SharedString::from(format!(
                        "host-telemetry-{}-{id}",
                        if actionable { "action" } else { "state" }
                    ));
                    if let Some(status) = &status {
                        let state = window.within(scope).find(state_id);
                        assert!(state.visible(), "{name}");
                        assert_eq!(state.label(), Some(status.as_str()), "{name}");
                    } else {
                        assert!(window.within(scope).try_find(state_id).is_none());
                    }
                }

                if is_structured_no_sample {
                    for metric in [1, 2, 3] {
                        assert!(
                            window
                                .within("telemetry-layout-card")
                                .try_find(element("host-card-resource", metric))
                                .is_none(),
                            "structured no-sample state should not render ghost bars: {name}"
                        );
                    }
                } else {
                    let resource_boxes = [1, 2, 3].map(|metric| {
                        window
                            .within("telemetry-layout-card")
                            .find(element("host-card-resource", metric))
                            .bounds()
                    });
                    if let Some(expected) = resource_height {
                        assert_eq!(resource_boxes[0].size.height, expected, "{name}");
                    } else {
                        resource_height = Some(resource_boxes[0].size.height);
                    }
                    assert_eq!(resource_boxes[0].size.height, resource_boxes[1].size.height);
                    assert_eq!(resource_boxes[1].size.height, resource_boxes[2].size.height);
                    assert_eq!(resource_boxes[0].top(), resource_boxes[1].top());
                    assert_eq!(resource_boxes[1].top(), resource_boxes[2].top());
                    let load_row = window
                        .within("telemetry-layout-card")
                        .find(SharedString::from(format!("host-card-load-row-{id}")))
                        .bounds();
                    assert!(load_row.bottom() <= middle.bottom(), "{name}");
                    if is_idle_ghost {
                        let action = window
                            .within("telemetry-layout-card")
                            .find(SharedString::from(format!("host-telemetry-action-{id}")))
                            .bounds();
                        assert!(
                            (action.center().y - middle.center().y).abs() <= px(1.0),
                            "{name}"
                        );
                        assert!(
                            (action.center().x - middle.center().x).abs() <= px(1.0),
                            "{name}"
                        );
                    } else if actionable && status.is_some() {
                        let action = window
                            .within("telemetry-layout-card")
                            .find(SharedString::from(format!("host-telemetry-action-{id}")))
                            .bounds();
                        assert!(
                            (action.center().y - load_row.center().y).abs() <= px(2.0),
                            "{name}"
                        );
                    }
                }

                if let Some(sample) = &sample {
                    for (metric, width) in HOST_METRIC_COLUMN_WIDTHS_PX.iter().copied().enumerate()
                    {
                        let header = window
                            .find(SharedString::from(format!("home-sort-metric-{metric}")))
                            .bounds();
                        let cell = window
                            .within("telemetry-layout-list")
                            .find(element("host-metric-cell", metric))
                            .bounds();
                        assert_eq!(cell.size.width, px(width));
                        assert_eq!(cell.center().y, list.center().y, "{name}: metric {metric}");
                        assert!(
                            (f32::from(header.center().x) - f32::from(cell.center().x)).abs()
                                <= 1.0,
                            "{name}: metric {metric}"
                        );
                    }
                    for (metric, kind) in [
                        (1, HostMetric::Cpu),
                        (2, HostMetric::Memory),
                        (3, HostMetric::Disk),
                    ] {
                        let value = kind.sample(sample, &[]);
                        let list_track = window
                            .within("telemetry-layout-list")
                            .try_find(element("host-metric-meter", metric));
                        if let Some(v) = value {
                            let list_track = list_track.unwrap();
                            assert_eq!(
                                list_track.bounds().size.height,
                                px(HOST_LIST_METER_SEGMENT_HEIGHT_PX),
                                "{name}: list meter height"
                            );
                            let meter_width = HOST_LIST_METER_SEGMENT_COUNT as f32
                                * HOST_LIST_METER_SEGMENT_WIDTH_PX
                                + (HOST_LIST_METER_SEGMENT_COUNT - 1) as f32 * 3.0;
                            assert_eq!(list_track.bounds().size.width, px(meter_width), "{name}");
                            assert_eq!(
                                list_track.label(),
                                Some(format!("{v:.0}%").as_str()),
                                "{name}: list meter retains the actual percentage"
                            );
                            let mut previous_segment: Option<Bounds<gpui_kit::Pixels>> = None;
                            for (index, level) in resource_segment_levels(v).into_iter().enumerate() {
                                let segment = window.within("telemetry-layout-list").find(
                                    SharedString::from(format!(
                                        "host-metric-segment-{id}-{metric}-{index}"
                                    )),
                                );
                                let bounds = segment.bounds();
                                assert_eq!(bounds.size.width, px(HOST_LIST_METER_SEGMENT_WIDTH_PX));
                                assert_eq!(bounds.size.height, px(HOST_LIST_METER_SEGMENT_HEIGHT_PX));
                                assert_eq!(bounds.center().y, list_track.bounds().center().y);
                                assert!(bounds.left() >= list_track.bounds().left(), "{name}");
                                assert!(bounds.right() <= list_track.bounds().right(), "{name}");
                                if level > 0.0 {
                                    let fill = window.within("telemetry-layout-list").find(
                                        SharedString::from(format!(
                                            "host-metric-segment-fill-{id}-{metric}-{index}"
                                        )),
                                    );
                                    let expected_fill_height =
                                        (HOST_LIST_METER_SEGMENT_HEIGHT_PX * level).max(1.2);
                                    let actual_fill_height =
                                        f32::from(fill.bounds().size.height);
                                    assert!(
                                        (actual_fill_height - expected_fill_height).abs() <= 0.5,
                                        "{name}: segment {index} keeps its partial fill"
                                    );
                                } else {
                                    assert!(
                                        window.within("telemetry-layout-list").try_find(
                                            SharedString::from(format!(
                                                "host-metric-segment-fill-{id}-{metric}-{index}"
                                            )),
                                        ).is_none(),
                                        "{name}: empty segment should not render fill"
                                    );
                                }
                                assert_eq!(
                                    segment.label(),
                                    Some(format!("{:.0}%", level * 20.0).as_str()),
                                    "{name}: segment {index} retains its partial fill"
                                );
                                if let Some(previous) = previous_segment {
                                    assert_eq!(bounds.left() - previous.right(), px(3.0));
                                }
                                previous_segment = Some(bounds);
                            }
                            assert!(
                                window.within("telemetry-layout-list").try_find(
                                    SharedString::from(format!(
                                        "host-metric-segment-{id}-{metric}-{HOST_LIST_METER_SEGMENT_COUNT}"
                                    )),
                                ).is_none(),
                                "{name}: the compact resource meter has exactly five segments"
                            );
                        } else {
                            assert!(list_track.is_none(), "{name}");
                        }
                        let track = window
                            .within("telemetry-layout-card")
                            .find(element("host-metric-meter", metric));
                        assert_eq!(track.bounds().size.height, px(HOST_CARD_METER_HEIGHT_PX));
                        let expected_card_lit =
                            super::tick_lit_count(value, super::HOST_CARD_TICK_COUNT);
                        assert_eq!(
                            track.label(),
                            Some(
                                format!("{expected_card_lit}/{}", super::HOST_CARD_TICK_COUNT)
                                    .as_str()
                            ),
                            "{name}: card tick count"
                        );
                        for tick in 0..super::HOST_CARD_TICK_COUNT {
                            let tick_el = window.within("telemetry-layout-card").try_find(
                                SharedString::from(format!(
                                    "host-metric-meter-tick-{id}-{metric}-{tick}"
                                )),
                            );
                            assert_eq!(
                                tick_el.is_some(),
                                tick < expected_card_lit,
                                "{name}: card tick {tick}"
                            );
                        }
                        for scope in ["telemetry-layout-list", "telemetry-layout-card"] {
                            let label = window
                                .within(scope)
                                .find(element("host-metric-value", metric));
                            if value.is_none() {
                                assert!(label.label().unwrap().contains('—'), "{name}");
                            }
                        }
                    }
                    let upload = window
                        .within("telemetry-layout-list")
                        .find(SharedString::from(format!(
                            "host-metric-network-upload-{id}"
                        )));
                    let download = window
                        .within("telemetry-layout-list")
                        .find(SharedString::from(format!(
                            "host-metric-network-download-{id}"
                        )));
                    assert!(
                        upload.bounds().bottom() <= download.bounds().top(),
                        "{name}: upload should stack above download in list view"
                    );
                    assert!(
                        (upload.bounds().right() - download.bounds().right()).abs() <= px(1.0),
                        "{name}: upload and download should right-align in list view"
                    );
                    assert!(upload.bounds().top() >= list.top(), "{name}");
                    assert!(download.bounds().bottom() <= list.bottom(), "{name}");
                    for reading in [upload, download] {
                        assert!(
                            reading
                                .label()
                                .unwrap()
                                .ends_with(if sample.available.network {
                                    "/s"
                                } else {
                                    "—"
                                })
                        );
                        assert!(reading.bounds().left() >= list.left());
                        assert!(reading.bounds().right() <= list.right());
                    }
                    let load = window
                        .within("telemetry-layout-card")
                        .find(element("host-metric-value", 4));
                    assert_eq!(
                        load.label(),
                        Some(if sample.available.load && sample.load_1m.is_finite() {
                            "负载 0.50"
                        } else {
                            "负载 —"
                        })
                    );
                    for metric in [1, 2, 3, 4, 5] {
                        let reading = window
                            .within("telemetry-layout-card")
                            .find(element("host-metric-value", metric))
                            .bounds();
                        assert!(reading.left() >= middle.left(), "{name}: {metric}");
                        assert!(reading.right() <= middle.right(), "{name}: {metric}");
                        assert!(reading.bottom() <= middle.bottom(), "{name}: {metric}");
                    }
                }
            })
            .unwrap();
        }
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
    }

    #[gpui_kit::test]
    fn snapshot_metric_values_refresh_in_list_and_card_views(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| settings.language = AppLanguage::ZhCn)
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let hosts: Vec<_> = (0..6)
            .map(|index| {
                let mut ssh = SshHostConfig::new("127.0.0.1", 22, "test");
                // A missing jump host makes the refresh stop before opening any network connection.
                ssh.proxy_jump.push(ProxyJumpSpec::HostId(Uuid::new_v4()));
                vault
                    .save_host(HostProfile {
                        meta: VaultRecordMeta::new(Uuid::nil()),
                        name: format!("fixture-{index}"),
                        group_id: None,
                        tags: Vec::new(),
                        protocol: ProtocolConfig::Ssh(ssh),
                        notes: None,
                        appearance: Default::default(),
                    })
                    .unwrap()
            })
            .collect();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, fixture) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(900.), px(600.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let shell = cx.new(|cx| {
                        AppShell::new(
                            Arc::new(SessionRegistry::new()),
                            vault,
                            settings,
                            Arc::new(RwLock::new(ThemeRegistry::new())),
                            runtime.handle().clone(),
                            window,
                            cx,
                        )
                    });
                    cx.new(|_| SnapshotFixture {
                        shell,
                        hosts: hosts.clone(),
                        snapshot: ready_snapshot(sample()),
                        parent_clicks: 0,
                    })
                },
            )
            .unwrap()
        });

        let metric_id = |index: usize, metric: usize| {
            SharedString::from(format!(
                "host-metric-value-{}-{metric}",
                hosts[index].meta.id
            ))
        };
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            for index in 3..hosts.len() {
                for metric in 0..HostMetric::LIST.len() {
                    assert!(window.find(metric_id(index, metric)).visible());
                }
                assert!(
                    window
                        .try_find(metric_id(index, HostMetric::Accelerators as usize))
                        .is_none(),
                    "card view should not render the GPU/NPU metric"
                );
            }
            for (index, metric) in [1, 2, 3, 1, 2, 3].into_iter().enumerate() {
                let value = window.find(metric_id(index, metric));
                assert!(value.visible());
                assert!(value.label().unwrap().contains("点击重新获取"));
                assert!(
                    window
                        .try_find(SharedString::from(format!(
                            "host-telemetry-action-{}",
                            hosts[index].meta.id
                        )))
                        .is_none()
                );
            }
            window.hover(metric_id(0, 1), cx);
        })
        .unwrap();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let tooltip = window.find("host-metric-refresh-tooltip");
            assert!(tooltip.visible());
            assert_eq!(tooltip.label(), Some("点击重新获取"));
            for (index, metric) in [1, 2, 3, 1, 2, 3].into_iter().enumerate() {
                window.click(metric_id(index, metric), cx);
                let shell = &fixture.read(cx).shell;
                assert!(matches!(
                    shell
                        .read(cx)
                        .host_telemetry_probes
                        .snapshot(&hosts[index].meta.id),
                    OneShotSnapshot::RequiresSession
                ));
                assert_eq!(
                    fixture.read(cx).parent_clicks,
                    0,
                    "metric clicks must be consumed"
                );
            }
            window.remove_window();
        })
        .unwrap();
    }

    #[test]
    fn live_metrics_hide_status_but_other_states_remain_visible() {
        let lang = ResolvedLanguage::ZhCn;
        assert_eq!(
            monitor_status_label(lang, &MonitorStatus::Polling, true, true),
            None
        );
        assert_eq!(
            monitor_status_label(lang, &MonitorStatus::Polling, true, false),
            Some("已过期")
        );
        assert_eq!(
            monitor_status_label(lang, &MonitorStatus::Polling, false, true),
            Some("采样中…")
        );
        assert_eq!(
            monitor_status_label(lang, &MonitorStatus::Error("failed".into()), true, true),
            Some("采样失败")
        );
        assert_eq!(
            monitor_status_label(lang, &MonitorStatus::Unsupported, false, false),
            Some("不支持")
        );
    }
}
