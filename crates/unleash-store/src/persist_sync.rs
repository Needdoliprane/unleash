// SPDX-License-Identifier: Apache-2.0
//! Synchronisation atomique périodique et hydratation fail-closed du ledger `SQLite` (`AUD-UNL-003` / `A11`).
//!
//! En déploiement Kubernetes (`emptyDir` local XFS pour le mode WAL + PVC NFS pour la durabilité),
//! ce module remplace la recopie shell en fin de vie par :
//! - un instantané à chaud cohérent via l'API de sauvegarde en ligne `SQLite` (`rusqlite::backup::Backup`),
//! - une vérification `PRAGMA integrity_check` et un contrôle d'empreinte `SHA-256` avant promotion,
//! - un marqueur `COMPLETE.json` synchronisé sur disque (`fsync`),
//! - une bascule atomique POSIX par renommage de lien symbolique (`current -> gen-...`),
//! - une hydratation fail-closed au démarrage refusant de démarrer sur un ledger vide dès lors
//!   que des artefacts de persistance existent mais qu'aucun n'est intègre.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::StoreError;
use crate::fs_sync::{
    set_dir_permissions_0700, set_path_permissions, sync_dir, write_atomic_durable,
};

/// Nom du lien symbolique atomique pointant vers la génération active.
pub const CURRENT_LINK_NAME: &str = "current";
/// Préfixe des répertoires de générations immuables.
pub const GENERATION_PREFIX: &str = "gen-";
/// Nom du marqueur JSON de complétude d'une génération.
pub const COMPLETE_MARKER_NAME: &str = "COMPLETE.json";
/// Nom canonique du fichier de base d'autorité `SQLite`.
pub const AUTHORITY_DB_FILENAME: &str = "unleash-authority.db";
/// Version de schéma du marqueur `COMPLETE.json`.
pub const SNAPSHOT_MARKER_SCHEMA_VERSION: &str = "unleash.persist-snapshot.v1";
/// Nombre minimal de générations complètes conservées sur le volume persistant.
pub const DEFAULT_RETAINED_GENERATIONS: usize = 2;
/// Verrou exclusif inter-pods sérialisant le propriétaire écrivain et l'hydratation (`Mandat 193 §1.C`).
pub const WRITER_LOCK_NAME: &str = ".writer.lock";
/// Délai maximal d'acquisition du verrou écrivain (`> terminationGracePeriodSeconds` de 60 s).
pub const DEFAULT_WRITER_LOCK_TIMEOUT: Duration = Duration::from_secs(75);

/// Bail exclusif détenu sur `<persist_root>/.writer.lock` pendant toute la vie du daemon
/// (y compris son `final_sync` à l'arrêt) et lors de l'hydratation initiale.
///
/// Empêche un pod successeur (`kubectl delete pod` / crash / rollout) d'hydrater une ancienne
/// génération pendant que l'ancien pod flush son instantané final — cause racine des forks de
/// ledger `SQLite` sur PVC partagé (`AUD-UNL-003` / `Mandat 193 §1.C`).
#[derive(Debug)]
pub struct PersistWriterLock {
    _file: File,
    path: PathBuf,
}

impl PersistWriterLock {
    /// Chemin du fichier verrou détenu.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Acquiert le verrou exclusif `<persist_root>/.writer.lock` dans la limite de `timeout`.
///
/// # Errors
/// Retourne [`StoreError::StorageBusy`] si un autre écrivain détient toujours le verrou à
/// l'expiration de `timeout`, ou [`StoreError::Io`] en cas d'erreur système.
pub fn acquire_persist_writer_lock(
    persist_root: &Path,
    timeout: Duration,
) -> Result<PersistWriterLock, StoreError> {
    fs::create_dir_all(persist_root)?;
    let path = persist_root.join(WRITER_LOCK_NAME);
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => {
                return Ok(PersistWriterLock { _file: file, path });
            }
            Err(fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(StoreError::StorageBusy(format!(
                        "verrou écrivain de persistance '{}' toujours détenu après {} ms",
                        path.display(),
                        timeout.as_millis()
                    )));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(fs::TryLockError::Error(err)) => return Err(StoreError::Io(err)),
        }
    }
}

static GEN_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Marqueur de complétude durable écrit dans `<persist_root>/gen-.../COMPLETE.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistSnapshotMarker {
    /// Version de schéma du marqueur.
    pub schema_version: String,
    /// Nom relatif de la génération (ex. `gen-1765500000000-000001`).
    pub generation_name: String,
    /// Horodatage UNIX (millisecondes) de l'instantané.
    pub created_at_ms: u64,
    /// Empreinte `SHA-256` hexadécimale de `unleash-authority.db` dans cette génération.
    pub db_sha256: String,
    /// Taille exacte en octets de `unleash-authority.db`.
    pub db_bytes: u64,
    /// `PRAGMA user_version` lu dans la base vérifiée.
    pub sqlite_user_version: i64,
}

/// Empreinte rapide de l'état local permettant d'éviter des instantanés redondants à vide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalDataFingerprint {
    /// Taille de `unleash-authority.db`.
    pub db_len: u64,
    /// Horodatage de modification de `unleash-authority.db` (ns depuis `UNIX_EPOCH`).
    pub db_mtime_ns: u128,
    /// Taille de `unleash-authority.db-wal` (0 si absent).
    pub wal_len: u64,
    /// Horodatage de modification de `unleash-authority.db-wal` (0 si absent).
    pub wal_mtime_ns: u128,
    /// Nombre de fichiers réguliers sous `artifacts/`.
    pub artifacts_file_count: u64,
    /// Taille cumulée sous `artifacts/`.
    pub artifacts_total_bytes: u64,
    /// Horodatage maximal sous `artifacts/`.
    pub artifacts_max_mtime_ns: u128,
}

/// Résultat d'une synchronisation atomique vers `persist_root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistSyncOutcome {
    /// Nom relatif de la génération promue.
    pub generation_name: String,
    /// Chemin complet du répertoire de génération.
    pub generation_dir: PathBuf,
    /// Empreinte `SHA-256` hexadécimale de la base sauvegardée.
    pub db_sha256: String,
    /// Taille en octets de la base sauvegardée.
    pub db_bytes: u64,
    /// Nombre d'anciennes générations purgées.
    pub pruned_generations: usize,
}

/// Origine retenue lors d'une hydratation au démarrage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HydrationSourceKind {
    /// Lien symbolique atomique `current`.
    CurrentSymlink,
    /// Génération `gen-*` complète la plus récente (repli après lien `current` absent ou altéré).
    CompleteGenerationFallback,
    /// Répertoire historique `data/` antérieur à la bascule par générations.
    LegacyDataDir,
    /// Répertoire orphelin `data.old.*` ou `data.next.*` rescapé d'une coupure entre `mv`.
    LegacyOrphanDir,
}

/// Résultat d'une hydratation fail-closed depuis `persist_root` vers `local_data_root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HydrationOutcome {
    /// Le volume persistant est vierge : premier démarrage propre autorisé.
    FreshEmpty,
    /// Une génération ou un instantané intègre a été restauré et revérifié localement.
    Restored {
        /// Répertoire source retenu sur le volume persistant.
        source_dir: PathBuf,
        /// Catégorie de source retenue.
        source_kind: HydrationSourceKind,
        /// Empreinte `SHA-256` hexadécimale vérifiée de `unleash-authority.db`.
        db_sha256: String,
    },
    /// Base locale intègre (WAL rejoué), de même lignée et au moins aussi avancée que la
    /// génération retenue : conservée sans copie, seuls les objets absents sont complétés.
    LocalRetained {
        /// Génération publiée servant de référence.
        published_dir: PathBuf,
    },
}

