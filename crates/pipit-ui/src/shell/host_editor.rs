use gpui_kit::base::Popover;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::color_picker::{ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    AuthMethod, DesktopScalingMode, HostAppearance, HostProfile, MoshConfig, MoshPredictionPolicy,
    ProtocolConfig, ProxyJumpSpec, RdpConfig, ResolvedLanguage, RgbColor, SecretText, SerialConfig,
    SshHostConfig, SshProxyConfig, TelnetConfig, TerminalSize, TotpConfig, VaultRecordMeta,
    VncConfig,
};
use pipit_transport::{SshAttempt, SshFailure, SshProgress, SshTransport, discover_serial_ports};
use uuid::Uuid;

use crate::actions::{shortcut_label, ui_mono_font};
use crate::design_tokens::{
    FONT_CAPTION_PX, SPACE_1, SPACE_2, SPACE_3, SPACE_4, SPACE_5, protocol_badge_colors,
};
use crate::i18n::tr;
use crate::ui_kit::{
    inset_group_card, inset_group_divider, kbd_cap, segmented_option, segmented_shell, small_input,
    small_switch,
};
use crate::ui_theme::UiSemanticPalette;

use super::{
    ActiveModal, AppShell, ShellAsyncMessage,
    home_page::{ancestry, group_path_labels},
    host_color::{
        HostColorAction, HostColorPickerSpec, host_color_picker, hsla_from_rgb, rgb_color_from_hsla,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorDropdown {
    Group,
    Tags,
    ProxyJump,
    Keepalive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorKeepalive {
    Interval(u64),
    Custom,
}

impl EditorKeepalive {
    fn from_seconds(seconds: u64) -> Self {
        match seconds {
            0 | 10 | 30 | 60 => Self::Interval(seconds),
            _ => Self::Custom,
        }
    }

    fn seconds(self, custom: &str) -> Result<u64, EditorError> {
        match self {
            Self::Interval(seconds) => Ok(seconds),
            Self::Custom => custom
                .trim()
                .parse()
                .ok()
                .filter(|seconds| *seconds >= 5)
                .ok_or(EditorError::Keepalive),
        }
    }
}

enum HostEditorTest {
    Running {
        attempt: SshAttempt,
        progress: Option<SshProgress>,
    },
    Succeeded,
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorProtocolKind {
    Ssh,
    Mosh,
    Serial,
    Telnet,
    Rdp,
    Vnc,
}

impl EditorProtocolKind {
    const ALL: [Self; 6] = [
        Self::Ssh,
        Self::Mosh,
        Self::Serial,
        Self::Telnet,
        Self::Rdp,
        Self::Vnc,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Ssh => "SSH",
            Self::Mosh => "Mosh",
            Self::Serial => "Serial",
            Self::Telnet => "Telnet",
            Self::Rdp => "RDP",
            Self::Vnc => "VNC",
        }
    }

    fn default_port(self) -> Option<u16> {
        match self {
            Self::Ssh | Self::Mosh => Some(22),
            Self::Serial => None,
            Self::Telnet => Some(23),
            Self::Rdp => Some(3389),
            Self::Vnc => Some(5900),
        }
    }

    fn uses_ssh(self) -> bool {
        matches!(self, Self::Ssh | Self::Mosh)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorAuthKind {
    Agent,
    Password,
    PrivateKeyFile,
    StoredPrivateKey,
    CredentialRef,
    Prompt,
}

impl EditorAuthKind {
    fn label(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::Agent => "SSH Agent",
            Self::Password => tr(lang, "Password", "密码"),
            Self::PrivateKeyFile => tr(lang, "Key File", "密钥文件"),
            Self::StoredPrivateKey => tr(lang, "Existing Private Key", "现有私钥"),
            Self::CredentialRef => tr(lang, "Existing authentication", "原有验证方式"),
            Self::Prompt => tr(lang, "Ask on Connect", "连接时询问"),
        }
    }
}

fn port_after_switch(
    old: EditorProtocolKind,
    new: EditorProtocolKind,
    port: &str,
) -> Option<String> {
    let trimmed = port.trim();
    (trimmed.is_empty()
        || old
            .default_port()
            .is_some_and(|default| trimmed.parse() == Ok(default)))
    .then(|| {
        new.default_port()
            .map(|port| port.to_string())
            .unwrap_or_default()
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorError {
    Hostname,
    Port,
    SerialDevice,
    Baud,
    Username,
    Password,
    KeyFile,
    Credential,
    Proxy,
    Keepalive,
}

impl EditorError {
    fn message(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::Hostname => tr(
                lang,
                "Enter a hostname or IP address.",
                "请输入主机名或 IP 地址。",
            ),
            Self::Port => tr(
                lang,
                "Enter a port between 1 and 65535.",
                "请输入 1 到 65535 之间的端口。",
            ),
            Self::SerialDevice => tr(lang, "Enter a serial device path.", "请输入串口设备路径。"),
            Self::Baud => tr(
                lang,
                "Enter a positive baud rate.",
                "请输入大于零的波特率。",
            ),
            Self::Username => tr(lang, "Enter a username.", "请输入用户名。"),
            Self::Password => tr(lang, "Enter a password.", "请输入密码。"),
            Self::KeyFile => tr(
                lang,
                "Enter the private key file path.",
                "请输入私钥文件路径。",
            ),
            Self::Credential => tr(
                lang,
                "The existing credential is unavailable. Choose another authentication method.",
                "原有凭证不可用，请选择其他验证方式。",
            ),
            Self::Proxy => tr(
                lang,
                "Enter an HTTP or SOCKS5 proxy address.",
                "请输入 HTTP 或 SOCKS5 代理地址。",
            ),
            Self::Keepalive => tr(
                lang,
                "Enter a keepalive interval of at least 5 seconds.",
                "请输入不少于 5 秒的保活间隔。",
            ),
        }
    }
}

fn network_port(protocol: EditorProtocolKind, host: &str, port: &str) -> Result<u16, EditorError> {
    if host.is_empty() || host.contains(|ch: char| ch.is_whitespace() || matches!(ch, '/' | '@')) {
        return Err(EditorError::Hostname);
    }
    if port.is_empty() {
        return protocol.default_port().ok_or(EditorError::Port);
    }
    port.parse()
        .ok()
        .filter(|port| *port != 0)
        .ok_or(EditorError::Port)
}

fn serial_baud(device: &str, baud: &str) -> Result<u32, EditorError> {
    if device.is_empty() {
        return Err(EditorError::SerialDevice);
    }
    baud.parse()
        .ok()
        .filter(|baud| *baud != 0)
        .ok_or(EditorError::Baud)
}

fn validate_ssh_auth(
    kind: EditorAuthKind,
    username: &str,
    password: &str,
    key_file: &str,
    credential_id: Option<Uuid>,
) -> Result<(), EditorError> {
    match kind {
        EditorAuthKind::CredentialRef if credential_id.is_none() => Err(EditorError::Credential),
        EditorAuthKind::CredentialRef => Ok(()),
        _ if username.is_empty() => Err(EditorError::Username),
        EditorAuthKind::Password if password.is_empty() => Err(EditorError::Password),
        EditorAuthKind::PrivateKeyFile if key_file.is_empty() => Err(EditorError::KeyFile),
        _ => Ok(()),
    }
}

fn unbracket_host(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
}

fn parse_proxy(value: &str, secret: &str) -> Result<Option<SshProxyConfig>, EditorError> {
    if value.is_empty() && secret.is_empty() {
        return Ok(None);
    }
    let (scheme, address) = value.split_once("://").ok_or(EditorError::Proxy)?;
    let target = pipit_core::parse_temporary_ssh(address, true, "_").ok_or(EditorError::Proxy)?;
    let username = address.contains('@').then_some(target.username);
    if username.is_none() && !secret.is_empty() {
        return Err(EditorError::Proxy);
    }
    let password = (!secret.is_empty()).then(|| SecretText::new(secret));
    let host = target.hostname;
    let host_port = address
        .rsplit_once('@')
        .map_or(address, |(_, host)| host);
    let explicit_port = host_port
        .rsplit_once(']')
        .map_or(host_port, |(_, tail)| tail)
        .contains(':');
    Ok(Some(match scheme {
        "http" => SshProxyConfig::HttpConnect {
            host,
            port: if explicit_port { target.port } else { 8080 },
            username,
            password,
        },
        "socks5" => SshProxyConfig::Socks5 {
            host,
            port: if explicit_port { target.port } else { 1080 },
            username,
            password,
        },
        _ => return Err(EditorError::Proxy),
    }))
}

fn ssh_config(protocol: &ProtocolConfig) -> Option<&SshHostConfig> {
    match protocol {
        ProtocolConfig::Ssh(ssh) | ProtocolConfig::Mosh(MoshConfig { ssh, .. }) => Some(ssh),
        _ => None,
    }
}

pub(crate) struct HostEditor {
    existing: Option<HostProfile>,
    protocol: EditorProtocolKind,
    group_id: Option<Uuid>,
    selected_tags: Vec<String>,
    new_group_input: Entity<InputState>,
    new_tag_input: Entity<InputState>,
    open_dropdown: Option<EditorDropdown>,
    auth: EditorAuthKind,
    credential_id: Option<Uuid>,
    name: Entity<InputState>,
    notes: Entity<InputState>,
    color: Option<RgbColor>,
    color_picker: Entity<ColorPickerState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    key_file: Entity<InputState>,
    rdp_password: Entity<InputState>,
    vnc_password: Entity<InputState>,
    proxy_jumps: Vec<ProxyJumpSpec>,
    proxy: Entity<InputState>,
    proxy_password: Entity<InputState>,
    totp: Entity<InputState>,
    keepalive: EditorKeepalive,
    custom_keepalive: Entity<InputState>,
    serial_device: Entity<InputState>,
    serial_baud: Entity<InputState>,
    serial_ports: Vec<String>,
    forward_x11: bool,
    auto_reconnect: bool,
    legacy_algorithms: bool,
    error: Option<String>,
    connection_test: Option<HostEditorTest>,
    _subscriptions: Vec<Subscription>,
}

impl HostEditor {
    pub(super) fn clear_test(&mut self) {
        if let Some(HostEditorTest::Running { attempt, .. }) = self.connection_test.take() {
            attempt.cancel();
        }
    }

    pub(super) fn focus_target(&self, window: &mut Window, cx: &mut Context<AppShell>) {
        let field = if self.protocol == EditorProtocolKind::Serial {
            &self.serial_device
        } else {
            &self.host
        };
        window.focus(&field.focus_handle(cx), cx);
    }

    fn running_test(&self, id: Uuid) -> bool {
        matches!(&self.connection_test, Some(HostEditorTest::Running { attempt, .. }) if attempt.id() == id)
    }

    fn original_ssh(&self) -> Option<&SshHostConfig> {
        self.existing
            .as_ref()
            .and_then(|host| ssh_config(&host.protocol))
    }

    fn profile(
        &self,
        settings: &pipit_core::AppSettings,
        cx: &App,
    ) -> Result<HostProfile, EditorError> {
        let host = self.host.read(cx).value();
        let host = unbracket_host(host.trim());
        let serial_device = self.serial_device.read(cx).value();
        let serial_device = serial_device.trim();
        let protocol = match self.protocol {
            EditorProtocolKind::Serial => {
                let baud_rate =
                    serial_baud(serial_device, self.serial_baud.read(cx).value().trim())?;
                let mut serial = match self.existing.as_ref().map(|host| &host.protocol) {
                    Some(ProtocolConfig::Serial(serial)) => serial.clone(),
                    _ => SerialConfig::default(),
                };
                serial.port_name = serial_device.to_owned();
                serial.baud_rate = baud_rate;
                ProtocolConfig::Serial(serial)
            }
            protocol => {
                let port = network_port(protocol, host, self.port.read(cx).value().trim())?;
                self.network_config(host, port, settings, cx)?
            }
        };
        let name = self.name.read(cx).value();
        let name = name.trim();
        let name = if !name.is_empty() {
            name
        } else if self.protocol == EditorProtocolKind::Serial {
            serial_device
        } else {
            host
        };
        let notes = self.notes.read(cx).value();
        Ok(HostProfile {
            meta: self.existing.as_ref().map_or_else(
                || VaultRecordMeta::new(Uuid::nil()),
                |host| host.meta.clone(),
            ),
            name: name.to_owned(),
            group_id: self.group_id,
            tags: self.selected_tags.clone(),
            protocol,
            notes: (!notes.trim().is_empty()).then(|| notes.to_string()),
            appearance: HostAppearance {
                color: self.color,
                // Keep legacy icon metadata intact, even though the UI now uses
                // the automatically detected system for all hosts.
                icon: self.existing.as_ref().and_then(|host| host.appearance.icon),
            },
        })
    }

    fn network_config(
        &self,
        hostname: &str,
        port: u16,
        settings: &pipit_core::AppSettings,
        cx: &App,
    ) -> Result<ProtocolConfig, EditorError> {
        let original = self.existing.as_ref().map(|host| &host.protocol);
        let username = self.username.read(cx).value();
        let username = username.trim();
        let password = |input: &Entity<InputState>| {
            let value = input.read(cx).value();
            (!value.is_empty()).then(|| SecretText::new(value.to_string()))
        };
        match self.protocol {
            EditorProtocolKind::Ssh | EditorProtocolKind::Mosh => {
                let password = self.password.read(cx).value();
                let key_file = self.key_file.read(cx).value();
                let key_file = key_file.trim();
                validate_ssh_auth(self.auth, username, &password, key_file, self.credential_id)?;
                let original_ssh = self.original_ssh();
                let mut ssh = original_ssh.cloned().unwrap_or_else(|| {
                    let mut ssh = SshHostConfig::new(hostname, port, username);
                    ssh.keepalive_secs = settings.ssh_defaults.default_keepalive_secs;
                    ssh
                });
                ssh.hostname = hostname.to_owned();
                ssh.port = port;
                ssh.username = username.to_owned();
                ssh.auth = match self.auth {
                    EditorAuthKind::Agent => AuthMethod::Agent,
                    EditorAuthKind::Password => AuthMethod::Password {
                        password: SecretText::new(password.to_string()),
                    },
                    EditorAuthKind::PrivateKeyFile => {
                        let passphrase = match &ssh.auth {
                            AuthMethod::PrivateKeyFile { path, passphrase } if path == key_file => {
                                passphrase.clone()
                            }
                            _ => None,
                        };
                        AuthMethod::PrivateKeyFile {
                            path: key_file.to_owned(),
                            passphrase,
                        }
                    }
                    EditorAuthKind::StoredPrivateKey => ssh.auth,
                    EditorAuthKind::CredentialRef => AuthMethod::CredentialRef {
                        credential_id: self.credential_id.ok_or(EditorError::Credential)?,
                    },
                    EditorAuthKind::Prompt => AuthMethod::Prompt,
                };
                ssh.proxy_jump = self.proxy_jumps.clone();
                ssh.proxy = parse_proxy(
                    self.proxy.read(cx).value().trim(),
                    &self.proxy_password.read(cx).value(),
                )?;
                let totp = self.totp.read(cx).value();
                let totp = totp.trim();
                ssh.totp = (!totp.is_empty()).then(|| TotpConfig {
                    secret: SecretText::new(totp),
                    digits: ssh.totp.as_ref().map_or(6, |totp| totp.digits),
                    step_secs: ssh.totp.as_ref().map_or(30, |totp| totp.step_secs),
                });
                ssh.keepalive_secs = self
                    .keepalive
                    .seconds(self.custom_keepalive.read(cx).value().as_str())?;
                ssh.forward_x11 = self.forward_x11;
                ssh.auto_reconnect = self.auto_reconnect;
                ssh.legacy_algorithms = self.legacy_algorithms;
                Ok(if self.protocol == EditorProtocolKind::Mosh {
                    ProtocolConfig::Mosh(match original {
                        Some(ProtocolConfig::Mosh(mosh)) => MoshConfig {
                            ssh,
                            ..mosh.clone()
                        },
                        _ => MoshConfig {
                            ssh,
                            server_binary: "mosh-server".to_owned(),
                            prediction_policy: MoshPredictionPolicy::Adaptive,
                            enable_auxiliary_ssh: true,
                        },
                    })
                } else {
                    ProtocolConfig::Ssh(ssh)
                })
            }
            EditorProtocolKind::Telnet => {
                let mut telnet = match original {
                    Some(ProtocolConfig::Telnet(telnet)) => telnet.clone(),
                    _ => TelnetConfig::new(hostname, port),
                };
                telnet.hostname = hostname.to_owned();
                telnet.port = port;
                Ok(ProtocolConfig::Telnet(telnet))
            }
            EditorProtocolKind::Rdp => Ok(ProtocolConfig::Rdp(RdpConfig {
                hostname: hostname.to_owned(),
                port,
                username: username.to_owned(),
                password: password(&self.rdp_password),
                ..match original {
                    Some(ProtocolConfig::Rdp(rdp)) => rdp.clone(),
                    _ => RdpConfig {
                        hostname: String::new(),
                        port,
                        username: String::new(),
                        password: None,
                        domain: None,
                        enable_nla: true,
                        scaling_mode: DesktopScalingMode::FitToPane,
                        via_ssh_jump: None,
                    },
                }
            })),
            EditorProtocolKind::Vnc => Ok(ProtocolConfig::Vnc(VncConfig {
                hostname: hostname.to_owned(),
                port,
                password: password(&self.vnc_password),
                ..match original {
                    Some(ProtocolConfig::Vnc(vnc)) => vnc.clone(),
                    _ => VncConfig {
                        hostname: String::new(),
                        port,
                        password: None,
                        scaling_mode: DesktopScalingMode::FitToPane,
                        via_ssh_jump: None,
                    },
                }
            })),
            EditorProtocolKind::Serial => unreachable!(),
        }
    }

    fn show_error(
        &mut self,
        error: EditorError,
        lang: ResolvedLanguage,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.error = Some(error.message(lang).to_owned());
        let input = match error {
            EditorError::Hostname => &self.host,
            EditorError::Port => &self.port,
            EditorError::SerialDevice => &self.serial_device,
            EditorError::Baud => &self.serial_baud,
            EditorError::Username => &self.username,
            EditorError::Password => &self.password,
            EditorError::KeyFile => &self.key_file,
            EditorError::Proxy => &self.proxy,
            EditorError::Credential => &self.username,
            EditorError::Keepalive => &self.custom_keepalive,
        };
        window.focus(&input.focus_handle(cx), cx);
    }
}

impl Drop for HostEditor {
    fn drop(&mut self) {
        self.clear_test();
    }
}

impl AppShell {
    fn choose_host_key_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ActiveModal::HostEditor(editor)) = self.active_modal.as_ref() else {
            return;
        };
        let input_id = editor.key_file.entity_id();
        let lang = self.lang();
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr(lang, "Choose a private key file", "选择私钥文件").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = dialog
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|paths| paths.into_iter().next())
            else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(ActiveModal::HostEditor(editor)) = this.active_modal.as_mut() else {
                    return;
                };
                if editor.key_file.entity_id() != input_id
                    || editor.auth != EditorAuthKind::PrivateKeyFile
                {
                    return;
                }
                editor.key_file.update(cx, |input, cx| {
                    input.set_value(path.to_string_lossy().into_owned(), window, cx)
                });
                editor.clear_test();
                editor.error = None;
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_host_editor(
        &mut self,
        existing: Option<&HostProfile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_context_menu = None;
        if !self.workspace_ui_unlocked() {
            self.open_vault_modal(window, cx);
            return;
        }

        let lang = self.lang();
        let original = existing.map(|host| &host.protocol);
        let ssh = original.and_then(ssh_config);
        let serial_ports: Vec<_> = discover_serial_ports()
            .into_iter()
            .map(|port| port.path)
            .collect();
        let mut serial_device = serial_ports.first().map_or("", String::as_str);
        let mut baud = SerialConfig::default().baud_rate;
        let mut rdp_password = "";
        let mut vnc_password = "";
        let default_user = std::env::var("USER").unwrap_or_else(|_| "root".to_owned());
        let mut username = default_user.as_str();
        let (protocol, host, port) = match original {
            Some(ProtocolConfig::Ssh(ssh)) => (
                EditorProtocolKind::Ssh,
                ssh.hostname.as_str(),
                Some(ssh.port),
            ),
            Some(ProtocolConfig::Mosh(mosh)) => (
                EditorProtocolKind::Mosh,
                mosh.ssh.hostname.as_str(),
                Some(mosh.ssh.port),
            ),
            Some(ProtocolConfig::Serial(serial)) => {
                serial_device = &serial.port_name;
                baud = serial.baud_rate;
                (EditorProtocolKind::Serial, "", None)
            }
            Some(ProtocolConfig::Telnet(telnet)) => (
                EditorProtocolKind::Telnet,
                telnet.hostname.as_str(),
                Some(telnet.port),
            ),
            Some(ProtocolConfig::Rdp(rdp)) => {
                username = &rdp.username;
                rdp_password = rdp.password.as_ref().map_or("", SecretText::expose);
                (
                    EditorProtocolKind::Rdp,
                    rdp.hostname.as_str(),
                    Some(rdp.port),
                )
            }
            Some(ProtocolConfig::Vnc(vnc)) => {
                vnc_password = vnc.password.as_ref().map_or("", SecretText::expose);
                (
                    EditorProtocolKind::Vnc,
                    vnc.hostname.as_str(),
                    Some(vnc.port),
                )
            }
            None => (
                EditorProtocolKind::Ssh,
                "",
                EditorProtocolKind::Ssh.default_port(),
            ),
        };
        let mut password = "";
        let mut key_file = "";
        let mut credential_id = None;
        let mut proxy_jumps = Vec::new();
        let mut totp = "";
        let mut auth = EditorAuthKind::Agent;
        let mut forward_x11 = false;
        let mut auto_reconnect = self.settings.ssh_defaults.default_auto_reconnect;
        let mut legacy_algorithms = false;
        let keepalive_secs = ssh.map_or(self.settings.ssh_defaults.default_keepalive_secs, |ssh| {
            ssh.keepalive_secs
        });
        let keepalive = EditorKeepalive::from_seconds(keepalive_secs);
        if let Some(ssh) = ssh {
            username = &ssh.username;
            auth = match &ssh.auth {
                AuthMethod::Agent => EditorAuthKind::Agent,
                AuthMethod::Password { password: saved } => {
                    password = saved.expose();
                    EditorAuthKind::Password
                }
                AuthMethod::PrivateKeyFile { path, .. } => {
                    key_file = path;
                    EditorAuthKind::PrivateKeyFile
                }
                AuthMethod::PrivateKey { .. } => EditorAuthKind::StoredPrivateKey,
                AuthMethod::CredentialRef { credential_id: id } => {
                    credential_id = Some(*id);
                    EditorAuthKind::CredentialRef
                }
                AuthMethod::Prompt => EditorAuthKind::Prompt,
            };
            proxy_jumps = ssh.proxy_jump.clone();
            totp = ssh.totp.as_ref().map_or("", |totp| totp.secret.expose());
            forward_x11 = ssh.forward_x11;
            auto_reconnect = ssh.auto_reconnect;
            legacy_algorithms = ssh.legacy_algorithms;
        }

        let (proxy_address, proxy_password) = match ssh.and_then(|config| config.proxy.as_ref()) {
            Some(proxy) => {
                let (scheme, host, port, user, secret) = match proxy {
                    SshProxyConfig::HttpConnect {
                        host,
                        port,
                        username,
                        password,
                    } => ("http", host, port, username, password),
                    SshProxyConfig::Socks5 {
                        host,
                        port,
                        username,
                        password,
                    } => ("socks5", host, port, username, password),
                };
                let address =
                    pipit_core::connection_address(user.as_deref().unwrap_or(""), host, *port);
                (
                    format!("{scheme}://{address}"),
                    secret.as_ref().map_or("", SecretText::expose),
                )
            }
            None => (String::new(), ""),
        };
        let existing_color = existing.and_then(|host| host.appearance.color);
        let color_picker = cx.new(|cx| {
            let picker = ColorPickerState::new(window, cx);
            if let Some(color) = existing_color {
                picker.default_value(hsla_from_rgb(color))
            } else {
                picker
            }
        });
        let mut input = |value: &str, placeholder: &'static str, masked| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value.to_owned())
                    .masked(masked)
            })
        };
        let mut editor = HostEditor {
            existing: existing.cloned(),
            protocol,
            group_id: existing.and_then(|host| host.group_id),
            selected_tags: existing.map(|host| host.tags.clone()).unwrap_or_default(),
            new_group_input: input("", tr(lang, "New group name", "新建分组名称"), false),
            new_tag_input: input("", tr(lang, "New tag name", "新建标签名称"), false),
            open_dropdown: None,
            auth,
            credential_id,
            name: input(
                existing.map_or("", |host| &host.name),
                if protocol == EditorProtocolKind::Serial {
                    tr(
                        lang,
                        "Defaults to the serial device",
                        "未填写时使用串口设备名",
                    )
                } else {
                    tr(lang, "Defaults to hostname or IP", "默认为主机名或IP")
                },
                false,
            ),
            notes: input(
                existing
                    .and_then(|host| host.notes.as_deref())
                    .unwrap_or(""),
                "",
                false,
            ),
            color: existing_color,
            color_picker: color_picker.clone(),
            host: input(host, "example.net", false),
            port: input(
                &port.map(|port| port.to_string()).unwrap_or_default(),
                "",
                false,
            ),
            username: input(username, "", false),
            password: input(password, "", true),
            key_file: input(key_file, "~/.ssh/id_ed25519", false),
            rdp_password: input(rdp_password, "", true),
            vnc_password: input(vnc_password, "", true),
            proxy_jumps,
            proxy: input(&proxy_address, "socks5://user@proxy:1080", false),
            proxy_password: input(proxy_password, "", true),
            totp: input(totp, "Base32 / otpauth://", true),
            keepalive,
            custom_keepalive: input(
                &if keepalive == EditorKeepalive::Custom {
                    keepalive_secs.to_string()
                } else {
                    String::new()
                },
                tr(lang, "5 seconds or more", "不少于 5 秒"),
                false,
            ),
            serial_device: input(
                serial_device,
                if cfg!(windows) {
                    "COM3"
                } else {
                    "/dev/tty.usbserial"
                },
                false,
            ),
            serial_baud: input(&baud.to_string(), "115200", false),
            serial_ports,
            forward_x11,
            auto_reconnect,
            legacy_algorithms,
            error: None,
            connection_test: None,
            _subscriptions: Vec::new(),
        };
        editor._subscriptions.push(cx.subscribe(
            &color_picker,
            |this, _, event: &ColorPickerEvent, cx| {
                if let ColorPickerEvent::Change(value) = event
                    && let Some(ActiveModal::HostEditor(editor)) = this.active_modal.as_mut()
                {
                    editor.color = (*value).map(rgb_color_from_hsla);
                    editor.clear_test();
                    cx.notify();
                }
            },
        ));
        for input in [
            &editor.host,
            &editor.port,
            &editor.username,
            &editor.password,
            &editor.key_file,
            &editor.proxy,
            &editor.proxy_password,
            &editor.totp,
            &editor.custom_keepalive,
            &editor.serial_device,
            &editor.serial_baud,
        ] {
            editor
                ._subscriptions
                .push(cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        if let Some(ActiveModal::HostEditor(editor)) = this.active_modal.as_mut() {
                            editor.clear_test();
                            editor.error = None;
                        }
                        cx.notify();
                    }
                }));
        }
        editor.focus_target(window, cx);
        self.active_modal = Some(ActiveModal::HostEditor(Box::new(editor)));
        cx.notify();
    }

    pub(super) fn take_editor_for_ssh_prompt(
        &mut self,
        test_id: Option<Uuid>,
    ) -> Result<Option<Box<HostEditor>>, ()> {
        let Some(id) = test_id else {
            return if self.active_modal.is_none() {
                Ok(None)
            } else {
                Err(())
            };
        };
        if matches!(&self.active_modal, Some(ActiveModal::HostEditor(editor)) if editor.running_test(id))
            && let Some(ActiveModal::HostEditor(editor)) = self.active_modal.take()
        {
            return Ok(Some(editor));
        }
        Err(())
    }

    fn start_ssh_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.lang();
        let Some(ActiveModal::HostEditor(editor)) = self.active_modal.as_mut() else {
            return;
        };
        if let Some(HostEditorTest::Running { .. }) = editor.connection_test {
            editor.clear_test();
            cx.notify();
            return;
        }
        let config = match editor.profile(&self.settings, cx) {
            Ok(HostProfile {
                protocol: ProtocolConfig::Ssh(config),
                ..
            }) => config,
            Ok(_) => return,
            Err(error) => {
                editor.show_error(error, lang, window, cx);
                cx.notify();
                return;
            }
        };
        let (config, route) = match self.resolve_ssh_route(config) {
            Ok(plan) => plan,
            Err(error) => {
                if let Some(ActiveModal::HostEditor(editor)) = self.active_modal.as_mut() {
                    editor.connection_test = Some(HostEditorTest::Failed(error.to_string()));
                }
                cx.notify();
                return;
            }
        };
        let tx = self.async_tx.clone();
        let progress_tx = tx.clone();
        let attempt = SshAttempt::new(move |stage| {
            let _ = progress_tx.try_send(ShellAsyncMessage::SshTestProgress(stage));
        });
        let test_id = attempt.id();
        let opts = self.ssh_connect_options(
            config,
            TerminalSize::default(),
            super::ssh_sessions::PromptSource::Test(test_id),
        );
        if let Some(ActiveModal::HostEditor(editor)) = self.active_modal.as_mut() {
            editor.error = None;
            editor.connection_test = Some(HostEditorTest::Running {
                attempt: attempt.clone(),
                progress: None,
            });
        }
        self.tokio_handle.spawn(async move {
            let result = SshTransport::test_connection(opts, route, &attempt).await;
            let _ = tx
                .send(ShellAsyncMessage::SshTestFinished { test_id, result })
                .await;
        });
        cx.notify();
    }

    pub(super) fn update_ssh_test_progress(&mut self, next: SshProgress, cx: &mut Context<Self>) {
        if let Some(ActiveModal::HostEditor(editor)) = self.active_modal.as_mut()
            && let Some(HostEditorTest::Running { attempt, progress }) = &mut editor.connection_test
            && attempt.id() == next.attempt_id
        {
            *progress = Some(next);
            cx.notify();
        }
    }

    pub(super) fn finish_ssh_test(
        &mut self,
        id: Uuid,
        result: Result<(), SshFailure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (editor, was_prompt) = match self.active_modal.as_mut() {
            Some(ActiveModal::HostEditor(editor)) => (editor, false),
            Some(
                ActiveModal::HostKeyChallenge {
                    resume_editor: Some(editor),
                    ..
                }
                | ActiveModal::AuthPrompt {
                    resume_editor: Some(editor),
                    ..
                },
            ) => (editor, true),
            _ => return,
        };
        if !editor.running_test(id) {
            return;
        }
        editor.connection_test = Some(match result {
            Ok(()) => HostEditorTest::Succeeded,
            Err(failure) => HostEditorTest::Failed(failure.to_string()),
        });
        if was_prompt {
            self.dismiss_modal(window, cx);
        }
        cx.notify();
    }

    pub(super) fn submit_host_editor(
        &mut self,
        connect: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        let Some(ActiveModal::HostEditor(editor)) = &mut self.active_modal else {
            return;
        };
        if editor.protocol.uses_ssh()
            && editor.auth == EditorAuthKind::CredentialRef
            && !self.vault.list_credentials().is_ok_and(|credentials| {
                credentials
                    .iter()
                    .any(|credential| Some(credential.meta.id) == editor.credential_id)
            })
        {
            editor.show_error(EditorError::Credential, lang, window, cx);
            cx.notify();
            return;
        }
        let profile = match editor.profile(&self.settings, cx) {
            Ok(profile) => profile,
            Err(error) => {
                editor.show_error(error, lang, window, cx);
                cx.notify();
                return;
            }
        };
        let target_changed = editor.existing.as_ref().is_some_and(|existing| {
            existing.protocol.protocol_label() != profile.protocol.protocol_label()
                || existing.connection_address() != profile.connection_address()
        });
        match self.vault.save_host(profile) {
            Ok(profile) => {
                if target_changed {
                    self.settings.detected_host_os.remove(&profile.meta.id);
                    let _ = self.settings_store.update(|settings| {
                        settings.detected_host_os.remove(&profile.meta.id);
                    });
                }
                self.dismiss_modal(window, cx);
                if connect {
                    self.launch_saved_host(&profile, window, cx);
                }
            }
            Err(error) => {
                editor.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn switch_editor_protocol(
        &mut self,
        protocol: EditorProtocolKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        let Some(ActiveModal::HostEditor(editor)) = self.active_modal.as_mut() else {
            return;
        };
        if editor.protocol == protocol {
            return;
        }
        if let Some(port) =
            port_after_switch(editor.protocol, protocol, &editor.port.read(cx).value())
        {
            editor
                .port
                .update(cx, |input, cx| input.set_value(port, window, cx));
        }
        editor.port.update(cx, |input, cx| {
            let placeholder = protocol
                .default_port()
                .map(|port| port.to_string())
                .unwrap_or_default();
            input.set_placeholder(placeholder, window, cx);
        });
        editor.name.update(cx, |input, cx| {
            let placeholder = if protocol == EditorProtocolKind::Serial {
                tr(
                    lang,
                    "Defaults to the serial device",
                    "未填写时使用串口设备名",
                )
            } else {
                tr(lang, "Defaults to hostname or IP", "默认为主机名或IP")
            };
            input.set_placeholder(placeholder, window, cx);
        });
        editor.protocol = protocol;
        editor.open_dropdown = None;
        editor.error = None;
        editor.clear_test();
        editor.focus_target(window, cx);
        cx.notify();
    }

    pub(super) fn render_host_editor(
        &self,
        editor: &HostEditor,
        viewport: Size<Pixels>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let protocol_colors = protocol_badge_colors(editor.protocol.label(), palette.is_dark);
        let route_preview =
            editor
                .profile(&self.settings, cx)
                .ok()
                .and_then(|host| match host.protocol {
                    ProtocolConfig::Ssh(config) => self
                        .resolve_ssh_route(config)
                        .ok()
                        .map(|(_, route)| route.display_route().join(" → ")),
                    _ => None,
                });
        let testing = matches!(editor.connection_test, Some(HostEditorTest::Running { .. }));
        let test_feedback = editor.connection_test.as_ref().map(|test| match test {
            HostEditorTest::Running {
                progress: Some(progress),
                ..
            } => (
                format!(
                    "{} ({}/{})",
                    progress.stage.label(),
                    progress.hop,
                    progress.total_hops
                ),
                palette.text_secondary,
            ),
            HostEditorTest::Running { .. } => (
                tr(lang, "Testing connection…", "正在测试连接…").to_owned(),
                palette.text_secondary,
            ),
            HostEditorTest::Succeeded => (
                tr(
                    lang,
                    "SSH authentication verified. Shell and SFTP were not tested.",
                    "SSH 认证已验证。交互终端和 SFTP 尚未测试。",
                )
                .to_owned(),
                palette.success_dot,
            ),
            HostEditorTest::Failed(error) => (error.clone(), palette.danger_fg),
        });
        let rail = self.render_host_editor_navigation(editor, &palette, cx);
        let dialog_width = px(680.0).min(viewport.width - px(32.0));
        let dropdown_width = ((dialog_width - px(66.0)) / 2.0)
            .max(px(200.0))
            .min((viewport.width - px(16.0)).max(px(1.0)));
        let workspace = self.render_host_editor_workspace(editor, &palette, dropdown_width, cx);
        let title = if editor
            .existing
            .as_ref()
            .is_some_and(|host| !host.meta.id.is_nil())
        {
            tr(lang, "Edit Connection Profile", "编辑连接配置")
        } else {
            tr(lang, "New Connection Profile", "新建连接配置")
        };

        v_flex()
            .w(dialog_width)
            .max_h(px(620.0).min(viewport.height - px(48.0)))
            .min_w_0()
            .overflow_hidden()
            .rounded(palette.radius_sheet())
            // Opaque `bg_2` sheet: the modal must never let the terminal show through.
            .bg(palette.popover)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_lg()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_3))
                    .px(px(SPACE_5))
                    .py(px(SPACE_4))
                    .border_b_1()
                    .border_color(palette.border_hairline)
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(SPACE_2))
                            .py(px(SPACE_1))
                            .rounded(palette.radius_badge())
                            .bg(protocol_colors.bg)
                            .text_size(px(FONT_CAPTION_PX))
                            .font_family(ui_mono_font())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(protocol_colors.fg)
                            .child(editor.protocol.label().to_string()),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(px(FONT_CAPTION_PX))
                                    .text_color(palette.text_muted)
                                    .child(tr(
                                        lang,
                                        "Fields stay a draft until you save or connect.",
                                        "在保存或连接之前，所有字段都只是草稿。",
                                    )),
                            ),
                    )
                    .child(
                        div().flex_shrink_0().child(
                            Button::new("host-editor-close")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Close)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.dismiss_modal(window, cx)
                                })),
                        ),
                    ),
            )
            .child(rail)
            .when_some(route_preview, |form, route| {
                // Single-line breadcrumb preview: hops are joined by `→` and the whole
                // row truncates instead of wrapping, so the sheet height never shifts.
                form.child(
                    h_flex()
                        .id("host-editor-route-preview")
                        .flex_shrink_0()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(SPACE_2))
                        .px(px(SPACE_5))
                        .py(px(SPACE_2))
                        .bg(palette.card)
                        .border_b_1()
                        .border_color(palette.border_hairline)
                        .aria_label(route.clone())
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(ui_mono_font())
                                .text_size(px(FONT_CAPTION_PX))
                                .text_color(palette.text_muted)
                                .child("→"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_nowrap()
                                .truncate()
                                .font_family(ui_mono_font())
                                .text_size(px(FONT_CAPTION_PX))
                                .text_color(palette.text_secondary)
                                .child(route),
                        ),
                )
            })
            .child(workspace)
            .when_some(test_feedback, |form, (message, color)| {
                form.child(
                    h_flex()
                        .id("host-editor-test-feedback")
                        .flex_shrink_0()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(SPACE_2))
                        .px(px(SPACE_5))
                        .py(px(SPACE_2))
                        .border_t_1()
                        .border_color(palette.border_hairline)
                        .aria_label(message.clone())
                        .child(div().size(px(6.0)).flex_shrink_0().rounded_full().bg(color))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_nowrap()
                                .truncate()
                                .text_size(px(FONT_CAPTION_PX))
                                .text_color(color)
                                .child(message),
                        ),
                )
            })
            .child(
                // Pinned footer: never scrolls away with the form body.
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .items_center()
                    .gap(px(SPACE_3))
                    .px(px(SPACE_5))
                    .py(px(SPACE_3))
                    .border_t_1()
                    .border_color(palette.border_hairline)
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(SPACE_1))
                            .child(kbd_cap(shortcut_label("Esc", "Esc"), false, &palette))
                            .child(kbd_cap(shortcut_label("⌘↵", "Ctrl+↵"), false, &palette))
                            .child(
                                div()
                                    .pl(px(SPACE_1))
                                    .text_size(px(FONT_CAPTION_PX))
                                    .text_color(palette.text_muted)
                                    .child(tr(lang, "Save & connect", "保存并连接")),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .justify_end()
                            .flex_wrap()
                            .gap(px(SPACE_2))
                            .when(editor.protocol == EditorProtocolKind::Ssh, |buttons| {
                                buttons.child(
                                    Button::new("host-editor-test")
                                        .small()
                                        .outline()
                                        .label(if testing {
                                            tr(lang, "Cancel Test", "取消测试")
                                        } else {
                                            tr(lang, "Test Connection", "测试连接")
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.start_ssh_test(window, cx)
                                        })),
                                )
                            })
                            .child(
                                Button::new("host-editor-save")
                                    .small()
                                    .outline()
                                    .label(tr(lang, "Save", "保存"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.submit_host_editor(false, window, cx)
                                    })),
                            )
                            .child(
                                Button::new("host-editor-connect")
                                    .small()
                                    .primary()
                                    .label(tr(lang, "Save & Connect", "保存并连接"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.submit_host_editor(true, window, cx)
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_host_editor_navigation(
        &self,
        editor: &HostEditor,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let lang = self.lang();
        let protocols = EditorProtocolKind::ALL.into_iter().filter(|&item| {
            item != EditorProtocolKind::Mosh
                || matches!(
                    editor.existing.as_ref().map(|host| &host.protocol),
                    Some(ProtocolConfig::Mosh(_))
                )
        });
        h_flex()
            .id("host-editor-protocol-selector")
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .items_center()
            .gap(px(SPACE_2))
            .px(px(SPACE_5))
            .py(px(SPACE_2))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(palette.text_primary)
                    .child(tr(lang, "Host type", "主机类型")),
            )
            .child(segmented_shell(palette).children(protocols.map(|item| {
                let label = if item == EditorProtocolKind::Serial {
                    tr(lang, "Serial", "串口")
                } else {
                    item.label()
                };
                segmented_option(
                    SharedString::from(format!("host-editor-protocol-{}", item.label())),
                    label,
                    editor.protocol == item,
                    palette,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.switch_editor_protocol(item, window, cx)
                }))
                .test_support()
            })))
    }

    fn render_host_editor_workspace(
        &self,
        editor: &HostEditor,
        palette: &UiSemanticPalette,
        dropdown_width: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let protocol = editor.protocol;
        let contents = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_3))
            .child(self.render_editor_general(editor, protocol, palette, dropdown_width, cx))
            .when(
                matches!(
                    protocol,
                    EditorProtocolKind::Ssh
                        | EditorProtocolKind::Mosh
                        | EditorProtocolKind::Rdp
                        | EditorProtocolKind::Vnc
                ),
                |el| {
                    el.child(
                        div()
                            .id("host-editor-auth-section")
                            .child(self.render_editor_auth(editor, protocol, palette, cx))
                            .test_support(),
                    )
                },
            )
            .when(protocol.uses_ssh(), |el| {
                el.child(self.render_editor_advanced(editor, palette, dropdown_width, cx))
            });
        v_flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .when_some(editor.error.clone(), |el, error| {
                el.child(
                    div()
                        .mx(px(16.0))
                        .mt(px(12.0))
                        .mb(px(4.0))
                        .px(px(8.0))
                        .py(px(5.0))
                        .flex_shrink_0()
                        .rounded(palette.radius_control())
                        .border_1()
                        .border_color(palette.danger_fg)
                        .text_xs()
                        .text_color(palette.danger_fg)
                        .child(error),
                )
            })
            .child(
                div()
                    .id("host-editor-workspace")
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .px(px(16.0))
                    .py(px(12.0))
                    .child(contents)
                    .test_support(),
            )
    }

    fn render_editor_general(
        &self,
        editor: &HostEditor,
        protocol: EditorProtocolKind,
        palette: &UiSemanticPalette,
        dropdown_width: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = self.lang();
        let groups = self.vault.list_groups().unwrap_or_default();
        let paths = ancestry(&groups);
        let mut ordered_groups: Vec<_> = groups.iter().collect();
        ordered_groups
            .sort_by_cached_key(|group| group_path_labels(paths.get(&group.meta.id), &groups));
        let group_label = editor
            .group_id
            .and_then(|id| paths.get(&id))
            .map(|path| group_path_labels(Some(path), &groups).join(" / "))
            .unwrap_or_else(|| tr(lang, "Ungrouped", "未分组").to_owned());
        let group_open = editor.open_dropdown == Some(EditorDropdown::Group);
        let group_picker = editor_dropdown(
            "host-editor-group-popover",
            dropdown_trigger(
                "host-editor-group-trigger",
                group_label,
                group_open,
                palette,
                |_, _, _| {},
            )
            .test_support(),
            group_open,
            EditorDropdown::Group,
            cx,
        )
        .when(group_open, |el| {
            let mut list = v_flex()
                .id("host-editor-group-menu")
                .max_h(px(148.0))
                .overflow_y_scroll()
                .gap(px(2.0));
            let ungrouped_active = editor.group_id.is_none();
            list = list.child(
                dropdown_option_row(
                    "host-editor-group-none",
                    tr(lang, "Ungrouped", "未分组"),
                    None,
                    ungrouped_active,
                    palette,
                    cx.listener(|this, _, _, cx| {
                        if let Some(ActiveModal::HostEditor(editor)) = this.active_modal.as_mut() {
                            editor.group_id = None;
                            editor.open_dropdown = None;
                            cx.notify();
                        }
                    }),
                )
                .test_support(),
            );
            for group in ordered_groups {
                let id = group.meta.id;
                let label = group_path_labels(paths.get(&id), &groups).join(" / ");
                list = list.child(
                    dropdown_option_row(
                        SharedString::from(format!("host-editor-group-{id}")),
                        label,
                        None,
                        editor.group_id == Some(id),
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(ActiveModal::HostEditor(editor)) =
                                this.active_modal.as_mut()
                            {
                                editor.group_id = Some(id);
                                editor.open_dropdown = None;
                                cx.notify();
                            }
                        }),
                    )
                    .test_support(),
                );
            }
            let menu = v_flex()
                .id("host-editor-group-popover-menu")
                .w(dropdown_width)
                .p(px(6.0))
                .gap(px(6.0))
                .rounded(palette.radius_control())
                .bg(palette.popover)
                .border_1()
                .border_color(palette.border_strong)
                .shadow_sm()
                .child(list.test_support())
                .child(inset_group_divider(palette))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(6.0))
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(small_input(&editor.new_group_input)),
                        )
                        .child(
                            Button::new("host-editor-create-group")
                                .xsmall()
                                .primary()
                                .label(tr(lang, "Create", "新建"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let name = match &this.active_modal {
                                        Some(ActiveModal::HostEditor(editor)) => editor
                                            .new_group_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_owned(),
                                        _ => return,
                                    };
                                    if name.is_empty() {
                                        return;
                                    }
                                    match this.vault.create_group_in(name, None) {
                                        Ok(created) => {
                                            if let Some(ActiveModal::HostEditor(editor)) =
                                                this.active_modal.as_mut()
                                            {
                                                editor.group_id = Some(created.meta.id);
                                                editor.open_dropdown = None;
                                                editor.new_group_input.update(cx, |input, cx| {
                                                    input.set_value("", window, cx)
                                                });
                                            }
                                        }
                                        Err(err) => {
                                            if let Some(ActiveModal::HostEditor(editor)) =
                                                this.active_modal.as_mut()
                                            {
                                                editor.error = Some(err.to_string());
                                            }
                                        }
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .test_support();
            el.content(move |_, _, _| menu)
        });

        let mut all_tags: Vec<String> = self
            .vault
            .list_hosts()
            .unwrap_or_default()
            .into_iter()
            .flat_map(|host| host.tags)
            .chain(editor.selected_tags.iter().cloned())
            .collect();
        all_tags.sort_unstable();
        all_tags.dedup();
        let tags_open = editor.open_dropdown == Some(EditorDropdown::Tags);
        let tags_trigger_label = if editor.selected_tags.is_empty() {
            tr(lang, "Select or create tags", "选择或新建标签").to_owned()
        } else {
            format!(
                "{} ({})",
                tr(lang, "Selected tags", "已选标签"),
                editor.selected_tags.len()
            )
        };
        let tags_picker = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(6.0))
            .when(!editor.selected_tags.is_empty(), |el| {
                el.child(h_flex().flex_wrap().gap(px(4.0)).children(
                    editor.selected_tags.iter().enumerate().map(|(index, tag)| {
                        let tag_to_remove = tag.clone();
                        removable_pill(
                            ("host-editor-tag-pill", index),
                            format!("#{tag}"),
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                if let Some(ActiveModal::HostEditor(editor)) =
                                    this.active_modal.as_mut()
                                {
                                    editor.selected_tags.retain(|item| item != &tag_to_remove);
                                    cx.notify();
                                }
                            }),
                        )
                    }),
                ))
            })
            .child(
                editor_dropdown(
                    "host-editor-tags-popover",
                    dropdown_trigger(
                        "host-editor-tags-trigger",
                        tags_trigger_label,
                        tags_open,
                        palette,
                        |_, _, _| {},
                    )
                    .test_support(),
                    tags_open,
                    EditorDropdown::Tags,
                    cx,
                )
                .when(tags_open, |el| {
                    let menu = v_flex()
                        .id("host-editor-tags-menu")
                        .w(dropdown_width)
                        .p(px(6.0))
                        .gap(px(6.0))
                        .rounded(palette.radius_control())
                        .bg(palette.popover)
                        .border_1()
                        .border_color(palette.border_strong)
                        .shadow_sm()
                        .child(if all_tags.is_empty() {
                            div()
                                .px(px(4.0))
                                .py(px(2.0))
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(tr(
                                    lang,
                                    "No existing tags yet. Create one below.",
                                    "暂无已有标签，可在下方直接新建。",
                                ))
                                .into_any_element()
                        } else {
                            h_flex()
                                .id("host-editor-tags-list")
                                .max_h(px(160.0))
                                .overflow_y_scroll()
                                .flex_wrap()
                                .gap(px(4.0))
                                .children(all_tags.into_iter().enumerate().map(|(index, tag)| {
                                    let active = editor.selected_tags.contains(&tag);
                                    let tag_clone = tag.clone();
                                    selector_chip(
                                        ("host-editor-tag-opt", index),
                                        format!("#{tag}"),
                                        active,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            if let Some(ActiveModal::HostEditor(editor)) =
                                                this.active_modal.as_mut()
                                            {
                                                if let Some(pos) = editor
                                                    .selected_tags
                                                    .iter()
                                                    .position(|item| item == &tag_clone)
                                                {
                                                    editor.selected_tags.remove(pos);
                                                } else {
                                                    editor.selected_tags.push(tag_clone.clone());
                                                }
                                                cx.notify();
                                            }
                                        },
                                    ))
                                }))
                                .into_any_element()
                        })
                        .child(inset_group_divider(palette))
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(6.0))
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(small_input(&editor.new_tag_input)),
                                )
                                .child(
                                    Button::new("host-editor-create-tag")
                                        .xsmall()
                                        .primary()
                                        .label(tr(lang, "Add", "添加"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            if let Some(ActiveModal::HostEditor(editor)) =
                                                this.active_modal.as_mut()
                                            {
                                                let raw = editor.new_tag_input.read(cx).value();
                                                for tag in raw
                                                    .split(',')
                                                    .map(str::trim)
                                                    .filter(|tag| !tag.is_empty())
                                                {
                                                    if !editor
                                                        .selected_tags
                                                        .iter()
                                                        .any(|item| item == tag)
                                                    {
                                                        editor.selected_tags.push(tag.to_owned());
                                                    }
                                                }
                                                editor.new_tag_input.update(cx, |input, cx| {
                                                    input.set_value("", window, cx)
                                                });
                                                cx.notify();
                                            }
                                        })),
                                ),
                        )
                        .test_support();
                    el.content(move |_, _, _| menu)
                }),
            );

        let mut fields = inset_group_card(palette).p(px(10.0)).gap(px(10.0));
        if protocol == EditorProtocolKind::Serial {
            let devices =
                h_flex()
                    .flex_wrap()
                    .gap(px(4.0))
                    .children(editor.serial_ports.iter().map(|port| {
                        let port = port.clone();
                        selector_chip(
                            SharedString::from(format!("host-editor-device-{port}")),
                            port.clone(),
                            editor.serial_device.read(cx).value().as_str() == port,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                if let Some(ActiveModal::HostEditor(editor)) = &this.active_modal {
                                    editor.serial_device.update(cx, |input, cx| {
                                        input.set_value(port.clone(), window, cx)
                                    });
                                }
                            },
                        ))
                    }));
            let baud_rates = h_flex().flex_wrap().gap(px(4.0)).children(
                ["9600", "19200", "38400", "57600", "115200"].map(|baud| {
                    selector_chip(
                        SharedString::from(format!("host-editor-baud-{baud}")),
                        baud,
                        editor.serial_baud.read(cx).value().as_str() == baud,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(ActiveModal::HostEditor(editor)) = &this.active_modal {
                            editor
                                .serial_baud
                                .update(cx, |input, cx| input.set_value(baud, window, cx));
                        }
                    }))
                }),
            );
            fields = fields.child(
                h_flex()
                    .items_start()
                    .gap(px(12.0))
                    .child(editor_field(
                        tr(lang, "Serial device", "串口设备"),
                        v_flex()
                            .gap(px(5.0))
                            .child(small_input(&editor.serial_device).font_family(ui_mono_font()))
                            .when(!editor.serial_ports.is_empty(), |el| el.child(devices)),
                        palette,
                    ))
                    .child(editor_field(
                        tr(lang, "Baud rate", "波特率"),
                        v_flex()
                            .gap(px(5.0))
                            .child(small_input(&editor.serial_baud).font_family(ui_mono_font()))
                            .child(baud_rates),
                        palette,
                    )),
            );
        } else {
            fields = fields.child(
                h_flex()
                    .items_start()
                    .gap(px(12.0))
                    .child(
                        editor_field(
                            tr(lang, "Hostname or IP", "主机名或 IP"),
                            small_input(&editor.host).font_family(ui_mono_font()),
                            palette,
                        )
                        .id("host-editor-address-field"),
                    )
                    .child(
                        editor_field(
                            tr(lang, "Port", "端口"),
                            small_input(&editor.port).font_family(ui_mono_font()),
                            palette,
                        )
                        .id("host-editor-port-field"),
                    ),
            );
        }

        let color_selection = editor
            .color
            .map(HostColorAction::Set)
            .or(Some(HostColorAction::Clear));
        let color_picker = host_color_picker(
            HostColorPickerSpec {
                id_prefix: "host-editor",
                selection: color_selection,
                picker: &editor.color_picker,
            },
            palette,
            lang,
            cx,
            |shell, action, _, cx| {
                if let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_mut() {
                    editor.color = match action {
                        HostColorAction::Set(color) => Some(color),
                        HostColorAction::Clear => None,
                    };
                    editor.clear_test();
                }
                cx.notify();
            },
        );

        fields
            .child(
                h_flex()
                    .items_start()
                    .gap(px(12.0))
                    .child(
                        editor_field(
                            tr(lang, "Display name", "显示名称"),
                            small_input(&editor.name),
                            palette,
                        )
                        .id("host-editor-name-field"),
                    )
                    .child(editor_field(
                        tr(lang, "Group", "分组"),
                        group_picker,
                        palette,
                    )),
            )
            .child(
                h_flex()
                    .items_start()
                    .gap(px(12.0))
                    .child(
                        editor_field(tr(lang, "Tags", "标签"), tags_picker, palette)
                            .id("host-editor-tags-field")
                            .test_support(),
                    )
                    .child(
                        editor_field(
                            tr(lang, "Notes", "备注"),
                            small_input(&editor.notes),
                            palette,
                        )
                        .id("host-editor-notes-field")
                        .test_support(),
                    ),
            )
            .child(inset_group_divider(palette))
            .child(
                v_flex()
                    .id("host-editor-color-field")
                    .w_full()
                    .min_w_0()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .child(tr(lang, "Color", "颜色")),
                    )
                    .child(color_picker)
                    .test_support(),
            )
    }

    fn render_editor_auth(
        &self,
        editor: &HostEditor,
        protocol: EditorProtocolKind,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = self.lang();
        let fields = inset_group_card(palette).p(px(10.0)).gap(px(10.0));
        let password_label = tr(lang, "Password", "密码");
        let username_label = tr(lang, "Username", "用户名");
        if protocol == EditorProtocolKind::Vnc {
            return fields.child(editor_field(
                password_label,
                small_input(&editor.vnc_password).mask_toggle(),
                palette,
            ));
        }
        if protocol == EditorProtocolKind::Rdp {
            return fields.child(
                h_flex()
                    .items_start()
                    .gap(px(12.0))
                    .child(editor_field(
                        username_label,
                        small_input(&editor.username),
                        palette,
                    ))
                    .child(editor_field(
                        password_label,
                        small_input(&editor.rdp_password).mask_toggle(),
                        palette,
                    )),
            );
        }

        let mut auth_kinds = vec![
            EditorAuthKind::Agent,
            EditorAuthKind::Password,
            EditorAuthKind::PrivateKeyFile,
            EditorAuthKind::Prompt,
        ];
        if editor
            .original_ssh()
            .is_some_and(|ssh| matches!(ssh.auth, AuthMethod::PrivateKey { .. }))
        {
            auth_kinds.push(EditorAuthKind::StoredPrivateKey);
        }
        if editor
            .original_ssh()
            .is_some_and(|ssh| matches!(ssh.auth, AuthMethod::CredentialRef { .. }))
        {
            auth_kinds.push(EditorAuthKind::CredentialRef);
        }
        let choices =
            h_flex()
                .gap(px(4.0))
                .flex_wrap()
                .children(auth_kinds.into_iter().enumerate().map(|(i, kind)| {
                    selector_chip(
                        ("host-editor-auth-kind", i),
                        kind.label(lang),
                        editor.auth == kind,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(ActiveModal::HostEditor(editor)) = this.active_modal.as_mut() {
                            editor.auth = kind;
                            editor.clear_test();
                            editor.error = None;
                            cx.notify();
                        }
                    }))
                }));
        let extra = match editor.auth {
            EditorAuthKind::Password => Some(
                editor_field(
                    password_label,
                    small_input(&editor.password).mask_toggle(),
                    palette,
                )
                .into_any_element(),
            ),
            EditorAuthKind::PrivateKeyFile => Some(
                editor_field(
                    tr(lang, "Private key file", "私钥文件"),
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(6.0))
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(small_input(&editor.key_file)),
                        )
                        .child(
                            Button::new("host-editor-key-file-browse")
                                .xsmall()
                                .outline()
                                .label(tr(lang, "Browse…", "浏览…"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.choose_host_key_file(window, cx)
                                })),
                        ),
                    palette,
                )
                .into_any_element(),
            ),
            _ => None,
        };
        fields
            .child(editor_field(
                tr(lang, "Method", "验证方式"),
                choices,
                palette,
            ))
            .child(
                h_flex()
                    .items_start()
                    .gap(px(12.0))
                    .child(editor_field(
                        username_label,
                        small_input(&editor.username),
                        palette,
                    ))
                    .when_some(extra, |row, field| row.child(field)),
            )
    }

    fn render_editor_advanced(
        &self,
        editor: &HostEditor,
        palette: &UiSemanticPalette,
        dropdown_width: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = self.lang();
        let current_id = editor.existing.as_ref().map(|host| host.meta.id);
        let saved_ssh_hosts: Vec<_> = self
            .vault
            .list_hosts()
            .unwrap_or_default()
            .into_iter()
            .filter(|host| {
                Some(host.meta.id) != current_id && matches!(host.protocol, ProtocolConfig::Ssh(_))
            })
            .collect();
        let jump_label = |spec: &ProxyJumpSpec| -> String {
            match spec {
                ProxyJumpSpec::HostId(id) => saved_ssh_hosts
                    .iter()
                    .find(|host| host.meta.id == *id)
                    .map(|host| host.name.clone())
                    .unwrap_or_else(|| tr(lang, "Missing host", "已删除主机").to_owned()),
                ProxyJumpSpec::OpenSshAlias { alias, .. } => {
                    format!("{} ({alias})", tr(lang, "Legacy SSH alias", "旧 SSH 别名"))
                }
                ProxyJumpSpec::Inline {
                    hostname,
                    port,
                    username,
                } => format!("{username}@{hostname}:{port}"),
            }
        };
        let jump_open = editor.open_dropdown == Some(EditorDropdown::ProxyJump);
        let jump_trigger_label = if editor.proxy_jumps.is_empty() {
            tr(
                lang,
                "Direct connection (no jump host)",
                "直连（不使用跳板机）",
            )
            .to_owned()
        } else {
            editor
                .proxy_jumps
                .iter()
                .map(jump_label)
                .collect::<Vec<_>>()
                .join(" → ")
        };
        let jump_picker = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(6.0))
            .when(!editor.proxy_jumps.is_empty(), |el| {
                el.child(h_flex().flex_wrap().gap(px(4.0)).children(
                    editor.proxy_jumps.iter().enumerate().map(|(index, spec)| {
                        removable_pill(
                            ("host-editor-jump-pill", index),
                            format!("{}. {}", index + 1, jump_label(spec)),
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                if let Some(ActiveModal::HostEditor(editor)) =
                                    this.active_modal.as_mut()
                                {
                                    if index < editor.proxy_jumps.len() {
                                        editor.proxy_jumps.remove(index);
                                        editor.clear_test();
                                    }
                                    cx.notify();
                                }
                            }),
                        )
                    }),
                ))
            })
            .child(
                editor_dropdown(
                    "host-editor-jump-popover",
                    dropdown_trigger(
                        "host-editor-jump-trigger",
                        jump_trigger_label,
                        jump_open,
                        palette,
                        |_, _, _| {},
                    )
                    .test_support(),
                    jump_open,
                    EditorDropdown::ProxyJump,
                    cx,
                )
                .when(jump_open, |el| {
                    let mut list = v_flex()
                        .id("host-editor-jump-menu")
                        .max_h(px(160.0))
                        .overflow_y_scroll()
                        .gap(px(2.0));
                    if saved_ssh_hosts.is_empty() {
                        list = list.child(
                            div()
                                .px(px(6.0))
                                .py(px(4.0))
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(tr(
                                    lang,
                                    "No other saved SSH hosts available.",
                                    "暂无其他已保存的 SSH 主机可选。",
                                )),
                        );
                    } else {
                        for host in &saved_ssh_hosts {
                            let id = host.meta.id;
                            let selected = editor
                                .proxy_jumps
                                .iter()
                                .any(|spec| *spec == ProxyJumpSpec::HostId(id));
                            let subtitle = match &host.protocol {
                                ProtocolConfig::Ssh(ssh) => {
                                    Some(format!("{}@{}:{}", ssh.username, ssh.hostname, ssh.port))
                                }
                                _ => None,
                            };
                            list = list.child(
                                dropdown_option_row(
                                    SharedString::from(format!("host-editor-jump-opt-{id}")),
                                    host.name.clone(),
                                    subtitle,
                                    selected,
                                    palette,
                                    cx.listener(move |this, _, _, cx| {
                                        if let Some(ActiveModal::HostEditor(editor)) =
                                            this.active_modal.as_mut()
                                        {
                                            if let Some(pos) = editor
                                                .proxy_jumps
                                                .iter()
                                                .position(|spec| *spec == ProxyJumpSpec::HostId(id))
                                            {
                                                editor.proxy_jumps.remove(pos);
                                            } else {
                                                editor.proxy_jumps.push(ProxyJumpSpec::HostId(id));
                                            }
                                            editor.clear_test();
                                            cx.notify();
                                        }
                                    }),
                                )
                                .test_support(),
                            );
                        }
                    }
                    let menu = v_flex()
                        .w(dropdown_width)
                        .p(px(6.0))
                        .rounded(palette.radius_control())
                        .bg(palette.popover)
                        .border_1()
                        .border_color(palette.border_strong)
                        .shadow_sm()
                        .child(list.test_support());
                    el.content(move |_, _, _| menu)
                }),
            );

        let keepalive_open = editor.open_dropdown == Some(EditorDropdown::Keepalive);
        let keepalive_label = match editor.keepalive {
            EditorKeepalive::Interval(0) => tr(lang, "Off", "关闭").to_owned(),
            EditorKeepalive::Interval(seconds) => format!("{seconds} {}", tr(lang, "sec", "秒")),
            EditorKeepalive::Custom => tr(lang, "Custom", "自行输入").to_owned(),
        };
        let keepalive_picker = v_flex()
            .w(px(96.0))
            .flex_shrink_0()
            .gap(px(4.0))
            .child(
                editor_dropdown(
                    "host-editor-keepalive-popover",
                    dropdown_trigger(
                        "host-editor-keepalive-trigger",
                        keepalive_label,
                        keepalive_open,
                        palette,
                        |_, _, _| {},
                    )
                    .test_support(),
                    keepalive_open,
                    EditorDropdown::Keepalive,
                    cx,
                )
                .when(keepalive_open, |el| {
                    let menu = v_flex()
                        .w(px(120.0))
                        .p(px(4.0))
                        .gap(px(2.0))
                        .rounded(palette.radius_control())
                        .bg(palette.popover)
                        .border_1()
                        .border_color(palette.border_strong)
                        .shadow_sm()
                        .children([0, 10, 30, 60].map(|seconds| {
                            let label = if seconds == 0 {
                                tr(lang, "Off", "关闭").to_owned()
                            } else {
                                format!("{seconds} {}", tr(lang, "sec", "秒"))
                            };
                            dropdown_option_row(
                                SharedString::from(format!("host-editor-keepalive-{seconds}")),
                                label,
                                None,
                                editor.keepalive == EditorKeepalive::Interval(seconds),
                                palette,
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(ActiveModal::HostEditor(editor)) =
                                        this.active_modal.as_mut()
                                    {
                                        editor.keepalive = EditorKeepalive::Interval(seconds);
                                        editor.open_dropdown = None;
                                        editor.clear_test();
                                        editor.error = None;
                                        cx.notify();
                                    }
                                }),
                            )
                            .test_support()
                        }))
                        .child(
                            dropdown_option_row(
                                "host-editor-keepalive-custom",
                                tr(lang, "Custom", "自行输入"),
                                None,
                                editor.keepalive == EditorKeepalive::Custom,
                                palette,
                                cx.listener(|this, _, window, cx| {
                                    if let Some(ActiveModal::HostEditor(editor)) =
                                        this.active_modal.as_mut()
                                    {
                                        editor.keepalive = EditorKeepalive::Custom;
                                        editor.open_dropdown = None;
                                        editor.clear_test();
                                        editor.error = None;
                                        window.focus(&editor.custom_keepalive.focus_handle(cx), cx);
                                        cx.notify();
                                    }
                                }),
                            )
                            .test_support(),
                        );
                    el.content(move |_, _, _| menu)
                }),
            )
            .when(editor.keepalive == EditorKeepalive::Custom, |el| {
                el.child(
                    div()
                        .id("host-editor-custom-keepalive")
                        .child(small_input(&editor.custom_keepalive))
                        .test_support(),
                )
            });

        inset_group_card(palette)
            .p(px(10.0))
            .gap(px(10.0))
            .child(
                h_flex()
                    .items_start()
                    .gap(px(12.0))
                    .child(
                        editor_field(tr(lang, "Jump host", "跳板机"), jump_picker, palette)
                            .id("host-editor-jump-field")
                            .test_support(),
                    )
                    .child(
                        editor_field(
                            tr(lang, "TOTP secret", "TOTP 密钥"),
                            small_input(&editor.totp).mask_toggle(),
                            palette,
                        )
                        .id("host-editor-totp-field")
                        .test_support(),
                    ),
            )
            .child(
                h_flex()
                    .items_start()
                    .gap(px(12.0))
                    .child(
                        editor_field(
                            tr(lang, "Outbound Proxy", "出站代理"),
                            small_input(&editor.proxy),
                            palette,
                        )
                        .id("host-editor-proxy-field")
                        .test_support(),
                    )
                    .child(
                        editor_field(
                            tr(lang, "Proxy Password", "代理密码"),
                            small_input(&editor.proxy_password).mask_toggle(),
                            palette,
                        )
                        .id("host-editor-proxy-password-field")
                        .test_support(),
                    ),
            )
            .child(
                h_flex()
                    .items_start()
                    .flex_wrap()
                    .gap(px(14.0))
                    .child(
                        h_flex()
                            .id("host-editor-keepalive-setting")
                            .flex_shrink_0()
                            .items_start()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .pt(px(6.0))
                                    .text_xs()
                                    .text_color(palette.text_primary)
                                    .child(tr(lang, "Keepalive", "自动保活")),
                            )
                            .child(keepalive_picker)
                            .test_support(),
                    )
                    .child(
                        h_flex()
                            .id("host-editor-reconnect-setting")
                            .flex_shrink_0()
                            .h(px(28.0))
                            .items_center()
                            .gap(px(6.0))
                            .child(div().text_xs().text_color(palette.text_primary).child(tr(
                                lang,
                                "Auto reconnect",
                                "自动重新连接",
                            )))
                            .child(
                                small_switch("he-auto-reconnect")
                                    .checked(editor.auto_reconnect)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        if let Some(ActiveModal::HostEditor(editor)) =
                                            this.active_modal.as_mut()
                                        {
                                            editor.auto_reconnect = *checked;
                                            editor.clear_test();
                                            cx.notify();
                                        }
                                    })),
                            )
                            .test_support(),
                    )
                    .child(
                        h_flex()
                            .id("host-editor-x11-setting")
                            .flex_shrink_0()
                            .h(px(28.0))
                            .items_center()
                            .gap(px(6.0))
                            .child(div().text_xs().text_color(palette.text_primary).child(tr(
                                lang,
                                "Forward X11",
                                "转发 X11",
                            )))
                            .child(
                                small_switch("he-forward-x11")
                                    .checked(editor.forward_x11)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        if let Some(ActiveModal::HostEditor(editor)) =
                                            this.active_modal.as_mut()
                                        {
                                            editor.forward_x11 = *checked;
                                            editor.clear_test();
                                            cx.notify();
                                        }
                                    })),
                            )
                            .test_support(),
                    )
                    .child(
                        h_flex()
                            .id("host-editor-legacy-setting")
                            .flex_shrink_0()
                            .h(px(28.0))
                            .items_center()
                            .gap(px(6.0))
                            .child(div().text_xs().text_color(palette.text_primary).child(tr(
                                lang,
                                "Legacy algorithms",
                                "旧版算法",
                            )))
                            .child(
                                small_switch("he-legacy-algorithms")
                                    .checked(editor.legacy_algorithms)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        if let Some(ActiveModal::HostEditor(editor)) =
                                            this.active_modal.as_mut()
                                        {
                                            editor.legacy_algorithms = *checked;
                                            editor.clear_test();
                                            cx.notify();
                                        }
                                    })),
                            )
                            .test_support(),
                    ),
            )
    }
}

