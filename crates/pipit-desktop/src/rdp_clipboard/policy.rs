//! Runtime clipboard policy filter, safety limit checks, and echo-loop suppression.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use pipit_core::{
    CoreError, CoreResult, DesktopClipboardChannelState, DesktopClipboardStatus,
    RdpClipboardFileMode, RdpClipboardMode, ResolvedRdpClipboardPolicy,
};

use crate::rdp_clipboard::formats::{PayloadKind, compute_payload_fingerprint};

/// Default TTL during which a recently written remote payload fingerprint suppresses
/// local-to-remote echo notifications (critical on platforms without sequence counters).
pub const ECHO_SUPPRESSION_TTL: Duration = Duration::from_secs(5);

const MAX_RECENT_ECHO_FINGERPRINTS: usize = 16;

#[derive(Debug, Clone, Copy)]
struct EchoFingerprint {
    digest: [u8; 32],
    recorded_at: Instant,
}

/// Stateful policy gate enforcing direction permissions, safety caps, runtime downgrade
/// rules, and remote-to-local echo-loop prevention.
#[derive(Debug, Clone)]
pub struct ClipboardPolicyFilter {
    policy: ResolvedRdpClipboardPolicy,
    channel_registered: bool,
    last_written_sequence: Option<u64>,
    recent_echoes: VecDeque<EchoFingerprint>,
    echo_ttl: Duration,
}

impl ClipboardPolicyFilter {
    /// Construct a policy filter for a session whose `CLIPRDR` static channel was or was not
    /// registered at connect time.
    pub fn new(policy: ResolvedRdpClipboardPolicy, channel_registered: bool) -> Self {
        Self::with_echo_ttl(policy, channel_registered, ECHO_SUPPRESSION_TTL)
    }

    pub fn with_echo_ttl(
        policy: ResolvedRdpClipboardPolicy,
        channel_registered: bool,
        echo_ttl: Duration,
    ) -> Self {
        let clamped_policy = if channel_registered {
            policy.with_modes(policy.clipboard_mode, policy.clipboard_file_transfer)
        } else {
            policy.with_modes(RdpClipboardMode::Disabled, RdpClipboardFileMode::Disabled)
        };
        Self {
            policy: clamped_policy,
            channel_registered,
            last_written_sequence: None,
            recent_echoes: VecDeque::new(),
            echo_ttl,
        }
    }

    pub fn policy(&self) -> ResolvedRdpClipboardPolicy {
        self.policy
    }

    pub fn channel_registered(&self) -> bool {
        self.channel_registered
    }

    /// Update clipboard and file transfer modes at runtime, enforcing direction monotonicity.
    ///
    /// Returns `CoreError::Unsupported` if the `CLIPRDR` static channel was omitted at connect
    /// time and the caller tries to enable any non-`Disabled` mode.
    pub fn update_modes(
        &mut self,
        mode: RdpClipboardMode,
        file_mode: RdpClipboardFileMode,
    ) -> CoreResult<ResolvedRdpClipboardPolicy> {
        let effective_file_mode = file_mode.clamped_for_mode(mode);
        if !self.channel_registered && mode != RdpClipboardMode::Disabled {
            return Err(CoreError::Unsupported(
                "RDP clipboard channel was disabled at connect time; enable it in host or global settings and reconnect".to_string(),
            ));
        }
        self.policy = self.policy.with_modes(mode, effective_file_mode);
        Ok(self.policy)
    }

    pub fn snapshot_status(
        &self,
        channel_state: DesktopClipboardChannelState,
        active_transfer: Option<pipit_core::DesktopClipboardTransferState>,
    ) -> DesktopClipboardStatus {
        DesktopClipboardStatus {
            channel_state,
            clipboard_mode: self.policy.clipboard_mode,
            clipboard_file_transfer: self.policy.clipboard_file_transfer,
            map_cmd_clipboard_shortcuts: self.policy.map_cmd_clipboard_shortcuts,
            max_type_clipboard_chars: self.policy.max_type_clipboard_chars,
            active_transfer,
        }
    }

