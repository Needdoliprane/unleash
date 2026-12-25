// SPDX-License-Identifier: Apache-2.0
//! Façade principale `UnleashStore` coordonnant writer unique, lecteurs, objets, sauvegardes et restauration.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};
use unleash_domain::{
    AccountId, ActionId, ActorId, AgentId, AuthorityGeneration, BackupId, CommandId, DaemonEpoch,
    DaemonInstanceId, DaemonMode, LeaseId, MicrosAmount, PoolId, ProjectId, Revision, Sequence,
    Sha256Digest, StreamId, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, EventCausation, EventCausationKind, EventEnvelope, ListRunsPayload, RunPage,
    Sensitivity, WorkflowDraftProjection, canonical_sha256,
};
use uuid::Uuid;

use crate::backup::{
    BackupManifest, BackupRetentionTier, BoundedExportOutcome, BoundedExportRequest,
    PrepareBackupRequest, ValidateBackupReport, prepare_backup_workflow, run_bounded_export,
    tx_abandon_backup_job, validate_backup_dir,
};
use crate::budgets::{
    BudgetAccountSnapshot, BudgetScopeType, CapacityPoolState, ExecutionPoolParams,
    tx_configure_execution_pool, tx_mark_action_budget_unknown, tx_read_budget_account,
    tx_read_execution_pool, tx_release_action_budget, tx_release_capacity_reservation,
    tx_settle_action_budget, tx_upsert_budget_account,
};
use crate::commands::{
    CommandMutation, CommitCommandRequest, CommitOutcome, DaemonStateRow, ReceiptInspectionOutcome,
    ReceiptPurgeReport, compute_validated_command_params, decode_command_envelope_json,
    read_command_receipt_inspection, read_daemon_state_conn, read_daemon_state_tx,
    tx_commit_command, tx_purge_expired_command_receipts,
};
use crate::config::{
    FaultTarget, StoreConfig, StoreCutpoint, WriteCriticality, check_injected_fault,
};
use crate::error::StoreError;
use crate::events::{
    DeadLetterItem, InboxApplyOutcome, OutboxDispatchItem, PurgeStats, ReadEventsOutcome,
    RetentionPurgeReport, RetentionPurgeRequest, read_dead_letters_conn,
    read_dead_letters_for_projects_conn, read_events_with_window, tx_ack_outbox,
    tx_apply_inbox_event, tx_execute_retention_purge, tx_lease_outbox_batch,
    tx_purge_expired_inbox, tx_purge_history, tx_record_non_transient_failure,
    tx_record_transient_failure,
};
use crate::fs_sync::{set_dir_permissions_0700, set_path_permissions};
use crate::leases::{
    AcquireLeaseRequest, FenceAssertion, LeaseLineageCtx, ResourceLeaseRecord, tx_acquire_lease,
    tx_release_lease, tx_revoke_and_reassign_lease, tx_validate_lease_fence,
};
use crate::objects::{
    DeletionIntent, ObjectReconciliationReport, ObjectRecordView, PrepareObjectDeletionRequest,
    PrepareObjectRequest, PreparedObjectHandle, PublishObjectReferenceRequest,
    execute_unlink_and_finalize_deletion, read_object_record_conn, read_verified_object_bytes_conn,
    reconcile_objects_workflow, tx_acquire_read_pin, tx_prepare_object, tx_prepare_object_deletion,
    tx_publish_object_reference, tx_release_pin, tx_tombstone_object_references,
    verify_object_file_before_publish, write_prepared_object_bytes_to_disk,
};
use crate::policies_secrets::{
    AlertRecord, AlertSeverity, BrokerGovernanceState, GuardConfigRecord, ListAlertsFilter,
    NewAlertSpec, PolicySummary, SecretReferenceStatus, SubjectKind, SubjectStatus,
    SubjectSuspensionRecord, get_secret_reference_status_conn, list_alerts_conn,
    list_secret_references_conn, read_broker_governance_state_conn, read_guard_config_conn,
    read_policy_summary_conn, read_subject_suspension_conn, record_alert_tx,
    record_broker_subject_governance_tx,
};
use crate::projects_settings::{
    ProjectRecord, RetentionClass, SettingsRecord, SettingsScopeKind, get_project_conn,
    list_projects_conn, read_settings_conn,
};
use crate::qualification::{
    SqliteRuntimeManifest, apply_and_verify_writer_pragmas, inspect_and_verify_build,
};
use crate::recovery_ops::{
    ActionDispatchInput, RecoveryReport, inspect_recovery_conn, inspect_recovery_offline_cfg,
    lookup_restore_receipt_cfg, reconcile_recovered_actions_after_restart_tx,
    record_action_dispatch_tx,
};
use crate::restore::{
    MaintenanceRestoreManifest, RestoreActivationResult, RestoreBackupRequest,
    execute_restore_backup, read_maintenance_manifest_for_diagnostics,
};
use crate::schema::{self, CURRENT_SCHEMA_VERSION, SchemaState};
use crate::writer::{
    HeldReaderSession, ReaderContext, ReaderRegistry, StoreWriterHandle, WalTelemetry,
    open_reader_connection, run_guarded_immediate_tx, spawn_held_reader_session,
};

/// Cadence par défaut des sauvegardes automatiques quotidiennes (`Q-12`, 24 h).
pub const DAILY_BACKUP_INTERVAL_MS: i64 = 86_400_000;

/// Cadence par défaut des sauvegardes automatiques hebdomadaires (`Q-12`, 7 jours).
pub const WEEKLY_BACKUP_INTERVAL_MS: i64 = 7 * DAILY_BACKUP_INTERVAL_MS;

/// Espace libre minimum requis pour déclencher une sauvegarde automatique (`Q-12`, 5 GiB).
pub const SCHEDULED_BACKUP_MIN_FREE_SPACE_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// Identifiant fixe d'alerte persistée lorsqu'une sauvegarde planifiée est différée.
pub const SCHEDULED_BACKUP_DEFERRED_ALERT_ID: &str = "scheduled-backup-deferred";

/// Caractéristiques du point de montage hébergeant un chemin cible `SQLite`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreMountInfo {
    /// Type de système de fichiers normalisé (`ext4`, `apfs`, `tmpfs`, `overlay`, `nfs`, `smbfs`, etc.).
    pub filesystem_type: String,
    /// Point de montage ou racine existante observée.
    pub mount_point: PathBuf,
    /// `true` uniquement si le montage est qualifié comme volume local fiable.
    pub is_local: bool,
    /// Motif additionnel lorsque le montage est refusé.
    pub detail: Option<String>,
}

/// Port injectable de qualification locale des montages pour [`UnleashStore`].
pub trait StoreMountQualifier: Send + Sync {
    /// Inspecte le montage hébergeant `path` (ou son plus proche ancêtre existant) sans créer de dossier.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si le chemin est invalide ou si l'inspection système échoue.
    fn inspect_mount(&self, path: &Path) -> Result<StoreMountInfo, StoreError>;
}

/// Adaptateur OS par défaut qualifiant le montage local (`statfs` macOS / Linux + `mountinfo`).
#[derive(Debug, Default, Clone, Copy)]
pub struct OsStoreMountQualifier;

impl StoreMountQualifier for OsStoreMountQualifier {
    fn inspect_mount(&self, path: &Path) -> Result<StoreMountInfo, StoreError> {
        let existing = resolve_existing_canonical_mount_target(path)?;
        inspect_os_store_mount(&existing)
    }
}

/// Simulateur déterministe de montage local ou réseau pour les tests de [`UnleashStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimulatedStoreMountQualifier {
    info: StoreMountInfo,
}

impl SimulatedStoreMountQualifier {
    /// Construit un simulateur acceptant un volume local.
    #[must_use]
    pub fn local(filesystem_type: impl Into<String>, mount_point: impl Into<PathBuf>) -> Self {
        Self {
            info: StoreMountInfo {
                filesystem_type: filesystem_type.into(),
                mount_point: mount_point.into(),
                is_local: true,
                detail: None,
            },
        }
    }

    /// Construit un simulateur rejetant un montage réseau ou non qualifié.
    #[must_use]
    pub fn network(filesystem_type: impl Into<String>, mount_point: impl Into<PathBuf>) -> Self {
        let fs_type = filesystem_type.into();
        Self {
            info: StoreMountInfo {
                detail: Some(format!(
                    "montage réseau ou synchronisé simulé ('{fs_type}')"
                )),
                filesystem_type: fs_type,
                mount_point: mount_point.into(),
                is_local: false,
            },
        }
    }
}

impl StoreMountQualifier for SimulatedStoreMountQualifier {
    fn inspect_mount(&self, path: &Path) -> Result<StoreMountInfo, StoreError> {
        if path.as_os_str().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("chemin de montage vide interdit"),
            });
        }
        Ok(self.info.clone())
    }
}

fn qualify_single_mount_target(
    label: &str,
    target: &Path,
    qualifier: &dyn StoreMountQualifier,
) -> Result<(), StoreError> {
    let info = qualifier.inspect_mount(target)?;
    if !info.is_local {
        let extra = info
            .detail
            .as_deref()
            .map(|d| format!(" ({d})"))
            .unwrap_or_default();
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: format!(
                "Emplacement SQLite actif '{label}' ('{}') refusé : système de fichiers non local \
                 ou non qualifié ('{}', montage '{}'){extra}. Déplacez data_root vers un volume local.",
                target.display(),
                info.filesystem_type,
                info.mount_point.display()
            ),
        });
    }
    Ok(())
}

fn qualify_store_mounts(
    config: &StoreConfig,
    qualifier: &dyn StoreMountQualifier,
) -> Result<(), StoreError> {
    for (label, target) in [
        ("data_root", config.data_root.as_path()),
        ("db_path", config.db_path.as_path()),
        ("artifacts_dir", config.artifacts_dir.as_path()),
        ("maintenance_dir", config.maintenance_dir.as_path()),
    ] {
        qualify_single_mount_target(label, target, qualifier)?;
    }
    Ok(())
}

fn resolve_existing_canonical_mount_target(path: &Path) -> Result<PathBuf, StoreError> {
    if path.as_os_str().is_empty() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("chemin racine vide interdit"),
        });
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    for candidate in abs.ancestors() {
        if fs::symlink_metadata(candidate).is_ok() {
            return fs::canonicalize(candidate).map_err(|err| StoreError::InvalidArgument {
                reason: None,
                message: format!(
                    "Impossible de résoudre l'ancêtre existant '{}' pour '{}' : {err}",
                    candidate.display(),
                    path.display()
                ),
            });
        }
    }
    Err(StoreError::InvalidArgument {
        reason: None,
        message: format!(
            "Aucun ancêtre existant trouvé pour qualifier le montage de '{}'",
            path.display()
        ),
    })
}

fn is_rejected_store_fs_name(raw_name: &str) -> bool {
    let norm = raw_name.trim().to_ascii_lowercase();
    matches!(
        norm.as_str(),
        "nfs"
            | "nfs4"
            | "smbfs"
            | "cifs"
            | "smb2"
            | "smb3"
            | "afpfs"
            | "webdav"
            | "webdavfs"
            | "davfs2"
            | "9p"
            | "v9fs"
            | "ceph"
            | "lustre"
            | "glusterfs"
            | "sshfs"
            | "ftpfs"
            | "afs"
            | "coda"
            | "ncpfs"
            | "gpfs"
            | "fuse"
            | "fuseblk"
            | "fusectl"
            | "macfuse"
            | "osxfuse"
            | "fuse-t"
            | "autofs"
            | "virtiofs"
            | "hgfs"
            | "vboxsf"
    ) || norm.starts_with("fuse.")
        || norm.starts_with("nfs")
}

#[cfg(target_os = "linux")]
fn inspect_os_store_mount(canonical_existing: &Path) -> Result<StoreMountInfo, StoreError> {
    let stat = rustix::fs::statfs(canonical_existing).map_err(|err| {
        StoreError::StorageUnavailable(format!(
            "statfs('{}') échoué : {}",
            canonical_existing.display(),
            std::io::Error::from_raw_os_error(err.raw_os_error())
        ))
    })?;
    let magic = u64::from_str_radix(&format!("{:x}", stat.f_type), 16).unwrap_or(0);
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")
        .ok()
        .and_then(|content| parse_linux_mountinfo(&content, canonical_existing));
    let (mount_point, mi_type) = match mountinfo {
        Some((mp, fs_ty)) => (mp, Some(fs_ty)),
        None => (PathBuf::from("/"), None),
    };
    Ok(classify_linux_store_mount(magic, mi_type, mount_point))
}

#[cfg(target_os = "linux")]
fn classify_linux_store_mount(
    magic: u64,
    mi_type: Option<String>,
    mount_point: PathBuf,
) -> StoreMountInfo {
    const EXT2_3_4_SUPER_MAGIC: u64 = 0xEF53;
    const TMPFS_MAGIC: u64 = 0x0102_1994;
    const RAMFS_MAGIC: u64 = 0x8584_58F6;
    const OVERLAYFS_SUPER_MAGIC: u64 = 0x794C_7630;
    const XFS_SUPER_MAGIC: u64 = 0x5846_5342;
    const BTRFS_SUPER_MAGIC: u64 = 0x9123_683E;
    const F2FS_SUPER_MAGIC: u64 = 0xF2F5_2010;
    const ZFS_SUPER_MAGIC: u64 = 0x2FC1_2FC1;
    const BCACHEFS_SUPER_MAGIC: u64 = 0xCA45_1A4E;
    const EROFS_SUPER_MAGIC: u64 = 0xE0F5_E1E2;

    const NFS_SUPER_MAGIC: u64 = 0x6969;
    const SMB_SUPER_MAGIC: u64 = 0x517B;
    const CIFS_SUPER_MAGIC: u64 = 0xFF53_4D42;
    const SMB2_SUPER_MAGIC: u64 = 0xFE53_4D42;
    const V9FS_MAGIC: u64 = 0x0102_1997;
    const FUSE_SUPER_MAGIC: u64 = 0x6573_5546;
    const FUSE_CTL_MAGIC: u64 = 0x6573_5543;
    const AFS_SUPER_MAGIC: u64 = 0x5346_414F;
    const AFS_FS_MAGIC: u64 = 0x6B41_4653;
    const CEPH_SUPER_MAGIC: u64 = 0x00C3_6400;
    const LUSTRE_SUPER_MAGIC: u64 = 0x0BD0_0BD0;
    const CODA_SUPER_MAGIC: u64 = 0x7375_7245;
    const NCP_SUPER_MAGIC: u64 = 0x564C;
    const GPFS_SUPER_MAGIC: u64 = 0x4750_4653;

    if let Some(ref fs_ty) = mi_type {
        let norm = fs_ty.trim().to_ascii_lowercase();
        if is_rejected_store_fs_name(&norm) {
            return StoreMountInfo {
                filesystem_type: norm,
                mount_point,
                is_local: false,
                detail: Some(String::from("montage réseau ou FUSE détecté via mountinfo")),
            };
        }
    }
    let known = match magic {
        EXT2_3_4_SUPER_MAGIC => Some(("ext4", true)),
        TMPFS_MAGIC => Some(("tmpfs", true)),
        RAMFS_MAGIC => Some(("ramfs", true)),
        OVERLAYFS_SUPER_MAGIC => Some(("overlay", true)),
        XFS_SUPER_MAGIC => Some(("xfs", true)),
        BTRFS_SUPER_MAGIC => Some(("btrfs", true)),
        F2FS_SUPER_MAGIC => Some(("f2fs", true)),
        ZFS_SUPER_MAGIC => Some(("zfs", true)),
        BCACHEFS_SUPER_MAGIC => Some(("bcachefs", true)),
        EROFS_SUPER_MAGIC => Some(("erofs", true)),
        NFS_SUPER_MAGIC => Some(("nfs", false)),
        SMB_SUPER_MAGIC => Some(("smbfs", false)),
        CIFS_SUPER_MAGIC => Some(("cifs", false)),
        SMB2_SUPER_MAGIC => Some(("smb2", false)),
        V9FS_MAGIC => Some(("9p", false)),
        FUSE_SUPER_MAGIC => Some(("fuse", false)),
        FUSE_CTL_MAGIC => Some(("fusectl", false)),
        AFS_SUPER_MAGIC | AFS_FS_MAGIC => Some(("afs", false)),
        CEPH_SUPER_MAGIC => Some(("ceph", false)),
        LUSTRE_SUPER_MAGIC => Some(("lustre", false)),
        CODA_SUPER_MAGIC => Some(("coda", false)),
        NCP_SUPER_MAGIC => Some(("ncpfs", false)),
        GPFS_SUPER_MAGIC => Some(("gpfs", false)),
        _ => None,
    };
    match known {
        Some((label, true)) => StoreMountInfo {
            filesystem_type: mi_type
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| String::from(label)),
            mount_point,
            is_local: true,
            detail: None,
        },
        Some((label, false)) => StoreMountInfo {
            filesystem_type: String::from(label),
            mount_point,
            is_local: false,
            detail: Some(format!(
                "système de fichiers réseau ou FUSE '{label}' interdit"
            )),
        },
        None => StoreMountInfo {
            filesystem_type: mi_type
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("unknown(0x{magic:x})")),
            mount_point,
            is_local: false,
            detail: Some(format!(
                "type statfs Linux non reconnu (0x{magic:x}) ; refusé par défaut"
            )),
        },
    }
}

#[cfg(target_os = "linux")]
fn parse_linux_mountinfo(content: &str, canonical_path: &Path) -> Option<(PathBuf, String)> {
    let mut best: Option<(usize, PathBuf, String)> = None;
    for line in content.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let Some(raw_mp) = left.split_whitespace().nth(4) else {
            continue;
        };
        let Some(fs_type) = right.split_whitespace().next() else {
            continue;
        };
        let unescaped = raw_mp
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\");
        let mount_point = PathBuf::from(unescaped);
        if canonical_path.starts_with(&mount_point) {
            let len = mount_point.as_os_str().len();
            if best.as_ref().is_none_or(|(b_len, _, _)| len >= *b_len) {
                best = Some((len, mount_point, fs_type.to_owned()));
            }
        }
    }
    best.map(|(_, mp, fs_ty)| (mp, fs_ty))
}

