// SPDX-License-Identifier: Apache-2.0
//! Sauvegardes cohérentes (`sqlite3_backup_step(-1)` + pins + rotation Q-12) et export borné (`REQ-PERSIST-010`).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use unleash_domain::{
    AuthorityGeneration, BackupId, Sequence, Sha256Digest, StreamId, TimestampMs,
};

use crate::config::{
    CutpointObserver, FaultTarget, StoreConfig, StoreCutpoint, WriteCriticality,
    check_injected_fault,
};
use crate::error::StoreError;
use crate::fs_sync::{
    set_dir_permissions_0700, set_path_permissions, sync_dir, write_atomic_durable,
};
use crate::objects::safe_artifact_path;
use crate::qualification::{
    compiled_sqlite_source_id, compiled_sqlite_version, inspect_and_verify_build,
};
use crate::schema;
use crate::writer::{ReaderRegistry, StoreWriterHandle, open_reader_connection};

/// Palier de rétention d'une sauvegarde (Q-12 : 7 quotidiennes, 4 hebdomadaires, manuelles).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupRetentionTier {
    /// Sauvegarde quotidienne automatique (rotation à 7).
    Daily,
    /// Sauvegarde hebdomadaire (rotation à 4).
    Weekly,
    /// Sauvegarde manuelle (conservée jusqu'à suppression explicite).
    Manual,
}

impl BackupRetentionTier {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Manual => "manual",
        }
    }
}

/// État d'un job de sauvegarde dans `backup_jobs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupJobState {
    /// Barrière acquise, attente de clôture des suppressions en vol.
    Preparing,
    /// Snapshot DB ou copie d'objets en cours.
    Copying,
    /// Vérifications `integrity_check`, `foreign_key_check` et hashes en cours.
    Verifying,
    /// Sauvegarde vérifiée, manifeste synchronisé, complète.
    Complete,
    /// Sauvegarde expirée par rotation dont le retrait physique a échoué et reste à reprendre (`W1-B`).
    CleanupPending,
    /// Sauvegarde abandonnée proprement.
    Aborted,
}

/// Entrée d'objet inclus dans le manifeste d'une sauvegarde.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupObjectEntry {
    /// Empreinte SHA-256 attendue.
    pub object_hash: Sha256Digest,
    /// Génération de l'incarnation copiée.
    pub object_generation: i64,
    /// Chemin relatif de stockage.
    pub relative_path: String,
    /// Taille exacte en octets.
    pub byte_length: u64,
}

/// Manifeste durable et signé d'une sauvegarde complète (`<backup_dir>/manifest.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
    /// Identifiant du job de sauvegarde.
    pub backup_id: BackupId,
    /// État final (`complete` exigé par `ValidateBackup`).
    pub state: BackupJobState,
    /// Version `SQLite` du build ayant produit le snapshot.
    pub sqlite_version: String,
    /// `sqlite_source_id()` exact du build.
    pub sqlite_source_id: String,
    /// Version du schéma `SQLite` au snapshot.
    pub schema_version: i64,
    /// Lignée d'autorité source.
    pub source_authority_generation: AuthorityGeneration,
    /// Flux d'événements du snapshot.
    pub snapshot_stream_id: StreamId,
    /// Séquence high-water mark du snapshot.
    pub snapshot_sequence: Sequence,
    /// Liste des objets inclus avec taille et hash.
    pub included_objects: Vec<BackupObjectEntry>,
    /// Résumé des comptes/budgets au snapshot.
    pub budgets_included: bool,
    /// Résumé des receipts/tombstones au snapshot.
    pub receipts_included: bool,
    /// Couverture déclarée (ex: `"db_and_objects"`).
    pub coverage: String,
    /// Palier de rétention (Q-12).
    pub retention_tier: BackupRetentionTier,
    /// Horodatage de création.
    pub created_at_ms: TimestampMs,
}

/// Demande de création d'une sauvegarde complète (`PrepareBackup`).
#[derive(Debug, Clone)]
pub struct PrepareBackupRequest {
    /// Nouvelle feuille cible autorisée, jamais précréée (par défaut sous `backups_dir/<backup_id>`).
    pub destination_dir: PathBuf,
    /// Palier de rétention (Q-12).
    pub retention_tier: BackupRetentionTier,
    /// Étiquette de couverture (`"db_and_objects"`).
    pub coverage: String,
}

/// Résultat d'une validation de sauvegarde (`ValidateBackup`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidateBackupReport {
    /// Identifiant de sauvegarde validé.
    pub backup_id: BackupId,
    /// Manifeste lu et vérifié.
    pub manifest: BackupManifest,
    /// Nombre d'objets lus et vérifiés par recalcul SHA-256.
    pub verified_object_count: usize,
    /// Résultat `PRAGMA integrity_check` (`ok`).
    pub integrity_check_ok: bool,
    /// Nombre d'anomalies `PRAGMA foreign_key_check` (`0`).
    pub foreign_key_violations: usize,
}

/// Jeton d'annulation pour un export borné en continu.
#[derive(Debug, Default, Clone)]
pub struct ExportCancellation {
    cancelled: Arc<AtomicBool>,
}

impl ExportCancellation {
    /// Crée un nouveau jeton d'annulation actif.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Demande l'annulation immédiate de l'export.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Indique si l'annulation a été demandée.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn check(&self) -> Result<(), StoreError> {
        if self.is_cancelled() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "export annulé par l'appelant".to_owned(),
            });
        }
        Ok(())
    }
}

/// Demande d'export borné par quota d'octets et taille de fragment (`R6`).
#[derive(Debug, Clone)]
pub struct BoundedExportRequest {
    /// Chemin final de publication (n'est créé que si l'export est 100 % complet sous quota).
    pub destination_path: PathBuf,
    /// Répertoire temporaire de staging inspectable.
    pub staging_dir: PathBuf,
    /// Quota maximal en octets (`None` = valeur `StoreConfig::export_max_bytes`, 8 MiB par défaut).
    pub max_bytes_override: Option<u64>,
    /// Taille maximale d'un fragment (`None` = `StoreConfig::export_chunk_bytes`, 256 KiB).
    pub chunk_bytes_override: Option<usize>,
    /// Jeton d'annulation optionnel.
    pub cancellation: ExportCancellation,
}

/// Issue d'un export borné réussi (jamais renvoyée si tronquée ou annulée).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedExportOutcome {
    /// Chemin du fichier final publié.
    pub destination_path: PathBuf,
    /// Nombre total d'octets écrits.
    pub bytes_written: u64,
    /// Nombre de fragments émis.
    pub chunks_written: usize,
    /// Statut explicite (`complete`).
    pub complete: bool,
}

struct SnapshotInspection {
    schema_version: i64,
    authority_generation: AuthorityGeneration,
    stream_id: StreamId,
    snapshot_sequence: Sequence,
    included_objects: Vec<BackupObjectEntry>,
    budgets_included: bool,
    receipts_included: bool,
}

fn verify_sqlite_integrity_and_fks(conn: &Connection) -> Result<(bool, usize), StoreError> {
    let mut ic_stmt = conn
        .prepare("PRAGMA integrity_check")
        .map_err(StoreError::from_rusqlite)?;
    let ic_rows = ic_stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(StoreError::from_rusqlite)?;
    let mut ic_msgs = Vec::new();
    for item in ic_rows {
        ic_msgs.push(item.map_err(StoreError::from_rusqlite)?);
    }
    let ic_ok = ic_msgs.len() == 1
        && ic_msgs
            .first()
            .is_some_and(|m| m.eq_ignore_ascii_case("ok"));
    if !ic_ok {
        return Err(StoreError::RestoreIncomplete(format!(
            "PRAGMA integrity_check en échec sur sauvegarde : {}",
            ic_msgs.join("; ")
        )));
    }

    let mut fk_stmt = conn
        .prepare("PRAGMA foreign_key_check")
        .map_err(StoreError::from_rusqlite)?;
    let fk_rows = fk_stmt
        .query_map([], |_| Ok(()))
        .map_err(StoreError::from_rusqlite)?;
    let mut fk_violations = 0_usize;
    for item in fk_rows {
        item.map_err(StoreError::from_rusqlite)?;
        fk_violations += 1;
    }
    if fk_violations > 0 {
        return Err(StoreError::RestoreIncomplete(format!(
            "PRAGMA foreign_key_check a détecté {fk_violations} violation(s)"
        )));
    }

    Ok((true, 0))
}

