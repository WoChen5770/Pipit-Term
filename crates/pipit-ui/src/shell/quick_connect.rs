use std::collections::HashMap;

use pipit_ui_controls::Button;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    AuthMethod, HostGroup, HostProfile, ProtocolConfig, QuickConnectTarget, SessionId,
    VaultRecordMeta, connection_address, fuzzy_score, parse_temporary_ssh,
};
use uuid::Uuid;

use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3, SPACE_4};
use crate::i18n::tr;
use crate::ui_kit::{StatusChip, kbd_cap, modal_shell, small_input, status_chip};
use crate::ui_theme::UiSemanticPalette;

use super::{ActiveModal, AppShell};

struct Candidate {
    target: QuickConnectTarget,
    name: String,
    destination: String,
    source: String,
}

impl Candidate {
    fn score(&self, query: &str, tags: &[String]) -> Option<i32> {
        [&self.name, &self.destination, &self.source]
            .into_iter()
            .chain(tags)
            .filter_map(|field| fuzzy_score(query, field))
            .max()
    }
}

impl AppShell {
    pub(crate) fn open_quick_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_quick_connect(false, window, cx);
    }

    pub(crate) fn show_quick_connect(
        &mut self,
        temporary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_connection_picker(temporary, false, window, cx);
    }

    pub(super) fn open_remote_files_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_connection_picker(false, true, window, cx);
    }

    fn show_connection_picker(
        &mut self,
        temporary: bool,
        open_files: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        self.active_context_menu = None;
        let lang = self.lang();
        let placeholder = if open_files {
            tr(
                lang,
                "Search SSH hosts or type user@host:port",
                "搜索 SSH 主机或输入 user@host:port",
            )
        } else {
            quick_connect_placeholder(lang, temporary)
        };
        if let Some(ActiveModal::QuickConnect {
            query_input,
            temporary: mode,
            open_files: files,
            selected,
            ..
        }) = self.active_modal.as_mut()
        {
            *mode = temporary;
            *files = open_files;
            *selected = None;
            query_input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx);
            });
            window.focus(&query_input.focus_handle(cx), cx);
            cx.notify();
            return;
        }

        let previous_focus = window.focused(cx);
        let query_input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let sub = cx.subscribe(&query_input, |this, _, event, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(ActiveModal::QuickConnect { selected, .. }) = this.active_modal.as_mut()
            {
                *selected = None;
                cx.notify();
            }
        });

        window.focus(&query_input.focus_handle(cx), cx);
        self.active_modal = Some(ActiveModal::QuickConnect {
            query_input,
            temporary,
            open_files,
            selected: None,
            previous_focus,
            _sub: sub,
        });
        cx.notify();
    }

    fn quick_connect_host(
        &self,
        host: &HostProfile,
        target: QuickConnectTarget,
        source: String,
    ) -> Candidate {
        let address = match host.try_ssh_config() {
            Some(ssh) if ssh.username.is_empty() => match ssh.auth {
                AuthMethod::CredentialRef { credential_id } => self
                    .vault
                    .with_credential(credential_id, |record| {
                        connection_address(
                            record.username.as_deref().unwrap_or(""),
                            &ssh.hostname,
                            ssh.port,
                        )
                    })
                    .unwrap_or_else(|_| host.connection_address()),
                _ => host.connection_address(),
            },
            _ => host.connection_address(),
        };
        Candidate {
            target,
            name: host.name.clone(),
            destination: format!("{} · {address}", host.protocol.protocol_label()),
            source,
        }
    }

    fn quick_connect_candidates(
        &self,
        query: &str,
        temporary: bool,
        open_files: bool,
    ) -> Vec<Candidate> {
        let lang = self.lang();
        let query = query.trim();
        let temporary_result = parse_temporary_ssh(query, temporary, "")
            .map(|ssh| Candidate {
                name: tr(lang, "Temporary SSH", "临时 SSH").to_owned(),
                destination: format!("SSH · {}", ssh.display_label()),
                target: QuickConnectTarget::TemporarySsh(ssh),
                source: tr(lang, "Quick SSH", "临时连接").to_owned(),
            })
            .or_else(|| {
                (!open_files)
                    .then(|| pipit_core::AdbConfig::parse(query))
                    .flatten()
                    .map(|config| Candidate {
                        name: tr(lang, "Temporary ADB", "临时 ADB").into(),
                        destination: format!(
                            "ADB {} · {}",
                            config.target.mode_label(),
                            config.target.address()
                        ),
                        target: QuickConnectTarget::TemporaryAdb(config),
                        source: tr(lang, "Temporary connection", "临时连接").into(),
                    })
            });
        if temporary {
            return temporary_result.into_iter().collect();
        }

        let mut sessions: Vec<_> = self
            .registry
            .list()
            .into_iter()
            .rev()
            .filter(|session| session.state.is_active() && self.panels.contains_key(&session.id))
            .filter(|session| !open_files || self.session_supports_sftp(session.id))
            .filter_map(|session| {
                let protocol = match session.protocol_label.as_str() {
                    "Local PTY" => tr(lang, "Local PTY", "本地终端"),
                    "Workspace" => tr(lang, "Workspace", "工作区"),
                    other => other,
                };
                let destination = match session.destination {
                    Some(dest) => format!("{protocol} · {}", dest.address),
                    None => protocol.to_owned(),
                };
                let candidate = Candidate {
                    target: QuickConnectTarget::Session(session.id),
                    name: session.title,
                    destination,
                    source: tr(lang, "Active session", "活跃会话").to_owned(),
                };
                let groups: Vec<_> = session.group.into_iter().collect();
                candidate
                    .score(query, &groups)
                    .map(|score| (score, candidate))
            })
            .collect();
        sessions.sort_by_key(|(score, candidate)| {
            let focused = matches!(candidate.target, QuickConnectTarget::Session(id) if Some(id) == self.active_session);
            (std::cmp::Reverse(*score), !focused)
        });

        let saved = self.vault.list_hosts().unwrap_or_default();
        let groups = self.vault.list_groups().unwrap_or_default();
        let groups: HashMap<_, _> = groups.iter().map(|group| (group.meta.id, group)).collect();
        let mut hosts: Vec<_> = saved
            .iter()
            .filter(|host| !open_files || host.try_ssh_config().is_some())
            .filter_map(|host| {
                let recent = self
                    .recent_host_ids
                    .iter()
                    .position(|id| *id == host.meta.id);
                let source = group_path(&groups, host.group_id)
                    .unwrap_or_else(|| tr(lang, "Saved host", "已保存主机").to_owned());
                let candidate = self.quick_connect_host(
                    host,
                    QuickConnectTarget::SavedHost(host.meta.id),
                    source,
                );
                candidate
                    .score(query, &host.tags)
                    .map(|score| (recent, score, candidate))
            })
            .collect();
        if query.is_empty() {
            hosts.sort_by(|(recent_a, _, a), (recent_b, _, b)| {
                recent_a
                    .unwrap_or(usize::MAX)
                    .cmp(&recent_b.unwrap_or(usize::MAX))
                    .then_with(|| a.name.cmp(&b.name))
            });
        } else {
            hosts.sort_by(|(_, left, a), (_, right, b)| {
                right.cmp(left).then_with(|| a.name.cmp(&b.name))
            });
        }
        let profiles = hosts.into_iter().map(|(recent, score, mut candidate)| {
            if recent.is_some() && query.is_empty() {
                candidate.source =
                    format!("{} · {}", tr(lang, "Recent", "最近连接"), candidate.source);
            }
            (score, candidate)
        });
        let mut results: Vec<_> = sessions
            .into_iter()
            .take(if query.is_empty() { 5 } else { 8 })
            .chain(profiles)
            .map(|(_, candidate)| candidate)
            .take(12 - usize::from(temporary_result.is_some()))
            .collect();
        if !open_files {
            let mut snippets: Vec<_> = self
                .vault
                .list_snippets()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|snippet| {
                    let exact = !query.is_empty()
                        && (snippet.name.eq_ignore_ascii_case(query)
                            || snippet
                                .trigger
                                .as_deref()
                                .is_some_and(|t| t.eq_ignore_ascii_case(query)));
                    let candidate = Candidate {
                        target: QuickConnectTarget::Snippet(snippet.meta.id),
                        name: snippet.name,
                        destination: snippet.trigger.map_or_else(
                            || snippet.body.lines().next().unwrap_or("").to_owned(),
                            |t| format!("{t} + Tab"),
                        ),
                        source: tr(lang, "Snippet", "快捷片段").to_owned(),
                    };
                    candidate
                        .score(query, &snippet.tags)
                        .map(|score| (exact, score, candidate))
                })
                .collect();
            snippets.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| a.2.name.cmp(&b.2.name))
            });
            let (exact, other): (Vec<_>, Vec<_>) =
                snippets.into_iter().partition(|(exact, _, _)| *exact);
            results.splice(0..0, exact.into_iter().map(|(_, _, candidate)| candidate));
            results.extend(other.into_iter().take(6).map(|(_, _, candidate)| candidate));
        }
        results.extend(temporary_result);
        results
    }

    pub(super) fn handle_quick_connect_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ActiveModal::QuickConnect {
            query_input,
            temporary,
            open_files,
            selected,
            ..
        }) = self.active_modal.as_ref()
        else {
            return;
        };
        let input = query_input.read(cx);
        if input.is_composing() {
            return;
        }
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            self.dismiss_modal(window, cx);
        } else if matches!(key, "up" | "down" | "enter") {
            let candidates = self.quick_connect_candidates(&input.value(), *temporary, *open_files);
            let index = selected_index(&candidates, selected.as_ref());
            if key == "enter" {
                if let Some(candidate) = index.and_then(|index| candidates.get(index)) {
                    self.execute_quick_connect(candidate.target.clone(), window, cx);
                }
            } else if !candidates.is_empty() {
                let next = match (key, index) {
                    ("up", Some(index)) => (index + candidates.len() - 1) % candidates.len(),
                    (_, Some(index)) => (index + 1) % candidates.len(),
                    _ => 0,
                };
                if let Some(ActiveModal::QuickConnect { selected, .. }) = self.active_modal.as_mut()
                {
                    *selected = Some(candidates[next].target.clone());
                    cx.notify();
                }
            }
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn execute_quick_connect(
        &mut self,
        target: QuickConnectTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ActiveModal::QuickConnect {
            query_input,
            open_files,
            ..
        }) = self.active_modal.as_ref()
        else {
            return;
        };
        if query_input.read(cx).is_composing() {
            return;
        }
        let open_files = *open_files;
        self.dismiss_modal(window, cx);
        match target {
            QuickConnectTarget::Snippet(id) => {
                if !open_files {
                    self.show_snippets_library(cx);
                    self.select_snippet(id, window, cx);
                    self.focus_snippet_parameter(window, cx);
                }
            }
            QuickConnectTarget::Session(id) => {
                self.select_session_tab(id, window, cx);
                if open_files {
                    self.show_remote_files_workspace(id, cx);
                }
            }
            QuickConnectTarget::SavedHost(id) => {
                if let Ok(hosts) = self.vault.list_hosts()
                    && let Some(host) = hosts.iter().find(|host| host.meta.id == id)
                {
                    self.launch_saved_host_with_files(host, open_files, window, cx);
                }
            }
            QuickConnectTarget::TemporarySsh(target) => {
                let mut config = target.to_ssh_config();
                config.keepalive_secs = self.settings.ssh_defaults.default_keepalive_secs;
                self.launch_ssh_session(
                    target.display_label(),
                    None,
                    config,
                    None,
                    true,
                    open_files,
                    window,
                    cx,
                );
            }
            QuickConnectTarget::TemporaryAdb(config) => {
                let address = config.target.address();
                self.launch_adb_session(
                    address.clone(),
                    None,
                    config,
                    pipit_core::SessionDestination {
                        host_profile_id: None,
                        address,
                        temporary_ssh: false,
                    },
                    None,
                    window,
                    cx,
                );
            }
        }
    }

    pub(super) fn temporary_ssh_profile(&self, id: SessionId) -> Option<HostProfile> {
        let metadata = self.registry.get(id)?.metadata();
        if metadata.ephemeral {
            return None;
        }
        let destination = metadata.destination?;
        if !destination.temporary_ssh || destination.host_profile_id.is_some() {
            return None;
        }
        let target = parse_temporary_ssh(&destination.address, true, "")?;
        let mut meta = VaultRecordMeta::new(Uuid::nil());
        meta.id = Uuid::nil();
        Some(HostProfile {
            meta,
            name: target.display_label(),
            group_id: None,
            tags: Vec::new(),
            protocol: ProtocolConfig::Ssh(target.to_ssh_config()),
            appearance: Default::default(),
            notes: None,
        })
    }

    pub(super) fn save_temporary_ssh(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.temporary_ssh_profile(id) {
            self.open_host_editor(Some(&draft), window, cx);
        }
    }

    pub(super) fn render_quick_connect_modal(
        &self,
        query_input: &Entity<InputState>,
        temporary: bool,
        open_files: bool,
        selected: Option<&QuickConnectTarget>,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let query = query_input.read(cx).value();
        let candidates = self.quick_connect_candidates(&query, temporary, open_files);
        let candidate_count = candidates.len();
        let selected = selected_index(&candidates, selected);
        // `56px` search header: accent command icon, title, ESC cap, then the input.
        let soft_accent_ink = palette.accent_ink(palette.popover.blend(palette.accent_soft));
        let header = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_2))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .h(px(56.0 - SPACE_4))
                    .justify_between()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(20.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(palette.radius_badge())
                                    .bg(palette.accent_soft)
                                    .child(
                                        Icon::new(if open_files {
                                            IconName::Folder
                                        } else {
                                            IconName::Search
                                        })
                                        .xsmall()
                                        .text_color(soft_accent_ink),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(palette.font_subtitle())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(if open_files {
                                        tr(lang, "Choose SSH Host", "选择 SSH 主机")
                                    } else if temporary {
                                        tr(lang, "Temporary SSH", "临时 SSH")
                                    } else {
                                        tr(lang, "Quick Connect", "快速连接")
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(SPACE_1))
                            .when(!open_files, |row| {
                                row.child(
                                    Button::new("quick-connect-mode")
                                        .small()
                                        .outline()
                                        .rounded(palette.radius_control())
                                        .label(if temporary {
                                            tr(lang, "Search hosts", "搜索主机")
                                        } else {
                                            tr(lang, "Temporary SSH", "临时连接")
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.show_quick_connect(!temporary, window, cx);
                                        })),
                                )
                            })
                            .child(kbd_cap("ESC", false, &palette)),
                    ),
            )
            .child(small_input(query_input).cleanable(true))
            // Parsed-target preview chip: `ssh · user · host · :port`.
            .when_some(
                parsed_target_chip(&candidates, lang),
                |el, (parts, label)| {
                    let host_index = parts.len().saturating_sub(2);
                    el.child(
                        h_flex()
                            .id("quick-connect-parsed-preview")
                            .w_full()
                            .min_w_0()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(SPACE_1))
                            .px(px(SPACE_2))
                            .py(px(SPACE_1))
                            .rounded(palette.radius_control())
                            .bg(palette.accent_soft)
                            .border_1()
                            .border_color(palette.border_hairline)
                            .aria_label(label)
                            .children(parts.into_iter().enumerate().map(|(index, part)| {
                                let is_port = part.starts_with(':');
                                let is_host = !is_port && index == host_index;
                                h_flex()
                                    .items_center()
                                    .gap(px(SPACE_1))
                                    .when(is_host, |item| item.min_w_0())
                                    .when(!is_host, |item| item.flex_shrink_0())
                                    .when(index > 0, |item| {
                                        item.child(
                                            div()
                                                .flex_shrink_0()
                                                .size(px(3.0))
                                                .rounded_full()
                                                .bg(palette.text_faint),
                                        )
                                    })
                                    .child(
                                        div()
                                            .when(is_host, |text| text.min_w_0().truncate())
                                            .when(!is_host, |text| text.flex_shrink_0())
                                            .font_family(ui_mono_font())
                                            .text_size(palette.font_caption())
                                            .when(is_port, |text| {
                                                text.font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(soft_accent_ink)
                                            })
                                            .when(!is_port, |text| {
                                                text.text_color(palette.text_secondary)
                                            })
                                            .child(part),
                                    )
                            })),
                    )
                },
            );

        let mut body = v_flex().w_full().min_w_0().gap(px(SPACE_1));
        if candidates.is_empty() {
            let status = if open_files {
                tr(
                    lang,
                    "Choose an SSH host or enter user@host:port.",
                    "选择 SSH 主机或输入 user@host:port。",
                )
            } else if temporary {
                tr(
                    lang,
                    "Enter a username and host, for example user@host:22.",
                    "请输入用户名和主机，例如 user@host:22。",
                )
            } else if query.trim().is_empty() {
                tr(
                    lang,
                    "No recent hosts or active sessions.",
                    "暂无最近连接或活跃会话。",
                )
            } else {
                tr(
                    lang,
                    "No matching hosts or sessions.",
                    "没有匹配的主机或会话。",
                )
            };
            body = body.child(
                div()
                    .p(px(SPACE_3))
                    .text_size(palette.font_body())
                    .text_color(palette.text_muted)
                    .child(status),
            );
        }
        let mut previous_group: Option<u8> = None;
        for (index, candidate) in candidates.into_iter().enumerate() {
            let target = candidate.target.clone();
            let group = candidate_group(&candidate);
            let is_first = previous_group != Some(group);
            if is_first && previous_group.is_some() {
                body = body.child(
                    div()
                        .w_full()
                        .my(px(SPACE_1))
                        .h(px(1.0))
                        .bg(palette.border_hairline),
                );
            }
            if is_first {
                body = body.child(
                    div()
                        .w_full()
                        .px(px(SPACE_2))
                        .pt(px(SPACE_1))
                        .pb(px(2.0))
                        .text_size(palette.font_caption())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_muted)
                        .child(candidate_group_label(group, lang)),
                );
            }
            previous_group = Some(group);
            let highlighted = selected == Some(index);
            body = body.child(
                h_flex()
                    .id(("quick-connect-result", index))
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .px(px(SPACE_2))
                    .py(px(SPACE_2))
                    .rounded(palette.radius_control())
                    .when(highlighted, |row| row.bg(palette.accent_soft))
                    .when(!highlighted, |row| row.hover(|row| row.bg(palette.hover)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.execute_quick_connect(target.clone(), window, cx);
                    }))
                    // `accent` icon badge, tinted to reflect the row selection state.
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(22.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(palette.radius_badge())
                            .bg(if highlighted {
                                palette.accent
                            } else {
                                palette.accent_soft
                            })
                            .child(Icon::new(group_icon(group)).xsmall().text_color(
                                if highlighted {
                                    palette.accent_fg
                                } else {
                                    soft_accent_ink
                                },
                            )),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(palette.font_body())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(candidate.name),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(palette.font_caption())
                                    .text_color(palette.text_muted)
                                    .child(candidate.destination),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(SPACE_1))
                            .when(!candidate.source.is_empty(), |row| {
                                row.child(status_chip(
                                    candidate.source,
                                    if highlighted {
                                        StatusChip::Accent
                                    } else {
                                        StatusChip::Neutral
                                    },
                                    &palette,
                                ))
                            })
                            .when(highlighted, |el| el.child(kbd_cap("↵", false, &palette))),
                    ),
            );
        }

        let footer = h_flex()
            .w_full()
            .min_w_0()
            .justify_between()
            .items_center()
            .gap(px(SPACE_2))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(SPACE_1))
                    .child(kbd_cap("↑↓", false, &palette))
                    .child(kbd_cap("↵", false, &palette))
                    .child(
                        div()
                            .pl(px(SPACE_1))
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(lang, "Navigate · Open / Connect", "选择 · 打开 / 连接")),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(ui_mono_font())
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(format!(
                        "{candidate_count} {}",
                        if candidate_count == 1 {
                            tr(lang, "entry", "个条目")
                        } else {
                            tr(lang, "entries", "个条目")
                        }
                    )),
            )
            .into_any_element();

        modal_shell(
            "modal-quick-connect-scroll",
            px(560.0),
            viewport,
            &palette,
            header,
            body,
            Some(footer),
        )
        .into_any_element()
    }
}

