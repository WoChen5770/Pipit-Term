use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::Window;
use pipit_core::{ResolvedLanguage, SettingsStore};
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle};
use tokio::sync::mpsc::UnboundedSender;
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT,
    POINT, SetLastError, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW, IDI_APPLICATION, IsIconic, IsWindowVisible,
    LoadIconW, MF_SEPARATOR, MF_STRING, PostMessageW, RegisterClassW, RegisterWindowMessageW,
    SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, SetMenuDefaultItem, SetWindowLongPtrW,
    ShowWindowAsync, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_POPUP,
};
use windows::core::{Error, PCWSTR, Result, w};

const WINDOW_CLASS: PCWSTR = w!("PipitTerm.SystemTray");
const CALLBACK_MESSAGE: u32 = WM_APP + 1;
const KEY_SELECT: u32 = NIN_SELECT + 1;
const RESTORE_COMMAND: usize = 1;
const QUIT_COMMAND: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrayAction {
    Restore,
    Quit,
}

pub(crate) struct SystemTray {
    state: Rc<TrayState>,
}

struct TrayState {
    data: NOTIFYICONDATAW,
    present: Cell<bool>,
    taskbar_created: u32,
    settings: Arc<SettingsStore>,
    events: UnboundedSender<TrayAction>,
}

impl SystemTray {
    pub(crate) fn new(
        settings: Arc<SettingsStore>,
        events: UnboundedSender<TrayAction>,
    ) -> Result<Self> {
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let icon = LoadIconW(Some(instance), PCWSTR(1_usize as *const u16))
                .or_else(|_| LoadIconW(None, IDI_APPLICATION))?;
            let class = WNDCLASSW {
                hInstance: instance,
                lpszClassName: WINDOW_CLASS,
                lpfnWndProc: Some(window_proc),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(Error::from_thread());
            }
            let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
            if taskbar_created == 0 {
                return Err(Error::from_thread());
            }
            let handle = CreateWindowExW(
                Default::default(),
                WINDOW_CLASS,
                w!("Pipit Term"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?;
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: handle,
                uID: 1,
                uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
                uCallbackMessage: CALLBACK_MESSAGE,
                hIcon: icon,
                ..Default::default()
            };
            for (destination, code_unit) in data.szTip.iter_mut().zip("Pipit Term".encode_utf16()) {
                *destination = code_unit;
            }
            let state = Rc::new(TrayState {
                data,
                present: Cell::new(false),
                taskbar_created,
                settings,
                events,
            });
            SetLastError(ERROR_SUCCESS);
            if SetWindowLongPtrW(handle, GWLP_USERDATA, Rc::as_ptr(&state) as isize) == 0
                && GetLastError() != ERROR_SUCCESS
            {
                let error = Error::from_thread();
                let _ = DestroyWindow(handle);
                return Err(error);
            }
            Ok(Self { state })
        }
    }

    pub(crate) fn show(&self) -> Result<()> {
        self.state.show()
    }

    pub(crate) fn remove(&self) {
        self.state.remove();
    }
}

impl Drop for SystemTray {
    fn drop(&mut self) {
        self.remove();
        unsafe {
            SetWindowLongPtrW(self.state.data.hWnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.state.data.hWnd);
        }
    }
}

impl TrayState {
    fn show(&self) -> Result<()> {
        unsafe {
            if self.present.get() && Shell_NotifyIconW(NIM_MODIFY, &self.data).as_bool() {
                return Ok(());
            }
            self.present.set(false);
            Shell_NotifyIconW(NIM_ADD, &self.data).ok()?;
            self.present.set(true);
            let mut data = self.data;
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            if let Err(error) = Shell_NotifyIconW(NIM_SETVERSION, &data).ok() {
                self.remove();
                return Err(error);
            }
            Ok(())
        }
    }

