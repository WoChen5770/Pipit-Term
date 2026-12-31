use std::collections::{BTreeMap, BTreeSet, HashMap};

use pipit_core::{HostGroup, VaultRecordKind, VaultRecordMeta, now_ms};
use pipit_vault::VaultSyncSnapshot;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictPolicy {
    #[default]
    Report,
    LastWriteWins,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Local,
    Remote,
    Both,
}

pub type Decisions = HashMap<(VaultRecordKind, Uuid), Resolution>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDiff {
    pub name: String,
    pub local: String,
    pub remote: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncConflict {
    pub id: Uuid,
    pub kind: VaultRecordKind,
    pub label: String,
    pub local_updated_at_ms: i64,
    pub remote_updated_at_ms: i64,
    pub local_revision: u64,
    pub remote_revision: u64,
    pub fields: Vec<FieldDiff>,
}

#[derive(Debug, Clone)]
pub struct MergeOutcome {
    pub merged: VaultSyncSnapshot,
    pub conflicts: Vec<SyncConflict>,
    pub changed_vs_remote: bool,
    pub changed_vs_local: bool,
}

pub struct ThreeWayMerger;

impl ThreeWayMerger {
    pub fn merge(
        base: &VaultSyncSnapshot,
        local: &VaultSyncSnapshot,
        remote: &VaultSyncSnapshot,
        policy: ConflictPolicy,
    ) -> MergeOutcome {
        Self::resolve(base, local, remote, policy, &Decisions::new())
    }

    pub fn resolve(
        base: &VaultSyncSnapshot,
        local: &VaultSyncSnapshot,
        remote: &VaultSyncSnapshot,
        policy: ConflictPolicy,
        decisions: &Decisions,
    ) -> MergeOutcome {
        let mut conflicts = Vec::new();
        let mut resolved_order_groups = BTreeSet::new();
        macro_rules! records {
            ($field:ident, $kind:ident, $ty:ty, $label:expr) => {
                merge_map(
                    &base.$field,
                    &local.$field,
                    &remote.$field,
                    VaultRecordKind::$kind,
                    policy,
                    decisions,
                    |record: &$ty| &record.meta,
                    $label,
                    &mut conflicts,
                    &mut resolved_order_groups,
                )
            };
        }
        let ai_providers = merge_simple_map(
            &base.ai_providers,
            &local.ai_providers,
            &remote.ai_providers,
        );
        let mut ai_active_provider = merge_optional(
            &base.ai_active_provider,
            &local.ai_active_provider,
            &remote.ai_active_provider,
        );
        if ai_active_provider.is_some_and(|id| !ai_providers.contains_key(&id)) {
            ai_active_provider = ai_providers.keys().next().copied();
        }
        let ai_secrets = merge_simple_map(&base.ai_secrets, &local.ai_secrets, &remote.ai_secrets);
        let mcp_fixed_token = merge_optional(
            &base.mcp_fixed_token,
            &local.mcp_fixed_token,
            &remote.mcp_fixed_token,
        );
        let host_manual_order = merge_value(
            &base.host_manual_order,
            &local.host_manual_order,
            &remote.host_manual_order,
        );
        let mut merged = VaultSyncSnapshot {
            groups: records!(groups, Group, pipit_core::HostGroup, |g| g.name.clone()),
            hosts: records!(hosts, Host, pipit_core::HostProfile, |h| h.name.clone()),
            host_manual_order,
            credentials: records!(credentials, Credential, pipit_core::CredentialRecord, |c| c
                .name
                .clone()),
            known_hosts: records!(
                known_hosts,
                KnownHost,
                pipit_core::KnownHostRecord,
                |k| format!("{}:{}", k.host, k.port)
            ),
            tunnels: records!(tunnels, Tunnel, pipit_core::TunnelRule, |t| t.name.clone()),
            snippets: records!(snippets, Snippet, pipit_core::SnippetRecord, |s| s
                .name
                .clone()),
            snippet_folders: records!(
                snippet_folders,
                SnippetFolder,
                pipit_core::SnippetFolder,
                |f| f.name.clone()
            ),
            notes: records!(notes, Note, pipit_core::NoteRecord, |n| n.title.clone()),
            note_folders: records!(note_folders, NoteFolder, pipit_core::NoteFolder, |f| f
                .name
                .clone()),
            ai_providers,
            ai_active_provider,
            ai_secrets,
            mcp_fixed_token,
        };
        resolve_conflicted_group_orders(
            &mut merged.groups,
            &base.groups,
            &local.groups,
            &remote.groups,
            &resolved_order_groups,
        );
        MergeOutcome {
            changed_vs_remote: merged != *remote,
            changed_vs_local: merged != *local,
            merged,
            conflicts,
        }
    }
}

fn merge_simple_map<K: Ord + Clone, V: Clone + PartialEq>(
    base: &BTreeMap<K, V>,
    local: &BTreeMap<K, V>,
    remote: &BTreeMap<K, V>,
) -> BTreeMap<K, V> {
    let keys: BTreeSet<&K> = base
        .keys()
        .chain(local.keys())
        .chain(remote.keys())
        .collect();
    let mut merged = BTreeMap::new();
    for key in keys {
        let before = base.get(key);
        let mine = local.get(key);
        let theirs = remote.get(key);
        let chosen = if mine == theirs {
            mine
        } else if mine == before {
            theirs
        } else if theirs == before {
            mine
        } else {
            // Secret/provider maps carry no per-entry revision metadata. If both
            // sides changed the same entry, keep the local value deterministically.
            mine
        };
        if let Some(value) = chosen {
            merged.insert(key.clone(), value.clone());
        }
    }
    merged
}

fn merge_optional<V: Clone + PartialEq>(
    base: &Option<V>,
    local: &Option<V>,
    remote: &Option<V>,
) -> Option<V> {
    merge_value(base, local, remote)
}

fn merge_value<V: Clone + PartialEq>(base: &V, local: &V, remote: &V) -> V {
    if local == remote {
        local.clone()
    } else if local == base {
        remote.clone()
    } else if remote == base {
        local.clone()
    } else {
        // Settings-level values carry no per-entry revision metadata. If both
        // sides changed the same value, keep the local value deterministically.
        local.clone()
    }
}

#[allow(clippy::too_many_arguments)]
fn merge_map<T: Clone + PartialEq + Serialize + DeserializeOwned>(
    base: &HashMap<Uuid, T>,
    local: &HashMap<Uuid, T>,
    remote: &HashMap<Uuid, T>,
    kind: VaultRecordKind,
    policy: ConflictPolicy,
    choices: &Decisions,
    get_meta: impl Fn(&T) -> &VaultRecordMeta,
    label: impl Fn(&T) -> String,
    conflicts: &mut Vec<SyncConflict>,
    resolved_orders: &mut BTreeSet<Uuid>,
) -> HashMap<Uuid, T> {
    let ids: BTreeSet<_> = base
        .keys()
        .chain(local.keys())
        .chain(remote.keys())
        .copied()
        .collect();
    let mut result = HashMap::new();
    for id in ids {
        let b = base.get(&id);
        let l = local.get(&id);
        let r = remote.get(&id);
        let simple = match (b, l, r) {
            (_, Some(l), Some(r)) if l == r => Some(l),
            (Some(b), Some(l), Some(r)) if b == l => Some(r),
            (Some(b), Some(l), Some(r)) if b == r => Some(l),
            (_, Some(one), None) | (_, None, Some(one)) => Some(one),
            _ => None,
        };
        if let Some(record) = simple {
            result.insert(id, record.clone());
            continue;
        }
        let (Some(l), Some(r)) = (l, r) else {
            continue;
        };
        let lm = get_meta(l);
        let rm = get_meta(r);
        let preferred = if lm.updated_at_ms >= rm.updated_at_ms {
            Resolution::Local
        } else {
            Resolution::Remote
        };
        if lm.is_deleted() && rm.is_deleted() {
            result.insert(
                id,
                if preferred == Resolution::Local {
                    l.clone()
                } else {
                    r.clone()
                },
            );
            continue;
        }
        let decision = choices
            .get(&(kind, id))
            .copied()
            .filter(|choice| {
                *choice != Resolution::Both
                    || (matches!(kind, VaultRecordKind::Note | VaultRecordKind::Snippet)
                        && !lm.is_deleted()
                        && !rm.is_deleted())
            })
            .or_else(|| (policy == ConflictPolicy::LastWriteWins).then_some(preferred));
        let order_choice = (kind == VaultRecordKind::Group)
            .then(|| decision.unwrap_or_else(|| newer_record_side(lm, rm)));
        let mut order_resolved = false;
        let mut lv = serde_json::to_value(l).unwrap_or_default();
        let mut rv = serde_json::to_value(r).unwrap_or_default();
        let mut bv = b
            .and_then(|value| serde_json::to_value(value).ok())
            .unwrap_or_default();
        for record in [&mut lv, &mut rv, &mut bv] {
            if let Some(fields) = record.as_object_mut() {
                fields.remove("meta");
            }
        }
        let mut fields = Vec::new();
        let mut next = if lm.is_deleted() != rm.is_deleted() {
            fields.push(FieldDiff {
                name: "deleted".into(),
                local: lm.is_deleted().to_string(),
                remote: rm.is_deleted().to_string(),
            });
            if decision == Some(Resolution::Remote) {
                rv.clone()
            } else {
                lv.clone()
            }
        } else if b.is_none() && lv != rv {
            // Independent creation with the same UUID cannot merge unrelated records.
            diff(
                None,
                Some(&lv),
                Some(&rv),
                "",
                kind,
                decision.unwrap_or(Resolution::Local),
                order_choice,
                &mut order_resolved,
                &mut fields,
            )
            .unwrap_or_default()
        } else {
            diff(
                Some(&bv),
                Some(&lv),
                Some(&rv),
                "",
                kind,
                decision.unwrap_or(Resolution::Local),
                order_choice,
                &mut order_resolved,
                &mut fields,
            )
            .unwrap_or_default()
        };
        if order_resolved {
            resolved_orders.insert(id);
        }
        if fields.is_empty() && lv == rv {
            result.insert(
                id,
                if preferred == Resolution::Local {
                    l.clone()
                } else {
                    r.clone()
                },
            );
            continue;
        }
        if !fields.is_empty() && decision.is_none() {
            conflicts.push(SyncConflict {
                id,
                kind,
                label: label(l),
                local_updated_at_ms: lm.updated_at_ms,
                remote_updated_at_ms: rm.updated_at_ms,
                local_revision: lm.revision,
                remote_revision: rm.revision,
                fields,
            });
            result.insert(id, l.clone());
            continue;
        }
        let mut meta = if decision == Some(Resolution::Remote) {
            rm.clone()
        } else {
            lm.clone()
        };
        meta.revision = lm.revision.max(rm.revision).saturating_add(1);
        meta.updated_at_ms = now_ms();
        meta.device_id = lm.device_id;
        if let Some(record) = next.as_object_mut() {
            record.insert("meta".into(), json!(meta));
        }
        let merged = serde_json::from_value(next).unwrap_or_else(|_| {
            if decision == Some(Resolution::Remote) {
                r.clone()
            } else {
                l.clone()
            }
        });
        result.insert(id, merged);

        if decision == Some(Resolution::Both) {
            let mut duplicate = serde_json::to_value(r).unwrap_or_default();
            let mut duplicate_meta = VaultRecordMeta::new(lm.device_id);
            duplicate_meta.updated_at_ms = meta.updated_at_ms;
            duplicate["meta"] = json!(duplicate_meta);
            let title = if kind == VaultRecordKind::Note {
                "title"
            } else {
                "name"
            };
            duplicate[title] = json!(cloud_copy_label(&label(r)));
            if let Ok(record) = serde_json::from_value(duplicate) {
                result.insert(duplicate_meta.id, record);
            }
        }
    }
    result
}

fn diff(
    base: Option<&Value>,
    local: Option<&Value>,
    remote: Option<&Value>,
    name: &str,
    kind: VaultRecordKind,
    choice: Resolution,
    order_choice: Option<Resolution>,
    order_conflict: &mut bool,
    out: &mut Vec<FieldDiff>,
) -> Option<Value> {
    if local == remote || base == remote {
        return local.cloned();
    }
    if base == local {
        return remote.cloned();
    }
    if let (Some(l), Some(r)) = (
        local.and_then(Value::as_object),
        remote.and_then(Value::as_object),
    ) {
        let base = base.and_then(Value::as_object);
        let keys: BTreeSet<_> = l.keys().chain(r.keys()).collect();
        let merged = keys
            .into_iter()
            .filter_map(|key| {
                let path = if name.is_empty() {
                    key.clone()
                } else {
                    format!("{name}.{key}")
                };
                diff(
                    base.and_then(|base| base.get(key)),
                    l.get(key),
                    r.get(key),
                    &path,
                    kind,
                    choice,
                    order_choice,
                    order_conflict,
                    out,
                )
                .map(|value| (key.clone(), value))
            })
            .collect();
        return Some(Value::Object(merged));
    }
    if kind == VaultRecordKind::Group && name == "sort_order" && order_choice.is_some() {
        // Group ordering is presentation metadata: resolve concurrent reorders
        // instead of reporting a conflict that blocks synchronization.
        *order_conflict = true;
        return if order_choice == Some(Resolution::Remote) {
            remote.cloned()
        } else {
            local.cloned()
        };
    }
    if out.len() < 100 {
        out.push(FieldDiff {
            name: name.into(),
            local: preview(kind, name, local),
            remote: preview(kind, name, remote),
        });
    }
    if choice == Resolution::Remote {
        remote.cloned()
    } else {
        local.cloned()
    }
}

fn newer_record_side(local: &VaultRecordMeta, remote: &VaultRecordMeta) -> Resolution {
    let key = |meta: &VaultRecordMeta| (meta.updated_at_ms, meta.revision, meta.device_id);
    if key(local) >= key(remote) {
        Resolution::Local
    } else {
        Resolution::Remote
    }
}

fn resolve_conflicted_group_orders(
    merged: &mut HashMap<Uuid, HostGroup>,
    base: &HashMap<Uuid, HostGroup>,
    local: &HashMap<Uuid, HostGroup>,
    remote: &HashMap<Uuid, HostGroup>,
    resolved: &BTreeSet<Uuid>,
) {
    if resolved.is_empty() {
        return;
    }
    let parents: BTreeSet<Option<Uuid>> = resolved
        .iter()
        .filter_map(|id| merged.get(id))
        .filter(|group| !group.meta.is_deleted())
        .map(|group| group.parent_id)
        .collect();
    for parent in parents {
        let local_order = sibling_order(local, parent);
        let remote_order = sibling_order(remote, parent);
        let local_key = (reorder_rank(local, base, parent), &local_order);
        let remote_key = (reorder_rank(remote, base, parent), &remote_order);
        let winner = if local_key >= remote_key {
            &local_order
        } else {
            &remote_order
        };
        let mut ordered: Vec<Uuid> = winner
            .iter()
            .copied()
            .filter(|id| {
                merged
                    .get(id)
                    .is_some_and(|group| !group.meta.is_deleted() && group.parent_id == parent)
            })
            .collect();
        let mut remaining: Vec<&HostGroup> = merged
            .values()
            .filter(|group| {
                !group.meta.is_deleted()
                    && group.parent_id == parent
                    && !ordered.contains(&group.meta.id)
            })
            .collect();
        remaining.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.meta.id.cmp(&b.meta.id))
        });
        ordered.extend(remaining.into_iter().map(|group| group.meta.id));
        for (position, id) in ordered.into_iter().enumerate() {
            if let Some(group) = merged.get_mut(&id) {
                group.sort_order = position as i32;
            }
        }
    }
}

