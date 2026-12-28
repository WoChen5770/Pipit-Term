//! Transient host hierarchy shared by inventory rendering, selection and visibility.
//!
//! Callers own the Vault gate, filtering, native host sorting and all UI state. Host
//! indices always refer to the supplied slice; this module never clones profiles,
//! changes records, parses connection intent or starts monitoring work.

use std::collections::{HashMap, HashSet};

use pipit_core::{HostGroup, HostProfile, fuzzy_score};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InventoryScope {
    All,
    Group(Uuid),
}

/// A normalized, immutable forest. `None` is the root, not a persisted group.
#[derive(Debug, Clone, Default)]
pub(crate) struct InventoryTree {
    pub paths: HashMap<Uuid, Vec<Uuid>>,
    pub children: HashMap<Option<Uuid>, Vec<Uuid>>,
    pub parent_ids: HashMap<Uuid, Option<Uuid>>,
    pub ordered_groups: Vec<Uuid>,
    pub group_indices: HashMap<Uuid, usize>,
    pub labels: HashMap<Uuid, String>,
}

impl InventoryTree {
    pub(crate) fn new(groups: &[HostGroup]) -> Self {
        let mut tree = Self::default();
        for (index, group) in groups.iter().enumerate() {
            if !group.meta.id.is_nil() && !group.meta.is_deleted() {
                // First input record wins for duplicate identities.
                tree.group_indices.entry(group.meta.id).or_insert(index);
            }
        }
        for (&id, &index) in &tree.group_indices {
            let group = &groups[index];
            tree.parent_ids.insert(
                id,
                group
                    .parent_id
                    .filter(|id| tree.group_indices.contains_key(id)),
            );
            tree.labels.insert(id, group.name.clone());
        }

        // Each node has at most one parent. Break one edge per cycle, at its
        // smallest UUID, retaining both the other cycle edges and descendants.
        let mut ids: Vec<_> = tree.group_indices.keys().copied().collect();
        ids.sort_unstable();
        let mut settled = HashSet::new();
        for start in ids {
            if settled.contains(&start) {
                continue;
            }
            let mut chain = Vec::new();
            let mut positions = HashMap::new();
            let mut current = Some(start);
            while let Some(id) = current {
                if settled.contains(&id) {
                    break;
                }
                if let Some(&cycle_start) = positions.get(&id) {
                    if let Some(&root) = chain[cycle_start..].iter().min() {
                        tree.parent_ids.insert(root, None);
                    }
                    break;
                }
                positions.insert(id, chain.len());
                chain.push(id);
                current = tree.parent_ids[&id];
            }
            settled.extend(chain);
        }

        for (&id, &parent) in &tree.parent_ids {
            tree.children.entry(parent).or_default().push(id);
        }
        for siblings in tree.children.values_mut() {
            siblings.sort_by(|left, right| {
                let a = &groups[tree.group_indices[left]];
                let b = &groups[tree.group_indices[right]];
                a.sort_order
                    .cmp(&b.sort_order)
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| left.cmp(right))
            });
        }

        let mut pending: Vec<_> = tree
            .children
            .get(&None)
            .into_iter()
            .flatten()
            .rev()
            .copied()
            .collect();
        while let Some(id) = pending.pop() {
            let mut path = tree.parent_ids[&id]
                .and_then(|parent| tree.paths.get(&parent))
                .cloned()
                .unwrap_or_default();
            path.push(id);
            tree.paths.insert(id, path);
            tree.ordered_groups.push(id);
            if let Some(children) = tree.children.get(&Some(id)) {
                pending.extend(children.iter().rev().copied());
            }
        }
        tree
    }

    pub(crate) fn path_labels(&self, group_id: Uuid) -> Vec<&str> {
        self.paths
            .get(&group_id)
            .into_iter()
            .flatten()
            .filter_map(|id| self.labels.get(id).map(String::as_str))
            .collect()
    }

    /// Every group in the subtree rooted at `group`, including the group itself.
    pub(crate) fn subtree_ids(&self, group: Uuid) -> Vec<Uuid> {
        let mut ids = Vec::new();
        let mut pending = vec![group];
        while let Some(current) = pending.pop() {
            if self.paths.contains_key(&current) {
                ids.push(current);
            }
            if let Some(children) = self.children.get(&Some(current)) {
                pending.extend(children.iter().copied());
            }
        }
        ids
    }

    /// Clear collapsed state for `group` and every descendant below it.
    pub(crate) fn expand_subtree(&self, group: Uuid, collapsed: &mut HashSet<Uuid>) {
        collapsed.remove(&group);
        for id in self.subtree_ids(group) {
            collapsed.remove(&id);
        }
    }

    /// Page-only extension to the existing host metadata matcher. Callers must
    /// evaluate both matchers before discarding path-only matches.
    pub(crate) fn matches_group_path(&self, query: &str, group_id: Option<Uuid>) -> bool {
        if query.trim().is_empty() {
            return false;
        }
        group_id
            .filter(|id| self.paths.contains_key(id))
            .is_some_and(|id| fuzzy_score(query, &self.path_labels(id).join(" / ")).is_some())
    }

    /// Derive a search overlay from already-filtered matches. The caller keeps
    /// its saved collapsed set intact and supplies an empty overlay on clear.
    pub(crate) fn temporary_open_groups(
        &self,
        hosts: &[HostProfile],
        scope: InventoryScope,
    ) -> HashSet<Uuid> {
        let mut open = HashSet::new();
        for index in unique_host_indices(hosts) {
            let host = &hosts[index];
            if !self.contains_host(scope, host) {
                continue;
            }
            if let Some(path) = host.group_id.and_then(|id| self.paths.get(&id)) {
                open.extend(
                    path.iter()
                        .copied()
                        .filter(|id| self.has_header(scope, *id)),
                );
            }
        }
        open
    }

    /// Whole-library counts for navigation; empty groups remain represented.
    pub(crate) fn subtree_counts(&self, hosts: &[HostProfile]) -> HashMap<Uuid, usize> {
        let mut counts: HashMap<_, _> = self.paths.keys().map(|&id| (id, 0)).collect();
        for index in unique_host_indices(hosts) {
            if let Some(path) = hosts[index].group_id.and_then(|id| self.paths.get(&id)) {
                for id in path {
                    *counts.get_mut(id).expect("normalized group") += 1;
                }
            }
        }
        counts
    }

    fn contains_host(&self, scope: InventoryScope, host: &HostProfile) -> bool {
        match scope {
            InventoryScope::All => true,
            InventoryScope::Group(group) => host
                .group_id
                .and_then(|id| self.paths.get(&id))
                .is_some_and(|path| path.contains(&group)),
        }
    }

    fn has_header(&self, scope: InventoryScope, group: Uuid) -> bool {
        match scope {
            InventoryScope::All => self.paths.contains_key(&group),
            InventoryScope::Group(root) => {
                group != root
                    && self
                        .paths
                        .get(&group)
                        .is_some_and(|path| path.contains(&root))
            }
        }
    }
}

