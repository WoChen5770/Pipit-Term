use gpui_kit::actions;

/// Return the macOS or Windows/Linux shortcut string for UI badges and tooltips.
#[inline]
pub const fn shortcut_label(mac: &'static str, other: &'static str) -> &'static str {
    #[cfg(target_os = "macos")]
    {
        let _ = other;
        mac
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = mac;
        other
    }
}

/// Platform-appropriate monospace UI font for shortcut chips and paths.
#[inline]
pub const fn ui_mono_font() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "Consolas"
    }
    #[cfg(target_os = "macos")]
    {
        "Menlo"
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        "monospace"
    }
}

actions!(
    pipit,
    [
        NewTab,
        FocusHostsHome,
        SplitRight,
        SplitDown,
        CloseTab,
        SaveFile,
        ToggleSidebar,
        CycleSidebarMode,
        ToggleAppearance,
        ToggleSearch,
        QuickConnect,
        ToggleCommandPalette,
        ToggleSftpDrawer,
        ToggleAssistant,
        ToggleRecording,
        OpenSettings,
        OpenSnippets,
        ToggleVaultLock,
        FillCredential,
        NewHost,
        NewGroup,
        CycleTheme,
        OpenSyncSettings,
        ToggleBroadcast,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        Quit,
    ]
);