fn sibling_order(groups: &HashMap<Uuid, HostGroup>, parent: Option<Uuid>) -> Vec<Uuid> {
    let mut siblings: Vec<&HostGroup> = groups
        .values()
        .filter(|group| !group.meta.is_deleted() && group.parent_id == parent)
        .collect();
    siblings.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.meta.id.cmp(&b.meta.id))
    });
    siblings.into_iter().map(|group| group.meta.id).collect()
}

fn reorder_rank(
    groups: &HashMap<Uuid, HostGroup>,
    base: &HashMap<Uuid, HostGroup>,
    parent: Option<Uuid>,
) -> Option<(i64, u64, Uuid)> {
    groups
        .values()
        .filter(|group| !group.meta.is_deleted() && group.parent_id == parent)
        .filter_map(|group| {
            let before = base.get(&group.meta.id)?;
            if before.meta.is_deleted()
                || (before.parent_id == group.parent_id && before.sort_order == group.sort_order)
            {
                return None;
            }
            Some((
                group.meta.updated_at_ms,
                group.meta.revision,
                group.meta.device_id,
            ))
        })
        .max()
}

fn cloud_copy_label(base: &str) -> String {
    const SUFFIX: &str = " (cloud copy)";
    const MAX_TITLE_BYTES: usize = 200;
    let max_prefix = MAX_TITLE_BYTES.saturating_sub(SUFFIX.len());
    let mut end = 0;
    for (idx, ch) in base.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_prefix {
            break;
        }
        end = next;
    }
    let prefix = base[..end].trim_end();
    format!("{prefix}{SUFFIX}")
}