fn ensure_standalone_snapshot(backup_dir: &Path) -> Result<(), StoreError> {
    for name in ["db.sqlite-wal", "db.sqlite-shm", "db.sqlite-journal"] {
        match fs::symlink_metadata(backup_dir.join(name)) {
            Ok(_) => {
                return Err(StoreError::RestoreIncomplete(format!(
                    "le snapshot SQLite doit être autonome : fichier annexe {name}"
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn inspect_backup_snapshot(snapshot_db: &Path) -> Result<SnapshotInspection, StoreError> {
    let conn = Connection::open_with_flags(
        snapshot_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(StoreError::from_rusqlite)?;

    let (schema_version, auth_str, stream_str): (i64, String, String) = conn
        .query_row(
            "SELECT schema_version, authority_generation, stream_id FROM daemon_state WHERE singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(StoreError::from_rusqlite)?;

    let max_seq_i64: i64 = conn
        .query_row("SELECT COALESCE(MAX(sequence), 0) FROM events", [], |r| {
            r.get(0)
        })
        .map_err(StoreError::from_rusqlite)?;
    let budget_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM budget_accounts", [], |r| r.get(0))
        .map_err(StoreError::from_rusqlite)?;
    let receipt_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM command_receipts", [], |r| r.get(0))
        .map_err(StoreError::from_rusqlite)?;

    let mut stmt = conn
        .prepare(
            "SELECT object_hash, object_generation, relative_path, byte_length
             FROM object_records
             WHERE state IN ('live', 'prepared')
             ORDER BY object_hash ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |r| {
            let hash_s: String = r.get(0)?;
            let gen_v: i64 = r.get(1)?;
            let rel: String = r.get(2)?;
            let blen: i64 = r.get(3)?;
            Ok((hash_s, gen_v, rel, blen))
        })
        .map_err(StoreError::from_rusqlite)?;

    let mut included_objects = Vec::new();
    for item in rows {
        let (hash_s, gen_v, rel, blen) = item.map_err(StoreError::from_rusqlite)?;
        let digest: Sha256Digest = hash_s.parse()?;
        included_objects.push(BackupObjectEntry {
            object_hash: digest,
            object_generation: gen_v,
            relative_path: rel,
            byte_length: u64::try_from(blen).unwrap_or(0),
        });
    }

    Ok(SnapshotInspection {
        schema_version,
        authority_generation: auth_str.parse()?,
        stream_id: stream_str
            .parse()
            .map_err(|e| StoreError::InvariantViolation(format!("stream_id invalide : {e}")))?,
        snapshot_sequence: Sequence::new(u64::try_from(max_seq_i64).unwrap_or(0)),
        included_objects,
        budgets_included: budget_count >= 0,
        receipts_included: receipt_count >= 0,
    })
}

pub(crate) fn copy_verified_object(
    src: &Path,
    dst: &Path,
    entry: &BackupObjectEntry,
) -> Result<(), StoreError> {
    crate::fs_sync::write_atomic_with(dst, 0o600, |file| verify_object_stream(src, file, entry))
}

fn verify_object_stream(
    src: &Path,
    out: &mut impl Write,
    entry: &BackupObjectEntry,
) -> Result<(), StoreError> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut input = File::open(src)?;
    let mut buffer = [0; 8192];
    let mut hash = Sha256::new();
    let mut len = 0u64;
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        len += n as u64;
        if len > entry.byte_length {
            break;
        }
        let chunk = buffer.split_at(n).0;
        hash.update(chunk);
        out.write_all(chunk)?;
    }
    if len != entry.byte_length {
        return Err(StoreError::RestoreIncomplete(format!(
            "taille objet divergente pour {}",
            entry.relative_path
        )));
    }
    if Sha256Digest::from_raw_bytes(hash.finalize().into()) != entry.object_hash {
        return Err(StoreError::StorageCorrupt(format!(
            "empreinte SHA-256 corrompue pour {}",
            entry.relative_path
        )));
    }
    Ok(())
}

fn file_digest(path: &Path) -> Result<Sha256Digest, StoreError> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    std::io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(Sha256Digest::from_raw_bytes(hash.finalize().into()))
}

/// Lignée monotone d'un instantané autonome (`authority_generation`, `stream_id`, `daemon_epoch`, `last_event_sequence`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SnapshotLineage {
    /// Génération d'autorité de la base.
    pub(crate) authority_generation: String,
    /// Identifiant de flux du ledger.
    pub(crate) stream_id: String,
    /// Époque daemon monotone.
    pub(crate) daemon_epoch: i64,
    /// Dernière séquence d'événement engagée (`0` si aucun événement).
    pub(crate) last_event_sequence: i64,
    /// `event_id` engagé à `last_event_sequence` (`None` si aucun événement ou table minimale de test).
    pub(crate) head_event_id: Option<String>,
}

fn has_events_event_id_column(conn: &Connection) -> Result<bool, StoreError> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(events)")
        .map_err(StoreError::from_rusqlite)?;
    let mut rows = stmt.query([]).map_err(StoreError::from_rusqlite)?;
    while let Some(row) = rows.next().map_err(StoreError::from_rusqlite)? {
        let name: String = row.get(1).map_err(StoreError::from_rusqlite)?;
        if name == "event_id" {
            return Ok(true);
        }
    }
    Ok(false)
}

fn event_id_at_sequence(conn: &Connection, sequence: i64) -> Result<Option<String>, StoreError> {
    use rusqlite::OptionalExtension as _;

    if sequence <= 0 || !has_events_event_id_column(conn)? {
        return Ok(None);
    }
    conn.query_row(
        "SELECT event_id FROM events WHERE sequence = ?1",
        [sequence],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .map_err(StoreError::from_rusqlite)
}

pub(crate) fn read_snapshot_lineage(conn: &Connection) -> Result<SnapshotLineage, StoreError> {
    let (authority_generation, stream_id, daemon_epoch): (String, String, i64) = conn
        .query_row(
            "SELECT authority_generation, stream_id, daemon_epoch FROM daemon_state WHERE singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(StoreError::from_rusqlite)?;
    let last_event_sequence: i64 = conn
        .query_row("SELECT COALESCE(MAX(sequence), 0) FROM events", [], |r| {
            r.get(0)
        })
        .map_err(StoreError::from_rusqlite)?;
    let head_event_id = event_id_at_sequence(conn, last_event_sequence)?;
    Ok(SnapshotLineage {
        authority_generation,
        stream_id,
        daemon_epoch,
        last_event_sequence,
        head_event_id,
    })
}

pub(crate) fn ensure_monotonic_snapshot(
    existing: &SnapshotLineage,
    candidate: &SnapshotLineage,
    allow_equal: bool,
) -> Result<(), StoreError> {
    if candidate.authority_generation != existing.authority_generation
        || candidate.stream_id != existing.stream_id
    {
        return Err(StoreError::StaleFence {
            message: format!(
                "lignée d'instantané divergente : candidat ({}/{}) vs publié ({}/{})",
                candidate.authority_generation,
                candidate.stream_id,
                existing.authority_generation,
                existing.stream_id
            ),
        });
    }
    if candidate.daemon_epoch < existing.daemon_epoch
        || candidate.last_event_sequence < existing.last_event_sequence
        || (!allow_equal
            && candidate.daemon_epoch == existing.daemon_epoch
            && candidate.last_event_sequence == existing.last_event_sequence)
    {
        return Err(StoreError::StaleFence {
            message: format!(
                "instantané non monotone refusé : candidat (epoch={}, seq={}), publié (epoch={}, seq={})",
                candidate.daemon_epoch,
                candidate.last_event_sequence,
                existing.daemon_epoch,
                existing.last_event_sequence
            ),
        });
    }
    Ok(())
}

/// Vérifie la filiation anti-fork (`OPUS-104`) : le candidat doit contenir le même `event_id`
/// que la génération publiée à `existing.last_event_sequence`.
pub(crate) fn ensure_snapshot_filiation(
    existing: &SnapshotLineage,
    candidate_conn: &Connection,
) -> Result<(), StoreError> {
    let Some(ref expected_head_id) = existing.head_event_id else {
        return Ok(());
    };
    let actual_id = event_id_at_sequence(candidate_conn, existing.last_event_sequence)?;
    if actual_id.as_deref() != Some(expected_head_id.as_str()) {
        return Err(StoreError::StaleFence {
            message: format!(
                "fork de ledger détecté à la séquence {} : attendu event_id={expected_head_id}, candidat={actual_id:?}",
                existing.last_event_sequence
            ),
        });
    }
    Ok(())
}

fn copy_and_verify_backup_objects(
    artifacts_dir: &Path,
    backup_objects_dir: &Path,
    entries: &[BackupObjectEntry],
) -> Result<(), StoreError> {
    fs::create_dir_all(backup_objects_dir)?;
    set_dir_permissions_0700(backup_objects_dir)?;

    let mut parents = std::collections::BTreeSet::new();
    for entry in entries {
        let src = safe_artifact_path(artifacts_dir, &entry.relative_path)?;
        if !src.exists() {
            return Err(StoreError::EvidenceUnavailable(format!(
                "objet source absent pendant sauvegarde : {}",
                entry.relative_path
            )));
        }
        let dst = safe_artifact_path(backup_objects_dir, &entry.relative_path)?;
        if fs::symlink_metadata(&dst).is_ok_and(|meta| meta.is_file())
            && file_digest(&dst)? == entry.object_hash
        {
            verify_object_stream(&src, &mut std::io::sink(), entry)?;
        } else {
            copy_verified_object(&src, &dst, entry)?;
        }
        for parent in dst.ancestors().skip(1) {
            if !parent.starts_with(backup_objects_dir) {
                break;
            }
            parents.insert(parent.to_owned());
        }
    }
    for parent in parents.iter().rev() {
        sync_dir(parent)?;
    }
    Ok(())
}

/// Publie le ledger local autonome après ses objets immuables en flux et sous garde monotone.
///
/// # Errors
/// Refuse toute erreur de lecture, de vérification, de régression d'époque/séquence ou de publication durable.
/// Un candidat de lignée identique à l'instantané publié renvoie [`StoreError::SnapshotUnchanged`] sans écriture.
pub fn publish_snapshot(root: &Path, volume: &Path) -> Result<(), StoreError> {
    let local = StoreConfig::new(root);
    let stage = StagingFileGuard::snapshot(&local, root)?;
    let source = Connection::open_with_flags(&local.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    source.execute(
        "VACUUM INTO ?1",
        [stage
            .path
            .to_str()
            .ok_or_else(|| StoreError::RestoreIncomplete("chemin non UTF-8".into()))?],
    )?;
    drop(source);

    let candidate_conn =
        Connection::open_with_flags(&stage.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    schema::require_current(&candidate_conn)?;
    let _ = verify_sqlite_integrity_and_fks(&candidate_conn)?;
    let candidate_lineage = read_snapshot_lineage(&candidate_conn)?;
    drop(candidate_conn);

    let remote = volume.join("data");
    fs::create_dir_all(&remote)?;
    set_dir_permissions_0700(&remote)?;
    sync_dir(volume)?;

    let lock_path = remote.join(".publish.lock");
    let lock_file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)?;
    lock_file.lock()?;

    let published_db = remote.join("db.sqlite");
    if fs::symlink_metadata(&published_db).is_ok_and(|meta| meta.is_file()) {
        let existing_conn =
            Connection::open_with_flags(&published_db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let existing_lineage = read_snapshot_lineage(&existing_conn)?;
        drop(existing_conn);
        if existing_lineage == candidate_lineage {
            return Err(StoreError::SnapshotUnchanged);
        }
        ensure_monotonic_snapshot(&existing_lineage, &candidate_lineage, false)?;
        let candidate_filiation_conn =
            Connection::open_with_flags(&stage.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        ensure_snapshot_filiation(&existing_lineage, &candidate_filiation_conn)?;
        drop(candidate_filiation_conn);
    }

    let snapshot = inspect_backup_snapshot(&stage.path)?;
    copy_and_verify_backup_objects(
        &local.artifacts_dir,
        &remote.join("objects"),
        &snapshot.included_objects,
    )?;
    let mut pending = StagingFileGuard::snapshot(&local, &remote)?;
    pending.copy_from(&stage.path)?;
    fs::rename(&pending.path, &published_db)?;
    pending.active = false;
    sync_dir(&remote)
}

/// Restauration d'init uniquement, sur disque local vide ou après interruption de cet init.
/// Copie les objets en flux sous la limite mémoire d'init (`< 128 MiB`).
///
/// # Errors
/// Tout instantané absent, incomplet, corrompu ou divergent bloque le démarrage.
pub fn restore_snapshot(root: &Path, volume: &Path) -> Result<(), StoreError> {
    let local = StoreConfig::new(root);
    let exists = local.db_path.try_exists()?;
    if fs::read_dir(volume)?.next().transpose()?.is_none() && !exists {
        return Ok(());
    }
    let remote = volume.join("data");
    ensure_standalone_snapshot(&remote)?;
    let mut stage = StagingFileGuard::snapshot(&local, root)?;
    stage.copy_from(&remote.join("db.sqlite"))?;
    if exists {
        for suffix in ["db-wal", "db-shm", "db-journal"] {
            if local.db_path.with_extension(suffix).try_exists()? {
                return Err(StoreError::RestoreIncomplete("ledger local actif".into()));
            }
        }
        if !fs::symlink_metadata(&local.db_path)?.is_file()
            || file_digest(&local.db_path)? != file_digest(&stage.path)?
        {
            return Err(StoreError::RestoreIncomplete(
                "ledger local divergent".into(),
            ));
        }
    }
    verify_and_copy_snapshot(&stage.path, &remote.join("objects"), &local.artifacts_dir)?;
    if !exists {
        fs::rename(&stage.path, &local.db_path)?;
        stage.active = false;
    }
    sync_dir(root)
}

fn verify_and_copy_snapshot(db: &Path, src: &Path, dst: &Path) -> Result<(), StoreError> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    schema::require_current(&conn)?;
    let _ = verify_sqlite_integrity_and_fks(&conn)?;
    let snapshot = inspect_backup_snapshot(db)?;
    copy_and_verify_backup_objects(src, dst, &snapshot.included_objects)
}

fn remove_backup_dir_for_rotation(
    path: &Path,
    fault_injector: &dyn crate::config::StorageFaultInjector,
) -> Result<(), String> {
    if let Err(err) = crate::config::check_injected_fault(
        fault_injector,
        crate::config::FaultTarget::BackupRotationUnlink,
    ) {
        return Err(err.to_string());
    }
    fs::remove_dir_all(path).map_err(|err| err.to_string())
}

/// Calcule récursivement la taille en octets d'un répertoire de sauvegarde géré sans suivre les liens symboliques (`CLD-077`).
pub(crate) fn managed_backup_dir_bytes(path: &Path) -> Result<u64, StoreError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err.into()),
    };
    if meta.file_type().is_symlink() {
        return Ok(0);
    }
    if meta.is_file() {
        return Ok(meta.len());
    }
    if !meta.is_dir() {
        return Ok(0);
    }
    let mut total = 0_u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let entry_path = entry.path();
            let entry_meta = fs::symlink_metadata(&entry_path)?;
            if entry_meta.file_type().is_symlink() {
                continue;
            }
            if entry_meta.is_dir() {
                stack.push(entry_path);
            } else if entry_meta.is_file() {
                total = total.saturating_add(entry_meta.len());
            }
        }
    }
    Ok(total)
}

fn estimate_next_backup_bytes(conn: &Connection, config: &StoreConfig) -> Result<u64, StoreError> {
    const MANIFEST_OVERHEAD_BYTES: u64 = 4096;
    let db_bytes = fs::symlink_metadata(&config.db_path).map_or(0, |m| m.len());
    let mut wal_os = config.db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal_bytes = fs::symlink_metadata(PathBuf::from(wal_os)).map_or(0, |m| m.len());
    let objects_bytes_i64: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(byte_length), 0) FROM object_records WHERE state IN ('live', 'prepared')",
            [],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    let objects_bytes = u64::try_from(objects_bytes_i64.max(0)).unwrap_or(0);
    Ok(db_bytes
        .saturating_add(wal_bytes)
        .saturating_add(objects_bytes)
        .saturating_add(MANIFEST_OVERHEAD_BYTES))
}

fn check_backups_dir_free_space(config: &StoreConfig) -> Result<(), StoreError> {
    if config.backups_dir == config.data_root.join("backups") {
        return Ok(());
    }
    let probe_path = config
        .backups_dir
        .ancestors()
        .find(|p| p.exists())
        .unwrap_or(&config.data_root);
    if let Some(available_bytes) = config.disk_space_probe.available_bytes(probe_path)
        && available_bytes < config.min_free_space_bytes
    {
        return Err(StoreError::StorageLowSpace {
            available_bytes,
            required_bytes: config.min_free_space_bytes,
        });
    }
    Ok(())
}

fn is_manual_backup_locked(
    conn: &Connection,
    backup_id: &str,
    state: &str,
    dest_path: &Path,
    exclude_dest: Option<&Path>,
    auto_prune: bool,
) -> Result<bool, StoreError> {
    if exclude_dest.is_some_and(|cur| cur == dest_path) {
        return Ok(true);
    }
    if state != "complete" || !auto_prune {
        return Ok(true);
    }
    let in_flight_req: i64 = conn
        .query_row(
            "SELECT COUNT(*)
             FROM backup_requests r
             LEFT JOIN actions a ON a.action_id = r.action_id
             WHERE r.backup_id = ?1
               AND (r.state IN ('reserved', 'claimed', 'executing')
                    OR a.state IN ('dispatching', 'in_flight'))",
            [backup_id],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    if in_flight_req > 0 {
        return Ok(true);
    }
    let active_restore: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM restore_requests
             WHERE backup_id = ?1 AND state IN ('requested', 'neutralizing', 'capsule_ready')",
            [backup_id],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    if active_restore > 0 {
        return Ok(true);
    }
    let held_pins: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM object_pins
             WHERE owner_kind = 'backup_job' AND owner_id = ?1 AND state IN ('held', 'reconciling')",
            [backup_id],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    Ok(held_pins > 0)
}

/// Vérifie en prévol que la politique bornée des sauvegardes `Manual` autorise une nouvelle sauvegarde (`CLD-077`).
pub(crate) fn check_manual_backup_storage_budget(
    conn: &Connection,
    config: &StoreConfig,
    exclude_backup_id: Option<&str>,
) -> Result<(), StoreError> {
    if config.manual_backup_max_count == 0 || config.manual_backup_max_total_bytes == 0 {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "les plafonds de sauvegardes manuelles doivent être strictement positifs"
                .to_owned(),
        });
    }
    check_backups_dir_free_space(config)?;

    let estimated_bytes = estimate_next_backup_bytes(conn, config)?;
    if estimated_bytes > config.manual_backup_max_total_bytes {
        return Err(StoreError::BackupStorageBudgetExceeded {
            estimated_bytes,
            retained_bytes: 0,
            max_bytes: config.manual_backup_max_total_bytes,
            retained_count: 0,
            max_count: config.manual_backup_max_count,
            detail: "une sauvegarde manuelle unique dépasse le plafond cumulé configuré".to_owned(),
        });
    }

    let mut stmt = conn
        .prepare(
            "SELECT backup_id, state, destination_path
             FROM backup_jobs
             WHERE retention_tier = 'manual' AND state != 'aborted'
             ORDER BY created_at_ms ASC, rowid ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(StoreError::from_rusqlite)?;
    let mut entries = Vec::new();
    for item in rows {
        entries.push(item.map_err(StoreError::from_rusqlite)?);
    }
    drop(stmt);

    let mut locked_count = 0_usize;
    let mut locked_bytes = 0_u64;
    for (backup_id, state, dest_opt) in entries {
        if exclude_backup_id.is_some_and(|id| id == backup_id) {
            continue;
        }
        let Some(dest_str) = dest_opt else {
            continue;
        };
        let dest_path = PathBuf::from(dest_str);
        if !dest_path.starts_with(&config.backups_dir) {
            continue;
        }
        if is_manual_backup_locked(
            conn,
            &backup_id,
            &state,
            &dest_path,
            None,
            config.manual_backup_auto_prune,
        )? {
            locked_count = locked_count.saturating_add(1);
            let dir_bytes = managed_backup_dir_bytes(&dest_path)?;
            let accounted = if dir_bytes > 0 {
                dir_bytes
            } else if matches!(state.as_str(), "preparing" | "copying" | "verifying") {
                estimated_bytes
            } else {
                0
            };
            locked_bytes = locked_bytes.saturating_add(accounted);
        }
    }

    if locked_count.saturating_add(1) > config.manual_backup_max_count {
        return Err(StoreError::BackupStorageBudgetExceeded {
            estimated_bytes,
            retained_bytes: locked_bytes,
            max_bytes: config.manual_backup_max_total_bytes,
            retained_count: locked_count,
            max_count: config.manual_backup_max_count,
            detail: "nombre maximal de sauvegardes manuelles verrouillées atteint".to_owned(),
        });
    }
    if locked_bytes.saturating_add(estimated_bytes) > config.manual_backup_max_total_bytes {
        return Err(StoreError::BackupStorageBudgetExceeded {
            estimated_bytes,
            retained_bytes: locked_bytes,
            max_bytes: config.manual_backup_max_total_bytes,
            retained_count: locked_count,
            max_count: config.manual_backup_max_count,
            detail: "volume cumulé maximal des sauvegardes manuelles verrouillées dépassé"
                .to_owned(),
        });
    }
    Ok(())
}

fn collect_existing_manual_dir_sizes(
    backups_root: &Path,
    exclude_dest: &Path,
) -> Result<HashMap<PathBuf, u64>, StoreError> {
    let mut sizes = HashMap::new();
    let entries = match fs::read_dir(backups_root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(sizes),
        Err(err) => return Err(err.into()),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path == exclude_dest {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        sizes.insert(path.clone(), managed_backup_dir_bytes(&path)?);
    }
    Ok(sizes)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Planification pure SQL (0 I/O disque) des purges FIFO manuelles CLD-077"
)]
fn plan_manual_backup_cleanup_tx(
    tx: &rusqlite::Transaction<'_>,
    backups_root: &Path,
    current_backup_id: &str,
    current_dest: &Path,
    current_bytes: u64,
    existing_sizes: &HashMap<PathBuf, u64>,
    max_count: usize,
    max_total_bytes: u64,
    auto_prune: bool,
) -> Result<Vec<(String, PathBuf)>, StoreError> {
    let mut stmt = tx
        .prepare(
            "SELECT backup_id, state, destination_path
             FROM backup_jobs
             WHERE retention_tier = 'manual' AND state != 'aborted'
             ORDER BY created_at_ms ASC, rowid ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(StoreError::from_rusqlite)?;
    let mut managed = Vec::new();
    for item in rows {
        let (backup_id, state, dest_opt) = item.map_err(StoreError::from_rusqlite)?;
        let Some(dest_str) = dest_opt else {
            continue;
        };
        let dest_path = PathBuf::from(dest_str);
        if !dest_path.starts_with(backups_root) {
            continue;
        }
        let bytes = if backup_id == current_backup_id || dest_path == current_dest {
            current_bytes
        } else {
            existing_sizes.get(&dest_path).copied().unwrap_or(0)
        };
        let locked = is_manual_backup_locked(
            tx,
            &backup_id,
            &state,
            &dest_path,
            Some(current_dest),
            auto_prune,
        )?;
        managed.push((backup_id, dest_path, bytes, locked));
    }
    drop(stmt);

    let mut total_count = managed.len();
    let mut total_bytes: u64 = managed
        .iter()
        .fold(0_u64, |acc, (_, _, bytes, _)| acc.saturating_add(*bytes));
    let mut to_unlink = Vec::new();

    if !auto_prune {
        if total_count > max_count || total_bytes > max_total_bytes {
            return Err(StoreError::BackupStorageBudgetExceeded {
                estimated_bytes: current_bytes,
                retained_bytes: total_bytes.saturating_sub(current_bytes),
                max_bytes: max_total_bytes,
                retained_count: total_count.saturating_sub(1),
                max_count,
                detail: "plafond verrouillé des sauvegardes manuelles dépassé au commit".to_owned(),
            });
        }
        return Ok(to_unlink);
    }

    for (backup_id, dest_path, bytes, locked) in managed {
        if total_count <= max_count && total_bytes <= max_total_bytes {
            break;
        }
        if locked {
            continue;
        }
        tx.execute(
            "UPDATE backup_jobs SET state = 'cleanup_pending', revision = revision + 1
             WHERE backup_id = ?1 AND state = 'complete'",
            [&backup_id],
        )
        .map_err(StoreError::from_rusqlite)?;
        total_count = total_count.saturating_sub(1);
        total_bytes = total_bytes.saturating_sub(bytes);
        to_unlink.push((backup_id, dest_path));
    }

    Ok(to_unlink)
}

fn finalize_manual_backup_cleanups(
    writer: &StoreWriterHandle,
    backups_root: &Path,
    to_unlink: Vec<(String, PathBuf)>,
    fault_injector: &dyn crate::config::StorageFaultInjector,
) -> Result<(), StoreError> {
    if to_unlink.is_empty() {
        return Ok(());
    }
    let mut removed_ids = Vec::new();
    for (old_id, old_path) in to_unlink {
        let mut removed = true;
        if old_path.starts_with(backups_root)
            && old_path.exists()
            && let Err(err) = remove_backup_dir_for_rotation(&old_path, fault_injector)
        {
            tracing::warn!(
                error_code = "BACKUP_ROTATION_CLEANUP_FAILED",
                backup_id = %old_id,
                path = %old_path.display(),
                error = %err,
                "Échec suppression physique lors de la purge bornée manuelle CLD-077 : entrée conservée en cleanup_pending"
            );
            removed = false;
        }
        if removed {
            removed_ids.push(old_id);
        }
    }
    if !removed_ids.is_empty() {
        writer.submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _| {
            for old_id in removed_ids {
                tx.execute(
                    "DELETE FROM backup_jobs WHERE backup_id = ?1 AND state = 'cleanup_pending'",
                    [&old_id],
                )
                .map_err(StoreError::from_rusqlite)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

pub(crate) fn reconcile_pending_backup_cleanups_tx(
    tx: &rusqlite::Transaction<'_>,
    backups_dir: &Path,
    exclude_dest: Option<&Path>,
    fault_injector: &dyn crate::config::StorageFaultInjector,
) -> Result<usize, StoreError> {
    let mut stmt = tx
        .prepare(
            "SELECT backup_id, destination_path
             FROM backup_jobs
             WHERE state = 'cleanup_pending'
             ORDER BY created_at_ms ASC, rowid ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .map_err(StoreError::from_rusqlite)?;
    let mut pending = Vec::new();
    for item in rows {
        pending.push(item.map_err(StoreError::from_rusqlite)?);
    }
    drop(stmt);

    let mut cleaned = 0_usize;
    for (old_id, old_dest_opt) in pending {
        let mut removed = true;
        if let Some(old_dest) = old_dest_opt {
            let p = PathBuf::from(old_dest);
            if exclude_dest.is_some_and(|cur| cur == p.as_path()) {
                continue;
            }
            if p.starts_with(backups_dir)
                && p.exists()
                && let Err(err) = remove_backup_dir_for_rotation(&p, fault_injector)
            {
                tracing::warn!(
                    backup_id = %old_id,
                    path = %p.display(),
                    error = %err,
                    "Reprise nettoyage sauvegarde en échec : entrée conservée en cleanup_pending"
                );
                removed = false;
            }
        }
        if removed {
            tx.execute("DELETE FROM backup_jobs WHERE backup_id = ?1", [&old_id])
                .map_err(StoreError::from_rusqlite)?;
            cleaned += 1;
        }
    }
    Ok(cleaned)
}

fn apply_q12_rotation(
    tx: &rusqlite::Transaction<'_>,
    backups_dir: &Path,
    current_dest: &Path,
    tier: BackupRetentionTier,
    fault_injector: &dyn crate::config::StorageFaultInjector,
) -> Result<(), StoreError> {
    let _ =
        reconcile_pending_backup_cleanups_tx(tx, backups_dir, Some(current_dest), fault_injector)?;

    let keep = match tier {
        BackupRetentionTier::Daily => 7_usize,
        BackupRetentionTier::Weekly => 4_usize,
        BackupRetentionTier::Manual => return Ok(()),
    };

    let mut stmt = tx
        .prepare(
            "SELECT backup_id, destination_path
             FROM backup_jobs
             WHERE retention_tier = ?1 AND state = 'complete'
             ORDER BY created_at_ms DESC, rowid DESC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([tier.as_str()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .map_err(StoreError::from_rusqlite)?;

    let mut all = Vec::new();
    for item in rows {
        all.push(item.map_err(StoreError::from_rusqlite)?);
    }
    drop(stmt);

    for (old_id, old_dest_opt) in all.into_iter().skip(keep) {
        let mut removed = true;
        if let Some(old_dest) = old_dest_opt {
            let p = PathBuf::from(old_dest);
            if p != current_dest
                && p.starts_with(backups_dir)
                && p.exists()
                && let Err(err) = remove_backup_dir_for_rotation(&p, fault_injector)
            {
                tracing::warn!(
                    backup_id = %old_id,
                    path = %p.display(),
                    error = %err,
                    "Échec suppression physique lors de la rotation Q-12 : passage en cleanup_pending"
                );
                removed = false;
            }
        }
        if removed {
            tx.execute("DELETE FROM backup_jobs WHERE backup_id = ?1", [&old_id])
                .map_err(StoreError::from_rusqlite)?;
        } else {
            tx.execute(
                "UPDATE backup_jobs SET state = 'cleanup_pending', revision = revision + 1 WHERE backup_id = ?1",
                [&old_id],
            )
            .map_err(StoreError::from_rusqlite)?;
        }
    }
    Ok(())
}

/// Abandonne explicitement une sauvegarde interrompue et relâche sa barrière et ses pins associés (`storage-model.md`).
pub(crate) fn tx_abandon_backup_job(
    tx: &rusqlite::Transaction<'_>,
    now_ms: TimestampMs,
    backup_id: BackupId,
) -> Result<(), StoreError> {
    let bkp_id = backup_id.to_string();
    let state_opt: Option<String> = tx
        .query_row(
            "SELECT state FROM backup_jobs WHERE backup_id = ?1",
            [bkp_id.as_str()],
            |r| r.get(0),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(StoreError::from_rusqlite(other)),
        })?;
    let Some(state) = state_opt else {
        return Err(StoreError::NotFound(format!("backup_job {bkp_id}")));
    };
    if state == "complete" {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: format!("sauvegarde {bkp_id} déjà terminée"),
        });
    }
    let executing: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM backup_requests WHERE backup_id=?1 AND state='executing'",
            [bkp_id.as_str()],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    if executing != 0 {
        return Err(StoreError::RecoveryInProgress(
            "exécuteur réservé non neutralisé : pins conservés".to_owned(),
        ));
    }
    tx.execute(
        "UPDATE backup_jobs SET state = 'aborted', revision = revision + 1 WHERE backup_id = ?1",
        [bkp_id.as_str()],
    )
    .map_err(StoreError::from_rusqlite)?;
    let released = tx
        .execute(
            "UPDATE object_pins SET state = 'released', released_at_ms = ?1
             WHERE owner_kind = 'backup_job' AND owner_id = ?2 AND state IN ('held', 'reconciling')",
            rusqlite::params![now_ms.as_i64(), bkp_id],
        )
        .map_err(StoreError::from_rusqlite)?;
    tracing::info!(
        backup_id = %backup_id,
        released_pins = released,
        "sauvegarde interrompue abandonnée et pins relâchés"
    );
    Ok(())
}

fn prevalidate_backup_destination(destination: &Path) -> Result<(), StoreError> {
    if destination.file_name().is_none() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "la destination de sauvegarde doit désigner une nouvelle feuille".into(),
        });
    }
    match fs::symlink_metadata(destination) {
        Ok(_) => Err(StoreError::InvalidArgument {
            reason: None,
            message: "la destination de sauvegarde existe déjà".into(),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn reserve_backup_destination(destination: &Path) -> Result<(), StoreError> {
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    // Prevalidation is only an early refusal. This non-recursive mkdir reserves the leaf
    // exclusively and refuses a directory, file or symlink that appeared after C11a.
    builder.create(destination)?;
    set_dir_permissions_0700(destination)?;
    sync_dir(parent)?;
    Ok(())
}

/// Exécute le protocole complet `PrepareBackup` (barrière durable, `sqlite3_backup_step(-1)`, pins, copies, vérifications, Q-12).
pub(crate) fn prepare_backup_workflow(
    config: &StoreConfig,
    writer: &StoreWriterHandle,
    cutpoints: &dyn CutpointObserver,
    req: &PrepareBackupRequest,
) -> Result<BackupManifest, StoreError> {
    check_injected_fault(config.fault_injector.as_ref(), FaultTarget::Maintenance)?;
    if let Some(db_parent) = config.db_path.parent()
        && req.destination_dir == db_parent
    {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "destination de sauvegarde identique à la racine live interdite".to_owned(),
        });
    }
    prevalidate_backup_destination(&req.destination_dir)?;
    if req.retention_tier == BackupRetentionTier::Manual
        && req.destination_dir.starts_with(&config.backups_dir)
    {
        let backups_root = config.backups_dir.clone();
        let fault_injector = Arc::clone(&config.fault_injector);
        let _ =
            writer.submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _| {
                reconcile_pending_backup_cleanups_tx(
                    tx,
                    &backups_root,
                    None,
                    fault_injector.as_ref(),
                )
            });
        let reader_conn = open_reader_connection(config)?;
        check_manual_backup_storage_budget(&reader_conn, config, None)?;
    }

    let backup_id = BackupId::from_uuid(config.id_generator.new_uuid());
    let _span = tracing::info_span!(
        "prepare_backup",
        backup_id = %backup_id,
        tier = req.retention_tier.as_str()
    )
    .entered();
    let backup_id_str = backup_id.to_string();
    let barrier_pin_id = config.id_generator.new_uuid().to_string();
    let dest_str = req.destination_dir.to_string_lossy().into_owned();
    let tier_str = req.retention_tier.as_str().to_owned();
    let coverage_str = req.coverage.clone();

    let (source_auth, created_at_ms) = {
        let bkp_id_c = backup_id_str.clone();
        let pin_id_c = barrier_pin_id.clone();
        let dest_c = dest_str.clone();
        let tier_c = tier_str.clone();
        let cov_c = coverage_str.clone();
        writer.submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, now_ms| {
            let deleting_cnt: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM object_records WHERE state = 'deleting'",
                    [],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)?;
            if deleting_cnt > 0 {
                return Err(StoreError::RestoreIncomplete(format!(
                    "{deleting_cnt} suppression(s) d'objet encore en cours avant sauvegarde"
                )));
            }

            let auth_str: String = tx
                .query_row(
                    "SELECT authority_generation FROM daemon_state WHERE singleton = 1",
                    [],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)?;
            let source_auth: AuthorityGeneration = auth_str.parse()?;

            tx.execute(
                "INSERT INTO object_pins
                 (pin_id, pin_kind, object_hash, object_generation, owner_kind, owner_id, authority_generation, state, created_at_ms, released_at_ms)
                 VALUES (?1, 'backup_barrier', NULL, NULL, 'backup_job', ?2, ?3, 'held', ?4, NULL)",
                rusqlite::params![pin_id_c, bkp_id_c, auth_str, now_ms.as_i64()],
            )
            .map_err(StoreError::from_rusqlite)?;

            tx.execute(
                "INSERT INTO backup_jobs
                 (backup_id, state, source_authority_generation, snapshot_stream_id, snapshot_sequence, manifest_object_hash, coverage, destination_path, retention_tier, created_at_ms, revision)
                 VALUES (?1, 'preparing', ?2, NULL, NULL, NULL, ?3, ?4, ?5, ?6, 0)",
                rusqlite::params![bkp_id_c, auth_str, cov_c, dest_c, tier_c, now_ms.as_i64()],
            )
            .map_err(StoreError::from_rusqlite)?;

            Ok((source_auth, now_ms))
        })?
    };

    continue_backup_from_barrier(
        config,
        writer,
        cutpoints,
        req,
        BackupBarrierContext {
            backup_id,
            source_auth,
            created_at_ms,
            barrier_pin_id,
            reserved: None,
        },
    )
}

pub(crate) struct BackupBarrierContext {
    backup_id: BackupId,
    source_auth: AuthorityGeneration,
    created_at_ms: TimestampMs,
    barrier_pin_id: String,
    reserved: Option<crate::ExecuteReservedBackupRequest>,
}

pub(crate) fn execute_reserved_backup_workflow(
    config: &StoreConfig,
    writer: &StoreWriterHandle,
    cutpoints: &dyn CutpointObserver,
    request: crate::ExecuteReservedBackupRequest,
    consumed: crate::backup_requests::ConsumedBackupRequest,
) -> Result<crate::ExecutedBackup, StoreError> {
    ensure_managed_backup_root(config)?;
    let record = consumed.record;
    if record.destination_dir != config.backups_dir.join(record.backup_id.to_string()) {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "destination gérée divergente".to_owned(),
        });
    }
    let req = PrepareBackupRequest {
        destination_dir: record.destination_dir,
        retention_tier: BackupRetentionTier::Manual,
        coverage: "db_and_objects".to_owned(),
    };
    {
        let backups_root = config.backups_dir.clone();
        let fault_injector = Arc::clone(&config.fault_injector);
        let _ =
            writer.submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _| {
                reconcile_pending_backup_cleanups_tx(
                    tx,
                    &backups_root,
                    None,
                    fault_injector.as_ref(),
                )
            });
        let reader_conn = open_reader_connection(config)?;
        let exclude_id = record.backup_id.to_string();
        if let Err(err) =
            check_manual_backup_storage_budget(&reader_conn, config, Some(&exclude_id))
        {
            let bkp_id = exclude_id;
            let pin_id = consumed.barrier_pin_id;
            let auth_s = record.authority_generation.to_string();
            let _ = writer.submit_immediate_blocking(
                WriteCriticality::Critical,
                false,
                move |tx, now_ms| {
                    tx.execute(
                        "UPDATE backup_jobs SET state = 'aborted', revision = revision + 1
                         WHERE backup_id = ?1 AND state != 'complete'",
                        [bkp_id.as_str()],
                    )
                    .map_err(StoreError::from_rusqlite)?;
                    tx.execute(
                        "UPDATE backup_requests SET state = 'blocked', block_reason = 'preflight_failed', revision = revision + 1
                         WHERE backup_id = ?1 AND authority_generation = ?2 AND state = 'executing'",
                        rusqlite::params![bkp_id, auth_s],
                    )
                    .map_err(StoreError::from_rusqlite)?;
                    tx.execute(
                        "UPDATE object_pins SET state = 'released', released_at_ms = ?1
                         WHERE pin_id = ?2 AND state IN ('held', 'reconciling')",
                        rusqlite::params![now_ms.as_i64(), pin_id],
                    )
                    .map_err(StoreError::from_rusqlite)?;
                    Ok(())
                },
            );
            return Err(err);
        }
    }
    let manifest = continue_backup_from_barrier(
        config,
        writer,
        cutpoints,
        &req,
        BackupBarrierContext {
            backup_id: record.backup_id,
            source_auth: record.authority_generation,
            created_at_ms: record.created_at_ms,
            barrier_pin_id: consumed.barrier_pin_id,
            reserved: Some(request),
        },
    )?;
    let output_digest = unleash_protocol::canonical_sha256(&serde_json::to_value(&manifest)?)?;
    Ok(crate::ExecutedBackup {
        manifest,
        output_digest,
    })
}

fn ensure_managed_backup_root(config: &StoreConfig) -> Result<(), StoreError> {
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let parent = config
        .backups_dir
        .parent()
        .ok_or_else(|| StoreError::InvalidArgument {
            reason: None,
            message: "racine sauvegarde sans parent".to_owned(),
        })?;
    let metadata = fs::symlink_metadata(parent)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "parent de sauvegarde gérée non privé ou non réel".to_owned(),
        });
    }
    #[cfg(unix)]
    if Some(parent) == config.db_path.parent() && metadata.permissions().mode() & 0o077 != 0 {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "parent de sauvegarde gérée non privé".to_owned(),
        });
    }
    match fs::symlink_metadata(&config.backups_dir) {
        Ok(metadata) => validate_managed_root_metadata(&metadata)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            config
                .cutpoints
                .hit(StoreCutpoint::C11gBeforeManagedBackupRootCreate)?;
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            builder.mode(0o700);
            match builder.create(&config.backups_dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    validate_managed_root_metadata(&fs::symlink_metadata(&config.backups_dir)?)?;
                }
                Err(error) => return Err(error.into()),
            }
            sync_dir(parent)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn validate_managed_root_metadata(metadata: &fs::Metadata) -> Result<(), StoreError> {
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "racine sauvegarde gérée non réelle".to_owned(),
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "racine sauvegarde gérée non privée".to_owned(),
            });
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "Suite du protocole C11 depuis une barrière déjà durable, commune aux chemins historique et réservé"
)]
fn continue_backup_from_barrier(
    config: &StoreConfig,
    writer: &StoreWriterHandle,
    cutpoints: &dyn CutpointObserver,
    req: &PrepareBackupRequest,
    context: BackupBarrierContext,
) -> Result<BackupManifest, StoreError> {
    let BackupBarrierContext {
        backup_id,
        source_auth,
        created_at_ms,
        barrier_pin_id,
        reserved,
    } = context;
    let backup_id_str = backup_id.to_string();
    cutpoints.hit(StoreCutpoint::C11aAfterBackupBarrier)?;

    reserve_backup_destination(&req.destination_dir)?;
    let snapshot_db_path = req.destination_dir.join("db.sqlite");

    {
        let src_conn = open_reader_connection(config)?;
        let mut dst_conn = Connection::open_with_flags(
            &snapshot_db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(StoreError::from_rusqlite)?;
        {
            let bkp = Backup::new(&src_conn, &mut dst_conn)?;
            bkp.step(-1)?;
        }
        let journal_mode: String =
            dst_conn.pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get(0))?;
        if !journal_mode.eq_ignore_ascii_case("delete") {
            return Err(StoreError::RestoreIncomplete(
                "impossible de produire un snapshot SQLite autonome".to_owned(),
            ));
        }
    }
    ensure_standalone_snapshot(&req.destination_dir)?;
    set_path_permissions(&snapshot_db_path, 0o600)?;
    File::open(&snapshot_db_path)?.sync_all()?;
    sync_dir(&req.destination_dir)?;

    cutpoints.hit(StoreCutpoint::C11bAfterDbSnapshotBeforePins)?;

    let snapshot = inspect_backup_snapshot(&snapshot_db_path)?;

    let backup_pin_ids: Vec<String> = {
        let entries = snapshot.included_objects.clone();
        let bkp_id_c = backup_id_str.clone();
        let barrier_c = barrier_pin_id.clone();
        let stream_c = snapshot.stream_id.to_string();
        let seq_i64 = i64::try_from(snapshot.snapshot_sequence.as_u64()).unwrap_or(0);
        let auth_s = source_auth.to_string();
        let mut generated_pin_ids = Vec::with_capacity(entries.len());
        for _ in &entries {
            generated_pin_ids.push(config.id_generator.new_uuid().to_string());
        }
        let pin_ids_c = generated_pin_ids.clone();
        let preparing_revision = i64::from(reserved.is_some());

        writer.submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, now_ms| {
            if let Some(request)=reserved {crate::backup_requests::ensure_consumed_backup_tx(tx,request)?;}
            for (entry, pin_id) in entries.iter().zip(pin_ids_c.iter()) {
                tx.execute(
                    "INSERT INTO object_pins
                     (pin_id, pin_kind, object_hash, object_generation, owner_kind, owner_id, authority_generation, state, created_at_ms, released_at_ms)
                     VALUES (?1, 'backup', ?2, ?3, 'backup_job', ?4, ?5, 'held', ?6, NULL)",
                    rusqlite::params![
                        pin_id,
                        entry.object_hash.as_prefixed_str(),
                        entry.object_generation,
                        bkp_id_c,
                        auth_s,
                        now_ms.as_i64()
                    ],
                )
                .map_err(StoreError::from_rusqlite)?;
            }

            let released=tx.execute(
                "UPDATE object_pins SET state = 'released', released_at_ms = ?1 WHERE pin_id = ?2 AND state='held' AND owner_kind='backup_job' AND owner_id=?3 AND authority_generation=?4",
                rusqlite::params![now_ms.as_i64(), barrier_c,bkp_id_c,auth_s],
            )
            .map_err(StoreError::from_rusqlite)?;
            if released!=1 {return Err(StoreError::RecoveryInProgress("barrière sauvegarde absente ou libérée".to_owned()));}

            let changed=tx.execute(
                "UPDATE backup_jobs
                 SET state = 'copying', snapshot_stream_id = ?1, snapshot_sequence = ?2, revision = revision + 1
                 WHERE backup_id = ?3 AND state='preparing' AND revision=?4 AND source_authority_generation=?5",
                rusqlite::params![stream_c, seq_i64, bkp_id_c,preparing_revision,auth_s],
            )
            .map_err(StoreError::from_rusqlite)?;
            if changed!=1 {return Err(StoreError::RecoveryInProgress("job sauvegarde modifié avant pins/copie".to_owned()));}

            Ok(())
        })?;
        generated_pin_ids
    };

    cutpoints.hit(StoreCutpoint::C11cAfterPinsDuringCopy)?;

    let objects_dir = req.destination_dir.join("objects");
    copy_and_verify_backup_objects(
        &config.artifacts_dir,
        &objects_dir,
        &snapshot.included_objects,
    )?;

    {
        let verify_conn = Connection::open_with_flags(
            &snapshot_db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(StoreError::from_rusqlite)?;
        inspect_and_verify_build(&verify_conn, &config.build_policy)?;
        let _ = verify_sqlite_integrity_and_fks(&verify_conn)?;
    }

    let manifest_path = req.destination_dir.join("manifest.json");
    let mut manifest = BackupManifest {
        backup_id,
        state: BackupJobState::Verifying,
        sqlite_version: compiled_sqlite_version().to_owned(),
        sqlite_source_id: compiled_sqlite_source_id().to_owned(),
        schema_version: snapshot.schema_version,
        source_authority_generation: snapshot.authority_generation,
        snapshot_stream_id: snapshot.stream_id,
        snapshot_sequence: snapshot.snapshot_sequence,
        included_objects: snapshot.included_objects,
        budgets_included: snapshot.budgets_included,
        receipts_included: snapshot.receipts_included,
        coverage: req.coverage.clone(),
        retention_tier: req.retention_tier,
        created_at_ms,
    };

    let verifying_json = serde_json::to_vec_pretty(&manifest)?;
    write_atomic_durable(&manifest_path, &verifying_json, 0o600)?;

    cutpoints.hit(StoreCutpoint::C11dAfterManifestBeforeComplete)?;

    manifest.state = BackupJobState::Complete;
    let complete_json = serde_json::to_vec_pretty(&manifest)?;
    write_atomic_durable(&manifest_path, &complete_json, 0o600)?;
    cutpoints.hit(StoreCutpoint::C11eAfterCompleteManifestBeforeJobCommit)?;
    let manifest_value = serde_json::to_value(&manifest)?;
    let manifest_digest = unleash_protocol::canonical_sha256(&manifest_value)?;
    let manifest_json = serde_json::to_string(&manifest)?;

    let is_managed_manual = req.retention_tier == BackupRetentionTier::Manual
        && req.destination_dir.starts_with(&config.backups_dir);
    let actual_backup_bytes = if is_managed_manual {
        let actual = managed_backup_dir_bytes(&req.destination_dir)?;
        if actual > config.manual_backup_max_total_bytes {
            let _ = fs::remove_dir_all(&req.destination_dir);
            let bkp_abort = backup_id_str.clone();
            let auth_abort = source_auth.to_string();
            let pins_abort = backup_pin_ids.clone();
            let _ = writer.submit_immediate_blocking(
                WriteCriticality::Critical,
                false,
                move |tx, now_ms| {
                    tx.execute(
                        "UPDATE backup_jobs SET state = 'aborted', revision = revision + 1
                         WHERE backup_id = ?1 AND state != 'complete'",
                        [bkp_abort.as_str()],
                    )
                    .map_err(StoreError::from_rusqlite)?;
                    if let Some(request) = reserved {
                        tx.execute(
                            "UPDATE backup_requests SET state = 'blocked', block_reason = 'preflight_failed', revision = revision + 1
                             WHERE backup_id = ?1 AND authority_generation = ?2 AND state = 'executing'",
                            rusqlite::params![request.backup_id.to_string(), auth_abort],
                        )
                        .map_err(StoreError::from_rusqlite)?;
                    }
                    for pin_id in pins_abort {
                        tx.execute(
                            "UPDATE object_pins SET state = 'released', released_at_ms = ?1 WHERE pin_id = ?2",
                            rusqlite::params![now_ms.as_i64(), pin_id],
                        )
                        .map_err(StoreError::from_rusqlite)?;
                    }
                    Ok(())
                },
            );
            return Err(StoreError::BackupStorageBudgetExceeded {
                estimated_bytes: actual,
                retained_bytes: 0,
                max_bytes: config.manual_backup_max_total_bytes,
                retained_count: 0,
                max_count: config.manual_backup_max_count,
                detail: "taille réelle de la sauvegarde manuelle supérieure au plafond cumulé"
                    .to_owned(),
            });
        }
        actual
    } else {
        0
    };
    let existing_manual_sizes = if is_managed_manual {
        collect_existing_manual_dir_sizes(&config.backups_dir, &req.destination_dir)?
    } else {
        HashMap::new()
    };

    let backups_root = config.backups_dir.clone();
    let backups_root_post = config.backups_dir.clone();
    let fault_injector = Arc::clone(&config.fault_injector);
    let fault_injector_post = Arc::clone(&config.fault_injector);
    let dest_owned = req.destination_dir.clone();
    let tier = req.retention_tier;
    let bkp_id_f = backup_id_str;
    let source_f = source_auth.to_string();
    let copying_revision = if reserved.is_some() { 2_i64 } else { 1_i64 };
    let manual_max_count = config.manual_backup_max_count;
    let manual_max_total_bytes = config.manual_backup_max_total_bytes;
    let manual_auto_prune = config.manual_backup_auto_prune;
    let manual_to_unlink = writer.submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, now_ms| {
        if let Some(request)=reserved {crate::backup_requests::ensure_consumed_backup_tx(tx,request)?;}
        let changed=tx.execute(
            "UPDATE backup_jobs SET state = 'complete', revision = revision + 1 WHERE backup_id = ?1 AND state='copying' AND revision=?2 AND source_authority_generation=?3",
            rusqlite::params![bkp_id_f,copying_revision,source_f],
        )
        .map_err(StoreError::from_rusqlite)?;
        if changed!=1 {return Err(StoreError::RecoveryInProgress("job sauvegarde modifié avant complétion".to_owned()));}
        if let Some(request)=reserved {
            let changed=tx.execute("UPDATE backup_requests SET state='completed',revision=revision+1,manifest_digest=?4,manifest_json=?5 WHERE backup_id=?1 AND action_id=?2 AND dispatch_id=?3 AND state='executing' AND authority_generation=?6",rusqlite::params![request.backup_id.to_string(),request.action_id.to_string(),request.dispatch_id.to_string(),manifest_digest.as_prefixed_str(),manifest_json,source_f]).map_err(StoreError::from_rusqlite)?;
            if changed!=1 {return Err(StoreError::RecoveryInProgress("demande sauvegarde modifiée avant complétion".to_owned()));}
        }

        for pin_id in backup_pin_ids {
            tx.execute(
                "UPDATE object_pins SET state = 'released', released_at_ms = ?1 WHERE pin_id = ?2",
                rusqlite::params![now_ms.as_i64(), pin_id],
            )
            .map_err(StoreError::from_rusqlite)?;
        }

        // CLD-077 : planification purement SQL (0 I/O disque dans la transaction) de la purge
        // FIFO bornée des sauvegardes manuelles ; suppression physique exécutée après commit.
        let to_unlink = if is_managed_manual {
            plan_manual_backup_cleanup_tx(
                tx,
                &backups_root,
                &bkp_id_f,
                &dest_owned,
                actual_backup_bytes,
                &existing_manual_sizes,
                manual_max_count,
                manual_max_total_bytes,
                manual_auto_prune,
            )?
        } else {
            if reserved.is_none() {
                apply_q12_rotation(tx, &backups_root, &dest_owned, tier, fault_injector.as_ref())?;
            }
            Vec::new()
        };
        Ok(to_unlink)
    })?;
    cutpoints.hit(StoreCutpoint::C11fAfterBackupJobCommit)?;
    finalize_manual_backup_cleanups(
        writer,
        &backups_root_post,
        manual_to_unlink,
        fault_injector_post.as_ref(),
    )?;

    Ok(manifest)
}