/// Calcule une empreinte légère de l'état local (`db`, `wal` et `artifacts/`).
///
/// Retourne `Ok(None)` si `unleash-authority.db` n'existe pas encore sous `local_data_root`.
///
/// # Errors
/// Retourne [`StoreError::Io`] si la lecture des métadonnées échoue (hors absence de fichier).
pub fn local_data_fingerprint(
    local_data_root: &Path,
) -> Result<Option<LocalDataFingerprint>, StoreError> {
    let db_path = local_data_root.join(AUTHORITY_DB_FILENAME);
    let db_meta = match fs::metadata(&db_path) {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return Ok(None),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(StoreError::Io(err)),
    };
    let wal_path = local_data_root.join(format!("{AUTHORITY_DB_FILENAME}-wal"));
    let (wal_len, wal_mtime_ns) = match fs::metadata(&wal_path) {
        Ok(meta) if meta.is_file() => (meta.len(), mtime_ns(&meta)),
        Ok(_) => (0, 0),
        Err(err) if err.kind() == io::ErrorKind::NotFound => (0, 0),
        Err(err) => return Err(StoreError::Io(err)),
    };

    let mut artifacts_file_count = 0_u64;
    let mut artifacts_total_bytes = 0_u64;
    let mut artifacts_max_mtime_ns = 0_u128;
    let artifacts_dir = local_data_root.join("artifacts");
    if artifacts_dir.is_dir() {
        walk_artifacts_fingerprint(
            &artifacts_dir,
            &mut artifacts_file_count,
            &mut artifacts_total_bytes,
            &mut artifacts_max_mtime_ns,
        )?;
    }

    Ok(Some(LocalDataFingerprint {
        db_len: db_meta.len(),
        db_mtime_ns: mtime_ns(&db_meta),
        wal_len,
        wal_mtime_ns,
        artifacts_file_count,
        artifacts_total_bytes,
        artifacts_max_mtime_ns,
    }))
}

fn ledger_position(path: &Path) -> Result<Option<crate::backup::SnapshotLineage>, StoreError> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if !db.table_exists(None, "daemon_state")? {
        return Ok(None);
    }
    crate::backup::read_snapshot_lineage(&db).map(Some)
}

/// Vrai si la base locale, WAL rejoué, est intègre et publiable par-dessus `published_dir`
/// selon la règle de [`sync_live_snapshot`] (même lignée, position au moins égale).
fn local_ledger_covers(published_dir: &Path, local_data_root: &Path) -> Result<bool, StoreError> {
    let local_db = local_data_root.join(AUTHORITY_DB_FILENAME);
    if !fs::symlink_metadata(&local_db).is_ok_and(|meta| meta.is_file()) {
        return Ok(false);
    }
    let Some(published) = ledger_position(&published_dir.join(AUTHORITY_DB_FILENAME))? else {
        return Ok(false);
    };
    let conn = Connection::open(&local_db)?;
    verify_sqlite_conn_integrity(&conn).map_err(StoreError::EvidenceUnavailable)?;
    if !conn.table_exists(None, "daemon_state")? {
        return Ok(false);
    }
    let local = crate::backup::read_snapshot_lineage(&conn)?;
    Ok(
        crate::backup::ensure_monotonic_snapshot(&published, &local, true).is_ok()
            && crate::backup::ensure_snapshot_filiation(&published, &conn).is_ok(),
    )
}

