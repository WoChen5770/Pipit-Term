use pipit_core::MoshPredictionPolicy;

/// Tentative local-echo predicted glyph positioned at `(row, col)` with subtle underline styling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PredictedGlyph {
    pub row: usize,
    pub col: usize,
    pub ch: char,
    pub epoch: u64,
}

/// Manages Mosh local-echo predictions with policy gating, authoritative reconciliation,
/// and immediate rollback when remote echo turns off (e.g., password prompts).
#[derive(Debug, Default)]
pub struct PredictionOverlay {
    policy: MoshPredictionPolicy,
    echo_suppressed: bool,
    epoch: u64,
    pending: Vec<PredictedGlyph>,
}

impl PredictionOverlay {
    pub fn new(policy: MoshPredictionPolicy) -> Self {
        Self {
            policy,
            echo_suppressed: false,
            epoch: 0,
            pending: Vec::new(),
        }
    }

    pub fn set_policy(&mut self, policy: MoshPredictionPolicy) {
        self.policy = policy;
        if matches!(policy, MoshPredictionPolicy::Never) {
            self.pending.clear();
        }
    }

    /// Record a tentative printable character prediction at `(cursor_row, cursor_col)`.
    pub fn predict_char(&mut self, cursor_row: usize, cursor_col: usize, ch: char, rtt_ms: u64) {
        if self.echo_suppressed || ch.is_control() {
            return;
        }
        let allow = match self.policy {
            MoshPredictionPolicy::Never => false,
            MoshPredictionPolicy::Always | MoshPredictionPolicy::Experimental => true,
            MoshPredictionPolicy::Adaptive => rtt_ms >= 30,
        };
        if !allow {
            return;
        }
        let col = cursor_col + self.pending.len();
        self.epoch += 1;
        self.pending.push(PredictedGlyph {
            row: cursor_row,
            col,
            ch,
            epoch: self.epoch,
        });
    }

    /// Reconcile pending predictions against an authoritative server echo frame.
    /// If `remote_echo_matched` is false (e.g., password prompt / echo-off), roll back immediately.
    pub fn reconcile_server_frame(&mut self, confirmed_count: usize, remote_echo_matched: bool) {
        if !remote_echo_matched {
            self.echo_suppressed = true;
            self.pending.clear();
            return;
        }
        self.echo_suppressed = false;
        let drain = confirmed_count.min(self.pending.len());
        self.pending.drain(..drain);
    }

    /// Re-enable prediction after a password prompt completes (e.g., on Enter).
    pub fn reset_suppression(&mut self) {
        self.echo_suppressed = false;
        self.pending.clear();
    }

    pub fn pending(&self) -> &[PredictedGlyph] {
        &self.pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prediction_overlay_adaptive_reconcile_and_echo_off_rollback() {
        let mut pred = PredictionOverlay::new(MoshPredictionPolicy::Adaptive);
        // Low RTT (<30ms) suppresses adaptive prediction
        pred.predict_char(0, 5, 'a', 10);
        assert!(pred.pending().is_empty());

        // High RTT (>=30ms) predicts tentative glyphs
        pred.predict_char(0, 5, 'l', 80);
        pred.predict_char(0, 5, 's', 80);
        assert_eq!(pred.pending().len(), 2);
        assert_eq!(pred.pending()[0].col, 5);
        assert_eq!(pred.pending()[1].col, 6);

        // Confirm first char
        pred.reconcile_server_frame(1, true);
        assert_eq!(pred.pending().len(), 1);
        assert_eq!(pred.pending()[0].ch, 's');

        // Echo-off rollback clears immediately and suppresses further predictions
        pred.reconcile_server_frame(0, false);
        assert!(pred.pending().is_empty());
        pred.predict_char(0, 6, 'p', 120);
        assert!(pred.pending().is_empty());
    }
}
