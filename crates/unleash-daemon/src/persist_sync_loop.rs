// SPDX-License-Identifier: Apache-2.0
//! Classification typée, backoff borné et anti-spam de la boucle de synchronisation `SQLite`
//! périodique (`AUD-UNL-003` / `Mandat 193 §1.C`).

use std::time::{Duration, Instant};

use unleash_store::StoreError;

/// Plafond de backoff entre deux tentatives sur erreur transitoire.
pub(super) const MAX_TRANSIENT_BACKOFF: Duration = Duration::from_secs(60);
/// Intervalle minimal entre deux logs `warn` identiques sur erreur transitoire.
pub(super) const TRANSIENT_WARN_MIN_INTERVAL: Duration = Duration::from_secs(60);
/// Intervalle de sonde longue lorsqu'une divergence structurelle permanente est verrouillée.
pub(super) const PERMANENT_PROBE_INTERVAL: Duration = Duration::from_secs(900);

/// Nature classifiée d'un échec de synchronisation périodique.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PersistSyncErrorClass {
    /// Divergence ou corruption structurelle non résoluble par retry aveugle.
    Permanent {
        /// Code d'erreur OVPT Logs v2 (`SCREAMING_SNAKE_CASE`).
        error_code: &'static str,
    },
    /// Échec transitoire (E/S NFS, verrou occupé, indisponibilité momentanée).
    Transient {
        /// Code d'erreur OVPT Logs v2 (`SCREAMING_SNAKE_CASE`).
        error_code: &'static str,
    },
}

/// Classe un [`StoreError`] issu de `sync_live_snapshot` entre permanent et transitoire.
#[must_use]
pub(super) fn classify_persist_sync_error(err: &StoreError) -> PersistSyncErrorClass {
    match err {
        StoreError::StaleFence { message, .. } => {
            if message.to_ascii_lowercase().contains("fork") {
                PersistSyncErrorClass::Permanent {
                    error_code: "PERSIST_SYNC_LEDGER_FORK",
                }
            } else {
                PersistSyncErrorClass::Permanent {
                    error_code: "PERSIST_SYNC_STALE_FENCE",
                }
            }
        }
        StoreError::StaleAuthorityGeneration { .. } => PersistSyncErrorClass::Permanent {
            error_code: "PERSIST_SYNC_STALE_FENCE",
        },
        StoreError::StorageCorrupt(_) => PersistSyncErrorClass::Permanent {
            error_code: "PERSIST_SYNC_STORAGE_CORRUPT",
        },
        StoreError::RestoreIncomplete(_) => PersistSyncErrorClass::Permanent {
            error_code: "PERSIST_SYNC_RESTORE_INCOMPLETE",
        },
        StoreError::StorageBusy(_) => PersistSyncErrorClass::Transient {
            error_code: "PERSIST_SYNC_STORAGE_BUSY",
        },
        _ => PersistSyncErrorClass::Transient {
            error_code: "PERSIST_SYNC_TRANSIENT_FAILURE",
        },
    }
}

/// Action de journalisation décidée pour un cycle en échec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SyncLogAction {
    /// Émettre un `tracing::error!` (premier constat d'une erreur permanente ou changement de code).
    EmitPermanentError {
        /// Code d'erreur OVPT Logs v2.
        error_code: &'static str,
    },
    /// Émettre un `tracing::warn!` (premier constat ou fenêtre de rate-limiting échue).
    EmitTransientWarn {
        /// Code d'erreur OVPT Logs v2.
        error_code: &'static str,
        /// Nombre d'avertissements supprimés depuis la dernière émission.
        suppressed_warnings: u64,
    },
    /// Ne rien journaliser sur ce cycle (verrou permanent déjà signalé ou rate-limit actif).
    Suppress,
}

/// Décision complète d'un cycle en échec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SyncErrorDecision {
    /// Délai avant la prochaine vérification.
    pub(super) next_delay: Duration,
    /// Action de log retenue.
    pub(super) log_action: SyncLogAction,
}

/// Notice de reprise émise lorsqu'une synchronisation réussit après un épisode en échec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RecoveryNotice {
    /// Nombre d'échecs consécutifs précédant la reprise.
    pub(super) prior_failures: u64,
    /// Nombre d'avertissements supprimés durant l'épisode.
    pub(super) suppressed_warnings: u64,
}

/// Machine d'état de reprise et d'anti-spam pour la tâche `persist_sync`.
#[derive(Debug)]
pub(super) struct PersistSyncRetryState {
    base_interval: Duration,
    consecutive_failures: u64,
    permanent_latched_code: Option<&'static str>,
    last_warn_at: Option<Instant>,
    suppressed_warnings: u64,
}

impl PersistSyncRetryState {
    #[must_use]
    pub(super) const fn new(base_interval: Duration) -> Self {
        Self {
            base_interval,
            consecutive_failures: 0,
            permanent_latched_code: None,
            last_warn_at: None,
            suppressed_warnings: 0,
        }
    }

    /// Intervalle nominal après un cycle sans erreur.
    #[must_use]
    pub(super) const fn base_interval(&self) -> Duration {
        self.base_interval
    }