fn editor_dropdown(
    id: &'static str,
    trigger: impl IntoElement + 'static,
    open: bool,
    dropdown: EditorDropdown,
    cx: &mut Context<AppShell>,
) -> Popover {
    Popover::new(id)
        .w_full()
        .anchor(if dropdown == EditorDropdown::Keepalive {
            Anchor::BottomLeft
        } else {
            Anchor::TopLeft
        })
        .offset(px(6.0))
        .open(open)
        .trigger_with(move |_, _, _| trigger.into_any_element())
        .on_open_change(cx.listener(move |this, open, _, cx| {
            if let Some(ActiveModal::HostEditor(editor)) = this.active_modal.as_mut() {
                if *open {
                    editor.open_dropdown = Some(dropdown);
                } else if editor.open_dropdown == Some(dropdown) {
                    editor.open_dropdown = None;
                }
                cx.notify();
            }
        }))
}

pub(super) fn dropdown_trigger(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    open: bool,
    palette: &UiSemanticPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    let accent = palette.accent;
    h_flex()
        .id(id)
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label.clone())
        .aria_expanded(open)
        .w_full()
        .min_w_0()
        .h(px(28.0))
        .px(px(8.0))
        .gap(px(6.0))
        .items_center()
        .justify_between()
        .cursor_pointer()
        .rounded(palette.radius_control())
        .bg(palette.card)
        .border_1()
        .border_color(if open {
            palette.accent
        } else {
            palette.border_subtle
        })
        .hover(|el| el.bg(palette.hover))
        .focus_visible(move |el| el.border_color(accent))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(palette.text_primary)
                .child(label),
        )
        .child(
            Icon::new(if open {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            })
            .xsmall()
            .text_color(palette.text_muted),
        )
        .on_click(on_click)
}