/// Valide hors ligne le manifeste, le schéma `SQLite` courant, l'intégrité et les objets d'une sauvegarde.
pub(crate) fn validate_backup_dir(
    backup_dir: &Path,
    config: &StoreConfig,
) -> Result<ValidateBackupReport, StoreError> {
    let manifest_path = backup_dir.join("manifest.json");
    if !manifest_path.exists() {
        return Err(StoreError::RestoreIncomplete(format!(
            "manifest.json manquant dans '{}'",
            backup_dir.display()
        )));
    }
    let manifest_bytes = fs::read(&manifest_path)?;
    let manifest: BackupManifest = serde_json::from_slice(&manifest_bytes).map_err(|e| {
        StoreError::RestoreIncomplete(format!("manifeste sauvegarde invalide : {e}"))
    })?;

    if manifest.state != BackupJobState::Complete {
        return Err(StoreError::RestoreIncomplete(format!(
            "sauvegarde incomplète (état {:?})",
            manifest.state
        )));
    }

    let db_path = backup_dir.join("db.sqlite");
    if !db_path.exists() {
        return Err(StoreError::RestoreIncomplete(format!(
            "db.sqlite manquant dans '{}'",
            backup_dir.display()
        )));
    }

    ensure_standalone_snapshot(backup_dir)?;
    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(StoreError::from_rusqlite)?;
    inspect_and_verify_build(&conn, &config.build_policy)?;
    let (integrity_check_ok, foreign_key_violations) = verify_sqlite_integrity_and_fks(&conn)?;
    if manifest.schema_version != schema::require_current(&conn)? {
        return Err(StoreError::SqliteSchemaMismatch(
            "version de schéma du manifeste différente du snapshot",
        ));
    }

    let objects_dir = backup_dir.join("objects");
    let mut verified_count = 0_usize;
    for entry in &manifest.included_objects {
        let obj_path = safe_artifact_path(&objects_dir, &entry.relative_path)?;
        if !obj_path.exists() {
            return Err(StoreError::EvidenceUnavailable(format!(
                "objet manquant dans la sauvegarde : {}",
                entry.relative_path
            )));
        }
        verify_object_stream(&obj_path, &mut std::io::sink(), entry)?;
        verified_count += 1;
    }

    Ok(ValidateBackupReport {
        backup_id: manifest.backup_id,
        manifest,
        verified_object_count: verified_count,
        integrity_check_ok,
        foreign_key_violations,
    })
}

