use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use pipit_core::external_tools::{PluginManifest, TOOL_COMMUNICATION_VERSION};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::HandoffError;

pub const BINDING_SCHEMA_VERSION: u32 = 1;
const MANIFEST_DOMAIN: &[u8] = b"Pipit Term plugin manifest v1\0";
const MAX_MANIFEST: u64 = 16 * 1024;
const MAX_EXECUTABLE: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginBinding {
    pub schema_version: u32,
    pub app_path: PathBuf,
    pub installation_id: Uuid,
    pub app_version: String,
}

#[derive(Debug)]
pub struct VerifiedPluginBinding {
    pub manifest: PluginManifest,
    pub binding: PluginBinding,
    pub executable_path: PathBuf,
}

/// Read only the launcher's verified installation; no registry or PATH fallback is allowed.
pub fn read_verified_binding(executable: &Path) -> Result<VerifiedPluginBinding, HandoffError> {
    let key = option_env!("PIPIT_PLUGIN_ED25519_KEY").ok_or(HandoffError::UntrustedPlugin)?;
    read_binding_with_key(executable, key)
}

fn read_binding_with_key(
    executable: &Path,
    public_key: &str,
) -> Result<VerifiedPluginBinding, HandoffError> {
    ensure_plain_path(executable)?;
    let executable = fs::canonicalize(executable).map_err(|_| HandoffError::Binding)?;
    let directory = executable.parent().ok_or(HandoffError::Binding)?;
    let manifest_path = directory.join("manifest.json");
    let signature_path = directory.join("manifest.sig");
    let binding_path = directory.join("binding.json");
    for path in [&manifest_path, &signature_path, &binding_path] {
        ensure_plain_path(path)?;
    }
    let manifest_bytes = read_limited(&manifest_path, MAX_MANIFEST)?;
    let signature_bytes = read_limited(&signature_path, 256)?;
    let key = STANDARD
        .decode(public_key.trim())
        .map_err(|_| HandoffError::UntrustedPlugin)?;
    let key: [u8; 32] = key.try_into().map_err(|_| HandoffError::UntrustedPlugin)?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| HandoffError::UntrustedPlugin)?;
    let signature = STANDARD
        .decode(signature_bytes.trim_ascii())
        .map_err(|_| HandoffError::UntrustedPlugin)?;
    let signature = Signature::from_slice(&signature).map_err(|_| HandoffError::UntrustedPlugin)?;
    let mut signed = Vec::with_capacity(MANIFEST_DOMAIN.len() + manifest_bytes.len());
    signed.extend_from_slice(MANIFEST_DOMAIN);
    signed.extend_from_slice(&manifest_bytes);
    key.verify_strict(&signed, &signature)
        .map_err(|_| HandoffError::UntrustedPlugin)?;
    let manifest: PluginManifest =
        serde_json::from_slice(&manifest_bytes).map_err(|_| HandoffError::UntrustedPlugin)?;
    let binding: PluginBinding =
        serde_json::from_slice(&read_limited(&binding_path, MAX_MANIFEST)?)
            .map_err(|_| HandoffError::Binding)?;
    manifest
        .validate_for(
            "windows",
            std::env::consts::ARCH,
            &binding.app_version,
            TOOL_COMMUNICATION_VERSION,
        )
        .map_err(|_| HandoffError::Binding)?;
    if binding.schema_version != BINDING_SCHEMA_VERSION
        || binding.installation_id.is_nil()
        || !binding.app_path.is_absolute()
        || manifest.communication_version != TOOL_COMMUNICATION_VERSION
        || manifest.format_version != 1
        || manifest.platform != "windows"
        || manifest.architecture != std::env::consts::ARCH
        || executable.file_name().and_then(|value| value.to_str())
            != Some(manifest.executable.as_str())
        || manifest.executable.contains(['/', '\\', ':'])
        || directory.file_name().and_then(|value| value.to_str()) != Some(manifest.tool_id.as_str())
    {
        return Err(HandoffError::Binding);
    }
    ensure_plain_path(&binding.app_path)?;
    let app_path = fs::canonicalize(&binding.app_path).map_err(|_| HandoffError::Binding)?;
    if !app_path.is_file() {
        return Err(HandoffError::Binding);
    }
    let bytes = read_limited(&executable, MAX_EXECUTABLE)?;
    if hex::encode(Sha256::digest(&bytes)) != manifest.sha256.to_ascii_lowercase() {
        return Err(HandoffError::UntrustedPlugin);
    }
    let mut binding = binding;
    binding.app_path = app_path;
    Ok(VerifiedPluginBinding {
        manifest,
        binding,
        executable_path: executable,
    })
}

fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, HandoffError> {
    let file = fs::File::open(path).map_err(|_| HandoffError::Binding)?;
    let metadata = file.metadata().map_err(|_| HandoffError::Binding)?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > limit {
        return Err(HandoffError::UntrustedPlugin);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| HandoffError::Binding)?;
    if bytes.len() as u64 > limit {
        return Err(HandoffError::UntrustedPlugin);
    }
    Ok(bytes)
}

pub fn ensure_plain_path(path: &Path) -> Result<(), HandoffError> {
    if !path.is_absolute() {
        return Err(HandoffError::Binding);
    }
    let mut cursor = PathBuf::new();
    for component in path.components() {
        cursor.push(component.as_os_str());
        match component {
            // A Windows drive/extended prefix is not an openable path until RootDir.
            Component::Prefix(_) => continue,
            Component::ParentDir | Component::CurDir => return Err(HandoffError::Binding),
            Component::Normal(name) if name.to_string_lossy().contains(':') => {
                return Err(HandoffError::Binding);
            }
            _ => {}
        }
        let metadata = fs::symlink_metadata(&cursor).map_err(|_| HandoffError::Binding)?;
        if metadata.file_type().is_symlink() {
            return Err(HandoffError::Binding);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes()
                & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                != 0
            {
                return Err(HandoffError::Binding);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer as _, SigningKey};
    use pipit_core::external_tools::ToolId;

    fn installed() -> (tempfile::TempDir, PathBuf, String) {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("putty");
        fs::create_dir(&directory).unwrap();
        let executable = directory.join("pipit-putty.exe");
        fs::write(&executable, b"signed-native-fixture").unwrap();
        let app = root.path().join("pipit-term.exe");
        fs::write(&app, b"bound-app-fixture").unwrap();
        let manifest = PluginManifest {
            format_version: 1,
            tool_id: ToolId::Putty,
            version: "1.0.0".into(),
            purpose: ToolId::Putty.protocol(),
            platform: "windows".into(),
            architecture: std::env::consts::ARCH.into(),
            app_version_range: ">=0.1.0, <0.2.0".into(),
            communication_version: TOOL_COMMUNICATION_VERSION,
            executable: "pipit-putty.exe".into(),
            sha256: hex::encode(Sha256::digest(b"signed-native-fixture")),
        };
        let manifest = serde_json::to_vec(&manifest).unwrap();
        let key = SigningKey::from_bytes(&[11; 32]);
        let mut signed = MANIFEST_DOMAIN.to_vec();
        signed.extend_from_slice(&manifest);
        fs::write(directory.join("manifest.json"), manifest).unwrap();
        fs::write(
            directory.join("manifest.sig"),
            STANDARD.encode(key.sign(&signed).to_bytes()),
        )
        .unwrap();
        let binding = PluginBinding {
            schema_version: 1,
            app_path: fs::canonicalize(app).unwrap(),
            installation_id: Uuid::new_v4(),
            app_version: "0.1.1".into(),
        };
        fs::write(
            directory.join("binding.json"),
            serde_json::to_vec(&binding).unwrap(),
        )
        .unwrap();
        (
            root,
            executable,
            STANDARD.encode(key.verifying_key().as_bytes()),
        )
    }

    #[test]
    fn launcher_accepts_an_explicitly_signed_binding_with_canonical_windows_paths() {
        let (_root, executable, key) = installed();
        let verified = read_binding_with_key(&executable, &key).unwrap();
        assert_eq!(verified.manifest.tool_id, ToolId::Putty);
        assert!(verified.binding.app_path.is_absolute());
        assert_eq!(
            verified.executable_path,
            fs::canonicalize(executable).unwrap()
        );
        ensure_plain_path(&verified.binding.app_path).unwrap();
    }

    #[test]
    fn launcher_rechecks_the_signature_and_executable_after_installation() {
        let (_root, executable, key) = installed();
        let other = SigningKey::from_bytes(&[12; 32]);
        assert!(matches!(
            read_binding_with_key(
                &executable,
                &STANDARD.encode(other.verifying_key().as_bytes())
            ),
            Err(HandoffError::UntrustedPlugin)
        ));
        fs::write(&executable, b"tampered-native-fixture").unwrap();
        assert!(matches!(
            read_binding_with_key(&executable, &key),
            Err(HandoffError::UntrustedPlugin)
        ));
    }

    #[test]
    fn launcher_rejects_ads_and_parent_traversal_before_file_access() {
        let (_root, executable, _key) = installed();
        let directory = executable.parent().unwrap();
        assert!(ensure_plain_path(&directory.join("pipit-putty.exe:hidden")).is_err());
        assert!(
            ensure_plain_path(&directory.join("..").join("putty").join("pipit-putty.exe")).is_err()
        );
    }
}
