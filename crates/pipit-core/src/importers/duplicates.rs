use std::collections::{BTreeSet, HashMap, HashSet};

use uuid::Uuid;

use super::{DuplicatePolicy, host_has_password};
use crate::{HostProfile, ProtocolConfig};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ImportTarget {
    Existing(Uuid),
    New(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportCandidate {
    pub target: ImportTarget,
    pub label: String,
    revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportAction {
    Add,
    Rename(String),
    Overwrite(ImportCandidate),
    Skip,
    Superseded,
    Conflict,
}

impl ImportAction {
    pub fn writes_host(&self) -> bool {
        matches!(self, Self::Add | Self::Rename(_) | Self::Overwrite(_))
    }
}

/// Each row has a stable destination, including skipped duplicates referenced by other hosts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportPlan {
    pub actions: Vec<ImportAction>,
    pub targets: Vec<Option<ImportTarget>>,
    pub conflict: Option<(usize, Vec<ImportCandidate>)>,
    pub choices: HashMap<usize, ImportTarget>,
    pub added: usize,
    pub overwritten: usize,
    pub duplicates: usize,
    pub passwords: usize,
}

#[derive(PartialEq, Eq, Hash)]
enum MatchKey {
    Name(String),
    Endpoint(&'static str, String, u16, String),
}

fn keys(host: &HostProfile) -> Vec<MatchKey> {
    let protocol = host.protocol.protocol_label();
    let (address, port, user) = match &host.protocol {
        ProtocolConfig::Adb(config) => {
            return vec![MatchKey::Endpoint(
                protocol,
                config.target.identity(),
                0,
                String::new(),
            )];
        }
        ProtocolConfig::Ssh(c) => (&c.hostname, c.port, c.username.as_str()),
        ProtocolConfig::Mosh(c) => (&c.ssh.hostname, c.ssh.port, c.ssh.username.as_str()),
        ProtocolConfig::Rdp(c) => (&c.hostname, c.port, c.username.as_str()),
        ProtocolConfig::Telnet(c) => (&c.hostname, c.port, ""),
        ProtocolConfig::Vnc(c) => (&c.hostname, c.port, ""),
        ProtocolConfig::Serial(c) => (&c.port_name, 0, ""),
    };
    vec![
        MatchKey::Name(host.name.clone()),
        MatchKey::Endpoint(
            protocol,
            address.to_ascii_lowercase(),
            port,
            user.to_owned(),
        ),
    ]
}

pub fn import_hosts_match(left: &HostProfile, right: &HostProfile) -> bool {
    let right = keys(right);
    keys(left).iter().any(|key| right.contains(key))
}

#[derive(Default)]
struct HostIndex<'a> {
    matches: HashMap<MatchKey, BTreeSet<ImportTarget>>,
    current: HashMap<ImportTarget, &'a HostProfile>,
    names: HashSet<String>,
    suffixes: HashMap<String, usize>,
}

impl<'a> HostIndex<'a> {
    fn insert(&mut self, target: ImportTarget, host: &'a HostProfile, renamed: Option<&String>) {
        if let Some(previous) = self.current.insert(target, host) {
            // Only overwrite changes an indexed host. Retire both its old name and endpoint.
            for key in keys(previous) {
                if let Some(ids) = self.matches.get_mut(&key) {
                    ids.remove(&target);
                }
            }
        }
        self.names.insert(renamed.unwrap_or(&host.name).clone());
        for mut key in keys(host) {
            if let (MatchKey::Name(name), Some(new_name)) = (&mut key, renamed) {
                name.clone_from(new_name);
            }
            self.matches.entry(key).or_default().insert(target);
        }
    }

    fn unique_name(&mut self, base: &str) -> String {
        let next = self.suffixes.entry(base.to_owned()).or_insert(1);
        loop {
            let candidate = if *next == 1 {
                format!("{base} (Imported)")
            } else {
                format!("{base} (Imported {next})")
            };
            *next += 1;
            if !self.names.contains(&candidate) {
                return candidate;
            }
        }
    }
}

impl ImportPlan {
    pub fn build<'a>(
        incoming: &'a [HostProfile],
        existing: impl IntoIterator<Item = &'a HostProfile>,
        policy: DuplicatePolicy,
        choices: &HashMap<usize, ImportTarget>,
    ) -> Self {
        let mut index = HostIndex::default();
        let mut candidates = HashMap::new();
        for host in existing {
            let target = ImportTarget::Existing(host.meta.id);
            index.insert(target, host, None);
            candidates.insert(target, host);
        }
        let mut plan = Self::default();
        let mut last_write = HashMap::new();
        for (row, host) in incoming.iter().enumerate() {
            let keys = keys(host);
            let matches = || {
                keys.iter()
                    .filter_map(|key| index.matches.get(key))
                    .flatten()
                    .copied()
            };
            let mut hits = matches();
            let first = hits.next();
            let ambiguous = first.is_some_and(|id| hits.any(|other| other != id));
            let (target, action) = match (first, policy) {
                (None, _) => (ImportTarget::New(row), ImportAction::Add),
                (Some(_), DuplicatePolicy::Skip) => {
                    // A name alone cannot establish the identity of a skipped jump host.
                    let endpoint = keys
                        .iter()
                        .find(|key| matches!(key, MatchKey::Endpoint(..)));
                    let same_endpoint = endpoint.and_then(|key| index.matches.get(key));
                    let target = same_endpoint
                        .filter(|ids| ids.len() == 1)
                        .and_then(|ids| ids.first())
                        .copied();
                    plan.targets.push(target);
                    plan.actions.push(ImportAction::Skip);
                    continue;
                }
                (Some(_), DuplicatePolicy::Rename) => {
                    let name = index.unique_name(&host.name);
                    (ImportTarget::New(row), ImportAction::Rename(name))
                }
                (Some(id), DuplicatePolicy::Overwrite) => {
                    let describe = |target| {
                        let original = candidates[&target];
                        ImportCandidate {
                            target,
                            label: format!(
                                "{} · {} · {}",
                                original.name,
                                original.protocol.protocol_label(),
                                original.connection_address()
                            ),
                            revision: original.meta.revision,
                        }
                    };
                    let target = if ambiguous {
                        let selected = choices
                            .get(&row)
                            .copied()
                            .filter(|id| matches().any(|hit| hit == *id));
                        let Some(selected) = selected else {
                            if plan.conflict.is_none() {
                                let ids: BTreeSet<_> = matches().collect();
                                plan.conflict =
                                    Some((row, ids.into_iter().map(describe).collect()));
                            }
                            plan.actions.push(ImportAction::Conflict);
                            plan.targets.push(None);
                            continue;
                        };
                        plan.choices.insert(row, selected);
                        selected
                    } else {
                        id
                    };
                    let action = match target {
                        ImportTarget::Existing(_) => ImportAction::Overwrite(describe(target)),
                        ImportTarget::New(_) => ImportAction::Add,
                    };
                    (target, action)
                }
            };
            if let Some(prior) = last_write.insert(target, row) {
                plan.actions[prior] = ImportAction::Superseded;
            }
            candidates.entry(target).or_insert(host);
            let renamed = match &action {
                ImportAction::Rename(name) => Some(name),
                _ => None,
            };
            index.insert(target, host, renamed);
            plan.targets.push(Some(target));
            plan.actions.push(action);
        }
        for (host, action) in incoming.iter().zip(&plan.actions) {
            match action {
                ImportAction::Add | ImportAction::Rename(_) => plan.added += 1,
                ImportAction::Overwrite(_) => plan.overwritten += 1,
                _ => {}
            }
            if !matches!(action, ImportAction::Add) {
                plan.duplicates += 1;
            }
            if action.writes_host() && host_has_password(&host.protocol) {
                plan.passwords += 1;
            }
        }
        plan
    }
}

/// Return the final writes. An unresolved overwrite conflict blocks the whole batch.
pub fn resolve_import_duplicates(
    incoming: Vec<HostProfile>,
    existing: &[HostProfile],
    policy: DuplicatePolicy,
) -> Vec<HostProfile> {
    let plan = ImportPlan::build(&incoming, existing, policy, &HashMap::new());
    if plan.conflict.is_some() {
        return Vec::new();
    }
    let ids: Vec<_> = incoming.iter().map(|host| host.meta.id).collect();
    let mut out = Vec::new();
    for ((mut host, action), target) in incoming.into_iter().zip(plan.actions).zip(plan.targets) {
        if !action.writes_host() {
            continue;
        }
        if let ImportAction::Rename(name) = action {
            host.name = name;
        }
        host.meta.id = match target.expect("planned write has a destination") {
            ImportTarget::Existing(id) => id,
            ImportTarget::New(row) => ids[row],
        };
        out.push(host);
    }
    out
}
