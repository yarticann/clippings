use std::time::Duration;

/// A failure that the backend adapter has positively identified.
///
/// A missing frame by itself is deliberately not a failure: WGC is event-driven
/// and may be quiet when the captured image is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimaryFailureReason {
    StartupFailed,
    SessionClosed,
    DeviceRemoved,
    FrameProcessingFailed,
    ConfirmedSustainedStall,
    RestartFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureBackendState {
    PrimaryHealthy,
    RestartingPrimary,
    StartingFallback,
    FallbackActive,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureAction {
    RestartPrimary {
        attempt: u8,
        reason: PrimaryFailureReason,
    },
    ActivateFallback {
        failed_restarts: u8,
        reason: PrimaryFailureReason,
    },
    NotifyFallbackActivated,
    RecordFallbackActivated,
    CaptureUnavailable,
}

#[derive(Debug, Clone, Copy)]
pub struct CaptureHealthPolicy {
    /// Number of primary restart attempts allowed before switching to fallback.
    pub max_primary_restarts: u8,
    /// How long the primary must remain healthy before its restart budget resets.
    pub stable_period: Duration,
}

impl Default for CaptureHealthPolicy {
    fn default() -> Self {
        Self {
            max_primary_restarts: 2,
            stable_period: Duration::from_secs(10),
        }
    }
}

/// Framework-neutral primary/fallback recovery policy.
///
/// This type does not decide that a frame gap is a failure. The capture adapter
/// must report a concrete backend error or a sustained stall corroborated by an
/// independent source-activity signal. That prevents an idle/static screen or
/// one missed frame from needlessly restarting capture.
pub struct CaptureHealth {
    policy: CaptureHealthPolicy,
    state: CaptureBackendState,
    restart_attempts: u8,
    healthy_since: Duration,
}

impl CaptureHealth {
    pub fn new(policy: CaptureHealthPolicy, now: Duration) -> Self {
        Self {
            policy,
            state: CaptureBackendState::PrimaryHealthy,
            restart_attempts: 0,
            healthy_since: now,
        }
    }

    pub fn state(&self) -> CaptureBackendState {
        self.state
    }

    pub fn restart_attempts(&self) -> u8 {
        self.restart_attempts
    }

    /// Called for an actual primary-backend frame. Ordinary elapsed time
    /// without a frame does not cause a restart or fallback.
    pub fn observe_primary_frame(&mut self, now: Duration) {
        if self.state == CaptureBackendState::PrimaryHealthy
            && now.saturating_sub(self.healthy_since) >= self.policy.stable_period
        {
            self.restart_attempts = 0;
            self.healthy_since = now;
        }
    }

    /// Reports a positively identified primary-backend failure.
    pub fn primary_failed(&mut self, reason: PrimaryFailureReason) -> Vec<CaptureAction> {
        if self.state != CaptureBackendState::PrimaryHealthy {
            return Vec::new();
        }
        self.schedule_restart_or_fallback(reason)
    }

    /// Completes the asynchronous primary restart operation.
    ///
    /// A successful restart returns to the primary state, but its retry budget
    /// is only cleared after a stable period of actual frame delivery.
    pub fn primary_restart_result(&mut self, now: Duration, succeeded: bool) -> Vec<CaptureAction> {
        if self.state != CaptureBackendState::RestartingPrimary {
            return Vec::new();
        }

        if succeeded {
            self.state = CaptureBackendState::PrimaryHealthy;
            self.healthy_since = now;
            Vec::new()
        } else {
            self.schedule_restart_or_fallback(PrimaryFailureReason::RestartFailed)
        }
    }

    /// Reports whether the one permitted fallback backend started successfully.
    pub fn fallback_start_result(&mut self, succeeded: bool) -> Vec<CaptureAction> {
        if self.state != CaptureBackendState::StartingFallback {
            return Vec::new();
        }

        if succeeded {
            self.state = CaptureBackendState::FallbackActive;
            vec![
                CaptureAction::NotifyFallbackActivated,
                CaptureAction::RecordFallbackActivated,
            ]
        } else {
            self.state = CaptureBackendState::Unavailable;
            vec![CaptureAction::CaptureUnavailable]
        }
    }

    fn schedule_restart_or_fallback(&mut self, reason: PrimaryFailureReason) -> Vec<CaptureAction> {
        if self.restart_attempts < self.policy.max_primary_restarts {
            self.restart_attempts += 1;
            self.state = CaptureBackendState::RestartingPrimary;
            vec![CaptureAction::RestartPrimary {
                attempt: self.restart_attempts,
                reason,
            }]
        } else {
            self.state = CaptureBackendState::StartingFallback;
            vec![CaptureAction::ActivateFallback {
                failed_restarts: self.restart_attempts,
                reason,
            }]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn health() -> CaptureHealth {
        CaptureHealth::new(CaptureHealthPolicy::default(), Duration::ZERO)
    }

    #[test]
    fn a_long_frame_gap_alone_never_triggers_recovery() {
        let mut health = health();

        // WGC can legitimately be quiet while the image is unchanged.
        health.observe_primary_frame(Duration::from_secs(45));

        assert_eq!(health.state(), CaptureBackendState::PrimaryHealthy);
        assert_eq!(health.restart_attempts(), 0);
    }

    #[test]
    fn startup_failure_and_confirmed_stall_are_explicit_recovery_signals() {
        for reason in [
            PrimaryFailureReason::StartupFailed,
            PrimaryFailureReason::ConfirmedSustainedStall,
        ] {
            let mut health = health();
            assert_eq!(
                health.primary_failed(reason),
                vec![CaptureAction::RestartPrimary { attempt: 1, reason }]
            );
        }
    }

    #[test]
    fn one_primary_failure_requests_only_one_restart() {
        let mut health = health();

        let actions = health.primary_failed(PrimaryFailureReason::SessionClosed);

        assert_eq!(
            actions,
            vec![CaptureAction::RestartPrimary {
                attempt: 1,
                reason: PrimaryFailureReason::SessionClosed,
            }]
        );
        assert_eq!(health.state(), CaptureBackendState::RestartingPrimary);
    }

    #[test]
    fn successful_restart_needs_stable_frames_before_budget_resets() {
        let mut health = health();

        health.primary_failed(PrimaryFailureReason::DeviceRemoved);
        assert!(
            health
                .primary_restart_result(Duration::from_secs(1), true)
                .is_empty()
        );

        health.observe_primary_frame(Duration::from_secs(5));
        assert_eq!(health.restart_attempts(), 1);

        health.observe_primary_frame(Duration::from_secs(12));
        assert_eq!(health.restart_attempts(), 0);
        assert_eq!(health.state(), CaptureBackendState::PrimaryHealthy);
    }

    #[test]
    fn two_failed_primary_restarts_activate_fallback_and_emit_both_side_effects() {
        let mut health = health();

        let first = health.primary_failed(PrimaryFailureReason::SessionClosed);
        assert_eq!(first.len(), 1);
        assert!(
            health
                .primary_restart_result(Duration::from_secs(1), false)
                .iter()
                .any(|action| matches!(action, CaptureAction::RestartPrimary { attempt: 2, .. }))
        );

        let fallback = health.primary_restart_result(Duration::from_secs(2), false);
        assert_eq!(
            fallback,
            vec![CaptureAction::ActivateFallback {
                failed_restarts: 2,
                reason: PrimaryFailureReason::RestartFailed,
            }]
        );
        assert_eq!(health.state(), CaptureBackendState::StartingFallback);
        assert_eq!(
            health.fallback_start_result(true),
            vec![
                CaptureAction::NotifyFallbackActivated,
                CaptureAction::RecordFallbackActivated,
            ]
        );
        assert_eq!(health.state(), CaptureBackendState::FallbackActive);
    }

    #[test]
    fn fallback_failure_marks_capture_unavailable() {
        let mut health = health();

        health.primary_failed(PrimaryFailureReason::SessionClosed);
        health.primary_restart_result(Duration::from_secs(1), false);
        health.primary_restart_result(Duration::from_secs(2), false);

        assert_eq!(
            health.fallback_start_result(false),
            vec![CaptureAction::CaptureUnavailable]
        );
        assert_eq!(health.state(), CaptureBackendState::Unavailable);
    }

    #[test]
    fn stable_primary_recovery_resets_attempts_before_a_later_failure() {
        let mut health = health();

        health.primary_failed(PrimaryFailureReason::SessionClosed);
        health.primary_restart_result(Duration::from_secs(1), true);
        health.observe_primary_frame(Duration::from_secs(12));

        let later = health.primary_failed(PrimaryFailureReason::FrameProcessingFailed);
        assert_eq!(
            later,
            vec![CaptureAction::RestartPrimary {
                attempt: 1,
                reason: PrimaryFailureReason::FrameProcessingFailed,
            }]
        );
    }
}