fn preview(kind: VaultRecordKind, name: &str, field: Option<&Value>) -> String {
    let Some(field) = field else {
        return "—".into();
    };
    let key = name.rsplit('.').next().unwrap_or(name);
    let visible = match kind {
        VaultRecordKind::Note => matches!(
            key,
            "title" | "body_markdown" | "tags" | "linked_host_ids" | "folder_id"
        ),
        VaultRecordKind::Host => matches!(
            key,
            "name" | "notes" | "host" | "hostname" | "port" | "username" | "tags" | "group_id"
        ),
        _ => matches!(key, "name" | "host" | "port" | "parent_id"),
    };
    if !visible || name.contains(".auth.") {
        return "[protected]".into();
    }
    field
        .as_str()
        .map_or_else(|| field.to_string(), str::to_owned)
        .chars()
        .take(6000)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pipit_core::{NoteRecord, SecretText};

    #[test]
    fn independent_devices_keep_both_bodies_and_disable_a_colliding_trigger() {
        use pipit_core::{SnippetRecord, SnippetTriggerIndex};
        let base = VaultSyncSnapshot::default();
        let mut local = base.clone();
        let mut remote = base.clone();
        let mut left = SnippetRecord::new("Local", "echo local\n  echo second");
        left.trigger = Some("sout".into());
        left.send_line_by_line = true;
        left.description = Some("local description".into());
        left.usage_notes = Some("local notes".into());
        left.language = Some("bash".into());
        let mut right = SnippetRecord::new("Remote", "System.out.println()");
        right.trigger = Some("sout".into());
        local.snippets.insert(left.meta.id, left.clone());
        remote.snippets.insert(right.meta.id, right.clone());
        let outcome = ThreeWayMerger::merge(&base, &local, &remote, ConflictPolicy::Report);
        assert!(outcome.conflicts.is_empty());
        let json = serde_json::to_vec(&outcome.merged).unwrap();
        let restored: VaultSyncSnapshot = serde_json::from_slice(&json).unwrap();
        assert_eq!(restored.snippets[&left.meta.id], left);
        assert_eq!(restored.snippets[&right.meta.id], right);
        let index = SnippetTriggerIndex::build(1, restored.snippets.values());
        assert_eq!(index.ambiguous_triggers(), ["sout"]);
        assert!(index.get("sout").is_none());
    }

    #[test]
    fn merges_nested_snippet_folders_and_host_labels() {
        use pipit_core::{SnippetExecutionMode, SnippetFolder, SnippetRecord};
        let base = VaultSyncSnapshot::default();
        let mut local = base.clone();
        let mut remote = base.clone();
        let parent = SnippetFolder {
            meta: VaultRecordMeta::new(Uuid::new_v4()),
            name: "Ops".into(),
            parent_id: None,
        };
        let child = SnippetFolder {
            meta: VaultRecordMeta::new(Uuid::new_v4()),
            name: "Logs".into(),
            parent_id: Some(parent.meta.id),
        };
        let snippet = SnippetRecord {
            meta: VaultRecordMeta::new(Uuid::new_v4()),
            name: "Logs".into(),
            group: None,
            tags: Vec::new(),
            body: "tail -f /var/log/syslog".into(),
            mode: SnippetExecutionMode::Insert,
            folder_id: Some(child.meta.id),
            favorite: true,
            applicable_host_ids: vec![Uuid::new_v4()],
            trigger: None,
            send_line_by_line: false,
            description: None,
            usage_notes: None,
            language: None,
        };
        local.snippet_folders.insert(parent.meta.id, parent.clone());
        local.snippet_folders.insert(child.meta.id, child.clone());
        remote.snippets.insert(snippet.meta.id, snippet.clone());
        let merged = ThreeWayMerger::merge(&base, &local, &remote, ConflictPolicy::Report);
        assert!(merged.conflicts.is_empty());
        assert_eq!(
            merged.merged.snippet_folders[&child.meta.id].parent_id,
            Some(parent.meta.id)
        );
        assert_eq!(merged.merged.snippets[&snippet.meta.id], snippet);
    }

    #[test]
    fn adb_target_and_metadata_merge_without_losing_the_protocol() {
        let profile = pipit_core::HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: "Phone".into(),
            group_id: None,
            tags: Vec::new(),
            notes: None,
            appearance: Default::default(),
            protocol: pipit_core::ProtocolConfig::Adb(
                pipit_core::AdbConfig::parse("adb tcp:192.0.2.1:37123").unwrap(),
            ),
        };
        let mut base = VaultSyncSnapshot::default();
        base.hosts.insert(profile.meta.id, profile.clone());
        let mut local = base.clone();
        let mut remote = base.clone();
        local
            .hosts
            .get_mut(&profile.meta.id)
            .unwrap()
            .tags
            .push("android".into());
        remote.hosts.get_mut(&profile.meta.id).unwrap().protocol = pipit_core::ProtocolConfig::Adb(
            pipit_core::AdbConfig::parse("adb tcp:192.0.2.1:44643").unwrap(),
        );
        let merged = ThreeWayMerger::merge(&base, &local, &remote, ConflictPolicy::Report);
        assert!(merged.conflicts.is_empty());
        let result = &merged.merged.hosts[&profile.meta.id];
        assert_eq!(result.tags, ["android"]);
        assert_eq!(result.connection_address(), "192.0.2.1:44643");
        assert_eq!(result.protocol.protocol_label(), "ADB");
    }

    #[test]
    fn note_fields_merge_independently_and_keep_both_preserves_remote_text() {
        let note = NoteRecord {
            meta: VaultRecordMeta::new(Uuid::new_v4()),
            title: "note".into(),
            folder_id: None,
            tags: vec![],
            linked_host_ids: vec![],
            body_markdown: SecretText::new("base"),
        };
        let id = note.meta.id;
        let mut base = VaultSyncSnapshot::default();
        base.notes.insert(id, note);
        let mut local = base.clone();
        let mut remote = base.clone();
        local.notes.get_mut(&id).unwrap().tags = vec!["qa".into()];
        remote.notes.get_mut(&id).unwrap().body_markdown = SecretText::new("remote");
        let merged = ThreeWayMerger::merge(&base, &local, &remote, ConflictPolicy::Report);
        assert!(merged.conflicts.is_empty());
        assert_eq!(merged.merged.notes[&id].tags, ["qa"]);
        assert_eq!(merged.merged.notes[&id].body_markdown.expose(), "remote");

        local.notes.get_mut(&id).unwrap().body_markdown = SecretText::new("local");
        let product = ThreeWayMerger::merge(&base, &local, &remote, ConflictPolicy::Report);
        assert_eq!(product.conflicts[0].fields[0].remote, "remote");
        let resolution = Decisions::from([((VaultRecordKind::Note, id), Resolution::Both)]);
        let merged =
            ThreeWayMerger::resolve(&base, &local, &remote, ConflictPolicy::Report, &resolution);
        assert!(merged.conflicts.is_empty());
        assert_eq!(merged.merged.notes.len(), 2);
        assert!(
            merged
                .merged
                .notes
                .values()
                .any(|record| record.body_markdown.expose() == "remote" && record.meta.id != id)
        );
    }

    #[test]
    fn host_manual_order_merges_changed_side_and_prefers_local_on_concurrent_change() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let c = Uuid::new_v4();
        let base = VaultSyncSnapshot::default();

        let mut local = base.clone();
        local.host_manual_order = vec![b, a];
        let merged = ThreeWayMerger::merge(&base, &local, &base, ConflictPolicy::Report);
        assert_eq!(merged.merged.host_manual_order, vec![b, a]);
        assert!(merged.changed_vs_remote);
        assert!(!merged.changed_vs_local);

        let mut remote = base.clone();
        remote.host_manual_order = vec![b, a];
        let merged = ThreeWayMerger::merge(&base, &base, &remote, ConflictPolicy::Report);
        assert_eq!(merged.merged.host_manual_order, vec![b, a]);
        assert!(!merged.changed_vs_remote);
        assert!(merged.changed_vs_local);

        let mut base = base;
        base.host_manual_order = vec![a, b];
        let mut local = base.clone();
        local.host_manual_order = vec![b, a];
        let mut remote = base.clone();
        remote.host_manual_order = vec![a, c, b];
        let merged = ThreeWayMerger::merge(&base, &local, &remote, ConflictPolicy::Report);
        assert_eq!(merged.merged.host_manual_order, vec![b, a]);
    }

    #[test]
    fn concurrent_group_reorders_resolve_to_the_latest_order_without_conflicts() {
        let device_a = Uuid::new_v4();
        let device_b = Uuid::new_v4();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let c = Uuid::new_v4();
        let build =
            |orders: &[(Uuid, &str, i32)], revision: u64, updated_at_ms: i64, device_id: Uuid| {
                let mut snapshot = VaultSyncSnapshot::default();
                for (id, name, sort_order) in orders {
                    snapshot.groups.insert(
                        *id,
                        HostGroup {
                            meta: VaultRecordMeta {
                                id: *id,
                                revision,
                                updated_at_ms,
                                device_id,
                                deleted_at_ms: None,
                            },
                            name: (*name).into(),
                            parent_id: None,
                            sort_order: *sort_order,
                        },
                    );
                }
                snapshot
            };
        let base = build(&[(a, "A", 0), (b, "B", 1), (c, "C", 2)], 1, 100, device_a);
        let local = build(&[(a, "A", 1), (b, "B", 2), (c, "C", 0)], 2, 200, device_a);
        let remote = build(&[(a, "A", 1), (b, "B", 0), (c, "C", 2)], 2, 300, device_b);

        let merged = ThreeWayMerger::merge(&base, &local, &remote, ConflictPolicy::Report);
        assert!(merged.conflicts.is_empty());
        let mut groups: Vec<&HostGroup> = merged.merged.groups.values().collect();
        groups.sort_by_key(|group| group.sort_order);
        let names: Vec<&str> = groups.iter().map(|group| group.name.as_str()).collect();
        assert_eq!(names, ["B", "A", "C"]);
        let sort_orders: BTreeSet<i32> = groups.iter().map(|group| group.sort_order).collect();
        assert_eq!(sort_orders, BTreeSet::from([0, 1, 2]));

        let swapped = ThreeWayMerger::merge(&base, &remote, &local, ConflictPolicy::Report);
        assert!(swapped.conflicts.is_empty());
        for id in [a, b, c] {
            assert_eq!(
                swapped.merged.groups[&id].sort_order,
                merged.merged.groups[&id].sort_order
            );
        }
    }

    #[test]
    fn overlapping_group_swaps_take_one_whole_order_and_stay_contiguous() {
        let device_a = Uuid::new_v4();
        let device_b = Uuid::new_v4();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let c = Uuid::new_v4();
        let d = Uuid::new_v4();
        let build =
            |orders: &[(Uuid, &str, i32)], revision: u64, updated_at_ms: i64, device_id: Uuid| {
                let mut snapshot = VaultSyncSnapshot::default();
                for (id, name, sort_order) in orders {
                    snapshot.groups.insert(
                        *id,
                        HostGroup {
                            meta: VaultRecordMeta {
                                id: *id,
                                revision,
                                updated_at_ms,
                                device_id,
                                deleted_at_ms: None,
                            },
                            name: (*name).into(),
                            parent_id: None,
                            sort_order: *sort_order,
                        },
                    );
                }
                snapshot
            };
        let base = build(
            &[(a, "A", 0), (b, "B", 1), (c, "C", 2), (d, "D", 3)],
            1,
            100,
            device_a,
        );
        let local = build(
            &[(a, "A", 1), (b, "B", 0), (c, "C", 2), (d, "D", 3)],
            2,
            200,
            device_a,
        );
        let remote = build(
            &[(a, "A", 0), (b, "B", 2), (c, "C", 1), (d, "D", 3)],
            2,
            300,
            device_b,
        );

        let merged = ThreeWayMerger::merge(&base, &local, &remote, ConflictPolicy::Report);
        assert!(merged.conflicts.is_empty());
        let mut groups: Vec<&HostGroup> = merged.merged.groups.values().collect();
        groups.sort_by_key(|group| group.sort_order);
        let names: Vec<&str> = groups.iter().map(|group| group.name.as_str()).collect();
        assert_eq!(names, ["A", "C", "B", "D"]);
        for (position, group) in groups.iter().enumerate() {
            assert_eq!(group.sort_order, position as i32);
        }
    }

    #[test]
    fn group_rename_conflicts_still_report_while_order_is_auto_resolved() {
        let device_a = Uuid::new_v4();
        let device_b = Uuid::new_v4();
        let id = Uuid::new_v4();
        let build =
            |name: &str, sort_order: i32, revision: u64, updated_at_ms: i64, device_id: Uuid| {
                let mut snapshot = VaultSyncSnapshot::default();
                snapshot.groups.insert(
                    id,
                    HostGroup {
                        meta: VaultRecordMeta {
                            id,
                            revision,
                            updated_at_ms,
                            device_id,
                            deleted_at_ms: None,
                        },
                        name: name.into(),
                        parent_id: None,
                        sort_order,
                    },
                );
                snapshot
            };
        let base = build("Ops", 0, 1, 100, device_a);
        let local = build("Ops local", 1, 2, 200, device_a);
        let remote = build("Ops remote", 0, 2, 300, device_b);

        let merged = ThreeWayMerger::merge(&base, &local, &remote, ConflictPolicy::Report);
        assert_eq!(merged.conflicts.len(), 1);
        assert_eq!(merged.conflicts[0].kind, VaultRecordKind::Group);
        let fields: Vec<&str> = merged.conflicts[0]
            .fields
            .iter()
            .map(|field| field.name.as_str())
            .collect();
        assert_eq!(fields, ["name"]);
    }
}
