// SPDX-License-Identifier: Apache-2.0
//! Contrats de flux d'événements agnostiques, plafonds multi-sessions et annulation propre (`ADR-27`, `INV-032`).

use core::fmt;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::AbortHandle;
use ts_rs::TS;
use unleash_protocol::{EventCursor, EventEnvelope};

use crate::errors::PresentationError;

/// Lot borné poussé vers la `WebView` via `tauri::ipc::Channel` ou SSE `unleash-web`.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuiStreamNotification {
    /// Snapshot initial ou consécutif à `ResyncRequired`.
    SnapshotLoaded {
        /// Watermark transactionnel du snapshot.
        watermark: EventCursor,
        /// Projection JSON retournée par le daemon.
        #[ts(type = "unknown")]
        snapshot: Value,
        /// Motif optionnel de resynchronisation.
        resync_reason: Option<String>,
    },
    /// Lot ordonné et dédupliqué d'événements.
    Events {
        /// Événements du lot.
        events: Vec<EventEnvelope>,
        /// Curseur atteint.
        cursor: EventCursor,
    },
    /// Fermeture ou perte de flux vers le daemon (sans arrêter l'application ni les brouillons).
    Disconnected {
        /// Motif borné de déconnexion du flux.
        reason: String,
    },
}

/// Puits agnostique d'événements de présentation (canal Tauri IPC, flux SSE Web ou puits de test).
pub trait EventStreamSink: Send + Sync + 'static {
    /// Transmet une notification au consommateur connecté.
    ///
    /// Retourner `Err(_)` signale la fermeture ou l'indisponibilité du consommateur et provoque
    /// l'arrêt immédiat de la tâche d'abonnement ainsi que la libération de sa place.
    ///
    /// # Errors
    /// Retourne une description bornée de l'échec d'envoi.
    fn send(&self, notification: GuiStreamNotification) -> Result<(), String>;

    /// Indique si le consommateur a déjà fermé son récepteur (permet une libération proactive du quota).
    fn is_closed(&self) -> bool {
        false
    }
}

/// Plafonds d'abonnements simultanés `SubscribeEvents` par session logique et à l'échelle globale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamLimits {
    /// Plafond maximal d'abonnements simultanés pour une même clé de session.
    pub max_per_session: usize,
    /// Plafond maximal global d'abonnements simultanés tous clients confondus.
    pub max_global: usize,
}

impl StreamLimits {
    /// Construit des plafonds explicites par session et global.
    #[must_use]
    pub const fn new(max_per_session: usize, max_global: usize) -> Self {
        Self {
            max_per_session,
            max_global,
        }
    }
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            max_per_session: 16,
            max_global: 64,
        }
    }
}

/// Identifiant unique et monotone d'un abonnement actif `SubscribeEvents` sur cet hôte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamSubscriptionId(u64);

impl StreamSubscriptionId {
    /// Retourne la valeur numérique interne de l'identifiant d'abonnement.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl fmt::Display for StreamSubscriptionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "stream-{}", self.0)
    }
}

enum StreamEntryState {
    Pending,
    Active {
        cancel_tx: watch::Sender<bool>,
        abort_handle: AbortHandle,
    },
}

struct StreamEntry {
    session_key: String,
    sink: Arc<dyn EventStreamSink>,
    state: StreamEntryState,
}

impl StreamEntry {
    fn cancel_and_abort(&self) {
        if let StreamEntryState::Active {
            cancel_tx,
            abort_handle,
        } = &self.state
        {
            let _ = cancel_tx.send(true);
            abort_handle.abort();
        }
    }

    fn is_dead(&self) -> bool {
        if self.sink.is_closed() {
            return true;
        }
        match &self.state {
            StreamEntryState::Pending => false,
            StreamEntryState::Active { abort_handle, .. } => abort_handle.is_finished(),
        }
    }
}

#[derive(Default)]
pub(crate) struct StreamRegistryInner {
    next_id: u64,
    entries: BTreeMap<StreamSubscriptionId, StreamEntry>,
}

