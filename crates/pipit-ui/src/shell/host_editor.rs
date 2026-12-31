use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Popover;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::color_picker::{ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_android::{Adb, AdbDevice};
#[cfg(test)]
use pipit_core::RgbColor;
use pipit_core::{
    AdbConfig, AdbTarget, AuthMethod, DesktopScalingMode, HostAppearance, HostColor, HostOs,
    HostProfile, MoshConfig, MoshPredictionPolicy, ProtocolConfig, ProxyJumpSpec,
    RdpClipboardFileMode, RdpClipboardMode, RdpConfig, ResolvedLanguage, SecretText, SerialConfig,
    SshFileTransferProtocol, SshHostConfig, SshProxyConfig, TelnetConfig, TerminalSize, TotpConfig,
    VaultRecordMeta, VncConfig,
};
use pipit_transport::{SshAttempt, SshFailure, SshProgress, SshTransport, discover_serial_ports};
use pipit_ui_controls::Button;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::actions::{shortcut_label, ui_mono_font};
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3, SPACE_4, SPACE_6, protocol_badge_colors};
use crate::i18n::tr;
use crate::smooth_scroll::SmoothScrollExt;
use crate::ui_kit::{
    inset_group_card, inset_group_divider, kbd_cap, segmented_option, segmented_shell, small_switch,
};
use crate::ui_theme::UiSemanticPalette;

use super::{
    ActiveModal, AppShell, ShellAsyncMessage,
    home_page::{ancestry, group_path_labels},
    host_color::{host_color_dot, hsla_from_rgb, rgb_color_from_hsla},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorDropdown {
    AdbDevice,
    HostIcon,
    Group,
    Tags,
    ProxyJump,
    Keepalive,
    SerialDevice,
    SerialBaud,
    RdpClipboardMode,
    RdpClipboardFileTransfer,
    RdpMapCmdShortcuts,
}

const EDITOR_FIELD_MAX_WIDTH: f32 = 296.0;
const EDITOR_FIELD_WIDE_MAX_WIDTH: f32 = 460.0;
const EDITOR_FIELD_LABEL_WIDTH: f32 = 96.0;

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
    Adb,
    Mosh,
    Serial,
    Telnet,
    Rdp,
    Vnc,
}

impl EditorProtocolKind {
    const ALL: [Self; 7] = [
        Self::Ssh,
        Self::Telnet,
        Self::Mosh,
        Self::Rdp,
        Self::Serial,
        Self::Vnc,
        Self::Adb,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Ssh => "SSH",
            Self::Adb => "ADB",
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
            Self::Serial | Self::Adb => None,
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
    AdbSerial,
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
            Self::AdbSerial => tr(
                lang,
                "Enter a valid ADB device serial.",
                "请输入有效的 ADB 设备序列号。",
            ),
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
                "原有凭据不可用，请选择其他验证方式。",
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
    let host_port = address.rsplit_once('@').map_or(address, |(_, host)| host);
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
    adb_wireless: bool,
    adb_serial: Entity<InputState>,
    adb_host: Entity<InputState>,
    adb_port: Entity<InputState>,
    adb_devices: Vec<AdbDevice>,
    adb_pair_open: bool,
    adb_pair_host: Entity<InputState>,
    adb_pair_port: Entity<InputState>,
    adb_pair_code: Entity<InputState>,
    adb_operation: Option<(Uuid, CancellationToken)>,
    adb_feedback: Option<(String, bool)>,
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
    color: HostColor,
    icon: Option<HostOs>,
    color_picker: Entity<ColorPickerState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    key_file: Entity<InputState>,
    rdp_password: Entity<InputState>,
    rdp_clipboard_mode: Option<RdpClipboardMode>,
    rdp_clipboard_file_transfer: Option<RdpClipboardFileMode>,
    rdp_map_cmd_clipboard_shortcuts: Option<bool>,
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
    file_transfer_protocol: Option<SshFileTransferProtocol>,
    error: Option<String>,
    connection_test: Option<HostEditorTest>,
    _subscriptions: Vec<Subscription>,
}

impl HostEditor {
    pub(super) fn clear_adb_secret(&self, window: &mut Window, cx: &mut App) {
        crate::ui_kit::reset_secret_input(&self.adb_pair_code, "", window, cx);
    }
    pub(super) fn set_color(
        &mut self,
        color: HostColor,
        window: &mut Window,
        cx: &mut Context<AppShell>,
    ) {
        self.color = color;
        match color {
            HostColor::Custom(rgb) => {
                self.color_picker.update(cx, |picker, cx| {
                    picker.select_color(hsla_from_rgb(rgb), window, cx)
                });
            }
            HostColor::None | HostColor::Theme => {
                self.color_picker
                    .update(cx, |picker, cx| picker.clear_value(window, cx));
            }
        }
        self.clear_test();
        cx.notify();
    }

    pub(super) fn clear_test(&mut self) {
        if let Some((_, cancel)) = self.adb_operation.take() {
            cancel.cancel();
        }
        self.adb_feedback = None;
        if let Some(HostEditorTest::Running { attempt, .. }) = self.connection_test.take() {
            attempt.cancel();
        }
    }