/// Produit un instantané à chaud cohérent de `local_data_root` vers `persist_root` et promeut
/// atomiquement le lien symbolique `current`.
///
/// Utilise l'API de sauvegarde en ligne `SQLite` (`rusqlite::backup::Backup`) depuis une connexion
/// en lecture seule compatible avec le mode WAL actif, vérifie `PRAGMA integrity_check`, `fsync`
/// les fichiers et le répertoire, écrit `COMPLETE.json` et remplace `current` par renommage
/// atomique POSIX. Les répertoires `backups/` ne sont jamais copiés.
///
/// # Errors
/// Retourne [`StoreError`] si la base source est absente, si la sauvegarde ou `integrity_check`
/// échoue, ou si une erreur d'E/S survient.
pub fn sync_live_snapshot(
    local_data_root: &Path,
    persist_root: &Path,
    retain_generations: usize,
) -> Result<PersistSyncOutcome, StoreError> {
    let src_db_path = local_data_root.join(AUTHORITY_DB_FILENAME);
    if !src_db_path.is_file() {
        return Err(StoreError::EvidenceUnavailable(format!(
            "base SQLite locale absente pour synchronisation : {}",
            src_db_path.display()
        )));
    }
    fs::create_dir_all(persist_root)?;

    // La rétention supprime les générations incomplètes. Sérialiser toute la copie pour ce seul volume.
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(persist_root.join(".publish.lock"))?;
    lock.lock()?;

    // Mandat 193 §1.C : pré-contrôle fail-fast de monotonie et filiation sur la base source
    // AVANT toute création de répertoire `gen-*` ou copie NFS de la base et de `artifacts/`.
    precheck_live_snapshot_lineage(&src_db_path, persist_root)?;

    let mut published = false;
    let created_at_ms = current_unix_ms();
    let seq = GEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let generation_name = format!("{GENERATION_PREFIX}{created_at_ms:015}-{pid}-{seq:06}");
    let generation_dir = persist_root.join(&generation_name);
    fs::create_dir(&generation_dir)?;

    let sync_result = (|| -> Result<PersistSyncOutcome, StoreError> {
        let dst_db_path = generation_dir.join(AUTHORITY_DB_FILENAME);
        let sqlite_user_version = backup_sqlite_online(&src_db_path, &dst_db_path)?;

        let (db_sha256, db_bytes) = hash_and_sync_file(&dst_db_path)?;
        set_path_permissions(&dst_db_path, 0o600)?;

        let src_artifacts = local_data_root.join("artifacts");
        let dst_artifacts = generation_dir.join("artifacts");
        if src_artifacts.is_dir() {
            copy_dir_durable(&src_artifacts, &dst_artifacts, copy_file_durable)?;
        }

        // ASTRA-135 : qualifier présence, longueur exacte et SHA-256 de chaque objet live/prepared
        // référencé par la base copiée AVANT l'écriture de `COMPLETE.json` et la bascule de `current`.
        verify_generation_catalog_objects(&dst_db_path, &dst_artifacts)
            .map_err(StoreError::StorageCorrupt)?;

        let current = resolve_previous_verified_generation(persist_root, &generation_dir)?;
        if let Some(current) = current.as_deref()
            && let Some(previous) = ledger_position(&current.join(AUTHORITY_DB_FILENAME))?
        {
            let candidate = ledger_position(&dst_db_path)?.ok_or_else(|| {
                StoreError::RestoreIncomplete("instantané candidat sans lignée".to_owned())
            })?;
            crate::backup::ensure_monotonic_snapshot(&previous, &candidate, true)?;
            let candidate_conn =
                Connection::open_with_flags(&dst_db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            crate::backup::ensure_snapshot_filiation(&previous, &candidate_conn)?;
        }
        let marker = PersistSnapshotMarker {
            schema_version: SNAPSHOT_MARKER_SCHEMA_VERSION.to_owned(),
            generation_name: generation_name.clone(),
            created_at_ms,
            db_sha256: db_sha256.clone(),
            db_bytes,
            sqlite_user_version,
        };
        let marker_bytes = serde_json::to_vec_pretty(&marker)
            .map_err(|err| StoreError::EvidenceUnavailable(err.to_string()))?;
        let marker_path = generation_dir.join(COMPLETE_MARKER_NAME);
        write_atomic_durable(&marker_path, &marker_bytes, 0o600)?;
        sync_dir(&generation_dir)?;

        swap_current_symlink_atomic(persist_root, &generation_name)?;
        published = true;
        sync_dir(persist_root)?;

        let pruned_generations = prune_old_generations(
            persist_root,
            &generation_name,
            current.as_deref(),
            retain_generations.max(DEFAULT_RETAINED_GENERATIONS),
        )?;

        Ok(PersistSyncOutcome {
            generation_name: generation_name.clone(),
            generation_dir: generation_dir.clone(),
            db_sha256,
            db_bytes,
            pruned_generations,
        })
    })();

    if sync_result.is_err() && !published {
        let _ = fs::remove_dir_all(&generation_dir);
    }
    sync_result
}

fn precheck_live_snapshot_lineage(
    src_db_path: &Path,
    persist_root: &Path,
) -> Result<(), StoreError> {
    let Some(current) = resolve_previous_verified_generation(persist_root, Path::new(""))? else {
        return Ok(());
    };
    let Some(previous) = ledger_position(&current.join(AUTHORITY_DB_FILENAME))? else {
        return Ok(());
    };
    let src_conn = Connection::open_with_flags(
        src_db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    src_conn.busy_timeout(Duration::from_secs(5))?;
    if !src_conn.table_exists(None, "daemon_state")? {
        return Err(StoreError::RestoreIncomplete(
            "instantané candidat sans lignée".to_owned(),
        ));
    }
    let candidate = crate::backup::read_snapshot_lineage(&src_conn)?;
    crate::backup::ensure_monotonic_snapshot(&previous, &candidate, true)?;
    crate::backup::ensure_snapshot_filiation(&previous, &src_conn)?;
    Ok(())
}

fn resolve_previous_verified_generation(
    persist_root: &Path,
    new_generation_dir: &Path,
) -> Result<Option<PathBuf>, StoreError> {
    let mut rejections = Vec::new();
    let mut current = resolve_current_symlink(persist_root, &mut rejections);
    if !rejections.is_empty() {
        return Err(StoreError::RestoreIncomplete(rejections.join(", ")));
    }
    if current
        .as_deref()
        .is_none_or(|path| verify_generation_dir(path).is_err())
    {
        let mut candidates = scan_persist_inventory(persist_root)?.generations_newest_first;
        candidates.retain(|path| path != new_generation_dir);
        let previous_required = current.is_some() || !candidates.is_empty();
        current = fallback_generation(candidates, &mut rejections)?.map(|(path, _)| path);
        if previous_required && current.is_none() {
            return Err(StoreError::RestoreIncomplete(
                "aucune génération valide".into(),
            ));
        }
    }
    Ok(current)
}

/// Hydrate `local_data_root` depuis `persist_root` en mode **fail-closed**.
///
/// - Si `persist_root` est absent ou ne contient aucun artefact de persistance, retourne
///   [`HydrationOutcome::FreshEmpty`].
/// - Sinon, tente dans l'ordre :
///   1. la cible du lien atomique `current` (vérifiée par `COMPLETE.json` + `SHA-256` + `integrity_check`),
///   2. la génération `gen-*` complète à la position de ledger la plus avancée,
///   3. le répertoire historique `data/` (migration transparente),
///   4. le répertoire orphelin `data.old.*` ou `data.next.*` le plus récent dont la base passe `integrity_check`.
/// - Pour 1 et 2, une base locale que la publication accepterait par-dessus la génération retenue
///   est conservée ([`HydrationOutcome::LocalRetained`]) : l'init peut être relancé sans perte.
/// - Si des artefacts existent sur `persist_root` mais qu'aucun n'est intègre, échoue **fail-closed**
///   et ne démarre jamais sur un ledger vide.
///
/// # Errors
/// Retourne [`StoreError::EvidenceUnavailable`] en cas de persistance corrompue/incomplète sans
/// candidat intègre ou d'échec de vérification `SQLite`, ou [`StoreError::Io`] en cas d'erreur de copie.
pub fn hydrate_from_persist_root(
    persist_root: &Path,
    local_data_root: &Path,
) -> Result<HydrationOutcome, StoreError> {
    hydrate_from_persist_root_with_timeout(
        persist_root,
        local_data_root,
        DEFAULT_WRITER_LOCK_TIMEOUT,
    )
}

/// Variante de [`hydrate_from_persist_root`] bornant l'attente du verrou écrivain `.writer.lock`.
///
/// # Errors
/// Identique à [`hydrate_from_persist_root`], plus [`StoreError::StorageBusy`] si un écrivain
/// actif détient toujours `.writer.lock` au-delà de `writer_lock_timeout`.
pub fn hydrate_from_persist_root_with_timeout(
    persist_root: &Path,
    local_data_root: &Path,
    writer_lock_timeout: Duration,
) -> Result<HydrationOutcome, StoreError> {
    fs::create_dir_all(local_data_root)?;
    fs::create_dir_all(local_data_root.join("artifacts"))?;
    fs::create_dir_all(local_data_root.join("maintenance"))?;

    if !persist_root.exists() {
        return Ok(HydrationOutcome::FreshEmpty);
    }

    let _writer_lock = acquire_persist_writer_lock(persist_root, writer_lock_timeout)?;
    hydrate_from_persist_root_inner(persist_root, local_data_root)
}

/// Hydrate `local_data_root` depuis `persist_root` alors que l'appelant détient déjà
/// [`PersistWriterLock`] (rattrapage de sécurité au boot de `unleashd` avant ouverture RW).
///
/// # Errors
/// Identique à [`hydrate_from_persist_root`].
pub fn hydrate_from_persist_root_holding_lock(
    persist_root: &Path,
    local_data_root: &Path,
    _writer_lock: &PersistWriterLock,
) -> Result<HydrationOutcome, StoreError> {
    fs::create_dir_all(local_data_root)?;
    fs::create_dir_all(local_data_root.join("artifacts"))?;
    fs::create_dir_all(local_data_root.join("maintenance"))?;

    if !persist_root.exists() {
        return Ok(HydrationOutcome::FreshEmpty);
    }

    hydrate_from_persist_root_inner(persist_root, local_data_root)
}

fn hydrate_from_persist_root_inner(
    persist_root: &Path,
    local_data_root: &Path,
) -> Result<HydrationOutcome, StoreError> {
    let inventory = scan_persist_inventory(persist_root)?;
    if !inventory.has_any_persistence_artifact() {
        return Ok(HydrationOutcome::FreshEmpty);
    }

    let mut rejection_reasons: Vec<String> = Vec::new();

    // 1. Cible du lien atomique `current`.
    if let Some(current_target) = resolve_current_symlink(persist_root, &mut rejection_reasons) {
        match verify_generation_dir(&current_target) {
            Ok(db_sha256) => {
                if restore_dir_into_local(&current_target, local_data_root, false)? {
                    return Ok(HydrationOutcome::LocalRetained {
                        published_dir: current_target,
                    });
                }
                verify_local_hydrated_db(local_data_root, Some(&db_sha256))?;
                return Ok(HydrationOutcome::Restored {
                    source_dir: current_target,
                    source_kind: HydrationSourceKind::CurrentSymlink,
                    db_sha256,
                });
            }
            Err(reason) => {
                rejection_reasons.push(format!("current ({}): {reason}", current_target.display()));
            }
        }
    }

    // 2. Même référence qu’à la publication, même si les horloges divergent.
    if let Some((source_dir, db_sha256)) =
        fallback_generation(inventory.generations_newest_first, &mut rejection_reasons)?
    {
        if restore_dir_into_local(&source_dir, local_data_root, false)? {
            return Ok(HydrationOutcome::LocalRetained {
                published_dir: source_dir,
            });
        }
        verify_local_hydrated_db(local_data_root, Some(&db_sha256))?;
        return Ok(HydrationOutcome::Restored {
            source_dir,
            source_kind: HydrationSourceKind::CompleteGenerationFallback,
            db_sha256,
        });
    }

    // 3. Répertoire historique `data/`.
    if let Some(ref legacy_data) = inventory.legacy_data_dir {
        match verify_legacy_dir(legacy_data) {
            Ok(db_sha256) => {
                restore_dir_into_local(legacy_data, local_data_root, true)?;
                verify_local_hydrated_db(local_data_root, None)?;
                return Ok(HydrationOutcome::Restored {
                    source_dir: legacy_data.clone(),
                    source_kind: HydrationSourceKind::LegacyDataDir,
                    db_sha256,
                });
            }
            Err(reason) => {
                rejection_reasons
                    .push(format!("legacy data ({}): {reason}", legacy_data.display()));
            }
        }
    }

    // 4. Répertoires orphelins `data.old.*` / `data.next.*` triés du plus récent au plus ancien.
    for orphan_dir in &inventory.legacy_orphans_newest_first {
        match verify_legacy_dir(orphan_dir) {
            Ok(db_sha256) => {
                restore_dir_into_local(orphan_dir, local_data_root, true)?;
                verify_local_hydrated_db(local_data_root, None)?;
                return Ok(HydrationOutcome::Restored {
                    source_dir: orphan_dir.clone(),
                    source_kind: HydrationSourceKind::LegacyOrphanDir,
                    db_sha256,
                });
            }
            Err(reason) => {
                rejection_reasons.push(format!("orphan ({}): {reason}", orphan_dir.display()));
            }
        }
    }

    Err(StoreError::EvidenceUnavailable(format!(
        "hydratation fail-closed refusée : artefacts présents sous {} mais aucun instantané SQLite intègre ({})",
        persist_root.display(),
        rejection_reasons.join(" ; ")
    )))
}

struct PersistInventory {
    has_current_entry: bool,
    generations_newest_first: Vec<PathBuf>,
    legacy_data_dir: Option<PathBuf>,
    legacy_orphans_newest_first: Vec<PathBuf>,
}

impl PersistInventory {
    fn has_any_persistence_artifact(&self) -> bool {
        self.has_current_entry
            || !self.generations_newest_first.is_empty()
            || self.legacy_data_dir.is_some()
            || !self.legacy_orphans_newest_first.is_empty()
    }
}

fn scan_persist_inventory(persist_root: &Path) -> Result<PersistInventory, StoreError> {
    let mut has_current_entry = false;
    let mut generations: Vec<(String, PathBuf)> = Vec::new();
    let mut legacy_data_dir: Option<PathBuf> = None;
    let mut orphans: Vec<(u128, String, PathBuf)> = Vec::new();

    for entry_res in fs::read_dir(persist_root)? {
        let entry = entry_res?;
        let name_os = entry.file_name();
        let name = name_os.to_string_lossy().into_owned();
        let path = entry.path();

        if name == CURRENT_LINK_NAME {
            has_current_entry = true;
            continue;
        }
        if matches!(
            name.as_str(),
            "backups"
                | "lost+found"
                | ".snapshot"
                | ".DS_Store"
                | WRITER_LOCK_NAME
                | ".publish.lock"
        ) || name.starts_with(".current.tmp.")
        {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        if name.starts_with(GENERATION_PREFIX) {
            generations.push((name, path));
        } else if name == "data" {
            if dir_has_entries(&path)? {
                legacy_data_dir = Some(path);
            }
        } else if (name.starts_with("data.old.") || name.starts_with("data.next."))
            && dir_has_entries(&path)?
        {
            orphans.push((mtime_ns(&meta), name, path));
        }
    }

    generations.sort_by(|a, b| b.0.cmp(&a.0));
    orphans.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    Ok(PersistInventory {
        has_current_entry,
        generations_newest_first: generations.into_iter().map(|(_, p)| p).collect(),
        legacy_data_dir,
        legacy_orphans_newest_first: orphans.into_iter().map(|(_, _, p)| p).collect(),
    })
}

fn resolve_current_symlink(persist_root: &Path, rejections: &mut Vec<String>) -> Option<PathBuf> {
    let link_path = persist_root.join(CURRENT_LINK_NAME);
    let meta = match fs::symlink_metadata(&link_path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return None,
        Err(err) => {
            rejections.push(format!("impossible de lire le lien current : {err}"));
            return None;
        }
    };
    if !meta.file_type().is_symlink() {
        rejections.push("current n'est pas un lien symbolique".to_owned());
        return None;
    }
    let raw_target = match fs::read_link(&link_path) {
        Ok(t) => t,
        Err(err) => {
            rejections.push(format!(
                "lecture de la cible du lien current impossible : {err}"
            ));
            return None;
        }
    };
    if raw_target.is_absolute()
        || raw_target.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        rejections.push(format!(
            "cible du lien current hors persist_root refusée : {}",
            raw_target.display()
        ));
        return None;
    }
    let resolved = persist_root.join(&raw_target);
    if !resolved.is_dir() {
        rejections.push(format!(
            "cible du lien current introuvable ou non répertoire : {}",
            resolved.display()
        ));
        return None;
    }
    Some(resolved)
}

fn generation_digest(dir: &Path) -> Result<Option<String>, StoreError> {
    let marker_path = dir.join(COMPLETE_MARKER_NAME);
    let db_path = dir.join(AUTHORITY_DB_FILENAME);
    if !marker_path.try_exists()? || !db_path.try_exists()? {
        return Ok(None);
    }
    let Ok(marker) = serde_json::from_slice::<PersistSnapshotMarker>(&fs::read(marker_path)?)
    else {
        return Ok(None);
    };
    if marker.schema_version != SNAPSHOT_MARKER_SCHEMA_VERSION {
        return Ok(None);
    }
    let (digest, bytes) = hash_file(&db_path)?;
    Ok((digest == marker.db_sha256 && bytes == marker.db_bytes).then_some(digest))
}

fn verify_generation_dir(gen_dir: &Path) -> Result<String, String> {
    let digest = generation_digest(gen_dir)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            format!("{COMPLETE_MARKER_NAME} ou base absent, invalide ou empreinte divergente")
        })?;
    let db_path = gen_dir.join(AUTHORITY_DB_FILENAME);
    verify_sqlite_file_integrity(&db_path, true)?;
    verify_generation_catalog_objects(&db_path, &gen_dir.join("artifacts"))?;
    Ok(digest)
}

