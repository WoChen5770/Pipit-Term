use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;

use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey};
use rand::RngCore;
use semver::Version;
use sha2::{Digest, Sha256};

use crate::{Artifact, Error, Manifest, PACKAGE_DOMAIN, ReleaseSignature, SignedManifest};

pub fn generate_key(private: &Path, public: &Path) -> Result<(), Error> {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let key = SigningKey::from_bytes(&bytes);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(private)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(STANDARD.encode(key.to_bytes()).as_bytes())?;
    file.sync_all()?;
    std::fs::write(
        public,
        format!("{}\n", STANDARD.encode(key.verifying_key().to_bytes())),
    )?;
    Ok(())
}

pub fn create_manifest(
    key: &str,
    version: &str,
    assets: &Path,
    notes: &str,
    repository: &str,
) -> Result<(), Error> {
    create_manifest_for_key(
        key,
        include_str!("../../../packaging/update-public-key.txt").trim(),
        version,
        assets,
        notes,
        repository,
    )
}

fn create_manifest_for_key(
    key: &str,
    public: &str,
    version: &str,
    assets: &Path,
    notes: &str,
    repository: &str,
) -> Result<(), Error> {
    let version =
        Version::parse(version.trim_start_matches('v')).map_err(|_| Error::InvalidManifest)?;
    let bytes: [u8; 32] = STANDARD
        .decode(key.trim())
        .map_err(|_| Error::Signature)?
        .try_into()
        .map_err(|_| Error::Signature)?;
    let key = SigningKey::from_bytes(&bytes);
    if STANDARD.encode(key.verifying_key().to_bytes()) != public {
        return Err(Error::Signature);
    }
    if repository.split('/').count() != 2
        || !repository
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/-_.".contains(&byte))
    {
        return Err(Error::InvalidSource);
    }
    let mut artifacts = BTreeMap::new();
    let mut add = |target: &str, filename: String| -> Result<(), Error> {
        let path = assets.join(&filename);
        let mut file = std::fs::File::open(&path)?;
        let size = file.metadata()?.len();
        if !(1..=crate::MAX_PACKAGE).contains(&size) {
            return Err(Error::InvalidManifest);
        }
        let mut digest = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
        }
        let digest = digest.finalize();
        let mut proof = PACKAGE_DOMAIN.to_vec();
        proof.extend_from_slice(&digest);
        artifacts.insert(
            target.into(),
            Artifact {
                url: format!("../../download/v{version}/{filename}"),
                size,
                sha256: hex::encode(digest),
                signature: ReleaseSignature::Ed25519(STANDARD.encode(key.sign(&proof).to_bytes())),
            },
        );
        Ok(())
    };
    add(
        "windows-x86_64-installer",
        format!("Pipit-Term-{version}-windows-x86_64-setup.exe"),
    )?;
    add(
        "windows-x86_64-portable",
        format!("Pipit-Term-{version}-windows-x86_64-portable.zip"),
    )?;
    for (filename_arch, target_arch) in [
        ("arm64", "aarch64"),
        ("aarch64", "aarch64"),
        ("x86_64", "x86_64"),
    ] {
        let name = format!("Pipit-Term-{version}-macos-{filename_arch}.dmg");
        if assets.join(&name).is_file() {
            add(&format!("macos-{target_arch}"), name)?;
        }
    }
    if !artifacts
        .keys()
        .any(|target: &String| target.starts_with("macos-"))
    {
        return Err(Error::InvalidManifest);
    }
    let mut notes = notes.to_owned();
    while notes.len() > 32 * 1024 {
        notes.pop();
    }
    let manifest = Manifest {
        version,
        notes,
        artifacts,
    };
    let payload = serde_json::to_vec(&manifest).map_err(|_| Error::InvalidManifest)?;
    let envelope = SignedManifest {
        signature: ReleaseSignature::Ed25519(STANDARD.encode(key.sign(&payload).to_bytes())),
        payload: STANDARD.encode(payload),
    };
    std::fs::write(
        assets.join("update.json"),
        serde_json::to_vec_pretty(&envelope).map_err(|_| Error::InvalidManifest)?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_generator_authenticates_each_package_and_pins_version_urls() {
        let root = tempfile::tempdir().unwrap();
        let key = SigningKey::from_bytes(&[41; 32]);
        let private = STANDARD.encode(key.to_bytes());
        let public = STANDARD.encode(key.verifying_key().to_bytes());
        for suffix in [
            "windows-x86_64-setup.exe",
            "windows-x86_64-portable.zip",
            "macos-arm64.dmg",
        ] {
            std::fs::write(
                root.path().join(format!("Pipit-Term-1.2.3-{suffix}")),
                b"fixture package",
            )
            .unwrap();
        }
        create_manifest_for_key(
            &private,
            &public,
            "1.2.3",
            root.path(),
            "Release notes",
            "owner/repo",
        )
        .unwrap();
        let keys = crate::Keys {
            ed25519: vec![key.verifying_key()],
            minisign: None,
        };
        let manifest = crate::parse_manifest(
            &keys,
            &std::fs::read(root.path().join("update.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest.artifacts.len(), 3);
        let base = reqwest::Url::parse(
            "https://github.com/owner/repo/releases/latest/download/update.json",
        )
        .unwrap();
        for artifact in manifest.artifacts.values() {
            let resolved = base.join(&artifact.url).unwrap();
            assert!(
                resolved
                    .path()
                    .starts_with("/owner/repo/releases/download/v1.2.3/")
            );
            crate::verify_file(
                &keys,
                artifact,
                &root
                    .path()
                    .join(resolved.path_segments().unwrap().next_back().unwrap()),
            )
            .unwrap();
        }
        assert!(matches!(
            create_manifest_for_key(
                &private,
                "wrong key",
                "1.2.3",
                root.path(),
                "",
                "owner/repo"
            ),
            Err(Error::Signature)
        ));
    }
}