impl StreamRegistryInner {
    fn prune_dead(&mut self) {
        let dead_ids: Vec<StreamSubscriptionId> = self
            .entries
            .iter()
            .filter_map(|(&id, entry)| entry.is_dead().then_some(id))
            .collect();
        for id in dead_ids {
            if let Some(entry) = self.entries.remove(&id) {
                entry.cancel_and_abort();
            }
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct StreamRegistry {
    inner: Arc<Mutex<StreamRegistryInner>>,
}

impl fmt::Debug for StreamRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (total, by_session) = self.active_counts();
        f.debug_struct("StreamRegistry")
            .field("active_total", &total)
            .field("active_by_session", &by_session)
            .finish()
    }
}

impl StreamRegistry {
    pub(crate) fn reserve_slot(
        &self,
        session_key: String,
        sink: Arc<dyn EventStreamSink>,
        limits: StreamLimits,
    ) -> Result<PendingSlotGuard, PresentationError> {
        let mut guard = self.inner.lock().map_err(|_| {
            PresentationError::Host(String::from("Verrou interne du registre de flux corrompu"))
        })?;
        guard.prune_dead();

        let session_count = guard
            .entries
            .values()
            .filter(|entry| entry.session_key == session_key)
            .count();
        if session_count >= limits.max_per_session {
            return Err(PresentationError::StreamCapacityExceeded {
                scope: "session",
                limit: limits.max_per_session,
            });
        }
        if guard.entries.len() >= limits.max_global {
            return Err(PresentationError::StreamCapacityExceeded {
                scope: "global",
                limit: limits.max_global,
            });
        }

        guard.next_id = guard.next_id.saturating_add(1);
        let id = StreamSubscriptionId(guard.next_id);
        guard.entries.insert(
            id,
            StreamEntry {
                session_key: session_key.clone(),
                sink,
                state: StreamEntryState::Pending,
            },
        );
        drop(guard);

        Ok(PendingSlotGuard {
            id,
            session_key,
            registry: self.clone(),
            committed: false,
        })
    }

    pub(crate) fn commit_and_spawn<F>(
        &self,
        mut pending: PendingSlotGuard,
        spawn_fn: F,
    ) -> Result<StreamLease, PresentationError>
    where
        F: FnOnce(watch::Receiver<bool>, TaskCleanupGuard) -> AbortHandle,
    {
        let mut guard = self.inner.lock().map_err(|_| {
            PresentationError::Host(String::from("Verrou interne du registre de flux corrompu"))
        })?;
        let Some(entry) = guard.entries.get_mut(&pending.id) else {
            pending.committed = true;
            return Err(PresentationError::Host(String::from(
                "Abonnement annulé pendant son initialisation",
            )));
        };
        if entry.sink.is_closed() {
            let _ = guard.entries.remove(&pending.id);
            pending.committed = true;
            return Err(PresentationError::Host(String::from(
                "Sink d'événements fermé avant démarrage du flux",
            )));
        }

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let cleanup = TaskCleanupGuard {
            id: pending.id,
            registry: self.clone(),
        };
        let abort_handle = spawn_fn(cancel_rx, cleanup);
        entry.state = StreamEntryState::Active {
            cancel_tx,
            abort_handle,
        };
        pending.committed = true;
        drop(guard);

        Ok(StreamLease {
            id: pending.id,
            session_key: pending.session_key.clone(),
            registry: self.clone(),
            cancel_on_drop: true,
        })
    }

    pub(crate) fn cancel_by_id(&self, id: StreamSubscriptionId) -> bool {
        if let Ok(mut guard) = self.inner.lock()
            && let Some(entry) = guard.entries.remove(&id)
        {
            entry.cancel_and_abort();
            return true;
        }
        false
    }

    pub(crate) fn remove_finished_id(&self, id: StreamSubscriptionId) {
        if let Ok(mut guard) = self.inner.lock() {
            let _ = guard.entries.remove(&id);
        }
    }