/// Qualifie chaque objet `live` ou `prepared` référencé par `object_records` dans la base `db_path` :
/// présence, fichier régulier non lien symbolique sous `artifacts_root`, longueur exacte et SHA-256
/// (`ASTRA-135`). Les bases de test synthétiques sans table `object_records` restent admises.
fn verify_generation_catalog_objects(db_path: &Path, artifacts_root: &Path) -> Result<(), String> {
    let uri = format!("file:{}?immutable=1", db_path.display());
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|err| format!("ouverture SQLite catalogue objets impossible ({err})"))?;

    let has_table: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'object_records')",
            [],
            |row| row.get(0),
        )
        .map_err(|err| format!("vérification table object_records impossible ({err})"))?;
    if !has_table {
        return Ok(());
    }

    let mut stmt = conn
        .prepare(
            "SELECT object_hash, relative_path, byte_length
             FROM object_records
             WHERE state IN ('live', 'prepared')
             ORDER BY object_hash ASC",
        )
        .map_err(|err| format!("lecture catalogue object_records impossible ({err})"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .map_err(|err| format!("itération catalogue object_records impossible ({err})"))?;

    for item in rows {
        let (expected_hash_s, rel_path, expected_len_i64) =
            item.map_err(|err| format!("ligne object_records illisible ({err})"))?;
        let expected_len = u64::try_from(expected_len_i64)
            .map_err(|_| format!("byte_length négatif pour l'objet '{rel_path}'"))?;
        let expected_digest: unleash_domain::Sha256Digest = expected_hash_s
            .parse()
            .map_err(|err| format!("object_hash invalide '{expected_hash_s}' ({err})"))?;
        let abs_path = crate::objects::safe_artifact_path(artifacts_root, &rel_path)
            .map_err(|err| format!("chemin d'objet invalide '{rel_path}' ({err})"))?;
        let meta = fs::symlink_metadata(&abs_path)
            .map_err(|err| format!("objet référencé absent ou illisible '{rel_path}' ({err})"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!(
                "objet référencé '{rel_path}' doit être un fichier régulier (hors lien symbolique)"
            ));
        }
        let (actual_hex, actual_len) = hash_file(&abs_path)
            .map_err(|err| format!("lecture objet '{rel_path}' impossible ({err})"))?;
        if actual_len != expected_len {
            return Err(format!(
                "taille divergente pour l'objet '{rel_path}' : observé {actual_len}, attendu {expected_len}"
            ));
        }
        let actual_prefixed = format!("sha256:{actual_hex}");
        if actual_prefixed != expected_digest.as_prefixed_str() {
            return Err(format!(
                "empreinte SHA-256 corrompue pour l'objet '{rel_path}' : observé {actual_prefixed}, attendu {}",
                expected_digest.as_prefixed_str()
            ));
        }
    }
    Ok(())
}

fn fallback_generation(
    candidates: Vec<PathBuf>,
    rejections: &mut Vec<String>,
) -> Result<Option<(PathBuf, String)>, StoreError> {
    let mut best = None;
    let mut position = None;
    for path in candidates {
        let digest = match verify_generation_dir(&path) {
            Ok(digest) => digest,
            Err(reason) => {
                rejections.push(format!("generation ({}): {reason}", path.display()));
                continue;
            }
        };
        let next = ledger_position(&path.join(AUTHORITY_DB_FILENAME))?;
        match (&position, &next) {
            (Some(old), Some(new)) => {
                if crate::backup::ensure_monotonic_snapshot(new, old, true).is_ok() {
                    continue;
                }
                crate::backup::ensure_monotonic_snapshot(old, new, false)?;
            }
            (_, None) if best.is_some() => continue,
            _ => {}
        }
        best = Some((path, digest));
        position = next;
    }
    Ok(best)
}

fn verify_legacy_dir(dir: &Path) -> Result<String, String> {
    let db_path = dir.join(AUTHORITY_DB_FILENAME);
    if !db_path.is_file() {
        return Err(format!("{AUTHORITY_DB_FILENAME} absent"));
    }
    let (sha256, bytes) =
        hash_file(&db_path).map_err(|err| format!("lecture DB impossible ({err})"))?;
    if bytes == 0 {
        return Err("fichier SQLite vide (0 octet)".to_owned());
    }
    // Pour une base historique pouvant contenir un WAL adjacent, l'intégrité est contrôlée après
    // ouverture lecture seule (immutable=0 si WAL absent, ou copie temporaire si WAL présent).
    let wal_path = dir.join(format!("{AUTHORITY_DB_FILENAME}-wal"));
    if wal_path.is_file() {
        verify_sqlite_file_integrity(&db_path, false)?;
    } else {
        verify_sqlite_file_integrity(&db_path, true)?;
    }
    Ok(sha256)
}

fn verify_sqlite_file_integrity(db_path: &Path, immutable: bool) -> Result<(), String> {
    let conn = if immutable {
        let uri = format!("file:{}?immutable=1", db_path.display());
        Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    } else {
        Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    }
    .map_err(|err| format!("ouverture SQLite impossible ({err})"))?;

    verify_sqlite_conn_integrity(&conn)
}

fn verify_sqlite_conn_integrity(conn: &Connection) -> Result<(), String> {
    let mut stmt = conn
        .prepare("PRAGMA integrity_check")
        .map_err(|err| format!("PRAGMA integrity_check impossible ({err})"))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|err| format!("exécution PRAGMA integrity_check impossible ({err})"))?;
    let mut results = Vec::new();
    for row in rows {
        results.push(row.map_err(|err| format!("lecture PRAGMA integrity_check ({err})"))?);
    }
    if results.len() == 1
        && results
            .first()
            .is_some_and(|row| row.eq_ignore_ascii_case("ok"))
    {
        Ok(())
    } else {
        Err(format!(
            "PRAGMA integrity_check en échec : {}",
            results.join("; ")
        ))
    }
}

