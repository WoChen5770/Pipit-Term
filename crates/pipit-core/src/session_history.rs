//! UI-independent projection of connection attempts. IDs never depend on names or timestamps.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::SessionId;

pub fn destination_fingerprint(protocol: &str, address: &str) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "{:x}",
        Sha256::digest(format!("{protocol}\0{}", address.trim()).as_bytes())
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySessionSummary {
    pub attempt: ConnectionAttempt,
    pub session: SessionId,
    pub title: String,
    pub protocol: String,
    pub start_ms: u64,
    pub destination_fingerprint: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConnectionAttempt {
    pub id: Uuid,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineState {
    Connecting,
    Running,
    Ended,
    Disconnected,
    Failed,
    Cancelled,
}

impl TimelineState {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Connecting | Self::Running)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RecordingAvailability {
    #[default]
    None,
    Complete,
    Partial,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineEntry {
    pub attempt: ConnectionAttempt,
    pub session: SessionId,
    pub host_id: Option<Uuid>,
    pub title: String,
    pub protocol: String,
    /// Resolved only from an unlocked source. Legacy connection logs need no address.
    pub address: String,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub elapsed_ms: Option<u64>,
    pub state: TimelineState,
    pub recording: RecordingAvailability,
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TimelineStatusFilter {
    #[default]
    All,
    Recorded,
    Active,
}

#[derive(Debug, Clone, Default)]
pub struct TimelineFilter {
    pub host_id: Option<Uuid>,
    pub status: TimelineStatusFilter,
    pub query: String,
}

impl TimelineFilter {
    pub fn is_empty(&self) -> bool {
        self.host_id.is_none()
            && self.status == TimelineStatusFilter::All
            && self.query.trim().is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct TimelineGroup {
    /// The adapter supplies a local calendar date; the core never assumes a timezone.
    pub date: String,
    pub entries: Vec<TimelineEntry>,
}

/// Merge active, archived and retained-content summaries by attempt, then intersect filters.
/// An archived state wins over a stale active snapshot, regardless of source order.
pub fn project_timeline(
    entries: impl IntoIterator<Item = TimelineEntry>,
    filter: &TimelineFilter,
    unlocked: bool,
    local_date: impl Fn(u64) -> String,
) -> Vec<TimelineGroup> {
    if !unlocked {
        return Vec::new();
    }
    let mut unique: HashMap<Uuid, TimelineEntry> = HashMap::new();
    for entry in entries {
        match unique.get_mut(&entry.attempt.id) {
            Some(previous) => {
                let recording = if previous.recording != RecordingAvailability::None {
                    previous.recording
                } else {
                    entry.recording
                };
                let commands = if previous.commands.is_empty() {
                    entry.commands.clone()
                } else {
                    previous.commands.clone()
                };
                if previous.state.is_active() || !entry.state.is_active() {
                    *previous = entry;
                }
                previous.recording = recording;
                previous.commands = commands;
            }
            None => {
                unique.insert(entry.attempt.id, entry);
            }
        }
    }
    let query = filter.query.trim().to_lowercase();
    let mut rows: Vec<_> = unique
        .into_values()
        .filter(|entry| {
            filter.host_id.is_none_or(|id| entry.host_id == Some(id))
                && match filter.status {
                    TimelineStatusFilter::All => true,
                    TimelineStatusFilter::Recorded => matches!(
                        entry.recording,
                        RecordingAvailability::Complete | RecordingAvailability::Partial
                    ),
                    TimelineStatusFilter::Active => entry.state.is_active(),
                }
                && (query.is_empty()
                    || entry.title.to_lowercase().contains(&query)
                    || entry.address.to_lowercase().contains(&query)
                    || entry
                        .commands
                        .iter()
                        .any(|text| text.to_lowercase().contains(&query)))
        })
        .collect();
    rows.sort_by(|left, right| {
        right
            .start_ms
            .cmp(&left.start_ms)
            .then_with(|| left.attempt.id.cmp(&right.attempt.id))
    });
    let mut groups: Vec<TimelineGroup> = Vec::new();
    for entry in rows {
        let date = local_date(entry.start_ms);
        if let Some(group) = groups.last_mut()
            && group.date == date
        {
            group.entries.push(entry);
        } else {
            groups.push(TimelineGroup {
                date,
                entries: vec![entry],
            });
        }
    }
    groups
}

/// This check deliberately cannot choose a different session on the same host.
pub fn exact_running_attempt(
    row: &TimelineEntry,
    session: SessionId,
    attempt: ConnectionAttempt,
    running: bool,
) -> bool {
    running
        && row.state == TimelineState::Running
        && row.session == session
        && row.attempt == attempt
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: u128, time: u64, host: Uuid) -> TimelineEntry {
        TimelineEntry {
            attempt: ConnectionAttempt {
                id: Uuid::from_u128(id),
                generation: id as u64,
            },
            session: SessionId::new(),
            host_id: Some(host),
            title: "Same name".into(),
            protocol: "SSH".into(),
            address: String::new(),
            start_ms: time,
            end_ms: Some(time + 10),
            elapsed_ms: Some(10),
            state: TimelineState::Ended,
            recording: RecordingAvailability::None,
            commands: Vec::new(),
        }
    }

    #[test]
    fn repeated_concurrent_and_archived_attempts_are_stable() {
        let host = Uuid::new_v4();
        let archived = row(3, 1500, host);
        let mut live = archived.clone();
        live.state = TimelineState::Running;
        live.recording = RecordingAvailability::Partial;
        let rows = vec![
            row(1, 900, host),
            live,
            row(2, 1100, host),
            archived,
            row(4, 100, host),
        ];
        let groups = project_timeline(rows, &TimelineFilter::default(), true, |ms| {
            (ms / 500).to_string()
        });
        let ids: Vec<_> = groups
            .iter()
            .flat_map(|g| &g.entries)
            .map(|e| e.attempt.id.as_u128())
            .collect();
        assert_eq!(ids, [3, 2, 1, 4]);
        assert_eq!(groups[0].entries[0].state, TimelineState::Ended);
        assert_eq!(
            groups[0].entries[0].recording,
            RecordingAvailability::Partial
        );
    }

    #[test]
    fn filters_intersect_by_id_and_lock_revokes_everything() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let mut first = row(1, 100, a);
        first.recording = RecordingAvailability::Complete;
        first.commands.push("docker logs nginx".into());
        let mut second = first.clone();
        second.attempt.id = Uuid::from_u128(2);
        second.host_id = Some(b);
        let filter = TimelineFilter {
            host_id: Some(a),
            status: TimelineStatusFilter::Recorded,
            query: "NGINX".into(),
        };
        assert_eq!(
            project_timeline([first.clone(), second], &filter, true, |_| "today".into())[0]
                .entries
                .len(),
            1
        );
        assert!(project_timeline([first], &filter, false, |_| "today".into()).is_empty());
    }

    #[test]
    fn equal_timestamps_and_reused_session_ids_never_change_focus_target() {
        let mut a = row(2, 100, Uuid::new_v4());
        let mut b = a.clone();
        b.attempt = ConnectionAttempt {
            id: Uuid::from_u128(1),
            generation: 3,
        };
        a.state = TimelineState::Running;
        b.state = TimelineState::Running;
        assert!(!exact_running_attempt(&a, b.session, b.attempt, true));
        assert!(!exact_running_attempt(&a, a.session, a.attempt, false));
        assert!(exact_running_attempt(&a, a.session, a.attempt, true));
        let groups = project_timeline([a, b], &TimelineFilter::default(), true, |_| "today".into());
        assert_eq!(groups[0].entries[0].attempt.id, Uuid::from_u128(1));
    }
}
