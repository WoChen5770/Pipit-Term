use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::InputState;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_android::{Adb, AdbDevice, AdbFile, AdbMirror};
use pipit_core::{AdbConfig, AdbTarget, CoreResult, SessionDestination};
use pipit_ui_controls::Button;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3, SPACE_4};
use crate::i18n::tr;
use crate::ui_kit::{
    StatusChip, inset_group_card, inset_group_divider, modal_header_title, modal_shell,
    small_input, status_chip, truncate_text,
};
use crate::ui_theme::UiSemanticPalette;
use pipit_core::ResolvedLanguage;

use super::{ActiveModal, AppShell};

pub(super) struct AndroidWorkspace {
    adb: Adb,
    epoch: Uuid,
    address: Entity<InputState>,
    devices: Vec<AdbDevice>,
    browsing: Option<(AdbDevice, String, Vec<AdbFile>)>,
    busy: bool,
    message: Option<(String, bool)>,
    cancel: CancellationToken,
    pair_open: bool,
    pair_address: Entity<InputState>,
    pair_code: Entity<InputState>,
}

impl Drop for AndroidWorkspace {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

enum AndroidResult {
    Devices(Vec<AdbDevice>),
    Files(AdbDevice, String, Vec<AdbFile>),
    Copied,
    Paired(Vec<AdbDevice>, Option<String>),
}

impl AppShell {
    pub(super) fn open_android(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        self.active_context_menu = None;
        self.active_modal = Some(ActiveModal::Android);
        let lang = self.lang();
        let cancel = CancellationToken::new();
        self.android = Some(AndroidWorkspace {
            adb: Adb::new(&self.settings.adb).with_cancellation(cancel.clone()),
            cancel,
            pair_open: false,
            pair_address: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr(
                    lang,
                    "Pairing host:port",
                    "配对主机和端口",
                ))
            }),
            pair_code: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr(lang, "Six-digit code", "六位配对码"))
                    .masked(true)
            }),
            epoch: Uuid::new_v4(),
            address: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr(
                    lang,
                    "Wireless ADB host:port",
                    "无线 ADB 主机和端口",
                ))
            }),
            devices: Vec::new(),
            browsing: None,
            busy: false,
            message: None,
        });
        window.focus(&self.focus_handle, cx);
        self.refresh_android_devices(None, cx);
    }

    fn refresh_android_devices(&mut self, connect: Option<String>, cx: &mut Context<Self>) {
        let Some(state) = self.android.as_ref() else {
            return;
        };
        let adb = Adb::new(&self.settings.adb).with_cancellation(state.cancel.clone());
        self.android_task(
            async move {
                if let Some(address) = connect {
                    adb.connect(&address).await?;
                }
                adb.devices().await.map(AndroidResult::Devices)
            },
            cx,
        );
    }

    fn android_files(&mut self, device: AdbDevice, path: String, cx: &mut Context<Self>) {
        let Some(state) = self.android.as_ref() else {
            return;
        };
        let adb = state.adb.clone();
        self.android_task(
            async move {
                let files = adb.list_files(&device.serial, &path).await?;
                Ok(AndroidResult::Files(device, path, files))
            },
            cx,
        );
    }

    fn android_task(
        &mut self,
        operation: impl Future<Output = CoreResult<AndroidResult>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.android.as_mut() else {
            return;
        };
        if state.busy {
            return;
        }
        state.busy = true;
        state.message = None;
        let epoch = state.epoch;
        let task = self.tokio_handle.spawn(operation);
        cx.spawn(async move |view, cx| {
            let result = task
                .await
                .map_err(|error| error.to_string())
                .and_then(|inner| inner.map_err(|error| error.to_string()));
            let _ = view.update(cx, |view, cx| {
                let lang = view.lang();
                let Some(state) = view.android.as_mut().filter(|state| state.epoch == epoch) else {
                    return;
                };
                state.busy = false;
                match result {
                    Ok(AndroidResult::Devices(devices)) => state.devices = devices,
                    Ok(AndroidResult::Paired(devices, connection_error)) => {
                        state.devices = devices;
                        state.message = Some(match connection_error {
                            Some(error) => (
                                format!(
                                    "{}: {}",
                                    tr(lang, "Paired; connection failed", "配对完成，连接失败"),
                                    super::adb_sessions::adb_error_message(lang, &error)
                                ),
                                true,
                            ),
                            None => (
                                tr(
                                    lang,
                                    "Paired. Connect using the debugging port",
                                    "配对完成，请使用连接端口连接",
                                )
                                .into(),
                                false,
                            ),
                        });
                    }
                    Ok(AndroidResult::Files(device, path, files)) => {
                        state.browsing = Some((device, path, files))
                    }
                    Ok(AndroidResult::Copied) => {
                        state.message =
                            Some((tr(lang, "File transferred", "文件传输完成").into(), false))
                    }
                    Err(error) => {
                        state.message =
                            Some((super::adb_sessions::adb_error_message(lang, &error), true))
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn android_copy(
        &mut self,
        device: AdbDevice,
        directory: String,
        download: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.android.as_ref() else {
            return;
        };
        if state.busy {
            return;
        }
        let epoch = state.epoch;
        let receive = download.is_some();
        let lang = self.lang();
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: !receive,
            directories: receive,
            multiple: false,
            prompt: Some(
                if receive {
                    tr(lang, "Choose a download folder", "选择下载目录")
                } else {
                    tr(lang, "Choose a file to upload", "选择上传文件")
                }
                .into(),
            ),
        });
        cx.spawn(async move |view, cx| {
            let Some(local) = dialog
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|paths| paths.into_iter().next())
            else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                let Some(state) = view.android.as_ref().filter(|state| state.epoch == epoch) else {
                    return;
                };
                let adb = state.adb.clone();
                view.android_task(
                    async move {
                        if let Some(name) = download {
                            adb.pull_file(
                                &device.serial,
                                &join(&directory, &name),
                                &local.join(&name),
                            )
                            .await?;
                            Ok(AndroidResult::Copied)
                        } else {
                            adb.push_file(&device.serial, &local, &directory).await?;
                            let files = adb.list_files(&device.serial, &directory).await?;
                            Ok(AndroidResult::Files(device, directory, files))
                        }
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    fn android_pair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.lang();
        let Some(state) = self.android.as_mut() else {
            return;
        };
        if state.busy {
            return;
        }
        let address = state.pair_address.read(cx).value().to_string();
        let code = Zeroizing::new(state.pair_code.read(cx).value().to_string());
        crate::ui_kit::reset_secret_input(
            &state.pair_code,
            tr(lang, "Six-digit code", "六位配对码"),
            window,
            cx,
        );
        let adb = state.adb.clone();
        let connection = state.address.read(cx).value().to_string();
        self.android_task(
            async move {
                adb.pair(&address, &code).await?;
                drop(code);
                let connection_error = if let Some(target) = AdbTarget::parse_wireless(&connection)
                {
                    adb.prepare(&AdbConfig { target })
                        .await
                        .err()
                        .map(|error| error.to_string())
                } else {
                    None
                };
                adb.devices()
                    .await
                    .map(|devices| AndroidResult::Paired(devices, connection_error))
            },
            cx,
        );
    }

    pub(super) fn close_android_operation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.android.as_mut() {
            state.cancel.cancel();
            crate::ui_kit::reset_secret_input(&state.pair_code, "", window, cx);
            state.epoch = Uuid::new_v4();
        }
    }

    pub(super) fn finish_android_modal_close(&mut self) {
        self.android = None;
    }

    fn android_shell(&mut self, device: &AdbDevice, window: &mut Window, cx: &mut Context<Self>) {
        let target = if device.wireless {
            AdbTarget::parse_wireless(&device.serial)
        } else {
            None
        }
        .or_else(|| AdbTarget::usb(&device.serial));
        let Some(target) = target else {
            return;
        };
        self.dismiss_modal(window, cx);
        self.launch_adb_session(
            format!("{} · ADB", device.model),
            Some("Android".into()),
            AdbConfig { target },
            destination(device),
            None,
            window,
            cx,
        );
    }

    pub(super) fn open_adb_host_files(
        &mut self,
        config: AdbConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_android(window, cx);
        let Some(state) = self.android.as_mut() else {
            return;
        };
        state.cancel.cancel();
        state.cancel = CancellationToken::new();
        state.adb = Adb::new(&self.settings.adb).with_cancellation(state.cancel.clone());
        state.epoch = Uuid::new_v4();
        state.busy = false;
        let adb = state.adb.clone();
        self.android_task(
            async move {
                let device = adb.prepare(&config).await?;
                let files = adb.list_files(&device.serial, "/sdcard").await?;
                Ok(AndroidResult::Files(device, "/sdcard".into(), files))
            },
            cx,
        );
    }

    fn android_mirror(&mut self, device: &AdbDevice, window: &mut Window, cx: &mut Context<Self>) {
        if self.android.is_none() {
            return;
        }
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        match AdbMirror::new(
            Adb::new(&self.settings.adb),
            device.serial.clone(),
            &self.tokio_handle,
            move |state| {
                let _ = sender.send(state);
            },
        ) {
            Ok(mirror) => {
                self.dismiss_modal(window, cx);
                if let Some(id) = self.mount_desktop_session(
                    device.model.clone(),
                    Some("Android".into()),
                    destination(device),
                    mirror,
                    window,
                    cx,
                ) {
                    let sessions = self.registry.clone();
                    self.tokio_handle.spawn(async move {
                        while let Some(state) = receiver.recv().await {
                            if sessions.set_state(id, state).is_err() {
                                break;
                            }
                        }
                    });
                }
            }
            Err(error) => {
                if let Some(state) = self.android.as_mut() {
                    state.message = Some((error.to_string(), true));
                }
                cx.notify();
            }
        }
    }

    pub(super) fn render_android(
        &self,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(state) = self.android.as_ref() else {
            return div().into_any_element();
        };
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let mut body = v_flex().gap(px(SPACE_3));
        if let Some((device, path, files)) = &state.browsing {
            let parent = path
                .rsplit_once('/')
                .map(|(parent, _)| parent)
                .filter(|part| !part.is_empty())
                .unwrap_or("/")
                .to_owned();
            let device_clone = device.clone();
            let mut list_card = inset_group_card(&palette);
            if !state.busy && files.is_empty() {
                list_card = list_card.child(
                    v_flex()
                        .w_full()
                        .items_center()
                        .justify_center()
                        .gap(px(SPACE_1))
                        .py(px(SPACE_4))
                        .px(px(SPACE_3))
                        .child(
                            Icon::new(LucideIcon::FolderOpen)
                                .small()
                                .text_color(palette.text_faint),
                        )
                        .child(
                            div()
                                .text_size(palette.font_item())
                                .text_color(palette.text_muted)
                                .child(tr(lang, "This folder is empty.", "此目录为空。")),
                        ),
                );
            } else {
                for (index, entry) in files.iter().enumerate() {
                    if index > 0 {
                        list_card = list_card.child(inset_group_divider(&palette));
                    }
                    let (device, path, name, directory) = (
                        device.clone(),
                        path.clone(),
                        entry.name.clone(),
                        entry.directory,
                    );
                    let entry_icon = if directory {
                        Icon::new(LucideIcon::Folder)
                            .xsmall()
                            .text_color(palette.accent_ink(palette.card))
                    } else {
                        Icon::new(LucideIcon::File)
                            .xsmall()
                            .text_color(palette.text_muted)
                    };
                    let button = Button::new(("android-entry", index))
                        .small()
                        .ghost()
                        .disabled(state.busy)
                        .icon(
                            Icon::new(if directory {
                                LucideIcon::FolderOpen
                            } else {
                                LucideIcon::Download
                            })
                            .xsmall(),
                        )
                        .label(if directory {
                            tr(lang, "Open", "打开")
                        } else {
                            tr(lang, "Download", "下载")
                        })
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            if directory {
                                shell.android_files(device.clone(), join(&path, &name), cx);
                            } else {
                                shell.android_copy(
                                    device.clone(),
                                    path.clone(),
                                    Some(name.clone()),
                                    cx,
                                );
                            }
                        }));
                    list_card = list_card.child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(SPACE_2))
                            .px(px(SPACE_3))
                            .py(px(SPACE_2))
                            .items_center()
                            .child(div().flex_shrink_0().child(entry_icon))
                            .child(
                                truncate_text(entry.name.clone())
                                    .text_size(palette.font_item())
                                    .text_color(palette.text_primary),
                            )
                            .child(div().flex_shrink_0().child(button)),
                    );
                }
            }
            body = body
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(SPACE_2))
                        .items_center()
                        .child(
                            Button::new("android-back")
                                .small()
                                .ghost()
                                .icon(Icon::new(LucideIcon::ArrowLeft).xsmall())
                                .label(tr(lang, "Devices", "设备"))
                                .disabled(state.busy)
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    if let Some(state) = shell.android.as_mut() {
                                        state.browsing = None;
                                    }
                                    shell.refresh_android_devices(None, cx);
                                })),
                        )
                        .child(
                            Button::new("android-parent")
                                .small()
                                .outline()
                                .icon(Icon::new(LucideIcon::ArrowUp).xsmall())
                                .label(tr(lang, "Parent Folder", "上一级"))
                                .disabled(state.busy || path == "/")
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    shell.android_files(device_clone.clone(), parent.clone(), cx);
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .px(px(SPACE_2))
                                .py(px(SPACE_1))
                                .rounded(palette.radius_control())
                                .bg(palette.bg_2)
                                .border_1()
                                .border_color(palette.border_hairline)
                                .child(
                                    truncate_text(path.clone())
                                        .font_family(ui_mono_font())
                                        .text_size(palette.font_caption())
                                        .text_color(palette.text_secondary),
                                ),
                        )
                        .child({
                            let (device, path) = (device.clone(), path.clone());
                            Button::new("android-upload")
                                .small()
                                .primary()
                                .icon(Icon::new(LucideIcon::Upload).xsmall())
                                .label(tr(lang, "Upload", "上传"))
                                .disabled(state.busy)
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    shell.android_copy(device.clone(), path.clone(), None, cx);
                                }))
                        }),
                )
                .child(list_card);
        } else {
            let address_empty = state.address.read(cx).value().trim().is_empty();
            body = body
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(SPACE_2))
                        .items_center()
                        .child(div().flex_1().min_w_0().child(small_input(&state.address)))
                        .child(
                            Button::new("android-wireless")
                                .small()
                                .outline()
                                .icon(Icon::new(LucideIcon::Plug).xsmall())
                                .disabled(state.busy || address_empty)
                                .label(tr(lang, "Connect", "连接"))
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    if let Some(address) = shell
                                        .android
                                        .as_ref()
                                        .map(|state| {
                                            state.address.read(cx).value().trim().to_string()
                                        })
                                        .filter(|addr| !addr.is_empty())
                                    {
                                        shell.refresh_android_devices(Some(address), cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new("android-refresh")
                                .small()
                                .outline()
                                .icon(Icon::new(LucideIcon::RefreshCw).xsmall())
                                .disabled(state.busy)
                                .label(tr(lang, "Refresh", "刷新"))
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    shell.refresh_android_devices(None, cx);
                                })),
                        ),
                )
                .child(
                    Button::new("android-pair-toggle")
                        .small()
                        .outline()
                        .label(tr(lang, "Pair device", "配对设备"))
                        .on_click(cx.listener(|view, _, window, cx| {
                            if let Some(state) = view.android.as_mut() {
                                if state.busy {
                                    state.cancel.cancel();
                                    state.cancel = CancellationToken::new();
                                    state.adb = Adb::new(&view.settings.adb)
                                        .with_cancellation(state.cancel.clone());
                                    state.epoch = Uuid::new_v4();
                                    state.busy = false;
                                }
                                state.pair_open = !state.pair_open;
                                crate::ui_kit::reset_secret_input(&state.pair_code, "", window, cx);
                            }
                            cx.notify();
                        })),
                );
            if state.pair_open {
                body = body
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(SPACE_2))
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(small_input(&state.pair_address)),
                            )
                            .child(
                                div()
                                    .w(px(112.0))
                                    .child(small_input(&state.pair_code).disabled(state.busy)),
                            )
                            .child(
                                Button::new("android-pair")
                                    .small()
                                    .outline()
                                    .disabled(state.busy)
                                    .label(tr(lang, "Pair", "配对"))
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.android_pair(window, cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(
                                lang,
                                "Pairing port differs from connection port",
                                "配对端口与连接端口不同",
                            )),
                    );
            }
            if !state.busy && state.devices.is_empty() {
                body = body.child(
                    inset_group_card(&palette).child(
                        v_flex()
                            .w_full()
                            .items_center()
                            .justify_center()
                            .gap(px(SPACE_2))
                            .py(px(SPACE_4))
                            .px(px(SPACE_3))
                            .child(
                                Icon::new(LucideIcon::Smartphone)
                                    .small()
                                    .text_color(palette.text_faint),
                            )
                            .child(
                                div()
                                    .text_size(palette.font_item())
                                    .text_color(palette.text_muted)
                                    .text_center()
                                    .child(tr(
                                        lang,
                                        "No devices. Enable and authorize USB or wireless debugging on Android.",
                                        "未发现设备。请在 Android 上启用并授权 USB 或无线调试。",
                                    )),
                            ),
                    ),
                );
            } else if !state.devices.is_empty() {
                let mut device_card = inset_group_card(&palette);
                for (index, device) in state.devices.iter().enumerate() {
                    if index > 0 {
                        device_card = device_card.child(inset_group_divider(&palette));
                    }
                    let disabled = state.busy || !device.authorized();
                    let (shell_device, files_device, mirror_device) =
                        (device.clone(), device.clone(), device.clone());
                    let (state_text, chip_tone) = adb_state_badge(lang, &device.state);
                    device_card = device_card.child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(SPACE_2))
                            .px(px(SPACE_3))
                            .py(px(SPACE_2))
                            .items_center()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(28.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(palette.radius_control())
                                    .bg(palette.bg_2)
                                    .border_1()
                                    .border_color(palette.border_hairline)
                                    .text_color(palette.text_secondary)
                                    .child(
                                        Icon::new(if device.wireless {
                                            LucideIcon::Wifi
                                        } else {
                                            LucideIcon::Usb
                                        })
                                        .xsmall(),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.0))
                                    .child(
                                        h_flex()
                                            .min_w_0()
                                            .gap(px(SPACE_2))
                                            .items_center()
                                            .child(
                                                truncate_text(device.model.clone())
                                                    .text_size(palette.font_body())
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(palette.text_primary),
                                            )
                                            .child(status_chip(state_text, chip_tone, &palette)),
                                    )
                                    .child(
                                        truncate_text(format!(
                                            "{} · {}",
                                            device.serial,
                                            if device.wireless { "Wi-Fi" } else { "USB" },
                                        ))
                                        .font_family(ui_mono_font())
                                        .text_size(palette.font_caption())
                                        .text_color(palette.text_muted),
                                    ),
                            )
                            .child(
                                Button::new(("adb-shell", index))
                                    .small()
                                    .outline()
                                    .icon(Icon::new(LucideIcon::SquareTerminal).xsmall())
                                    .disabled(disabled)
                                    .label(tr(lang, "Shell", "终端"))
                                    .on_click(cx.listener(move |shell, _, window, cx| {
                                        shell.android_shell(&shell_device, window, cx);
                                    })),
                            )
                            .child(
                                Button::new(("adb-files", index))
                                    .small()
                                    .outline()
                                    .icon(Icon::new(LucideIcon::FolderOpen).xsmall())
                                    .disabled(disabled)
                                    .label(tr(lang, "Files", "文件"))
                                    .on_click(cx.listener(move |shell, _, _, cx| {
                                        shell.android_files(
                                            files_device.clone(),
                                            "/sdcard".into(),
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new(("adb-mirror", index))
                                    .small()
                                    .outline()
                                    .icon(Icon::new(LucideIcon::MonitorSmartphone).xsmall())
                                    .disabled(disabled)
                                    .label(tr(lang, "Mirror", "投屏"))
                                    .on_click(cx.listener(move |shell, _, window, cx| {
                                        shell.android_mirror(&mirror_device, window, cx);
                                    })),
                            ),
                    );
                }
                body = body.child(device_card);
            }
        }
        let body = body
            .when(state.busy, |body| {
                body.child(
                    h_flex()
                        .items_center()
                        .gap(px(SPACE_2))
                        .text_size(palette.font_item())
                        .text_color(palette.text_secondary)
                        .child(Spinner::new().xsmall().color(palette.accent))
                        .child(tr(lang, "Working…", "处理中…")),
                )
            })
            .when_some(state.message.clone(), |body, (message, is_error)| {
                let (bg, fg, icon) = if is_error {
                    (
                        palette.danger_bg,
                        palette.danger_fg,
                        LucideIcon::CircleAlert,
                    )
                } else {
                    (
                        palette.success_bg,
                        palette.success_fg,
                        LucideIcon::CircleCheck,
                    )
                };
                body.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(SPACE_2))
                        .px(px(SPACE_3))
                        .py(px(SPACE_2))
                        .rounded(palette.radius_control())
                        .bg(bg)
                        .border_1()
                        .border_color(fg.opacity(0.24))
                        .text_size(palette.font_item())
                        .text_color(fg)
                        .child(Icon::new(icon).xsmall().text_color(fg))
                        .child(div().flex_1().min_w_0().child(message)),
                )
            });
        let footer = h_flex()
            .justify_end()
            .child(
                Button::new("android-close")
                    .small()
                    .ghost()
                    .label(tr(lang, "Close", "关闭"))
                    .on_click(cx.listener(|shell, _, window, cx| {
                        shell.dismiss_modal(window, cx);
                    })),
            )
            .into_any_element();
        modal_shell(
            "android-workspace",
            px(630.0),
            viewport,
            &palette,
            modal_header_title(tr(lang, "Android Devices", "Android 设备"), &palette),
            body,
            Some(footer),
        )
        .into_any_element()
    }
}

fn adb_state_badge(lang: ResolvedLanguage, state: &str) -> (&'static str, StatusChip) {
    match state.trim().to_ascii_lowercase().as_str() {
        "device" => (tr(lang, "Ready", "已就绪"), StatusChip::Ok),
        "unauthorized" => (tr(lang, "Unauthorized", "未授权"), StatusChip::Warn),
        "offline" => (tr(lang, "Offline", "离线"), StatusChip::Error),
        "recovery" => (tr(lang, "Recovery", "恢复模式"), StatusChip::Warn),
        "sideload" => (tr(lang, "Sideload", "刷入模式"), StatusChip::Warn),
        "no" | "no permissions" => (tr(lang, "No permission", "无设备权限"), StatusChip::Error),
        _ => (tr(lang, "Unknown", "未知"), StatusChip::Neutral),
    }
}

fn destination(device: &AdbDevice) -> SessionDestination {
    SessionDestination {
        host_profile_id: None,
        address: device.serial.clone(),
        temporary_ssh: false,
    }
}

fn join(path: &str, name: &str) -> String {
    format!("{}/{name}", path.trim_end_matches('/'))
}