/// Candidate buckets rendered as grouped sections: active sessions first, then
/// recent hosts, then everything else that matched.
const GROUP_ACTIVE: u8 = 0;
const GROUP_RECENT: u8 = 1;
const GROUP_OTHER: u8 = 2;
const GROUP_SNIPPETS: u8 = 3;
const GROUP_TEMPORARY: u8 = 4;

fn candidate_group(candidate: &Candidate) -> u8 {
    match &candidate.target {
        QuickConnectTarget::Snippet(_) => GROUP_SNIPPETS,
        QuickConnectTarget::Session(_) => GROUP_ACTIVE,
        QuickConnectTarget::TemporarySsh(_) | QuickConnectTarget::TemporaryAdb(_) => {
            GROUP_TEMPORARY
        }
        _ if candidate.source.contains("RECENT")
            || candidate.source.contains("Recent")
            || candidate.source.contains("最近") =>
        {
            GROUP_RECENT
        }
        _ => GROUP_OTHER,
    }
}

fn candidate_group_label(group: u8, lang: pipit_core::ResolvedLanguage) -> &'static str {
    match group {
        GROUP_ACTIVE => tr(lang, "Active Sessions", "活跃会话"),
        GROUP_RECENT => tr(lang, "Recent Connections", "最近连接"),
        GROUP_SNIPPETS => tr(lang, "Snippets", "快捷片段"),
        GROUP_TEMPORARY => tr(lang, "Quick Connect", "临时连接"),
        _ => tr(lang, "Saved Hosts", "已保存主机"),
    }
}

