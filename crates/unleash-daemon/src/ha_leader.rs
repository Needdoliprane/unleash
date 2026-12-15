// SPDX-License-Identifier: Apache-2.0
//! Modèle local des transitions et du jeton de clôture d’un bail.
//!
//! Les garanties du magasin en mémoire restent limitées à ses participants.
//! Le daemon ne possède ni adaptateur de bail partagé ni vérification distribuée
//! du jeton avant les effets. Seul le verrou OS protège son autorité locale.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Vérifie le mode demandé avant toute ouverture d’autorité locale.
///
/// # Errors
/// Refuse `active_lease` (sans coordinateur distribué) et tout mode non reconnu.
pub fn validate_daemon_ha_mode(mode: Option<&std::ffi::OsStr>) -> Result<(), crate::DaemonError> {
    match mode.and_then(std::ffi::OsStr::to_str).map(str::trim) {
        None | Some("" | "warm_recovery" | "single_authority") => Ok(()),
        Some("active_lease") => Err(crate::DaemonError::InvalidConfiguration(
            "Le mode active_lease nécessite un coordinateur partagé indisponible".to_owned(),
        )),
        Some(other) => Err(crate::DaemonError::InvalidConfiguration(format!(
            "Mode UNLEASH_HA_MODE non reconnu '{other}' (attendu absent, 'warm_recovery' ou 'single_authority')"
        ))),
    }
}

/// Garde unique de démarrage HA (`49cec924` + `OPUS-105`) : contrôle `UNLEASH_HA_MODE` et refuse
/// les réglages `HA-Active` non câblés (`UNLEASH_STORAGE_BACKEND` autre que `sqlite`,
/// `UNLEASH_NATS_URL`, et toute autre variable `UNLEASH_HA_*`).
///
/// # Errors
/// Retourne [`crate::DaemonError::InvalidConfiguration`] sur tout réglage HA non pris en charge.
pub fn validate_daemon_ha_environment(
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Result<(), crate::DaemonError> {
    for (name, value) in vars {
        let Some(name) = name.to_str() else { continue };
        if name == "UNLEASH_HA_MODE" {
            validate_daemon_ha_mode(Some(value.as_os_str()))?;
            continue;
        }
        let is_blank = value.to_str().is_some_and(|s| s.trim().is_empty());
        let unsupported = !value.is_empty()
            && !is_blank
            && match name {
                "UNLEASH_STORAGE_BACKEND" => value.to_str().map(str::trim) != Some("sqlite"),
                "UNLEASH_NATS_URL" => true,
                _ => name.starts_with("UNLEASH_HA_"),
            };
        if unsupported {
            return Err(crate::DaemonError::InvalidConfiguration(format!(
                "{name} n'est pas pris en charge : ce daemon reste un écrivain SQLite local"
            )));
        }
    }
    Ok(())
}

/// Durée maximale normative d'un bail HA (`ovtp-ops/docs/ha-contract.md` §2.2).
pub const MAX_HA_LEASE_DURATION_MS: u64 = 15_000;

/// Paramètres temporels d'un bail d'élection de leader (`coordination.k8s.io/v1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseTiming {
    /// Durée d'expiration du bail en millisecondes (`100..=15_000`, défaut `15_000`).
    pub lease_duration_ms: u64,
    /// Délai maximal de renouvellement en millisecondes (`< lease_duration_ms`, défaut `10_000`).
    pub renew_deadline_ms: u64,
    /// Cadence de tentative/renouvellement en millisecondes (`< renew_deadline_ms`, défaut `2_000`).
    pub retry_period_ms: u64,
}

impl Default for LeaseTiming {
    fn default() -> Self {
        Self {
            lease_duration_ms: 15_000,
            renew_deadline_ms: 10_000,
            retry_period_ms: 2_000,
        }
    }
}

impl LeaseTiming {
    /// Valide strictement les bornes temporelles (garantit une bascule `< 15 s`).
    ///
    /// # Errors
    /// Retourne [`LeaseError::InvalidConfig`] si les durées sont nulles, hors borne ou incohérentes.
    pub fn validate(self) -> Result<Self, LeaseError> {
        if !(100..=MAX_HA_LEASE_DURATION_MS).contains(&self.lease_duration_ms) {
            return Err(LeaseError::InvalidConfig(format!(
                "lease_duration_ms={} hors bornes (100..={MAX_HA_LEASE_DURATION_MS})",
                self.lease_duration_ms
            )));
        }
        if self.renew_deadline_ms == 0 || self.renew_deadline_ms >= self.lease_duration_ms {
            return Err(LeaseError::InvalidConfig(format!(
                "renew_deadline_ms={} doit être strictement compris entre 1 et {}",
                self.renew_deadline_ms, self.lease_duration_ms
            )));
        }
        if self.retry_period_ms == 0 || self.retry_period_ms >= self.renew_deadline_ms {
            return Err(LeaseError::InvalidConfig(format!(
                "retry_period_ms={} doit être strictement compris entre 1 et {}",
                self.retry_period_ms, self.renew_deadline_ms
            )));
        }
        Ok(self)
    }