fn backup_sqlite_online(src_db_path: &Path, dst_db_path: &Path) -> Result<i64, StoreError> {
    let src_conn = Connection::open_with_flags(
        src_db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    src_conn.busy_timeout(Duration::from_secs(5))?;

    let mut dst_conn = Connection::open_with_flags(
        dst_db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    dst_conn.busy_timeout(Duration::from_secs(5))?;
    dst_conn.execute_batch("PRAGMA journal_mode = DELETE; PRAGMA synchronous = FULL;")?;

    {
        let backup = Backup::new(&src_conn, &mut dst_conn)?;
        backup.run_to_completion(256, Duration::from_millis(5), None)?;
    }
    drop(src_conn);

    verify_sqlite_conn_integrity(&dst_conn).map_err(StoreError::EvidenceUnavailable)?;
    let user_version: i64 = dst_conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    drop(dst_conn);
    Ok(user_version)
}

fn restore_dir_into_local(
    src_dir: &Path,
    local_data_root: &Path,
    copy_wal_sidecars: bool,
) -> Result<bool, StoreError> {
    // Générations publiées seulement : `data/` historique n'a pas de lignée comparable.
    let retained = !copy_wal_sidecars && local_ledger_covers(src_dir, local_data_root)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let path = local_data_root.join(format!("{AUTHORITY_DB_FILENAME}{suffix}"));
        match fs::symlink_metadata(path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
            Ok(_) => return Err(StoreError::RestoreIncomplete("ledger local actif".into())),
        }
    }

    let src_db = src_dir.join(AUTHORITY_DB_FILENAME);
    let dst_db = local_data_root.join(AUTHORITY_DB_FILENAME);
    let config = crate::StoreConfig::new(local_data_root);
    let install = |src: &Path, dst: &Path| crate::backup::hydrate_snapshot_file(&config, src, dst);

    // ASTRA-135 : installer et qualifier tous les objets référencés AVANT d'installer la base
    // `unleash-authority.db`, afin qu'une coupure entre deux objets ne laisse jamais une base
    // pointant vers des artefacts locaux absents ou incomplets.
    let src_artifacts = src_dir.join("artifacts");
    let dst_artifacts = local_data_root.join("artifacts");
    if src_artifacts.is_dir() {
        copy_dir_durable(&src_artifacts, &dst_artifacts, install)?;
    } else {
        fs::create_dir_all(&dst_artifacts)?;
    }
    let catalog_db = if retained { &dst_db } else { &src_db };
    verify_generation_catalog_objects(catalog_db, &dst_artifacts)
        .map_err(StoreError::RestoreIncomplete)?;

    if !retained {
        install(&src_db, &dst_db)?;
    }

    if copy_wal_sidecars {
        for suffix in ["-wal", "-shm"] {
            let sidecar_src = src_dir.join(format!("{AUTHORITY_DB_FILENAME}{suffix}"));
            if sidecar_src.is_file() {
                let sidecar_dst = local_data_root.join(format!("{AUTHORITY_DB_FILENAME}{suffix}"));
                install(&sidecar_src, &sidecar_dst)?;
            }
        }
    }

    fs::create_dir_all(local_data_root.join("maintenance"))?;
    set_dir_permissions_0700(local_data_root)?;
    sync_dir(local_data_root)?;
    Ok(retained)
}

/// Vérifie `PRAGMA integrity_check` sur `unleash-authority.db` s'il existe déjà sous `local_data_root`.
///
/// Retourne `Ok(true)` si une base existante a été vérifiée intègre, `Ok(false)` si la racine est
/// neuve (aucune base présente). Échoue en mode **fail-closed** si la base est illisible ou corrompue.
///
/// # Errors
/// Retourne [`StoreError::EvidenceUnavailable`] si la base existante échoue à `PRAGMA integrity_check`.
pub fn verify_existing_local_db_integrity(local_data_root: &Path) -> Result<bool, StoreError> {
    let local_db = local_data_root.join(AUTHORITY_DB_FILENAME);
    if !local_db.exists() {
        return Ok(false);
    }
    verify_sqlite_file_integrity(&local_db, false).map_err(StoreError::EvidenceUnavailable)?;
    Ok(true)
}

fn verify_local_hydrated_db(
    local_data_root: &Path,
    expected_sha256: Option<&str>,
) -> Result<(), StoreError> {
    let local_db = local_data_root.join(AUTHORITY_DB_FILENAME);
    if let Some(expected) = expected_sha256 {
        let (actual, _) = hash_file(&local_db)?;
        if actual != expected {
            return Err(StoreError::EvidenceUnavailable(format!(
                "vérification post-hydratation échouée : SHA-256 local {actual} != attendu {expected}"
            )));
        }
    }
    verify_sqlite_file_integrity(&local_db, expected_sha256.is_some())
        .map_err(StoreError::EvidenceUnavailable)
}

#[cfg(unix)]
fn swap_current_symlink_atomic(persist_root: &Path, target_name: &str) -> Result<(), StoreError> {
    let seq = GEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_link = persist_root.join(format!(".current.tmp.{}.{seq}", std::process::id()));
    let final_link = persist_root.join(CURRENT_LINK_NAME);
    if tmp_link.exists() || fs::symlink_metadata(&tmp_link).is_ok() {
        let _ = fs::remove_file(&tmp_link);
    }
    std::os::unix::fs::symlink(target_name, &tmp_link)?;
    fs::rename(&tmp_link, &final_link)?;
    Ok(())
}

#[cfg(not(unix))]
fn swap_current_symlink_atomic(_persist_root: &Path, _target_name: &str) -> Result<(), StoreError> {
    Err(StoreError::EvidenceUnavailable(
        "swap atomique par lien symbolique non supporté hors Unix".to_owned(),
    ))
}

fn prune_old_generations(
    persist_root: &Path,
    active_generation_name: &str,
    verified_fallback: Option<&Path>,
    retain: usize,
) -> Result<usize, StoreError> {
    let mut complete_gens: Vec<(String, PathBuf)> = Vec::new();
    let mut incomplete_gens: Vec<PathBuf> = Vec::new();

    for entry_res in fs::read_dir(persist_root)? {
        let entry = entry_res?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if name.starts_with(".current.tmp.") {
            let _ = fs::remove_file(&path);
            continue;
        }
        if !name.starts_with(GENERATION_PREFIX) {
            continue;
        }
        if !entry.file_type()?.is_dir() {
            continue;
        }
        if name == active_generation_name || path.join(COMPLETE_MARKER_NAME).is_file() {
            complete_gens.push((name, path));
        } else {
            incomplete_gens.push(path);
        }
    }

    let mut pruned = 0_usize;
    for dir in incomplete_gens {
        if fs::remove_dir_all(&dir).is_ok() {
            pruned = pruned.saturating_add(1);
        }
    }

    complete_gens.sort_by(|a, b| b.0.cmp(&a.0));
    let mut kept = 1 + usize::from(verified_fallback.is_some());
    for (rank, (name, dir)) in complete_gens.into_iter().enumerate() {
        if name == active_generation_name || Some(dir.as_path()) == verified_fallback {
            continue;
        }
        if kept < retain || rank < retain {
            match verify_generation_dir(&dir) {
                Ok(_) if kept < retain => {
                    kept += 1;
                    continue;
                }
                // Les générations invalides encore dans la fenêtre nominale restent examinables.
                Err(_) if rank < retain => continue,
                _ => {}
            }
        }
        if fs::remove_dir_all(&dir).is_ok() {
            pruned = pruned.saturating_add(1);
        }
    }
    if pruned > 0 {
        sync_dir(persist_root)?;
    }
    Ok(pruned)
}

fn copy_dir_durable(
    src: &Path,
    dst: &Path,
    install: impl Fn(&Path, &Path) -> Result<(), StoreError> + Copy,
) -> Result<(), StoreError> {
    fs::create_dir_all(dst)?;
    if !fs::symlink_metadata(dst)?.is_dir() {
        return Err(StoreError::RestoreIncomplete(
            "répertoire local divergent".into(),
        ));
    }
    for entry_res in fs::read_dir(src)? {
        let entry = entry_res?;
        let file_type = entry.file_type()?;
        let src_child = entry.path();
        let dst_child = dst.join(entry.file_name());
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            copy_dir_durable(&src_child, &dst_child, install)?;
        } else if file_type.is_file() {
            install(&src_child, &dst_child)?;
        }
    }
    sync_dir(dst)?;
    Ok(())
}