pub(super) fn dropdown_option_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    subtitle: Option<String>,
    active: bool,
    palette: &UiSemanticPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label = label.into();
    h_flex()
        .id(id)
        .w_full()
        .min_w_0()
        .px(px(8.0))
        .py(px(5.0))
        .gap(px(6.0))
        .items_center()
        .justify_between()
        .cursor_pointer()
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label.clone())
        .rounded(palette.radius_control())
        .bg(if active {
            palette.hover
        } else {
            hsla(0.0, 0.0, 0.0, 0.0)
        })
        .hover(|el| el.bg(palette.hover))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(6.0))
                .items_center()
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(6.0))
                        .rounded_full()
                        .bg(if active {
                            palette.accent
                        } else {
                            hsla(0.0, 0.0, 0.0, 0.0)
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .text_xs()
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(palette.text_primary)
                        .child(label),
                ),
        )
        .when_some(subtitle, |el, sub| {
            el.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child(sub),
            )
        })
        .on_click(on_click)
}

pub(super) fn removable_pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    palette: &UiSemanticPalette,
    on_remove: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .px(px(7.0))
        .py(px(2.0))
        .gap(px(4.0))
        .items_center()
        .cursor_pointer()
        .rounded(palette.radius_control())
        .bg(palette.hover)
        .border_1()
        .border_color(palette.border_subtle)
        .text_xs()
        .text_color(palette.text_primary)
        .hover(|el| el.border_color(palette.border_strong))
        .child(label.into())
        .child(div().text_color(palette.text_muted).child("×"))
        .on_click(on_remove)
        .test_support()
}