#[cfg(target_os = "macos")]
fn store_c_char_slice_to_string(chars: &[std::ffi::c_char]) -> String {
    let mut bytes = Vec::with_capacity(chars.len());
    for &ch in chars {
        let b = u8::from_ne_bytes(ch.to_ne_bytes());
        if b == 0 {
            break;
        }
        bytes.push(b);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(target_os = "macos")]
fn inspect_os_store_mount(canonical_existing: &Path) -> Result<StoreMountInfo, StoreError> {
    const MACOS_MNT_LOCAL: u32 = 0x0000_1000;
    let stat = rustix::fs::statfs(canonical_existing).map_err(|err| {
        StoreError::StorageUnavailable(format!(
            "statfs('{}') échoué : {}",
            canonical_existing.display(),
            std::io::Error::from_raw_os_error(err.raw_os_error())
        ))
    })?;
    let norm = store_c_char_slice_to_string(&stat.f_fstypename)
        .trim()
        .to_ascii_lowercase();
    let mount_point = PathBuf::from(store_c_char_slice_to_string(&stat.f_mntonname));
    let mnt_local = (stat.f_flags & MACOS_MNT_LOCAL) != 0;
    let display_type = if norm.is_empty() {
        String::from("unknown")
    } else {
        norm.clone()
    };
    let accepted = mnt_local
        && !is_rejected_store_fs_name(&norm)
        && matches!(norm.as_str(), "apfs" | "hfs" | "zfs" | "tmpfs" | "ufs");
    let detail = (!accepted).then(|| {
        if mnt_local {
            String::from("système de fichiers réseau, FUSE ou non qualifié")
        } else {
            String::from("indicateur MNT_LOCAL absent")
        }
    });
    Ok(StoreMountInfo {
        filesystem_type: display_type,
        mount_point,
        is_local: accepted,
        detail,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn inspect_os_store_mount(_canonical_existing: &Path) -> Result<StoreMountInfo, StoreError> {
    Ok(StoreMountInfo {
        filesystem_type: String::from("unsupported-os"),
        mount_point: PathBuf::from("/"),
        is_local: false,
        detail: Some(String::from(
            "qualification montage non implémentée sur cet OS",
        )),
    })
}

/// Raison typée pour laquelle une sauvegarde planifiée due est différée sans perte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduledBackupDeferralReason {
    /// Le daemon fonctionne en `read_only_recovery` (diagnostic / attente de restauration).
    ReadOnlyRecovery,
    /// Une restauration, un gel global ou une barrière de sauvegarde/suppression est en cours.
    ActiveRestoreBarrier,
    /// L'espace disque libre est inférieur au seuil de 5 GiB (`Q-12`).
    StorageLowSpace {
        /// Octets libres estimés.
        available_bytes: u64,
        /// Seuil minimum exigé (5 GiB).
        required_bytes: u64,
    },
    /// L'exécution d'une sauvegarde due a échoué ; elle reste due pour reprise ultérieure.
    ExecutionFailed {
        /// Détail synthétique borné de l'échec.
        detail: String,
    },
}

impl ScheduledBackupDeferralReason {
    /// Identifiant machine stable du motif de report.
    #[must_use]
    pub const fn kind_key(&self) -> &'static str {
        match self {
            Self::ReadOnlyRecovery => "read_only_recovery",
            Self::ActiveRestoreBarrier => "active_restore_barrier",
            Self::StorageLowSpace { .. } => "storage_low_space",
            Self::ExecutionFailed { .. } => "execution_failed",
        }
    }

    /// Code de raison canonique stocké sur l'alerte durable.
    #[must_use]
    pub const fn reason_code_str(&self) -> &'static str {
        match self {
            Self::ReadOnlyRecovery => "RECOVERY_IN_PROGRESS",
            Self::ActiveRestoreBarrier => "RESTORATION_BLOCKED",
            Self::StorageLowSpace { .. } => "STORAGE_LOW_SPACE",
            Self::ExecutionFailed { .. } => "STORAGE_UNAVAILABLE",
        }
    }
}

impl std::fmt::Display for ScheduledBackupDeferralReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReadOnlyRecovery => f.write_str("mode read_only_recovery actif"),
            Self::ActiveRestoreBarrier => {
                f.write_str("barrière active de restauration, gel ou sauvegarde en cours")
            }
            Self::StorageLowSpace {
                available_bytes,
                required_bytes,
            } => write!(
                f,
                "espace disque libre insuffisant ({available_bytes} < {required_bytes} octets)"
            ),
            Self::ExecutionFailed { detail } => {
                write!(f, "échec d'exécution de la sauvegarde planifiée : {detail}")
            }
        }
    }
}

/// Évaluation durable de l'échéance de sauvegarde automatique à l'instant courant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledBackupPlan {
    /// Mode persisté de `daemon_state`.
    pub daemon_mode: DaemonMode,
    /// Instant courant observé via l'horloge du Store.
    pub now_ms: TimestampMs,
    /// Palier échu à exécuter (`Weekly` prime à la frontière des 7 jours), ou `None` si non dû.
    pub due_tier: Option<BackupRetentionTier>,
    /// Échéance concernée (ms UTC) pour le palier dû, ou prochaine échéance sinon.
    pub due_at_ms: i64,
    /// Prochaine échéance quotidienne (ms UTC).
    pub daily_due_at_ms: i64,
    /// Prochaine échéance hebdomadaire (ms UTC).
    pub weekly_due_at_ms: i64,
    /// Plus proche échéance future (ms UTC).
    pub next_due_at_ms: i64,
    /// Motif de report lorsque la sauvegarde est due mais bloquée.
    pub deferral: Option<ScheduledBackupDeferralReason>,
}

/// Vue synthétique d'un job enregistré dans `backup_jobs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupJobSummary {
    /// Identifiant de la sauvegarde.
    pub backup_id: BackupId,
    /// État (`preparing`, `copying`, `verifying`, `complete`, `aborted`).
    pub state: String,
    /// Palier Q-12 (`daily`, `weekly`, `manual`).
    pub retention_tier: BackupRetentionTier,
    /// Chemin de destination enregistré s'il est connu.
    pub destination_path: Option<PathBuf>,
    /// Horodatage de création durable.
    pub created_at_ms: TimestampMs,
}

fn readonly_open_preflight(config: &StoreConfig) -> Result<SchemaState, StoreError> {
    if config.max_supported_schema_version != CURRENT_SCHEMA_VERSION {
        return Err(schema::unsupported_version(
            config.max_supported_schema_version,
        ));
    }
    if !config.db_path.try_exists()? {
        return Ok(SchemaState::Empty);
    }
    let conn = Connection::open_with_flags(
        &config.db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(std::time::Duration::from_millis(u64::from(
        config.busy_timeout_ms,
    )))?;
    let _ = inspect_and_verify_build(&conn, &config.build_policy)?;
    schema::inspect(&conn)
}

struct SnapshotReaderGuard<'a> {
    conn: Option<Connection>,
    readers: &'a ReaderRegistry,
    reader_id: u64,
}

impl Drop for SnapshotReaderGuard<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.conn.take() {
            let _ = c.execute_batch("ROLLBACK;");
            drop(c);
        }
        self.readers.unregister(self.reader_id);
    }
}

/// Projection et curseur de la même vue `SQLite`, sans SQL dans les clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotProjection<T> {
    /// Projection typée.
    pub value: T,
    /// Watermark du journal dans la transaction de lecture.
    pub cursor: unleash_protocol::EventCursor,
}

/// Frontière atteinte lorsqu'une ouverture échoue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreOpenStage {
    /// Contrôles existants RO, avant initialisation FS ou connexion `SQLite` RW.
    ReadOnlyPreflight,
    /// Initialisation sur disque, connexion RW, création du schéma ou démarrage du writer.
    AfterPreflight,
}

/// Échec d'ouverture attribué à une phase précise, sans relancer le préflight.
#[derive(Debug, thiserror::Error)]
#[error("Store open failed at {stage:?}: {error}")]
pub struct StoreOpenFailure {
    /// Phase attestée par le chemin réellement exécuté.
    pub stage: StoreOpenStage,
    /// Erreur d'origine conservée.
    #[source]
    pub error: StoreError,
}

/// Façade propriétaire de la persistance locale `SQLite` d'Unleash.
///
/// Possède l'unique thread writer derrière une file bornée à 8 demandes, coordonne les lecteurs
/// `query_only=ON`, les seuils WAL, la création du schéma courant, les objets adressés par contenu,
/// les sauvegardes et les restaurations hors ligne.
pub struct UnleashStore {
    config: StoreConfig,
    manifest: SqliteRuntimeManifest,
    writer: StoreWriterHandle,
    readers: Arc<ReaderRegistry>,
}

impl std::fmt::Debug for UnleashStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnleashStore")
            .field("db_path", &self.config.db_path)
            .field("sqlite_version", &self.manifest.sqlite_version)
            .finish_non_exhaustive()
    }
}

fn enforce_db_sidecar_permissions(db_path: &Path) {
    if db_path.exists() {
        let _ = set_path_permissions(db_path, 0o600);
    }
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", db_path.display()));
        if sidecar.exists() {
            let _ = set_path_permissions(&sidecar, 0o600);
        }
    }
}

fn apply_startup_state(
    conn: &mut Connection,
    config: &StoreConfig,
    manifest: &SqliteRuntimeManifest,
    schema_state: SchemaState,
    now_ms: TimestampMs,
) -> Result<(AuthorityGeneration, DaemonEpoch), StoreError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(StoreError::from_rusqlite)?;

    let (authority_generation, daemon_epoch) = if matches!(schema_state, SchemaState::Empty) {
        schema::initialize(&tx, config.cutpoints.as_ref())?;
        let auth = AuthorityGeneration::from_uuid(config.id_generator.new_uuid());
        let stream_id = StreamId::from_uuid(config.id_generator.new_uuid());
        let inst_id = DaemonInstanceId::from_uuid(config.id_generator.new_uuid());
        let boot_id = config.id_generator.new_uuid().to_string();
        let uid = i64::from(config.owner_uid);
        let epoch = DaemonEpoch::new(1);

        tx.execute(
            "INSERT INTO daemon_state
             (singleton, owner_uid, authority_generation, daemon_epoch, daemon_instance_id,
              boot_identity, stream_id, schema_version, mode, revision, started_at_ms)
             VALUES (1, ?1, ?2, 1, ?3, ?4, ?5, ?6, 'ready', 0, ?7)",
            rusqlite::params![
                uid,
                auth.to_string(),
                inst_id.to_string(),
                boot_id,
                stream_id.to_string(),
                CURRENT_SCHEMA_VERSION,
                now_ms.as_i64()
            ],
        )
        .map_err(StoreError::from_rusqlite)?;
        (auth, epoch)
    } else {
        if matches!(schema_state, SchemaState::NeedsUpgradeFromV37) {
            schema::upgrade_v37_to_v39(&tx)?;
        } else if matches!(schema_state, SchemaState::NeedsUpgradeFromV38) {
            schema::upgrade_v38_to_v39(&tx)?;
        }
        let row = read_daemon_state_tx(&tx)?;
        if row.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(StoreError::SqliteSchemaMismatch(
                "la version du registre d’autorité a changé après le précontrôle",
            ));
        }

        // Libérer les leases outbox expirées lors d'un arrêt/redémarrage
        tx.execute(
            "UPDATE outbox SET state = 'pending', lease_epoch = NULL WHERE state = 'leased'",
            [],
        )
        .map_err(StoreError::from_rusqlite)?;

        // Réarmement unique dead_letter -> pending uniquement si consumer_version a changé
        tx.execute(
            "UPDATE outbox
             SET state = 'pending', rearm_count = 1, delivery_attempt = 0, permanent_failures = 0, consumer_version = ?1
             WHERE state = 'dead_letter' AND rearm_count = 0 AND consumer_version != ?1",
            [config.consumer_version.as_str()],
        )
        .map_err(StoreError::from_rusqlite)?;

        (row.authority_generation, row.daemon_epoch)
    };

    let opts_json = serde_json::to_string(&manifest.compile_options)?;
    let pragmas_json = serde_json::to_string(&manifest.effective_pragmas)?;
    let epoch_i64 = i64::try_from(daemon_epoch.as_u64()).unwrap_or(1);

    tx.execute(
        "INSERT INTO store_runtime_manifests
         (sqlite_version, sqlite_source_id, expected_source_id, compile_options_json,
          effective_pragmas_json, authority_generation, daemon_epoch, qualified_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            manifest.sqlite_version,
            manifest.sqlite_source_id,
            manifest.expected_source_id,
            opts_json,
            pragmas_json,
            authority_generation.to_string(),
            epoch_i64,
            now_ms.as_i64()
        ],
    )
    .map_err(StoreError::from_rusqlite)?;

    tx.commit().map_err(StoreError::from_rusqlite)?;
    Ok((authority_generation, daemon_epoch))
}

fn tx_upsert_principal(
    tx: &Transaction<'_>,
    principal_id: &str,
    principal_kind: &str,
    actor_id: &str,
    now_ms: TimestampMs,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO principals (principal_id, principal_kind, actor_id, state, created_at_ms)
         VALUES (?1, ?2, ?3, 'active', ?4)
         ON CONFLICT(principal_id) DO UPDATE SET
           principal_kind = excluded.principal_kind,
           actor_id = excluded.actor_id",
        rusqlite::params![principal_id, principal_kind, actor_id, now_ms.as_i64()],
    )
    .map_err(StoreError::from_rusqlite)?;
    Ok(())
}

impl UnleashStore {
    /// Lit la préparation terminal et le watermark dans la même vue.
    /// # Errors
    /// Retourne les erreurs de lecture du Store.
    pub fn inspect_terminal_allocation_snapshot(
        &self,
        terminal: unleash_domain::TerminalId,
    ) -> Result<SnapshotProjection<Option<crate::TerminalAllocationRecord>>, StoreError> {
        self.project_snapshot(|conn| crate::terminal_allocations::read_conn(conn, terminal))
    }

    /// Consomme une seule fois le dispatch courant sans lancer de processus.
    /// # Errors
    /// Refuse toute divergence, lease expirée ou résolution déjà engagée.
    pub fn resolve_terminal_launch(
        &self,
        request: crate::ResolveTerminalLaunchRequest,
    ) -> Result<crate::ResolvedTerminalLaunch, StoreError> {
        let cfg = self.config.clone();
        let result = self.writer.submit_immediate_blocking(
            WriteCriticality::Normal,
            true,
            move |tx, now| crate::terminal_allocations::resolve_tx(tx, &cfg, now, &request),
        )?;
        self.config
            .cutpoints
            .hit(StoreCutpoint::C2AfterCommandCommit)?;
        Ok(result)
    }
    /// Lit la demande réservée et l'état réel de son job dans le même snapshot.
    ///
    /// # Errors
    /// Retourne les erreurs de lecture du Store.
    pub fn inspect_backup_request(
        &self,
        backup_id: BackupId,
    ) -> Result<Option<crate::BackupRequestRecord>, StoreError> {
        self.read_snapshot(move |conn, _| {
            crate::backup_requests::read_backup_request_conn(conn, backup_id)
        })
    }

    /// Demande, job, pins, manifeste attesté et watermark dans le même snapshot.
    ///
    /// # Errors
    /// Retourne les erreurs de lecture ou d'intégrité de la projection.
    pub fn inspect_backup_request_snapshot(
        &self,
        backup_id: BackupId,
    ) -> Result<SnapshotProjection<Option<crate::BackupRequestRecord>>, StoreError> {
        self.project_snapshot(move |conn| {
            crate::backup_requests::read_backup_request_conn(conn, backup_id)
        })
    }

