use std::sync::Arc;

use gpui_kit::base::Disableable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::InputState;
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_android::{Adb, AdbDevice, AdbFile, AdbMirror};
use pipit_core::{CoreResult, SessionDestination, TerminalSize};
use uuid::Uuid;

use crate::i18n::tr;
use crate::ui_kit::{modal_shell, small_input};
use crate::ui_theme::UiSemanticPalette;

use super::{ActiveModal, AppShell};

pub(super) struct AndroidWorkspace {
    adb: Adb,
    epoch: Uuid,
    address: Entity<InputState>,
    devices: Vec<AdbDevice>,
    browsing: Option<(AdbDevice, String, Vec<AdbFile>)>,
    busy: bool,
    message: Option<String>,
}

enum AndroidResult {
    Devices(Vec<AdbDevice>),
    Files(AdbDevice, String, Vec<AdbFile>),
    Copied,
}

impl AppShell {
    pub(super) fn open_android(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        self.active_context_menu = None;
        self.active_modal = Some(ActiveModal::Android);
        let lang = self.lang();
        self.android = Some(AndroidWorkspace {
            adb: Adb::default(),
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
        let adb = state.adb.clone();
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
                    Ok(AndroidResult::Files(device, path, files)) => {
                        state.browsing = Some((device, path, files))
                    }
                    Ok(AndroidResult::Copied) => {
                        state.message = Some(tr(lang, "File transferred", "文件传输完成").into())
                    }
                    Err(error) => state.message = Some(error),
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

    fn android_shell(&mut self, device: &AdbDevice, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.android.as_ref() else {
            return;
        };
        match state.adb.shell(&device.serial) {
            Ok(terminal) => {
                self.dismiss_modal(window, cx);
                self.mount_terminal_transport(
                    format!("{} · ADB", device.model),
                    Some("Android".into()),
                    Some(destination(device)),
                    Arc::new(terminal),
                    TerminalSize::default(),
                    None,
                    window,
                    cx,
                );
            }
            Err(error) => {
                if let Some(state) = self.android.as_mut() {
                    state.message = Some(error.to_string());
                }
                cx.notify();
            }
        }
    }

    fn android_mirror(&mut self, device: &AdbDevice, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.android.as_ref() else {
            return;
        };
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        match AdbMirror::new(
            state.adb.clone(),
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
                    state.message = Some(error.to_string());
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
        let mut body = v_flex().gap_3();
        if let Some((device, path, files)) = &state.browsing {
            let parent = path
                .rsplit_once('/')
                .map(|(parent, _)| parent)
                .filter(|part| !part.is_empty())
                .unwrap_or("/")
                .to_owned();
            let device_clone = device.clone();
            body = body
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new("android-back")
                                .small()
                                .ghost()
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
                                .label(tr(lang, "Parent Folder", "上一级"))
                                .disabled(state.busy || path == "/")
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    shell.android_files(device_clone.clone(), parent.clone(), cx);
                                })),
                        )
                        .child(div().flex_1().truncate().text_sm().child(path.clone()))
                        .child({
                            let (device, path) = (device.clone(), path.clone());
                            Button::new("android-upload")
                                .small()
                                .primary()
                                .label(tr(lang, "Upload", "上传"))
                                .disabled(state.busy)
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    shell.android_copy(device.clone(), path.clone(), None, cx);
                                }))
                        }),
                )
                .children(files.iter().enumerate().map(|(index, entry)| {
                    let (device, path, name, directory) = (
                        device.clone(),
                        path.clone(),
                        entry.name.clone(),
                        entry.directory,
                    );
                    let button = Button::new(("android-entry", index))
                        .small()
                        .ghost()
                        .disabled(state.busy)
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
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_sm()
                                .child(entry.name.clone()),
                        )
                        .child(button)
                }));
        } else {
            body = body
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().min_w_0().child(small_input(&state.address)))
                        .child(
                            Button::new("android-wireless")
                                .small()
                                .outline()
                                .disabled(state.busy)
                                .label(tr(lang, "Connect", "连接"))
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    if let Some(address) = shell
                                        .android
                                        .as_ref()
                                        .map(|state| state.address.read(cx).value().to_string())
                                    {
                                        shell.refresh_android_devices(Some(address), cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new("android-refresh")
                                .small()
                                .outline()
                                .disabled(state.busy)
                                .label(tr(lang, "Refresh", "刷新"))
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    shell.refresh_android_devices(None, cx);
                                })),
                        ),
                )
                .when(!state.busy && state.devices.is_empty(), |body| {
                    body.child(div().text_sm().text_color(palette.text_muted).child(tr(
                        lang,
                        "No devices. Enable and authorize USB or wireless debugging on Android.",
                        "未发现设备。请在 Android 上启用并授权 USB 或无线调试。",
                    )))
                })
                .children(state.devices.iter().enumerate().map(|(index, device)| {
                    let disabled = state.busy || !device.authorized();
                    let (shell_device, files_device, mirror_device) =
                        (device.clone(), device.clone(), device.clone());
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_sm().truncate().child(device.model.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .truncate()
                                        .text_color(palette.text_muted)
                                        .child(format!(
                                            "{} · {} · {}",
                                            device.serial,
                                            if device.wireless { "Wi-Fi" } else { "USB" },
                                            device.state
                                        )),
                                ),
                        )
                        .child(
                            Button::new(("adb-shell", index))
                                .small()
                                .outline()
                                .disabled(disabled)
                                .label("Shell")
                                .on_click(cx.listener(move |shell, _, window, cx| {
                                    shell.android_shell(&shell_device, window, cx);
                                })),
                        )
                        .child(
                            Button::new(("adb-files", index))
                                .small()
                                .outline()
                                .disabled(disabled)
                                .label(tr(lang, "Files", "文件"))
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    shell.android_files(files_device.clone(), "/sdcard".into(), cx);
                                })),
                        )
                        .child(
                            Button::new(("adb-mirror", index))
                                .small()
                                .outline()
                                .disabled(disabled)
                                .label(tr(lang, "Mirror", "投屏"))
                                .on_click(cx.listener(move |shell, _, window, cx| {
                                    shell.android_mirror(&mirror_device, window, cx);
                                })),
                        )
                }));
        }
        let body = body
            .when(state.busy, |body| {
                body.child(div().text_sm().child(tr(lang, "Working…", "处理中…")))
            })
            .when_some(state.message.clone(), |body, message| {
                body.child(div().text_sm().child(message))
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
            div().font_weight(FontWeight::SEMIBOLD).child(tr(
                lang,
                "Android Devices",
                "Android 设备",
            )),
            body,
            Some(footer),
        )
        .into_any_element()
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