fn editor_field(
    label: &'static str,
    control: impl IntoElement,
    palette: &UiSemanticPalette,
) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(px(4.0))
        .child(
            div()
                .text_xs()
                .text_color(palette.text_primary)
                .child(label),
        )
        .child(div().w_full().min_w_0().child(control))
}

fn selector_chip(id: impl Into<ElementId>, label: impl Into<SharedString>, active: bool) -> Button {
    Button::new(id).xsmall().label(label).map(|button| {
        if active {
            button.primary()
        } else {
            button.outline()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use EditorProtocolKind::{Mosh, Rdp, Serial, Ssh, Telnet, Vnc};
    use pipit_core::HostOs;

    #[gpui_kit::test]
    fn editor_dropdowns_float_above_the_form(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt;
        use parking_lot::RwLock;
        use pipit_core::{AppLanguage, SessionRegistry, SettingsStore};
        use pipit_vault::VaultService;
        use std::sync::Arc;

        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let group = vault.create_group_in("Production", None).unwrap();
        let jump_host = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Jump server".into(),
                group_id: None,
                tags: vec!["prod".into()],
                protocol: ProtocolConfig::Ssh(SshHostConfig::new("192.0.2.1", 22, "root")),
                notes: None,
                appearance: HostAppearance::default(),
            })
            .unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.language = AppLanguage::ZhCn;
                settings.reduce_motion = true;
            })
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1000.0), px(800.0)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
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
                },
            )
            .unwrap()
        });

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("home-new-host", cx);
            window.render_frame(cx);
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(
                    editor.name.read(cx).presentation().placeholder().as_str(),
                    "默认为主机名或IP"
                );
            });
            assert!(window.try_find("host-editor-system-trigger").is_none());
            let tags_top = window.find("host-editor-tags-field").bounds().top();
            let auth_top = window.find("host-editor-auth-section").bounds().top();
            window.click("host-editor-group-trigger", cx);
            assert!(window.find("host-editor-group-menu").visible());
            assert_eq!(
                window.find("host-editor-tags-field").bounds().top(),
                tags_top
            );
            assert_eq!(
                window.find("host-editor-auth-section").bounds().top(),
                auth_top
            );
            window.click(
                SharedString::from(format!("host-editor-group-{}", group.meta.id)),
                cx,
            );
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.group_id, Some(group.meta.id));
                assert!(editor.open_dropdown.is_none());
            });
            window.click("host-editor-group-trigger", cx);
            window
                .within("host-editor-group-popover-menu")
                .click("input-state", cx);
            window.input("New group", cx);
            window.click("host-editor-create-group", cx);
            let created_group = vault
                .list_groups()
                .unwrap()
                .into_iter()
                .find(|item| item.name == "New group")
                .unwrap();
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.group_id, Some(created_group.meta.id));
            });

            window.click("host-editor-tags-trigger", cx);
            assert!(window.find("host-editor-tags-menu").visible());
            assert_eq!(
                window.find("host-editor-auth-section").bounds().top(),
                auth_top
            );
            window.click(("host-editor-tag-opt", 0usize), cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.selected_tags, ["prod"]);
            });
            window
                .within("host-editor-tags-menu")
                .click("input-state", cx);
            window.input("new-tag", cx);
            window.click("host-editor-create-tag", cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.selected_tags, ["prod", "new-tag"]);
            });
            window.press("escape", cx);
            assert!(window.try_find("host-editor-tags-menu").is_none());
            assert!(window.find("host-editor-close").visible());
            window.click("host-editor-tags-trigger", cx);
            assert!(window.find("host-editor-tags-menu").visible());
            window.click("host-editor-protocol-SSH", cx);
            assert!(window.try_find("host-editor-tags-menu").is_none());

            window.scroll(
                "host-editor-workspace",
                ScrollDelta::Pixels(point(px(0.0), px(-280.0))),
                cx,
            );
            assert!(window.find("host-editor-color-none").visible());
            assert!(window.find("host-editor-color-random").visible());
            assert!(window.find("host-editor-color-picker").visible());
            assert!(window.try_find("host-editor-color-custom-input").is_none());
            assert!(window.try_find("host-editor-color-apply").is_none());
            window.click("host-editor-color-picker", cx);
            window.render_frame(cx);
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert!(editor.color_picker.read(cx).is_open());
            });
            window.press("escape", cx);
            window.render_frame(cx);
            let picked = RgbColor::new(56, 126, 215);
            window.click("host-editor-color-blue", cx);
            window.render_frame(cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.color, Some(picked));
            });
            window.click("host-editor-color-random", cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert!(editor.color.is_some_and(|color| color != picked));
            });

            window.scroll(
                "host-editor-workspace",
                ScrollDelta::Pixels(point(px(0.0), px(-1200.0))),
                cx,
            );
            let proxy_top = window.find("host-editor-proxy-field").bounds().top();
            window.click("host-editor-jump-trigger", cx);
            assert!(window.find("host-editor-jump-menu").visible());
            assert_eq!(
                window.find("host-editor-proxy-field").bounds().top(),
                proxy_top
            );
            window.click(
                SharedString::from(format!("host-editor-jump-opt-{}", jump_host.meta.id)),
                cx,
            );
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(
                    editor.proxy_jumps,
                    [ProxyJumpSpec::HostId(jump_host.meta.id)]
                );
            });
            window.press("escape", cx);
            let reconnect_top = window.find("host-editor-reconnect-setting").bounds().top();
            window.click("host-editor-keepalive-trigger", cx);
            assert_eq!(
                window.find("host-editor-reconnect-setting").bounds().top(),
                reconnect_top
            );
            window.click("host-editor-keepalive-10", cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.keepalive, EditorKeepalive::Interval(10));
            });
        })
        .unwrap();

        cx.update_window(handle, |_, window, cx| {
            let picker = shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                editor.color_picker.clone()
            });
            picker.update(cx, |picker, cx| {
                picker.select_color(hsla_from_rgb(RgbColor::new(56, 126, 215)), window, cx)
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();

        cx.simulate_window_resize(handle.into(), size(px(480.0), px(520.0)));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.color, Some(RgbColor::new(56, 126, 215)));
            });
            window.scroll(
                "host-editor-workspace",
                ScrollDelta::Pixels(point(px(0.0), px(1200.0))),
                cx,
            );
            let tags_top = window.find("host-editor-tags-field").bounds().top();
            window.click("host-editor-group-trigger", cx);
            let menu = window.find("host-editor-group-popover-menu").bounds();
            assert!(menu.left() >= px(0.0) && menu.right() <= px(480.0));
            assert!(menu.top() >= px(0.0) && menu.bottom() <= px(520.0));
            assert_eq!(
                window.find("host-editor-tags-field").bounds().top(),
                tags_top
            );
            window.click("host-editor-group-none", cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.group_id, None);
            });
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn save_edit_and_reopen_profiles_with_password_and_key_file(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt;
        use parking_lot::RwLock;
        use pipit_core::{AppLanguage, SessionRegistry, SettingsStore};
        use pipit_vault::VaultService;
        use std::sync::Arc;

        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.db");
        let vault = Arc::new(VaultService::open(&path).unwrap());
        vault.initialize("fixture master password").unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.language = AppLanguage::En;
                settings.reduce_motion = true;
            })
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (window_handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(720.0), px(480.0)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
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
                },
            )
            .unwrap()
        });

        cx.update_window(window_handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("home-import-hosts").is_none());
            assert!(window.try_find("home-empty-import").is_none());
            assert!(window.find("home-empty-new-host").visible());
            assert!(window.try_find("home-new-local-terminal").is_none());
            window.click("home-new-host", cx);
            window.render_frame(cx);
            assert!(window.find("host-editor-close").visible());
            for removed in [
                "host-editor-cancel",
                "host-editor-section-general",
                "host-editor-section-auth",
                "host-editor-section-advanced",
                "host-editor-env-Production",
                "host-editor-connection-options",
                "host-editor-system-trigger",
            ] {
                assert!(window.try_find(removed).is_none(), "unexpected {removed}");
            }
            let protocol_bounds = window.find("host-editor-protocol-SSH").bounds();
            let address_bounds = window
                .within("host-editor-address-field")
                .find("input-state")
                .bounds();
            let port_bounds = window
                .within("host-editor-port-field")
                .find("input-state")
                .bounds();
            assert!(protocol_bounds.top() < address_bounds.top());
            assert_eq!(address_bounds.top(), port_bounds.top());
            assert!(address_bounds.left() < port_bounds.left());
            window.click("host-editor-protocol-Serial", cx);
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_mut() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.protocol, Serial);
                assert_eq!(
                    editor.name.read(cx).presentation().placeholder().as_str(),
                    "Defaults to the serial device"
                );
            });
            window.click("host-editor-protocol-RDP", cx);
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_mut() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.protocol, Rdp);
                assert_eq!(editor.port.read(cx).value(), "3389");
                assert_eq!(
                    editor.name.read(cx).presentation().placeholder().as_str(),
                    "Defaults to hostname or IP"
                );
            });
            window.click("host-editor-protocol-SSH", cx);
            window.scroll(
                "host-editor-workspace",
                ScrollDelta::Pixels(point(px(0.0), px(-1200.0))),
                cx,
            );
            assert!(window.find("host-editor-jump-trigger").visible());
            assert!(window.find("he-auto-reconnect").visible());
            let jump = window.find("host-editor-jump-field").bounds();
            let totp = window.find("host-editor-totp-field").bounds();
            let proxy = window.find("host-editor-proxy-field").bounds();
            let proxy_password = window.find("host-editor-proxy-password-field").bounds();
            assert_eq!(jump.top(), totp.top());
            assert!(jump.left() < totp.left());
            assert_eq!(proxy.top(), proxy_password.top());
            assert!(proxy.left() < proxy_password.left());
            assert!(jump.top() < proxy.top());
            assert!(
                window.find("host-editor-keepalive-setting").bounds().left()
                    < window.find("host-editor-reconnect-setting").bounds().left()
            );
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.keepalive, EditorKeepalive::Interval(30));
            });
            window.click("host-editor-keepalive-trigger", cx);
            window.scroll(
                "host-editor-workspace",
                ScrollDelta::Pixels(point(px(0.0), px(-1200.0))),
                cx,
            );
            for option in ["0", "10", "30", "60", "custom"] {
                assert!(
                    window
                        .try_find(SharedString::from(format!(
                            "host-editor-keepalive-{option}"
                        )))
                        .is_some(),
                    "missing keepalive option {option}"
                );
            }
            window.click("host-editor-keepalive-10", cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.keepalive, EditorKeepalive::Interval(10));
            });
            window.click("host-editor-keepalive-trigger", cx);
            window.scroll(
                "host-editor-workspace",
                ScrollDelta::Pixels(point(px(0.0), px(-1200.0))),
                cx,
            );
            window.click("host-editor-keepalive-custom", cx);
            assert!(window.find("host-editor-custom-keepalive").visible());
            window.scroll(
                "host-editor-workspace",
                ScrollDelta::Pixels(point(px(0.0), px(1200.0))),
                cx,
            );
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_mut() else {
                    panic!("expected host editor");
                };
                editor.auth = EditorAuthKind::PrivateKeyFile;
                cx.notify();
            });
            window.render_frame(cx);
            window.scroll(
                "host-editor-workspace",
                ScrollDelta::Pixels(point(px(0.0), px(-220.0))),
                cx,
            );
            assert!(window.find("host-editor-key-file-browse").visible());
            window.click("host-editor-key-file-browse", cx);
        })
        .unwrap();
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files);
            assert!(!options.directories);
            assert!(!options.multiple);
            Some(vec![std::path::PathBuf::from("fixture key.pem")])
        });
        cx.run_until_parked();
        cx.update_window(window_handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.key_file.read(cx).value(), "fixture key.pem");
            });
            window.click("host-editor-close", cx);
            for (name, auth) in [
                ("Password host", EditorAuthKind::Password),
                ("Key host", EditorAuthKind::PrivateKeyFile),
            ] {
                window.click("home-new-host", cx);
                shell.update(cx, |shell, cx| {
                    let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_mut() else {
                        panic!("expected host editor");
                    };
                    editor.auth = auth;
                    editor.keepalive = if auth == EditorAuthKind::Password {
                        EditorKeepalive::Custom
                    } else {
                        EditorKeepalive::Interval(0)
                    };
                    for (input, value) in [
                        (&editor.name, name),
                        (&editor.host, "127.0.0.1"),
                        (&editor.port, "1"),
                        (&editor.username, "fixture"),
                        (&editor.password, "fixture password"),
                        (&editor.key_file, "/tmp/pipit-fixture-ed25519"),
                        (&editor.custom_keepalive, "45"),
                    ] {
                        input.update(cx, |input, cx| input.set_value(value, window, cx));
                    }
                    shell.submit_host_editor(false, window, cx);
                });
                window.render_frame(cx);
            }
            let mut password = vault
                .list_hosts()
                .unwrap()
                .into_iter()
                .find(|host| host.name == "Password host")
                .unwrap();
            assert_eq!(password.appearance.icon, None);
            password.tags = vec!["Production".to_owned()];
            password.appearance.color = Some(RgbColor::new(214, 63, 75));
            password.appearance.icon = Some(HostOs::Windows);
            let password = vault.save_host(password).unwrap();
            shell.update(cx, |shell, cx| {
                assert_eq!(shell.host_icon_meta(&password).1, None);
                shell
                    .settings
                    .detected_host_os
                    .insert(password.meta.id, HostOs::Debian);
                assert_eq!(shell.host_icon_meta(&password).1, Some("Debian"));
                shell
                    .settings_store
                    .update(|settings| {
                        settings
                            .detected_host_os
                            .insert(password.meta.id, HostOs::Debian);
                    })
                    .unwrap();
                shell.open_host_editor(Some(&password), window, cx);
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_mut() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.keepalive, EditorKeepalive::Custom);
                assert_eq!(editor.custom_keepalive.read(cx).value(), "45");
                editor
                    .name
                    .update(cx, |input, cx| input.set_value("Renamed host", window, cx));
                editor
                    .host
                    .update(cx, |input, cx| input.set_value("127.0.0.2", window, cx));
                shell.submit_host_editor(false, window, cx);
                assert!(!shell.settings.detected_host_os.contains_key(&password.meta.id));
                assert!(
                    !shell
                        .settings_store
                        .snapshot()
                        .detected_host_os
                        .contains_key(&password.meta.id)
                );
                shell.host_filter_input.update(cx, |input, cx| {
                    input.set_value("no-matching-fixture", window, cx)
                });
            });
            window.render_frame(cx);
            assert!(window.find("home-clear-filter").visible());
            assert!(window.try_find("home-empty-new-host").is_none());
            window.click("home-clear-filter", cx);
            let saved_card = SharedString::from(format!("home-card-{}", password.meta.id));
            // The confirmed 224px card structure places this second card below
            // the initial 720×480 viewport. Reveal it before asserting visibility.
            for _ in 0..8 {
                let bounds = window.find(saved_card.clone()).bounds();
                let viewport = Bounds::new(point(px(0.0), px(0.0)), window.viewport_size());
                let clip = window.find("home-gallery-scroll").bounds().intersect(&viewport);
                if bounds.center().y >= clip.top() && bounds.center().y < clip.bottom() {
                    break;
                }
                window.scroll(
                    "home-gallery-scroll",
                    ScrollDelta::Pixels(point(px(0.0), clip.center().y - bounds.center().y)),
                    cx,
                );
            }
            assert!(window.find(saved_card).visible());

            let credential = vault
                .save_credential(pipit_core::CredentialRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    name: "Existing credential".into(),
                    username: Some("fixture".into()),
                    auth: AuthMethod::Password {
                        password: SecretText::new("fixture credential"),
                    },
                })
                .unwrap();
            let mut legacy = password.clone();
            legacy.meta = VaultRecordMeta::new(Uuid::nil());
            legacy.name = "Legacy credential host".into();
            if let ProtocolConfig::Ssh(config) = &mut legacy.protocol {
                config.auth = AuthMethod::CredentialRef {
                    credential_id: credential.meta.id,
                };
                config.keepalive_secs = 15;
            } else {
                panic!("expected SSH profile");
            }
            let legacy = vault.save_host(legacy).unwrap();
            shell.update(cx, |shell, cx| {
                shell.open_host_editor(Some(&legacy), window, cx);
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.auth, EditorAuthKind::CredentialRef);
                assert_eq!(editor.keepalive, EditorKeepalive::Custom);
                assert_eq!(editor.custom_keepalive.read(cx).value(), "15");
                shell.submit_host_editor(false, window, cx);
            });
            let saved = vault
                .list_hosts()
                .unwrap()
                .into_iter()
                .find(|host| host.name == "Legacy credential host")
                .unwrap();
            let config = saved.try_ssh_config().unwrap();
            assert_eq!(config.keepalive_secs, 15);
            assert!(matches!(config.auth, AuthMethod::CredentialRef { credential_id } if credential_id == credential.meta.id));
            window.remove_window();
        })
        .unwrap();

        let reopened = VaultService::open(&path).unwrap();
        let prepared = reopened
            .prepare_unlock_with_password(
                reopened.begin_unlock_attempt(),
                "fixture master password",
            )
            .unwrap();
        reopened.complete_unlock(prepared).unwrap();
        let hosts = reopened.list_hosts().unwrap();
        assert_eq!(hosts.len(), 3);
        assert!(hosts.iter().any(|host| {
            host.name == "Renamed host"
                && host.tags == ["Production"]
                && host.appearance.color == Some(RgbColor::new(214, 63, 75))
                && host.appearance.icon == Some(HostOs::Windows)
                && host
                    .try_ssh_config()
                    .is_some_and(|config| config.keepalive_secs == 45)
                && matches!(
                    host.try_ssh_config().map(|config| &config.auth),
                    Some(AuthMethod::Password { .. })
                )
        }));
        assert!(hosts.iter().any(|host| {
            host.name == "Key host"
                && host
                    .try_ssh_config()
                    .is_some_and(|config| config.keepalive_secs == 0)
                && matches!(
                    host.try_ssh_config().map(|config| &config.auth),
                    Some(AuthMethod::PrivateKeyFile { .. })
                )
        }));
    }

    #[::core::prelude::v1::test]
    fn protocol_switch_only_changes_an_empty_or_default_port() {
        assert_eq!(port_after_switch(Ssh, Rdp, "22").as_deref(), Some("3389"));
        assert_eq!(port_after_switch(Ssh, Telnet, "").as_deref(), Some("23"));
        assert_eq!(port_after_switch(Rdp, Serial, "3389").as_deref(), Some(""));
        assert_eq!(port_after_switch(Serial, Vnc, "").as_deref(), Some("5900"));
        assert_eq!(port_after_switch(Ssh, Rdp, "2222"), None);
        assert_eq!(port_after_switch(Rdp, Serial, "3390"), None);
        assert_eq!(port_after_switch(Serial, Mosh, "3390"), None);
        assert_eq!(port_after_switch(Serial, Mosh, "bad"), None);
    }

    #[::core::prelude::v1::test]
    fn validation_checks_host_auth_and_proxy_jump() {
        assert_eq!(network_port(Ssh, "", "22"), Err(EditorError::Hostname));
        assert_eq!(
            network_port(Telnet, "host", "65536"),
            Err(EditorError::Port)
        );
        assert_eq!(network_port(Rdp, "host", "0"), Err(EditorError::Port));
        assert_eq!(network_port(Vnc, "host", ""), Ok(5900));
        assert_eq!(serial_baud("", "115200"), Err(EditorError::SerialDevice));
        assert_eq!(serial_baud("COM3", "0"), Err(EditorError::Baud));
        assert_eq!(
            validate_ssh_auth(EditorAuthKind::CredentialRef, "", "", "", None),
            Err(EditorError::Credential)
        );
        assert_eq!(
            validate_ssh_auth(EditorAuthKind::Password, "ops", "", "", None),
            Err(EditorError::Password)
        );
    }

    #[::core::prelude::v1::test]
    fn custom_keepalive_rejects_values_that_would_not_match_the_transport() {
        assert_eq!(EditorKeepalive::Custom.seconds("45"), Ok(45));
        assert_eq!(
            EditorKeepalive::Custom.seconds("4"),
            Err(EditorError::Keepalive)
        );
        assert_eq!(
            EditorKeepalive::Custom.seconds(""),
            Err(EditorError::Keepalive)
        );
        assert_eq!(
            EditorKeepalive::Custom.seconds("abc"),
            Err(EditorError::Keepalive)
        );
    }
}