    pub(super) fn focus_target(&self, window: &mut Window, cx: &mut Context<AppShell>) {
        let field = if self.protocol == EditorProtocolKind::Serial {
            &self.serial_device
        } else if self.protocol == EditorProtocolKind::Adb {
            if self.adb_wireless {
                &self.adb_host
            } else {
                &self.adb_serial
            }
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
            EditorProtocolKind::Adb => {
                let target = if self.adb_wireless {
                    let port = self
                        .adb_port
                        .read(cx)
                        .value()
                        .trim()
                        .parse::<u16>()
                        .ok()
                        .filter(|port| *port != 0)
                        .ok_or(EditorError::Port)?;
                    AdbTarget::wireless(&self.adb_host.read(cx).value(), port)
                        .ok_or(EditorError::Hostname)?
                } else {
                    AdbTarget::usb(&self.adb_serial.read(cx).value())
                        .ok_or(EditorError::AdbSerial)?
                };
                ProtocolConfig::Adb(AdbConfig { target })
            }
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
            name.to_owned()
        } else if self.protocol == EditorProtocolKind::Serial {
            serial_device.to_owned()
        } else if self.protocol == EditorProtocolKind::Adb {
            match &protocol {
                ProtocolConfig::Adb(config) => config.target.address(),
                _ => unreachable!(),
            }
        } else {
            host.to_owned()
        };
        let notes = self.notes.read(cx).value();
        Ok(HostProfile {
            meta: self.existing.as_ref().map_or_else(
                || VaultRecordMeta::new(Uuid::nil()),
                |host| host.meta.clone(),
            ),
            name,
            group_id: self.group_id,
            tags: self.selected_tags.clone(),
            protocol,
            notes: (!notes.trim().is_empty()).then(|| notes.to_string()),
            appearance: HostAppearance {
                color: self.color,
                icon: self.icon,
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
                ssh.file_transfer_protocol = self.file_transfer_protocol;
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
            EditorProtocolKind::Rdp => {
                let base_rdp = match original {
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
                        clipboard_mode: None,
                        clipboard_file_transfer: None,
                        map_cmd_clipboard_shortcuts: None,
                    },
                };
                let effective_mode = self
                    .rdp_clipboard_mode
                    .unwrap_or(settings.rdp_defaults.default_clipboard_mode);
                let clipboard_file_transfer = self
                    .rdp_clipboard_file_transfer
                    .map(|mode| mode.clamped_for_mode(effective_mode));
                Ok(ProtocolConfig::Rdp(RdpConfig {
                    hostname: hostname.to_owned(),
                    port,
                    username: username.to_owned(),
                    password: password(&self.rdp_password),
                    clipboard_mode: self.rdp_clipboard_mode,
                    clipboard_file_transfer,
                    map_cmd_clipboard_shortcuts: self.rdp_map_cmd_clipboard_shortcuts,
                    ..base_rdp
                }))
            }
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
            EditorProtocolKind::Serial | EditorProtocolKind::Adb => unreachable!(),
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
            EditorError::AdbSerial => &self.adb_serial,
            EditorError::Hostname => {
                if self.protocol == EditorProtocolKind::Adb {
                    &self.adb_host
                } else {
                    &self.host
                }
            }
            EditorError::Port => {
                if self.protocol == EditorProtocolKind::Adb {
                    &self.adb_port
                } else {
                    &self.port
                }
            }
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
    fn run_editor_adb_operation(
        &mut self,
        refresh: bool,
        pairing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        let Some(ActiveModal::HostEditor(editor)) = self.active_modal.as_mut() else {
            return;
        };
        if let Some((_, cancel)) = editor.adb_operation.take() {
            cancel.cancel();
            crate::ui_kit::reset_secret_input(
                &editor.adb_pair_code,
                tr(lang, "Six-digit code", "六位配对码"),
                window,
                cx,
            );
            editor.adb_feedback = Some((tr(lang, "Canceled", "已取消").into(), false));
            cx.notify();
            return;
        }
        let config = match editor.profile(&self.settings, cx) {
            Ok(HostProfile {
                protocol: ProtocolConfig::Adb(config),
                ..
            }) => Some(config),
            _ if refresh || pairing => None,
            Err(error) => {
                editor.show_error(error, lang, window, cx);
                cx.notify();
                return;
            }
            _ => return,
        };
        let pair_host = editor.adb_pair_host.read(cx).value();
        let pair_port = editor.adb_pair_port.read(cx).value();
        let pair_host = if pair_host.trim().is_empty() {
            editor.adb_host.read(cx).value()
        } else {
            pair_host
        };
        let pair_target = pair_port
            .trim()
            .parse::<u16>()
            .ok()
            .and_then(|port| AdbTarget::wireless(pair_host.trim(), port));
        let code = Zeroizing::new(if pairing {
            editor.adb_pair_code.read(cx).value().to_string()
        } else {
            String::new()
        });
        if pairing {
            crate::ui_kit::reset_secret_input(
                &editor.adb_pair_code,
                tr(lang, "Six-digit code", "六位配对码"),
                window,
                cx,
            );
            if pair_target.is_none()
                || code.len() != 6
                || !code.bytes().all(|byte| byte.is_ascii_digit())
            {
                editor.adb_feedback = Some((
                    tr(
                        lang,
                        "Enter the pairing address, port and six-digit code",
                        "请填写配对地址、端口和六位码",
                    )
                    .into(),
                    true,
                ));
                cx.notify();
                return;
            }
        }
        let id = Uuid::new_v4();
        let cancel = CancellationToken::new();
        editor.adb_operation = Some((id, cancel.clone()));
        editor.adb_feedback = Some((tr(lang, "Working…", "正在处理…").into(), false));
        let adb = Adb::new(&self.settings.adb).with_cancellation(cancel.clone());
        let runtime = self.tokio_handle.clone();
        cx.spawn_in(window, async move |view, cx| {
            let result = runtime
                .spawn(async move {
                    if refresh {
                        return adb
                            .devices()
                            .await
                            .map(|devices| (Some(devices), String::new(), false));
                    }
                    if pairing {
                        adb.pair(&pair_target.unwrap().address(), &code).await?;
                    }
                    drop(code);
                    let has_connection_target = config.is_some();
                    let result = if let Some(config) = config {
                        adb.prepare(&config).await.map(|_| ())
                    } else {
                        Ok(())
                    };
                    if pairing {
                        let failed = result.is_err();
                        return Ok((
                            None,
                            match result {
                                Ok(()) if has_connection_target => {
                                    tr(lang, "Paired. Device ready", "配对完成，设备已就绪").into()
                                }
                                Ok(()) => tr(
                                    lang,
                                    "Paired. Enter the connection port",
                                    "配对完成，请填写连接端口",
                                )
                                .into(),
                                Err(error) => format!(
                                    "{}: {}",
                                    tr(lang, "Paired; connection failed", "配对完成，连接失败"),
                                    super::adb_sessions::adb_error_message(
                                        lang,
                                        &error.to_string()
                                    )
                                ),
                            },
                            failed,
                        ));
                    }
                    result.map(|_| {
                        (
                            None,
                            tr(lang, "ADB connection verified", "ADB 连接已验证").into(),
                            false,
                        )
                    })
                })
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| {
                    result.map_err(|error: pipit_core::CoreError| error.to_string())
                });
            let _ = view.update_in(cx, |view, _, cx| {
                let Some(ActiveModal::HostEditor(editor)) = view.active_modal.as_mut() else {
                    return;
                };
                if cancel.is_cancelled()
                    || !editor
                        .adb_operation
                        .as_ref()
                        .is_some_and(|(current, _)| *current == id)
                {
                    return;
                }
                editor.adb_operation = None;
                editor.adb_feedback = Some(match result {
                    Ok((devices, message, failed)) => {
                        if let Some(devices) = devices {
                            editor.adb_devices = devices;
                        }
                        (
                            if message.is_empty() {
                                tr(lang, "Devices refreshed", "设备已刷新").into()
                            } else {
                                message
                            },
                            failed,
                        )
                    }
                    Err(error) => (super::adb_sessions::adb_error_message(lang, &error), true),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn choose_editor_adb_tool(
        &mut self,
        automatic: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if automatic {
            if let Err(error) = self
                .settings_store
                .update(|settings| settings.adb.program = None)
            {
                self.show_toast(error.to_string(), cx);
                return;
            }
            self.pause_adb_attempts("Connection canceled");
            self.settings.adb.program = None;
            if let Some(ActiveModal::HostEditor(editor)) = self.active_modal.as_mut() {
                editor.clear_test();
            }
            cx.notify();
            return;
        }
        let Some(ActiveModal::HostEditor(editor)) = self.active_modal.as_ref() else {
            return;
        };
        let input_id = editor.adb_serial.entity_id();
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(
                tr(
                    self.lang(),
                    "Choose adb from Platform-Tools",
                    "选择 Platform-Tools 中的 adb",
                )
                .into(),
            ),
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
            let _ = view.update_in(cx, |view, _, cx| {
                let Some(ActiveModal::HostEditor(editor)) = view.active_modal.as_mut() else {
                    return;
                };
                if editor.adb_serial.entity_id() != input_id {
                    return;
                }
                editor.clear_test();
                if let Err(error) = view
                    .settings_store
                    .update(|settings| settings.adb.program = Some(path.clone()))
                {
                    editor.error = Some(error.to_string());
                } else {
                    view.settings.adb.program = Some(path);
                    view.pause_adb_attempts("Connection canceled");
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_editor_adb(
        &self,
        editor: &HostEditor,
        palette: &UiSemanticPalette,
        dropdown_width: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = self.lang();
        let mut fields = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_2))
            .child(editor_field(
                tr(lang, "Connection", "连接方式"),
                segmented_shell(palette).children([false, true].into_iter().map(|wireless| {
                    segmented_option(
                        if wireless {
                            "host-editor-adb-wireless"
                        } else {
                            "host-editor-adb-usb"
                        },
                        if wireless {
                            tr(lang, "Wireless", "无线")
                        } else {
                            "USB"
                        },
                        editor.adb_wireless == wireless,
                        palette,
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if let Some(ActiveModal::HostEditor(editor)) = view.active_modal.as_mut() {
                            editor.adb_wireless = wireless;
                            editor.adb_pair_open = false;
                            editor.clear_test();
                            crate::ui_kit::reset_secret_input(
                                &editor.adb_pair_code,
                                tr(lang, "Six-digit code", "六位配对码"),
                                window,
                                cx,
                            );
                            editor.focus_target(window, cx);
                        }
                        cx.notify();
                    }))
                    .test_support()
                })),
                palette,
            ));
        if editor.adb_wireless {
            fields = fields
                .child(
                    editor_row()
                        .child(
                            editor_field(
                                tr(lang, "Host", "主机"),
                                editor_input(&editor.adb_host, palette).font_family(ui_mono_font()),
                                palette,
                            )
                            .id("host-editor-adb-host-field"),
                        )
                        .child(
                            editor_field(
                                tr(lang, "Connect port", "连接端口"),
                                div()
                                    .w(px(112.0))
                                    .child(editor_input(&editor.adb_port, palette)),
                                palette,
                            )
                            .id("host-editor-adb-port-field"),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(
                            lang,
                            "Use the port shown on Wireless debugging",
                            "使用无线调试页显示的连接端口",
                        )),
                )
                .child(editor_field(
                    tr(lang, "Pairing", "无线配对"),
                    h_flex().items_center().child(
                        Button::new("host-editor-adb-pair-toggle")
                            .small()
                            .outline()
                            .label(tr(lang, "Pair device", "配对设备"))
                            .on_click(cx.listener(|view, _, window, cx| {
                                let lang = view.lang();
                                if let Some(ActiveModal::HostEditor(editor)) =
                                    view.active_modal.as_mut()
                                {
                                    editor.adb_pair_open = !editor.adb_pair_open;
                                    editor.clear_test();
                                    crate::ui_kit::reset_secret_input(
                                        &editor.adb_pair_code,
                                        tr(lang, "Six-digit code", "六位配对码"),
                                        window,
                                        cx,
                                    );
                                }
                                cx.notify();
                            })),
                    ),
                    palette,
                ));
            if editor.adb_pair_open {
                fields = fields
                    .child(
                        editor_row()
                            .child(editor_field(
                                tr(lang, "Pair host", "配对主机"),
                                editor_input(&editor.adb_pair_host, palette),
                                palette,
                            ))
                            .child(editor_field(
                                tr(lang, "Pair port", "配对端口"),
                                div()
                                    .w(px(112.0))
                                    .child(editor_input(&editor.adb_pair_port, palette)),
                                palette,
                            )),
                    )
                    .child(editor_field(
                        tr(lang, "Pair code", "配对码"),
                        h_flex()
                            .gap(px(SPACE_2))
                            .child(
                                div().w(px(112.0)).child(
                                    editor_input(&editor.adb_pair_code, palette)
                                        .disabled(editor.adb_operation.is_some()),
                                ),
                            )
                            .child(
                                Button::new("host-editor-adb-pair")
                                    .small()
                                    .outline()
                                    .label(tr(lang, "Pair", "配对"))
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.run_editor_adb_operation(false, true, window, cx)
                                    })),
                            ),
                        palette,
                    ))
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(
                                lang,
                                "Pairing and connection use separate ports",
                                "配对端口与连接端口分别填写",
                            )),
                    );
            }
        } else {
            let open = editor.open_dropdown == Some(EditorDropdown::AdbDevice);
            let picker = editor_dropdown(
                "host-editor-adb-devices",
                dropdown_trigger(
                    "host-editor-adb-device-trigger",
                    tr(lang, "Select device", "选择设备"),
                    open,
                    palette,
                    |_, _, _| {},
                ),
                open,
                EditorDropdown::AdbDevice,
                cx,
            )
            .when(open, |popover| {
                let mut list = v_flex()
                    .id("host-editor-adb-device-menu")
                    .w(dropdown_width.max(px(250.0)))
                    .max_h(px(180.0))
                    .overflow_y_scroll()
                    .p(px(4.0))
                    .rounded(palette.radius_control())
                    .bg(palette.popover)
                    .border_1()
                    .border_color(palette.border_strong);
                if editor.adb_devices.is_empty() {
                    list = list.child(div().p(px(6.0)).child(tr(
                        lang,
                        "Refresh to discover devices",
                        "刷新以发现设备",
                    )));
                }
                for (index, device) in editor
                    .adb_devices
                    .iter()
                    .filter(|device| !device.wireless)
                    .enumerate()
                {
                    let serial = device.serial.clone();
                    let label = format!(
                        "{} · {} · {}",
                        device.model,
                        serial,
                        super::adb_sessions::adb_device_state(lang, &device.state)
                    );
                    list = list.child(dropdown_option_row(
                        ("host-editor-adb-device", index),
                        label,
                        None,
                        editor.adb_serial.read(cx).value().as_str() == serial,
                        palette,
                        cx.listener(move |view, _, window, cx| {
                            if let Some(ActiveModal::HostEditor(editor)) =
                                view.active_modal.as_mut()
                            {
                                editor.adb_serial.update(cx, |input, cx| {
                                    input.set_value(serial.clone(), window, cx)
                                });
                                editor.open_dropdown = None;
                                editor.clear_test();
                            }
                            cx.notify();
                        }),
                    ));
                }
                popover.content(move |_, _, _| list.smooth_y_scroll("host-editor-adb-device-menu"))
            });
            let device_field = editor_field(
                tr(lang, "Device", "设备"),
                h_flex()
                    .w_full()
                    .gap(px(SPACE_2))
                    .child(div().flex_1().min_w_0().child(picker))
                    .child(
                        Button::new("host-editor-adb-refresh")
                            .small()
                            .outline()
                            .label(tr(lang, "Refresh", "刷新"))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.run_editor_adb_operation(true, false, window, cx)
                            })),
                    ),
                palette,
            );
            let serial_field = editor_field(
                tr(lang, "Serial", "序列号"),
                editor_input(&editor.adb_serial, palette).font_family(ui_mono_font()),
                palette,
            )
            .id("host-editor-adb-serial-field");
            fields = fields.child(editor_row().child(device_field).child(serial_field));
            if let Some(device) = editor
                .adb_devices
                .iter()
                .find(|device| device.serial == editor.adb_serial.read(cx).value().trim())
            {
                fields = fields.child(
                    div()
                        .text_size(palette.font_caption())
                        .text_color(if device.authorized() {
                            palette.success_fg
                        } else {
                            palette.warning_fg
                        })
                        .child(super::adb_sessions::adb_device_state(lang, &device.state)),
                );
            }
        }
        fields
    }

    fn render_editor_adb_tool(&self, palette: &UiSemanticPalette, cx: &mut Context<Self>) -> Div {
        let lang = self.lang();
        let path = Adb::new(&self.settings.adb).program().display().to_string();
        editor_row()
            .child(editor_field(
                tr(lang, "ADB tool", "ADB 工具"),
                h_flex()
                    .gap(px(SPACE_2))
                    .child(
                        Button::new("host-editor-adb-tool")
                            .small()
                            .outline()
                            .label(tr(lang, "Choose path", "选择路径"))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.choose_editor_adb_tool(false, window, cx)
                            })),
                    )
                    .child(
                        Button::new("host-editor-adb-tool-auto")
                            .small()
                            .outline()
                            .label(tr(lang, "Automatic", "自动检测"))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.choose_editor_adb_tool(true, window, cx)
                            })),
                    ),
                palette,
            ))
            .child(
                div()
                    .id("host-editor-adb-path")
                    .flex_1()
                    .min_w(px(220.0))
                    .h(palette.style.control_h_sm())
                    .line_height(palette.style.control_h_sm())
                    .truncate()
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(path.clone())
                    .tooltip(move |window, cx| Tooltip::new(path.clone()).build(window, cx)),
            )
    }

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
        let mut rdp_clipboard_mode = None;
        let mut rdp_clipboard_file_transfer = None;
        let mut rdp_map_cmd_clipboard_shortcuts = None;
        let mut vnc_password = "";
        let mut username = "root";
        let (adb_wireless, adb_serial, adb_host, adb_port) = match original {
            Some(ProtocolConfig::Adb(AdbConfig {
                target: AdbTarget::Usb { serial },
            })) => (false, serial.as_str(), "", None),
            Some(ProtocolConfig::Adb(AdbConfig {
                target: AdbTarget::Wireless { hostname, port },
            })) => (true, "", hostname.as_str(), Some(*port)),
            _ => (false, "", "", None),
        };
        let (protocol, host, port) = match original {
            Some(ProtocolConfig::Adb(_)) => (EditorProtocolKind::Adb, "", None),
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
                rdp_clipboard_mode = rdp.clipboard_mode;
                rdp_clipboard_file_transfer = rdp.clipboard_file_transfer;
                rdp_map_cmd_clipboard_shortcuts = rdp.map_cmd_clipboard_shortcuts;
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
        let mut auth = EditorAuthKind::Password;
        let mut forward_x11 = false;
        let mut auto_reconnect = self.settings.ssh_defaults.default_auto_reconnect;
        let mut legacy_algorithms = false;
        let mut file_transfer_protocol = None;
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
            file_transfer_protocol = ssh.file_transfer_protocol;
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
        let initial_color = existing.map_or(HostColor::None, |host| host.appearance.color);
        let color_picker = cx.new(|cx| {
            let picker = ColorPickerState::new(window, cx);
            if let Some(color) = initial_color.custom_rgb() {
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
            adb_wireless,
            adb_serial: input(adb_serial, tr(lang, "Device serial", "设备序列号"), false),
            adb_host: input(
                adb_host,
                tr(lang, "Wireless debugging host", "无线调试主机"),
                false,
            ),
            adb_port: input(
                &adb_port.map(|port| port.to_string()).unwrap_or_default(),
                tr(lang, "Connection port", "连接端口"),
                false,
            ),
            adb_devices: Vec::new(),
            adb_pair_open: false,
            adb_pair_host: input(adb_host, tr(lang, "Pairing host", "配对主机"), false),
            adb_pair_port: input("", tr(lang, "Pairing port", "配对端口"), false),
            adb_pair_code: input("", tr(lang, "Six-digit code", "六位配对码"), true),
            adb_operation: None,
            adb_feedback: None,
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
                } else if protocol == EditorProtocolKind::Adb {
                    tr(
                        lang,
                        "Defaults to the device or address",
                        "默认为设备或地址",
                    )
                } else {
                    tr(lang, "Defaults to hostname or IP", "默认为主机名或 IP")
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
            color: initial_color,
            icon: existing.and_then(|host| host.appearance.icon),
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
            rdp_clipboard_mode,
            rdp_clipboard_file_transfer,
            rdp_map_cmd_clipboard_shortcuts,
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
                tr(lang, "≥ 5 s", "≥ 5 秒"),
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
            file_transfer_protocol,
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
                    match value {
                        Some(hsla) => {
                            editor.color = HostColor::Custom(rgb_color_from_hsla(*hsla));
                        }
                        None if matches!(editor.color, HostColor::Custom(_)) => {
                            editor.color = HostColor::None;
                        }
                        None => {}
                    }
                    editor.clear_test();
                    cx.notify();
                }
            },
        ));
        editor
            ._subscriptions
            .push(cx.observe(&color_picker, |_, _, cx| cx.notify()));
        for input in [
            &editor.adb_serial,
            &editor.adb_host,
            &editor.adb_port,
            &editor.adb_pair_host,
            &editor.adb_pair_port,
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
        let lang = self.lang();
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
            Err(failure) => {
                HostEditorTest::Failed(super::ssh_sessions::format_ssh_failure(lang, &failure))
            }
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
                || existing.connection_identity() != profile.connection_identity()
        });
        match self.vault.save_host(profile) {
            Ok(profile) => {
                self.reconcile_home_inventory_selection();
                if target_changed {
                    self.settings.detected_host_os.remove(&profile.meta.id);
                    self.settings
                        .detected_host_os_versions
                        .remove(&profile.meta.id);
                    let _ = self.settings_store.update(|settings| {
                        settings.detected_host_os.remove(&profile.meta.id);
                        settings.detected_host_os_versions.remove(&profile.meta.id);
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
            } else if protocol == EditorProtocolKind::Adb {
                tr(
                    lang,
                    "Defaults to the device or address",
                    "默认为设备或地址",
                )
            } else {
                tr(lang, "Defaults to hostname or IP", "默认为主机名或 IP")
            };
            input.set_placeholder(placeholder, window, cx);
        });
        editor.protocol = protocol;
        if protocol != EditorProtocolKind::Adb {
            editor.adb_pair_open = false;
            crate::ui_kit::reset_secret_input(
                &editor.adb_pair_code,
                tr(lang, "Six-digit code", "六位配对码"),
                window,
                cx,
            );
        }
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
        let testing = matches!(editor.connection_test, Some(HostEditorTest::Running { .. }))
            || editor.adb_operation.is_some();
        let test_feedback = editor
            .connection_test
            .as_ref()
            .map(|test| match test {
                HostEditorTest::Running {
                    progress: Some(progress),
                    ..
                } => (
                    format!(
                        "{} ({}/{})",
                        super::ssh_sessions::ssh_stage_label(lang, progress.stage),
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
                    palette.success_fg,
                ),
                HostEditorTest::Failed(error) => (error.clone(), palette.danger_fg),
            })
            .or_else(|| {
                editor.adb_feedback.clone().map(|(message, failed)| {
                    (
                        message,
                        if failed {
                            palette.danger_fg
                        } else {
                            palette.success_fg
                        },
                    )
                })
            });
        let rail = self.render_host_editor_navigation(editor, &palette, cx);
        let dialog_width = px(680.0).min(viewport.width - px(32.0));
        let dialog_height = px(620.0).min(viewport.height - px(48.0));
        let dropdown_width = px(EDITOR_FIELD_MAX_WIDTH - EDITOR_FIELD_LABEL_WIDTH - SPACE_1)
            .max(px(120.0))
            .min((viewport.width - px(16.0)).max(px(1.0)));
        let workspace = self.render_host_editor_workspace(editor, &palette, dropdown_width, cx);
        let title = if editor
            .existing
            .as_ref()
            .is_some_and(|host| !host.meta.id.is_nil())
        {
            tr(lang, "Edit Host", "编辑主机")
        } else {
            tr(lang, "New Host", "新建主机")
        };

        v_flex()
            .id("host-editor-dialog")
            .test_support()
            .w(dialog_width)
            .h(dialog_height)
            .min_w_0()
            .overflow_hidden()
            .rounded(palette.radius_sheet())
            // Opaque canvas sheet so grouped `card` sections separate cleanly by tone.
            .bg(palette.canvas)
            .border_1()
            .border_color(palette.border_subtle)
            .shadow_lg()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_3))
                    .px(px(SPACE_4))
                    .pt(px(SPACE_3))
                    .pb(px(SPACE_1))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(SPACE_2))
                            .py(px(SPACE_1))
                            .rounded(palette.radius_badge())
                            .bg(protocol_colors.bg)
                            .text_size(palette.font_caption())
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
                                    .text_size(palette.font_subtitle())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(palette.font_caption())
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
                                .icon(Icon::new(IconName::Close).size(px(14.0)))
                                .accessibility_label(tr(lang, "Close", "关闭"))
                                .tooltip(tr(lang, "Close", "关闭"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.dismiss_modal(window, cx)
                                })),
                        ),
                    ),
            )
            .child(rail)
            .child(workspace)
            .when_some(test_feedback, |form, (message, color)| {
                let tooltip_message = message.clone();
                form.child(
                    h_flex()
                        .id("host-editor-test-feedback")
                        .flex_shrink_0()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(SPACE_2))
                        .px(px(SPACE_4))
                        .py(px(SPACE_2))
                        .border_t_1()
                        .border_color(palette.border_hairline)
                        .aria_label(message.clone())
                        .tooltip(move |window, cx| {
                            Tooltip::new(tooltip_message.clone()).build(window, cx)
                        })
                        .child(div().size(px(6.0)).flex_shrink_0().rounded_full().bg(color))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_nowrap()
                                .truncate()
                                .text_size(palette.font_caption())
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
                    .px(px(SPACE_4))
                    .py(px(SPACE_3))
                    .border_t_1()
                    .border_color(palette.border_hairline)
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(SPACE_1))
                                    .child(kbd_cap(shortcut_label("Esc", "Esc"), false, &palette))
                                    .child(
                                        div()
                                            .text_size(palette.font_caption())
                                            .text_color(palette.text_muted)
                                            .child(tr(lang, "Cancel", "取消")),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(SPACE_1))
                                    .child(kbd_cap(
                                        shortcut_label("⌘↵", "Ctrl+Enter"),
                                        false,
                                        &palette,
                                    ))
                                    .child(
                                        div()
                                            .text_size(palette.font_caption())
                                            .text_color(palette.text_muted)
                                            .child(tr(lang, "Save & Connect", "保存并连接")),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .justify_end()
                            .flex_wrap()
                            .gap(px(SPACE_2))
                            .when(matches!(editor.protocol, EditorProtocolKind::Ssh | EditorProtocolKind::Adb), |buttons| {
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
                                            if matches!(&this.active_modal, Some(ActiveModal::HostEditor(editor)) if editor.protocol == EditorProtocolKind::Adb) {
                                                this.run_editor_adb_operation(false, false, window, cx);
                                            } else { this.start_ssh_test(window, cx); }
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
                                    .label(tr(lang, "Save & Connect", "保存连接"))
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
            .flex_wrap()
            .items_center()
            .gap(px(SPACE_2))
            .px(px(SPACE_4))
            .py(px(SPACE_2))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(palette.font_item())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .child(tr(lang, "Host type", "主机类型")),
            )
            .child(
                segmented_shell(palette)
                    .min_w_0()
                    .flex_shrink_1()
                    .flex_wrap()
                    .children(protocols.map(|item| {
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
                    })),
            )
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
            .gap(px(SPACE_2))
            .child(
                inset_group_card(palette)
                    .p(px(SPACE_3))
                    .gap(px(SPACE_2))
                    .child(editor_section_title(
                        tr(self.lang(), "General", "基本信息"),
                        palette,
                    ))
                    .child(self.render_editor_connection(
                        editor,
                        protocol,
                        palette,
                        dropdown_width,
                        cx,
                    ))
                    .child(self.render_editor_general(
                        editor,
                        protocol,
                        palette,
                        dropdown_width,
                        cx,
                    ))
                    .when(protocol == EditorProtocolKind::Adb, |card| {
                        card.child(self.render_editor_adb_tool(palette, cx))
                    }),
            )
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
            .when(protocol == EditorProtocolKind::Rdp, |el| {
                el.child(
                    div()
                        .id("host-editor-rdp-clipboard-section")
                        .child(self.render_editor_rdp_clipboard(
                            editor,
                            palette,
                            dropdown_width,
                            cx,
                        ))
                        .test_support(),
                )
            })
            .when(protocol.uses_ssh(), |el| {
                el.child(
                    div()
                        .id("host-editor-advanced-section")
                        .child(self.render_editor_advanced(editor, palette, dropdown_width, cx))
                        .test_support(),
                )
            });
        v_flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .when_some(editor.error.clone(), |el, error| {
                el.child(
                    h_flex()
                        .mx(px(SPACE_4))
                        .mt(px(SPACE_3))
                        .mb(px(SPACE_1))
                        .px(px(SPACE_2))
                        .py(px(6.0))
                        .gap(px(SPACE_2))
                        .items_center()
                        .flex_shrink_0()
                        .rounded(palette.radius_control())
                        .bg(palette.danger_bg)
                        .border_1()
                        .border_color(palette.danger_fg.opacity(0.35))
                        .text_size(palette.font_item())
                        .text_color(palette.danger_fg)
                        .child(
                            Icon::new(LucideIcon::CircleAlert)
                                .size(px(14.0))
                                .text_color(palette.danger_fg)
                                .flex_shrink_0(),
                        )
                        .child(div().flex_1().min_w_0().child(error)),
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
                    .px(px(SPACE_4))
                    .py(px(SPACE_3))
                    .child(contents)
                    .smooth_y_scroll("host-editor-workspace"),
            )
    }

    fn render_editor_connection(
        &self,
        editor: &HostEditor,
        protocol: EditorProtocolKind,
        palette: &UiSemanticPalette,
        dropdown_width: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = self.lang();
        if protocol == EditorProtocolKind::Adb {
            self.render_editor_adb(editor, palette, dropdown_width, cx)
        } else if protocol == EditorProtocolKind::Serial {
            let serial_open = editor.open_dropdown == Some(EditorDropdown::SerialDevice);
            let baud_open = editor.open_dropdown == Some(EditorDropdown::SerialBaud);
            let current_device = editor.serial_device.read(cx).value().to_string();
            let mut serial_options = editor.serial_ports.clone();
            if !current_device.is_empty()
                && !serial_options.iter().any(|port| port == &current_device)
            {
                serial_options.push(current_device);
            }
            let current_baud = editor.serial_baud.read(cx).value().to_string();
            let mut baud_options = vec![
                "9600".to_owned(),
                "19200".to_owned(),
                "38400".to_owned(),
                "57600".to_owned(),
                "115200".to_owned(),
            ];
            if !current_baud.is_empty() && !baud_options.iter().any(|baud| baud == &current_baud) {
                baud_options.push(current_baud);
            }
            let serial_picker = editor_dropdown(
                "host-editor-serial-device-popover",
                editable_dropdown_trigger(
                    "host-editor-serial-device-trigger",
                    &editor.serial_device,
                    serial_open,
                    palette,
                )
                .font_family(ui_mono_font()),
                serial_open,
                EditorDropdown::SerialDevice,
                cx,
            )
            .when(serial_open, |el| {
                let mut list = v_flex()
                    .id("host-editor-serial-device-menu")
                    .max_h(px(160.0))
                    .overflow_y_scroll()
                    .gap(px(2.0));
                if serial_options.is_empty() {
                    list = list.child(
                        div()
                            .px(px(6.0))
                            .py(px(4.0))
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(
                                lang,
                                "No serial devices detected. Type a device path directly.",
                                "未检测到串口设备，可直接输入设备路径。",
                            )),
                    );
                } else {
                    for (index, port) in serial_options.iter().enumerate() {
                        let port_value = port.clone();
                        let selected =
                            editor.serial_device.read(cx).value().as_str() == port.as_str();
                        list = list.child(
                            dropdown_option_row(
                                ("host-editor-serial-device-opt", index),
                                port.clone(),
                                None,
                                selected,
                                palette,
                                cx.listener(move |this, _, window, cx| {
                                    if let Some(ActiveModal::HostEditor(editor)) =
                                        this.active_modal.as_mut()
                                    {
                                        editor.serial_device.update(cx, |input, cx| {
                                            input.set_value(port_value.clone(), window, cx)
                                        });
                                        editor.open_dropdown = None;
                                        editor.clear_test();
                                        editor.error = None;
                                        cx.notify();
                                    }
                                }),
                            )
                            .test_support(),
                        );
                    }
                }
                let menu = v_flex()
                    .id("host-editor-serial-device-popover-menu")
                    .w(dropdown_width)
                    .p(px(4.0))
                    .gap(px(2.0))
                    .rounded(palette.radius_control())
                    .bg(palette.popover)
                    .border_1()
                    .border_color(palette.border_strong)
                    .shadow_sm()
                    .test_support()
                    .child(list.smooth_y_scroll("host-editor-serial-device-menu"));
                el.content(move |_, _, _| menu)
            });
            let baud_picker = editor_dropdown(
                "host-editor-serial-baud-popover",
                editable_dropdown_trigger(
                    "host-editor-serial-baud-trigger",
                    &editor.serial_baud,
                    baud_open,
                    palette,
                )
                .font_family(ui_mono_font()),
                baud_open,
                EditorDropdown::SerialBaud,
                cx,
            )
            .when(baud_open, |el| {
                let mut list = v_flex()
                    .id("host-editor-serial-baud-menu")
                    .max_h(px(160.0))
                    .overflow_y_scroll()
                    .gap(px(2.0));
                for (index, baud) in baud_options.iter().enumerate() {
                    let baud_value = baud.clone();
                    let selected = editor.serial_baud.read(cx).value().as_str() == baud.as_str();
                    list = list.child(
                        dropdown_option_row(
                            ("host-editor-serial-baud-opt", index),
                            baud.clone(),
                            None,
                            selected,
                            palette,
                            cx.listener(move |this, _, window, cx| {
                                if let Some(ActiveModal::HostEditor(editor)) =
                                    this.active_modal.as_mut()
                                {
                                    editor.serial_baud.update(cx, |input, cx| {
                                        input.set_value(baud_value.clone(), window, cx)
                                    });
                                    editor.open_dropdown = None;
                                    editor.clear_test();
                                    editor.error = None;
                                    cx.notify();
                                }
                            }),
                        )
                        .test_support(),
                    );
                }
                let menu = v_flex()
                    .id("host-editor-serial-baud-popover-menu")
                    .w(px(112.0))
                    .p(px(4.0))
                    .gap(px(2.0))
                    .rounded(palette.radius_control())
                    .bg(palette.popover)
                    .border_1()
                    .border_color(palette.border_strong)
                    .shadow_sm()
                    .test_support()
                    .child(list.smooth_y_scroll("host-editor-serial-baud-menu"));
                el.content(move |_, _, _| menu)
            });
            editor_row()
                .child(
                    editor_field(
                        tr(lang, "Serial device", "串口设备"),
                        serial_picker,
                        palette,
                    )
                    .id("host-editor-serial-device-field"),
                )
                .child(
                    editor_field(
                        tr(lang, "Baud rate", "波特率"),
                        div().w(px(112.0)).flex_shrink_0().child(baud_picker),
                        palette,
                    )
                    .id("host-editor-serial-baud-field"),
                )
        } else {
            editor_row()
                .child(
                    editor_field(
                        tr(lang, "Hostname or IP", "主机名或 IP"),
                        editor_input(&editor.host, palette).font_family(ui_mono_font()),
                        palette,
                    )
                    .id("host-editor-address-field"),
                )
                .child(
                    editor_field(
                        tr(lang, "Port", "端口"),
                        div()
                            .w(px(112.0))
                            .flex_shrink_0()
                            .child(editor_input(&editor.port, palette).font_family(ui_mono_font())),
                        palette,
                    )
                    .id("host-editor-port-field"),
                )
        }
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
                .child(list.smooth_y_scroll("host-editor-group-menu"))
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
                                .child(editor_input(&editor.new_group_input, palette)),
                        )
                        .child(
                            Button::new("host-editor-create-group")
                                .small()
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
        let tags_picker = editor_dropdown(
            "host-editor-tags-popover",
            tags_dropdown_trigger(
                "host-editor-tags-trigger",
                &editor.selected_tags,
                tr(lang, "Select or create tags", "选择或新建标签").into(),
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
                        .text_size(palette.font_caption())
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
                                palette,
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
                        .smooth_y_scroll("host-editor-tags-list")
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
                                .child(editor_input(&editor.new_tag_input, palette)),
                        )
                        .child(
                            Button::new("host-editor-create-tag")
                                .small()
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
                                            if !editor.selected_tags.iter().any(|item| item == tag)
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
        });

        let color_dot = host_color_dot(
            "host-editor",
            editor.color,
            &editor.color_picker,
            palette,
            lang,
            cx,
        );
        let icon_open = editor.open_dropdown == Some(EditorDropdown::HostIcon);
        let icon_label = editor
            .icon
            .map_or(tr(lang, "Automatic", "自动"), HostOs::name);
        let detected = editor
            .existing
            .as_ref()
            .and_then(|host| self.settings.detected_host_os.get(&host.meta.id).copied());
        let preview = editor.icon.or_else(|| {
            if protocol == EditorProtocolKind::Rdp {
                Some(HostOs::Windows)
            } else {
                detected
            }
        });
        let icon_trigger = dropdown_trigger(
            "host-editor-icon-trigger",
            icon_label,
            icon_open,
            palette,
            |_, _, _| {},
        )
        .when_some(
            preview.and_then(super::host_os_icon::host_os_image),
            |trigger, image| {
                trigger.child(img(image).size(px(18.0)).object_fit(ObjectFit::Contain))
            },
        )
        .test_support();
        let icon_picker = editor_dropdown(
            "host-editor-icon-popover",
            icon_trigger,
            icon_open,
            EditorDropdown::HostIcon,
            cx,
        )
        .when(icon_open, |popover| {
            let mut list = v_flex()
                .id("host-editor-icon-menu")
                .max_h(px(240.0))
                .overflow_y_scroll();
            for (index, system) in std::iter::once(None)
                .chain(HostOs::ALL.into_iter().map(Some))
                .enumerate()
            {
                let label = system.map_or(tr(lang, "Automatic", "自动"), HostOs::name);
                let row = dropdown_option_row(
                    ("host-editor-icon-option", index),
                    label,
                    None,
                    editor.icon == system,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(ActiveModal::HostEditor(editor)) = this.active_modal.as_mut() {
                            editor.icon = system;
                            editor.open_dropdown = None;
                            cx.notify();
                        }
                    }),
                )
                .when_some(
                    system.and_then(super::host_os_icon::host_os_image),
                    |row, image| {
                        row.child(img(image).size(px(18.0)).object_fit(ObjectFit::Contain))
                    },
                );
                list = list.child(row.test_support());
            }
            let menu = v_flex()
                .w(dropdown_width)
                .p(px(4.0))
                .rounded(palette.radius_control())
                .bg(palette.popover)
                .border_1()
                .border_color(palette.border_strong)
                .shadow_sm()
                .child(list.smooth_y_scroll("host-editor-icon-menu"));
            popover.content(move |_, _, _| menu)
        });

        v_flex()
            .gap(px(SPACE_2))
            .child(
                editor_row()
                    .child(
                        editor_field(
                            tr(lang, "Display name", "显示名称"),
                            editor_input(&editor.name, palette),
                            palette,
                        )
                        .id("host-editor-name-field")
                        .test_support(),
                    )
                    .child(
                        editor_field(tr(lang, "Group", "分组"), group_picker, palette)
                            .id("host-editor-group-field")
                            .test_support(),
                    ),
            )
            .child(
                editor_row()
                    .child(
                        editor_field(tr(lang, "Tags", "标签"), tags_picker, palette)
                            .id("host-editor-tags-field")
                            .test_support(),
                    )
                    .child(
                        editor_field(
                            tr(lang, "Notes", "备注"),
                            editor_input(&editor.notes, palette),
                            palette,
                        )
                        .id("host-editor-notes-field")
                        .test_support(),
                    ),
            )
            .child(
                editor_row()
                    .child(
                        editor_field(tr(lang, "Host icon", "主机图标"), icon_picker, palette)
                            .id("host-editor-icon-field")
                            .test_support(),
                    )
                    .child(
                        editor_field(tr(lang, "Color", "颜色"), color_dot, palette)
                            .id("host-editor-color-field")
                            .test_support(),
                    ),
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
        let fields = inset_group_card(palette)
            .p(px(SPACE_3))
            .gap(px(SPACE_2))
            .child(editor_section_title(
                tr(lang, "Authentication", "身份验证"),
                palette,
            ));
        let password_label = tr(lang, "Password", "密码");
        let username_label = tr(lang, "Username", "用户名");
        if protocol == EditorProtocolKind::Vnc {
            return fields.child(editor_field(
                password_label,
                editor_input(&editor.vnc_password, palette).mask_toggle(),
                palette,
            ));
        }
        if protocol == EditorProtocolKind::Rdp {
            return fields.child(
                editor_row()
                    .child(editor_field(
                        username_label,
                        editor_input(&editor.username, palette),
                        palette,
                    ))
                    .child(editor_field(
                        password_label,
                        editor_input(&editor.rdp_password, palette).mask_toggle(),
                        palette,
                    )),
            );
        }

        let mut auth_kinds = vec![
            EditorAuthKind::Password,
            EditorAuthKind::Agent,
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
        let choices = segmented_shell(palette)
            .min_w_0()
            .flex_shrink_1()
            .flex_wrap()
            .children(auth_kinds.into_iter().enumerate().map(|(i, kind)| {
                segmented_option(
                    ("host-editor-auth-kind", i),
                    kind.label(lang),
                    editor.auth == kind,
                    palette,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(ActiveModal::HostEditor(editor)) = this.active_modal.as_mut() {
                        editor.auth = kind;
                        editor.clear_test();
                        editor.error = None;
                        cx.notify();
                    }
                }))
                .test_support()
            }));
        fields
            .child(
                editor_row()
                    .child(
                        editor_field(
                            username_label,
                            editor_input(&editor.username, palette),
                            palette,
                        )
                        .id("host-editor-username-field")
                        .test_support(),
                    )
                    .when(editor.auth == EditorAuthKind::Password, |row| {
                        row.child(
                            editor_field(
                                password_label,
                                editor_input(&editor.password, palette).mask_toggle(),
                                palette,
                            )
                            .id("host-editor-password-field")
                            .test_support(),
                        )
                    }),
            )
            .child(
                editor_field_wide(tr(lang, "Method", "验证方式"), choices, palette)
                    .id("host-editor-method-field")
                    .test_support(),
            )
            .when(editor.auth == EditorAuthKind::PrivateKeyFile, |fields| {
                fields.child(editor_field_wide(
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
                                .child(editor_input(&editor.key_file, palette)),
                        )
                        .child(
                            Button::new("host-editor-key-file-browse")
                                .small()
                                .outline()
                                .label(tr(lang, "Browse…", "浏览…"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.choose_host_key_file(window, cx)
                                })),
                        ),
                    palette,
                ))
            })
    }

    fn render_editor_rdp_clipboard(
        &self,
        editor: &HostEditor,
        palette: &UiSemanticPalette,
        dropdown_width: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        use crate::settings_window::remote_desktop::{
            rdp_clipboard_file_mode_label, rdp_clipboard_mode_label,
        };

        let lang = self.lang();
        let global = &self.settings.rdp_defaults;
        let global_mode_label = rdp_clipboard_mode_label(lang, global.default_clipboard_mode);
        let global_file_label =
            rdp_clipboard_file_mode_label(lang, global.default_clipboard_file_transfer);
        let global_cmd_label = if global.default_map_cmd_clipboard_shortcuts {
            tr(lang, "On", "开启")
        } else {
            tr(lang, "Off", "关闭")
        };

        let effective_mode = editor
            .rdp_clipboard_mode
            .unwrap_or(global.default_clipboard_mode);
        let file_disabled = effective_mode == RdpClipboardMode::Disabled;

        let follow_mode_text = if lang.is_zh() {
            format!("跟随全局默认（当前：{global_mode_label}）")
        } else {
            format!("Follow Global Default (currently: {global_mode_label})")
        };
        let current_mode_label = match editor.rdp_clipboard_mode {
            None => follow_mode_text.clone(),
            Some(mode) => rdp_clipboard_mode_label(lang, mode).to_string(),
        };
        let mode_open = editor.open_dropdown == Some(EditorDropdown::RdpClipboardMode);
        let mode_picker = editor_dropdown(
            "host-editor-rdp-clipboard-popover",
            dropdown_trigger(
                "host-editor-rdp-clipboard-trigger",
                current_mode_label,
                mode_open,
                palette,
                |_, _, _| {},
            )
            .test_support(),
            mode_open,
            EditorDropdown::RdpClipboardMode,
            cx,
        )
        .when(mode_open, |popover| {
            let mut list = v_flex().id("host-editor-rdp-clipboard-menu").gap(px(2.0));
            let choices = [
                (None, follow_mode_text.clone(), "follow"),
                (
                    Some(RdpClipboardMode::Bidirectional),
                    rdp_clipboard_mode_label(lang, RdpClipboardMode::Bidirectional).to_string(),
                    "bidirectional",
                ),
                (
                    Some(RdpClipboardMode::LocalToRemoteOnly),
                    rdp_clipboard_mode_label(lang, RdpClipboardMode::LocalToRemoteOnly).to_string(),
                    "local-to-remote",
                ),
                (
                    Some(RdpClipboardMode::Disabled),
                    rdp_clipboard_mode_label(lang, RdpClipboardMode::Disabled).to_string(),
                    "disabled",
                ),
            ];
            for (choice, label, key) in choices {
                let active = editor.rdp_clipboard_mode == choice;
                list = list.child(
                    dropdown_option_row(
                        SharedString::from(format!("host-editor-rdp-clipboard-opt-{key}")),
                        label,
                        None,
                        active,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(ActiveModal::HostEditor(editor)) =
                                this.active_modal.as_mut()
                            {
                                editor.rdp_clipboard_mode = choice;
                                let next_effective = choice
                                    .unwrap_or(this.settings.rdp_defaults.default_clipboard_mode);
                                if let Some(file_override) = editor.rdp_clipboard_file_transfer {
                                    let clamped = file_override.clamped_for_mode(next_effective);
                                    if clamped != file_override {
                                        editor.rdp_clipboard_file_transfer = Some(clamped);
                                    }
                                }
                                editor.open_dropdown = None;
                                editor.clear_test();
                                editor.error = None;
                                cx.notify();
                            }
                        }),
                    )
                    .test_support(),
                );
            }
            let menu = v_flex()
                .w(dropdown_width.max(px(260.0)))
                .p(px(4.0))
                .rounded(palette.radius_control())
                .bg(palette.popover)
                .border_1()
                .border_color(palette.border_strong)
                .shadow_sm()
                .child(list.test_support());
            popover.content(move |_, _, _| menu)
        });

        let follow_file_text = if lang.is_zh() {
            format!("跟随全局默认（当前：{global_file_label}）")
        } else {
            format!("Follow Global Default (currently: {global_file_label})")
        };
        let current_file_label = match editor.rdp_clipboard_file_transfer {
            None => follow_file_text.clone(),
            Some(mode) => rdp_clipboard_file_mode_label(lang, mode).to_string(),
        };
        let file_open = !file_disabled
            && editor.open_dropdown == Some(EditorDropdown::RdpClipboardFileTransfer);
        let file_control: AnyElement = if file_disabled {
            dropdown_trigger(
                "host-editor-rdp-file-trigger",
                tr(
                    lang,
                    "Disabled (clipboard sync off)",
                    "已禁用（剪贴板未启用）",
                ),
                false,
                palette,
                |_, _, _| {},
            )
            .opacity(0.55)
            .cursor_not_allowed()
            .test_support()
            .into_any_element()
        } else {
            editor_dropdown(
                "host-editor-rdp-file-popover",
                dropdown_trigger(
                    "host-editor-rdp-file-trigger",
                    current_file_label,
                    file_open,
                    palette,
                    |_, _, _| {},
                )
                .test_support(),
                file_open,
                EditorDropdown::RdpClipboardFileTransfer,
                cx,
            )
            .when(file_open, |popover| {
                let mut list = v_flex().id("host-editor-rdp-file-menu").gap(px(2.0));
                let mut choices = vec![
                    (None, follow_file_text.clone(), "follow"),
                    (
                        Some(RdpClipboardFileMode::Disabled),
                        rdp_clipboard_file_mode_label(lang, RdpClipboardFileMode::Disabled)
                            .to_string(),
                        "disabled",
                    ),
                    (
                        Some(RdpClipboardFileMode::LocalToRemoteOnly),
                        rdp_clipboard_file_mode_label(
                            lang,
                            RdpClipboardFileMode::LocalToRemoteOnly,
                        )
                        .to_string(),
                        "local-to-remote",
                    ),
                ];
                if effective_mode == RdpClipboardMode::Bidirectional {
                    choices.push((
                        Some(RdpClipboardFileMode::Bidirectional),
                        rdp_clipboard_file_mode_label(lang, RdpClipboardFileMode::Bidirectional)
                            .to_string(),
                        "bidirectional",
                    ));
                }
                for (choice, label, key) in choices {
                    let active = editor.rdp_clipboard_file_transfer == choice;
                    list = list.child(
                        dropdown_option_row(
                            SharedString::from(format!("host-editor-rdp-file-opt-{key}")),
                            label,
                            None,
                            active,
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                if let Some(ActiveModal::HostEditor(editor)) =
                                    this.active_modal.as_mut()
                                {
                                    editor.rdp_clipboard_file_transfer = choice;
                                    editor.open_dropdown = None;
                                    editor.clear_test();
                                    editor.error = None;
                                    cx.notify();
                                }
                            }),
                        )
                        .test_support(),
                    );
                }
                let menu = v_flex()
                    .w(dropdown_width.max(px(260.0)))
                    .p(px(4.0))
                    .rounded(palette.radius_control())
                    .bg(palette.popover)
                    .border_1()
                    .border_color(palette.border_strong)
                    .shadow_sm()
                    .child(list.test_support());
                popover.content(move |_, _, _| menu)
            })
            .into_any_element()
        };

        let follow_cmd_text = if lang.is_zh() {
            format!("跟随全局默认（当前：{global_cmd_label}）")
        } else {
            format!("Follow Global Default (currently: {global_cmd_label})")
        };
        let current_cmd_label = match editor.rdp_map_cmd_clipboard_shortcuts {
            None => follow_cmd_text.clone(),
            Some(true) => tr(lang, "Enabled", "启用").to_string(),
            Some(false) => tr(lang, "Disabled", "禁用").to_string(),
        };
        let cmd_open = editor.open_dropdown == Some(EditorDropdown::RdpMapCmdShortcuts);
        let cmd_picker = editor_dropdown(
            "host-editor-rdp-cmd-popover",
            dropdown_trigger(
                "host-editor-rdp-cmd-trigger",
                current_cmd_label,
                cmd_open,
                palette,
                |_, _, _| {},
            )
            .test_support(),
            cmd_open,
            EditorDropdown::RdpMapCmdShortcuts,
            cx,
        )
        .when(cmd_open, |popover| {
            let mut list = v_flex().id("host-editor-rdp-cmd-menu").gap(px(2.0));
            for (choice, label, key) in [
                (None, follow_cmd_text.clone(), "follow"),
                (
                    Some(true),
                    tr(lang, "Enabled", "启用").to_string(),
                    "enabled",
                ),
                (
                    Some(false),
                    tr(lang, "Disabled", "禁用").to_string(),
                    "disabled",
                ),
            ] {
                let active = editor.rdp_map_cmd_clipboard_shortcuts == choice;
                list = list.child(
                    dropdown_option_row(
                        SharedString::from(format!("host-editor-rdp-cmd-opt-{key}")),
                        label,
                        None,
                        active,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(ActiveModal::HostEditor(editor)) =
                                this.active_modal.as_mut()
                            {
                                editor.rdp_map_cmd_clipboard_shortcuts = choice;
                                editor.open_dropdown = None;
                                editor.clear_test();
                                editor.error = None;
                                cx.notify();
                            }
                        }),
                    )
                    .test_support(),
                );
            }
            let menu = v_flex()
                .w(dropdown_width.max(px(260.0)))
                .p(px(4.0))
                .rounded(palette.radius_control())
                .bg(palette.popover)
                .border_1()
                .border_color(palette.border_strong)
                .shadow_sm()
                .child(list.test_support());
            popover.content(move |_, _, _| menu)
        });

        inset_group_card(palette)
            .p(px(SPACE_3))
            .gap(px(SPACE_2))
            .child(editor_section_title(
                tr(lang, "Clipboard & Shortcuts", "剪贴板与快捷键"),
                palette,
            ))
            .child(
                editor_row()
                    .child(
                        editor_field(
                            tr(lang, "Clipboard", "剪贴板同步"),
                            mode_picker,
                            palette,
                        )
                        .id("host-editor-rdp-clipboard-field")
                        .test_support(),
                    )
                    .child(
                        editor_field(
                            tr(lang, "File copy", "文件复制"),
                            file_control,
                            palette,
                        )
                        .id("host-editor-rdp-file-field")
                        .test_support(),
                    ),
            )
            .when(file_disabled, |card| {
                card.child(
                    div()
                        .id("host-editor-rdp-file-disabled-hint")
                        .pl(px(EDITOR_FIELD_LABEL_WIDTH + SPACE_1))
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(
                            lang,
                            "Clipboard file copy (Ctrl+C / Ctrl+V) requires clipboard sync to be enabled.",
                            "剪贴板文件复制粘贴（Ctrl+C / Ctrl+V）需要开启剪贴板同步。",
                        ))
                        .test_support(),
                )
            })
            .when(
                !file_disabled && effective_mode == RdpClipboardMode::LocalToRemoteOnly,
                |card| {
                    card.child(
                        div()
                            .id("host-editor-rdp-file-cap-hint")
                            .pl(px(EDITOR_FIELD_LABEL_WIDTH + SPACE_1))
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(
                                lang,
                                "Bidirectional file copy is unavailable while clipboard sync is Local → Remote Only.",
                                "剪贴板仅允许本地 → 远端时，文件复制最高仅支持本地 → 远端。",
                            ))
                            .test_support(),
                    )
                },
            )
            .child(inset_group_divider(palette))
            .child(
                editor_row().child(
                    editor_field(
                        tr(lang, "Cmd+C/X/V", "Cmd+C/X/V"),
                        cmd_picker,
                        palette,
                    )
                    .id("host-editor-rdp-cmd-field")
                    .test_support(),
                ),
            )
            .child(
                div()
                    .pl(px(EDITOR_FIELD_LABEL_WIDTH + SPACE_1))
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(tr(
                        lang,
                        "macOS only: map Cmd+C/X/V to remote Ctrl+C/X/V while the RDP canvas is focused.",
                        "仅 macOS：RDP 画布聚焦时将 Cmd+C/X/V 映射为远端 Ctrl+C/X/V。",
                    )),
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
                    .map(jump_host_option_label)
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
                                .text_size(palette.font_caption())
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
                            list = list.child(
                                dropdown_option_row(
                                    SharedString::from(format!("host-editor-jump-opt-{id}")),
                                    jump_host_option_label(host),
                                    None,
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
                        .child(list.smooth_y_scroll("host-editor-jump-menu"));
                    el.content(move |_, _, _| menu)
                }),
            );

        let keepalive_open = editor.open_dropdown == Some(EditorDropdown::Keepalive);
        let keepalive_label = match editor.keepalive {
            EditorKeepalive::Interval(0) => tr(lang, "Off", "关闭").to_owned(),
            EditorKeepalive::Interval(seconds) => format!("{seconds} {}", tr(lang, "sec", "秒")),
            EditorKeepalive::Custom => tr(lang, "Custom", "自行输入").to_owned(),
        };
        let keepalive_trigger = if editor.keepalive == EditorKeepalive::Custom {
            let accent = palette.accent;
            h_flex()
                .id("host-editor-keepalive-trigger")
                .w_full()
                .h(palette.style.control_h_sm())
                .pl(px(10.0))
                .pr(px(4.0))
                .gap(px(4.0))
                .items_center()
                .rounded(palette.radius_control())
                .bg(palette.card)
                .border_1()
                .border_color(if keepalive_open {
                    accent
                } else {
                    palette.border_subtle
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            // Keep clicks inside the input focused on editing
                            // instead of toggling the preset menu.
                            cx.stop_propagation();
                        })
                        .child(
                            Input::new(&editor.custom_keepalive)
                                .appearance(false)
                                .bordered(false)
                                .w_full()
                                .h_full()
                                .px_0()
                                .py_0()
                                .text_size(palette.font_item())
                                .text_color(palette.text_primary),
                        ),
                )
                .child(
                    h_flex()
                        .id("host-editor-keepalive-toggle")
                        .flex_shrink_0()
                        .size(px(20.0))
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .rounded(palette.radius_badge())
                        .hover(|el| el.bg(palette.hover))
                        .child(
                            Icon::new(if keepalive_open {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .xsmall()
                            .text_color(palette.text_muted),
                        )
                        .test_support(),
                )
                .test_support()
                .into_any_element()
        } else {
            dropdown_trigger(
                "host-editor-keepalive-trigger",
                keepalive_label,
                keepalive_open,
                palette,
                |_, _, _| {},
            )
            .h(palette.style.control_h_sm())
            .test_support()
            .into_any_element()
        };
        let keepalive_picker = div().w(px(96.0)).flex_shrink_0().child(
            editor_dropdown(
                "host-editor-keepalive-popover",
                keepalive_trigger,
                keepalive_open,
                EditorDropdown::Keepalive,
                cx,
            )
            .when(keepalive_open, |el| {
                let menu = v_flex()
                    .w(px(128.0))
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
        );

        inset_group_card(palette)
            .p(px(SPACE_3))
            .gap(px(SPACE_2))
            .child(editor_section_title(
                tr(lang, "Advanced", "高级选项"),
                palette,
            ))
            .child(
                editor_row()
                    .child(
                        editor_field(tr(lang, "Jump host", "跳板机"), jump_picker, palette)
                            .id("host-editor-jump-field")
                            .test_support(),
                    )
                    .child(
                        editor_field(
                            tr(lang, "TOTP secret", "TOTP 密钥"),
                            editor_input(&editor.totp, palette).mask_toggle(),
                            palette,
                        )
                        .id("host-editor-totp-field")
                        .test_support(),
                    ),
            )
            .child(
                editor_row()
                    .child(
                        editor_field(
                            tr(lang, "Outbound Proxy", "出站代理"),
                            editor_input(&editor.proxy, palette),
                            palette,
                        )
                        .id("host-editor-proxy-field")
                        .test_support(),
                    )
                    .child(
                        editor_field(
                            tr(lang, "Proxy Password", "代理密码"),
                            editor_input(&editor.proxy_password, palette).mask_toggle(),
                            palette,
                        )
                        .id("host-editor-proxy-password-field")
                        .test_support(),
                    ),
            )
            .child(
                editor_field(
                    tr(lang, "File transfer", "文件传输"),
                    segmented_shell(palette).children(
                        [
                            (None, "host-editor-transfer-auto", tr(lang, "Auto", "自动")),
                            (
                                Some(SshFileTransferProtocol::Sftp),
                                "host-editor-transfer-sftp",
                                "SFTP",
                            ),
                            (
                                Some(SshFileTransferProtocol::Scp),
                                "host-editor-transfer-scp",
                                "SCP",
                            ),
                        ]
                        .into_iter()
                        .map(|(option, id, label)| {
                            segmented_option(
                                id,
                                label,
                                editor.file_transfer_protocol == option,
                                palette,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(ActiveModal::HostEditor(editor)) =
                                    this.active_modal.as_mut()
                                {
                                    editor.file_transfer_protocol = option;
                                    editor.clear_test();
                                    cx.notify();
                                }
                            }))
                            .test_support()
                        }),
                    ),
                    palette,
                )
                .id("host-editor-file-transfer-field")
                .test_support(),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .flex_wrap()
                    .pt(px(SPACE_1))
                    .gap_x(px(SPACE_3))
                    .gap_y(px(SPACE_2))
                    .child(
                        h_flex()
                            .id("host-editor-keepalive-setting")
                            .flex_shrink_0()
                            .h(palette.style.control_h_sm())
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(palette.font_item())
                                    .font_weight(FontWeight::MEDIUM)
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
                            .h(palette.style.control_h_sm())
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(palette.font_item())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(tr(lang, "Auto reconnect", "自动重新连接")),
                            )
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
                            .h(palette.style.control_h_sm())
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(palette.font_item())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(tr(lang, "Forward X11", "转发 X11")),
                            )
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
                            .h(palette.style.control_h_sm())
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(palette.font_item())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(tr(lang, "Legacy algorithms", "旧版算法")),
                            )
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
        .h(palette.style.control_h_sm() + px(2.0))
        .px(px(10.0))
        .gap(px(8.0))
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
        .hover(|el| el.bg(palette.card_hover))
        .focus_visible(move |el| el.border_color(accent))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(palette.font_item())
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