    /// Retourne la cadence de renouvellement en [`Duration`].
    #[must_use]
    pub const fn retry_period(self) -> Duration {
        Duration::from_millis(self.retry_period_ms)
    }
}

/// Erreurs typées de l'élection de leader HA.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum LeaseError {
    /// Paramétrage ou identité de bail invalide.
    #[error("configuration de bail HA invalide : {0}")]
    InvalidConfig(String),
    /// Le stockage de coordination est temporairement indisponible.
    #[error("magasin de bail HA indisponible : {0}")]
    Unavailable(String),
    /// Jeton de clôture périmé : l'appelant n'est plus le leader courant.
    #[error("jeton de clôture HA périmé (attendu >= {current_fence}, reçu {provided_fence})")]
    StaleFence {
        /// Clôture courante détenue par le leader actif.
        current_fence: u64,
        /// Clôture périmée fournie par l'ancien leader.
        provided_fence: u64,
    },
}

/// Instantané observé d'un bail `coordination.k8s.io/v1` `Lease`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseRecord {
    /// Nom du bail (ex. `unleash-scheduler-leader`).
    pub lease_name: String,
    /// Identité du titulaire courant (`None` si libéré volontairement).
    pub holder_identity: Option<String>,
    /// Compteur monotone de transitions de leadership (jeton de clôture anti-double exécution).
    pub lease_transitions: u64,
    /// Instant Unix (ms) d'acquisition ou de renouvellement.
    pub renew_time_ms: i64,
    /// Instant Unix (ms) d'expiration du bail.
    pub expires_at_ms: i64,
}

impl LeaseRecord {
    /// Indique si le bail est expiré ou explicitement libéré à `now_ms`.
    #[must_use]
    pub const fn is_expired_at(&self, now_ms: i64) -> bool {
        self.holder_identity.is_none() || now_ms >= self.expires_at_ms
    }

    /// Produit le corps JSON canonique compatible `coordination.k8s.io/v1` `Lease`.
    #[must_use]
    pub fn to_k8s_lease_json(
        &self,
        namespace: &str,
        lease_duration_secs: u64,
    ) -> serde_json::Value {
        serde_json::json!({
            "apiVersion": "coordination.k8s.io/v1",
            "kind": "Lease",
            "metadata": {
                "name": self.lease_name,
                "namespace": namespace,
            },
            "spec": {
                "holderIdentity": self.holder_identity,
                "leaseDurationSeconds": lease_duration_secs,
                "leaseTransitions": self.lease_transitions,
            }
        })
    }
}

/// Résultat d'une tentative d'acquisition ou de renouvellement par un candidat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeadershipStatus {
    /// Le candidat détient le leadership avec ce jeton de clôture monotone.
    Leader {
        /// Jeton de clôture à vérifier avant toute exécution de workflow ou cron.
        fence: u64,
        /// Instant Unix (ms) d'expiration du bail renouvelé.
        expires_at_ms: i64,
    },
    /// Un autre pair détient actuellement un bail valide.
    Standby {
        /// Identité du leader observé.
        leader_id: String,
        /// Clôture courante du leader observé.
        fence: u64,
        /// Instant Unix (ms) d'expiration du bail courant.
        expires_at_ms: i64,
    },
}

impl LeadershipStatus {
    /// Retourne `true` si cet état correspond au leader actif.
    #[must_use]
    pub const fn is_leader(&self) -> bool {
        matches!(self, Self::Leader { .. })
    }

    /// Retourne le jeton de clôture si l'appelant est leader.
    #[must_use]
    pub const fn leader_fence(&self) -> Option<u64> {
        match self {
            Self::Leader { fence, .. } => Some(*fence),
            Self::Standby { .. } => None,
        }
    }
}

/// Port abstrait de stockage atomique de baux de leadership (`K8s Lease`, `MySQL`, mémoire).
pub trait LeaderLeaseStore: Send + Sync {
    /// Tente atomiquement d'acquérir ou de renouveler le bail `lease_name` pour `holder_id`.
    ///
    /// # Errors
    /// Retourne [`LeaseError::Unavailable`] si le backend de coordination est injoignable.
    fn acquire_or_renew(
        &self,
        lease_name: &str,
        holder_id: &str,
        lease_duration_ms: u64,
        now_ms: i64,
    ) -> Result<LeaseRecord, LeaseError>;