fn copy_file_durable(src: &Path, dst: &Path) -> Result<(), StoreError> {
    fs::copy(src, dst)?;
    set_path_permissions(dst, 0o600)?;
    let file = File::open(dst)?;
    file.sync_all()?;
    Ok(())
}

fn hash_and_sync_file(path: &Path) -> Result<(String, u64), StoreError> {
    hash_file_inner(path, true)
}

fn hash_file(path: &Path) -> Result<(String, u64), StoreError> {
    hash_file_inner(path, false)
}

fn hash_file_inner(path: &Path, sync_first: bool) -> Result<(String, u64), StoreError> {
    let mut file = File::open(path)?;
    if sync_first {
        file.sync_all()?;
    }
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 8 * 1024];
    let mut total = 0_u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if let Some(chunk) = buf.get(..n) {
            hasher.update(chunk);
        }
        total = total.saturating_add(u64::try_from(n).unwrap_or(0));
    }
    Ok((hex::encode(hasher.finalize()), total))
}

fn walk_artifacts_fingerprint(
    dir: &Path,
    count: &mut u64,
    total_bytes: &mut u64,
    max_mtime_ns: &mut u128,
) -> Result<(), StoreError> {
    for entry_res in fs::read_dir(dir)? {
        let entry = entry_res?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            walk_artifacts_fingerprint(&path, count, total_bytes, max_mtime_ns)?;
        } else if ft.is_file() {
            let meta = entry.metadata()?;
            *count = count.saturating_add(1);
            *total_bytes = total_bytes.saturating_add(meta.len());
            *max_mtime_ns = (*max_mtime_ns).max(mtime_ns(&meta));
        }
    }
    Ok(())
}

