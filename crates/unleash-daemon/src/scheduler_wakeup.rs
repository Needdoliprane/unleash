//! Worker d'invocation empaqueté et réveil automatique du tour d'ordonnancement.

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

/// Sélection du worker d'invocation empaqueté pour une incarnation du daemon.
///
/// La bibliothèque n'en sélectionne aucun : le runtime hôte qui embarque le
/// daemon le désigne en Rust, sans chemin piloté par l'IPC ou l'environnement.
#[derive(Default)]
pub(crate) struct SchedulerWakeup {
    packaged_worker: Mutex<Option<PathBuf>>,
}

impl SchedulerWakeup {
    /// Retient le worker empaqueté choisi par le runtime hôte.
    pub(crate) fn select_packaged_worker(&self, executable: PathBuf) {
        *self
            .packaged_worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(executable);
    }

    /// Worker empaqueté sélectionné, s'il existe.
    pub(crate) fn packaged_worker(&self) -> Option<PathBuf> {
        self.packaged_worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