pub(crate) fn hydrate_snapshot_file(
    local: &StoreConfig,
    src: &Path,
    dst: &Path,
) -> Result<(), StoreError> {
    if dst.try_exists()? {
        if !fs::symlink_metadata(dst)?.is_file() || file_digest(dst)? != file_digest(src)? {
            return Err(StoreError::RestoreIncomplete(
                "fichier local divergent".into(),
            ));
        }
        return Ok(());
    }
    let dir = dst
        .parent()
        .ok_or_else(|| StoreError::RestoreIncomplete("destination invalide".into()))?;
    let stage = StagingFileGuard::snapshot(local, dir)?;
    stage.copy_from(src)?;
    // Publier sans écraser un fichier apparu pendant la copie.
    fs::hard_link(&stage.path, dst)?;
    Ok(())
}

struct StagingFileGuard {
    path: PathBuf,
    active: bool,
}

impl StagingFileGuard {
    fn snapshot(local: &StoreConfig, dir: &Path) -> Result<Self, StoreError> {
        let path = dir.join(format!(".snapshot-{}", local.id_generator.new_uuid()));
        let file = File::create_new(&path)?;
        let stage = Self { path, active: true };
        crate::fs_sync::set_file_permissions(&file, 0o600)?;
        Ok(stage)
    }

