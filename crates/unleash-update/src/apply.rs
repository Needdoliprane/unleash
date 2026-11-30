// SPDX-License-Identifier: Apache-2.0
//! Échange atomique d'un binaire/bundle, vérification post-échange, retour arrière et réconciliation (`Q-16`).

use std::path::{Path, PathBuf};

use crate::error::UpdateError;

/// Reçu d'un échange atomique réussi et vérifié.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateReceipt {
    /// Chemin du binaire ou bundle cible mis à jour.
    pub target_path: PathBuf,
    /// Chemin de sauvegarde utilisé pendant la fenêtre d'échange.
    pub backup_path: PathBuf,
    /// Empreinte SHA-256 vérifiée du fichier installé.
    pub installed_sha256: String,
    /// `true` si la sauvegarde temporaire a été nettoyée après confirmation.
    pub backup_cleaned: bool,
}

/// Résultat d'une réconciliation de sauvegardes de rollback orphelines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrphanReconciliation {
    /// Aucune sauvegarde orpheline détectée.
    NoneFound,
    /// La cible active est présente et valide ; les sauvegardes orphelines ont été supprimées.
    CleanedStaleBackups {
        /// Chemins des sauvegardes nettoyées.
        removed_paths: Vec<PathBuf>,
    },
    /// La cible manquait suite à une interruption pendant l'échange ; restaurée depuis la sauvegarde.
    RestoredInterruptedTarget {
        /// Chemin de la sauvegarde restaurée vers la cible.
        restored_from: PathBuf,
    },
}

/// Applique un échange atomique de `staged_path` vers `target_path` avec sauvegarde préalable,
/// contrôle de santé post-échange et retour arrière atomique automatique en cas d'échec.
///
/// # Errors
/// Retourne [`UpdateError::PostSwapVerificationFailedRolledBack`] si le contrôle post-échange échoue
/// et que l'ancien binaire a été restauré, ou [`UpdateError::PostSwapRollbackFailed`] si le retour
/// arrière lui-même échoue.
pub fn apply_atomic_update<F>(
    target_path: &Path,
    staged_path: &Path,
    expected_sha256: &str,
    health_check: F,
) -> Result<UpdateReceipt, UpdateError>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    apply_atomic_update_with_timestamp(target_path, staged_path, expected_sha256, 0, health_check)
}

/// Variante déterministe permettant de fixer l'horodatage de la sauvegarde (`<target>.rollback.<ts>`).
///
/// # Errors
/// Retourne les mêmes erreurs typées que [`apply_atomic_update`].
pub fn apply_atomic_update_with_timestamp<F>(
    _target_path: &Path,
    _staged_path: &Path,
    _expected_sha256: &str,
    _timestamp_ms: u64,
    _health_check: F,
) -> Result<UpdateReceipt, UpdateError>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    Err(UpdateError::NotImplemented("apply_atomic_update_with_timestamp"))
}

/// Liste les sauvegardes orphelines `<target>.rollback.<ts>` présentes à côté de `target_path`.
///
/// # Errors
/// Retourne [`UpdateError::InvalidTargetPath`] ou [`UpdateError::Io`].
pub fn inspect_orphan_rollbacks(_target_path: &Path) -> Result<Vec<PathBuf>, UpdateError> {
    Err(UpdateError::NotImplemented("inspect_orphan_rollbacks"))
}

/// Réconcilie les sauvegardes orphelines trouvées à côté de `target_path`.
///
/// # Errors
/// Retourne [`UpdateError`] si la cible ou les sauvegardes ne peuvent être inspectées ou restaurées.
pub fn reconcile_orphan_rollbacks(
    _target_path: &Path,
    _expected_active_sha256: Option<&str>,
) -> Result<OrphanReconciliation, UpdateError> {
    Err(UpdateError::NotImplemented("reconcile_orphan_rollbacks"))
}
