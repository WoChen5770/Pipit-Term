use std::fs;
use std::path::{Path, PathBuf};

use pipit_core::external_tools::ToolId;

use crate::{HandoffError, ensure_plain_path};

pub const PLUGINS_DIR_NAME: &str = "plugins";
#[cfg(windows)]
pub const APP_EXECUTABLE_NAME: &str = "pipit-term.exe";
#[cfg(not(windows))]
pub const APP_EXECUTABLE_NAME: &str = "pipit-term";
pub const STATE_FILE_NAME: &str = "state.json";

pub fn plugin_root(app_executable: &Path) -> Result<PathBuf, HandoffError> {
    ensure_plain_path(app_executable)?;
    let app_executable =
        fs::canonicalize(app_executable).map_err(|_| HandoffError::Unavailable)?;
    let directory = app_executable
        .parent()
        .ok_or(HandoffError::Unavailable)?;
    Ok(directory.join(PLUGINS_DIR_NAME))
}

pub fn tool_directory(root: &Path, tool: ToolId) -> PathBuf {
    root.join(tool.as_str())
}

pub fn tool_state_path(root: &Path, tool: ToolId) -> PathBuf {
    tool_directory(root, tool).join(STATE_FILE_NAME)
}

pub fn tool_executable_path(root: &Path, tool: ToolId) -> PathBuf {
    tool_directory(root, tool).join(tool.executable_name())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolLayout {
    pub tool_directory: PathBuf,
    pub state_path: PathBuf,
    pub main_executable: PathBuf,
}

/// Resolve the same installation from `<install>/plugins/<tool>/<tool executable>`.
pub fn tool_layout_from_executable(
    tool: ToolId,
    executable: &Path,
) -> Result<ToolLayout, HandoffError> {
    ensure_plain_path(executable)?;
    let executable = fs::canonicalize(executable).map_err(|_| HandoffError::Unavailable)?;
    if executable.file_name().and_then(|name| name.to_str()) != Some(tool.executable_name()) {
        return Err(HandoffError::Unavailable);
    }
    let tool_directory = executable.parent().ok_or(HandoffError::Unavailable)?;
    if tool_directory.file_name().and_then(|name| name.to_str()) != Some(tool.as_str()) {
        return Err(HandoffError::Unavailable);
    }
    let plugins_directory = tool_directory.parent().ok_or(HandoffError::Unavailable)?;
    if plugins_directory.file_name().and_then(|name| name.to_str()) != Some(PLUGINS_DIR_NAME) {
        return Err(HandoffError::Unavailable);
    }
    let install_directory = plugins_directory.parent().ok_or(HandoffError::Unavailable)?;
    #[cfg(target_os = "macos")]
    let main_executable = {
        let co_located = install_directory.join(APP_EXECUTABLE_NAME);
        if co_located.is_file() {
            co_located
        } else {
            crate::macos::discover_main_executable()?
        }
    };
    #[cfg(not(target_os = "macos"))]
    let main_executable = install_directory.join(APP_EXECUTABLE_NAME);
    Ok(ToolLayout {
        tool_directory: tool_directory.to_path_buf(),
        state_path: tool_directory.join(STATE_FILE_NAME),
        main_executable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_layout_supports_spaces_chinese_and_portable_moves() {
        for root in ["Pipit Term 安装", "Another 移动 目录"] {
            let directory = tempfile::tempdir().unwrap();
            let install = fs::canonicalize(directory.path()).unwrap().join(root);
            let tool_dir = install.join("plugins").join("putty");
            fs::create_dir_all(&tool_dir).unwrap();
            let executable = tool_dir.join(ToolId::Putty.executable_name());
            fs::write(&executable, b"fixture").unwrap();
            let app = install.join(APP_EXECUTABLE_NAME);
            fs::write(&app, b"fixture").unwrap();

            let layout = tool_layout_from_executable(ToolId::Putty, &executable).unwrap();
            assert_eq!(layout.tool_directory, fs::canonicalize(&tool_dir).unwrap());
            assert_eq!(layout.state_path, layout.tool_directory.join("state.json"));
            assert_eq!(
                layout.main_executable,
                fs::canonicalize(&app).unwrap()
            );
            assert_eq!(
                plugin_root(&app).unwrap(),
                fs::canonicalize(install.join("plugins")).unwrap()
            );
        }
    }
}
