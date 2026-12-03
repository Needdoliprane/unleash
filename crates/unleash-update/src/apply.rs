// SPDX-License-Identifier: Apache-2.0
//! Échange atomique d'un binaire/bundle, vérification post-échange, retour arrière et réconciliation (`Q-16`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::error::UpdateError;
use crate::manifest::parse_sha256_hex;
use crate::verify::compute_file_sha256_streaming;

const COPY_BUF_BYTES: usize = 64 * 1024;

/// Borne minimale accordée au contrôle d'exécution post-échange d'un binaire.
pub const MIN_EXEC_VERIFY_TIMEOUT: Duration = Duration::from_millis(200);

/// Borne maximale accordée au contrôle d'exécution post-échange d'un binaire.
pub const MAX_EXEC_VERIFY_TIMEOUT: Duration = Duration::from_secs(10);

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

fn target_components(target_path: &Path) -> Result<(&Path, &str), UpdateError> {
    let parent = target_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            UpdateError::InvalidTargetPath(String::from(
                "le chemin cible doit contenir un répertoire parent explicite",
            ))
        })?;
    let file_name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| {
            UpdateError::InvalidTargetPath(String::from(
                "le nom de fichier cible doit être UTF-8 non vide",
            ))
        })?;
    Ok((parent, file_name))
}

fn sync_file_path(path: &Path) -> Result<(), UpdateError> {
    let file = OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|source| UpdateError::Io {
            operation: "open_for_sync",
            source,
        })?;
    file.sync_all().map_err(|source| UpdateError::Io {
        operation: "sync_file",
        source,
    })
}

fn sync_dir(dir: &Path) -> Result<(), UpdateError> {
    match File::open(dir) {
        Ok(handle) => match handle.sync_all() {
            Ok(()) => Ok(()),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::InvalidInput
                        | io::ErrorKind::Unsupported
                        | io::ErrorKind::PermissionDenied
                ) =>
            {
                Ok(())
            }
            Err(source) => Err(UpdateError::Io {
                operation: "sync_dir",
                source,
            }),
        },
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::InvalidInput
                    | io::ErrorKind::Unsupported
                    | io::ErrorKind::PermissionDenied
            ) =>
        {
            Ok(())
        }
        Err(source) => Err(UpdateError::Io {
            operation: "open_dir_for_sync",
            source,
        }),
    }
}

enum SwapSource {
    Direct(PathBuf),
    Temp(tempfile::TempPath),
}

impl SwapSource {
    fn path(&self) -> &Path {
        match self {
            Self::Direct(path) => path,
            Self::Temp(temp) => temp.as_ref(),
        }
    }
}

fn ensure_regular_file(
    path: &Path,
    operation: &'static str,
    not_found_is_target: bool,
) -> Result<fs::Metadata, UpdateError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if not_found_is_target {
                return Err(UpdateError::TargetNotFound(path.to_path_buf()));
            }
            return Err(UpdateError::Io {
                operation,
                source: err,
            });
        }
        Err(source) => {
            return Err(UpdateError::Io { operation, source });
        }
    };
    if !meta.file_type().is_file() {
        return Err(UpdateError::InvalidTargetPath(format!(
            "{} doit être un fichier régulier (liens symboliques et répertoires refusés)",
            path.display()
        )));
    }
    Ok(meta)
}

fn path_exists_no_follow(path: &Path) -> Result<bool, UpdateError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(UpdateError::Io {
            operation: "stat_no_follow",
            source,
        }),
    }
}