    /// Prend une demande une seule fois avant Guard ; une issue incertaine exige inspection.
    ///
    /// # Errors
    /// Refuse les lignées, états, principaux ou scopes incompatibles.
    pub fn claim_backup_request(
        &self,
        backup_id: BackupId,
        authority_generation: AuthorityGeneration,
    ) -> Result<crate::BackupRequestRecord, StoreError> {
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, true, move |tx, _| {
                crate::backup_requests::claim_backup_request_tx(tx, backup_id, authority_generation)
            })
    }

    /// Bloque une demande avec motif attesté uniquement avant tout marqueur d'effet.
    ///
    /// # Errors
    /// Refuse les autorités périmées, motifs non prouvés et tout effet potentiellement parti.
    pub fn block_claimed_backup(
        &self,
        backup_id: BackupId,
        authority_generation: AuthorityGeneration,
        reason: crate::BackupBlockReason,
    ) -> Result<crate::BackupRequestRecord, StoreError> {
        let config = self.config.clone();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, now| {
                crate::backup_requests::block_claimed_backup_tx(
                    tx,
                    &config,
                    now,
                    backup_id,
                    authority_generation,
                    reason,
                )
            })
    }

    /// Consomme une réservation une fois et exécute sa sauvegarde après le marqueur durable.
    ///
    /// # Errors
    /// Tout résultat incertain impose inspection ; aucun rejeu n'autorise un second effet.
    pub fn execute_reserved_backup(
        &self,
        request: crate::ExecuteReservedBackupRequest,
    ) -> Result<crate::ExecutedBackup, StoreError> {
        let config = self.config.clone();
        let consumed = self.writer.submit_immediate_blocking(
            WriteCriticality::Critical,
            false,
            move |tx, now| {
                crate::backup_requests::consume_backup_request_tx(tx, &config, now, request)
            },
        )?;
        crate::backup::execute_reserved_backup_workflow(
            &self.config,
            &self.writer,
            self.config.cutpoints.as_ref(),
            request,
            consumed,
        )
    }
    /// Engage atomiquement une phase du broker et son événement, avant tout effet.
    ///
    /// # Errors
    /// Refuse les divergences, autorités périmées et tout dispatch déjà durable.
    pub fn commit_broker_phase(
        &self,
        request: crate::BrokerPhaseRequest,
    ) -> Result<crate::BrokerPhaseCommit, StoreError> {
        let cutpoint = match &request.phase {
            crate::BrokerPhase::Authorizing { .. } => {
                Some(StoreCutpoint::C3AfterBrokerIntentCommit)
            }
            crate::BrokerPhase::Dispatch { .. } => Some(StoreCutpoint::C4AfterBrokerDispatchCommit),
            _ => None,
        };
        let config = self.config.clone();
        let committed = self.writer.submit_immediate_blocking(
            WriteCriticality::Normal,
            true,
            move |tx, now| crate::broker_writer::commit_phase_tx(tx, &config, now, &request),
        )?;
        if let Some(point) = cutpoint {
            self.config.cutpoints.hit(point)?;
        }
        Ok(committed)
    }

    /// Lit l'identité et le CAS d'une action du journal broker.
    ///
    /// # Errors
    /// Retourne les erreurs de lecture du Store.
    pub fn inspect_broker_action(
        &self,
        action_id: ActionId,
    ) -> Result<Option<crate::BrokerActionSnapshot>, StoreError> {
        self.read_snapshot(move |conn, _| {
            crate::broker_writer::inspect_action_conn(conn, action_id)
        })
    }

    /// Relit l'évaluation et l'intention durables encore en `Authorizing`.
    /// Renvoie `None` si l'identifiant est absent de la table des actions.
    ///
    /// # Errors
    /// Refuse une action connue lorsque la phase est incomplète, fermée ou hors de l'époque courante.
    /// Retourne les erreurs de lecture du Store.
    pub fn read_pending_broker_authorization(
        &self,
        action_id: ActionId,
    ) -> Result<Option<(crate::BrokerEvaluation, crate::BrokerIntent)>, StoreError> {
        self.read_snapshot(|conn, _| {
            crate::broker_writer::read_pending_authorization_conn(conn, &self.config, action_id)
        })
    }

    /// Lit le contexte réel de préparation d'un probe, sans accès réseau ni secret.
    /// # Errors
    /// Refuse un document durable illisible ou un digest divergent.
    pub fn inspect_provider_probe(
        &self,
        probe_id: unleash_domain::ProviderProbeId,
    ) -> Result<Option<crate::PreparedProviderProbe>, StoreError> {
        self.read_snapshot(|conn, _| crate::provider_probes::read_context(conn, probe_id))
    }

    /// Résout uniquement la version configurée exacte, avec watermark du même snapshot.
    /// Les références historiques non attestées ne sont pas promues.
    /// # Errors
    /// Refuse un contenu incohérent ou une version hors plage `SQLite`.
    pub fn resolve_provider_profile_snapshot(
        &self,
        profile_id: uuid::Uuid,
        profile_version: u64,
    ) -> Result<SnapshotProjection<Option<crate::ConfiguredProviderProfile>>, StoreError> {
        self.project_snapshot(|conn| {
            crate::provider_profiles::resolve(conn, profile_id, profile_version)
        })
    }

    /// Recherche le reçu actif d'une commande F012 authentifiée, sans préparation.
    /// Un résultat absent n'accorde aucune autorité : le writer répète le lookup.
    /// # Errors
    /// Refuse acteur/rôle/enveloppe incohérents, lignée périmée, digest divergent ou tombstone.
    pub fn lookup_provider_profile_command(
        &self,
        envelope: &unleash_protocol::CommandEnvelope,
        caller: &crate::CallerAuthority,
    ) -> Result<Option<unleash_protocol::CommandReceipt>, StoreError> {
        crate::provider_profiles::validate_envelope_identity(envelope, caller)?;
        let digest = unleash_protocol::compute_command_digest_v2(envelope)?;
        self.read_snapshot(|conn, _| {
            let daemon = read_daemon_state_conn(conn)?;
            crate::commands::classify_command_replay(
                conn,
                &daemon,
                &caller.actor_id,
                envelope,
                digest,
            )
        })
    }

    /// Recherche le reçu d'une validation locale avant toute préparation dynamique.
    /// # Errors
    /// Refuse acteur/rôle/lignée incohérents, autre digest et réponse tombstonée.
    pub fn lookup_provider_validation_command(
        &self,
        envelope: &unleash_protocol::CommandEnvelope,
        caller: &crate::CallerAuthority,
    ) -> Result<Option<unleash_protocol::CommandReceipt>, StoreError> {
        crate::provider_profile_validation::validate_envelope_identity(envelope, caller)?;
        let digest = unleash_protocol::compute_command_digest_v2(envelope)?;
        self.read_snapshot(|conn, _| {
            let daemon = read_daemon_state_conn(conn)?;
            crate::commands::classify_command_replay(
                conn,
                &daemon,
                &caller.actor_id,
                envelope,
                digest,
            )
        })
    }

    /// Vérifie les liaisons puis les octets réels d'une configuration exacte, sans réseau/coffre.
    /// Cette lecture ne crée aucun reçu ni résultat ; le commit revalide les mêmes faits.
    /// # Errors
    /// Refuse causalité, autorité, portée, liaison ou contenu insuffisamment attestés.
    pub fn prepare_provider_profile_validation(
        &self,
        envelope: &unleash_protocol::CommandEnvelope,
        caller: &crate::CallerAuthority,
    ) -> Result<crate::provider_profile_validation::LocalProviderValidation, StoreError> {
        let envelope = envelope.clone();
        let caller = caller.clone();
        let (mut observation, profile) =
            self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let daemon = read_daemon_state_conn(tx)?;
                crate::provider_profile_validation::prepare_tx(tx, &daemon, now, &envelope, &caller)
            })?;
        crate::provider_profile_validation::verify_configuration_bytes(self, &profile)?;
        observation.observed_at_ms = self.config.clock.now_ms();
        Ok(observation)
    }

    /// Projette une version exacte et ses observations locales avec watermark commun.
    /// Aucun champ privé de liaison ou valeur de coffre n'est exposé.
    /// # Errors
    /// Refuse une version hors plage ou une projection durable incohérente.
    pub fn get_provider_profile_snapshot(
        &self,
        profile_id: uuid::Uuid,
        version: u64,
        project: Option<ProjectId>,
    ) -> Result<
        SnapshotProjection<Option<crate::provider_profile_validation::ProviderProfileView>>,
        StoreError,
    > {
        let projection = self.project_snapshot(|conn| {
            crate::provider_profile_validation::read_projection(conn, profile_id, version, project)
        })?;
        let value = projection
            .value
            .map(|value| crate::provider_profile_validation::finish_view(self, value))
            .transpose()?;
        Ok(SnapshotProjection {
            value,
            cursor: projection.cursor,
        })
    }
    /// Crée le schéma `SQLite` courant sur une base vide, ou ouvre ce schéma existant.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la qualification échoue ou si le schéma est incompatible.
    pub fn open(config: StoreConfig) -> Result<Self, StoreError> {
        Self::open_classified(config).map_err(|failure| failure.error)
    }

    /// Ouvre en attribuant chaque échec à la frontière réellement franchie.
    ///
    /// # Errors
    /// Seul `ReadOnlyPreflight` atteste un refus avant toute initialisation FS/connexion RW.
    pub fn open_classified(config: StoreConfig) -> Result<Self, StoreOpenFailure> {
        Self::open_classified_with_mount_qualifier(config, &OsStoreMountQualifier)
    }

    /// Ouvre avec qualification de montage injectable avant toute initialisation FS/RW.
    ///
    /// # Errors
    /// Retourne [`StoreOpenFailure`] (`ReadOnlyPreflight` si le volume n'est pas local ou
    /// si le précontrôle RO échoue).
    pub fn open_with_mount_qualifier(
        config: StoreConfig,
        qualifier: &dyn StoreMountQualifier,
    ) -> Result<Self, StoreError> {
        Self::open_classified_with_mount_qualifier(config, qualifier)
            .map_err(|failure| failure.error)
    }

    /// Variante classifiée de [`Self::open_with_mount_qualifier`].
    ///
    /// # Errors
    /// Tout refus de montage ou de préflight renvoie `StoreOpenStage::ReadOnlyPreflight` sans créer
    /// aucun répertoire ni ouvrir de connexion RW.
    pub fn open_classified_with_mount_qualifier(
        config: StoreConfig,
        qualifier: &dyn StoreMountQualifier,
    ) -> Result<Self, StoreOpenFailure> {
        if config.manual_backup_max_count == 0 || config.manual_backup_max_total_bytes == 0 {
            return Err(StoreOpenFailure {
                stage: StoreOpenStage::ReadOnlyPreflight,
                error: StoreError::InvalidArgument {
                    reason: None,
                    message:
                        "les plafonds de sauvegardes manuelles doivent être strictement positifs"
                            .to_owned(),
                },
            });
        }
        qualify_store_mounts(&config, qualifier).map_err(|error| StoreOpenFailure {
            stage: StoreOpenStage::ReadOnlyPreflight,
            error,
        })?;
        let schema_state = readonly_open_preflight(&config).map_err(|error| StoreOpenFailure {
            stage: StoreOpenStage::ReadOnlyPreflight,
            error,
        })?;
        Self::open_after_preflight(config, schema_state).map_err(|error| StoreOpenFailure {
            stage: StoreOpenStage::AfterPreflight,
            error,
        })
    }

    fn open_after_preflight(
        config: StoreConfig,
        schema_state: SchemaState,
    ) -> Result<Self, StoreError> {
        fs::create_dir_all(&config.data_root)?;
        set_dir_permissions_0700(&config.data_root)?;
        if let Some(db_parent) = config.db_path.parent() {
            fs::create_dir_all(db_parent)?;
            set_dir_permissions_0700(db_parent)?;
        }
        fs::create_dir_all(&config.artifacts_dir)?;
        set_dir_permissions_0700(&config.artifacts_dir)?;

        let mut rw_conn = Connection::open_with_flags(
            &config.db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(StoreError::from_rusqlite)?;

        let (sqlite_version, sqlite_source_id, compile_options) =
            inspect_and_verify_build(&rw_conn, &config.build_policy)?;
        let effective_pragmas = apply_and_verify_writer_pragmas(&rw_conn, config.busy_timeout_ms)?;

        let now_ms = config.clock.now_ms();
        let manifest = SqliteRuntimeManifest {
            sqlite_version,
            sqlite_source_id,
            expected_source_id: config.build_policy.expected_source_id.clone(),
            compile_options,
            effective_pragmas,
            qualified_at_ms: now_ms,
        };

        let (startup_auth, startup_epoch) =
            apply_startup_state(&mut rw_conn, &config, &manifest, schema_state, now_ms)?;
        enforce_db_sidecar_permissions(&config.db_path);

        let readers = ReaderRegistry::new();
        let writer = StoreWriterHandle::start(config.clone(), rw_conn, Arc::clone(&readers))?;

        tracing::info!(
            sqlite_version = %manifest.sqlite_version,
            schema_version = CURRENT_SCHEMA_VERSION,
            authority_generation = %startup_auth,
            daemon_epoch = startup_epoch.as_u64(),
            owner_uid = config.owner_uid,
            "UnleashStore ouvert et qualifié"
        );

        Ok(Self {
            config,
            manifest,
            writer,
            readers,
        })
    }

    /// Renvoie le manifeste runtime `SQLite` vérifié au démarrage.
    #[must_use]
    pub const fn runtime_manifest(&self) -> &SqliteRuntimeManifest {
        &self.manifest
    }

    /// Renvoie la configuration active.
    #[must_use]
    pub const fn config(&self) -> &StoreConfig {
        &self.config
    }

    /// Inspecte l'état courant de `daemon_state` via une connexion lectrice `query_only=ON`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture ou de dépassement du délai de 5 s.
    pub fn daemon_state(&self) -> Result<DaemonStateRow, StoreError> {
        self.read_snapshot(|conn, _ctx| read_daemon_state_conn(conn))
    }

    /// Déclare l'état `read_only_recovery` (diagnostic) après détection d'une corruption.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de persistance.
    pub fn enter_read_only_recovery(&self) -> Result<DaemonStateRow, StoreError> {
        self.writer
            .submit_immediate_blocking(WriteCriticality::Critical, false, |tx, _now| {
                tx.execute(
                    "UPDATE daemon_state SET mode = 'read_only_recovery', revision = revision + 1
                     WHERE singleton = 1",
                    [],
                )
                .map_err(StoreError::from_rusqlite)?;
                read_daemon_state_tx(tx)
            })
    }

    /// Simule/exécute un redémarrage ordinaire dans la même lignée (`daemon_epoch += 1`,
    /// réinitialisation des leases outbox d'époques antérieures, passage des `resource_leases` en `suspect`,
    /// réarmement unique éventuel des `dead_letter` si `consumer_version` a changé).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'échec de réouverture ou de qualification.
    pub fn restart_same_lineage(mut self) -> Result<Self, StoreError> {
        let cfg = self.config.clone();
        self.writer.shutdown();

        let reopened = Self::open(cfg)?;
        let new_inst = DaemonInstanceId::from_uuid(reopened.config.id_generator.new_uuid());
        let new_boot = reopened.config.id_generator.new_uuid().to_string();

        reopened.writer.submit_immediate_blocking(
            WriteCriticality::Critical,
            false,
            move |tx, now_ms| {
                let d = read_daemon_state_tx(tx)?;
                let next_epoch = i64::try_from(d.daemon_epoch.as_u64())
                    .unwrap_or(1)
                    .saturating_add(1);
                tx.execute(
                    "UPDATE daemon_state
                     SET daemon_epoch = ?1, daemon_instance_id = ?2, boot_identity = ?3, started_at_ms = ?4
                     WHERE singleton = 1",
                    rusqlite::params![
                        next_epoch,
                        new_inst.to_string(),
                        new_boot,
                        now_ms.as_i64()
                    ],
                )
                .map_err(StoreError::from_rusqlite)?;

                tx.execute(
                    "UPDATE resource_leases SET state = 'suspect'
                     WHERE authority_generation = ?1 AND state = 'held'",
                    [d.authority_generation.to_string()],
                )
                .map_err(StoreError::from_rusqlite)?;
                tracing::info!(
                    authority_generation = %d.authority_generation,
                    daemon_epoch = next_epoch,
                    "redémarrage même lignée : époque incrémentée et leases classées suspect"
                );
                Ok(())
            },
        )?;

        let _ = reopened.reconcile_objects_and_deletions()?;
        Ok(reopened)
    }

    /// Valide et décode une trame JSON brute de commande selon `unleash.ipc.v2`.
    ///
    /// # Errors
    /// Retourne [`StoreError::ProtocolIncompatible`] pour `unleash.ipc.v1` et [`StoreError::Protocol`]
    /// pour toute clé dupliquée ou champ inconnu/invalide.
    pub fn decode_command_envelope_json(raw_json: &str) -> Result<CommandEnvelope, StoreError> {
        decode_command_envelope_json(raw_json)
    }

    pub(crate) fn ensure_sufficient_disk_space(&self) -> Result<(), StoreError> {
        if let Some(available_bytes) = self
            .config
            .disk_space_probe
            .available_bytes(&self.config.data_root)
            && available_bytes < self.config.min_free_space_bytes
        {
            tracing::warn!(
                available_bytes,
                required_bytes = self.config.min_free_space_bytes,
                "espace disque critique insuffisant avant soumission de commande"
            );
            return Err(StoreError::StorageLowSpace {
                available_bytes,
                required_bytes: self.config.min_free_space_bytes,
            });
        }
        Ok(())
    }

    fn run_command_prechecks(
        &self,
        req: &CommitCommandRequest,
    ) -> Result<(Sha256Digest, u32), StoreError> {
        self.ensure_sufficient_disk_space()?;

        check_injected_fault(
            self.config.fault_injector.as_ref(),
            FaultTarget::CommandWrite,
        )?;

        let validated = compute_validated_command_params(&self.config, req)?;
        self.config
            .cutpoints
            .hit(StoreCutpoint::C0BeforeCommandTx)?;
        Ok(validated)
    }

    fn lookup_command_replay(
        &self,
        request: &CommitCommandRequest,
        digest: Sha256Digest,
    ) -> Result<Option<CommitOutcome>, StoreError> {
        self.read_snapshot(|conn, _| {
            let daemon = read_daemon_state_conn(conn)?;
            let receipt = crate::commands::classify_command_replay(
                conn,
                &daemon,
                &request.actor_id,
                &request.envelope,
                digest,
            )?;
            Ok(receipt.map(CommitOutcome::IdempotentReplay))
        })
    }

    fn replay_after_failed_verification(
        &self,
        request: &CommitCommandRequest,
        digest: Sha256Digest,
        error: StoreError,
    ) -> Result<CommitOutcome, StoreError> {
        // Une commande concurrente peut avoir été engagée pendant la vérification.
        self.lookup_command_replay(request, digest)?.ok_or(error)
    }

    // Replays read the authoritative receipt before verifying prepared content.
    // The writer repeats this classifier before applying a fresh mutation.
    fn preflight_published_command(
        &self,
        request: &CommitCommandRequest,
        digest: Sha256Digest,
    ) -> Result<Option<CommitOutcome>, StoreError> {
        let configuration = crate::provider_profiles::validate_identity(request)?;
        let validation = crate::provider_profile_validation::validate_identity(request)?;
        let connect = crate::provider_probe_connect::validate_identity(request)?;
        let activation = crate::workflow_activation::validate_identity(request)?;
        let assignment = crate::task_assignment::validate_identity(request)?;
        let workflow = crate::workflow_validation::validate_identity(request)?;
        let draft = matches!(
            &request.mutation,
            crate::commands::CommandMutation::CreateWorkflowDraftFromVersion(_)
        );
        if draft {
            crate::workflow_draft::validate_identity(request)?;
        }
        if !configuration
            && !validation
            && !connect
            && !activation
            && !assignment
            && !workflow
            && !draft
        {
            return Ok(None);
        }
        if let Some(replay) = self.lookup_command_replay(request, digest)? {
            return Ok(Some(replay));
        }
        let verified = if draft {
            crate::workflow_draft::derived::verify_published(self, request)
        } else if workflow {
            crate::workflow_validation::verify_prepared(request)
        } else if assignment {
            crate::task_assignment::verify_published(self, request)
        } else if activation {
            crate::workflow_activation::verify_definition(self, request)
        } else if connect {
            crate::provider_probe_connect::verify_published(self, request)
        } else if validation {
            crate::provider_profile_validation::verify_published(self, request)
        } else {
            crate::provider_profiles::verify_published(self, request)
        };
        if let Err(error) = verified {
            return self
                .replay_after_failed_verification(request, digest, error)
                .map(Some);
        }
        Ok(None)
    }

    /// Exécute l'algorithme transactionnel canonique `CommitCommand` sur le thread writer unique.
    ///
    /// # Errors
    /// Retourne [`StoreError`] (`StaleAuthorityGeneration`, `IdempotencyConflict`,
    /// `IdempotencyWindowExpired`, `RevisionConflict`, `Backpressure`, `StorageBusy`, etc.).
    pub fn commit_command(&self, req: CommitCommandRequest) -> Result<CommitOutcome, StoreError> {
        let _span = tracing::info_span!(
            "commit_command",
            command_id = %req.envelope.command_id,
            authority_generation = %req.envelope.authority_generation,
            command_type = %req.envelope.command_type,
            aggregate_id = %req.envelope.aggregate_id
        )
        .entered();
        let is_purge = matches!(
            req.mutation,
            crate::commands::CommandMutation::PurgeHistory { .. }
        );
        let (digest, retention_days) = self.run_command_prechecks(&req)?;
        if let Some(replay) = self.preflight_published_command(&req, digest)? {
            return Ok(replay);
        }
        if matches!(req.mutation, CommandMutation::RequestBackup { .. }) {
            crate::backup_requests::validate_request_backup_envelope(&req)?;
            if let Some(replay) = self.lookup_command_replay(&req, digest)? {
                return Ok(replay);
            }
            let _ = self.reconcile_pending_backup_cleanups();
            if let Err(error) = self.read_snapshot(|conn, _| {
                crate::backup::check_manual_backup_storage_budget(conn, &self.config, None)
            }) {
                return self.replay_after_failed_verification(&req, digest, error);
            }
        }
        if let CommandMutation::RecordWorkflowValidationWithNormalizedObject {
            normalized_object,
            ..
        } = &req.mutation
            && let Err(error) = verify_object_file_before_publish(
                &self.config,
                &normalized_object.relative_path,
                normalized_object.object_hash,
            )
        {
            return self.replay_after_failed_verification(&req, digest, error);
        }
        let cfg = self.config.clone();
        let cutpoints = Arc::clone(&self.config.cutpoints);
        let outcome = self.writer.submit_immediate_blocking(
            WriteCriticality::Normal,
            true,
            move |tx, now_ms| {
                tx_commit_command(
                    tx,
                    &cfg,
                    now_ms,
                    &req,
                    digest,
                    retention_days,
                    cutpoints.as_ref(),
                )
            },
        )?;
        self.config
            .cutpoints
            .hit(StoreCutpoint::C2AfterCommandCommit)?;
        if is_purge {
            finish_receipt_retention_purges(
                &self.config,
                &self.writer,
                outcome.receipt().receipt_id,
            )?;
        }
        Ok(outcome)
    }

    /// Variante asynchrone de [`Self::commit_command`] attendant sur `tokio::sync::oneshot`.
    ///
    /// Les octets CAS normalisés sont vérifiés sur le pool bloquant avant la soumission au writer.
    ///
    /// # Errors
    /// Identique à [`Self::commit_command`].
    pub async fn commit_command_async(
        &self,
        req: CommitCommandRequest,
    ) -> Result<CommitOutcome, StoreError> {
        let _span = tracing::info_span!(
            "commit_command_async",
            command_id = %req.envelope.command_id,
            authority_generation = %req.envelope.authority_generation,
            command_type = %req.envelope.command_type,
            aggregate_id = %req.envelope.aggregate_id
        )
        .entered();
        let is_purge = matches!(
            req.mutation,
            crate::commands::CommandMutation::PurgeHistory { .. }
        );
        let (digest, retention_days) = self.run_command_prechecks(&req)?;
        if let Some(replay) = self.preflight_published_command(&req, digest)? {
            return Ok(replay);
        }
        if matches!(req.mutation, CommandMutation::RequestBackup { .. }) {
            crate::backup_requests::validate_request_backup_envelope(&req)?;
            if let Some(replay) = self.lookup_command_replay(&req, digest)? {
                return Ok(replay);
            }
            let _ = self.reconcile_pending_backup_cleanups();
            if let Err(error) = self.read_snapshot(|conn, _| {
                crate::backup::check_manual_backup_storage_budget(conn, &self.config, None)
            }) {
                return self.replay_after_failed_verification(&req, digest, error);
            }
        }
        if let CommandMutation::RecordWorkflowValidationWithNormalizedObject {
            normalized_object,
            ..
        } = &req.mutation
        {
            let config = self.config.clone();
            let path = normalized_object.relative_path.clone();
            let hash = normalized_object.object_hash;
            let verified = tokio::task::spawn_blocking(move || {
                verify_object_file_before_publish(&config, &path, hash)
            })
            .await
            .unwrap_or_else(|error| Err(StoreError::StorageUnavailable(error.to_string())));
            if let Err(error) = verified {
                return self.replay_after_failed_verification(&req, digest, error);
            }
        }
        let cfg = self.config.clone();
        let cutpoints = Arc::clone(&self.config.cutpoints);
        let outcome = self
            .writer
            .submit_immediate_async(WriteCriticality::Normal, true, move |tx, now_ms| {
                tx_commit_command(
                    tx,
                    &cfg,
                    now_ms,
                    &req,
                    digest,
                    retention_days,
                    cutpoints.as_ref(),
                )
            })
            .await?;
        self.config
            .cutpoints
            .hit(StoreCutpoint::C2AfterCommandCommit)?;
        if is_purge {
            let config = self.config.clone();
            let writer = self.writer.submission_client();
            let receipt = outcome.receipt().receipt_id;
            tokio::task::spawn_blocking(move || {
                finish_receipt_retention_purges(&config, &writer, receipt)
            })
            .await
            .map_err(|error| StoreError::StorageUnavailable(error.to_string()))??;
        }
        Ok(outcome)
    }

    /// Inspecte un reçu par `(actor_id, command_id)` (`GetCommandReceipt`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si la clé est absente ou une erreur de lecture.
    pub fn inspect_command_receipt(
        &self,
        actor_id: &ActorId,
        command_id: CommandId,
    ) -> Result<ReceiptInspectionOutcome, StoreError> {
        self.read_snapshot(|conn, _ctx| read_command_receipt_inspection(conn, actor_id, command_id))
    }

    /// Purge les réponses complètes expirées vers le statut `tombstone` (suspendu si horloge incertaine).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de stockage.
    pub fn purge_expired_command_receipts(&self) -> Result<ReceiptPurgeReport, StoreError> {
        check_injected_fault(
            self.config.fault_injector.as_ref(),
            FaultTarget::Maintenance,
        )?;
        let clock_uncertain = self.config.clock_uncertain.load(Ordering::Acquire);
        self.writer.submit_immediate_blocking(
            WriteCriticality::Critical,
            false,
            move |tx, now_ms| tx_purge_expired_command_receipts(tx, now_ms, clock_uncertain),
        )
    }

    /// Lit un snapshot cohérent sur une connexion lectrice `query_only=ON` bornée à `read_timeout` (5 s).
    ///
    /// # Errors
    /// Retourne [`StoreError::ReadTimeout`] si la lecture dépasse 5 s ou est interrompue.
    pub fn read_snapshot<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        F: FnOnce(&Connection, &ReaderContext) -> Result<T, StoreError>,
    {
        let conn = open_reader_connection(&self.config)?;
        let started_at = self.config.monotonic_clock.monotonic_now();
        let control = self.readers.register(
            started_at,
            self.config.read_timeout,
            conn.get_interrupt_handle(),
            None,
        );
        let reader_id = control.reader_id();
        conn.execute_batch("BEGIN DEFERRED;")
            .map_err(StoreError::from_rusqlite)?;

        let guard = SnapshotReaderGuard {
            conn: Some(conn),
            readers: self.readers.as_ref(),
            reader_id,
        };
        let Some(conn_ref) = guard.conn.as_ref() else {
            return Err(StoreError::StorageUnavailable(
                "connexion lectrice indisponible".to_owned(),
            ));
        };

        let ctx = ReaderContext {
            control: Arc::clone(&control),
        };
        let result = f(conn_ref, &ctx);
        let elapsed = self
            .config
            .monotonic_clock
            .monotonic_now()
            .saturating_sub(started_at);
        let aborted = control.is_aborted();
        drop(guard);

        if aborted || elapsed > self.config.read_timeout {
            return Err(StoreError::ReadTimeout {
                elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                max_ms: u64::try_from(self.config.read_timeout.as_millis()).unwrap_or(5_000),
            });
        }
        result
    }

    /// Lit les événements du journal à partir de `after_sequence` (`SubscribeEvents` / `ReadEvents`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la requête `SQLite` échoue.
    pub fn read_events(
        &self,
        stream_id: StreamId,
        after_sequence: Sequence,
        limit: u32,
        cursor_recorded_at_ms: Option<TimestampMs>,
    ) -> Result<ReadEventsOutcome, StoreError> {
        let now_ms = self.config.clock.now_ms();
        self.read_snapshot(|conn, _ctx| {
            read_events_with_window(
                conn,
                now_ms,
                stream_id,
                after_sequence,
                limit,
                cursor_recorded_at_ms,
            )
        })
    }

    /// Lit le curseur du dernier événement engagé sur le flux courant du Store.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture `SQLite` échoue.
    pub fn latest_event_cursor(&self) -> Result<unleash_protocol::EventCursor, StoreError> {
        self.project_snapshot(|_| Ok(()))
            .map(|projection| projection.cursor)
    }

    /// Loue le prochain lot ordonné d'entrées `outbox` admissibles (1 en vol par `(destination, aggregate_id)`,
    /// parallélisme global <= 32, exclusion des scopes gelés après restore).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur transactionnelle.
    pub fn lease_outbox_batch(
        &self,
        destination: &str,
        limit: usize,
    ) -> Result<Vec<OutboxDispatchItem>, StoreError> {
        let dest = destination.to_owned();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                let daemon = read_daemon_state_tx(tx)?;
                tx_lease_outbox_batch(
                    tx,
                    daemon.authority_generation,
                    daemon.daemon_epoch,
                    now_ms,
                    &dest,
                    limit,
                )
            })
    }

    /// Applique un événement dans `inbox` et exécute la mutation métier dans la même transaction (`ApplyInboxEvent`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de transaction.
    pub fn apply_inbox_event<F>(
        &self,
        consumer_id: &str,
        event: &EventEnvelope,
        result_hash: Sha256Digest,
        mutation_fn: F,
    ) -> Result<InboxApplyOutcome, StoreError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<(), StoreError> + Send + 'static,
    {
        let c_id = consumer_id.to_owned();
        let ev_id = event.event_id;
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                tx_apply_inbox_event(tx, now_ms, &c_id, ev_id, result_hash, mutation_fn)
            })
    }

    /// Acquitte une entrée `outbox` après traitement confirmé.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si l'entrée n'existe pas ou en cas d'erreur de stockage.
    pub fn ack_outbox_delivery(&self, event_id: Uuid, destination: &str) -> Result<(), StoreError> {
        let dest = destination.to_owned();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                tx_ack_outbox(tx, now_ms, event_id, &dest)
            })
    }

    /// Enregistre un échec transitoire outbox avec backoff exponentiel `200ms * 2^k` plafonné à 60 s (±20 % gigue).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn record_outbox_transient_failure(
        &self,
        event_id: Uuid,
        destination: &str,
        error_message: &str,
        jitter_bps: i16,
    ) -> Result<TimestampMs, StoreError> {
        let dest = destination.to_owned();
        let err_msg = error_message.to_owned();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                tx_record_transient_failure(tx, now_ms, event_id, &dest, &err_msg, jitter_bps)
            })
    }

    /// Enregistre un échec non transitoire ; passe en `dead_letter` au 8e échec et bloque l'agrégat si conditionnant.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn record_outbox_non_transient_failure(
        &self,
        event_id: Uuid,
        destination: &str,
        error_message: &str,
        aggregate_blocking_target: Option<(&str, Uuid)>,
    ) -> Result<bool, StoreError> {
        let cfg = self.config.clone();
        let dest = destination.to_owned();
        let err_msg = error_message.to_owned();
        let target_owned = aggregate_blocking_target.map(|(k, id)| (k.to_owned(), id));
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, _now| {
                let target_ref = target_owned.as_ref().map(|(k, id)| (k.as_str(), *id));
                tx_record_non_transient_failure(tx, &cfg, event_id, &dest, &err_msg, target_ref)
            })
    }

    /// Liste les entrées actuellement en `dead_letter` (pour `GetHealth` et `GetDaemonStatus`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture.
    pub fn list_dead_letters(&self) -> Result<Vec<DeadLetterItem>, StoreError> {
        self.read_snapshot(|conn, _ctx| read_dead_letters_conn(conn))
    }

    /// Liste les entrées `dead_letter` limitées aux projets autorisés de la session (`SEC-P2-1`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture.
    pub fn list_dead_letters_for_projects(
        &self,
        allowed_projects: &HashSet<ProjectId>,
    ) -> Result<Vec<DeadLetterItem>, StoreError> {
        let scope = allowed_projects.clone();
        self.read_snapshot(move |conn, _ctx| read_dead_letters_for_projects_conn(conn, &scope))
    }

    /// Purge les entrées `inbox` dont l'outbox est `acked` depuis au moins 7 jours.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn purge_expired_inbox(&self) -> Result<PurgeStats, StoreError> {
        check_injected_fault(
            self.config.fault_injector.as_ref(),
            FaultTarget::Maintenance,
        )?;
        let clock_uncertain = self.config.clock_uncertain.load(Ordering::Acquire);
        let affected_rows = self.writer.submit_immediate_blocking(
            WriteCriticality::Critical,
            false,
            move |tx, now_ms| tx_purge_expired_inbox(tx, now_ms, clock_uncertain),
        )?;
        Ok(PurgeStats {
            affected_rows,
            wal_truncated: false,
            completed_at_ms: self.config.clock.now_ms(),
        })
    }

    /// Purge explicite `PurgeHistory` : remplace le payload d'événements éligibles (>= 7 j, outbox acked) par
    /// un tombstone sans jamais supprimer physiquement la ligne `events`, puis exécute `wal_checkpoint(TRUNCATE)`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn purge_history(&self, older_than_ms: TimestampMs) -> Result<PurgeStats, StoreError> {
        check_injected_fault(
            self.config.fault_injector.as_ref(),
            FaultTarget::Maintenance,
        )?;
        let clock_uncertain = self.config.clock_uncertain.load(Ordering::Acquire);
        let affected_rows = self.writer.submit_immediate_blocking(
            WriteCriticality::Critical,
            false,
            move |tx, now_ms| tx_purge_history(tx, now_ms, older_than_ms, clock_uncertain),
        )?;
        let _ = self.writer.maintenance_tick(true)?;
        tracing::info!(
            affected_rows,
            older_than_ms = older_than_ms.as_i64(),
            "purge historique effectuée avec WAL TRUNCATE"
        );
        Ok(PurgeStats {
            affected_rows,
            wal_truncated: true,
            completed_at_ms: self.config.clock.now_ms(),
        })
    }

    /// Configure ou initialise le pool d'exécution global (1..=50, soft/hard, drainage si baisse sous occupation).
    ///
    /// # Errors
    /// Retourne [`StoreError::ControlReserveIncoherent`] si les paramètres de réserve sont incohérents.
    pub fn configure_execution_pool(
        &self,
        params: ExecutionPoolParams,
    ) -> Result<CapacityPoolState, StoreError> {
        self.writer
            .submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _now| {
                tx_configure_execution_pool(tx, &params)
            })
    }

    /// Lit l'état courant du pool de capacité.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture.
    pub fn execution_pool_state(&self, pool_id: PoolId) -> Result<CapacityPoolState, StoreError> {
        self.read_snapshot(|conn, _ctx| tx_read_execution_pool(conn, pool_id))
    }

    /// Lit l'identifiant durable du pool global partagé par les producteurs d'exécution.
    ///
    /// # Errors
    /// Retourne une erreur si le pool n'est pas initialisé ou si la lecture échoue.
    pub fn global_execution_pool_id(&self) -> Result<PoolId, StoreError> {
        self.read_snapshot(|conn, _| {
            crate::budgets::tx_global_execution_pool_id(conn)?.ok_or_else(|| {
                StoreError::NotFound("pool global d'exécution non initialisé".into())
            })
        })
    }

    /// Projette les files et réservations réelles dans un seul snapshot `SQLite`.
    /// # Errors
    /// Refuse un propriétaire actif incomplet ou une lecture interrompue ou expirée.
    pub fn execution_admission_snapshot(
        &self,
        pool_id: PoolId,
    ) -> Result<crate::ExecutionAdmissionSnapshot, StoreError> {
        self.read_snapshot(|conn, _| {
            crate::admission::read_snapshot(conn, &self.config, pool_id, self.config.clock.now_ms())
        })
    }

    /// Conserve l'observation privilégiée de préconditions exactes ; aucun accès client.
    /// # Errors
    /// Refuse ancienne incarnation, révision, claim ou observateur non attribuable.
    pub fn record_admission_eligibility(
        &self,
        observation: crate::AdmissionEligibilityObservation,
    ) -> Result<(), StoreError> {
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            crate::admission::record_eligibility(tx, now, &observation)
        })
    }

    /// Consulte la politique pure sous le writer, puis engage tous ses effets atomiquement.
    /// La closure ne fait aucune I/O et ne doit pas rappeler le Store.
    /// # Errors
    /// Refuse un snapshot périmé, une précondition absente, un fence ou des deltas invalides.
    pub fn commit_execution_admission<F>(
        &self,
        pool_id: PoolId,
        source_revision: crate::AdmissionSnapshotToken,
        decide: F,
    ) -> Result<crate::AdmissionOutcome, StoreError>
    where
        F: FnOnce(
                &crate::ExecutionAdmissionSnapshot,
            ) -> Result<crate::AdmissionDecision, StoreError>
            + Send
            + 'static,
    {
        self.commit_execution_admission_with_report(pool_id, source_revision, move |snapshot| {
            decide(snapshot).map(|decision| (decision, ()))
        })
        .map(|(outcome, ())| outcome)
    }

    /// Engage une décision d'admission et restitue son résultat de politique.
    ///
    /// Toute invocation issue d'une affectation doit porter l'inventaire exact
    /// de ses effets budgétés avant l'acquisition du bail. Le lecteur prépare
    /// les observations d'inventaire. Le writer vérifie leur rattachement au
    /// jeton courant avant de soumettre les candidats au décideur et de valider
    /// les deltas d'équité. La closure ne fait aucune I/O et ne rappelle pas le Store.
    /// Le rapport n'est rendu qu'en cas de succès du writer ; les entrées automatiques
    /// du scheduler passent par [`Self::commit_scheduled_execution_admission`].
    ///
    /// # Errors
    ///
    /// Refuse les préconditions du port de proposition et une preuve d'effets
    /// absente, périmée ou divergente pour une invocation affectée.
    pub fn commit_execution_admission_with_report<F, R>(
        &self,
        pool_id: PoolId,
        source_revision: crate::AdmissionSnapshotToken,
        decide: F,
    ) -> Result<(crate::AdmissionOutcome, R), StoreError>
    where
        F: FnOnce(
                &crate::ExecutionAdmissionSnapshot,
            ) -> Result<(crate::AdmissionDecision, R), StoreError>
            + Send
            + 'static,
        R: Send + 'static,
    {
        let inventories = self.read_snapshot(|conn, _| {
            crate::admission::ScheduledAssignmentInventories::prepare(
                conn,
                &self.config,
                source_revision,
            )
        })?;
        let config = self.config.clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            crate::admission::commit(
                tx,
                &config,
                now,
                pool_id,
                source_revision,
                &inventories,
                decide,
            )
        })
    }

    /// Engage la décision du scheduler sur le snapshot relu dans le writer.
    ///
    /// Toute invocation issue d'une affectation doit porter l'inventaire exact
    /// de ses effets budgétés avant l'acquisition du bail. Le lecteur prépare
    /// les observations d'inventaire. Le tour peut republier celles qui manquent
    /// après relecture de chaque affectation. Le writer vérifie leur rattachement au
    /// jeton courant avant de soumettre les candidats au décideur et de valider
    /// les deltas d'équité. La closure ne fait aucune I/O et ne rappelle pas le Store.
    ///
    /// # Errors
    ///
    /// Refuse les préconditions du port de proposition et une preuve d'effets
    /// absente, périmée ou divergente pour une invocation affectée.
    pub fn commit_scheduled_execution_admission<F, R>(
        &self,
        pool_id: PoolId,
        source_revision: crate::AdmissionSnapshotToken,
        decide: F,
    ) -> Result<(crate::AdmissionOutcome, R), StoreError>
    where
        F: FnOnce(
                &crate::ExecutionAdmissionSnapshot,
            ) -> Result<(crate::AdmissionDecision, R), StoreError>
            + Send
            + 'static,
        R: Send + 'static,
    {
        let (source_revision, inventories) =
            self.prepare_scheduled_assignments(pool_id, source_revision)?;
        let config = self.config.clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            crate::admission::commit_scheduled(
                tx,
                &config,
                now,
                pool_id,
                source_revision,
                &inventories,
                decide,
            )
        })
    }

    /// Engage le tour automatique du daemon sans affamer les contrôles urgents sous charge replay.
    ///
    /// # Errors
    /// Refuse une lignée obsolète, une preuve d'effets divergente ou une absence de capacité.
    pub fn commit_scheduler_turn_admission<F, R>(
        &self,
        pool_id: PoolId,
        source_revision: crate::AdmissionSnapshotToken,
        decide: F,
    ) -> Result<(crate::AdmissionOutcome, R), StoreError>
    where
        F: FnOnce(
                &crate::ExecutionAdmissionSnapshot,
            ) -> Result<(crate::AdmissionDecision, R), StoreError>
            + Send
            + 'static,
        R: Send + 'static,
    {
        let (source_revision, inventories) =
            match self.prepare_scheduled_assignments(pool_id, source_revision) {
                Ok(ok) => ok,
                Err(err @ StoreError::RevisionConflict { .. }) => {
                    if self.has_queued_manager_wakeups()? {
                        let current = self.read_snapshot(|conn, _| {
                            crate::admission::ScheduledAssignmentInventories::prepare_current(
                                conn,
                                &self.config,
                            )
                        })?;
                        (source_revision, current)
                    } else {
                        return Err(err);
                    }
                }
                Err(err) => return Err(err),
            };
        let config = self.config.clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            crate::admission::commit_scheduler_turn(
                tx,
                &config,
                now,
                pool_id,
                source_revision,
                &inventories,
                decide,
            )
        })
    }

    /// Admet un worker replay en atomisant l'observation des contrôles et du replay sous le writer.
    ///
    /// # Errors
    /// Refuse une lignée ou une capacité incompatibles.
    pub fn commit_replay_worker_admission<F, R>(
        &self,
        pool_id: PoolId,
        replay_worker_id: unleash_domain::ReplayWorkerId,
        decide: F,
    ) -> Result<(crate::AdmissionOutcome, R), StoreError>
    where
        F: FnOnce(
                &crate::ExecutionAdmissionSnapshot,
            ) -> Result<(crate::AdmissionDecision, R), StoreError>
            + Send
            + 'static,
        R: Send + 'static,
    {
        let inventories = self.read_snapshot(|conn, _| {
            crate::admission::ScheduledAssignmentInventories::prepare_current(conn, &self.config)
        })?;
        let config = self.config.clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            crate::admission::commit_replay_worker_admission(
                tx,
                &config,
                now,
                pool_id,
                replay_worker_id,
                &inventories,
                decide,
            )
        })
    }

    /// Claims the native startup of one admitted invocation attempt.
    ///
    /// The invocation stays admitted and the held reservations are preserved.
    /// The context manifest and any pinned workflow task inputs are read from
    /// the private object store after commit. Unavailable bytes preserve the
    /// claim for reconciliation.
    ///
    /// # Errors
    /// Refuses a stale admission, unavailable evidence, revoked scope or unavailable writer.
    pub fn claim_invocation_worker(
        &self,
        admission: crate::AdmissionCommit,
    ) -> Result<(crate::WorkerLaunchPreparation, Vec<u8>), StoreError> {
        let config = self.config.clone();
        let claim = self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            crate::admission::claim_worker_launch(tx, &config, now, &admission)
        })?;
        self.read_snapshot(|conn, _ctx| claim.read_context(conn, &self.config))
    }

    /// Commit the start of the exact prepared invocation and its attempted worker.
    /// The launch evidence comes from the daemon's owned child handle.
    ///
    /// # Errors
    /// Refuses a stale, revoked or mismatched preparation and native observation.
    pub fn commit_invocation_worker_running(
        &self,
        preparation: crate::WorkerLaunchPreparation,
        identity: crate::WorkerProcessObservation,
    ) -> Result<unleash_protocol::EventCursor, StoreError> {
        let config = self.config.clone();
        let preparation = if preparation
            .workflow_task()
            .is_some_and(|task| task.native_sequence_definition().is_some())
        {
            preparation
        } else {
            preparation.without_workflow_task()
        };
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            crate::admission::commit_worker_running(tx, &config, now, &preparation, &identity)
        })
    }

    /// Record unconfirmed continuation of the worker bound to this start event.
    /// The attempt enters reconciliation with its exact lease and capacity still held.
    ///
    /// # Errors
    /// Refuses a divergent start, identity, incarnation, owner or replay.
    pub fn record_invocation_worker_continuation_lost(
        &self,
        preparation: crate::WorkerLaunchPreparation,
        start: unleash_protocol::EventCursor,
        identity: crate::WorkerProcessObservation,
        process_exit_observed: bool,
    ) -> Result<unleash_protocol::EventCursor, StoreError> {
        self.record_invocation_worker_reconciliation(
            preparation,
            start,
            identity,
            crate::admission::WorkerContinuationLoss::PermitUnconfirmed {
                process_exit_observed,
            },
        )
    }

    /// Record the daemon controller's observation of its private channel closing.
    ///
    /// The controller owns the channel and observes its closure and the native exit.
    /// The writer attributes that observation to the exact durable start and takes the
    /// running attempt into reconciliation while retaining its resources.
    /// # Errors
    /// Refuses a divergent start, identity, incarnation, owner or replay.
    pub fn record_invocation_worker_channel_closed(
        &self,
        preparation: crate::WorkerLaunchPreparation,
        start: unleash_protocol::EventCursor,
        identity: crate::WorkerProcessObservation,
        process_exit_observed: bool,
    ) -> Result<unleash_protocol::EventCursor, StoreError> {
        self.record_invocation_worker_channel_closed_with_exit(
            preparation,
            start,
            identity,
            process_exit_observed,
            None,
            None,
        )
    }

    /// Record the daemon controller's observation of its private channel closing along with
    /// the reaped OS exit code/signal when the worker exited within the grace window.
    ///
    /// # Errors
    /// Refuses a divergent start, identity, incarnation, owner or replay.
    pub fn record_invocation_worker_channel_closed_with_exit(
        &self,
        preparation: crate::WorkerLaunchPreparation,
        start: unleash_protocol::EventCursor,
        identity: crate::WorkerProcessObservation,
        process_exit_observed: bool,
        exit_code: Option<i32>,
        exit_signal: Option<i32>,
    ) -> Result<unleash_protocol::EventCursor, StoreError> {
        self.record_invocation_worker_reconciliation(
            preparation,
            start,
            identity,
            crate::admission::WorkerContinuationLoss::ControlChannelClosed {
                process_exit_observed,
                exit_code,
                exit_signal,
            },
        )
    }

    fn record_invocation_worker_reconciliation(
        &self,
        preparation: crate::WorkerLaunchPreparation,
        start: unleash_protocol::EventCursor,
        identity: crate::WorkerProcessObservation,
        loss: crate::admission::WorkerContinuationLoss,
    ) -> Result<unleash_protocol::EventCursor, StoreError> {
        let config = self.config.clone();
        let preparation = preparation.without_workflow_task();
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            crate::admission::record_worker_continuation_lost(
                tx,
                &config,
                now,
                &preparation,
                start,
                &identity,
                loss,
            )
        })
    }

    /// Journalise une demande coopérative ; ne rend aucune capacité.
    /// # Errors
    /// Refuse contrôle, cible ou faisceau obsolète et demande déjà présente.
    pub fn request_execution_checkpoint(
        &self,
        waiting: unleash_domain::InvocationId,
        target: crate::ExecutionContinuation,
    ) -> Result<unleash_protocol::EventCursor, StoreError> {
        let config = self.config.clone();
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            crate::admission::request_checkpoint(tx, &config, now, waiting, &target)
        })
    }

    /// Journalise une demande coopérative ou une escalade vers une cible distincte après
    /// observation monotone dans la même époque (`ASTRA-033`) ; ne rend aucune capacité.
    ///
    /// # Errors
    /// Refuse contrôle, cible, époque divergente ou délai d'escalade non prouvé.
    pub fn request_execution_checkpoint_with_elapsed(
        &self,
        waiting: unleash_domain::InvocationId,
        target: crate::ExecutionContinuation,
        prior_elapsed: std::collections::BTreeMap<
            unleash_domain::ReservationId,
            std::time::Duration,
        >,
    ) -> Result<unleash_protocol::EventCursor, StoreError> {
        let config = self.config.clone();
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            crate::admission::request_checkpoint_with_elapsed(
                tx,
                &config,
                now,
                waiting,
                &target,
                &prior_elapsed,
            )
        })
    }

    /// Lit la continuation active exacte d'une réservation (`ASTRA-033`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture `SQLite` échoue.
    pub fn active_execution_continuation(
        &self,
        reservation_id: unleash_domain::ReservationId,
    ) -> Result<Option<crate::ExecutionContinuation>, StoreError> {
        self.read_snapshot(move |conn, _| {
            crate::admission::active_continuation_conn(conn, reservation_id)
        })
    }

    /// Lie quatre observations durables à une continuation exacte, sans la libérer.
    /// Le producteur interne doit réellement observer le host et le canal modèle.
    /// # Errors
    /// Refuse claim, référence absente, autre identité/fence ou rejeu divergent.
    pub fn record_execution_checkpoint(
        &self,
        observation: crate::ExecutionCheckpointObservation,
    ) -> Result<(), StoreError> {
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            crate::admission::record_checkpoint(tx, now, &observation)
        })
    }

    /// Termine la tentative, neutralise sa lease et rend son unité atomiquement.
    /// # Errors
    /// Sans preuves persistées et toujours valides, conserve l'unité intégralement.
    pub fn complete_execution_checkpoint(
        &self,
        reservation: unleash_domain::ReservationId,
        reason: unleash_domain::WaitReason,
    ) -> Result<unleash_protocol::EventCursor, StoreError> {
        let config = self.config.clone();
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            crate::admission::complete_checkpoint(tx, &config, now, reservation, reason)
        })
    }

    /// Remet en file une unité dont le checkpoint a été disposé dans cette incarnation.
    /// # Errors
    /// Refuse un terminal, une ancienne lignée ou une continuation encore active.
    pub fn requeue_checkpointed_execution(
        &self,
        unit: crate::AdmissionUnit,
        expected: unleash_domain::Revision,
    ) -> Result<unleash_protocol::EventCursor, StoreError> {
        let config = self.config.clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            crate::admission::requeue(tx, &config, now, unit, expected)
        })
    }

    /// Libère une réservation de capacité et lève le gel de drainage si `occupation <= requested_limit`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn release_capacity_reservation(
        &self,
        reservation_id: unleash_domain::ReservationId,
    ) -> Result<(), StoreError> {
        self.writer.submit_immediate_blocking(
            WriteCriticality::Critical,
            false,
            move |tx, now_ms| tx_release_capacity_reservation(tx, now_ms, reservation_id),
        )
    }

    /// Crée ou met à jour un compte budgétaire (`global`, `project`, `provider`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn upsert_budget_account(
        &self,
        account_id: AccountId,
        scope_type: BudgetScopeType,
        scope_id: &str,
        currency: &str,
        limit_micros: MicrosAmount,
    ) -> Result<BudgetAccountSnapshot, StoreError> {
        let s_id = scope_id.to_owned();
        let curr = currency.to_owned();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, _now| {
                tx_upsert_budget_account(tx, account_id, scope_type, &s_id, &curr, limit_micros)
            })
    }

    /// Lit l'état d'un compte budgétaire.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture.
    pub fn budget_account(
        &self,
        account_id: AccountId,
    ) -> Result<BudgetAccountSnapshot, StoreError> {
        self.read_snapshot(|conn, _ctx| tx_read_budget_account(conn, account_id))
    }

    /// Marque les réservations budgétaires d'une action en `unknown` (aucune libération sur timeout).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn mark_action_budget_unknown(&self, action_id: ActionId) -> Result<(), StoreError> {
        self.writer
            .submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _now| {
                tx_mark_action_budget_unknown(tx, action_id)
            })
    }

    /// Règle le coût réel d'une action (même s'il dépasse l'estimation ou le plafond ; bloque les futures admissions).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn settle_action_budget(
        &self,
        action_id: ActionId,
        actual_micros: MicrosAmount,
    ) -> Result<(), StoreError> {
        self.writer
            .submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _now| {
                tx_settle_action_budget(tx, action_id, actual_micros)
            })
    }

    /// Libère une réservation budgétaire après échec confirmé sans effet.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn release_action_budget(&self, action_id: ActionId) -> Result<(), StoreError> {
        self.writer
            .submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _now| {
                tx_release_action_budget(tx, action_id)
            })
    }

    /// Acquiert une lease exclusive en incrémentant durablement `resource_fences.last_fence` (`AcquireLease`).
    ///
    /// # Errors
    /// Retourne [`StoreError::CapacityBlocked`] ou [`StoreError`] si la ressource est déjà détenue.
    pub fn acquire_lease(
        &self,
        req: AcquireLeaseRequest,
    ) -> Result<ResourceLeaseRecord, StoreError> {
        let lease_id = LeaseId::from_uuid(self.config.id_generator.new_uuid());
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                let d = read_daemon_state_tx(tx)?;
                let ctx = LeaseLineageCtx {
                    authority: d.authority_generation,
                    daemon_epoch: d.daemon_epoch,
                    boot_identity: &d.boot_identity,
                    now_ms,
                };
                tx_acquire_lease(tx, &ctx, lease_id, &req)
            })
    }

    /// Révoque une lease active et réattribue immédiatement à un nouveau propriétaire avec un fence supérieur.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn revoke_and_reassign_lease(
        &self,
        old_lease_id: LeaseId,
        new_req: AcquireLeaseRequest,
    ) -> Result<ResourceLeaseRecord, StoreError> {
        let new_lease_id = LeaseId::from_uuid(self.config.id_generator.new_uuid());
        self.writer.submit_immediate_blocking(
            WriteCriticality::Critical,
            false,
            move |tx, now_ms| {
                let d = read_daemon_state_tx(tx)?;
                let ctx = LeaseLineageCtx {
                    authority: d.authority_generation,
                    daemon_epoch: d.daemon_epoch,
                    boot_identity: &d.boot_identity,
                    now_ms,
                };
                tx_revoke_and_reassign_lease(tx, &ctx, old_lease_id, new_lease_id, &new_req)
            },
        )
    }

    /// Libère une lease sans jamais décrémenter `last_fence`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn release_lease(&self, lease_id: LeaseId) -> Result<(), StoreError> {
        self.writer
            .submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _now| {
                tx_release_lease(tx, lease_id)
            })
    }

    /// Valide qu'une assertion de fence (`authority_generation`, `daemon_epoch`, `fence`, `owner_id`) est active.
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleAuthorityGeneration`] ou [`StoreError::StaleFence`] si périmée.
    pub fn validate_lease_fence(&self, assertion: &FenceAssertion) -> Result<(), StoreError> {
        let assertion_c = assertion.clone();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, _now| {
                let d = read_daemon_state_tx(tx)?;
                tx_validate_lease_fence(tx, d.authority_generation, d.daemon_epoch, &assertion_c)
            })
    }

    /// Prépare un objet sous pin durable avant toute écriture disque (`PrepareObject`).
    ///
    /// # Errors
    /// Retourne [`StoreError::ObjectDeleting`] si l'objet est en cours de suppression.
    pub fn prepare_object(
        &self,
        req: PrepareObjectRequest,
    ) -> Result<PreparedObjectHandle, StoreError> {
        self.prepare_object_with_guard(req, |_| Ok(()))
    }

    /// Évalue la garde dans la même transaction d'écriture que le pin.
    pub(crate) fn prepare_object_with_guard(
        &self,
        req: PrepareObjectRequest,
        guard: impl FnOnce(&DaemonStateRow) -> Result<(), StoreError> + Send + 'static,
    ) -> Result<PreparedObjectHandle, StoreError> {
        let cfg = self.config.clone();
        let handle = self.writer.submit_immediate_blocking(
            WriteCriticality::Normal,
            false,
            move |tx, now_ms| {
                let d = read_daemon_state_tx(tx)?;
                guard(&d)?;
                tx_prepare_object(tx, &cfg, d.authority_generation, now_ms, &req)
            },
        )?;
        self.config.cutpoints.hit(StoreCutpoint::C10aAfterPrepPin)?;
        Ok(handle)
    }

    /// Écrit physiquement les octets hors transaction, vérifie SHA-256, synchronise et renomme atomiquement.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si le digest ou la synchronisation échoue.
    pub fn write_prepared_object_bytes(
        &self,
        handle: &PreparedObjectHandle,
        bytes: &[u8],
    ) -> Result<(), StoreError> {
        write_prepared_object_bytes_to_disk(&self.config, handle, bytes)
    }

    /// Passe l'objet à `live`, publie atomiquement `object_references.live` et libère le pin (`PublishObjectReference`).
    ///
    /// # Errors
    /// Retourne [`StoreError::ObjectDeleting`] ou [`StoreError::InvariantViolation`] si l'état/génération diverge.
    pub fn publish_object_reference(
        &self,
        req: PublishObjectReferenceRequest,
    ) -> Result<(), StoreError> {
        let rec = self.object_record(req.object_hash)?;
        verify_object_file_before_publish(&self.config, &rec.relative_path, req.object_hash)?;
        let id_gen = Arc::clone(&self.config.id_generator);
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                tx_publish_object_reference(tx, id_gen.as_ref(), now_ms, &req)
            })
    }

    /// Publie une référence et rend sa poignée exacte pour le retrait du seul owner.
    /// Le producteur fournit une identité de tentative distincte ; aucune référence
    /// partageant seulement le hash ne sera retirée par cette poignée.
    /// # Errors
    /// Refuse octets, pin, génération ou lignée incohérents.
    pub fn publish_owned_object_reference(
        &self,
        request: PublishObjectReferenceRequest,
    ) -> Result<crate::objects::PublishedObjectReference, StoreError> {
        let record = self.object_record(request.object_hash)?;
        verify_object_file_before_publish(
            &self.config,
            &record.relative_path,
            request.object_hash,
        )?;
        let ids = Arc::clone(&self.config.id_generator);
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now| {
                let daemon = read_daemon_state_tx(tx)?;
                crate::objects::tx_publish_owned_reference(
                    tx,
                    ids.as_ref(),
                    now,
                    &request,
                    daemon.authority_generation,
                )
            })
    }

    /// Retire uniquement la référence identifiée par la poignée de son producteur.
    /// Ne supprime aucun octet et ne touche pas les autres références du même hash.
    /// # Errors
    /// Refuse une poignée d'ancienne lignée ou une erreur du writer.
    pub fn retire_owned_object_reference(
        &self,
        handle: crate::objects::PublishedObjectReference,
        reason: &str,
    ) -> Result<usize, StoreError> {
        let reason = reason.to_owned();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _| {
                let daemon = read_daemon_state_tx(tx)?;
                crate::objects::tx_retire_owned_reference(
                    tx,
                    &handle,
                    daemon.authority_generation,
                    &reason,
                )
            })
    }

    /// Acquiert un pin de lecture sur un objet `live`.
    ///
    /// # Errors
    /// Retourne [`StoreError::ObjectDeleting`] ou [`StoreError::NotFound`] si indisponible.
    pub fn acquire_read_pin(
        &self,
        object_hash: Sha256Digest,
        owner_kind: &str,
        owner_id: &str,
    ) -> Result<String, StoreError> {
        let id_gen = Arc::clone(&self.config.id_generator);
        let okind = owner_kind.to_owned();
        let oid = owner_id.to_owned();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                let d = read_daemon_state_tx(tx)?;
                tx_acquire_read_pin(
                    tx,
                    id_gen.as_ref(),
                    d.authority_generation,
                    now_ms,
                    object_hash,
                    &okind,
                    &oid,
                )
            })
    }

    /// Libère un pin de lecture ou de préparation.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn release_pin(&self, pin_id: &str) -> Result<(), StoreError> {
        let pid = pin_id.to_owned();
        self.writer.submit_immediate_blocking(
            WriteCriticality::Critical,
            false,
            move |tx, now_ms| tx_release_pin(tx, now_ms, &pid),
        )
    }

    /// Passe les références d'un propriétaire en `tombstone` (lors d'une purge autorisée).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn tombstone_object_references(
        &self,
        object_hash: Sha256Digest,
        reason: &str,
    ) -> Result<usize, StoreError> {
        let rsn = reason.to_owned();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, _now| {
                tx_tombstone_object_references(tx, object_hash, &rsn)
            })
    }

    /// Réserve exclusivement une suppression d'objet (`PrepareObjectDeletion`) sans unlink dans la transaction.
    ///
    /// # Errors
    /// Retourne [`StoreError::ObjectReferenced`], [`StoreError::ObjectPinned`] ou [`StoreError::BackupBarrierActive`].
    pub fn prepare_object_deletion(
        &self,
        req: PrepareObjectDeletionRequest,
    ) -> Result<DeletionIntent, StoreError> {
        self.config
            .cutpoints
            .hit(StoreCutpoint::C10bBeforeDeletingReserve)?;
        let id_gen = Arc::clone(&self.config.id_generator);
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                tx_prepare_object_deletion(tx, id_gen.as_ref(), now_ms, &req)
            })
    }

    /// Exécute `unlink` + `sync_dir` hors transaction, puis finalise `tombstone`/`completed` (`FinalizeObjectDeletion`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la génération ou le chemin a changé ou en cas d'anomalie disque.
    pub fn execute_and_finalize_object_deletion(
        &self,
        intent: &DeletionIntent,
    ) -> Result<(), StoreError> {
        execute_unlink_and_finalize_deletion(
            &self.config,
            &self.writer,
            intent,
            self.config.cutpoints.as_ref(),
            true,
        )
    }

    /// Réconcilie au redémarrage pins suspects, objets préparés et suppressions interrompues (`C10a..d`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL ou I/O.
    pub fn reconcile_objects_and_deletions(
        &self,
    ) -> Result<ObjectReconciliationReport, StoreError> {
        let report =
            reconcile_objects_workflow(&self.config, &self.writer, self.config.cutpoints.as_ref())?;
        let purges =
            self.read_snapshot(|conn, _| crate::events::read_retention_purge_statuses_conn(conn))?;
        for purge in purges {
            // Le flag prouve un checkpoint post-suppression ; il ne permet pas de sauter
            // celui de reprise après un crash entre l'audit et le dernier TRUNCATE.
            if purge.state != "quarantined" {
                finish_retention_purge(&self.config, &self.writer, &purge.purge_id)?;
            }
        }
        Ok(report)
    }

    /// Lit l'enregistrement `object_records` d'un hash.
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si absent.
    pub fn object_record(&self, object_hash: Sha256Digest) -> Result<ObjectRecordView, StoreError> {
        self.read_snapshot(|conn, _ctx| read_object_record_conn(conn, object_hash))
    }

    /// Lit et vérifie les octets d'une référence publiée `live` en recalculant leur SHA-256.
    ///
    /// # Errors
    /// Retourne [`StoreError::EvidenceUnavailable`] si manquant, non `live` ou corrompu.
    pub fn read_verified_object_bytes(
        &self,
        object_hash: Sha256Digest,
    ) -> Result<Vec<u8>, StoreError> {
        self.read_snapshot(|conn, _ctx| {
            read_verified_object_bytes_conn(conn, &self.config, object_hash)
        })
    }

    /// Produit une sauvegarde complète vérifiée (`PrepareBackup`: barrière durable, `step(-1)`, pins, copies,
    /// `integrity_check`, `foreign_key_check`, manifeste synchronisé, rotation 7+4).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la copie ou la vérification échoue.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "API publique orientée requête : consomme PrepareBackupRequest par valeur pour appel ergonomique"
    )]
    pub fn prepare_backup(&self, req: PrepareBackupRequest) -> Result<BackupManifest, StoreError> {
        prepare_backup_workflow(
            &self.config,
            &self.writer,
            self.config.cutpoints.as_ref(),
            &req,
        )
    }

    /// Abandonne explicitement une sauvegarde interrompue et libère sa barrière/ses pins associés (`storage-model.md`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la sauvegarde est introuvable, déjà complète ou en erreur SQL.
    pub fn abandon_backup_job(&self, backup_id: BackupId) -> Result<(), StoreError> {
        self.writer.submit_immediate_blocking(
            WriteCriticality::Critical,
            false,
            move |tx, now_ms| tx_abandon_backup_job(tx, now_ms, backup_id),
        )
    }

    /// Valide le manifeste `complete`, le schéma `SQLite` courant, l'intégrité de la base et le
    /// SHA-256 de chaque fichier d'objet (`ValidateBackup`).
    ///
    /// # Errors
    /// Retourne une erreur de schéma pour un snapshot incompatible, ou une erreur de stockage
    /// ou de preuve si le contenu de la sauvegarde est incomplet ou altéré.
    pub fn validate_backup(
        backup_dir: &Path,
        config: &StoreConfig,
    ) -> Result<ValidateBackupReport, StoreError> {
        validate_backup_dir(backup_dir, config)
    }

    /// Exécute un export borné par quota (8 MiB max, fragments 256 KiB) sur copie contrôlée.
    ///
    /// # Errors
    /// Retourne [`StoreError::ExportQuotaExceeded`] ou [`StoreError::ReadTimeout`] en nettoyant le staging.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "API publique orientée requête : consomme BoundedExportRequest par valeur à l'appel"
    )]
    pub fn export_bounded(
        &self,
        req: BoundedExportRequest,
    ) -> Result<BoundedExportOutcome, StoreError> {
        run_bounded_export(&self.config, &self.readers, &req)
    }

    /// Exécute le protocole offline conservateur de restauration (`RestoreBackup`).
    ///
    /// # Errors
    /// Retourne une erreur de validation avant toute écriture si la sauvegarde est invalide,
    /// si le montage cible n'est pas local, ou [`StoreError::RestorationBlocked`] si un ancien
    /// exécuteur n'est pas neutralisé.
    pub fn restore_backup(
        req: RestoreBackupRequest,
        target_config: StoreConfig,
    ) -> Result<RestoreActivationResult, StoreError> {
        Self::restore_backup_with_mount_qualifier(req, target_config, &OsStoreMountQualifier)
    }

    /// Variante de [`Self::restore_backup`] utilisant un [`StoreMountQualifier`] injectable.
    ///
    /// # Errors
    /// Refuse toute cible dont le système de fichiers n'est pas local avant écriture.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "API publique de bascule offline : consomme RestoreBackupRequest et StoreConfig cible"
    )]
    pub fn restore_backup_with_mount_qualifier(
        req: RestoreBackupRequest,
        target_config: StoreConfig,
        qualifier: &dyn StoreMountQualifier,
    ) -> Result<RestoreActivationResult, StoreError> {
        qualify_store_mounts(&target_config, qualifier)?;
        qualify_single_mount_target("target_data_root", &req.target_data_root, qualifier)?;
        execute_restore_backup(&req, &target_config)
    }

    /// Reprend le nettoyage physique des sauvegardes marquées `cleanup_pending` après échec de rotation (`W1-B`).
    ///
    /// Ne supprime une ligne de `backup_jobs` qu'une fois son répertoire réellement retiré du disque.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de transaction `SQLite`.
    pub fn reconcile_pending_backup_cleanups(&self) -> Result<usize, StoreError> {
        let backups_dir = self.config.backups_dir.clone();
        let fault_injector = Arc::clone(&self.config.fault_injector);
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _now| {
            crate::backup::reconcile_pending_backup_cleanups_tx(
                tx,
                &backups_dir,
                None,
                fault_injector.as_ref(),
            )
        })
    }

    /// Liste les jobs enregistrés dans `backup_jobs` triés chronologiquement.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture `SQLite`.
    pub fn list_backup_jobs(&self) -> Result<Vec<BackupJobSummary>, StoreError> {
        self.read_snapshot(|conn, _ctx| {
            let mut stmt = conn
                .prepare(
                    "SELECT backup_id, state, retention_tier, destination_path, created_at_ms
                     FROM backup_jobs
                     ORDER BY created_at_ms ASC, rowid ASC",
                )
                .map_err(StoreError::from_rusqlite)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                })
                .map_err(StoreError::from_rusqlite)?;
            let mut out = Vec::new();
            for row in rows {
                let (id_s, state, tier_s, dest_opt, created_ms) =
                    row.map_err(StoreError::from_rusqlite)?;
                let backup_id: BackupId = id_s.parse()?;
                let retention_tier = match tier_s.as_str() {
                    "daily" => BackupRetentionTier::Daily,
                    "weekly" => BackupRetentionTier::Weekly,
                    "manual" => BackupRetentionTier::Manual,
                    other => {
                        return Err(StoreError::InvariantViolation(format!(
                            "retention_tier backup_jobs inconnu : '{other}'"
                        )));
                    }
                };
                out.push(BackupJobSummary {
                    backup_id,
                    state,
                    retention_tier,
                    destination_path: dest_opt.map(PathBuf::from),
                    created_at_ms: TimestampMs::new(created_ms),
                });
            }
            Ok(out)
        })
    }

    /// Évalue durablement si une sauvegarde automatique `Daily` ou `Weekly` est due selon
    /// l'horloge courante et l'historique persisté dans `SQLite`, et détecte d'éventuels motifs
    /// de report (`ReadOnlyRecovery`, barrière de restauration/sauvegarde, espace libre < 5 GiB).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture `SQLite` échoue.
    pub fn evaluate_scheduled_backup_plan(&self) -> Result<ScheduledBackupPlan, StoreError> {
        let now_ms = self.config.clock.now_ms();
        let mut plan = self.read_snapshot(|conn, _ctx| scheduled_plan_conn(conn, now_ms))?;

        if plan.due_tier.is_some() && plan.deferral.is_none() {
            let probe_path = if self.config.backups_dir.exists() {
                self.config.backups_dir.as_path()
            } else {
                self.config.data_root.as_path()
            };
            if let Some(available_bytes) = self.config.disk_space_probe.available_bytes(probe_path)
                && available_bytes < SCHEDULED_BACKUP_MIN_FREE_SPACE_BYTES
            {
                plan.deferral = Some(ScheduledBackupDeferralReason::StorageLowSpace {
                    available_bytes,
                    required_bytes: SCHEDULED_BACKUP_MIN_FREE_SPACE_BYTES,
                });
            }
        }
        Ok(plan)
    }

    /// Persiste le report d'une sauvegarde planifiée due via alerte durable (`alerts`) et
    /// événement dédupliqué (`ScheduledBackupDeferred`), y compris en mode `read_only_recovery`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la persistance `SQLite` échoue.
    pub fn record_scheduled_backup_deferred(
        &self,
        tier: BackupRetentionTier,
        due_at_ms: i64,
        reason: &ScheduledBackupDeferralReason,
    ) -> Result<Option<EventEnvelope>, StoreError> {
        let reason_owned = reason.clone();
        let event_id = self.config.id_generator.new_uuid();
        self.writer.submit_immediate_blocking(
            WriteCriticality::Critical,
            false,
            move |tx, now_ms| {
                let daemon = read_daemon_state_tx(tx)?;
                let causation_id = format!(
                    "scheduled-backup-deferred:{}:{due_at_ms}:{}",
                    tier.as_str(),
                    reason_owned.kind_key()
                );
                let summary = format!(
                    "Sauvegarde planifiée ({}) due à {due_at_ms} ms différée : {reason_owned}",
                    tier.as_str()
                );
                record_alert_tx(
                    tx,
                    now_ms,
                    &NewAlertSpec {
                        alert_id: String::from(SCHEDULED_BACKUP_DEFERRED_ALERT_ID),
                        kind: String::from("scheduled_backup_deferred"),
                        severity: AlertSeverity::Warning,
                        blocking: false,
                        project_id: None,
                        subject_kind: String::from("daemon"),
                        subject_id: daemon.authority_generation.to_string(),
                        title: String::from("Sauvegarde automatique différée"),
                        summary: summary.clone(),
                        reason_code: Some(reason_owned.reason_code_str().to_owned()),
                        evidence_ref: None,
                        allowed_operations: vec![
                            String::from("InspectRecovery"),
                            String::from("RequestBackup"),
                        ],
                    },
                )?;

                let already_recorded: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM events
                         WHERE stream_id = ?1
                           AND event_type = 'ScheduledBackupDeferred'
                           AND causation_id = ?2
                         LIMIT 1",
                        rusqlite::params![daemon.stream_id.to_string(), causation_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(StoreError::from_rusqlite)?;
                if already_recorded.is_some() {
                    return Ok(None);
                }

                let mut payload = serde_json::Map::new();
                payload.insert(
                    String::from("retention_tier"),
                    serde_json::Value::String(tier.as_str().to_owned()),
                );
                payload.insert(
                    String::from("due_at_ms"),
                    serde_json::Value::from(due_at_ms),
                );
                payload.insert(
                    String::from("reason"),
                    serde_json::Value::String(reason_owned.kind_key().to_owned()),
                );
                payload.insert(
                    String::from("reason_code"),
                    serde_json::Value::String(reason_owned.reason_code_str().to_owned()),
                );
                payload.insert(String::from("summary"), serde_json::Value::String(summary));

                let next_rev =
                    next_backup_event_revision_tx(tx, daemon.authority_generation.as_uuid())?;
                let ev = insert_scheduled_backup_event_tx(
                    tx,
                    &daemon,
                    event_id,
                    daemon.authority_generation.as_uuid(),
                    next_rev,
                    "ScheduledBackupDeferred",
                    &causation_id,
                    payload,
                    now_ms,
                )?;
                Ok(Some(ev))
            },
        )
    }

    /// Résout une éventuelle alerte de report et journalise `ScheduledBackupCompleted` dans `events`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la persistance `SQLite` échoue.
    pub fn record_scheduled_backup_completed(
        &self,
        manifest: &BackupManifest,
    ) -> Result<EventEnvelope, StoreError> {
        let manifest_owned = manifest.clone();
        let event_id = self.config.id_generator.new_uuid();
        self.writer.submit_immediate_blocking(
            WriteCriticality::Critical,
            false,
            move |tx, now_ms| {
                let daemon = read_daemon_state_tx(tx)?;
                tx.execute(
                    "UPDATE alerts
                     SET state = 'resolved',
                         revision = revision + 1,
                         updated_at_ms = ?1,
                         resolved_at_ms = ?1
                     WHERE alert_id = ?2 AND state != 'resolved'",
                    rusqlite::params![now_ms.as_i64(), SCHEDULED_BACKUP_DEFERRED_ALERT_ID],
                )
                .map_err(StoreError::from_rusqlite)?;

                let mut payload = serde_json::Map::new();
                payload.insert(
                    String::from("backup_id"),
                    serde_json::Value::String(manifest_owned.backup_id.to_string()),
                );
                payload.insert(
                    String::from("retention_tier"),
                    serde_json::Value::String(manifest_owned.retention_tier.as_str().to_owned()),
                );
                payload.insert(
                    String::from("coverage"),
                    serde_json::Value::String(manifest_owned.coverage.clone()),
                );
                payload.insert(
                    String::from("created_at_ms"),
                    serde_json::Value::from(manifest_owned.created_at_ms.as_i64()),
                );
                payload.insert(
                    String::from("snapshot_sequence"),
                    serde_json::Value::from(manifest_owned.snapshot_sequence.as_u64()),
                );

                let causation_id = format!("scheduled-backup:{}", manifest_owned.backup_id);
                insert_scheduled_backup_event_tx(
                    tx,
                    &daemon,
                    event_id,
                    manifest_owned.backup_id.as_uuid(),
                    Revision::new(1),
                    "ScheduledBackupCompleted",
                    &causation_id,
                    payload,
                    now_ms,
                )
            },
        )
    }

    /// Lit le manifeste privé de maintenance `0600` (`InspectRecovery` lorsque source corrompue).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si le manifeste n'est pas privé, borné ou conforme ; absent renvoie `None`.
    pub fn read_maintenance_restore_manifest(
        maintenance_dir: &Path,
    ) -> Result<Option<MaintenanceRestoreManifest>, StoreError> {
        read_maintenance_manifest_for_diagnostics(maintenance_dir)
    }

    /// Déclenche une vérification et expiration des lecteurs dépassant 5 s ainsi qu'un checkpoint WAL.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de checkpoint.
    pub fn run_wal_maintenance_tick(&self) -> Result<WalTelemetry, StoreError> {
        self.writer.maintenance_tick(false)
    }

    /// Exécute un `PRAGMA wal_checkpoint(TRUNCATE)` explicite de maintenance.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur `SQLite`.
    pub fn checkpoint_truncate(&self) -> Result<WalTelemetry, StoreError> {
        self.writer.maintenance_tick(true)
    }

    /// Renvoie la télémétrie courante du writer, du WAL et des lecteurs.
    #[must_use]
    pub fn wal_telemetry(&self) -> WalTelemetry {
        self.writer.telemetry()
    }

    /// Ferme proprement le thread writer et les ressources du store.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si l'arrêt rencontre une erreur.
    pub fn shutdown(mut self) -> Result<(), StoreError> {
        tracing::info!("arrêt du thread writer UnleashStore");
        self.writer.shutdown();
        Ok(())
    }

    /// Helper d'inspection directe des scopes gelés dans une base restaurée.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn list_frozen_scopes(&self) -> Result<Vec<(String, bool, String)>, StoreError> {
        self.read_snapshot(|conn, _ctx| {
            let mut stmt = conn
                .prepare(
                    "SELECT scope_id, global_freeze, state
                     FROM recovery_scope_freezes ORDER BY scope_id ASC",
                )
                .map_err(StoreError::from_rusqlite)?;
            let rows = stmt
                .query_map([], |r| {
                    let sid: String = r.get(0)?;
                    let gf: i64 = r.get(1)?;
                    let st: String = r.get(2)?;
                    Ok((sid, gf != 0, st))
                })
                .map_err(StoreError::from_rusqlite)?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item.map_err(StoreError::from_rusqlite)?);
            }
            Ok(out)
        })
    }

    /// Helper d'inspection de la lignée active attendue.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn active_authority_generation(&self) -> Result<AuthorityGeneration, StoreError> {
        self.daemon_state().map(|d| d.authority_generation)
    }

    /// Ouvre une transaction de lecture `query_only=ON` maintenue ouverte jusqu'à libération ou expiration de 5 s.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si l'ouverture échoue.
    pub fn begin_held_reader(&self) -> Result<HeldReaderSession, StoreError> {
        spawn_held_reader_session(&self.config, &self.readers)
    }

    /// Exécute une closure atomique dans une transaction `BEGIN IMMEDIATE` sur le writer unique.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'échec ou de pression WAL/file.
    pub fn execute_in_writer_tx<T, F>(
        &self,
        criticality: WriteCriticality,
        f: F,
    ) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>, TimestampMs) -> Result<T, StoreError> + Send + 'static,
    {
        let cfg = self.config.clone();
        let enforce_cap = criticality == WriteCriticality::Normal;
        self.writer.submit_blocking(criticality, move |conn, now| {
            run_guarded_immediate_tx(conn, &cfg, criticality, enforce_cap, now, f)
        })
    }

    /// Initialise atomiquement le principal local et les observateurs internes avant la reprise.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la transaction d'initialisation échoue.
    pub fn initialize_daemon_principals(&self) -> Result<(), StoreError> {
        let local_principal = format!("uid:{}", self.config.owner_uid);
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                tx_upsert_principal(tx, &local_principal, "user", &local_principal, now_ms)?;
                for observer in [
                    crate::admission::INVOCATION_ELIGIBILITY_OBSERVER_PRINCIPAL,
                    crate::REPLAY_ELIGIBILITY_OBSERVER_PRINCIPAL,
                    crate::CONNECT_OBSERVER_PRINCIPAL,
                    crate::INVENTORY_OBSERVER_PRINCIPAL,
                    crate::PLACEMENT_OBSERVER_PRINCIPAL,
                ] {
                    tx_upsert_principal(tx, observer, "system", observer, now_ms)?;
                }
                Ok(())
            })
    }

    /// Enregistre une entrée `principals` pour satisfaire les FKs lors des tests et de l'amorçage.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn register_principal(
        &self,
        principal_id: &str,
        principal_kind: &str,
        actor_id: &str,
    ) -> Result<(), StoreError> {
        let p_id = principal_id.to_owned();
        let p_kind = principal_kind.to_owned();
        let a_id = actor_id.to_owned();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                tx_upsert_principal(tx, &p_id, &p_kind, &a_id, now_ms)
            })
    }

    /// Enregistre une version de workflow pour satisfaire les FKs de `workflow_runs`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn register_workflow_version(
        &self,
        workflow_version_id: &str,
        visibility: &str,
        content_hash: Sha256Digest,
    ) -> Result<(), StoreError> {
        let wv_id = workflow_version_id.to_owned();
        let vis = visibility.to_owned();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                tx.execute(
                    "INSERT INTO workflow_versions
                     (workflow_version_id, registry_version_id, schema_version, visibility, content_hash, created_at_ms)
                     VALUES (?1, NULL, 1, ?2, ?3, ?4)
                     ON CONFLICT(workflow_version_id) DO NOTHING",
                    rusqlite::params![wv_id, vis, content_hash.as_prefixed_str(), now_ms.as_i64()],
                )
                .map_err(StoreError::from_rusqlite)?;
                Ok(())
            })
    }

    /// Engage atomiquement une décision interne dédiée et lève son seul gel de restauration.
    ///
    /// Aucun reçu d'une autre opération n'autorise cette décision. Les effets et coûts restent historiques.
    ///
    /// # Errors
    /// Refuse les autorités, politiques, restaurations ou reçus sans lien exact avec la décision.
    #[expect(
        clippy::too_many_lines,
        reason = "Décision de scope, reçu canonique et levée du gel atomiques sous le writer"
    )]
    pub fn dispose_frozen_scope(
        &self,
        disposition: crate::recovery_ops::ScopeFreezeDisposition,
    ) -> Result<usize, StoreError> {
        crate::policies_secrets::require_human_decider(
            &disposition.caller,
            "recovery scope disposition",
        )?;
        if disposition.reason.trim().is_empty()
            || disposition.dependency_budget_impact.trim().is_empty()
            || disposition.policy_revision < 0
        {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "disposition requires reason, policy and dependency/budget impact"
                    .to_owned(),
            });
        }
        let decision_json = serde_json::to_string(&disposition)?;
        let retention_ms =
            i64::from(self.config.default_receipt_retention_days).saturating_mul(86_400_000);
        self.writer.submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, now_ms| {
            let current: Option<(String, String)> = tx.query_row(
                "SELECT f.state, i.target_authority_generation FROM recovery_scope_freezes f
                 JOIN restore_imports i ON i.restore_id = f.restore_id WHERE f.scope_id = ?1 AND f.restore_id = ?2",
                rusqlite::params![disposition.scope_id, disposition.restore_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional().map_err(StoreError::from_rusqlite)?;
            let Some((state, target_authority)) = current else {
                return Err(StoreError::RecoveryInProgress("scope/restore mismatch".to_owned()));
            };
            let daemon = read_daemon_state_conn(tx)?;
            if target_authority != daemon.authority_generation.to_string() {
                return Err(StoreError::RecoveryInProgress("restore is not the active lineage".to_owned()));
            }
            let command_id = CommandId::from_uuid(disposition.decision_receipt_id.as_uuid());
            let payload = serde_json::to_value(&disposition)?.as_object().cloned()
                .ok_or_else(|| StoreError::InvariantViolation("scope decision must be an object".to_owned()))?;
            let envelope = CommandEnvelope {
                protocol_version: unleash_protocol::ProtocolVersion,
                request_id: unleash_domain::RequestId::from_uuid(disposition.decision_receipt_id.as_uuid()),
                command_id, authority_generation: daemon.authority_generation,
                actor_ref: Some(disposition.caller.actor_id.to_string()), project_id: None,
                aggregate_id: disposition.restore_id.as_uuid(), expected_revision: unleash_domain::Revision::INITIAL,
                command_type: "DisposeRecoveryScope".to_owned(), payload,
            };
            let digest = unleash_protocol::compute_command_digest_v2(&envelope)?;
            let existing: Option<(String, String, String, String, String)> = tx.query_row(
                "SELECT actor_id, authority_generation, command_type, command_digest, aggregate_id FROM command_receipts
                 WHERE receipt_id = ?1 OR (actor_id = ?2 AND command_id = ?3)",
                rusqlite::params![disposition.decision_receipt_id.to_string(), disposition.caller.actor_id.to_string(), command_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            ).optional().map_err(StoreError::from_rusqlite)?;
            if let Some((actor, authority, command_type, existing_digest, aggregate)) = &existing
                && (actor != disposition.caller.actor_id.as_str()
                    || authority != &daemon.authority_generation.to_string()
                    || command_type != "DisposeRecoveryScope" || existing_digest != &digest.as_prefixed_str()
                    || aggregate != &disposition.restore_id.to_string())
            {
                return Err(StoreError::Unauthorized("receipt is not bound to this explicit scope decision".to_owned()));
            }
            if state != "frozen" {
                let previous: Option<String> = tx.query_row(
                    "SELECT decision_json FROM recovery_scope_dispositions WHERE scope_id = ?1 AND restore_id = ?2",
                    rusqlite::params![disposition.scope_id, disposition.restore_id.to_string()], |row| row.get(0),
                ).optional().map_err(StoreError::from_rusqlite)?;
                return if existing.is_some() && previous.as_deref() == Some(&decision_json) { Ok(0) }
                    else { Err(StoreError::ContractViolation { reason: None, message: "scope already disposed by another decision".to_owned() }) };
            }
            let policy_applies = (disposition.policy_scope_kind == "global" && disposition.policy_scope_id == "global")
                || (disposition.policy_scope_kind == "project" && disposition.policy_scope_id == disposition.scope_id);
            let revision: i64 = tx.query_row(
                "SELECT COALESCE(MAX(revision), 0) FROM security_policies WHERE scope_kind = ?1 AND scope_id = ?2",
                rusqlite::params![disposition.policy_scope_kind, disposition.policy_scope_id], |row| row.get(0),
            ).map_err(StoreError::from_rusqlite)?;
            if !policy_applies || revision != disposition.policy_revision {
                return Err(StoreError::Unauthorized("scope disposition policy mismatch".to_owned()));
            }
            if existing.is_some() {
                return Err(StoreError::ContractViolation { reason: None, message: "decision receipt without atomic disposition".to_owned() });
            }
            let sequence: i64 = tx.query_row("SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
                [daemon.stream_id.to_string()], |row| row.get(0)).map_err(StoreError::from_rusqlite)?;
            let receipt = unleash_protocol::CommandReceipt {
                receipt_id: disposition.decision_receipt_id, command_id,
                accepted_at: chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms.as_i64()).unwrap_or(chrono::DateTime::UNIX_EPOCH),
                aggregate_id: disposition.restore_id.as_uuid(), new_revision: unleash_domain::Revision::new(1),
                operation_id: None, state: unleash_protocol::ReceiptState::Completed,
                event_cursor: unleash_protocol::EventCursor::new(daemon.stream_id, Sequence::new(u64::try_from(sequence).unwrap_or(0))),
                result_ref: Some(format!("recovery-scope:{}", disposition.scope_id)),
            };
            tx.execute(
                "INSERT INTO command_receipts
                 (actor_id, command_id, authority_generation, receipt_id, request_id, command_type, command_digest,
                  aggregate_id, state, response_state, response_json, response_retained_until_ms, first_event_seq, last_event_seq, committed_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'DisposeRecoveryScope', ?6, ?7, 'completed', 'full', ?8, ?9, NULL, NULL, ?10)",
                rusqlite::params![disposition.caller.actor_id.to_string(), command_id.to_string(), daemon.authority_generation.to_string(),
                    disposition.decision_receipt_id.to_string(), envelope.request_id.to_string(), digest.as_prefixed_str(),
                    disposition.restore_id.to_string(), serde_json::to_string(&receipt)?, now_ms.as_i64().saturating_add(retention_ms), now_ms.as_i64()],
            ).map_err(StoreError::from_rusqlite)?;
            tx.execute(
                "INSERT INTO recovery_scope_dispositions (scope_id, restore_id, decision_receipt_id, decided_by_actor, decision_json, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![disposition.scope_id, disposition.restore_id.to_string(), disposition.decision_receipt_id.to_string(),
                    disposition.caller.actor_id.to_string(), decision_json, now_ms.as_i64()],
            ).map_err(StoreError::from_rusqlite)?;
            tx.execute(
                "UPDATE recovery_scope_freezes SET state = 'disposed', disposed_at_ms = ?1, disposition_receipt_id = ?2
                 WHERE scope_id = ?3 AND restore_id = ?4 AND state = 'frozen'",
                rusqlite::params![now_ms.as_i64(), disposition.decision_receipt_id.to_string(), disposition.scope_id, disposition.restore_id.to_string()],
            ).map_err(StoreError::from_rusqlite)
        })
    }

    pub(crate) fn project_snapshot<T>(
        &self,
        read: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<SnapshotProjection<T>, StoreError> {
        self.read_snapshot(|conn, _ctx| {
            let daemon = read_daemon_state_conn(conn)?;
            let high: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
                    [daemon.stream_id.to_string()],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)?;
            let value = read(conn)?;
            Ok(SnapshotProjection {
                value,
                cursor: unleash_protocol::EventCursor::new(
                    daemon.stream_id,
                    Sequence::new(u64::try_from(high).unwrap_or(0)),
                ),
            })
        })
    }

    /// Liste projets et watermark dans une seule transaction lectrice.
    ///
    /// # Errors
    /// Retourne les erreurs de lecture du store.
    pub fn list_projects_snapshot(
        &self,
    ) -> Result<SnapshotProjection<Vec<ProjectRecord>>, StoreError> {
        self.project_snapshot(list_projects_conn)
    }

    /// Lit projet et watermark dans une seule transaction lectrice.
    ///
    /// # Errors
    /// Retourne les erreurs de lecture du store.
    pub fn get_project_snapshot(
        &self,
        project_id: ProjectId,
    ) -> Result<SnapshotProjection<ProjectRecord>, StoreError> {
        self.project_snapshot(|conn| get_project_conn(conn, project_id))
    }

    /// Lit un projet et les chemins des worktrees qu'Unleash y a alloués pour un dépôt, dans la
    /// même transaction lectrice.
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le projet est absent, ou une erreur de lecture.
    pub fn project_worktree_registry(
        &self,
        project_id: ProjectId,
        repo_id: &str,
    ) -> Result<SnapshotProjection<(ProjectRecord, Vec<String>)>, StoreError> {
        self.project_snapshot(|conn| {
            let project = get_project_conn(conn, project_id)?;
            let managed = crate::worktree_registry::managed_paths_conn(conn, project_id, repo_id)?;
            Ok((project, managed))
        })
    }

    /// Lit un agent et le watermark de la même transaction lectrice.
    ///
    /// # Errors
    /// Refuse un agent invisible, une portée incohérente ou une lecture indisponible.
    pub fn get_agent_snapshot(
        &self,
        agent_id: AgentId,
        project_id: Option<ProjectId>,
        allowed_projects: Option<&HashSet<ProjectId>>,
    ) -> Result<SnapshotProjection<crate::AgentProjection>, StoreError> {
        self.project_snapshot(|conn| {
            crate::agent_projection::get_agent_conn(conn, agent_id, project_id, allowed_projects)
        })
    }

    /// Lit un run de la mission et son watermark dans une même transaction.
    ///
    /// # Errors
    /// Refuse une portée invisible ou un manifeste attendu indisponible.
    pub fn get_run_snapshot(
        &self,
        run: unleash_domain::RunId,
        project: ProjectId,
        allowed_projects: Option<&HashSet<ProjectId>>,
    ) -> Result<SnapshotProjection<crate::WorkflowRunProjection>, StoreError> {
        self.project_snapshot(|conn| {
            crate::workflow_run_projection::get_run_conn(
                conn,
                self.config(),
                run,
                project,
                allowed_projects,
            )
        })
    }

    /// Lit une page des runs d'un projet et son watermark dans une même transaction lectrice.
    ///
    /// # Errors
    /// Refuse une portée invisible, un projet absent, un curseur mal formé ou étranger au projet,
    /// et un curseur d'une lignée d'autorité qui n'est plus servie.
    pub fn list_runs_snapshot(
        &self,
        page: &ListRunsPayload,
        project: ProjectId,
        allowed_projects: Option<&HashSet<ProjectId>>,
    ) -> Result<SnapshotProjection<RunPage>, StoreError> {
        self.project_snapshot(|conn| {
            crate::workflow_run_projection::list_runs_conn(conn, page, project, allowed_projects)
        })
    }

    /// Lit un brouillon manuel d'un projet, ses octets exacts et son watermark dans une même
    /// transaction lectrice.
    ///
    /// # Errors
    /// Refuse une portée invisible et un brouillon absent du projet demandé.
    pub fn get_workflow_draft_snapshot(
        &self,
        draft: unleash_domain::DraftId,
        project: ProjectId,
        allowed_projects: Option<&HashSet<ProjectId>>,
    ) -> Result<SnapshotProjection<WorkflowDraftProjection>, StoreError> {
        self.project_snapshot(|conn| {
            crate::workflow_draft::get_conn(conn, draft, project, allowed_projects)
        })
    }

    /// Lit une invocation, une fenêtre de ses tentatives et leur watermark transactionnel.
    ///
    /// # Errors
    /// Refuse une identité invisible, une fenêtre invalide ou une lecture indisponible.
    pub fn get_invocation_snapshot(
        &self,
        invocation_id: unleash_domain::InvocationId,
        project_id: Option<ProjectId>,
        allowed_projects: Option<&HashSet<ProjectId>>,
        after_attempt_ordinal: i64,
        limit: u16,
    ) -> Result<SnapshotProjection<crate::InvocationProjection>, StoreError> {
        self.project_snapshot(|conn| {
            crate::invocation_projection::get_invocation_conn(
                conn,
                invocation_id,
                project_id,
                allowed_projects,
                after_attempt_ordinal,
                limit,
            )
        })
    }

    /// Lit réglages et watermark dans une seule transaction lectrice.
    ///
    /// # Errors
    /// Retourne les erreurs de lecture du store.
    pub fn read_settings_snapshot(
        &self,
        scope_kind: SettingsScopeKind,
        scope_id: &str,
    ) -> Result<SnapshotProjection<SettingsRecord>, StoreError> {
        let now_ms = self.config.clock.now_ms();
        self.project_snapshot(|conn| read_settings_conn(conn, now_ms, scope_kind, scope_id))
    }

    /// Lit résumé de politique et watermark dans une seule transaction lectrice.
    ///
    /// # Errors
    /// Retourne les erreurs de lecture du store.
    pub fn read_policy_summary_snapshot(
        &self,
        project_id: Option<ProjectId>,
    ) -> Result<SnapshotProjection<PolicySummary>, StoreError> {
        self.project_snapshot(|conn| {
            let now = self.config.clock.now_ms();
            let mut summary = read_policy_summary_conn(conn, project_id)?;
            summary.provider_probe_mandates =
                crate::provider_probe_mandates::read_visible(conn, project_id, now)?;
            Ok(summary)
        })
    }

    /// Lit récupération et watermark dans une seule transaction lectrice.
    ///
    /// # Errors
    /// Retourne les erreurs de lecture du store.
    pub fn inspect_recovery_snapshot(
        &self,
    ) -> Result<SnapshotProjection<RecoveryReport>, StoreError> {
        self.project_snapshot(|conn| inspect_recovery_conn(conn, &self.config))
    }
    /// Liste tous les projets persistés (`ListProjects`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture.
    pub fn list_projects(&self) -> Result<Vec<ProjectRecord>, StoreError> {
        self.read_snapshot(|conn, _ctx| list_projects_conn(conn))
    }

    /// Lit un projet par identifiant (`GetProject`).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si absent ou une erreur de lecture.
    pub fn get_project(&self, project_id: ProjectId) -> Result<ProjectRecord, StoreError> {
        self.read_snapshot(|conn, _ctx| get_project_conn(conn, project_id))
    }

    /// Lit les paramètres typés d'une portée (`ReadSettings`), synthétisant les défauts Q-15/Q-12 si vierge.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture.
    pub fn read_settings(
        &self,
        scope_kind: SettingsScopeKind,
        scope_id: &str,
    ) -> Result<SettingsRecord, StoreError> {
        let now_ms = self.config.clock.now_ms();
        self.read_snapshot(|conn, _ctx| read_settings_conn(conn, now_ms, scope_kind, scope_id))
    }

    /// Lit le résumé agrégé de politique d'isolation et de configuration AI-Guard (`ReadPolicySummary`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture.
    pub fn read_policy_summary(
        &self,
        project_id: Option<ProjectId>,
    ) -> Result<PolicySummary, StoreError> {
        self.read_policy_summary_snapshot(project_id)
            .map(|snapshot| snapshot.value)
    }

    /// Lit une configuration AI-Guard par identifiant (`"default"`, etc.).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture.
    pub fn read_guard_config(
        &self,
        config_id: &str,
    ) -> Result<Option<GuardConfigRecord>, StoreError> {
        self.read_snapshot(|conn, _ctx| read_guard_config_conn(conn, config_id))
    }

    /// Lit l'état courant de suspension/révocation d'un sujet typé.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture.
    pub fn get_subject_suspension(
        &self,
        kind: SubjectKind,
        subject_id: &str,
        scope_kind: &str,
        scope_id: &str,
    ) -> Result<Option<SubjectSuspensionRecord>, StoreError> {
        self.read_snapshot(|conn, _ctx| {
            read_subject_suspension_conn(conn, kind, subject_id, scope_kind, scope_id)
        })
    }

    /// Lit l'époque partagée de gouvernance/révocation et tout blocage actif pour `subject_keys`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture `SQLite`.
    pub fn read_broker_governance_state(
        &self,
        subject_keys: &[String],
        project_id: Option<ProjectId>,
    ) -> Result<BrokerGovernanceState, StoreError> {
        self.read_snapshot(|conn, _ctx| {
            read_broker_governance_state_conn(conn, subject_keys, project_id)
        })
    }

    /// Enregistre atomiquement une suspension, reprise ou révocation initiée par un courtier.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la clé sujet est invalide, si une révocation tente d'être levée
    /// ou si l'écriture `SQLite` échoue.
    pub fn record_broker_subject_governance(
        &self,
        actor_id: &str,
        canonical_key: &str,
        project_id: Option<ProjectId>,
        status: SubjectStatus,
        reason: &str,
    ) -> Result<Revision, StoreError> {
        let id_gen = Arc::clone(&self.config.id_generator);
        let actor_owned = actor_id.to_owned();
        let key_owned = canonical_key.to_owned();
        let reason_owned = reason.to_owned();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                record_broker_subject_governance_tx(
                    tx,
                    id_gen.as_ref(),
                    now_ms,
                    &actor_owned,
                    &key_owned,
                    project_id,
                    status,
                    &reason_owned,
                )
            })
    }

    /// Retourne les métadonnées d'une référence secrète opaque (`GetSecretReferenceStatus`, zéro octet secret).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si absente ou une erreur de lecture.
    pub fn get_secret_reference_status(
        &self,
        secret_ref_id: &str,
    ) -> Result<SecretReferenceStatus, StoreError> {
        self.read_snapshot(|conn, _ctx| get_secret_reference_status_conn(conn, secret_ref_id))
    }

    /// Liste les références secrètes enregistrées (métadonnées uniquement, zéro octet secret).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture.
    pub fn list_secret_references(
        &self,
        namespace: Option<&str>,
    ) -> Result<Vec<SecretReferenceStatus>, StoreError> {
        self.read_snapshot(|conn, _ctx| list_secret_references_conn(conn, namespace))
    }

    /// Marque une référence révoquée comme effectivement purgée du coffre local et résout l'alerte
    /// éventuelle `secret-purge-pending:<id>` (`AUD-UNL-016`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn mark_secret_reference_purged(&self, secret_ref_id: &str) -> Result<(), StoreError> {
        let id = secret_ref_id.to_owned();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                crate::policies_secrets::tx_mark_secret_reference_purged(tx, now_ms, &id)
            })
    }

    /// Marque une référence révoquée comme en attente de purge locale suite à un échec trousseau,
    /// met éventuellement à jour le `result_ref` du reçu pour idempotence (`AUD-UNL-016`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn mark_secret_reference_purge_failed(
        &self,
        secret_ref_id: &str,
        diagnostic: &str,
        update_receipt_for: Option<(ActorId, CommandId, Option<String>)>,
    ) -> Result<(), StoreError> {
        let id = secret_ref_id.to_owned();
        let diag = diagnostic.to_owned();
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                let receipt_tuple = update_receipt_for
                    .as_ref()
                    .map(|(a, c, r)| (a, *c, r.as_deref()));
                crate::policies_secrets::tx_mark_secret_reference_purge_failed(
                    tx,
                    now_ms,
                    &id,
                    &diag,
                    receipt_tuple,
                )
            })
    }

    /// Liste les références secrètes dont la purge du coffre OS reste à rejouer au démarrage (`AUD-UNL-016`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture `SQLite`.
    pub fn list_pending_secret_purges(
        &self,
    ) -> Result<Vec<(String, unleash_domain::SecretRef, Option<ProjectId>)>, StoreError> {
        self.read_snapshot(|conn, _ctx| {
            crate::policies_secrets::list_pending_secret_purges_conn(conn)
        })
    }

    /// Enregistre ou met à jour une alerte durable dans `alerts`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL ou de contrainte.
    pub fn record_alert(&self, spec: NewAlertSpec) -> Result<AlertRecord, StoreError> {
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                record_alert_tx(tx, now_ms, &spec)
            })
    }

    /// Liste les alertes selon filtre, en remontant les alertes bloquantes actives si demandé (`ListAlerts`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture.
    pub fn list_alerts(&self, filter: &ListAlertsFilter) -> Result<Vec<AlertRecord>, StoreError> {
        self.read_snapshot(|conn, _ctx| list_alerts_conn(conn, filter))
    }

    /// Enregistre une tentative de dispatch d'action dans `action_dispatches`.
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si l'action n'existe pas ou une erreur SQL.
    pub fn record_action_dispatch(&self, input: ActionDispatchInput) -> Result<(), StoreError> {
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, now_ms| {
                record_action_dispatch_tx(tx, now_ms, &input)
            })
    }

    /// Classe en `outcome_unknown` (sans retry automatique) les actions laissées `dispatching`/`in_flight`
    /// sous une époque antérieure après redémarrage dans la même lignée.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL.
    pub fn reconcile_recovered_actions_after_restart(&self) -> Result<Vec<ActionId>, StoreError> {
        self.writer
            .submit_immediate_blocking(WriteCriticality::Critical, false, |tx, now_ms| {
                reconcile_recovered_actions_after_restart_tx(tx, now_ms)
            })
    }

    /// Inspecte l'inventaire et l'état de récupération complet (`InspectRecovery`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture.
    pub fn inspect_recovery(&self) -> Result<RecoveryReport, StoreError> {
        self.read_snapshot(|conn, _ctx| inspect_recovery_conn(conn, &self.config))
    }

    /// Inspecte l'état de récupération hors-ligne, y compris quand la base source est corrompue (`0600` manifest).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture du manifeste privé échoue.
    pub fn inspect_recovery_offline(config: &StoreConfig) -> Result<RecoveryReport, StoreError> {
        inspect_recovery_offline_cfg(config)
    }

    /// Recherche un reçu `RestoreBackup` par `(actor_id, command_id)` via manifeste privé `0600`
    /// avant bascule ou `restore_manifest_records` après bascule.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si le manifeste ou la base est illisible de manière inattendue.
    pub fn lookup_restore_receipt(
        config: &StoreConfig,
        actor_id: &str,
        command_id: CommandId,
    ) -> Result<Option<MaintenanceRestoreManifest>, StoreError> {
        lookup_restore_receipt_cfg(config, actor_id, command_id)
    }

    /// Attribue une classe de rétention Q-12 et un éventuel verrou `keep_by_policy` à un objet live.
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si l'objet est absent ou une erreur SQL.
    pub fn tag_object_retention(
        &self,
        object_hash: Sha256Digest,
        retention_class: RetentionClass,
        keep_by_policy: bool,
        project_id: Option<ProjectId>,
    ) -> Result<(), StoreError> {
        let hash_s = object_hash.as_prefixed_str();
        let cls_s = retention_class.as_str().to_owned();
        let keep_i = i64::from(keep_by_policy);
        let proj_s = project_id.map(|p| p.to_string());
        self.writer
            .submit_immediate_blocking(WriteCriticality::Normal, false, move |tx, _now| {
                let updated = tx
                    .execute(
                        "UPDATE object_records
                         SET retention_class = ?1, keep_by_policy = ?2, project_id = COALESCE(?3, project_id)
                         WHERE object_hash = ?4",
                        rusqlite::params![cls_s, keep_i, proj_s, hash_s],
                    )
                    .map_err(StoreError::from_rusqlite)?;
                if updated == 0 {
                    return Err(StoreError::NotFound(format!("object {hash_s}")));
                }
                Ok(())
            })
    }

    /// Exécute une purge complète sous politique de rétention Q-12 (`unleash.retention.default.v1`),
    /// respecte les préavis >= 24 h et les protections actives, journalise dans `retention_purges`
    /// puis exécute `PRAGMA wal_checkpoint(TRUNCATE)`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur SQL ou I/O.
    pub fn execute_retention_purge(
        &self,
        req: RetentionPurgeRequest,
    ) -> Result<RetentionPurgeReport, StoreError> {
        check_injected_fault(
            self.config.fault_injector.as_ref(),
            FaultTarget::Maintenance,
        )?;
        let cfg = self.config.clone();
        let mut report = self.writer.submit_immediate_blocking(
            WriteCriticality::Critical,
            false,
            move |tx, now_ms| tx_execute_retention_purge(tx, &cfg, now_ms, None, None, &req),
        )?;
        if !report.suspended_clock_uncertain {
            let (truncated, bytes) =
                finish_retention_purge(&self.config, &self.writer, &report.purge_id)?;
            report.wal_checkpoint_truncated = truncated;
            report.wal_bytes_after = bytes;
        }
        Ok(report)
    }
}

fn finish_retention_purge(
    config: &StoreConfig,
    writer: &StoreWriterHandle,
    purge_id: &str,
) -> Result<(bool, u64), StoreError> {
    let reason = format!("retention_q12:{purge_id}");
    let intents = writer.submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _| {
        let mut statement = tx.prepare("SELECT delete_operation_id, object_hash, object_generation, relative_path, state
            FROM object_deletions WHERE reason = ?1 AND state IN ('prepared', 'unlinked') ORDER BY delete_operation_id")
            .map_err(StoreError::from_rusqlite)?;
        let rows = statement.query_map([reason], |row| Ok((
            row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?, row.get::<_, String>(4)?,
        ))).map_err(StoreError::from_rusqlite)?;
        let mut intents = Vec::new();
        for row in rows {
            let (operation, hash, generation, path, state) = row.map_err(StoreError::from_rusqlite)?;
            intents.push(DeletionIntent { delete_operation_id: operation, object_hash: hash.parse()?,
                object_generation: generation, relative_path: path, state });
        }
        Ok(intents)
    })?;
    for intent in intents {
        execute_unlink_and_finalize_deletion(
            config,
            writer,
            &intent,
            config.cutpoints.as_ref(),
            true,
        )?;
    }
    let id = purge_id.to_owned();
    let incomplete: i64 = writer.submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _| {
        tx.query_row("SELECT COUNT(*) FROM object_deletions d JOIN object_records o ON o.object_hash = d.object_hash
             WHERE d.reason = ?1 AND (d.state != 'completed' OR (o.object_generation = d.object_generation AND o.state != 'tombstone'))",
             [format!("retention_q12:{id}")], |row| row.get(0)).map_err(StoreError::from_rusqlite)
    })?;
    if incomplete != 0 {
        return Err(StoreError::StorageCorrupt(
            "retention deletion remains incomplete or quarantined".to_owned(),
        ));
    }
    check_injected_fault(config.fault_injector.as_ref(), FaultTarget::Maintenance)?;
    let before = writer.telemetry().truncate_checkpoints;
    let initial = writer.maintenance_tick(true)?;
    if initial.truncate_checkpoints <= before || initial.wal_bytes != 0 {
        return Err(StoreError::StorageUnavailable(
            "retention checkpoint remains blocked".to_owned(),
        ));
    }
    let id = purge_id.to_owned();
    writer.submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _| {
        tx.execute(
            "UPDATE retention_purges SET wal_checkpoint_truncated = 1 WHERE purge_id = ?1",
            [id],
        )
        .map_err(StoreError::from_rusqlite)?;
        Ok(())
    })?;
    let final_checkpoint = writer.maintenance_tick(true);
    match final_checkpoint {
        Ok(result)
            if result.truncate_checkpoints > initial.truncate_checkpoints
                && result.wal_bytes == 0 =>
        {
            Ok((true, 0))
        }
        result => {
            let id = purge_id.to_owned();
            writer.submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _| {
                tx.execute(
                    "UPDATE retention_purges SET wal_checkpoint_truncated = 0 WHERE purge_id = ?1",
                    [id],
                )
                .map_err(StoreError::from_rusqlite)?;
                Ok(())
            })?;
            match result {
                Err(error) => Err(error),
                Ok(_) => Err(StoreError::StorageUnavailable(
                    "retention final checkpoint remains blocked".to_owned(),
                )),
            }
        }
    }
}

fn finish_receipt_retention_purges(
    config: &StoreConfig,
    writer: &StoreWriterHandle,
    receipt_id: unleash_domain::ReceiptId,
) -> Result<(), StoreError> {
    let ids =
        writer.submit_immediate_blocking(WriteCriticality::Critical, false, move |tx, _| {
            let mut statement = tx
                .prepare("SELECT purge_id FROM retention_purges WHERE command_receipt_id = ?1")
                .map_err(StoreError::from_rusqlite)?;
            let rows = statement
                .query_map([receipt_id.to_string()], |row| row.get::<_, String>(0))
                .map_err(StoreError::from_rusqlite)?;
            rows.map(|row| row.map_err(StoreError::from_rusqlite))
                .collect::<Result<Vec<_>, _>>()
        })?;
    for id in ids {
        finish_retention_purge(config, writer, &id)?;
    }
    Ok(())
}

fn next_backup_event_revision_tx(
    tx: &Transaction<'_>,
    aggregate_id: Uuid,
) -> Result<Revision, StoreError> {
    let cur_max: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(aggregate_revision), 0)
             FROM events
             WHERE aggregate_type = 'backup_job' AND aggregate_id = ?1",
            [aggregate_id.to_string()],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    let next = u64::try_from(cur_max).unwrap_or(0).saturating_add(1);
    Ok(Revision::new(next))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Insertion atomique d'un événement planifié backup_job respectant les contraintes STRICT"
)]
fn insert_scheduled_backup_event_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    event_id: Uuid,
    aggregate_id: Uuid,
    aggregate_revision: Revision,
    event_type: &str,
    causation_id: &str,
    payload: serde_json::Map<String, serde_json::Value>,
    now_ms: TimestampMs,
) -> Result<EventEnvelope, StoreError> {
    let actor_ref = format!("uid:{}", daemon.owner_uid);
    let payload_json = serde_json::to_string(&payload)?;
    let payload_hash = canonical_sha256(&payload)?;
    tx.execute(
        "INSERT INTO events
         (event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
          event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms, recorded_at_ms,
          payload_json, payload_state, payload_hash, sensitivity, command_actor_id, command_id,
          causation_kind, causation_id, causation_receipt_id, correlation_id)
         VALUES (?1, ?2, 'backup_job', ?3, ?4, 0, ?5, 1, NULL, ?6, ?6, ?7, ?7,
                 ?8, 'full', ?9, 'public', NULL, NULL, 'timer', ?10, NULL, ?11)",
        rusqlite::params![
            event_id.to_string(),
            daemon.stream_id.to_string(),
            aggregate_id.to_string(),
            i64::try_from(aggregate_revision.as_u64()).unwrap_or(1),
            event_type,
            actor_ref,
            now_ms.as_i64(),
            payload_json,
            payload_hash.as_prefixed_str(),
            causation_id,
            event_id.to_string(),
        ],
    )
    .map_err(StoreError::from_rusqlite)?;
    let sequence = Sequence::new(u64::try_from(tx.last_insert_rowid()).unwrap_or(1));
    let timestamp = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms.as_i64())
        .unwrap_or(chrono::DateTime::UNIX_EPOCH);
    Ok(EventEnvelope {
        event_id,
        stream_id: daemon.stream_id,
        sequence,
        event_type: event_type.to_owned(),
        schema_version: 1,
        occurred_at: timestamp,
        recorded_at: timestamp,
        project_id: None,
        aggregate_id,
        aggregate_revision,
        actor_ref,
        correlation_id: event_id,
        causation: EventCausation {
            kind: EventCausationKind::Timer,
            id: causation_id.to_owned(),
        },
        command_id: None,
        payload_hash,
        payload,
        sensitivity: Sensitivity::Public,
    })
}

fn scheduled_plan_conn(
    conn: &Connection,
    now_ms: TimestampMs,
) -> Result<ScheduledBackupPlan, StoreError> {
    let daemon = read_daemon_state_conn(conn)?;
    let genesis_ms: i64 = conn
        .query_row(
            // Un recul temporaire de l'heure à la réouverture ne déplace pas l'origine.
            "SELECT COALESCE((SELECT qualified_at_ms FROM store_runtime_manifests
                              ORDER BY manifest_seq LIMIT 1), ?1)",
            [daemon.started_at_ms.as_i64()],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    let last_scheduled_opt: Option<i64> = conn
        .query_row(
            "SELECT MAX(created_at_ms)
             FROM backup_jobs
             WHERE retention_tier IN ('daily', 'weekly') AND state = 'complete'",
            [],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    let last_weekly_opt: Option<i64> = conn
        .query_row(
            "SELECT MAX(created_at_ms)
             FROM backup_jobs
             WHERE retention_tier = 'weekly' AND state = 'complete'",
            [],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;

    let daily_anchor = last_scheduled_opt.unwrap_or(genesis_ms);
    let weekly_anchor = last_weekly_opt.unwrap_or(genesis_ms);
    let daily_due_at_ms = daily_anchor.saturating_add(DAILY_BACKUP_INTERVAL_MS);
    let weekly_due_at_ms = weekly_anchor.saturating_add(WEEKLY_BACKUP_INTERVAL_MS);
    let next_due_at_ms = daily_due_at_ms.min(weekly_due_at_ms);

    let (due_tier, due_at_ms) = if now_ms.as_i64() >= weekly_due_at_ms {
        (Some(BackupRetentionTier::Weekly), weekly_due_at_ms)
    } else if now_ms.as_i64() >= daily_due_at_ms {
        (Some(BackupRetentionTier::Daily), daily_due_at_ms)
    } else {
        (None, next_due_at_ms)
    };

    let deferral = if due_tier.is_some() {
        detect_scheduled_backup_deferral_conn(conn, daemon.mode)?
    } else {
        None
    };

    Ok(ScheduledBackupPlan {
        daemon_mode: daemon.mode,
        now_ms,
        due_tier,
        due_at_ms,
        daily_due_at_ms,
        weekly_due_at_ms,
        next_due_at_ms,
        deferral,
    })
}

fn detect_scheduled_backup_deferral_conn(
    conn: &Connection,
    daemon_mode: DaemonMode,
) -> Result<Option<ScheduledBackupDeferralReason>, StoreError> {
    let active_restore: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM restore_requests
             WHERE state IN ('requested', 'neutralizing', 'capsule_ready')",
            [],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    let frozen_global: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM recovery_scope_freezes
             WHERE state = 'frozen' AND global_freeze = 1",
            [],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    let active_pins: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM object_pins
             WHERE pin_kind = 'backup_barrier' AND state IN ('held', 'reconciling')",
            [],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    let active_jobs: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM backup_jobs
             WHERE state IN ('preparing', 'copying', 'verifying')",
            [],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    let deleting_objs: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM object_records WHERE state = 'deleting'",
            [],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;

    if active_restore > 0
        || frozen_global > 0
        || active_pins > 0
        || active_jobs > 0
        || deleting_objs > 0
    {
        Ok(Some(ScheduledBackupDeferralReason::ActiveRestoreBarrier))
    } else if daemon_mode == DaemonMode::ReadOnlyRecovery {
        Ok(Some(ScheduledBackupDeferralReason::ReadOnlyRecovery))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod w1d_store_tests {
    use super::*;
    use unleash_testkit::local_test_dir;

    #[test]
    fn open_refuses_simulated_network_mount_before_creating_dirs_or_db() {
        let holder = local_test_dir("store-net-mount").unwrap();
        let target_root = holder.path().join("network-data-root");
        let cfg = StoreConfig::new(&target_root);
        let net = SimulatedStoreMountQualifier::network("nfs4", "/mnt/nfs");

        let failure = UnleashStore::open_classified_with_mount_qualifier(cfg, &net).unwrap_err();
        assert_eq!(failure.stage, StoreOpenStage::ReadOnlyPreflight);
        assert!(matches!(failure.error, StoreError::InvalidArgument { .. }));
        assert!(
            !target_root.exists(),
            "Aucun répertoire ou DB ne doit être créé sur montage réseau refusé"
        );

        let local = SimulatedStoreMountQualifier::local("ext4", holder.path());
        let store = UnleashStore::open_with_mount_qualifier(StoreConfig::new(&target_root), &local)
            .unwrap();
        assert!(target_root.join("unleash-authority.db").exists());
        store.shutdown().unwrap();

        let reopened =
            UnleashStore::open_with_mount_qualifier(StoreConfig::new(&target_root), &local)
                .unwrap();
        reopened.shutdown().unwrap();
    }
}