    // -- Direction gating ----------------------------------------------------

    pub fn allows_local_to_remote_text(&self) -> bool {
        self.channel_registered && self.policy.clipboard_mode.allows_local_to_remote()
    }

    pub fn allows_local_to_remote_image(&self) -> bool {
        self.channel_registered && self.policy.clipboard_mode.allows_local_to_remote()
    }

    pub fn allows_remote_to_local_text(&self) -> bool {
        self.channel_registered && self.policy.clipboard_mode.allows_remote_to_local()
    }

    pub fn allows_remote_to_local_image(&self) -> bool {
        self.channel_registered && self.policy.clipboard_mode.allows_remote_to_local()
    }

    pub fn allows_local_to_remote_files(&self) -> bool {
        self.channel_registered
            && self.policy.clipboard_mode.allows_local_to_remote()
            && self.policy.clipboard_file_transfer.allows_local_to_remote()
    }

    pub fn allows_remote_to_local_files(&self) -> bool {
        self.channel_registered
            && self.policy.clipboard_mode.allows_remote_to_local()
            && self.policy.clipboard_file_transfer.allows_remote_to_local()
    }

    // -- Safety limit checks -------------------------------------------------

    pub fn check_text_size(&self, utf8_byte_len: usize) -> Result<(), String> {
        let limit = self.policy.max_text_bytes;
        if utf8_byte_len > limit {
            Err(format!(
                "Clipboard text exceeds limit ({utf8_byte_len} bytes > {limit} bytes)"
            ))
        } else {
            Ok(())
        }
    }

    /// Maximum raw wire bytes accepted for `CF_UNICODETEXT` before decoding (UTF-16LE expansion
    /// is at most 2 bytes per UTF-8 byte for BMP, plus trailing NUL; allow surrogate pairs cleanly).
    pub fn max_utf16_wire_bytes(&self) -> usize {
        self.policy
            .max_text_bytes
            .saturating_mul(2)
            .saturating_add(4)
    }

    pub fn check_image_size(&self, byte_len: usize) -> Result<(), String> {
        let limit = self.policy.max_image_bytes;
        if byte_len > limit {
            Err(format!(
                "Clipboard image exceeds limit ({byte_len} bytes > {limit} bytes)"
            ))
        } else {
            Ok(())
        }
    }

    pub fn check_type_clipboard_chars(&self, normalized_text: &str) -> Result<usize, String> {
        let char_count = normalized_text.chars().count();
        let limit = self.policy.max_type_clipboard_chars;
        if char_count > limit {
            Err(format!(
                "Type Clipboard text exceeds limit ({char_count} chars > {limit} chars)"
            ))
        } else {
            Ok(char_count)
        }
    }

    // -- Echo-loop suppression -----------------------------------------------

    /// Record the SHA-256 fingerprint of a payload that we are about to write to the local OS
    /// clipboard from the remote desktop. Recording the digest *before* the OS write eliminates
    /// races where the watcher fires before the write returns.
    pub fn record_remote_write_fingerprint(&mut self, kind: PayloadKind, bytes: &[u8]) {
        self.record_remote_write_fingerprint_at(kind, bytes, Instant::now());
    }

    pub fn record_remote_write_fingerprint_at(
        &mut self,
        kind: PayloadKind,
        bytes: &[u8],
        now: Instant,
    ) {
        self.prune_expired_echoes(now);
        let digest = compute_payload_fingerprint(kind, bytes);
        if self.recent_echoes.len() >= MAX_RECENT_ECHO_FINGERPRINTS {
            self.recent_echoes.pop_front();
        }
        self.recent_echoes.push_back(EchoFingerprint {
            digest,
            recorded_at: now,
        });
    }

    /// Record the OS clipboard sequence number returned after writing remote content locally.
    pub fn record_remote_write_sequence(&mut self, sequence: Option<u64>) {
        if sequence.is_some() {
            self.last_written_sequence = sequence;
        }
    }