fn dir_has_entries(path: &Path) -> Result<bool, StoreError> {
    let mut iter = fs::read_dir(path)?;
    Ok(iter.next().is_some())
}

fn mtime_ns(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

fn current_unix_ms() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    u64::try_from(millis).unwrap_or(u64::MAX)
}

#[test]
fn t_f002_m16_current_never_moves_back_within_a_stream() {
    let source = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let db = Connection::open(source.path().join(AUTHORITY_DB_FILENAME)).unwrap();
    db.execute_batch(
        "CREATE TABLE daemon_state(singleton INTEGER, authority_generation TEXT, stream_id TEXT, daemon_epoch INTEGER);
        INSERT INTO daemon_state VALUES(1,'authority','stream',3);
        CREATE TABLE events(sequence INTEGER); INSERT INTO events VALUES(20);",
    )
    .unwrap();
    let publish = || sync_live_snapshot(source.path(), dest.path(), 3);
    publish().unwrap();
    let current = || fs::read_link(dest.path().join("current")).unwrap();
    let first = current();
    db.execute_batch("UPDATE events SET sequence=19").unwrap();
    assert!(publish().is_err());
    assert_eq!(current(), first);
    // T-F002-010 : un redémarrage ne justifie pas la perte d’un événement publié.
    db.execute_batch("UPDATE daemon_state SET daemon_epoch=4")
        .unwrap();
    assert!(matches!(publish(), Err(StoreError::StaleFence { .. })));
    assert_eq!(current(), first);
    db.execute_batch("UPDATE daemon_state SET daemon_epoch=2;UPDATE events SET sequence=21")
        .unwrap();
    assert!(publish().is_err());
    assert_eq!(current(), first);
    db.execute_batch("UPDATE daemon_state SET daemon_epoch=3")
        .unwrap();
    for target in [AUTHORITY_DB_FILENAME, COMPLETE_MARKER_NAME] {
        publish().unwrap();
        assert_ne!(current(), first);
        fs::write(dest.path().join(current()).join(target), b"broken").unwrap();
        let local = tempfile::tempdir().unwrap();
        assert!(matches!(
            hydrate_from_persist_root(dest.path(), local.path()).unwrap(),
            HydrationOutcome::Restored {
                source_kind: HydrationSourceKind::CompleteGenerationFallback,
                ..
            }
        ));
        sync_live_snapshot(local.path(), dest.path(), 3).unwrap();
        verify_generation_dir(&dest.path().join(current())).unwrap();
    }
}

#[test]
fn t_f002_m37_missing_pointer_keeps_highest_verified_ledger() {
    let source = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let db = Connection::open(source.path().join(AUTHORITY_DB_FILENAME)).unwrap();
    db.execute_batch(
        "CREATE TABLE daemon_state(singleton INTEGER, authority_generation TEXT, stream_id TEXT, daemon_epoch INTEGER);
        INSERT INTO daemon_state VALUES(1,'authority','stream',3);
        CREATE TABLE events(sequence INTEGER); INSERT INTO events VALUES(20);",
    )
    .unwrap();
    let publish = || sync_live_snapshot(source.path(), dest.path(), 3);
    let first = publish().unwrap();
    let pointer = dest.path().join(CURRENT_LINK_NAME);
    fs::remove_file(&pointer).unwrap();
    db.execute_batch("UPDATE events SET sequence=19").unwrap();
    assert!(matches!(publish(), Err(StoreError::StaleFence { .. })));
    assert!(fs::symlink_metadata(&pointer).is_err());
    db.execute_batch("UPDATE events SET sequence=21").unwrap();
    let second = publish().unwrap();
    fs::remove_file(&pointer).unwrap();
    // Horloge du premier éditeur en avance sur celle du suivant.
    let future = dest.path().join("gen-999999999999999-1-000001");
    fs::rename(first.generation_dir, future).unwrap();
    let local = tempfile::tempdir().unwrap();
    assert!(matches!(
        hydrate_from_persist_root(dest.path(), local.path()).unwrap(),
        HydrationOutcome::Restored { source_dir, .. } if source_dir == second.generation_dir
    ));
    db.execute_batch("UPDATE events SET sequence=20").unwrap();
    assert!(matches!(publish(), Err(StoreError::StaleFence { .. })));
}

// T-F002-010 / T-F018-007 : l’init peut être relancé sur un disque déjà utilisé.
#[test]
fn t_f002_m37_hydration_preserves_local_progress_and_sidecars() {
    let source = tempfile::tempdir().unwrap();
    fs::create_dir(source.path().join("artifacts")).unwrap();
    fs::write(source.path().join("artifacts/shared"), b"published").unwrap();
    let dest = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    Connection::open(source.path().join(AUTHORITY_DB_FILENAME))
        .unwrap()
        .execute_batch("CREATE TABLE events(sequence INTEGER); INSERT INTO events VALUES(20);")
        .unwrap();
    sync_live_snapshot(source.path(), dest.path(), 3).unwrap();
    let hydrate = || hydrate_from_persist_root(dest.path(), local.path());
    hydrate().unwrap();
    let extra = local.path().join("artifacts/unique");
    fs::write(&extra, b"local").unwrap();
    hydrate().unwrap();
    assert_eq!(fs::read(extra).unwrap(), b"local");
    let shared = local.path().join("artifacts/shared");
    fs::write(&shared, b"changed").unwrap();
    assert!(hydrate().is_err());
    assert_eq!(fs::read(&shared).unwrap(), b"changed");
    fs::write(shared, b"published").unwrap();
    let db = local.path().join(AUTHORITY_DB_FILENAME);
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = local
            .path()
            .join(format!("{AUTHORITY_DB_FILENAME}{suffix}"));
        fs::write(&sidecar, b"in-flight").unwrap();
        assert!(hydrate().is_err());
        assert_eq!(fs::read(&sidecar).unwrap(), b"in-flight");
        fs::remove_file(sidecar).unwrap();
    }
    Connection::open(&db)
        .unwrap()
        .execute_batch("INSERT INTO events VALUES(21)")
        .unwrap();
    let before = hash_file(&db).unwrap();
    assert!(hydrate().is_err());
    assert_eq!(hash_file(&db).unwrap(), before);
}

// OPUS-026 : l’init relancé sur l’emptyDir conservé après un arrêt brutal garde le ledger local.
#[test]
fn t_opus_026_hydration_rerun_keeps_local_ledger_ahead_after_crash() {
    use rusqlite::config::DbConfig;
    let source = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    Connection::open(source.path().join(AUTHORITY_DB_FILENAME))
        .unwrap()
        .execute_batch(
            "CREATE TABLE daemon_state(singleton INTEGER, authority_generation TEXT, stream_id TEXT, daemon_epoch INTEGER);
            INSERT INTO daemon_state VALUES(1,'authority','stream',3);
            CREATE TABLE events(sequence INTEGER); INSERT INTO events VALUES(20);",
        )
        .unwrap();
    sync_live_snapshot(source.path(), dest.path(), 3).unwrap();
    let hydrate = || hydrate_from_persist_root(dest.path(), local.path());
    hydrate().unwrap();
    let db = local.path().join(AUTHORITY_DB_FILENAME);
    let last = || -> i64 {
        Connection::open(&db)
            .unwrap()
            .query_row("SELECT MAX(sequence) FROM events", [], |r| r.get(0))
            .unwrap()
    };
    // SIGKILL simulé : l’événement 21 n’existe que dans le WAL local, -wal et -shm subsistent.
    let conn = Connection::open(&db).unwrap();
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; INSERT INTO events VALUES(21);")
        .unwrap();
    drop(conn);
    let wal = local.path().join(format!("{AUTHORITY_DB_FILENAME}-wal"));
    assert!(wal.is_file());
    let outcome = hydrate();
    assert!(
        matches!(outcome, Ok(HydrationOutcome::LocalRetained { .. })),
        "{outcome:?}"
    );
    assert_eq!(last(), 21);
    // Position locale non monotone : refus, sans écraser la base locale.
    Connection::open(&db)
        .unwrap()
        .execute_batch("UPDATE daemon_state SET daemon_epoch=2")
        .unwrap();
    assert!(hydrate().is_err());
    assert_eq!(last(), 21);
}