fn group_icon(group: u8) -> IconName {
    match group {
        GROUP_ACTIVE | GROUP_TEMPORARY => IconName::SquareTerminal,
        GROUP_RECENT => IconName::Globe,
        GROUP_SNIPPETS => IconName::FileText,
        _ => IconName::Folder,
    }
}

/// Build the parsed-target preview chip parts (`ssh`, `user`, `host`, `:port`) and
/// the flattened label used for the accessible name.
fn parsed_target_chip(
    candidates: &[Candidate],
    _lang: pipit_core::ResolvedLanguage,
) -> Option<(Vec<String>, String)> {
    if let Some(config) = candidates
        .iter()
        .find_map(|candidate| match &candidate.target {
            QuickConnectTarget::TemporaryAdb(config) => Some(config),
            _ => None,
        })
    {
        let parts = vec![
            "ADB".into(),
            config.target.mode_label().into(),
            config.target.address(),
        ];
        return Some((parts.clone(), parts.join(" · ")));
    }
    let candidate = candidates
        .iter()
        .find(|candidate| matches!(candidate.target, QuickConnectTarget::TemporarySsh(_)))?;
    let QuickConnectTarget::TemporarySsh(ssh) = &candidate.target else {
        return None;
    };
    let mut parts = vec!["ssh".to_owned()];
    if !ssh.username.is_empty() {
        parts.push(ssh.username.clone());
    }
    parts.push(ssh.hostname.clone());
    parts.push(format!(":{}", ssh.port));
    let label = parts.join(" · ");
    Some((parts, label))
}