    /// Returns `true` if a local clipboard change notification matches the OS sequence number
    /// of our most recent remote-to-local write.
    pub fn is_echo_sequence(&self, sequence: Option<u64>) -> bool {
        match (self.last_written_sequence, sequence) {
            (Some(written), Some(observed)) => written == observed,
            _ => false,
        }
    }

    /// Returns `true` if a local clipboard snapshot matches either the last written OS sequence
    /// number or a non-expired fingerprint of a recent remote-to-local write.
    pub fn should_suppress_local_snapshot(
        &mut self,
        sequence: Option<u64>,
        kind: PayloadKind,
        bytes: &[u8],
    ) -> bool {
        self.should_suppress_local_snapshot_at(sequence, kind, bytes, Instant::now())
    }

    pub fn should_suppress_local_snapshot_at(
        &mut self,
        sequence: Option<u64>,
        kind: PayloadKind,
        bytes: &[u8],
        now: Instant,
    ) -> bool {
        self.prune_expired_echoes(now);
        if self.is_echo_sequence(sequence) {
            return true;
        }
        let digest = compute_payload_fingerprint(kind, bytes);
        self.recent_echoes
            .iter()
            .any(|entry| entry.digest == digest)
    }

    fn prune_expired_echoes(&mut self, now: Instant) {
        while let Some(front) = self.recent_echoes.front() {
            if now.saturating_duration_since(front.recorded_at) >= self.echo_ttl {
                self.recent_echoes.pop_front();
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_policy(
        mode: RdpClipboardMode,
        file_mode: RdpClipboardFileMode,
    ) -> ResolvedRdpClipboardPolicy {
        ResolvedRdpClipboardPolicy {
            clipboard_mode: mode,
            clipboard_file_transfer: file_mode.clamped_for_mode(mode),
            map_cmd_clipboard_shortcuts: false,
            max_text_bytes: 128,
            max_image_bytes: 256,
            max_file_count: 10,
            max_file_total_bytes: 1024,
            max_type_clipboard_chars: 16,
        }
    }

    #[test]
    fn direction_gating_respects_mode_and_file_mode() {
        let bi = ClipboardPolicyFilter::new(
            test_policy(
                RdpClipboardMode::Bidirectional,
                RdpClipboardFileMode::Bidirectional,
            ),
            true,
        );
        assert!(bi.allows_local_to_remote_text());
        assert!(bi.allows_remote_to_local_text());
        assert!(bi.allows_local_to_remote_image());
        assert!(bi.allows_remote_to_local_image());
        assert!(bi.allows_local_to_remote_files());
        assert!(bi.allows_remote_to_local_files());

        let l2r = ClipboardPolicyFilter::new(
            test_policy(
                RdpClipboardMode::LocalToRemoteOnly,
                RdpClipboardFileMode::Bidirectional,
            ),
            true,
        );
        assert!(l2r.allows_local_to_remote_text());
        assert!(!l2r.allows_remote_to_local_text());
        assert!(l2r.allows_local_to_remote_image());
        assert!(!l2r.allows_remote_to_local_image());
        assert!(l2r.allows_local_to_remote_files());
        assert!(!l2r.allows_remote_to_local_files());

        let disabled = ClipboardPolicyFilter::new(
            test_policy(
                RdpClipboardMode::Bidirectional,
                RdpClipboardFileMode::Bidirectional,
            ),
            false,
        );
        assert!(!disabled.allows_local_to_remote_text());
        assert!(!disabled.allows_remote_to_local_text());
        assert!(!disabled.allows_local_to_remote_files());
        assert_eq!(disabled.policy().clipboard_mode, RdpClipboardMode::Disabled);
    }

    #[test]
    fn runtime_update_enforces_monotonicity_and_rejects_unregistered_channel() {
        let mut filter = ClipboardPolicyFilter::new(
            test_policy(
                RdpClipboardMode::Bidirectional,
                RdpClipboardFileMode::Bidirectional,
            ),
            true,
        );
        let updated = filter
            .update_modes(
                RdpClipboardMode::LocalToRemoteOnly,
                RdpClipboardFileMode::Bidirectional,
            )
            .unwrap();
        assert_eq!(updated.clipboard_mode, RdpClipboardMode::LocalToRemoteOnly);
        assert_eq!(
            updated.clipboard_file_transfer,
            RdpClipboardFileMode::LocalToRemoteOnly
        );

        let paused = filter
            .update_modes(
                RdpClipboardMode::Disabled,
                RdpClipboardFileMode::LocalToRemoteOnly,
            )
            .unwrap();
        assert_eq!(paused.clipboard_mode, RdpClipboardMode::Disabled);
        assert_eq!(
            paused.clipboard_file_transfer,
            RdpClipboardFileMode::Disabled
        );

        // Channel omitted at connect time cannot be enabled later without reconnect.
        let mut disabled_connect = ClipboardPolicyFilter::new(
            test_policy(RdpClipboardMode::Disabled, RdpClipboardFileMode::Disabled),
            false,
        );
        let err = disabled_connect
            .update_modes(
                RdpClipboardMode::Bidirectional,
                RdpClipboardFileMode::Disabled,
            )
            .unwrap_err();
        assert!(matches!(err, CoreError::Unsupported(_)));
        assert!(
            disabled_connect
                .update_modes(RdpClipboardMode::Disabled, RdpClipboardFileMode::Disabled)
                .is_ok()
        );
    }

    #[test]
    fn size_limits_enforce_text_image_and_type_clipboard_caps() {
        let filter = ClipboardPolicyFilter::new(
            test_policy(
                RdpClipboardMode::Bidirectional,
                RdpClipboardFileMode::Disabled,
            ),
            true,
        );
        assert!(filter.check_text_size(128).is_ok());
        assert!(filter.check_text_size(129).is_err());

        assert!(filter.check_image_size(256).is_ok());
        assert!(filter.check_image_size(257).is_err());

        assert_eq!(filter.check_type_clipboard_chars("你好世界").unwrap(), 4);
        assert!(
            filter
                .check_type_clipboard_chars("12345678901234567")
                .is_err()
        );
    }

    #[test]
    fn echo_suppression_matches_sequence_and_fingerprint_ttl() {
        let ttl = Duration::from_secs(2);
        let mut filter = ClipboardPolicyFilter::with_echo_ttl(
            test_policy(
                RdpClipboardMode::Bidirectional,
                RdpClipboardFileMode::Disabled,
            ),
            true,
            ttl,
        );
        let t0 = Instant::now();
        filter.record_remote_write_fingerprint_at(PayloadKind::Text, b"hello", t0);
        filter.record_remote_write_sequence(Some(42));

        assert!(filter.is_echo_sequence(Some(42)));
        assert!(!filter.is_echo_sequence(Some(43)));
        assert!(!filter.is_echo_sequence(None));

        // Same sequence suppressed.
        assert!(filter.should_suppress_local_snapshot_at(
            Some(42),
            PayloadKind::Text,
            b"different",
            t0 + Duration::from_millis(100),
        ));
        // Same fingerprint suppressed even with no sequence (Linux) or new sequence.
        assert!(filter.should_suppress_local_snapshot_at(
            None,
            PayloadKind::Text,
            b"hello",
            t0 + Duration::from_millis(500),
        ));
        // Different payload kind with identical bytes is not suppressed.
        assert!(!filter.should_suppress_local_snapshot_at(
            None,
            PayloadKind::ImagePng,
            b"hello",
            t0 + Duration::from_millis(500),
        ));
        // After TTL expires, fingerprint suppression clears.
        assert!(!filter.should_suppress_local_snapshot_at(
            None,
            PayloadKind::Text,
            b"hello",
            t0 + ttl + Duration::from_millis(1),
        ));
    }
}