fn editable_dropdown_trigger(
    id: impl Into<ElementId>,
    input: &Entity<InputState>,
    open: bool,
    palette: &UiSemanticPalette,
) -> Input {
    let trigger = editor_input(input, palette).id(id).suffix(
        Icon::new(if open {
            IconName::ChevronUp
        } else {
            IconName::ChevronDown
        })
        .xsmall()
        .text_color(palette.text_muted),
    );
    if open {
        trigger.border_color(palette.accent)
    } else {
        trigger
    }
}

fn tags_dropdown_trigger(
    id: impl Into<ElementId>,
    tags: &[String],
    placeholder: SharedString,
    open: bool,
    palette: &UiSemanticPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    const MAX_VISIBLE_TAGS: usize = 2;
    let accent = palette.accent;
    let accessible_label = if tags.is_empty() {
        placeholder.clone()
    } else {
        SharedString::from(tags.join(", "))
    };
    let tooltip_label = accessible_label.clone();
    let visible_count = tags.len().min(MAX_VISIBLE_TAGS);
    let overflow_count = tags.len().saturating_sub(visible_count);
    h_flex()
        .id(id)
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(accessible_label)
        .aria_expanded(open)
        .w_full()
        .min_w_0()
        .h(palette.style.control_h_sm() + px(2.0))
        .px(px(10.0))
        .gap(px(8.0))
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
        .hover(|el| el.bg(palette.card_hover))
        .focus_visible(move |el| el.border_color(accent))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(4.0))
                .overflow_hidden()
                .when(tags.is_empty(), |row| {
                    row.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.font_item())
                            .text_color(palette.text_muted)
                            .child(placeholder),
                    )
                })
                .children(
                    tags.iter()
                        .take(visible_count)
                        .enumerate()
                        .map(|(index, tag)| {
                            inline_tag_chip(
                                SharedString::from(format!("host-editor-tag-chip-{index}")),
                                format!("#{tag}"),
                                palette,
                            )
                        }),
                )
                .when(overflow_count > 0, |row| {
                    row.child(inline_tag_overflow_chip(overflow_count, palette))
                }),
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
        .tooltip(move |window, cx| Tooltip::new(tooltip_label.clone()).build(window, cx))
        .on_click(on_click)
}