fn quick_connect_placeholder(lang: pipit_core::ResolvedLanguage, temporary: bool) -> &'static str {
    if temporary {
        tr(
            lang,
            "Enter SSH or adb usb:serial / adb tcp:host:port",
            "输入 SSH 或 adb usb:序列号 / adb tcp:主机:端口",
        )
    } else {
        tr(
            lang,
            "Search hosts / snippets or type user@host:port",
            "搜索主机 / 快捷片段，或输入 user@host:port",
        )
    }
}

#[cfg(test)]
mod adb_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn temporary_adb_preview_has_a_protocol_mode_and_exact_target() {
        let config = pipit_core::AdbConfig::parse("adb usb:device-one").unwrap();
        let candidate = Candidate {
            target: QuickConnectTarget::TemporaryAdb(config),
            name: "Temporary ADB".into(),
            destination: "ADB USB · device-one".into(),
            source: "Temporary connection".into(),
        };
        assert_eq!(candidate_group(&candidate), GROUP_TEMPORARY);
        let (parts, label) =
            parsed_target_chip(&[candidate], pipit_core::ResolvedLanguage::En).unwrap();
        assert_eq!(parts, ["ADB", "USB", "device-one"]);
        assert_eq!(label, "ADB · USB · device-one");
    }
}

fn selected_index(
    candidates: &[Candidate],
    selected: Option<&QuickConnectTarget>,
) -> Option<usize> {
    match selected {
        Some(selected) => candidates
            .iter()
            .position(|candidate| &candidate.target == selected),
        None => (!candidates.is_empty()).then_some(0),
    }
}