    pub(crate) fn cancel_session(&self, session_key: &str) -> usize {
        let Ok(mut guard) = self.inner.lock() else {
            return 0;
        };
        guard.prune_dead();
        let to_cancel: Vec<StreamSubscriptionId> = guard
            .entries
            .iter()
            .filter_map(|(&id, entry)| (entry.session_key == session_key).then_some(id))
            .collect();
        let mut cancelled = 0usize;
        for id in to_cancel {
            if let Some(entry) = guard.entries.remove(&id) {
                entry.cancel_and_abort();
                cancelled += 1;
            }
        }
        cancelled
    }

    pub(crate) fn stop_all(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            let entries = std::mem::take(&mut guard.entries);
            for entry in entries.into_values() {
                entry.cancel_and_abort();
            }
        }
    }

    pub(crate) fn active_counts(&self) -> (usize, BTreeMap<String, usize>) {
        let Ok(mut guard) = self.inner.lock() else {
            return (0, BTreeMap::new());
        };
        guard.prune_dead();
        let mut by_session: BTreeMap<String, usize> = BTreeMap::new();
        for entry in guard.entries.values() {
            *by_session.entry(entry.session_key.clone()).or_insert(0) += 1;
        }
        (guard.entries.len(), by_session)
    }
}

pub(crate) struct PendingSlotGuard {
    id: StreamSubscriptionId,
    session_key: String,
    registry: StreamRegistry,
    committed: bool,
}

impl Drop for PendingSlotGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.registry.cancel_by_id(self.id);
        }
    }
}

pub(crate) struct TaskCleanupGuard {
    id: StreamSubscriptionId,
    registry: StreamRegistry,
}

impl Drop for TaskCleanupGuard {
    fn drop(&mut self) {
        self.registry.remove_finished_id(self.id);
    }
}

/// Garde actif (`ActiveStreamGuard`) représentant un abonnement `SubscribeEvents` en cours (`ADR-27`).
///
/// Lorsque ce bail est relâché (`Drop`) ou annulé via [`Self::cancel`], la tâche de lecture
/// associée est arrêtée proprement et sa place de capacité est immédiatement libérée sans
/// affecter les autres sessions ni arrêter `unleashd` (`INV-032`).
///
/// Un hôte dont la commande IPC ne porte pas de flux HTTP (comme `tauri::ipc::Channel` côté
/// `unleash-gui`) peut appeler [`Self::detach`] pour confier le cycle de vie de la tâche au
/// registre interne de [`crate::PresentationCore`].
#[must_use = "Relâcher un StreamLease annule immédiatement l'abonnement ; conservez-le ou appelez detach()"]
pub struct StreamLease {
    id: StreamSubscriptionId,
    session_key: String,
    registry: StreamRegistry,
    cancel_on_drop: bool,
}

impl fmt::Debug for StreamLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamLease")
            .field("id", &self.id)
            .field("session_key", &self.session_key)
            .field("cancel_on_drop", &self.cancel_on_drop)
            .finish_non_exhaustive()
    }
}

impl StreamLease {
    /// Retourne l'identifiant unique de l'abonnement.
    #[must_use]
    pub const fn id(&self) -> StreamSubscriptionId {
        self.id
    }

    /// Retourne la clé de session propriétaire de cet abonnement.
    #[must_use]
    pub fn session_key(&self) -> &str {
        &self.session_key
    }

    /// Annule explicitement l'abonnement et libère immédiatement sa place.
    pub fn cancel(mut self) {
        self.cancel_on_drop = false;
        let _ = self.registry.cancel_by_id(self.id);
    }

    /// Détache le bail de l'annulation sur `Drop` : l'abonnement reste actif jusqu'à fermeture
    /// de son [`EventStreamSink`], annulation de la session ou arrêt de [`crate::PresentationCore`].
    #[must_use]
    pub fn detach(mut self) -> StreamSubscriptionId {
        self.cancel_on_drop = false;
        self.id
    }
}

impl Drop for StreamLease {
    fn drop(&mut self) {
        if self.cancel_on_drop {
            let _ = self.registry.cancel_by_id(self.id);
        }
    }
}
