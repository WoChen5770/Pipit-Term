use gpui_kit::*;
use pipit_core::{AuthMethod, HostProfile, ProtocolConfig, VaultRecordMeta};
use uuid::Uuid;

use super::AppShell;

impl AppShell {
    pub(super) fn home_connect_protocol(&self, cx: &App) -> Option<ProtocolConfig> {
        if self.workspace_ui_locked() {
            return None;
        }
        let input = self.host_filter_input.read(cx);
        if input.is_composing() {
            return None;
        }
        let fallback =
            std::env::var(if cfg!(windows) { "USERNAME" } else { "USER" }).unwrap_or_default();
        pipit_core::quick_connect::parse_quick_connect(&input.value(), &fallback)
    }

    pub(super) fn submit_home_omnibox(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_hosts_inventory() || !self.ensure_workspace_ui_access(window, cx) {
            return false;
        }
        let Some(protocol) = self.home_connect_protocol(cx) else {
            return false;
        };
        if let ProtocolConfig::Ssh(mut ssh) = protocol {
            let title = pipit_core::connection_address(&ssh.username, &ssh.hostname, ssh.port);
            ssh.keepalive_secs = self.settings.ssh_defaults.default_keepalive_secs;
            ssh.auth = AuthMethod::Prompt;
            self.launch_ssh_session(title, None, ssh, None, true, false, window, cx);
        } else {
            let mut protocol = protocol;
            if let ProtocolConfig::Mosh(ref mut mosh) = protocol {
                mosh.ssh.keepalive_secs = self.settings.ssh_defaults.default_keepalive_secs;
            }
            let mut meta = VaultRecordMeta::new(Uuid::nil());
            meta.id = Uuid::nil();
            let mut host = HostProfile {
                meta,
                name: String::new(),
                group_id: None,
                tags: Vec::new(),
                protocol,
                appearance: Default::default(),
                notes: None,
            };
            host.name = host.connection_address();
            self.launch_saved_host(&host, window, cx);
        }
        self.host_filter_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        true
    }
}