fn prepare_same_dir_source(
    staged_path: &Path,
    target_parent: &Path,
    target_perms: &fs::Permissions,
) -> Result<SwapSource, UpdateError> {
    let _ = ensure_regular_file(staged_path, "stat_staged_prepare", false)?;
    let same_dir = match (staged_path.parent(), fs::canonicalize(target_parent)) {
        (Some(staged_parent), Ok(canon_target_parent)) => {
            fs::canonicalize(staged_parent).is_ok_and(|p| p == canon_target_parent)
        }
        _ => false,
    };
    if same_dir {
        fs::set_permissions(staged_path, target_perms.clone()).map_err(|source| {
            UpdateError::Io {
                operation: "set_staged_permissions",
                source,
            }
        })?;
        sync_file_path(staged_path)?;
        return Ok(SwapSource::Direct(staged_path.to_path_buf()));
    }

    let mut src = File::open(staged_path).map_err(|source| UpdateError::Io {
        operation: "open_staged_source",
        source,
    })?;
    let mut dst =
        tempfile::NamedTempFile::new_in(target_parent).map_err(|source| UpdateError::Io {
            operation: "create_same_dir_stage",
            source,
        })?;
    let mut buf = vec![0_u8; COPY_BUF_BYTES].into_boxed_slice();
    loop {
        let read = src.read(&mut buf).map_err(|source| UpdateError::Io {
            operation: "read_staged_source",
            source,
        })?;
        if read == 0 {
            break;
        }
        let slice = buf
            .get(..read)
            .ok_or_else(|| UpdateError::InvalidTargetPath(String::from("copie hors bornes")))?;
        dst.write_all(slice).map_err(|source| UpdateError::Io {
            operation: "write_same_dir_stage",
            source,
        })?;
    }
    dst.flush().map_err(|source| UpdateError::Io {
        operation: "flush_same_dir_stage",
        source,
    })?;
    let (file, temp_path) = dst.into_parts();
    file.sync_all().map_err(|source| UpdateError::Io {
        operation: "sync_same_dir_stage",
        source,
    })?;
    drop(file);
    fs::set_permissions(&temp_path, target_perms.clone()).map_err(|source| UpdateError::Io {
        operation: "set_same_dir_stage_permissions",
        source,
    })?;
    Ok(SwapSource::Temp(temp_path))
}

fn verify_post_swap<F>(
    target_path: &Path,
    expected_sha256: &str,
    health_check: F,
) -> Result<(), String>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    let _ = ensure_regular_file(target_path, "stat_target_post_swap", true)
        .map_err(|e| e.to_string())?;
    let (_, actual_sha256) =
        compute_file_sha256_streaming(target_path).map_err(|e| e.to_string())?;
    if actual_sha256 != expected_sha256 {
        return Err(format!(
            "empreinte post-échange divergente : attendu {expected_sha256}, observé {actual_sha256}"
        ));
    }
    health_check(target_path)
}

/// Vérifie après échange atomique que `installed_path` est un fichier régulier non vide, conserve
/// ses bits exécutables lorsque demandé, démarre réellement sous le noyau (capturant `ENOEXEC`,
/// bibliothèques manquantes, format invalide) et termine avec succès sous un délai borné
/// (avec `kill`/`wait` sur dépassement pour déclencher le rollback atomique).
///
/// # Errors
/// Retourne une raison textuelle explicite dès qu'un contrôle post-échange échoue.
pub fn verify_executable_post_swap(
    installed_path: &Path,
    require_executable: bool,
    verify_args: &[&str],
    timeout: Duration,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(installed_path)
        .map_err(|err| format!("stat post-échange impossible : {err}"))?;
    if !meta.file_type().is_file() {
        return Err(String::from(
            "la cible post-échange n'est pas un fichier régulier",
        ));
    }
    if meta.len() == 0 {
        return Err(String::from("la cible post-échange est vide"));
    }
    #[cfg(unix)]
    if require_executable {
        use std::os::unix::fs::PermissionsExt as _;
        if (meta.permissions().mode() & 0o111) == 0 {
            return Err(String::from(
                "les bits exécutables n'ont pas été préservés après échange",
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = require_executable;

    let mut child = Command::new(installed_path)
        .args(verify_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("échec d'exécution post-échange : {err}"))?;

    let bounded = timeout.clamp(MIN_EXEC_VERIFY_TIMEOUT, MAX_EXEC_VERIFY_TIMEOUT);
    let deadline = Instant::now() + bounded;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                return Err(format!(
                    "le contrôle post-échange a échoué avec le statut {status}"
                ));
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "délai dépassé ({} ms) lors du contrôle exécutable post-échange",
                        bounded.as_millis()
                    ));
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(Duration::from_millis(10)));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "erreur d'attente du contrôle exécutable post-échange : {err}"
                ));
            }
        }
    }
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
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    apply_atomic_update_with_timestamp(
        target_path,
        staged_path,
        expected_sha256,
        timestamp_ms,
        health_check,
    )
}