fn inline_tag_chip(
    id: SharedString,
    label: String,
    palette: &UiSemanticPalette,
) -> impl IntoElement {
    div()
        .id(id)
        .min_w_0()
        .overflow_hidden()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(palette.radius_badge())
        .bg(palette.hover)
        .border_1()
        .border_color(palette.border_subtle)
        .text_size(palette.font_micro())
        .text_color(palette.text_primary)
        .child(div().min_w_0().truncate().child(label))
        .test_support()
}

fn inline_tag_overflow_chip(count: usize, palette: &UiSemanticPalette) -> impl IntoElement {
    let ink = palette.accent_ink(palette.input_bg.blend(palette.accent_soft));
    h_flex()
        .id("host-editor-tag-overflow")
        .flex_shrink_0()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(palette.radius_badge())
        .bg(palette.accent_soft)
        .border_1()
        .border_color(palette.accent_line)
        .text_size(palette.font_micro())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(ink)
        .child(format!("+{count}"))
        .test_support()
}

fn jump_host_option_label(host: &HostProfile) -> String {
    match &host.protocol {
        ProtocolConfig::Ssh(ssh) => {
            let name = host.name.trim();
            let hostname = ssh.hostname.trim();
            if hostname.is_empty() {
                name.to_owned()
            } else if name.is_empty() || name == hostname {
                hostname.to_owned()
            } else {
                format!("{name}({hostname})")
            }
        }
        _ => host.name.clone(),
    }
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
    let check_ink = palette.accent_ink(palette.popover.blend(palette.hover));
    h_flex()
        .id(id)
        .h(palette.style.control_h_sm())
        .w_full()
        .min_w_0()
        .px(px(8.0))
        .py_0()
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
                    h_flex()
                        .flex_shrink_0()
                        .size(px(12.0))
                        .items_center()
                        .justify_center()
                        .when(active, |slot| {
                            slot.child(
                                Icon::new(IconName::Check)
                                    .size(px(12.0))
                                    .text_color(check_ink),
                            )
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(palette.font_item())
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
                    .text_size(palette.font_caption())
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
    let label = label.into();
    let danger = palette.danger_fg;
    h_flex()
        .id(id)
        .h(palette.style.control_h_sm())
        .px(px(SPACE_2))
        .py_0()
        .gap(px(SPACE_1))
        .items_center()
        .cursor_pointer()
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label.clone())
        .rounded(palette.radius_badge())
        .bg(palette.hover)
        .border_1()
        .border_color(palette.border_subtle)
        .text_size(palette.font_caption())
        .text_color(palette.text_primary)
        .hover(move |el| el.border_color(danger.opacity(0.5)).text_color(danger))
        .child(label)
        .child(Icon::new(IconName::Close).size(px(11.0)))
        .on_click(on_remove)
        .test_support()
}

fn editor_section_title(title: &'static str, palette: &UiSemanticPalette) -> Div {
    div()
        .w_full()
        .pb(px(SPACE_1))
        .text_size(palette.font_caption())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.text_secondary)
        .child(title)
}