fn group_path(groups: &HashMap<Uuid, &HostGroup>, mut id: Option<Uuid>) -> Option<String> {
    let mut parents = Vec::new();
    while let Some(group) = id.and_then(|id| groups.get(&id)) {
        if parents.len() == groups.len() {
            break;
        }
        parents.push(group.name.as_str());
        id = group.parent_id;
    }
    parents.reverse();
    (!parents.is_empty()).then(|| parents.join(" / "))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, EntityInputHandler, Focusable, TestAppContext, WindowOptions};
    use parking_lot::RwLock;
    use pipit_core::{CoreResult, SessionRegistry, SettingsStore, TerminalSize, TerminalTransport};
    use pipit_vault::{VaultService, VaultStore};

    use super::{ActiveModal, AppShell};
    use crate::themes::ThemeRegistry;

    struct TestTerminal;

    impl TerminalTransport for TestTerminal {
        fn write(&self, _: &[u8]) -> CoreResult<()> {
            Ok(())
        }
        fn resize(&self, _: TerminalSize) -> CoreResult<()> {
            Ok(())
        }
        fn take_output_rx(
            &self,
        ) -> Option<tokio::sync::mpsc::Receiver<pipit_core::TransportOutput>> {
            None
        }
        fn close(&self) -> CoreResult<()> {
            Ok(())
        }
        fn protocol_label(&self) -> &'static str {
            "Local"
        }
    }

    #[gpui_kit::test]
    fn search_miss_and_ime_enter_do_not_connect_and_session_selection_restores_focus(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let test_dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(test_dir.path().join("settings.json")));
        let store = VaultStore::open_in_memory().unwrap();
        let vault =
            Arc::new(VaultService::open_with_options(store, Default::default(), None).unwrap());
        let registry = Arc::new(SessionRegistry::new());
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        registry.clone(),
                        vault,
                        settings,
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
            shell.update(cx, |shell, cx| {
                for title in ["first", "second"] {
                    shell.mount_terminal_transport(
                        title.to_owned(),
                        None,
                        None,
                        Arc::new(TestTerminal),
                        TerminalSize::default(),
                        None,
                        window,
                        cx,
                    );
                }
                shell.restore_workspace_focus(window, cx);
                shell.open_quick_connect(window, cx);
            });
            let ActiveModal::QuickConnect { previous_focus, .. } =
                shell.read(cx).active_modal.as_ref().unwrap()
            else {
                panic!("expected quick connect")
            };
            let previous_focus = previous_focus.clone().unwrap();
            window.render_frame(cx);
            window.input("qqq-no-match", cx);
            window.press("enter", cx);
            assert!(matches!(
                shell.read(cx).active_modal,
                Some(ActiveModal::QuickConnect { .. })
            ));
            assert!(shell.read(cx).toast_message.is_none());
            window.press("escape", cx);
            assert_eq!(window.focused(cx), Some(previous_focus));

            shell.update(cx, |shell, cx| shell.open_quick_connect(window, cx));
            let ActiveModal::QuickConnect { query_input, .. } =
                shell.read(cx).active_modal.as_ref().unwrap()
            else {
                panic!("expected quick connect")
            };
            let input = query_input.clone();
            input.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "ops@node", None, window, cx);
                assert!(state.is_composing());
            });
            window.render_frame(cx);
            window.press("enter", cx);
            assert!(matches!(
                shell.read(cx).active_modal,
                Some(ActiveModal::QuickConnect { .. })
            ));
            assert!(shell.read(cx).toast_message.is_none());
            input.update(cx, |state, cx| state.set_value("", window, cx));

            let sessions = registry.list();
            let current = shell.read(cx).active_session.unwrap();
            let other = sessions
                .into_iter()
                .find(|meta| meta.id != current)
                .unwrap()
                .id;
            window.render_frame(cx);
            window.press("down", cx);
            window.press("enter", cx);
            assert_eq!(shell.read(cx).active_session, Some(other));
            assert_eq!(registry.list().len(), 2);

            // The Hosts Hub input sees key-down before the input control commits marked text.
            shell.update(cx, |shell, cx| shell.focus_hosts_home(window, cx));
            let input = shell.read(cx).host_filter_input.clone();
            window.focus(&input.read(cx).focus_handle(cx), cx);
            input.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "ops@127.0.0.1", None, window, cx);
                assert!(state.is_composing());
            });
            window.render_frame(cx);
            window.press("enter", cx);
            assert_eq!(registry.list().len(), 2);
            assert!(shell.read(cx).is_hosts_inventory());
            assert!(window.try_find("home-src-all").is_some());
            assert!(window.try_find("home-src-ssh-config").is_none());
            shell.update(cx, |shell, cx| {
                shell.vault.initialize("fixture password").unwrap();
                let mut snippet =
                    pipit_core::SnippetRecord::new("Java output", "System.out.println()");
                snippet.trigger = Some("sout".into());
                snippet.mode = pipit_core::SnippetExecutionMode::Execute;
                shell.vault.save_snippet(snippet).unwrap();
                shell.open_quick_connect(window, cx);
            });
            let ActiveModal::QuickConnect { query_input, .. } =
                shell.read(cx).active_modal.as_ref().unwrap()
            else {
                panic!("picker");
            };
            let input = query_input.clone();
            input.update(cx, |input, cx| input.set_value("sout", window, cx));
            window.render_frame(cx);
            window.press("enter", cx);
            window.render_frame(cx);
            assert!(shell.read(cx).snippets.library);
            assert_eq!(registry.list().len(), 2);
            window.click("snippet-copy", cx);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().unwrap(),
                "System.out.println()"
            );
        })
        .unwrap();
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
        drop(shell);
        drop(runtime);
    }
}