fn validate_swap_inputs(
    target_path: &Path,
    staged_path: &Path,
    expected_sha256: &str,
) -> Result<(PathBuf, String, fs::Permissions), UpdateError> {
    let _ = parse_sha256_hex(expected_sha256)?;
    let (target_parent, target_name) = target_components(target_path)?;

    let target_meta = ensure_regular_file(target_path, "stat_target", true)?;
    let _ = ensure_regular_file(staged_path, "stat_staged", false)?;

    let orphans = inspect_orphan_rollbacks(target_path)?;
    if !orphans.is_empty() {
        return Err(UpdateError::OrphanRollbackPresent {
            backup_paths: orphans,
        });
    }

    let (_, staged_sha256) = compute_file_sha256_streaming(staged_path)?;
    if staged_sha256 != expected_sha256 {
        return Err(UpdateError::ChecksumMismatch {
            expected_sha256: expected_sha256.to_owned(),
            actual_sha256: staged_sha256,
        });
    }

    let target_perms = target_meta.permissions();

    Ok((
        target_parent.to_path_buf(),
        target_name.to_owned(),
        target_perms,
    ))
}

fn rollback_from_backup(
    backup_path: PathBuf,
    target_path: &Path,
    target_parent: &Path,
    reason: String,
) -> UpdateError {
    match fs::rename(&backup_path, target_path) {
        Ok(()) => {
            let _ = sync_dir(target_parent);
            UpdateError::PostSwapVerificationFailedRolledBack { reason }
        }
        Err(rb_err) => UpdateError::PostSwapRollbackFailed {
            verification_reason: reason,
            rollback_error: rb_err.to_string(),
            backup_path,
        },
    }
}

fn backup_and_swap_in_place(
    target_path: &Path,
    swap_source_path: &Path,
    backup_path: &Path,
    target_parent: &Path,
) -> Result<(), UpdateError> {
    #[cfg(unix)]
    {
        // Lien dur + renommage unique : zéro fenêtre ENOENT où `target_path` disparaît.
        fs::hard_link(target_path, backup_path).map_err(|source| UpdateError::Io {
            operation: "backup_target_hard_link",
            source,
        })?;
        if let Err(swap_err) = fs::rename(swap_source_path, target_path) {
            let reason = format!("échec de mise en place atomique : {swap_err}");
            // `target_path` pointe toujours vers le même inode que `backup_path` :
            // on supprime le lien dur de sauvegarde sans `rename` (no-op POSIX sur même inode).
            return match fs::remove_file(backup_path) {
                Ok(()) => {
                    let _ = sync_dir(target_parent);
                    Err(UpdateError::PostSwapVerificationFailedRolledBack { reason })
                }
                Err(rb_err) => Err(UpdateError::PostSwapRollbackFailed {
                    verification_reason: reason,
                    rollback_error: rb_err.to_string(),
                    backup_path: backup_path.to_path_buf(),
                }),
            };
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        fs::rename(target_path, backup_path).map_err(|source| UpdateError::Io {
            operation: "backup_target_rename",
            source,
        })?;
        if let Err(swap_err) = fs::rename(swap_source_path, target_path) {
            return Err(rollback_from_backup(
                backup_path.to_path_buf(),
                target_path,
                target_parent,
                format!("échec de mise en place atomique : {swap_err}"),
            ));
        }
        Ok(())
    }
}

/// Variante déterministe permettant de fixer l'horodatage de la sauvegarde (`<target>.rollback.<ts>`).
///
/// # Errors
/// Retourne les mêmes erreurs typées que [`apply_atomic_update`].
pub fn apply_atomic_update_with_timestamp<F>(
    target_path: &Path,
    staged_path: &Path,
    expected_sha256: &str,
    timestamp_ms: u64,
    health_check: F,
) -> Result<UpdateReceipt, UpdateError>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    let (target_parent, target_name, target_perms) =
        validate_swap_inputs(target_path, staged_path, expected_sha256)?;

    let swap_source = prepare_same_dir_source(staged_path, &target_parent, &target_perms)?;
    let backup_path = target_parent.join(format!("{target_name}.rollback.{timestamp_ms}"));
    if path_exists_no_follow(&backup_path)? {
        return Err(UpdateError::OrphanRollbackPresent {
            backup_paths: vec![backup_path],
        });
    }

    backup_and_swap_in_place(
        target_path,
        swap_source.path(),
        &backup_path,
        &target_parent,
    )?;
    let _ = sync_dir(&target_parent);

    // Vérification post-échange (empreinte exacte + hook de santé), sinon retour arrière atomique.
    if let Err(reason) = verify_post_swap(target_path, expected_sha256, health_check) {
        return Err(rollback_from_backup(
            backup_path,
            target_path,
            &target_parent,
            reason,
        ));
    }

    // Nettoyage de la sauvegarde après confirmation.
    let backup_cleaned = match fs::remove_file(&backup_path) {
        Ok(()) => true,
        Err(err) => {
            tracing::warn!(
                backup_path = %backup_path.display(),
                error = %err,
                "impossible de supprimer la sauvegarde de mise à jour après confirmation"
            );
            false
        }
    };
    let _ = sync_dir(&target_parent);

    Ok(UpdateReceipt {
        target_path: target_path.to_path_buf(),
        backup_path,
        installed_sha256: expected_sha256.to_owned(),
        backup_cleaned,
    })
}

