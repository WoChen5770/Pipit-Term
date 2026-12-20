use serde::{Deserialize, Serialize};

use crate::{
    AuthMethod, HostGroup, HostProfile, ProtocolConfig, SnippetRecord, SshHostConfig,
    SshProxyConfig,
};

const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortableBundle {
    version: u32,
    pub groups: Vec<HostGroup>,
    pub hosts: Vec<PortableHost>,
    pub snippets: Vec<SnippetRecord>,
    #[serde(default)]
    pub snippet_folders: Vec<crate::SnippetFolder>,
    #[serde(default)]
    pub notes: Vec<crate::NoteRecord>,
    #[serde(default)]
    pub note_folders: Vec<crate::NoteFolder>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortableHost {
    pub profile: HostProfile,
    pub authentication_required: bool,
}

impl PortableBundle {
    pub fn new(
        groups: Vec<HostGroup>,
        hosts: Vec<HostProfile>,
        snippets: Vec<SnippetRecord>,
    ) -> Self {
        Self {
            version: VERSION,
            groups,
            hosts: hosts
                .into_iter()
                .map(|mut profile| {
                    let authentication_required = remove_credentials(&mut profile.protocol);
                    PortableHost {
                        profile,
                        authentication_required,
                    }
                })
                .collect(),
            snippets,
            snippet_folders: Vec::new(),
            notes: Vec::new(),
            note_folders: Vec::new(),
        }
    }

    pub fn with_libraries(
        mut self,
        snippet_folders: Vec<crate::SnippetFolder>,
        notes: Vec<crate::NoteRecord>,
        note_folders: Vec<crate::NoteFolder>,
    ) -> Self {
        self.snippet_folders = snippet_folders;
        self.notes = notes;
        self.note_folders = note_folders;
        self
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        const MAX_PORTABLE_BYTES: usize = 16 * 1024 * 1024;
        const MAX_PORTABLE_RECORDS: usize = 10_000;
        if bytes.len() > MAX_PORTABLE_BYTES {
            return Err("portable configuration exceeds 16 MiB limit".to_string());
        }
        let mut file: Self = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        if file.version != VERSION {
            return Err(format!(
                "unsupported portable configuration version {}",
                file.version
            ));
        }
        if file.groups.len() > MAX_PORTABLE_RECORDS
            || file.hosts.len() > MAX_PORTABLE_RECORDS
            || file.snippets.len() > MAX_PORTABLE_RECORDS
            || file.snippet_folders.len() > MAX_PORTABLE_RECORDS
            || file.notes.len() > MAX_PORTABLE_RECORDS
            || file.note_folders.len() > MAX_PORTABLE_RECORDS
        {
            return Err(format!(
                "portable configuration exceeds {MAX_PORTABLE_RECORDS} records per collection"
            ));
        }
        for host in &mut file.hosts {
            if let ProtocolConfig::Adb(config) = &host.profile.protocol
                && !config.target.is_valid()
            {
                return Err("portable configuration contains an invalid ADB target".into());
            }
            host.authentication_required |= remove_credentials(&mut host.profile.protocol);
        }
        Ok(file)
    }
}

fn remove_credentials(protocol: &mut ProtocolConfig) -> bool {
    match protocol {
        ProtocolConfig::Ssh(config) => strip_ssh(config),
        ProtocolConfig::Mosh(config) => strip_ssh(&mut config.ssh),
        ProtocolConfig::Rdp(config) => {
            config.password = None;
            true
        }
        ProtocolConfig::Vnc(config) => config.password.take().is_some(),
        ProtocolConfig::Serial(_) | ProtocolConfig::Telnet(_) => false,
        ProtocolConfig::Adb(_) => true,
    }
}

fn strip_ssh(config: &mut SshHostConfig) -> bool {
    config.auth = AuthMethod::Prompt;
    config.totp = None;
    if let Some(
        SshProxyConfig::HttpConnect { password, .. } | SshProxyConfig::Socks5 { password, .. },
    ) = &mut config.proxy
    {
        *password = None;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        HostAppearance, ProxyJumpSpec, SecretText, SnippetExecutionMode, TotpConfig,
        VaultRecordMeta,
    };
    use uuid::Uuid;

    #[test]
    fn current_portable_libraries_preserve_shortcuts_folders_and_note_associations() {
        let folder = crate::SnippetFolder {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: "Ops".into(),
            parent_id: None,
        };
        let notebook = crate::NoteFolder {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: "Notes".into(),
            parent_id: None,
        };
        let mut snippet = SnippetRecord::new("Inspect", "  echo {{service:ssh}}\r\necho next");
        snippet.folder_id = Some(folder.meta.id);
        snippet.trigger = Some("inspect".into());
        snippet.favorite = true;
        snippet.tags = vec!["ops".into()];
        snippet.send_line_by_line = true;
        snippet.description = Some("description".into());
        snippet.usage_notes = Some("instructions".into());
        snippet.language = Some("bash".into());
        let note = crate::NoteRecord {
            meta: VaultRecordMeta::new(Uuid::nil()),
            title: "Runbook".into(),
            folder_id: Some(notebook.meta.id),
            tags: vec!["pin".into()],
            linked_host_ids: vec![Uuid::new_v4(), Uuid::new_v4()],
            body_markdown: SecretText::new("# Runbook\n\n```sh\n  echo ok\n```\n"),
        };
        let bundle = PortableBundle::new(Vec::new(), Vec::new(), vec![snippet.clone()])
            .with_libraries(vec![folder], vec![note], vec![notebook]);
        let bytes = serde_json::to_vec(&bundle).unwrap();
        assert_eq!(PortableBundle::decode(&bytes).unwrap(), bundle);
        let mut old = serde_json::to_value(&bundle).unwrap();
        for field in ["snippet_folders", "notes", "note_folders"] {
            old.as_object_mut().unwrap().remove(field);
        }
        let legacy: PortableBundle =
            PortableBundle::decode(&serde_json::to_vec(&old).unwrap()).unwrap();
        assert!(legacy.notes.is_empty());
        assert_eq!(legacy.snippets, [snippet]);
    }

    #[test]
    fn an_older_client_rewrite_retains_content_but_loses_fields_it_does_not_know() {
        #[derive(Serialize, Deserialize)]
        struct OldSnippet {
            meta: VaultRecordMeta,
            name: String,
            group: Option<String>,
            tags: Vec<String>,
            body: String,
            mode: SnippetExecutionMode,
            folder_id: Option<Uuid>,
            favorite: bool,
            applicable_host_ids: Vec<Uuid>,
        }
        let mut new = SnippetRecord::new("Original", "echo {{name:world}}");
        new.trigger = Some("hello".into());
        new.send_line_by_line = true;
        new.description = Some("new metadata".into());
        new.favorite = true;
        new.folder_id = Some(Uuid::new_v4());
        new.applicable_host_ids = vec![Uuid::new_v4()];
        let old: OldSnippet = serde_json::from_value(serde_json::to_value(&new).unwrap()).unwrap();
        let rewritten: SnippetRecord =
            serde_json::from_value(serde_json::to_value(old).unwrap()).unwrap();
        assert_eq!(rewritten.body, new.body);
        assert_eq!(rewritten.folder_id, new.folder_id);
        assert_eq!(rewritten.applicable_host_ids, new.applicable_host_ids);
        assert!(rewritten.favorite);
        assert!(rewritten.trigger.is_none());
        assert!(!rewritten.send_line_by_line);
        assert!(rewritten.description.is_none());
    }

    #[test]
    fn preserves_groups_jump_ids_and_snippet_templates_without_authentication_material() {
        let device = Uuid::new_v4();
        let parent = HostGroup {
            meta: VaultRecordMeta::new(device),
            name: "Parent".into(),
            parent_id: None,
            sort_order: 0,
        };
        let child = HostGroup {
            meta: VaultRecordMeta::new(device),
            name: "Nested".into(),
            parent_id: Some(parent.meta.id),
            sort_order: 0,
        };
        let mut bastion = SshHostConfig::new("relay.example.invalid", 22, "relay");
        bastion.auth = AuthMethod::Password {
            password: SecretText::new("mock-bastion-password"),
        };
        let bastion = HostProfile {
            meta: VaultRecordMeta::new(device),
            name: "Bastion".into(),
            group_id: Some(parent.meta.id),
            tags: Vec::new(),
            protocol: ProtocolConfig::Ssh(bastion),
            notes: None,
            appearance: HostAppearance::default(),
        };
        let mut target = SshHostConfig::new("example.invalid", 2222, "tester");
        target.auth = AuthMethod::PrivateKeyFile {
            path: "/test/fake-private-key".into(),
            passphrase: Some(SecretText::new("mock-passphrase")),
        };
        target.totp = Some(TotpConfig {
            secret: SecretText::new("mock-totp"),
            digits: 6,
            step_secs: 30,
        });
        target
            .proxy_jump
            .push(ProxyJumpSpec::HostId(bastion.meta.id));
        target.proxy = Some(SshProxyConfig::Socks5 {
            host: "proxy.example.invalid".into(),
            port: 1080,
            username: Some("guest".into()),
            password: Some(SecretText::new("mock-proxy-password")),
        });
        let target = HostProfile {
            meta: VaultRecordMeta::new(device),
            name: "Target".into(),
            group_id: Some(child.meta.id),
            tags: vec!["test".into()],
            protocol: ProtocolConfig::Ssh(target),
            notes: Some("Test fixture".into()),
            appearance: HostAppearance::default(),
        };
        let body = "printf '%s' '{{environment:staging}}'".to_owned();
        let snippet = SnippetRecord {
            meta: VaultRecordMeta::new(device),
            name: "Print".into(),
            group: None,
            tags: Vec::new(),
            body: body.clone(),
            mode: SnippetExecutionMode::Insert,
            folder_id: None,
            favorite: false,
            applicable_host_ids: Vec::new(),
            trigger: None,
            send_line_by_line: false,
            description: None,
            usage_notes: None,
            language: None,
        };
        let bundle = PortableBundle::new(
            vec![parent.clone(), child.clone()],
            vec![bastion.clone(), target],
            vec![snippet],
        );
        let document = serde_json::to_string(&bundle).unwrap();
        for value in [
            "mock-bastion-password",
            "/test/fake-private-key",
            "mock-passphrase",
            "mock-proxy-password",
            "mock-totp",
        ] {
            assert!(!document.contains(value));
        }
        let preview = PortableBundle::decode(document.as_bytes()).unwrap();
        assert_eq!(preview.groups[1].parent_id, Some(parent.meta.id));
        assert_eq!(preview.hosts[1].profile.group_id, Some(child.meta.id));
        assert!(
            preview
                .hosts
                .iter()
                .all(|host| host.authentication_required)
        );
        let ssh = preview.hosts[1].profile.try_ssh_config().unwrap();
        assert_eq!(ssh.proxy_jump, [ProxyJumpSpec::HostId(bastion.meta.id)]);
        assert_eq!(preview.snippets[0].body, body);
        assert_eq!(
            preview.snippets[0].parameters(),
            [("environment".into(), Some("staging".into()))]
        );
    }
}