    /// Libère volontairement le bail s'il est encore détenu par `holder_id` (ex. sur `SIGTERM`).
    ///
    /// # Errors
    /// Retourne [`LeaseError::Unavailable`] si le backend de coordination est injoignable.
    fn release(&self, lease_name: &str, holder_id: &str, now_ms: i64) -> Result<bool, LeaseError>;

    /// Vérifie atomiquement qu'un jeton de clôture (`fence`) appartient toujours au leader actif
    /// et non expiré avant de déclencher un effet métier (workflow, cron, reprise).
    ///
    /// # Errors
    /// Retourne [`LeaseError::StaleFence`] si un nouveau leader a pris la main ou si le bail est expiré.
    fn verify_active_fence(
        &self,
        lease_name: &str,
        holder_id: &str,
        fence: u64,
        now_ms: i64,
    ) -> Result<(), LeaseError>;
}

/// Magasin de baux atomique en mémoire (référence déterministe pour tests multi-réplicas & failover).
#[derive(Default)]
pub struct InMemoryLeaseStore {
    leases: Mutex<HashMap<String, LeaseRecord>>,
}

impl fmt::Debug for InMemoryLeaseStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.leases.lock().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("InMemoryLeaseStore")
            .field("leases_count", &count)
            .finish()
    }
}

impl InMemoryLeaseStore {
    /// Crée un magasin de baux vide.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Retourne l'instantané courant d'un bail s'il existe.
    #[must_use]
    pub fn inspect(&self, lease_name: &str) -> Option<LeaseRecord> {
        self.leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(lease_name)
            .cloned()
    }
}

impl LeaderLeaseStore for InMemoryLeaseStore {
    fn acquire_or_renew(
        &self,
        lease_name: &str,
        holder_id: &str,
        lease_duration_ms: u64,
        now_ms: i64,
    ) -> Result<LeaseRecord, LeaseError> {
        let dur_i64 = i64::try_from(lease_duration_ms)
            .map_err(|_| LeaseError::InvalidConfig(String::from("lease_duration_ms overflow")))?;
        let expires_at_ms = now_ms.saturating_add(dur_i64);
        let mut guard = self
            .leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = if let Some(existing) = guard.get_mut(lease_name) {
            let held_by_self = existing.holder_identity.as_deref() == Some(holder_id);
            if held_by_self && now_ms < existing.expires_at_ms {
                // Renouvellement du leader courant : conserve le même jeton de clôture.
                existing.renew_time_ms = now_ms;
                existing.expires_at_ms = expires_at_ms;
            } else if existing.is_expired_at(now_ms) {
                // Prise de relais après expiration ou libération volontaire : incrémente la clôture.
                existing.holder_identity = Some(holder_id.to_owned());
                existing.lease_transitions = existing.lease_transitions.saturating_add(1);
                existing.renew_time_ms = now_ms;
                existing.expires_at_ms = expires_at_ms;
            }
            existing.clone()
        } else {
            let rec = LeaseRecord {
                lease_name: lease_name.to_owned(),
                holder_identity: Some(holder_id.to_owned()),
                lease_transitions: 1,
                renew_time_ms: now_ms,
                expires_at_ms,
            };
            guard.insert(lease_name.to_owned(), rec.clone());
            rec
        };
        Ok(entry)
    }

    fn release(&self, lease_name: &str, holder_id: &str, now_ms: i64) -> Result<bool, LeaseError> {
        let mut guard = self
            .leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.get_mut(lease_name)
            && existing.holder_identity.as_deref() == Some(holder_id)
        {
            existing.holder_identity = None;
            existing.expires_at_ms = now_ms;
            return Ok(true);
        }
        Ok(false)
    }

    fn verify_active_fence(
        &self,
        lease_name: &str,
        holder_id: &str,
        fence: u64,
        now_ms: i64,
    ) -> Result<(), LeaseError> {
        let guard = self
            .leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(rec) = guard.get(lease_name) else {
            return Err(LeaseError::StaleFence {
                current_fence: 0,
                provided_fence: fence,
            });
        };
        if rec.holder_identity.as_deref() == Some(holder_id)
            && rec.lease_transitions == fence
            && now_ms < rec.expires_at_ms
        {
            return Ok(());
        }
        Err(LeaseError::StaleFence {
            current_fence: rec.lease_transitions,
            provided_fence: fence,
        })
    }
}

/// Électeur de leader actif-passif pour un réplica `unleash-daemon` (`HA-Active`).
pub struct LeaderElector<S: LeaderLeaseStore> {
    lease_name: String,
    holder_id: String,
    timing: LeaseTiming,
    store: Arc<S>,
    last_status: LeadershipStatus,
}

