use std::fs;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::HandoffError;

pub const PLUGIN_STATE_SCHEMA_VERSION: u32 = 1;
pub const MAX_STATE_BYTES: u64 = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginState {
    pub schema_version: u32,
    pub enabled: bool,
}

impl PluginState {
    pub fn enabled() -> Self {
        Self {
            schema_version: PLUGIN_STATE_SCHEMA_VERSION,
            enabled: true,
        }
    }

    pub fn validate(&self) -> Result<(), HandoffError> {
        if self.schema_version != PLUGIN_STATE_SCHEMA_VERSION {
            return Err(HandoffError::Unavailable);
        }
        Ok(())
    }
}

/// Missing, corrupt or oversized state is never treated as enabled.
pub fn read_plugin_state(path: &Path) -> Result<PluginState, HandoffError> {
    crate::ensure_plain_path(path)?;
    let file = fs::File::open(path).map_err(|_| HandoffError::Unavailable)?;
    let metadata = file.metadata().map_err(|_| HandoffError::Unavailable)?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_STATE_BYTES {
        return Err(HandoffError::Unavailable);
    }
    let mut bytes = Vec::new();
    file.take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| HandoffError::Unavailable)?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(HandoffError::Unavailable);
    }
    let state: PluginState =
        serde_json::from_slice(&bytes).map_err(|_| HandoffError::Unavailable)?;
    state.validate()?;
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_must_be_present_valid_and_explicitly_enabled() {
        let directory = tempfile::tempdir().unwrap();
        let path = fs::canonicalize(directory.path())
            .unwrap()
            .join("state.json");
        assert!(read_plugin_state(&path).is_err());
        fs::write(&path, br#"{"schema_version":1,"enabled":false}"#).unwrap();
        assert!(!read_plugin_state(&path).unwrap().enabled);
        fs::write(&path, br#"{"schema_version":2,"enabled":true}"#).unwrap();
        assert!(read_plugin_state(&path).is_err());
        fs::write(&path, br#"{"schema_version":1,"enabled":true,"extra":1}"#).unwrap();
        assert!(read_plugin_state(&path).is_err());
        fs::write(&path, br#"{"schema_version":1,"enabled":true}"#).unwrap();
        assert!(read_plugin_state(&path).unwrap().enabled);
    }
}