    fn remove(&self) {
        if self.present.replace(false) {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.data);
            }
        }
    }

    fn send(&self, action: TrayAction) {
        let _ = self.events.send(action);
    }

    fn show_menu(&self) -> Result<()> {
        let chinese = self.settings.snapshot().language.resolve() == ResolvedLanguage::ZhCn;
        unsafe {
            let menu = CreatePopupMenu()?;
            let result = (|| {
                AppendMenuW(
                    menu,
                    MF_STRING,
                    RESTORE_COMMAND,
                    if chinese {
                        w!("显示主窗口")
                    } else {
                        w!("Show Main Window")
                    },
                )?;
                AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
                AppendMenuW(
                    menu,
                    MF_STRING,
                    QUIT_COMMAND,
                    if chinese {
                        w!("退出 Pipit Term")
                    } else {
                        w!("Quit Pipit Term")
                    },
                )?;
                SetMenuDefaultItem(menu, RESTORE_COMMAND as u32, 0)?;
                let mut position = POINT::default();
                GetCursorPos(&mut position)?;
                let _ = SetForegroundWindow(self.data.hWnd);
                let _ = TrackPopupMenu(
                    menu,
                    TPM_RIGHTBUTTON,
                    position.x,
                    position.y,
                    None,
                    self.data.hWnd,
                    None,
                );
                let _ = PostMessageW(Some(self.data.hWnd), WM_NULL, WPARAM(0), LPARAM(0));
                Ok(())
            })();
            let _ = DestroyMenu(menu);
            result
        }
    }
}

unsafe extern "system" fn window_proc(
    handle: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let pointer = unsafe { GetWindowLongPtrW(handle, GWLP_USERDATA) as *const TrayState };
    let state = if pointer.is_null() {
        None
    } else {
        unsafe {
            Rc::increment_strong_count(pointer);
        }
        Some(unsafe { Rc::from_raw(pointer) })
    };
    if let Some(state) = state {
        if message == state.taskbar_created {
            state.present.set(false);
            if state.settings.snapshot().minimize_to_tray_on_close
                && let Err(error) = state.show()
            {
                tracing::warn!(%error, "Could not restore the system tray icon");
                state.send(TrayAction::Restore);
            }
            return LRESULT(0);
        }
        match message {
            CALLBACK_MESSAGE => {
                match lparam.0 as u32 & 0xffff {
                    NIN_SELECT | KEY_SELECT | WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        state.send(TrayAction::Restore);
                    }
                    WM_CONTEXTMENU | WM_RBUTTONUP => {
                        if let Err(error) = state.show_menu() {
                            tracing::warn!(%error, "Could not open the system tray menu");
                        }
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_COMMAND => {
                match wparam.0 & 0xffff {
                    RESTORE_COMMAND => state.send(TrayAction::Restore),
                    QUIT_COMMAND => state.send(TrayAction::Quit),
                    _ => {}
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(handle, message, wparam, lparam) }
}

fn native_window(window: &Window) -> std::result::Result<HWND, HandleError> {
    match HasWindowHandle::window_handle(window)?.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as *mut std::ffi::c_void)),
        _ => Err(HandleError::NotSupported),
    }
}

pub(crate) fn hide_window(window: &Window) -> gpui_kit::Result<()> {
    unsafe {
        ShowWindowAsync(native_window(window)?, SW_HIDE).ok()?;
    }
    Ok(())
}

pub(crate) fn request_close_window(window: &Window) -> gpui_kit::Result<()> {
    unsafe {
        PostMessageW(Some(native_window(window)?), WM_CLOSE, WPARAM(0), LPARAM(0))?;
    }
    Ok(())
}

pub(crate) fn restore_window(window: &Window) -> gpui_kit::Result<()> {
    let handle = native_window(window)?;
    unsafe {
        if IsIconic(handle).as_bool() {
            ShowWindowAsync(handle, SW_RESTORE).ok()?;
        } else if !IsWindowVisible(handle).as_bool() {
            ShowWindowAsync(handle, SW_SHOW).ok()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SendMessageW};

    use super::*;

    #[test]
    fn native_tray_clicks_and_menu_commands_reach_the_application_and_cleanup() {
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let tray = SystemTray::new(settings, sender).unwrap();
        let handle = tray.state.data.hWnd;
        unsafe {
            assert!(IsWindow(Some(handle)).as_bool());
            for event in [NIN_SELECT, KEY_SELECT, WM_LBUTTONDBLCLK] {
                SendMessageW(
                    handle,
                    CALLBACK_MESSAGE,
                    Some(WPARAM(0)),
                    Some(LPARAM(((1_u32 << 16) | event) as isize)),
                );
                assert_eq!(receiver.try_recv().unwrap(), TrayAction::Restore);
            }
            for (command, expected) in [
                (RESTORE_COMMAND, TrayAction::Restore),
                (QUIT_COMMAND, TrayAction::Quit),
            ] {
                SendMessageW(handle, WM_COMMAND, Some(WPARAM(command)), None);
                assert_eq!(receiver.try_recv().unwrap(), expected);
            }
            SendMessageW(handle, WM_COMMAND, Some(WPARAM(999)), None);
            assert!(receiver.try_recv().is_err());
            drop(tray);
            assert!(!IsWindow(Some(handle)).as_bool());
        }
    }
}