fn editor_row() -> Div {
    h_flex()
        .items_start()
        .flex_wrap()
        .gap_x(px(SPACE_6))
        .gap_y(px(SPACE_2))
}

fn editor_field(
    label: &'static str,
    control: impl IntoElement,
    palette: &UiSemanticPalette,
) -> Div {
    editor_field_with_max_width(label, EDITOR_FIELD_MAX_WIDTH, control, palette)
}

fn editor_field_wide(
    label: &'static str,
    control: impl IntoElement,
    palette: &UiSemanticPalette,
) -> Div {
    editor_field_with_max_width(label, EDITOR_FIELD_WIDE_MAX_WIDTH, control, palette)
}

fn editor_field_with_max_width(
    label: &'static str,
    max_width: f32,
    control: impl IntoElement,
    palette: &UiSemanticPalette,
) -> Div {
    h_flex()
        .flex_1()
        .max_w(px(max_width))
        .min_w(px(220.0))
        .items_center()
        .gap(px(SPACE_1))
        .child(
            h_flex()
                .w(px(EDITOR_FIELD_LABEL_WIDTH))
                .h(palette.style.control_h_sm())
                .flex_shrink_0()
                .justify_end()
                .items_center()
                .text_size(palette.font_item())
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_primary)
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(control))
}