/// Liste les sauvegardes orphelines `<target>.rollback.<ts>` présentes à côté de `target_path`.
///
/// # Errors
/// Retourne [`UpdateError::InvalidTargetPath`] ou [`UpdateError::Io`] (notamment si un candidat est un symlink).
pub fn inspect_orphan_rollbacks(target_path: &Path) -> Result<Vec<PathBuf>, UpdateError> {
    let (target_parent, target_name) = target_components(target_path)?;
    let prefix = format!("{target_name}.rollback.");
    let mut found: Vec<(u64, PathBuf)> = Vec::new();
    let entries = fs::read_dir(target_parent).map_err(|source| UpdateError::Io {
        operation: "read_dir_rollbacks",
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| UpdateError::Io {
            operation: "read_dir_entry_rollbacks",
            source,
        })?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(ts_str) = name_str.strip_prefix(&prefix)
            && let Ok(ts) = ts_str.parse::<u64>()
        {
            let candidate_path = entry.path();
            let _ = ensure_regular_file(&candidate_path, "stat_orphan_rollback", false)?;
            found.push((ts, candidate_path));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(found.into_iter().map(|(_, p)| p).collect())
}

/// Réconcilie les sauvegardes orphelines trouvées à côté de `target_path`.
///
/// # Errors
/// Retourne [`UpdateError`] si la cible ou les sauvegardes ne peuvent être inspectées ou restaurées.
pub fn reconcile_orphan_rollbacks(
    target_path: &Path,
    expected_active_sha256: Option<&str>,
) -> Result<OrphanReconciliation, UpdateError> {
    if let Some(expected) = expected_active_sha256 {
        let _ = parse_sha256_hex(expected)?;
    }
    let (target_parent, _) = target_components(target_path)?;
    let mut orphans = inspect_orphan_rollbacks(target_path)?;
    if orphans.is_empty() {
        return Ok(OrphanReconciliation::NoneFound);
    }

    match fs::symlink_metadata(target_path) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return Err(UpdateError::InvalidTargetPath(format!(
                    "{} doit être un fichier régulier (liens symboliques et répertoires refusés)",
                    target_path.display()
                )));
            }
            if let Some(expected) = expected_active_sha256 {
                let (_, actual) = compute_file_sha256_streaming(target_path)?;
                if actual != expected {
                    return Err(UpdateError::ChecksumMismatch {
                        expected_sha256: expected.to_owned(),
                        actual_sha256: actual,
                    });
                }
            }
            let mut removed_paths = Vec::with_capacity(orphans.len());
            for orphan in orphans {
                fs::remove_file(&orphan).map_err(|source| UpdateError::Io {
                    operation: "remove_stale_rollback",
                    source,
                })?;
                removed_paths.push(orphan);
            }
            let _ = sync_dir(target_parent);
            Ok(OrphanReconciliation::CleanedStaleBackups { removed_paths })
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let latest_backup = orphans.pop().ok_or_else(|| {
                UpdateError::InvalidTargetPath(String::from("aucune sauvegarde exploitable"))
            })?;
            fs::rename(&latest_backup, target_path).map_err(|source| UpdateError::Io {
                operation: "restore_orphan_rollback",
                source,
            })?;
            for older in orphans {
                let _ = fs::remove_file(older);
            }
            let _ = sync_dir(target_parent);
            Ok(OrphanReconciliation::RestoredInterruptedTarget {
                restored_from: latest_backup,
            })
        }
        Err(source) => Err(UpdateError::Io {
            operation: "stat_target_reconcile",
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use sha2::{Digest as _, Sha256};

    use super::*;

    #[test]
    fn reconcile_cleans_stale_backup_when_target_valid() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("unleash");
        let content = b"active-healthy-binary";
        let digest = hex::encode(Sha256::digest(content));
        fs::write(&target, content).expect("write target");
        let stale = dir.path().join("unleash.rollback.12345");
        fs::write(&stale, b"previous-binary").expect("write stale");

        let result = reconcile_orphan_rollbacks(&target, Some(&digest)).expect("reconcile");
        assert_eq!(
            result,
            OrphanReconciliation::CleanedStaleBackups {
                removed_paths: vec![stale.clone()],
            }
        );
        assert!(!stale.exists());
    }

    #[test]
    fn apply_refuses_swap_when_orphan_rollback_present() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("unleash");
        let staged = dir.path().join("unleash.staged");
        let orphan = dir.path().join("unleash.rollback.999");
        let bytes = b"new-binary";
        let digest = hex::encode(Sha256::digest(bytes));
        fs::write(&target, b"old-binary").expect("write target");
        fs::write(&staged, bytes).expect("write staged");
        fs::write(&orphan, b"orphan").expect("write orphan");

        let err = apply_atomic_update(&target, &staged, &digest, |_| Ok(()))
            .expect_err("must refuse swap when orphan rollback exists");
        assert!(matches!(err, UpdateError::OrphanRollbackPresent { .. }));
    }

    #[test]
    #[cfg(unix)]
    fn verify_executable_post_swap_rolls_back_on_enoexec_and_timeout() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("unleash");
        let old_script = b"#!/bin/sh\necho old-v0.1.0\nexit 0\n";
        fs::write(&target, old_script).expect("write old");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod old");

        // 1. Plain non-executable text (ENOEXEC) -> fails & rolls back, zero leftover backup
        let staged_bad = dir.path().join("staged-bad");
        let bad_bytes = b"not an executable binary";
        let bad_sha = hex::encode(Sha256::digest(bad_bytes));
        fs::write(&staged_bad, bad_bytes).expect("write bad");
        let err_enoexec = apply_atomic_update(&target, &staged_bad, &bad_sha, |p| {
            verify_executable_post_swap(p, true, &["--version"], Duration::from_secs(2))
        })
        .expect_err("ENOEXEC binary must rollback");
        assert!(matches!(
            err_enoexec,
            UpdateError::PostSwapVerificationFailedRolledBack { .. }
        ));
        assert_eq!(fs::read(&target).expect("read restored"), old_script);

        // 2. Hanging binary exceeds bounded timeout -> killed & rolled back fast
        let staged_hang = dir.path().join("staged-hang");
        let hang_bytes = b"#!/bin/sh\nsleep 30\n";
        let hang_sha = hex::encode(Sha256::digest(hang_bytes));
        fs::write(&staged_hang, hang_bytes).expect("write hang");
        let started = Instant::now();
        let err_timeout = apply_atomic_update(&target, &staged_hang, &hang_sha, |p| {
            verify_executable_post_swap(p, true, &["--version"], Duration::from_millis(300))
        })
        .expect_err("hanging binary must timeout and rollback");
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(matches!(
            err_timeout,
            UpdateError::PostSwapVerificationFailedRolledBack { .. }
        ));
        assert_eq!(fs::read(&target).expect("read restored"), old_script);
        assert!(
            inspect_orphan_rollbacks(&target)
                .expect("orphans")
                .is_empty()
        );
    }
}