impl<S: LeaderLeaseStore> fmt::Debug for LeaderElector<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LeaderElector")
            .field("lease_name", &self.lease_name)
            .field("holder_id", &self.holder_id)
            .field("timing", &self.timing)
            .field("last_status", &self.last_status)
            .finish_non_exhaustive()
    }
}

impl<S: LeaderLeaseStore> LeaderElector<S> {
    /// Initialise un électeur de leader pour le bail `lease_name` et l'identité de Pod `holder_id`.
    ///
    /// # Errors
    /// Retourne [`LeaseError::InvalidConfig`] si `lease_name`, `holder_id` ou `timing` est invalide.
    pub fn new(
        lease_name: impl Into<String>,
        holder_id: impl Into<String>,
        timing: LeaseTiming,
        store: Arc<S>,
    ) -> Result<Self, LeaseError> {
        let lease_name = lease_name.into();
        let holder_id = holder_id.into();
        if lease_name.trim().is_empty() || holder_id.trim().is_empty() {
            return Err(LeaseError::InvalidConfig(String::from(
                "lease_name et holder_id doivent être non vides",
            )));
        }
        let timing = timing.validate()?;
        Ok(Self {
            lease_name,
            holder_id,
            timing,
            store,
            last_status: LeadershipStatus::Standby {
                leader_id: String::new(),
                fence: 0,
                expires_at_ms: 0,
            },
        })
    }

    /// Retourne les paramètres temporels validés.
    #[must_use]
    pub const fn timing(&self) -> LeaseTiming {
        self.timing
    }

    /// Retourne l'identité du candidat.
    #[must_use]
    pub fn holder_id(&self) -> &str {
        &self.holder_id
    }

    /// Retourne le dernier état observé (sans appel réseau).
    #[must_use]
    pub const fn status(&self) -> &LeadershipStatus {
        &self.last_status
    }

    /// Exécute une étape d'acquisition ou de renouvellement à l'instant `now_ms`.
    ///
    /// # Errors
    /// Retourne [`LeaseError`] si le magasin de baux échoue (fail-closed : rétrograde en standby).
    pub fn step(&mut self, now_ms: i64) -> Result<LeadershipStatus, LeaseError> {
        let res = self.store.acquire_or_renew(
            &self.lease_name,
            &self.holder_id,
            self.timing.lease_duration_ms,
            now_ms,
        );
        match res {
            Ok(rec) => {
                let status = if rec.holder_identity.as_deref() == Some(self.holder_id.as_str())
                    && now_ms < rec.expires_at_ms
                {
                    LeadershipStatus::Leader {
                        fence: rec.lease_transitions,
                        expires_at_ms: rec.expires_at_ms,
                    }
                } else {
                    LeadershipStatus::Standby {
                        leader_id: rec.holder_identity.unwrap_or_default(),
                        fence: rec.lease_transitions,
                        expires_at_ms: rec.expires_at_ms,
                    }
                };
                self.last_status = status.clone();
                Ok(status)
            }
            Err(err) => {
                self.last_status = LeadershipStatus::Standby {
                    leader_id: String::new(),
                    fence: 0,
                    expires_at_ms: 0,
                };
                Err(err)
            }
        }
    }

    /// Vérifie que ce réplica détient encore la clôture active avant d'exécuter un déclenchement
    /// (workflow/cron) et retourne cette clôture.
    ///
    /// # Errors
    /// Retourne [`LeaseError::StaleFence`] si le bail a expiré ou a changé de titulaire.
    pub fn guard_dispatch(&self, now_ms: i64) -> Result<u64, LeaseError> {
        let fence = self
            .last_status
            .leader_fence()
            .ok_or(LeaseError::StaleFence {
                current_fence: 0,
                provided_fence: 0,
            })?;
        self.store
            .verify_active_fence(&self.lease_name, &self.holder_id, fence, now_ms)?;
        Ok(fence)
    }

    /// Libère volontairement le bail sur arrêt gracieux (`SIGTERM`) afin d'offrir une bascule
    /// quasi-instantanée au réplica standby.
    ///
    /// # Errors
    /// Retourne [`LeaseError`] si la libération échoue dans le backend.
    pub fn release_on_shutdown(&mut self, now_ms: i64) -> Result<bool, LeaseError> {
        let released = self
            .store
            .release(&self.lease_name, &self.holder_id, now_ms)?;
        self.last_status = LeadershipStatus::Standby {
            leader_id: String::new(),
            fence: 0,
            expires_at_ms: 0,
        };
        Ok(released)
    }
}