    fn copy_from(&self, source: &Path) -> Result<(), StoreError> {
        if !fs::symlink_metadata(source)?.is_file() {
            return Err(StoreError::RestoreIncomplete(
                "instantané non régulier".into(),
            ));
        }
        let mut dest = File::options().write(true).open(&self.path)?;
        std::io::copy(&mut File::open(source)?, &mut dest)?;
        dest.sync_all()?;
        Ok(())
    }
}

impl Drop for StagingFileGuard {
    fn drop(&mut self) {
        if self.active && self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct ExportReaderGuard<'a> {
    conn: Option<Connection>,
    readers: &'a ReaderRegistry,
    reader_id: u64,
}

impl Drop for ExportReaderGuard<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.conn.take() {
            let _ = c.execute_batch("ROLLBACK;");
            drop(c);
        }
        self.readers.unregister(self.reader_id);
    }
}

struct ChunkedExportSink<'a> {
    writer: BufWriter<File>,
    chunk_bytes: usize,
    max_bytes: u64,
    bytes_written: u64,
    chunks_written: usize,
    buf: Vec<u8>,
    cancellation: &'a ExportCancellation,
    control: &'a crate::writer::ReaderControl,
    started_at: std::time::Duration,
    read_timeout: std::time::Duration,
    clock: &'a dyn crate::config::MonotonicClockPort,
}