/// Standalone entry point for the existing `ancestry` function to delegate to.
pub(crate) fn inventory_paths(groups: &[HostGroup]) -> HashMap<Uuid, Vec<Uuid>> {
    InventoryTree::new(groups).paths
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InventoryEntry {
    GroupHeader {
        group_id: Uuid,
        depth: usize,
    },
    DirectHeader {
        group_id: Uuid,
        depth: usize,
    },
    HostBatch {
        group_id: Option<Uuid>,
        indices: Vec<usize>,
        depth: usize,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InventoryGroup {
    pub direct_indices: Vec<usize>,
    pub direct_ids: Vec<Uuid>,
    pub subtree_ids: Vec<Uuid>,
    pub subtree_count: usize,
    pub matching_child_count: usize,
}

impl InventoryGroup {
    pub(crate) fn direct_count(&self) -> usize {
        self.direct_indices.len()
    }
}

/// M and V include display-only nil records by input index. UUID collections
/// omit nil, and selectable targets additionally honor the eligibility predicate.
#[derive(Debug, Clone)]
pub(crate) struct InventoryProjection {
    pub scope: InventoryScope,
    pub scope_exists: bool,
    pub entries: Vec<InventoryEntry>,
    pub groups: HashMap<Uuid, InventoryGroup>,
    pub matched_indices: Vec<usize>,
    pub visible_indices: Vec<usize>,
    pub matched_ids: Vec<Uuid>,
    pub visible_ids: Vec<Uuid>,
    pub selectable_ids: Vec<Uuid>,
    pub root_direct_indices: Vec<usize>,
    pub root_direct_ids: Vec<Uuid>,
    pub collapsible_groups: Vec<Uuid>,
    pub visible_group_ids: Vec<Uuid>,
    pub effective_collapsed_groups: HashSet<Uuid>,
    selectable_set: HashSet<Uuid>,
    visible_set: HashSet<Uuid>,
    hidden_by: HashMap<Uuid, Uuid>,
}

impl InventoryProjection {
    /// `sorted_hosts` already contains the native text/protocol/tag matches.
    /// Recheck only scope/identity/deletion; preserve input order in every batch.
    pub(crate) fn new(
        tree: &InventoryTree,
        sorted_hosts: &[HostProfile],
        scope: InventoryScope,
        collapsed: &HashSet<Uuid>,
        temporary_open: &HashSet<Uuid>,
    ) -> Self {
        Self::with_selectable(tree, sorted_hosts, scope, collapsed, temporary_open, |_| {
            true
        })
    }

    pub(crate) fn with_selectable(
        tree: &InventoryTree,
        sorted_hosts: &[HostProfile],
        scope: InventoryScope,
        collapsed: &HashSet<Uuid>,
        temporary_open: &HashSet<Uuid>,
        mut selectable: impl FnMut(&HostProfile) -> bool,
    ) -> Self {
        let scope_exists = match scope {
            InventoryScope::All => true,
            InventoryScope::Group(id) => tree.paths.contains_key(&id),
        };
        let mut projection = Self {
            scope,
            scope_exists,
            entries: Vec::new(),
            groups: tree
                .paths
                .keys()
                .map(|&id| (id, InventoryGroup::default()))
                .collect(),
            matched_indices: Vec::new(),
            visible_indices: Vec::new(),
            matched_ids: Vec::new(),
            visible_ids: Vec::new(),
            selectable_ids: Vec::new(),
            root_direct_indices: Vec::new(),
            root_direct_ids: Vec::new(),
            collapsible_groups: Vec::new(),
            visible_group_ids: Vec::new(),
            effective_collapsed_groups: HashSet::new(),
            selectable_set: HashSet::new(),
            visible_set: HashSet::new(),
            hidden_by: HashMap::new(),
        };

        for index in unique_host_indices(sorted_hosts) {
            let host = &sorted_hosts[index];
            if !scope_exists || !tree.contains_host(scope, host) {
                continue;
            }
            projection.matched_indices.push(index);
            let id = host.meta.id;
            if !id.is_nil() {
                projection.matched_ids.push(id);
                if selectable(host) {
                    projection.selectable_ids.push(id);
                    projection.selectable_set.insert(id);
                }
            }
            let owner = host.group_id.filter(|id| tree.paths.contains_key(id));
            if let Some(owner) = owner {
                let direct = projection.groups.get_mut(&owner).expect("normalized owner");
                direct.direct_indices.push(index);
                if !id.is_nil() {
                    direct.direct_ids.push(id);
                }
                for group in &tree.paths[&owner] {
                    let stats = projection
                        .groups
                        .get_mut(group)
                        .expect("normalized ancestor");
                    stats.subtree_count += 1;
                    if !id.is_nil() {
                        stats.subtree_ids.push(id);
                    }
                }
            }
            let is_root_direct = match scope {
                InventoryScope::All => owner.is_none(),
                InventoryScope::Group(group) => owner == Some(group),
            };
            if is_root_direct {
                projection.root_direct_indices.push(index);
                if !id.is_nil() {
                    projection.root_direct_ids.push(id);
                }
            }
        }

        for &id in &tree.ordered_groups {
            let matching_child_count = tree
                .children
                .get(&Some(id))
                .into_iter()
                .flatten()
                .filter(|child| projection.groups[*child].subtree_count > 0)
                .count();
            projection
                .groups
                .get_mut(&id)
                .expect("normalized group")
                .matching_child_count = matching_child_count;
            if projection.groups[&id].subtree_count > 0 && tree.has_header(scope, id) {
                projection.collapsible_groups.push(id);
                if collapsed.contains(&id) && !temporary_open.contains(&id) {
                    projection.effective_collapsed_groups.insert(id);
                }
            }
        }

        let root = match scope {
            InventoryScope::All => None,
            InventoryScope::Group(group) => Some(group),
        };
        let children: Vec<_> = tree
            .children
            .get(&root)
            .into_iter()
            .flatten()
            .filter(|id| projection.groups[*id].subtree_count > 0)
            .copied()
            .collect();
        if let Some(group_id) = root
            && !projection.root_direct_indices.is_empty()
            && !children.is_empty()
        {
            projection
                .entries
                .push(InventoryEntry::DirectHeader { group_id, depth: 0 });
        }
        projection.push_batch(root, projection.root_direct_indices.clone(), 0);
        let mut pending: Vec<_> = children.into_iter().rev().map(|id| (id, 0)).collect();
        while let Some((group_id, depth)) = pending.pop() {
            projection
                .entries
                .push(InventoryEntry::GroupHeader { group_id, depth });
            projection.visible_group_ids.push(group_id);
            if projection.effective_collapsed_groups.contains(&group_id) {
                continue;
            }
            projection.push_batch(
                Some(group_id),
                projection.groups[&group_id].direct_indices.clone(),
                depth + 1,
            );
            if let Some(children) = tree.children.get(&Some(group_id)) {
                pending.extend(
                    children
                        .iter()
                        .rev()
                        .filter(|id| projection.groups[*id].subtree_count > 0)
                        .map(|&id| (id, depth + 1)),
                );
            }
        }

        for &index in &projection.visible_indices {
            let id = sorted_hosts[index].meta.id;
            if !id.is_nil() {
                projection.visible_ids.push(id);
                projection.visible_set.insert(id);
            }
        }
        for &index in &projection.matched_indices {
            let host = &sorted_hosts[index];
            if host.meta.id.is_nil() {
                continue;
            }
            if let Some(group) = host
                .group_id
                .and_then(|id| tree.paths.get(&id))
                .into_iter()
                .flatten()
                .find(|id| projection.effective_collapsed_groups.contains(id))
            {
                // The first folded ancestor is the one whose header is visible.
                projection.hidden_by.insert(host.meta.id, *group);
            }
        }
        projection
    }

    fn push_batch(&mut self, group_id: Option<Uuid>, indices: Vec<usize>, depth: usize) {
        if !indices.is_empty() {
            self.visible_indices.extend(indices.iter().copied());
            self.entries.push(InventoryEntry::HostBatch {
                group_id,
                indices,
                depth,
            });
        }
    }

    pub(crate) fn targets(&self, target: SelectionTarget) -> Vec<Uuid> {
        let ids = match target {
            SelectionTarget::Group(id) => self.groups.get(&id).map(|group| &group.subtree_ids),
            SelectionTarget::Direct(id) => self.groups.get(&id).map(|group| &group.direct_ids),
            SelectionTarget::Host(id) => {
                return self
                    .selectable_set
                    .contains(&id)
                    .then_some(id)
                    .into_iter()
                    .collect();
            }
        };
        ids.into_iter()
            .flatten()
            .filter(|id| self.selectable_set.contains(id))
            .copied()
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn selectable_ids(&self) -> &[Uuid] {
        &self.selectable_ids
    }

    /// The same ordered S intersect M must drive both the batch label and command.
    pub(crate) fn batch_targets(&self, selected: &HashSet<Uuid>) -> Vec<Uuid> {
        self.selectable_ids
            .iter()
            .filter(|id| selected.contains(id))
            .copied()
            .collect()
    }

    pub(crate) fn is_visible(&self, host_id: Uuid) -> bool {
        self.visible_set.contains(&host_id)
    }

    pub(crate) fn focus_fallback(&self, host_id: Uuid) -> Option<Uuid> {
        self.hidden_by.get(&host_id).copied()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectionTarget {
    Group(Uuid),
    Direct(Uuid),
    Host(Uuid),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum CheckState {
    #[default]
    Unchecked,
    Mixed,
    Checked,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SelectionSummary {
    pub state: CheckState,
    pub selected: usize,
    pub total: usize,
}

impl SelectionSummary {
    pub(crate) fn enabled(self) -> bool {
        self.total > 0
    }
}

pub(crate) fn selection_summary(targets: &[Uuid], selected: &HashSet<Uuid>) -> SelectionSummary {
    let targets = unique_ids(targets);
    let count = targets.iter().filter(|id| selected.contains(id)).count();
    SelectionSummary {
        state: if count == 0 {
            CheckState::Unchecked
        } else if count == targets.len() {
            CheckState::Checked
        } else {
            CheckState::Mixed
        },
        selected: count,
        total: targets.len(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SelectionDelta {
    pub add: Vec<Uuid>,
    pub remove: Vec<Uuid>,
}

impl SelectionDelta {
    pub(crate) fn apply(&self, selected: &mut HashSet<Uuid>) {
        for id in &self.remove {
            selected.remove(id);
        }
        selected.extend(self.add.iter().copied());
    }
}

pub(crate) fn selection_delta(targets: &[Uuid], selected: &HashSet<Uuid>) -> SelectionDelta {
    let targets = unique_ids(targets);
    if !targets.is_empty() && targets.iter().all(|id| selected.contains(id)) {
        SelectionDelta {
            add: Vec::new(),
            remove: targets,
        }
    } else {
        SelectionDelta {
            add: targets
                .into_iter()
                .filter(|id| !selected.contains(id))
                .collect(),
            remove: Vec::new(),
        }
    }
}

fn unique_ids(ids: &[Uuid]) -> Vec<Uuid> {
    let mut seen = HashSet::new();
    ids.iter()
        .copied()
        .filter(|id| !id.is_nil() && seen.insert(*id))
        .collect()
}

fn unique_host_indices(hosts: &[HostProfile]) -> Vec<usize> {
    let mut seen = HashSet::new();
    hosts
        .iter()
        .enumerate()
        .filter(|(_, host)| {
            !host.meta.is_deleted() && (host.meta.id.is_nil() || seen.insert(host.meta.id))
        })
        .map(|(index, _)| index)
        .collect()
}

#[cfg(test)]
mod tests {
    use pipit_core::{ProtocolConfig, SshHostConfig, VaultRecordMeta};

    use super::*;

    const PROD: Uuid = Uuid::from_u128(1);
    const WEB: Uuid = Uuid::from_u128(2);
    const DATA: Uuid = Uuid::from_u128(3);
    const REPLICAS: Uuid = Uuid::from_u128(4);
    const DEV: Uuid = Uuid::from_u128(5);
    const BUILD: Uuid = Uuid::from_u128(6);
    const LAB: Uuid = Uuid::from_u128(7);
    const EDGE: Uuid = Uuid::from_u128(8);
    const DESK: Uuid = Uuid::from_u128(9);

    fn meta(value: u128) -> VaultRecordMeta {
        let mut meta = VaultRecordMeta::new(Uuid::nil());
        meta.id = Uuid::from_u128(value);
        meta
    }

    fn group(value: u128, parent_id: Option<Uuid>, name: &str) -> HostGroup {
        HostGroup {
            meta: meta(value),
            name: name.into(),
            parent_id,
            sort_order: 0,
        }
    }

    fn host(value: u128, group_id: Option<Uuid>, name: &str) -> HostProfile {
        HostProfile {
            meta: meta(value),
            name: name.into(),
            group_id,
            tags: Vec::new(),
            protocol: ProtocolConfig::Ssh(SshHostConfig::new("192.0.2.1", 22, "test")),
            notes: None,
            appearance: Default::default(),
        }
    }

    fn fixture() -> (InventoryTree, Vec<HostProfile>) {
        let groups = vec![
            group(1, None, "生产环境"),
            group(2, Some(PROD), "应用服务"),
            group(3, Some(PROD), "数据服务"),
            group(4, Some(DATA), "只读副本"),
            group(5, None, "开发测试"),
            group(6, Some(DEV), "构建节点"),
            group(7, None, "家庭实验室"),
            group(8, None, "海外节点"),
            group(9, None, "远程桌面"),
        ];
        let specs = [
            (None, "192.168.123.5", "内网"),
            (None, "Mac mini · 工作室", "内网"),
            (None, "Windows 11 Pro", "办公"),
            (Some(PROD), "运维堡垒机", "网关"),
            (Some(PROD), "API 网关 · 上海", "网关"),
            (Some(PROD), "日志与监控", "监控"),
            (Some(WEB), "Web Server 01", "Web"),
            (Some(WEB), "Web Server 02", "Web"),
            (Some(WEB), "订单服务", "Web"),
            (Some(DATA), "PostgreSQL 主库", "数据库"),
            (Some(DATA), "Redis 缓存", "数据库"),
            (Some(REPLICAS), "PostgreSQL 只读 01", "数据库"),
            (Some(REPLICAS), "PostgreSQL 只读 02", "数据库"),
            (Some(DEV), "开发机 · 深圳", "开发"),
            (Some(DEV), "测试数据库", "数据库"),
            (Some(DEV), "Staging · 预发布", "Web"),
            (Some(BUILD), "CI 构建节点", "开发"),
            (Some(BUILD), "Mac Studio", "开发"),
            (Some(LAB), "OpenWrt 主路由", "网关"),
            (Some(LAB), "Proxmox VE", "内网"),
            (Some(LAB), "家庭 NAS", "存储"),
            (Some(LAB), "Home Assistant", "内网"),
            (Some(EDGE), "新加坡 · SG-01", "网关"),
            (Some(EDGE), "东京 · JP-01", "Web"),
            (Some(EDGE), "法兰克福 · DE-01", "Web"),
            (Some(DESK), "设计工作站", "办公"),
            (Some(DESK), "财务专用机", "办公"),
            (Some(DESK), "Windows Server 2022", "办公"),
        ];
        let hosts = specs
            .into_iter()
            .enumerate()
            .map(|(index, (owner, name, tag))| {
                let mut host = host(101 + index as u128, owner, name);
                host.tags.push(tag.into());
                if index == 2 || index >= 25 {
                    host.protocol =
                        pipit_core::quick_connect::parse_quick_connect("rdp://192.0.2.1", "test")
                            .unwrap();
                }
                host
            })
            .collect();
        (InventoryTree::new(&groups), hosts)
    }

    fn project(
        tree: &InventoryTree,
        hosts: &[HostProfile],
        scope: InventoryScope,
        collapsed: &[Uuid],
    ) -> InventoryProjection {
        InventoryProjection::new(
            tree,
            hosts,
            scope,
            &collapsed.iter().copied().collect(),
            &HashSet::new(),
        )
    }

    fn headers(projection: &InventoryProjection) -> Vec<Uuid> {
        projection
            .entries
            .iter()
            .filter_map(|entry| match entry {
                InventoryEntry::GroupHeader { group_id, .. } => Some(*group_id),
                _ => None,
            })
            .collect()
    }

    fn batch_indices(projection: &InventoryProjection, owner: Option<Uuid>) -> Vec<usize> {
        projection
            .entries
            .iter()
            .find_map(|entry| match entry {
                InventoryEntry::HostBatch {
                    group_id, indices, ..
                } if *group_id == owner => Some(indices.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    fn ids(values: &[u128]) -> Vec<Uuid> {
        values.iter().copied().map(Uuid::from_u128).collect()
    }

    #[test]
    fn t01_mixed_tree_counts_once_and_emits_direct_hosts_before_children() {
        let (tree, hosts) = fixture();
        let projection = project(&tree, &hosts, InventoryScope::All, &[]);
        assert_eq!(projection.matched_indices.len(), 28);
        assert_eq!(projection.visible_indices.len(), 28);
        assert_eq!(
            projection.matched_ids.iter().collect::<HashSet<_>>().len(),
            28
        );
        assert_eq!(headers(&projection).len(), 9);
        assert_eq!(projection.groups[&PROD].subtree_count, 10);
        assert_eq!(projection.groups[&WEB].subtree_count, 3);
        assert_eq!(projection.groups[&DATA].subtree_count, 4);
        assert_eq!(projection.groups[&REPLICAS].subtree_count, 2);
        assert_eq!(projection.groups[&PROD].direct_count(), 3);
        assert_eq!(projection.groups[&PROD].matching_child_count, 2);
        assert_eq!(projection.groups[&DATA].matching_child_count, 1);
        assert_eq!(projection.groups[&REPLICAS].matching_child_count, 0);
        assert!(matches!(&projection.entries[0],
            InventoryEntry::HostBatch { group_id: None, indices, depth: 0 } if indices == &[0, 1, 2]
        ));
        let rendered: Vec<_> = projection
            .entries
            .iter()
            .filter_map(|entry| match entry {
                InventoryEntry::HostBatch { indices, .. } => Some(indices.as_slice()),
                _ => None,
            })
            .flatten()
            .copied()
            .collect();
        assert_eq!(rendered, projection.visible_indices);
        assert_eq!(rendered.iter().collect::<HashSet<_>>().len(), 28);
        for (&parent, children) in &tree.children {
            let Some(parent) = parent else { continue };
            let direct_position = projection
                .entries
                .iter()
                .position(|entry| {
                    matches!(entry,
                        InventoryEntry::HostBatch { group_id: Some(id), .. } if *id == parent
                    )
                })
                .unwrap();
            for child in children {
                let child_position = projection
                    .entries
                    .iter()
                    .position(|entry| {
                        matches!(entry,
                            InventoryEntry::GroupHeader { group_id, .. } if group_id == child
                        )
                    })
                    .unwrap();
                assert!(direct_position < child_position);
            }
        }
    }

    #[test]
    fn t02_nested_collapse_preserves_counts_preferences_and_visible_focus_owner() {
        let (tree, hosts) = fixture();
        for (collapsed, expected) in [
            (vec![DATA], 24),
            (vec![DATA, PROD], 18),
            (vec![DATA], 24),
            (vec![], 28),
        ] {
            let projection = project(&tree, &hosts, InventoryScope::All, &collapsed);
            assert_eq!(projection.visible_indices.len(), expected);
            assert_eq!(projection.matched_indices.len(), 28);
            assert_eq!(projection.groups[&PROD].subtree_count, 10);
            assert_eq!(projection.targets(SelectionTarget::Group(DATA)).len(), 4);
            assert_eq!(
                projection.focus_fallback(Uuid::from_u128(112)),
                if collapsed.contains(&PROD) {
                    Some(PROD)
                } else if collapsed.contains(&DATA) {
                    Some(DATA)
                } else {
                    None
                }
            );
        }
        let collapsed = HashSet::from([DATA]);
        let _ = InventoryProjection::new(
            &tree,
            &hosts,
            InventoryScope::All,
            &collapsed,
            &HashSet::new(),
        );
        assert_eq!(collapsed, HashSet::from([DATA]));
    }

    #[test]
    fn t03_fold_all_retains_roots_and_exposes_only_current_matching_group_ids() {
        let (tree, hosts) = fixture();
        let expanded = project(&tree, &hosts, InventoryScope::All, &[]);
        let collapsed = project(
            &tree,
            &hosts,
            InventoryScope::All,
            &expanded.collapsible_groups,
        );
        assert_eq!(collapsed.visible_indices, vec![0, 1, 2]);
        assert_eq!(headers(&collapsed).len(), 5);
        assert_eq!(expanded.collapsible_groups.len(), 9);
        let scoped = project(
            &tree,
            &hosts,
            InventoryScope::Group(PROD),
            &expanded.collapsible_groups,
        );
        assert_eq!(scoped.visible_indices, vec![3, 4, 5]);
        assert_eq!(
            scoped
                .collapsible_groups
                .iter()
                .copied()
                .collect::<HashSet<_>>(),
            HashSet::from([WEB, DATA, REPLICAS])
        );
        let mut preferences: HashSet<_> = expanded.collapsible_groups.iter().copied().collect();
        preferences.insert(Uuid::from_u128(999));
        preferences.retain(|id| !scoped.collapsible_groups.contains(id));
        let reopened = InventoryProjection::new(
            &tree,
            &hosts,
            InventoryScope::Group(PROD),
            &preferences,
            &HashSet::new(),
        );
        assert_eq!(reopened.visible_indices.len(), 10);
        assert!(preferences.contains(&BUILD));
        assert!(preferences.contains(&Uuid::from_u128(999)));
    }

    #[test]
    fn t04_drilling_restarts_depth_and_does_not_repeat_the_current_heading() {
        let (tree, hosts) = fixture();
        for (group_id, count, direct, has_direct_header) in [
            (PROD, 10, 3, true),
            (DATA, 4, 2, true),
            (REPLICAS, 2, 2, false),
        ] {
            let projection = project(
                &tree,
                &hosts,
                InventoryScope::Group(group_id),
                &[PROD, DATA, REPLICAS],
            );
            assert_eq!(projection.matched_indices.len(), count);
            assert_eq!(projection.root_direct_indices.len(), direct);
            assert!(!headers(&projection).contains(&group_id));
            assert_eq!(
                projection.entries.iter().any(|entry| matches!(entry,
                    InventoryEntry::DirectHeader { group_id: id, depth: 0 } if *id == group_id
                )),
                has_direct_header
            );
            assert!(projection.entries.iter().any(|entry| matches!(entry,
                InventoryEntry::HostBatch { group_id: Some(id), depth: 0, .. } if *id == group_id
            )));
        }
        let data = project(&tree, &hosts, InventoryScope::Group(DATA), &[]);
        assert!(data.entries.iter().any(|entry| matches!(
            entry,
            InventoryEntry::GroupHeader {
                group_id: REPLICAS,
                depth: 0
            }
        )));
        assert_eq!(tree.paths[&REPLICAS], vec![PROD, DATA, REPLICAS]);
        let leaf = project(&tree, &hosts, InventoryScope::Group(REPLICAS), &[]);
        assert_eq!(leaf.entries.len(), 1);
        assert!(leaf.collapsible_groups.is_empty());
    }

    #[test]
    fn scoped_groups_with_only_child_or_only_direct_matches_have_no_direct_header() {
        let (tree, hosts) = fixture();
        for direct_only in [false, true] {
            let matches: Vec<_> = hosts
                .iter()
                .filter(|host| (host.group_id == Some(PROD)) == direct_only)
                .cloned()
                .collect();
            let projection = project(&tree, &matches, InventoryScope::Group(PROD), &[]);
            assert_eq!(
                projection.matched_indices.len(),
                if direct_only { 3 } else { 7 }
            );
            assert!(
                !projection
                    .entries
                    .iter()
                    .any(|entry| matches!(entry, InventoryEntry::DirectHeader { .. }))
            );
            assert!(!projection.entries.is_empty());
            if direct_only {
                assert!(projection.collapsible_groups.is_empty());
            } else {
                assert!(projection.root_direct_indices.is_empty());
                assert_eq!(projection.groups[&PROD].matching_child_count, 2);
            }
        }
    }

    #[test]
    fn t05_path_search_preserves_navigation_counts_and_saved_fold_preferences() {
        let (tree, hosts) = fixture();
        let matches: Vec<_> = hosts
            .iter()
            .filter(|host| tree.matches_group_path("只读副本", host.group_id))
            .cloned()
            .collect();
        assert_eq!(matches.len(), 2);
        let saved = HashSet::from([DATA]);
        let open = tree.temporary_open_groups(&matches, InventoryScope::All);
        assert_eq!(open, HashSet::from([PROD, DATA, REPLICAS]));
        let search = InventoryProjection::new(&tree, &matches, InventoryScope::All, &saved, &open);
        assert_eq!(search.visible_indices.len(), 2);
        assert_eq!(headers(&search), vec![PROD, DATA, REPLICAS]);
        for id in [PROD, DATA, REPLICAS] {
            assert_eq!(search.groups[&id].subtree_count, 2);
        }
        assert_eq!(search.groups[&PROD].matching_child_count, 1);
        assert_eq!(tree.subtree_counts(&hosts)[&PROD], 10);
        let cleared =
            InventoryProjection::new(&tree, &hosts, InventoryScope::All, &saved, &HashSet::new());
        assert_eq!(cleared.visible_indices.len(), 24);
        assert_eq!(saved, HashSet::from([DATA]));
    }

    #[test]
    fn search_can_fold_explicitly_with_a_separate_effective_collapsed_set() {
        let (tree, hosts) = fixture();
        let matches: Vec<_> = hosts
            .iter()
            .filter(|host| tree.matches_group_path("只读副本", host.group_id))
            .cloned()
            .collect();
        let saved = HashSet::from([DATA]);
        let mut search_collapsed = HashSet::new();
        let opened = InventoryProjection::new(
            &tree,
            &matches,
            InventoryScope::All,
            &search_collapsed,
            &HashSet::new(),
        );
        assert_eq!(opened.visible_indices.len(), 2);
        search_collapsed.insert(DATA);
        let folded = InventoryProjection::new(
            &tree,
            &matches,
            InventoryScope::All,
            &search_collapsed,
            &HashSet::new(),
        );
        assert_eq!(folded.matched_indices.len(), 2);
        assert!(folded.visible_indices.is_empty());
        assert_eq!(headers(&folded), vec![PROD, DATA]);
        assert_eq!(folded.targets(SelectionTarget::Group(DATA)).len(), 2);
        search_collapsed.clear();
        assert_eq!(
            InventoryProjection::new(
                &tree,
                &matches,
                InventoryScope::All,
                &search_collapsed,
                &HashSet::new()
            )
            .visible_indices
            .len(),
            2
        );
        assert_eq!(
            InventoryProjection::new(&tree, &hosts, InventoryScope::All, &saved, &HashSet::new())
                .visible_indices
                .len(),
            24
        );
    }

    #[test]
    fn t06_protocol_and_tag_intersection_can_be_empty_without_erasing_the_library() {
        let (tree, hosts) = fixture();
        let rdp: Vec<_> = hosts
            .iter()
            .filter(|host| host.protocol.protocol_label() == "RDP")
            .cloned()
            .collect();
        let projection = project(&tree, &rdp, InventoryScope::All, &[]);
        assert_eq!(projection.matched_indices.len(), 4);
        assert_eq!(projection.selectable_ids().len(), 4);
        assert_eq!(headers(&projection), vec![DESK]);
        assert_eq!(projection.root_direct_indices.len(), 1);
        let no_match: Vec<_> = rdp
            .into_iter()
            .filter(|host| host.tags.contains(&"不存在".into()))
            .collect();
        let empty = project(&tree, &no_match, InventoryScope::All, &[]);
        assert!(empty.scope_exists);
        assert!(empty.matched_indices.is_empty());
        assert!(empty.entries.is_empty());
        assert_eq!(tree.subtree_counts(&hosts)[&PROD], 10);
        assert_eq!(
            project(&tree, &hosts, InventoryScope::All, &[])
                .matched_indices
                .len(),
            28
        );
    }

    #[test]
    fn t07_three_state_selection_propagates_two_four_ten_six() {
        let (tree, hosts) = fixture();
        let projection = project(&tree, &hosts, InventoryScope::All, &[]);
        let mut selected = HashSet::new();
        let replicas = projection.targets(SelectionTarget::Group(REPLICAS));
        let data = projection.targets(SelectionTarget::Group(DATA));
        let prod = projection.targets(SelectionTarget::Group(PROD));
        selection_delta(&replicas, &selected).apply(&mut selected);
        assert_eq!(projection.batch_targets(&selected).len(), 2);
        assert_eq!(
            selection_summary(&replicas, &selected).state,
            CheckState::Checked
        );
        assert_eq!(selection_summary(&data, &selected).state, CheckState::Mixed);
        assert_eq!(selection_summary(&prod, &selected).state, CheckState::Mixed);
        selection_delta(&data, &selected).apply(&mut selected);
        assert_eq!(projection.batch_targets(&selected).len(), 4);
        assert_eq!(
            selection_summary(&data, &selected).state,
            CheckState::Checked
        );
        selection_delta(&prod, &selected).apply(&mut selected);
        assert_eq!(projection.batch_targets(&selected).len(), 10);
        assert_eq!(
            selection_summary(&prod, &selected).state,
            CheckState::Checked
        );
        selection_delta(&data, &selected).apply(&mut selected);
        assert_eq!(projection.batch_targets(&selected).len(), 6);
        assert_eq!(
            selection_summary(&data, &selected).state,
            CheckState::Unchecked
        );
        assert_eq!(selection_summary(&prod, &selected).state, CheckState::Mixed);
        assert_eq!(
            selection_summary(&projection.targets(SelectionTarget::Group(WEB)), &selected).state,
            CheckState::Checked
        );
        let folded = project(&tree, &hosts, InventoryScope::All, &[PROD]);
        assert_eq!(
            folded.batch_targets(&selected),
            projection.batch_targets(&selected)
        );
        assert_eq!(folded.targets(SelectionTarget::Group(PROD)), prod);
    }

    #[test]
    fn t08_scoped_direct_and_filtered_parent_targets_are_exact() {
        let (tree, hosts) = fixture();
        let scoped = project(&tree, &hosts, InventoryScope::Group(PROD), &[]);
        let direct = scoped.targets(SelectionTarget::Direct(PROD));
        assert_eq!(direct, ids(&[104, 105, 106]));
        let mut selected = HashSet::new();
        selection_delta(&direct, &selected).apply(&mut selected);
        assert_eq!(scoped.batch_targets(&selected), direct);
        let database: Vec<_> = hosts
            .iter()
            .filter(|host| host.tags.contains(&"数据库".into()))
            .cloned()
            .collect();
        let filtered = project(&tree, &database, InventoryScope::Group(PROD), &[DATA]);
        assert_eq!(
            filtered.targets(SelectionTarget::Group(PROD)),
            ids(&[110, 111, 112, 113])
        );
        assert!(filtered.targets(SelectionTarget::Direct(PROD)).is_empty());
        let all_selected: HashSet<_> = project(&tree, &hosts, InventoryScope::All, &[])
            .selectable_ids()
            .iter()
            .copied()
            .collect();
        assert_eq!(
            filtered.batch_targets(&all_selected),
            ids(&[110, 111, 112, 113])
        );
        assert!(filtered.visible_indices.is_empty());
        assert_eq!(all_selected.len(), 28);
    }

    #[test]
    fn selection_handles_empty_nil_duplicates_partial_completion_and_other_groups() {
        let targets = ids(&[0, 101, 101, 102]);
        let mut selected: HashSet<_> = ids(&[101, 999]).into_iter().collect();
        assert_eq!(
            selection_summary(&targets, &selected),
            SelectionSummary {
                state: CheckState::Mixed,
                selected: 1,
                total: 2,
            }
        );
        let delta = selection_delta(&targets, &selected);
        assert_eq!(delta.add, ids(&[102]));
        delta.apply(&mut selected);
        assert_eq!(
            selection_summary(&targets, &selected).state,
            CheckState::Checked
        );
        selection_delta(&targets, &selected).apply(&mut selected);
        assert_eq!(selected, ids(&[999]).into_iter().collect());
        let disabled = selection_summary(&[Uuid::nil()], &selected);
        assert!(!disabled.enabled());
        assert_eq!(disabled.state, CheckState::Unchecked);
        assert_eq!(selection_delta(&[], &selected), SelectionDelta::default());
    }

    #[test]
    fn missing_deleted_and_nil_groups_promote_valid_descendants_without_mutating_records() {
        let mut deleted = group(2, None, "Deleted");
        deleted.meta.deleted_at_ms = Some(1);
        let groups = vec![
            group(1, None, "Empty"),
            deleted,
            group(3, Some(WEB), "Orphan"),
            group(4, Some(DATA), "Child"),
            group(0, None, "Invalid"),
        ];
        let original = groups.clone();
        let tree = InventoryTree::new(&groups);
        assert_eq!(tree.paths[&REPLICAS], vec![DATA, REPLICAS]);
        assert_eq!(tree.parent_ids[&DATA], None);
        assert!(!tree.paths.contains_key(&WEB));
        assert!(!tree.paths.contains_key(&Uuid::nil()));
        assert_eq!(inventory_paths(&groups), tree.paths);
        let hosts = vec![
            host(201, Some(REPLICAS), "Nested"),
            host(202, Some(Uuid::from_u128(99)), "Missing owner"),
            host(203, Some(Uuid::nil()), "Invalid owner"),
        ];
        let projection = project(&tree, &hosts, InventoryScope::All, &[]);
        assert_eq!(projection.matched_indices.len(), 3);
        assert_eq!(batch_indices(&projection, None), vec![1, 2]);
        assert_eq!(tree.subtree_counts(&hosts)[&PROD], 0);
        assert!(!headers(&projection).contains(&PROD));
        assert_eq!(
            project(&tree, &hosts, InventoryScope::Group(DATA), &[]).visible_indices,
            vec![0]
        );
        let unknown = project(
            &tree,
            &hosts,
            InventoryScope::Group(Uuid::from_u128(99)),
            &[],
        );
        assert!(!unknown.scope_exists);
        assert!(unknown.matched_indices.is_empty());
        assert!(unknown.entries.is_empty());
        assert_eq!(groups, original);
    }

    #[test]
    fn cycles_break_one_deterministic_edge_and_keep_valid_attached_descendants() {
        let groups = vec![
            group(1, Some(WEB), "A"),
            group(2, Some(DATA), "B"),
            group(3, Some(PROD), "C"),
            group(4, Some(WEB), "Descendant"),
            group(5, Some(DEV), "Self"),
        ];
        let tree = InventoryTree::new(&groups);
        assert_eq!(tree.parent_ids[&PROD], None);
        assert_eq!(tree.paths[&REPLICAS], vec![PROD, DATA, WEB, REPLICAS]);
        assert_eq!(tree.paths[&DEV], vec![DEV]);
        let reversed: Vec<_> = groups.iter().cloned().rev().collect();
        let reverse_tree = InventoryTree::new(&reversed);
        assert_eq!(tree.paths, reverse_tree.paths);
        assert_eq!(tree.children, reverse_tree.children);
        assert_eq!(tree.ordered_groups, reverse_tree.ordered_groups);
        let hosts: Vec<_> = (1..=5)
            .map(|id| host(200 + id, Some(Uuid::from_u128(id)), "Host"))
            .collect();
        let projection = project(&tree, &hosts, InventoryScope::All, &[]);
        assert_eq!(projection.visible_ids.len(), 5);
        assert_eq!(projection.groups[&PROD].subtree_count, 4);
        assert_eq!(
            project(&tree, &hosts, InventoryScope::Group(WEB), &[])
                .matched_ids
                .len(),
            2
        );
    }

    #[test]
    fn duplicate_names_addresses_and_ids_are_distinguished_or_deduplicated_by_identity() {
        let groups = vec![
            group(1, None, "Same"),
            group(1, Some(WEB), "Ignored duplicate"),
            group(2, None, "Same"),
            group(3, Some(PROD), "Child"),
        ];
        let tree = InventoryTree::new(&groups);
        assert_eq!(tree.labels[&PROD], "Same");
        assert_eq!(tree.parent_ids[&PROD], None);
        assert_eq!(tree.children[&None], vec![PROD, WEB]);
        assert_eq!(tree.ordered_groups, vec![PROD, DATA, WEB]);
        let hosts = vec![
            host(201, Some(PROD), "Same"),
            host(201, Some(WEB), "Ignored"),
            host(202, Some(WEB), "Same"),
        ];
        let projection = project(&tree, &hosts, InventoryScope::All, &[]);
        assert_eq!(projection.matched_indices, vec![0, 2]);
        assert_eq!(projection.visible_ids, ids(&[201, 202]));
        assert_eq!(tree.subtree_counts(&hosts)[&WEB], 1);
        assert_eq!(projection.groups[&PROD].subtree_ids, ids(&[201]));
    }

    #[test]
    fn sibling_order_uses_sort_order_before_name() {
        let mut zulu = group(1, None, "Zulu");
        zulu.sort_order = 0;
        let mut alpha = group(2, None, "Alpha");
        alpha.sort_order = 1;
        let tree = InventoryTree::new(&[zulu, alpha]);
        assert_eq!(tree.ordered_groups, vec![PROD, WEB]);
    }

    #[test]
    fn nil_display_rows_deleted_records_and_unselectable_hosts_have_safe_targets() {
        let tree = InventoryTree::new(&[group(1, None, "Group")]);
        let mut deleted = host(103, Some(PROD), "Deleted");
        deleted.meta.deleted_at_ms = Some(1);
        let hosts = vec![
            host(101, Some(PROD), "Selectable"),
            host(102, Some(PROD), "Unavailable"),
            host(0, Some(PROD), "Display only"),
            host(0, None, "Display root"),
            deleted,
            host(101, None, "Duplicate"),
        ];
        let projection = InventoryProjection::with_selectable(
            &tree,
            &hosts,
            InventoryScope::All,
            &HashSet::new(),
            &HashSet::new(),
            |host| host.meta.id != Uuid::from_u128(102),
        );
        assert_eq!(projection.matched_indices, vec![0, 1, 2, 3]);
        assert_eq!(projection.visible_indices.len(), 4);
        assert_eq!(projection.matched_ids, ids(&[101, 102]));
        assert_eq!(projection.groups[&PROD].subtree_count, 3);
        assert_eq!(projection.groups[&PROD].direct_ids, ids(&[101, 102]));
        assert_eq!(
            projection.targets(SelectionTarget::Group(PROD)),
            ids(&[101])
        );
        assert_eq!(projection.selectable_ids(), ids(&[101]).as_slice());
        assert!(
            projection
                .targets(SelectionTarget::Host(Uuid::nil()))
                .is_empty()
        );
        assert!(
            projection
                .targets(SelectionTarget::Host(Uuid::from_u128(103)))
                .is_empty()
        );
        let selected: HashSet<_> = ids(&[0, 101, 102, 103, 999]).into_iter().collect();
        assert_eq!(projection.batch_targets(&selected), ids(&[101]));
        assert_eq!(tree.subtree_counts(&hosts)[&PROD], 3);
    }

    #[test]
    fn native_sorted_slice_order_is_preserved_inside_each_direct_batch_and_for_batches() {
        let tree = InventoryTree::new(&[group(2, None, "B"), group(1, None, "A")]);
        let mut hosts = vec![
            host(202, Some(WEB), "Same"),
            host(209, None, "Root"),
            host(201, Some(PROD), "Same"),
            host(204, Some(WEB), "Same"),
            host(203, Some(PROD), "Same"),
        ];
        if let ProtocolConfig::Ssh(config) = &mut hosts[4].protocol {
            config.port = 2222;
        }
        let projection = project(&tree, &hosts, InventoryScope::All, &[]);
        assert_eq!(batch_indices(&projection, None), vec![1]);
        assert_eq!(batch_indices(&projection, Some(PROD)), vec![2, 4]);
        assert_eq!(batch_indices(&projection, Some(WEB)), vec![0, 3]);
        assert_eq!(projection.matched_ids, ids(&[202, 209, 201, 204, 203]));
        assert_eq!(projection.visible_ids, ids(&[209, 201, 203, 202, 204]));
        let selected = projection.matched_ids.iter().copied().collect();
        assert_eq!(projection.batch_targets(&selected), projection.matched_ids);
    }

    #[test]
    fn deep_paths_and_relative_depth_are_not_truncated_or_recursively_traversed() {
        let depth = 2048;
        let groups: Vec<_> = (1..=depth)
            .map(|index| {
                group(
                    index as u128,
                    (index > 1).then(|| Uuid::from_u128((index - 1) as u128)),
                    "Node",
                )
            })
            .collect();
        let tree = InventoryTree::new(&groups);
        let leaf = Uuid::from_u128(depth as u128);
        assert_eq!(tree.paths[&leaf].len(), depth);
        let hosts = vec![host(9000, Some(leaf), "Deep host")];
        let projection = project(&tree, &hosts, InventoryScope::All, &[]);
        assert_eq!(headers(&projection).len(), depth);
        assert_eq!(projection.visible_ids, ids(&[9000]));
        assert!(
            matches!(projection.entries.last(), Some(InventoryEntry::HostBatch { depth: value, .. })
            if *value == depth)
        );
        let scoped = project(
            &tree,
            &hosts,
            InventoryScope::Group(Uuid::from_u128(1024)),
            &[],
        );
        assert!(matches!(
            scoped.entries.last(),
            Some(InventoryEntry::HostBatch { depth: 1024, .. })
        ));
    }

    #[test]
    fn t16_path_queries_are_unicode_fuzzy_and_case_insensitive_without_connection_parsing() {
        let tree = InventoryTree::new(&[
            group(1, None, "Production"),
            group(2, Some(PROD), "数据库"),
            group(3, Some(WEB), "Read Replica"),
        ]);
        assert!(tree.matches_group_path("  PRODUCTION / 数据库 / read REPLICA  ", Some(DATA)));
        assert!(tree.matches_group_path("Prd", Some(DATA)));
        assert!(tree.matches_group_path("数据库", Some(DATA)));
        assert!(!tree.matches_group_path("不存在", Some(DATA)));
        assert!(!tree.matches_group_path(" ", Some(DATA)));
        assert!(!tree.matches_group_path("Production", None));
        assert!(!tree.matches_group_path("ssh://test@192.0.2.1", Some(DATA)));
        assert_eq!(
            tree.path_labels(DATA),
            vec!["Production", "数据库", "Read Replica"]
        );
    }

    #[test]
    fn visible_focus_falls_back_to_the_outermost_visible_folded_header() {
        let (tree, hosts) = fixture();
        let replica = Uuid::from_u128(112);
        for (scope, collapsed, expected) in [
            (InventoryScope::All, vec![DATA, REPLICAS], DATA),
            (InventoryScope::All, vec![PROD, DATA, REPLICAS], PROD),
            (
                InventoryScope::Group(DATA),
                vec![PROD, DATA, REPLICAS],
                REPLICAS,
            ),
        ] {
            let projection = project(&tree, &hosts, scope, &collapsed);
            assert!(!projection.is_visible(replica));
            assert_eq!(projection.focus_fallback(replica), Some(expected));
            assert!(projection.visible_group_ids.contains(&expected));
        }
        let opened = project(&tree, &hosts, InventoryScope::Group(DATA), &[PROD, DATA]);
        assert!(opened.is_visible(replica));
        assert_eq!(opened.focus_fallback(replica), None);
        assert!(!opened.is_visible(Uuid::nil()));
        assert_eq!(opened.focus_fallback(Uuid::from_u128(999)), None);
    }

    #[test]
    fn old_and_new_scope_projections_are_independent_of_global_shell_state() {
        let (tree, hosts) = fixture();
        let old = project(&tree, &hosts, InventoryScope::Group(PROD), &[PROD, DEV]);
        let current = project(&tree, &hosts, InventoryScope::Group(DEV), &[PROD, DEV]);
        assert_eq!(old.scope, InventoryScope::Group(PROD));
        assert_eq!(current.scope, InventoryScope::Group(DEV));
        assert_eq!(old.visible_ids.len(), 10);
        assert_eq!(current.visible_ids.len(), 5);
        assert!(
            old.visible_ids
                .iter()
                .all(|id| !current.visible_ids.contains(id))
        );
        assert_eq!(old.root_direct_ids, ids(&[104, 105, 106]));
        assert_eq!(current.root_direct_ids, ids(&[114, 115, 116]));
    }
}