fn editor_input(state: &Entity<InputState>, palette: &UiSemanticPalette) -> Input {
    crate::ui_kit::form_input(state, palette)
}

fn selector_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    palette: &UiSemanticPalette,
) -> Button {
    let active_ink = palette.accent_ink(palette.card.blend(palette.accent_soft));
    Button::new(id)
        .small()
        .outline()
        .px(px(SPACE_2))
        .rounded(palette.radius_control())
        .when(active, |button| {
            button
                .bg(palette.accent_soft)
                .border_color(palette.accent_line)
                .text_color(active_ink)
        })
        .label(label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use EditorProtocolKind::{Mosh, Rdp, Serial, Ssh, Telnet, Vnc};
    use pipit_core::HostOs;

    // Reveal the actual hit target rather than relying on pre-polish pixel offsets.
    fn reveal_editor_control(id: &'static str, window: &mut Window, cx: &mut App) {
        use gpui_kit::test::TestWindowExt;
        for _ in 0..8 {
            window.render_frame(cx);
            let target = window.find(id).bounds();
            let viewport = window.find("host-editor-workspace").bounds();
            let center = target.center().y;
            if center >= viewport.top() + px(12.0) && center <= viewport.bottom() - px(12.0) {
                assert!(window.find(id).visible());
                return;
            }
            window.scroll(
                "host-editor-workspace",
                ScrollDelta::Pixels(point(px(0.0), viewport.center().y - center)),
                cx,
            );
        }
        panic!("could not reveal {id} in the host editor");
    }

    #[gpui_kit::test]
    fn editor_sections_prioritize_connection_and_group_related_fields(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt;
        use parking_lot::RwLock;
        use pipit_core::{SessionRegistry, SettingsStore};
        use pipit_vault::VaultService;
        use std::sync::Arc;

        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| settings.reduce_motion = true)
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(1000.0), px(800.0)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        AppShell::new(
                            Arc::new(SessionRegistry::new()),
                            vault,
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
            shell.update(cx, |shell, cx| shell.open_host_editor(None, window, cx));
            for protocol in EditorProtocolKind::ALL {
                shell.update(cx, |shell, cx| {
                    shell.switch_editor_protocol(protocol, window, cx);
                });
                window.render_frame(cx);
                let target = match protocol {
                    EditorProtocolKind::Adb => "host-editor-adb-serial-field",
                    Serial => "host-editor-serial-device-field",
                    _ => "host-editor-address-field",
                };
                let connection = window.within(target).find("input-state").bounds();
                let group = window.find("host-editor-group-field").bounds();
                let tags = window.find("host-editor-tags-field").bounds();
                let icon = window.find("host-editor-icon-field").bounds();
                let color = window.find("host-editor-color-field").bounds();
                let name = window.find("host-editor-name-field").bounds();
                let notes = window.find("host-editor-notes-field").bounds();
                assert!(connection.bottom() <= name.top());
                assert_eq!(name.top(), group.top());
                assert!(name.right() <= group.left());
                assert_eq!(tags.top(), notes.top());
                assert!(tags.right() <= notes.left());
                assert_eq!(icon.top(), color.top());
                assert!(icon.right() <= color.left());
                assert!(group.bottom() <= tags.top());
                assert!(tags.bottom() <= icon.top());
                if matches!(protocol, Ssh | Mosh | Rdp | Vnc) {
                    let auth = window.find("host-editor-auth-section").bounds();
                    assert!(icon.bottom() <= auth.top());
                } else {
                    assert!(window.try_find("host-editor-auth-section").is_none());
                }
                if protocol.uses_ssh() {
                    let username = window.find("host-editor-username-field").bounds();
                    let password = window.find("host-editor-password-field").bounds();
                    assert_eq!(username.top(), password.top());
                    assert!(username.right() <= password.left());
                    let advanced = window.find("host-editor-advanced-section").bounds();
                    let totp = window.find("host-editor-totp-field").bounds();
                    assert!(totp.top() >= advanced.top() && totp.bottom() <= advanced.bottom());
                    assert_eq!(
                        totp.top(),
                        window.find("host-editor-jump-field").bounds().top()
                    );
                    let settings = [
                        "host-editor-keepalive-setting",
                        "host-editor-reconnect-setting",
                        "host-editor-x11-setting",
                        "host-editor-legacy-setting",
                    ]
                    .map(|id| window.find(id).bounds());
                    for pair in settings.windows(2) {
                        assert_eq!(pair[0].top(), pair[1].top(), "{settings:?} in {advanced:?}");
                        assert!(pair[0].right() <= pair[1].left());
                    }
                    assert!(settings[3].right() <= advanced.right());
                    let left_gap = settings[0].left() - advanced.left();
                    let right_gap = advanced.right() - settings[3].right();
                    assert!(
                        (left_gap - right_gap).abs() <= px(2.0),
                        "expected advanced toggles to be centered: left_gap={left_gap:?}, right_gap={right_gap:?}, settings={settings:?}, advanced={advanced:?}"
                    );
                } else {
                    assert!(window.try_find("host-editor-advanced-section").is_none());
                    assert!(window.try_find("host-editor-totp-field").is_none());
                }
                assert!(window.find("host-editor-connect").visible());
            }
        })
        .unwrap();
        cx.simulate_window_resize(handle.into(), size(px(480.0), px(520.0)));
        cx.update_window(handle, |_, window, cx| {
            for protocol in EditorProtocolKind::ALL {
                shell.update(cx, |shell, cx| {
                    shell.switch_editor_protocol(protocol, window, cx);
                    if let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_mut() {
                        editor.adb_wireless = true;
                    }
                });
                window.render_frame(cx);
                let viewport = window.find("host-editor-workspace").bounds();
                for field in [
                    "host-editor-name-field",
                    "host-editor-group-field",
                    "host-editor-tags-field",
                    "host-editor-icon-field",
                    "host-editor-color-field",
                    "host-editor-notes-field",
                    "host-editor-password-field",
                ] {
                    if let Some(field) = window.try_find(field) {
                        let bounds = field.bounds();
                        assert!(bounds.left() >= viewport.left());
                        assert!(bounds.right() <= viewport.right());
                    }
                }
                let (first, second) = match protocol {
                    EditorProtocolKind::Adb => {
                        ("host-editor-adb-host-field", "host-editor-adb-port-field")
                    }
                    Serial => (
                        "host-editor-serial-device-field",
                        "host-editor-serial-baud-field",
                    ),
                    _ => ("host-editor-address-field", "host-editor-port-field"),
                };
                let first = window.within(first).find("input-state").bounds();
                let second = window.within(second).find("input-state").bounds();
                assert!(first.bottom() <= second.top());
                assert!(second.right() <= viewport.right());
                assert!(window.find("host-editor-connect").visible());
            }
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn adb_editor_preserves_targets_clears_pairing_and_saves_offline(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt;
        use parking_lot::RwLock;
        use pipit_core::{SessionRegistry, SettingsStore};
        use pipit_vault::VaultService;
        use std::sync::Arc;
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.reduce_motion = true;
                settings.vault_security.workspace_lock_enabled = false;
            })
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(1000.0), px(800.0)),
                    ))),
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
            shell.update(cx, |shell, cx| {
                shell.open_host_editor(None, window, cx);
            });
            window.render_frame(cx);
            window.click("host-editor-protocol-ADB", cx);
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_mut() else {
                    panic!("host editor");
                };
                assert_eq!(editor.protocol, EditorProtocolKind::Adb);
                editor
                    .adb_serial
                    .update(cx, |input, cx| input.set_value("first-device", window, cx));
                editor
                    .adb_host
                    .update(cx, |input, cx| input.set_value("2001:db8::7", window, cx));
                editor
                    .adb_port
                    .update(cx, |input, cx| input.set_value("37123", window, cx));
                editor.adb_pair_open = true;
                editor
                    .adb_pair_code
                    .update(cx, |input, cx| input.set_value("123456", window, cx));
            });
            window.render_frame(cx);
            window.click("host-editor-adb-wireless", cx);
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_mut() else {
                    panic!("host editor");
                };
                assert!(editor.adb_wireless);
                assert!(editor.adb_pair_code.read(cx).value().is_empty());
                assert_eq!(editor.adb_serial.read(cx).value().as_str(), "first-device");
                assert_eq!(
                    editor
                        .profile(&shell.settings, cx)
                        .unwrap()
                        .connection_address(),
                    "[2001:db8::7]:37123"
                );
                let input = editor.adb_host.clone();
                input.update(cx, |state, cx| {
                    state.replace_and_mark_text_in_range(None, "phone", None, window, cx)
                });
                assert!(input.read(cx).is_composing());
                input.update(cx, |state, cx| state.set_value("2001:db8::7", window, cx));
                editor
                    .adb_pair_code
                    .update(cx, |input, cx| input.set_value("123456", window, cx));
                editor.adb_pair_open = true;
                shell.switch_editor_protocol(EditorProtocolKind::Ssh, window, cx);
                shell.switch_editor_protocol(EditorProtocolKind::Adb, window, cx);
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("host editor");
                };
                assert!(editor.adb_pair_code.read(cx).value().is_empty());
                assert_eq!(editor.adb_port.read(cx).value().as_str(), "37123");
                shell.submit_host_editor(false, window, cx);
                assert!(shell.registry.is_empty());
            });
            let profile = vault.list_hosts().unwrap().pop().unwrap();
            assert_eq!(profile.connection_address(), "[2001:db8::7]:37123");
            assert_eq!(profile.protocol.protocol_label(), "ADB");
            shell.update(cx, |shell, cx| {
                shell.open_host_editor(Some(&profile), window, cx)
            });
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_mut() else {
                    panic!("host editor");
                };
                assert!(editor.adb_wireless);
                let cancel = CancellationToken::new();
                editor.adb_operation = Some((Uuid::new_v4(), cancel.clone()));
                editor.clear_test();
                assert!(cancel.is_cancelled());
                shell.dismiss_modal(window, cx);
            });
            window.remove_window();
        })
        .unwrap();
    }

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
                    "默认为主机名或 IP"
                );
                assert_eq!(editor.auth, EditorAuthKind::Password);
                assert_eq!(editor.username.read(cx).value().as_str(), "root");
                assert_eq!(editor.color, HostColor::None);
                assert_eq!(editor.icon, None);
            });
            reveal_editor_control("host-editor-icon-trigger", window, cx);
            window.click("host-editor-icon-trigger", cx);
            window.render_frame(cx);
            assert!(window.find("host-editor-icon-menu").visible());
            window.click(("host-editor-icon-option", 2usize), cx);
            window.render_frame(cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.icon, Some(HostOs::Windows));
                assert_eq!(editor.open_dropdown, None);
            });
            window.click("host-editor-icon-trigger", cx);
            window.render_frame(cx);
            window.click(("host-editor-icon-option", 0usize), cx);
            window.render_frame(cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.icon, None);
            });
            reveal_editor_control("host-editor-group-trigger", window, cx);
            let username_top = window.find("host-editor-username-field").bounds().top();
            let method_top = window.find("host-editor-method-field").bounds().top();
            let username_width = window
                .find("host-editor-username-field")
                .bounds()
                .size
                .width;
            let method_width = window.find("host-editor-method-field").bounds().size.width;
            let username_height = window
                .find("host-editor-username-field")
                .bounds()
                .size
                .height;
            let method_height = window.find("host-editor-method-field").bounds().size.height;
            assert!(username_top < method_top);
            assert!(method_width > username_width);
            assert!(method_height <= username_height);
            assert_eq!(
                window.find(("host-editor-auth-kind", 0usize)).label(),
                Some("密码")
            );
            assert!(window.try_find("host-editor-system-trigger").is_none());
            let tags_top = window.find("host-editor-tags-field").bounds().top();
            let auth_top = window.find("host-editor-auth-section").bounds().top();
            window.render_frame(cx);
            window.click("host-editor-group-trigger", cx);
            assert!(window.find("host-editor-group-menu").visible());
            let group_trigger = window.find("host-editor-group-trigger").bounds();
            let group_menu = window.find("host-editor-group-popover-menu").bounds();
            assert_eq!(group_menu.size.width, group_trigger.size.width);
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
            window
                .within("host-editor-tags-menu")
                .click("input-state", cx);
            window.input("third-tag", cx);
            window.click("host-editor-create-tag", cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.selected_tags, ["prod", "new-tag", "third-tag"]);
            });
            window.press("escape", cx);
            assert!(window.try_find("host-editor-tags-menu").is_none());
            let trigger_bounds = window.find("host-editor-tags-trigger").bounds();
            for index in 0..2 {
                let chip = window
                    .find(SharedString::from(format!("host-editor-tag-chip-{index}")))
                    .bounds();
                assert!(chip.left() >= trigger_bounds.left());
                assert!(chip.right() <= trigger_bounds.right());
                assert!(chip.top() >= trigger_bounds.top());
                assert!(chip.bottom() <= trigger_bounds.bottom());
            }
            assert!(
                window
                    .try_find(SharedString::from("host-editor-tag-chip-2"))
                    .is_none()
            );
            assert!(window.find("host-editor-tag-overflow").visible());
            let overflow = window.find("host-editor-tag-overflow").bounds();
            assert!(overflow.left() >= trigger_bounds.left());
            assert!(overflow.right() <= trigger_bounds.right());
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
            reveal_editor_control("host-editor-color-dot", window, cx);
            assert!(window.find("host-editor-color-none").visible());
            assert!(window.find("host-editor-color-theme").visible());
            assert!(window.try_find("host-editor-color-random").is_none());
            assert!(window.try_find("host-editor-color-custom-input").is_none());
            assert!(window.try_find("host-editor-color-apply").is_none());
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.color, HostColor::None);
            });
            window.click("host-editor-color-dot", cx);
            window.render_frame(cx);
            assert_eq!(window.find("host-editor-color-dot").expanded(), Some(true));
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert!(editor.color_picker.read(cx).is_open());
            });
            window.press("escape", cx);
            window.render_frame(cx);
            assert_eq!(window.find("host-editor-color-dot").expanded(), Some(false));
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert!(!editor.color_picker.read(cx).is_open());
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
                window
                    .find(SharedString::from(format!(
                        "host-editor-jump-opt-{}",
                        jump_host.meta.id
                    )))
                    .label(),
                Some("Jump server(192.0.2.1)")
            );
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
                assert_eq!(editor.color, HostColor::Custom(RgbColor::new(56, 126, 215)));
            });
            reveal_editor_control("host-editor-color-theme", window, cx);
            window.click("host-editor-color-theme", cx);
            window.render_frame(cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.color, HostColor::Theme);
            });
            reveal_editor_control("host-editor-color-none", window, cx);
            window.click("host-editor-color-none", cx);
            window.render_frame(cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.color, HostColor::None);
            });
            window.scroll(
                "host-editor-workspace",
                ScrollDelta::Pixels(point(px(0.0), px(1200.0))),
                cx,
            );
            reveal_editor_control("host-editor-group-trigger", window, cx);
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
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_mut() else {
                    panic!("expected host editor");
                };
                editor.auth = EditorAuthKind::Agent;
                editor.icon = Some(HostOs::FnOs);
                editor
                    .host
                    .update(cx, |input, cx| input.set_value("192.0.2.2", window, cx));
                shell.submit_host_editor(false, window, cx);
            });
            let saved = vault
                .list_hosts()
                .unwrap()
                .into_iter()
                .find(|host| host.name == "192.0.2.2")
                .unwrap();
            assert_eq!(saved.appearance.icon, Some(HostOs::FnOs));
            assert_eq!(saved.appearance.color, HostColor::None);
            shell.update(cx, |shell, cx| {
                shell
                    .settings
                    .detected_host_os
                    .insert(saved.meta.id, HostOs::Debian);
                assert_eq!(shell.host_os(&saved), Some(HostOs::FnOs));
                shell.open_host_editor(Some(&saved), window, cx);
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_mut() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.icon, Some(HostOs::FnOs));
                editor.icon = None;
                shell.submit_host_editor(false, window, cx);
                let automatic = vault.get_host(saved.meta.id).unwrap();
                assert_eq!(automatic.appearance.icon, None);
                assert_eq!(shell.host_os(&automatic), Some(HostOs::Debian));
                let mut rdp = automatic.clone();
                rdp.protocol = ProtocolConfig::Rdp(RdpConfig {
                    hostname: "192.0.2.3".into(),
                    port: 3389,
                    domain: None,
                    username: "Administrator".into(),
                    password: None,
                    enable_nla: true,
                    scaling_mode: DesktopScalingMode::FitToPane,
                    via_ssh_jump: None,
                    clipboard_mode: None,
                    clipboard_file_transfer: None,
                    map_cmd_clipboard_shortcuts: None,
                });
                assert_eq!(shell.host_os(&rdp), Some(HostOs::Windows));
                rdp.appearance.icon = Some(HostOs::Linux);
                assert_eq!(shell.host_os(&rdp), Some(HostOs::Linux));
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
            assert!(window.find("home-import-hosts").visible());
            assert!(window.find("home-empty-import").visible());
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
            let name_bounds = window
                .within("host-editor-name-field")
                .find("input-state")
                .bounds();
            let username_bounds = window
                .within("host-editor-username-field")
                .find("input-state")
                .bounds();
            assert!(protocol_bounds.top() < address_bounds.top());
            assert_eq!(address_bounds.top(), port_bounds.top());
            assert!(address_bounds.left() < port_bounds.left());
            assert_eq!(address_bounds.size.width, name_bounds.size.width);
            assert_eq!(address_bounds.right(), name_bounds.right());
            assert_eq!(username_bounds.size.width, name_bounds.size.width);
            assert_eq!(
                window
                    .find("host-editor-group-trigger")
                    .bounds()
                    .size
                    .height,
                address_bounds.size.height
            );
            let dialog_size = window.find("host-editor-dialog").bounds().size;
            window.click("host-editor-protocol-Serial", cx);
            window.render_frame(cx);
            assert_eq!(window.find("host-editor-dialog").bounds().size, dialog_size);
            assert!(window.find("host-editor-serial-device-trigger").visible());
            window.click("host-editor-serial-device-trigger", cx);
            assert!(window.find("host-editor-serial-device-menu").visible());
            assert_eq!(
                window
                    .find("host-editor-serial-device-popover-menu")
                    .bounds()
                    .size
                    .width,
                window
                    .find("host-editor-serial-device-trigger")
                    .bounds()
                    .size
                    .width
            );
            window
                .within("host-editor-serial-device-field")
                .click("input-state", cx);
            window.input("/dev/tty.custom", cx);
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert!(
                    editor
                        .serial_device
                        .read(cx)
                        .value()
                        .contains("/dev/tty.custom")
                );
            });
            window.click("host-editor-serial-baud-trigger", cx);
            assert!(
                window
                    .find("host-editor-serial-baud-popover-menu")
                    .visible()
            );
            assert_eq!(
                window
                    .find("host-editor-serial-baud-popover-menu")
                    .bounds()
                    .size
                    .width,
                window
                    .find("host-editor-serial-baud-trigger")
                    .bounds()
                    .size
                    .width
            );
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
            window.render_frame(cx);
            assert_eq!(window.find("host-editor-dialog").bounds().size, dialog_size);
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
            window.render_frame(cx);
            assert_eq!(window.find("host-editor-dialog").bounds().size, dialog_size);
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
            let keepalive_top = window.find("host-editor-keepalive-setting").bounds().top();
            let keepalive_height = window
                .find("host-editor-keepalive-setting")
                .bounds()
                .size
                .height;
            window.click("host-editor-keepalive-custom", cx);
            assert!(window.try_find("host-editor-custom-keepalive").is_none());
            assert_eq!(
                window.find("host-editor-keepalive-setting").bounds().top(),
                keepalive_top
            );
            assert_eq!(
                window
                    .find("host-editor-keepalive-setting")
                    .bounds()
                    .size
                    .height,
                keepalive_height
            );
            window
                .within("host-editor-keepalive-setting")
                .click("input-state", cx);
            assert!(window.try_find("host-editor-keepalive-0").is_none());
            window.input("45", cx);
            shell.update(cx, |shell, cx| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.keepalive, EditorKeepalive::Custom);
                assert!(editor.custom_keepalive.read(cx).value().contains("45"));
            });
            window.click("host-editor-keepalive-toggle", cx);
            assert!(window.find("host-editor-keepalive-30").visible());
            window.click("host-editor-keepalive-30", cx);
            shell.update(cx, |shell, _| {
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(editor.keepalive, EditorKeepalive::Interval(30));
            });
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
            reveal_editor_control("host-editor-key-file-browse", window, cx);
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
            password.appearance.color = HostColor::Custom(RgbColor::new(214, 63, 75));
            password.appearance.icon = Some(HostOs::Windows);
            let password = vault.save_host(password).unwrap();
            shell.update(cx, |shell, cx| {
                assert_eq!(shell.host_icon_meta(&password).1, Some("Windows"));
                shell
                    .settings
                    .detected_host_os
                    .insert(password.meta.id, HostOs::Debian);
                assert_eq!(shell.host_icon_meta(&password).1, Some("Windows"));
                let mut automatic = password.clone();
                automatic.appearance.icon = None;
                assert_eq!(shell.host_icon_meta(&automatic).1, Some("Debian"));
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
                assert_eq!(editor.icon, Some(HostOs::Windows));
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
                && host.appearance.color == HostColor::Custom(RgbColor::new(214, 63, 75))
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

    #[::core::prelude::v1::test]
    fn jump_host_option_label_formats_name_and_ip() {
        let make_host = |name: &str, hostname: &str| HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: name.into(),
            group_id: None,
            tags: Vec::new(),
            protocol: ProtocolConfig::Ssh(SshHostConfig::new(hostname, 22, "root")),
            notes: None,
            appearance: HostAppearance::default(),
        };

        assert_eq!(
            jump_host_option_label(&make_host("测试服务器", "1.2.3.4")),
            "测试服务器(1.2.3.4)"
        );
        assert_eq!(
            jump_host_option_label(&make_host("10.0.230.3", "10.0.230.3")),
            "10.0.230.3"
        );
        assert_eq!(
            jump_host_option_label(&make_host("  10.0.230.4  ", "10.0.230.4")),
            "10.0.230.4"
        );
        assert_eq!(
            jump_host_option_label(&make_host("", "10.0.230.5")),
            "10.0.230.5"
        );
    }

    #[gpui_kit::test]
    fn rdp_host_editor_persists_follow_global_default_and_explicit_overrides(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt;
        use parking_lot::RwLock;
        use pipit_core::{AppLanguage, SessionRegistry, SettingsStore};
        use pipit_vault::VaultService;
        use std::sync::Arc;

        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings
            .update(|s| {
                s.language = AppLanguage::En;
                s.reduce_motion = true;
                s.rdp_defaults.default_clipboard_mode = RdpClipboardMode::Bidirectional;
                s.rdp_defaults.default_clipboard_file_transfer =
                    RdpClipboardFileMode::Bidirectional;
                s.rdp_defaults.default_map_cmd_clipboard_shortcuts = false;
            })
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (window_handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(960.0), px(720.0)), cx);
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
                            settings.clone(),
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
            // 1. Create a new RDP host leaving all 3 controls on "Follow Global Default" -> None
            shell.update(cx, |shell, cx| {
                shell.open_host_editor(None, window, cx);
                shell.switch_editor_protocol(EditorProtocolKind::Rdp, window, cx);
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                editor
                    .name
                    .update(cx, |inp, cx| inp.set_value("rdp-inherit", window, cx));
                editor
                    .host
                    .update(cx, |inp, cx| inp.set_value("192.0.2.10", window, cx));
            });
            window.render_frame(cx);
            assert!(window.find("host-editor-rdp-clipboard-section").visible());
            assert!(
                window
                    .try_find("host-editor-rdp-file-disabled-hint")
                    .is_none()
            );
            shell.update(cx, |shell, cx| shell.submit_host_editor(false, window, cx));
            let inherited = vault
                .list_hosts()
                .unwrap()
                .into_iter()
                .find(|h| h.name == "rdp-inherit")
                .unwrap();
            let ProtocolConfig::Rdp(rdp) = &inherited.protocol else {
                panic!("expected RDP host");
            };
            assert_eq!(rdp.clipboard_mode, None);
            assert_eq!(rdp.clipboard_file_transfer, None);
            assert_eq!(rdp.map_cmd_clipboard_shortcuts, None);

            // 2. Reopen and apply explicit overrides via dropdowns
            shell.update(cx, |shell, cx| {
                shell.open_host_editor(Some(&inherited), window, cx)
            });
            window.render_frame(cx);
            window.click("host-editor-rdp-clipboard-trigger", cx);
            window.render_frame(cx);
            window.click("host-editor-rdp-clipboard-opt-local-to-remote", cx);
            window.render_frame(cx);
            assert!(window.find("host-editor-rdp-file-cap-hint").visible());

            window.click("host-editor-rdp-file-trigger", cx);
            window.render_frame(cx);
            assert!(
                window
                    .try_find("host-editor-rdp-file-opt-bidirectional")
                    .is_none()
            );
            window.click("host-editor-rdp-file-opt-local-to-remote", cx);
            window.render_frame(cx);

            window.scroll(
                "host-editor-workspace",
                ScrollDelta::Pixels(point(px(0.0), px(-240.0))),
                cx,
            );
            window.render_frame(cx);
            window.click("host-editor-rdp-cmd-trigger", cx);
            window.render_frame(cx);
            window.click("host-editor-rdp-cmd-opt-enabled", cx);
            window.render_frame(cx);

            shell.update(cx, |shell, cx| shell.submit_host_editor(false, window, cx));
            let overridden = vault.get_host(inherited.meta.id).unwrap();
            let ProtocolConfig::Rdp(rdp) = &overridden.protocol else {
                panic!("expected RDP host");
            };
            assert_eq!(
                rdp.clipboard_mode,
                Some(RdpClipboardMode::LocalToRemoteOnly)
            );
            assert_eq!(
                rdp.clipboard_file_transfer,
                Some(RdpClipboardFileMode::LocalToRemoteOnly)
            );
            assert_eq!(rdp.map_cmd_clipboard_shortcuts, Some(true));

            // 3. Disabling clipboard sync disables file copy control and avoids conflicting state
            shell.update(cx, |shell, cx| {
                shell.open_host_editor(Some(&overridden), window, cx)
            });
            window.render_frame(cx);
            window.click("host-editor-rdp-clipboard-trigger", cx);
            window.render_frame(cx);
            window.click("host-editor-rdp-clipboard-opt-disabled", cx);
            window.render_frame(cx);
            assert!(window.find("host-editor-rdp-file-disabled-hint").visible());
            window.click("host-editor-rdp-file-trigger", cx);
            window.render_frame(cx);
            assert!(window.try_find("host-editor-rdp-file-menu").is_none());

            shell.update(cx, |shell, cx| shell.submit_host_editor(false, window, cx));
            let disabled = vault.get_host(inherited.meta.id).unwrap();
            let ProtocolConfig::Rdp(rdp) = &disabled.protocol else {
                panic!("expected RDP host");
            };
            assert_eq!(rdp.clipboard_mode, Some(RdpClipboardMode::Disabled));
            assert_eq!(
                rdp.clipboard_file_transfer,
                Some(RdpClipboardFileMode::Disabled)
            );
            assert_eq!(rdp.map_cmd_clipboard_shortcuts, Some(true));

            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn ssh_host_editor_loads_and_saves_file_transfer_protocol(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt;
        use parking_lot::RwLock;
        use pipit_core::{AppLanguage, SessionRegistry, SettingsStore};
        use pipit_vault::VaultService;
        use std::sync::Arc;

        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings
            .update(|s| {
                s.language = AppLanguage::En;
                s.reduce_motion = true;
            })
            .unwrap();
        let mut initial_ssh = SshHostConfig::new("192.0.2.55", 22, "ops");
        initial_ssh.file_transfer_protocol = Some(SshFileTransferProtocol::Scp);
        let host = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "scp-router".into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Ssh(initial_ssh),
                notes: None,
                appearance: HostAppearance::default(),
            })
            .unwrap();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (window_handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(960.0), px(760.0)), cx);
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
                            settings.clone(),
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
            shell.update(cx, |shell, cx| {
                shell.open_host_editor(Some(&host), window, cx);
                let Some(ActiveModal::HostEditor(editor)) = shell.active_modal.as_ref() else {
                    panic!("expected host editor");
                };
                assert_eq!(
                    editor.file_transfer_protocol,
                    Some(SshFileTransferProtocol::Scp)
                );
            });
            window.render_frame(cx);
            window.scroll(
                "host-editor-workspace",
                ScrollDelta::Pixels(point(px(0.0), px(-600.0))),
                cx,
            );
            window.render_frame(cx);
            assert!(window.find("host-editor-file-transfer-field").visible());
            window.click("host-editor-transfer-sftp", cx);
            window.render_frame(cx);
            shell.update(cx, |shell, cx| shell.submit_host_editor(false, window, cx));
            let updated = vault.get_host(host.meta.id).unwrap();
            assert_eq!(
                updated.try_ssh_config().unwrap().file_transfer_protocol,
                Some(SshFileTransferProtocol::Sftp)
            );

            shell.update(cx, |shell, cx| {
                shell.open_host_editor(Some(&updated), window, cx);
            });
            window.render_frame(cx);
            window.scroll(
                "host-editor-workspace",
                ScrollDelta::Pixels(point(px(0.0), px(-600.0))),
                cx,
            );
            window.render_frame(cx);
            window.click("host-editor-transfer-auto", cx);
            window.render_frame(cx);
            shell.update(cx, |shell, cx| shell.submit_host_editor(false, window, cx));
            let reset = vault.get_host(host.meta.id).unwrap();
            assert_eq!(reset.try_ssh_config().unwrap().file_transfer_protocol, None);

            window.remove_window();
        })
        .unwrap();
    }
}