// OPUS-104 : un fork de ledger issu de deux écrivains doit être refusé par la garde monotone
// même lorsque le candidat porte une époque et une séquence supérieures à la génération publiée.
#[test]
fn t_opus_104_monotonic_guard_rejects_forked_ledger_even_at_higher_epoch_and_sequence() {
    let base_a = tempfile::tempdir().unwrap();
    let writer_z = tempfile::tempdir().unwrap();
    let writer_r = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();

    // 1. Base A commune : epoch 3, événements 1..=20 avec event_id déterministe.
    {
        let conn = Connection::open(base_a.path().join(AUTHORITY_DB_FILENAME)).unwrap();
        conn.execute_batch(
            "CREATE TABLE daemon_state(singleton INTEGER, authority_generation TEXT, stream_id TEXT, daemon_epoch INTEGER);
             INSERT INTO daemon_state VALUES(1, 'authority', 'stream', 3);
             CREATE TABLE events(sequence INTEGER PRIMARY KEY, event_id TEXT NOT NULL);",
        )
        .unwrap();
        for seq in 1..=20_i64 {
            conn.execute(
                "INSERT INTO events(sequence, event_id) VALUES(?1, ?2)",
                rusqlite::params![seq, format!("a-{seq}")],
            )
            .unwrap();
        }
    }
    sync_live_snapshot(base_a.path(), dest.path(), 3).unwrap();

    // 2. Copie A -> Z, insère 21..=25 (z-*), publie : devient la référence publiée (3, 25, z-25).
    fs::copy(
        base_a.path().join(AUTHORITY_DB_FILENAME),
        writer_z.path().join(AUTHORITY_DB_FILENAME),
    )
    .unwrap();
    {
        let conn = Connection::open(writer_z.path().join(AUTHORITY_DB_FILENAME)).unwrap();
        for seq in 21..=25_i64 {
            conn.execute(
                "INSERT INTO events(sequence, event_id) VALUES(?1, ?2)",
                rusqlite::params![seq, format!("z-{seq}")],
            )
            .unwrap();
        }
    }
    let z_outcome = sync_live_snapshot(writer_z.path(), dest.path(), 3).unwrap();
    let current_before = fs::read_link(dest.path().join(CURRENT_LINK_NAME)).unwrap();
    assert_eq!(
        current_before.file_name(),
        z_outcome.generation_dir.file_name()
    );

    // 3. Copie A initial -> R (fork), passe en epoch 4, insère 21..=26 (r-*), tente de publier.
    fs::copy(
        base_a.path().join(AUTHORITY_DB_FILENAME),
        writer_r.path().join(AUTHORITY_DB_FILENAME),
    )
    .unwrap();
    {
        let conn = Connection::open(writer_r.path().join(AUTHORITY_DB_FILENAME)).unwrap();
        conn.execute_batch("UPDATE daemon_state SET daemon_epoch = 4")
            .unwrap();
        for seq in 21..=26_i64 {
            conn.execute(
                "INSERT INTO events(sequence, event_id) VALUES(?1, ?2)",
                rusqlite::params![seq, format!("r-{seq}")],
            )
            .unwrap();
        }
    }
    let fork_err = sync_live_snapshot(writer_r.path(), dest.path(), 3);
    assert!(
        matches!(fork_err, Err(StoreError::StaleFence { .. })),
        "OPUS-104 : un fork de ledger (4, 26, r-*) ne doit jamais écraser (3, 25, z-*), obtenu {fork_err:?}"
    );
    assert_eq!(
        fs::read_link(dest.path().join(CURRENT_LINK_NAME)).unwrap(),
        current_before,
        "current doit rester pointé sur la génération Z"
    );
    // Et une réhydratation sur un disque local portant R (fork) refuse aussi de retenir R.
    assert!(
        hydrate_from_persist_root(dest.path(), writer_r.path()).is_err(),
        "OPUS-104/026 : hydrate ne doit pas retenir un ledger local issu d'un fork"
    );

    // Témoin positif : Z poursuit légitimement en epoch 4 avec événement 26 -> accepté.
    {
        let conn = Connection::open(writer_z.path().join(AUTHORITY_DB_FILENAME)).unwrap();
        conn.execute_batch(
            "UPDATE daemon_state SET daemon_epoch = 4;
             INSERT INTO events(sequence, event_id) VALUES(26, 'z-26');",
        )
        .unwrap();
    }
    assert!(
        sync_live_snapshot(writer_z.path(), dest.path(), 3).is_ok(),
        "une progression de la même filiation doit rester admise"
    );
}

#[test]
fn t_f002_m16_racing_snapshots_keep_the_highest_position_and_lineage() {
    let source = |seq: i64, stream: &str| {
        let dir = tempfile::tempdir().unwrap();
        let db = Connection::open(dir.path().join(AUTHORITY_DB_FILENAME)).unwrap();
        db.execute_batch("CREATE TABLE daemon_state(singleton INTEGER, authority_generation TEXT, stream_id TEXT, daemon_epoch INTEGER);
                          CREATE TABLE events(sequence INTEGER);").unwrap();
        db.execute("INSERT INTO daemon_state VALUES(1, 'a', ?1, 4)", [stream])
            .unwrap();
        db.execute("INSERT INTO events VALUES(?1)", [seq]).unwrap();
        dir
    };
    let dest = tempfile::tempdir().unwrap();
    let barrier = std::sync::Barrier::new(2);
    let earlier = source(5, "stream");
    let later = source(6, "stream");
    let publish = |root: &Path| {
        barrier.wait();
        sync_live_snapshot(root, dest.path(), 2)
    };
    std::thread::scope(|scope| {
        let older = scope.spawn(|| publish(earlier.path()));
        let newer = scope.spawn(|| publish(later.path()));
        newer.join().unwrap().unwrap();
        assert!(matches!(
            older.join().unwrap(),
            Ok(_) | Err(StoreError::StaleFence { .. })
        ));
    });
    let current = dest.path().join(CURRENT_LINK_NAME);
    let selected = fs::read_link(&current).unwrap();
    assert!(matches!(
        sync_live_snapshot(source(7, "other").path(), dest.path(), 2),
        Err(StoreError::StaleFence { .. })
    ));
    assert_eq!(fs::read_link(&current).unwrap(), selected);
    let recovered = tempfile::tempdir().unwrap();
    hydrate_from_persist_root(dest.path(), recovered.path()).unwrap();
    let latest = ledger_position(&recovered.path().join(AUTHORITY_DB_FILENAME))
        .unwrap()
        .unwrap();
    assert_eq!((latest.daemon_epoch, latest.last_event_sequence), (4, 6));
    assert_eq!(latest.stream_id, "stream");
}