    /// Enregistre un succès et réinitialise le backoff / verrou permanent.
    pub(super) fn on_success(&mut self) -> Option<RecoveryNotice> {
        let notice = if self.consecutive_failures > 0 || self.permanent_latched_code.is_some() {
            Some(RecoveryNotice {
                prior_failures: self.consecutive_failures,
                suppressed_warnings: self.suppressed_warnings,
            })
        } else {
            None
        };
        self.consecutive_failures = 0;
        self.permanent_latched_code = None;
        self.last_warn_at = None;
        self.suppressed_warnings = 0;
        notice
    }

    /// Calcule la politique de log et le prochain délai sur échec.
    pub(super) fn on_error(&mut self, err: &StoreError, now: Instant) -> SyncErrorDecision {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        match classify_persist_sync_error(err) {
            PersistSyncErrorClass::Permanent { error_code } => {
                let log_action = if self.permanent_latched_code == Some(error_code) {
                    self.suppressed_warnings = self.suppressed_warnings.saturating_add(1);
                    SyncLogAction::Suppress
                } else {
                    self.permanent_latched_code = Some(error_code);
                    SyncLogAction::EmitPermanentError { error_code }
                };
                SyncErrorDecision {
                    next_delay: PERMANENT_PROBE_INTERVAL.max(self.base_interval),
                    log_action,
                }
            }
            PersistSyncErrorClass::Transient { error_code } => {
                self.permanent_latched_code = None;
                let shift =
                    u32::try_from(self.consecutive_failures.saturating_sub(1).min(6)).unwrap_or(6);
                let factor = 1_u32.checked_shl(shift).unwrap_or(64);
                let ceiling = MAX_TRANSIENT_BACKOFF.max(self.base_interval);
                let next_delay = self.base_interval.saturating_mul(factor).min(ceiling);
                let should_log = self.last_warn_at.is_none_or(|prev| {
                    now.saturating_duration_since(prev) >= TRANSIENT_WARN_MIN_INTERVAL
                });
                let log_action = if should_log {
                    let suppressed = self.suppressed_warnings;
                    self.suppressed_warnings = 0;
                    self.last_warn_at = Some(now);
                    SyncLogAction::EmitTransientWarn {
                        error_code,
                        suppressed_warnings: suppressed,
                    }
                } else {
                    self.suppressed_warnings = self.suppressed_warnings.saturating_add(1);
                    SyncLogAction::Suppress
                };
                SyncErrorDecision {
                    next_delay,
                    log_action,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permanent_fork_emits_once_and_latches_without_transient_warn() {
        let mut state = PersistSyncRetryState::new(Duration::from_secs(3));
        let now = Instant::now();
        let fork_err = StoreError::StaleFence {
            message: "fork de ledger détecté à la séquence 410".to_owned(),
        };

        let first = state.on_error(&fork_err, now);
        assert_eq!(
            first.log_action,
            SyncLogAction::EmitPermanentError {
                error_code: "PERSIST_SYNC_LEDGER_FORK"
            }
        );
        assert_eq!(first.next_delay, PERMANENT_PROBE_INTERVAL);

        for i in 1..=20_u64 {
            let next = state.on_error(&fork_err, now + Duration::from_secs(i * 3));
            assert_eq!(next.log_action, SyncLogAction::Suppress);
            assert_eq!(next.next_delay, PERMANENT_PROBE_INTERVAL);
        }

        let recovery = state.on_success().expect("recovery notice");
        assert_eq!(recovery.prior_failures, 21);
        assert_eq!(recovery.suppressed_warnings, 20);
    }

    #[test]
    fn transient_io_backs_off_rate_limits_and_recovers() {
        let mut state = PersistSyncRetryState::new(Duration::from_secs(3));
        let t0 = Instant::now();
        let io_err = StoreError::StorageBusy("verrou NFS occupé".to_owned());

        let d1 = state.on_error(&io_err, t0);
        assert_eq!(
            d1.log_action,
            SyncLogAction::EmitTransientWarn {
                error_code: "PERSIST_SYNC_STORAGE_BUSY",
                suppressed_warnings: 0
            }
        );
        assert_eq!(d1.next_delay, Duration::from_secs(3));

        let d2 = state.on_error(&io_err, t0 + Duration::from_secs(5));
        assert_eq!(d2.log_action, SyncLogAction::Suppress);
        assert_eq!(d2.next_delay, Duration::from_secs(6));

        let d3 = state.on_error(&io_err, t0 + Duration::from_secs(12));
        assert_eq!(d3.log_action, SyncLogAction::Suppress);
        assert_eq!(d3.next_delay, Duration::from_secs(12));

        let d4 = state.on_error(&io_err, t0 + Duration::from_secs(65));
        assert_eq!(
            d4.log_action,
            SyncLogAction::EmitTransientWarn {
                error_code: "PERSIST_SYNC_STORAGE_BUSY",
                suppressed_warnings: 2
            }
        );
        assert_eq!(d4.next_delay, Duration::from_secs(24));

        assert!(state.on_success().is_some());
        assert!(state.on_success().is_none());
    }
}