impl ChunkedExportSink<'_> {
    fn check_limits_before_write(&self) -> Result<(), StoreError> {
        self.cancellation.check()?;
        let elapsed = self.clock.monotonic_now().saturating_sub(self.started_at);
        if self.control.is_aborted() || elapsed > self.read_timeout {
            return Err(StoreError::ReadTimeout {
                elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                max_ms: u64::try_from(self.read_timeout.as_millis()).unwrap_or(5_000),
            });
        }
        Ok(())
    }

    fn flush_slice(&mut self, slice: &[u8]) -> Result<(), StoreError> {
        self.check_limits_before_write()?;
        if slice.is_empty() {
            return Ok(());
        }
        self.writer.write_all(slice)?;
        self.bytes_written = self
            .bytes_written
            .saturating_add(u64::try_from(slice.len()).unwrap_or(u64::MAX));
        self.chunks_written += 1;
        if self.bytes_written > self.max_bytes {
            return Err(StoreError::ExportQuotaExceeded {
                bytes_written: self.bytes_written,
                max_bytes: self.max_bytes,
            });
        }
        Ok(())
    }

    fn push_line(&mut self, line: &str) -> Result<(), StoreError> {
        self.check_limits_before_write()?;
        let raw = line.as_bytes();
        if !self.buf.is_empty() && self.buf.len().saturating_add(raw.len() + 1) > self.chunk_bytes {
            let chunk = core::mem::take(&mut self.buf);
            self.flush_slice(&chunk)?;
        }
        if raw.len() + 1 > self.chunk_bytes {
            for part in raw.chunks(self.chunk_bytes) {
                self.flush_slice(part)?;
            }
            self.buf.push(b'\n');
            if self.buf.len() >= self.chunk_bytes {
                let chunk = core::mem::take(&mut self.buf);
                self.flush_slice(&chunk)?;
            }
        } else {
            self.buf.extend_from_slice(raw);
            self.buf.push(b'\n');
            if self.buf.len() >= self.chunk_bytes {
                let chunk = core::mem::take(&mut self.buf);
                self.flush_slice(&chunk)?;
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(u64, usize, File), StoreError> {
        if !self.buf.is_empty() {
            let tail = core::mem::take(&mut self.buf);
            self.flush_slice(&tail)?;
        }
        self.writer.flush()?;
        let file = self
            .writer
            .into_inner()
            .map_err(|e| StoreError::Io(e.into_error()))?;
        Ok((self.bytes_written, self.chunks_written, file))
    }
}

/// Exécute un export NDJSON en continu strictement borné par quota et délai lecteur (`8 MiB / 256 KiB / 5 s`).
#[expect(
    clippy::too_many_lines,
    reason = "Streaming contrôlé en lecteur dédié avec garde de quota 8 MiB, délai 5 s et publication atomique"
)]
pub(crate) fn run_bounded_export(
    config: &StoreConfig,
    readers: &Arc<ReaderRegistry>,
    req: &BoundedExportRequest,
) -> Result<BoundedExportOutcome, StoreError> {
    let max_bytes = req.max_bytes_override.unwrap_or(config.export_max_bytes);
    let chunk_bytes = req
        .chunk_bytes_override
        .unwrap_or(config.export_chunk_bytes)
        .max(1024);

    fs::create_dir_all(&req.staging_dir)?;
    set_dir_permissions_0700(&req.staging_dir)?;
    if let Some(dest_parent) = req.destination_path.parent() {
        fs::create_dir_all(dest_parent)?;
        set_dir_permissions_0700(dest_parent)?;
    }

    let staging_name = format!("export-{}.part", config.id_generator.new_uuid());
    let staging_path = req.staging_dir.join(staging_name);
    let mut staging_guard = StagingFileGuard {
        path: staging_path.clone(),
        active: true,
    };

    let staging_file = File::create(&staging_path)?;
    set_path_permissions(&staging_path, 0o600)?;

    let conn = open_reader_connection(config)?;
    let started_at = config.monotonic_clock.monotonic_now();
    let control = readers.register(
        started_at,
        config.read_timeout,
        conn.get_interrupt_handle(),
        None,
    );
    let reader_id = control.reader_id();
    conn.execute_batch("BEGIN DEFERRED;")
        .map_err(StoreError::from_rusqlite)?;

    let reader_guard = ExportReaderGuard {
        conn: Some(conn),
        readers: readers.as_ref(),
        reader_id,
    };

    let Some(read_conn) = reader_guard.conn.as_ref() else {
        return Err(StoreError::StorageUnavailable(
            "connexion export indisponible".to_owned(),
        ));
    };

    let mut sink = ChunkedExportSink {
        writer: BufWriter::new(staging_file),
        chunk_bytes,
        max_bytes,
        bytes_written: 0,
        chunks_written: 0,
        buf: Vec::with_capacity(chunk_bytes),
        cancellation: &req.cancellation,
        control: &control,
        started_at,
        read_timeout: config.read_timeout,
        clock: config.monotonic_clock.as_ref(),
    };

    let queries: [(&str, &str); 6] = [
        (
            "daemon_state",
            "SELECT json_object('table','daemon_state','authority_generation',authority_generation,'daemon_epoch',daemon_epoch,'stream_id',stream_id,'mode',mode,'revision',revision) FROM daemon_state",
        ),
        (
            "projects",
            "SELECT json_object('table','projects','project_id',project_id,'name',name,'state',state,'revision',revision) FROM projects ORDER BY project_id",
        ),
        (
            "missions",
            "SELECT json_object('table','missions','mission_id',mission_id,'project_id',project_id,'state',state,'revision',revision) FROM missions ORDER BY mission_id",
        ),
        (
            "command_receipts",
            "SELECT json_object('table','command_receipts','actor_id',actor_id,'command_id',command_id,'receipt_id',receipt_id,'command_digest',command_digest,'state',state) FROM command_receipts ORDER BY committed_at_ms, actor_id, command_id",
        ),
        (
            "events",
            "SELECT json_object('table','events','sequence',sequence,'event_id',event_id,'stream_id',stream_id,'event_type',event_type,'payload_state',payload_state,'payload_json',payload_json) FROM events ORDER BY sequence ASC",
        ),
        (
            "budget_accounts",
            "SELECT json_object('table','budget_accounts','account_id',account_id,'limit_micros',limit_micros,'reserved_micros',reserved_micros,'spent_micros',spent_micros) FROM budget_accounts ORDER BY account_id",
        ),
    ];

    for (_label, sql) in queries {
        let mut stmt = read_conn.prepare(sql).map_err(StoreError::from_rusqlite)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(StoreError::from_rusqlite)?;
        for item in rows {
            let line = item.map_err(StoreError::from_rusqlite)?;
            sink.push_line(&line)?;
        }
    }

    let (bytes_written, chunks_written, file) = sink.finish()?;
    file.sync_all()?;
    drop(file);
    drop(reader_guard);

    // Le dernier fragment et la synchronisation du fichier peuvent avoir pris du temps.
    req.cancellation.check()?;
    fs::rename(&staging_path, &req.destination_path)?;
    set_path_permissions(&req.destination_path, 0o600)?;
    if let Some(dest_parent) = req.destination_path.parent() {
        sync_dir(dest_parent)?;
    }
    sync_dir(&req.staging_dir)?;
    staging_guard.active = false;

    Ok(BoundedExportOutcome {
        destination_path: req.destination_path.clone(),
        bytes_written,
        chunks_written,
        complete: true,
    })
}
