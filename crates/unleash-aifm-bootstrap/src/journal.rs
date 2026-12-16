// SPDX-License-Identifier: Apache-2.0
//! Persistance privée verrouillée (`flock` + `0600` + écriture atomique) des journaux AIFM (`ADR-24`).
//!
//! Chaque journal (`state_file_path` pour bootstrap/claim/start et `<state>.review.json` pour la
//! soumission de revue) est protégé par un fichier verrou exclusif non bloquant (`O_NOFOLLOW`, UID
//! effectif, `nlink == 1`) et relu uniquement après contrôle `fstat` avant allocation mémoire.

use std::ffi::OsString;
use std::fs::{DirBuilder, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::{Deserialize, Serialize};
use unleash_platform::{assert_not_under_claude, write_private_file_atomic};
use unleash_protocol::from_json_str_strict;
use uuid::Uuid;

use crate::bootstrap::{MaterializedWorkflowBundleV1, PinnedWorkflowBinding};
use crate::error::BootstrapError;
use crate::v2::{MAX_BATCH_REPORT_REQUEST_BYTES, WorkerBatchReportRequest};
use crate::wire::{
    AppliedWorkflowReport, MissionKind, WorkerModelPolicy, WorkerReviewContext,
    WorkerReviewReportReceipt, WorkerReviewReportRequest, prefixed_sha256,
    validate_report_markdown,
};
use crate::wire_v2::{
    CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL, ToolExecutionOutcome, validate_idempotency_key,
};

/// Version de schéma du fichier d'état de reprise `0600` bootstrap/claim/start.
pub(crate) const SCHEMA_BOOTSTRAP_STATE_V1: &str = "unleash.aifm-bootstrap-state.v1";

/// Version de schéma du journal de soumission et réconciliation de revue `0600`.
pub(crate) const SCHEMA_REVIEW_JOURNAL_V1: &str = "unleash.aifm-review-journal.v1";

/// Version de schéma du journal privé `0600` de checkpoint suspendu (`GuardPort v1.1`).
pub(crate) const SCHEMA_CHECKPOINT_JOURNAL_V2: &str = "unleash.aifm-checkpoint-journal.v2";

/// Version de schéma du journal privé `0600` de reprise/dispatch unique Tool Proxy `C15`.
pub(crate) const SCHEMA_RESUME_JOURNAL_V2: &str = "unleash.aifm-resume-journal.v2";

/// Version de schéma de l'enveloppe privée `0600` de soumission exacte `/batch-report` (`ASTRA-030`).
pub(crate) const SCHEMA_BATCH_REPORT_ENVELOPE_V2: &str = "unleash.aifm-batch-report-envelope.v2";

/// Taille maximale des fichiers d'état et de journal `0600` (`256 KiB` pour inclure `task` et `report_markdown`).
pub(crate) const MAX_STATE_FILE_BYTES: usize = 256 * 1024;

/// Taille maximale d'une enveloppe privée `/batch-report` encodée en base64 (couvre 2 Mio + métadonnées, `ASTRA-030`).
pub(crate) const MAX_BATCH_REPORT_ENVELOPE_BYTES: usize =
    (MAX_BATCH_REPORT_REQUEST_BYTES * 4 / 3) + 32 * 1024;

/// Étape durcie du journal bootstrap / `claim-start` (`state_file_path`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapStage {
    /// Acquittement préparé ou envoyé ; confirmation non encore persistée localement.
    AckDispatched,
    /// Acquittement `WORKER_DECLARATION_RECORDED` confirmé, `0` départ métier engagé.
    AckConfirmed,
    /// Réclamation atomique `/claim-start` engagée ; tout redémarrage implicite interdit.
    Claiming,
    /// Démarrage métier (`AssignMission` + `CreateRun` + `StartRun`) engagé après `emit_once`.
    Starting,
    /// Démarrage métier terminé et observé sur `unleashd`.
    Finished,
}

impl BootstrapStage {
    /// Libellé stable exposé dans [`BootstrapError::UncertainStartState`].
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AckDispatched => "ack_dispatched",
            Self::AckConfirmed => "ack_confirmed",
            Self::Claiming => "claiming",
            Self::Starting => "starting",
            Self::Finished => "finished",
        }
    }
}

/// Étape durcie du journal de revue (`reviewing -> ready -> submitting -> finished`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStage {
    /// Contexte approuvé persisté avant exécution locale ; une interruption interdit toute répétition.
    Reviewing,
    /// Rapport de revue produit et validé localement, prêt pour envoi initial.
    Ready,
    /// Soumission `/review-report` engagée ; réconcilier via `/review-report/read` avant tout rejeu.
    Submitting,
    /// Reçu durable `WORKER_REVIEW_RECORDED` vérifié et persisté.
    Finished,
}

impl ReviewStage {
    /// Libellé stable exposé dans [`BootstrapError::UncertainStartState`].
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reviewing => "reviewing",
            Self::Ready => "ready",
            Self::Submitting => "submitting",
            Self::Finished => "finished",
        }
    }
}

/// État persisté dans `state_file_path` (`0600`) pour le bootstrap et le départ at-most-once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersistedBootstrapState {
    pub(crate) schema_version: String,
    pub(crate) mission_id: String,
    pub(crate) attempt_id: String,
    pub(crate) admission_id: String,
    pub(crate) acknowledgement_id: String,
    pub(crate) ack_dispatched: bool,
    pub(crate) ack_confirmed: bool,
    pub(crate) report: Option<AppliedWorkflowReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) stage: Option<BootstrapStage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tenant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) policy_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) claim_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pinned_workflow: Option<PinnedWorkflowBinding>,
    #[serde(default)]
    pub(crate) local_run_started: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mission_kind: Option<MissionKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) manifest_is_v2: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) manifest_allow_external: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) manifest_model_policy: Option<WorkerModelPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) manifest_egress_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) materialized_bundle: Option<Box<MaterializedWorkflowBundleV1>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) data_workspace_id: Option<String>,
}

impl PersistedBootstrapState {
    /// Calcule l'étape effective sans affaiblir les étapes postérieures à `AckConfirmed`, tout en
    /// conservant la rétrocompatibilité avec un basculement de test sur `ack_confirmed = false`.
    pub(crate) const fn effective_stage(&self) -> BootstrapStage {
        if let Some(stage) = self.stage
            && matches!(
                stage,
                BootstrapStage::Claiming | BootstrapStage::Starting | BootstrapStage::Finished
            )
        {
            return stage;
        }
        if self.ack_confirmed {
            BootstrapStage::AckConfirmed
        } else {
            BootstrapStage::AckDispatched
        }
    }
}

/// État persisté dans le journal privé de revue (`0600`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersistedReviewState {
    pub(crate) schema_version: String,
    pub(crate) binding_key: String,
    pub(crate) stage: ReviewStage,
    pub(crate) context: WorkerReviewContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) request: Option<WorkerReviewReportRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) receipt: Option<WorkerReviewReportReceipt>,
}

/// Étape durcie du journal privé de checkpoint (`Pod 1` -> `Pod 2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointJournalStage {
    /// Checkpoint `WAITING_HUMAN_APPROVAL` sauvegardé ; arrêt propre du Pod 1 effectué.
    WaitingHumanApproval,
}

/// État persisté dans `<state>.checkpoint.json` (`0600`) lors de la suspension `Pod 1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersistedCheckpointState {
    pub(crate) schema_version: String,
    pub(crate) stage: CheckpointJournalStage,
    pub(crate) mission_id: String,
    pub(crate) attempt_id: String,
    pub(crate) mission_kind: MissionKind,
    pub(crate) checkpoint_id: String,
    pub(crate) state: String,
    pub(crate) approval_request_id: String,
    pub(crate) action_id: String,
    pub(crate) previous_evaluation_id: String,
    pub(crate) action_canonical_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) guard_approval_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) approval_expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) connector_id: Option<String>,
    pub(crate) step_id: String,
    pub(crate) checkpoint_digest: String,
    pub(crate) pod_release_requested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_event_sequence: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tenant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) data_workspace_id: Option<String>,
}

/// Étape durcie du journal privé de reprise (`Pod 2`, `<state>.resume.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeDispatchStage {
    /// Émission unique vers Tool Proxy `C15` engagée ; toute interruption empêche tout rejeu.
    Dispatching,
    /// Issue de transport incertaine après envoi (`OutcomeUnknown` / `UNKNOWN`), aucun rejeu automatique.
    Unknown,
    /// Exécution approuvée confirmée et observée côté Tool Proxy `C15`.
    Executed,
    /// Effet explicitement non exécuté (`NOT_EXECUTED`) côté Tool Proxy `C15`.
    NotExecuted,
    /// Décision `APPROVAL_DENIED_OR_REVOKED` ou `MISSION_REVOKED` appliquée avec `0` effet externe.
    DeniedOrRevoked,
}

impl ResumeDispatchStage {
    /// Libellé stable exposé dans [`BootstrapError::UncertainStartState`].
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dispatching => "dispatching",
            Self::Unknown => "unknown",
            Self::Executed => "executed",
            Self::NotExecuted => "not_executed",
            Self::DeniedOrRevoked => "denied_or_revoked",
        }
    }
}

/// État persisté dans `<state>.resume.json` (`0600`) avant/après dispatch Tool Proxy `C15`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersistedResumeDispatchState {
    pub(crate) schema_version: String,
    pub(crate) mission_id: String,
    pub(crate) attempt_id: String,
    pub(crate) pod_uid: String,
    pub(crate) checkpoint_digest: String,
    pub(crate) stage: ResumeDispatchStage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) terminal_publication: Option<(String, crate::wire_v2::WorkerEventRequest)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) approval_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) approval_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) previous_evaluation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) action_canonical_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) connector_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tool_proxy_execution_nonce: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tool_proxy_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) outcome: Option<ToolExecutionOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) execution_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) replayed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reconcilable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rejection_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tenant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) data_workspace_id: Option<String>,
}

/// Verrou exclusif `flock` porté par un fichier compagnon `0600` (`<state>.lock`).
pub(crate) struct JournalLock {
    file: File,
}

#[cfg(unix)]
impl Drop for JournalLock {
    fn drop(&mut self) {
        // Libère explicitement le verrou `flock` sur la description de fichier ouverte avant
        // `close(2)`, afin qu'un descripteur dupliqué transitoirement par un `fork()` concurrent
        // (avant `execve()`/`O_CLOEXEC`) ne retienne jamais le verrou après le drop.
        let _ = rustix::fs::flock(&self.file, rustix::fs::FlockOperation::Unlock);
    }
}

impl JournalLock {
    /// Acquiert de manière non bloquante un verrou exclusif `flock` sur `<path>.lock`.
    #[cfg(unix)]
    pub(crate) fn acquire(state_path: &Path) -> Result<Self, BootstrapError> {
        use rustix::fs::{FlockOperation, Mode, OFlags, flock, fstat, openat};
        use rustix::io::Errno;

        assert_not_under_claude(state_path)?;
        let lock_path = lock_path_for(state_path)?;
        assert_not_under_claude(&lock_path)?;

        let parent = lock_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| BootstrapError::StatePersistence {
                path: lock_path.display().to_string(),
                reason: String::from("fichier de verrouillage sans répertoire parent"),
            })?;
        let lock_name = lock_path
            .file_name()
            .ok_or_else(|| BootstrapError::StatePersistence {
                path: lock_path.display().to_string(),
                reason: String::from("fichier de verrouillage sans nom de fichier"),
            })?;

        let expected_uid = unleash_platform::effective_uid();
        let dir_fd = open_verified_lock_dir(parent, &lock_path, expected_uid)?;

        let lock_fd = openat(
            &dir_fd,
            lock_name,
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(|err| BootstrapError::StatePersistence {
            path: lock_path.display().to_string(),
            reason: format!(
                "ouverture O_NOFOLLOW du verrou impossible : {}",
                std::io::Error::from(err)
            ),
        })?;
        let lock_stat = fstat(&lock_fd).map_err(|err| BootstrapError::StatePersistence {
            path: lock_path.display().to_string(),
            reason: format!(
                "fstat du fichier verrou impossible : {}",
                std::io::Error::from(err)
            ),
        })?;
        verify_lock_file_stat(&lock_stat, &lock_path, expected_uid)?;

        flock(&lock_fd, FlockOperation::NonBlockingLockExclusive).map_err(|errno| {
            let reason = if errno == Errno::WOULDBLOCK {
                String::from("journal déjà verrouillé exclusivement par un autre processus worker")
            } else {
                format!(
                    "verrouillage flock du journal impossible : {}",
                    std::io::Error::from(errno)
                )
            };
            BootstrapError::StatePersistence {
                path: lock_path.display().to_string(),
                reason,
            }
        })?;

        Ok(Self {
            file: File::from(lock_fd),
        })
    }

    #[cfg(not(unix))]
    pub(crate) fn acquire(state_path: &Path) -> Result<Self, BootstrapError> {
        Err(BootstrapError::StatePersistence {
            path: state_path.display().to_string(),
            reason: String::from("verrouillage POSIX flock non pris en charge hors Unix"),
        })
    }
}

#[cfg(unix)]
fn open_verified_lock_dir(
    parent: &Path,
    lock_path: &Path,
    expected_uid: u32,
) -> Result<rustix::fd::OwnedFd, BootstrapError> {
    use std::os::unix::fs::DirBuilderExt as _;

    use rustix::fs::{FileType, Mode, OFlags, fstat, open};

    if !parent.exists() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|err| BootstrapError::StatePersistence {
                path: lock_path.display().to_string(),
                reason: format!("création du répertoire de verrouillage impossible : {err}"),
            })?;
    }
    let dir_fd = open(
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| BootstrapError::StatePersistence {
        path: lock_path.display().to_string(),
        reason: format!(
            "ouverture répertoire de verrouillage impossible : {}",
            std::io::Error::from(err)
        ),
    })?;
    let dir_stat = fstat(&dir_fd).map_err(|err| BootstrapError::StatePersistence {
        path: lock_path.display().to_string(),
        reason: format!(
            "fstat répertoire de verrouillage impossible : {}",
            std::io::Error::from(err)
        ),
    })?;
    if FileType::from_raw_mode(dir_stat.st_mode) != FileType::Directory
        || dir_stat.st_uid != expected_uid
    {
        return Err(BootstrapError::StatePersistence {
            path: lock_path.display().to_string(),
            reason: String::from("répertoire du journal invalide ou non propriétaire"),
        });
    }
    Ok(dir_fd)
}

#[cfg(unix)]
fn verify_lock_file_stat(
    lock_stat: &rustix::fs::Stat,
    lock_path: &Path,
    expected_uid: u32,
) -> Result<(), BootstrapError> {
    if rustix::fs::FileType::from_raw_mode(lock_stat.st_mode) != rustix::fs::FileType::RegularFile
        || lock_stat.st_uid != expected_uid
        || lock_stat.st_nlink != 1
        || (raw_mode_to_u32(lock_stat.st_mode) & 0o077) != 0
    {
        return Err(BootstrapError::StatePersistence {
            path: lock_path.display().to_string(),
            reason: String::from(
                "fichier verrou non privé, lien matériel ou type invalide (0600 attendu)",
            ),
        });
    }
    Ok(())
}

pub(crate) async fn acquire_lock_blocking(path: &Path) -> Result<JournalLock, BootstrapError> {
    let owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || JournalLock::acquire(&owned))
        .await
        .map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("tâche de verrouillage interrompue : {err}"),
        })?
}

/// Dérive le chemin par défaut d'un journal compagnon (`<state_file_path><suffix>`).
fn derive_companion_journal_path(
    state_path: &Path,
    suffix: &str,
    label: &str,
) -> Result<PathBuf, BootstrapError> {
    assert_not_under_claude(state_path)?;
    let Some(file_name) = state_path.file_name() else {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("state_file_path sans nom de fichier pour dériver le journal {label}"),
        });
    };
    let mut derived = OsString::from(file_name);
    derived.push(suffix);
    let full = match state_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(derived),
        _ => PathBuf::from(derived),
    };
    assert_not_under_claude(&full)?;
    Ok(full)
}

/// Dérive le chemin par défaut du journal de revue (`<state_file_path>.review.json`).
///
/// # Errors
/// Retourne [`BootstrapError::ConfigValidation`] ou [`BootstrapError::Platform`] si le chemin
/// touche `.claude/` ou n'a pas de nom de fichier valide.
pub(crate) fn default_review_journal_path(state_path: &Path) -> Result<PathBuf, BootstrapError> {
    derive_companion_journal_path(state_path, ".review.json", "de revue")
}

/// Dérive le chemin par défaut du journal checkpoint (`<state_file_path>.checkpoint.json`).
pub(crate) fn default_checkpoint_journal_path(
    state_path: &Path,
) -> Result<PathBuf, BootstrapError> {
    derive_companion_journal_path(state_path, ".checkpoint.json", "checkpoint")
}

/// Dérive le chemin par défaut du journal de reprise Pod 2 (`<state_file_path>.resume.json`).
pub(crate) fn default_resume_journal_path(state_path: &Path) -> Result<PathBuf, BootstrapError> {
    derive_companion_journal_path(state_path, ".resume.json", "de reprise")
}

fn lock_path_for(path: &Path) -> Result<PathBuf, BootstrapError> {
    let Some(file_name) = path.file_name() else {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: String::from("chemin de journal sans nom de fichier"),
        });
    };
    let mut lock_name = OsString::from(file_name);
    lock_name.push(".lock");
    Ok(match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(lock_name),
        _ => PathBuf::from(lock_name),
    })
}

pub(crate) fn load_bootstrap_state(
    path: &Path,
    mission_id: Uuid,
    attempt_id: Uuid,
) -> Result<Option<PersistedBootstrapState>, BootstrapError> {
    assert_not_under_claude(path)?;
    let Some(content) = read_verified_private_state_file(path)? else {
        return Ok(None);
    };
    let parsed: PersistedBootstrapState =
        from_json_str_strict(&content).map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("JSON d'état de reprise corrompu : {err}"),
        })?;
    if parsed.schema_version != SCHEMA_BOOTSTRAP_STATE_V1 {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("schema_version inattendu '{}'", parsed.schema_version),
        });
    }
    if parsed.mission_id != mission_id.hyphenated().to_string()
        || parsed.attempt_id != attempt_id.hyphenated().to_string()
    {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: String::from(
                "state_file_path appartient à une autre paire (mission_id, attempt_id)",
            ),
        });
    }
    Ok(Some(parsed))
}

pub(crate) fn save_bootstrap_state(
    path: &Path,
    state: &PersistedBootstrapState,
) -> Result<(), BootstrapError> {
    let serialized =
        serde_json::to_vec_pretty(state).map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("sérialisation state_file_path impossible : {err}"),
        })?;
    if serialized.len() > MAX_STATE_FILE_BYTES {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!(
                "état sérialisé dépasse le plafond de {MAX_STATE_FILE_BYTES} octets ({})",
                serialized.len()
            ),
        });
    }
    write_private_file_atomic(path, &serialized)?;
    Ok(())
}

pub(crate) fn load_review_state(
    path: &Path,
    expected_binding_key: &str,
) -> Result<Option<PersistedReviewState>, BootstrapError> {
    assert_not_under_claude(path)?;
    let Some(content) = read_verified_private_state_file(path)? else {
        return Ok(None);
    };
    let parsed: PersistedReviewState =
        from_json_str_strict(&content).map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("journal de revue JSON corrompu : {err}"),
        })?;
    if parsed.schema_version != SCHEMA_REVIEW_JOURNAL_V1 {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!(
                "schema_version journal de revue inattendu '{}'",
                parsed.schema_version
            ),
        });
    }
    if parsed.binding_key != expected_binding_key {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: String::from(
                "journal de revue appartient à une autre mission/admission/réclamation",
            ),
        });
    }
    parsed.context.validate()?;
    Ok(Some(parsed))
}

pub(crate) fn save_review_state(
    path: &Path,
    state: &PersistedReviewState,
) -> Result<(), BootstrapError> {
    save_private_json_state(path, state, "journal de revue")
}

pub(crate) fn load_checkpoint_state(
    path: &Path,
    mission_id: Uuid,
) -> Result<Option<PersistedCheckpointState>, BootstrapError> {
    assert_not_under_claude(path)?;
    let Some(content) = read_verified_private_state_file(path)? else {
        return Ok(None);
    };
    let parsed: PersistedCheckpointState =
        from_json_str_strict(&content).map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("journal checkpoint JSON corrompu : {err}"),
        })?;
    if parsed.schema_version != SCHEMA_CHECKPOINT_JOURNAL_V2 {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!(
                "schema_version checkpoint inattendu '{}'",
                parsed.schema_version
            ),
        });
    }
    if parsed.mission_id != mission_id.hyphenated().to_string() {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: String::from("journal checkpoint appartient à une autre mission_id"),
        });
    }
    if parsed.state != CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("état checkpoint invalide '{}'", parsed.state),
        });
    }
    Ok(Some(parsed))
}

pub(crate) fn save_checkpoint_state(
    path: &Path,
    state: &PersistedCheckpointState,
) -> Result<(), BootstrapError> {
    save_private_json_state(path, state, "journal checkpoint")
}

pub(crate) fn load_resume_dispatch_state(
    path: &Path,
    mission_id: Uuid,
    attempt_id: Uuid,
) -> Result<Option<PersistedResumeDispatchState>, BootstrapError> {
    assert_not_under_claude(path)?;
    let Some(content) = read_verified_private_state_file(path)? else {
        return Ok(None);
    };
    let parsed: PersistedResumeDispatchState =
        from_json_str_strict(&content).map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("journal de reprise JSON corrompu : {err}"),
        })?;
    if parsed.schema_version != SCHEMA_RESUME_JOURNAL_V2 {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!(
                "schema_version journal de reprise inattendu '{}'",
                parsed.schema_version
            ),
        });
    }
    if parsed.mission_id != mission_id.hyphenated().to_string()
        || parsed.attempt_id != attempt_id.hyphenated().to_string()
    {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: String::from(
                "journal de reprise appartient à une autre paire (mission_id, attempt_id)",
            ),
        });
    }
    Ok(Some(parsed))
}

pub(crate) fn save_resume_dispatch_state(
    path: &Path,
    state: &PersistedResumeDispatchState,
) -> Result<(), BootstrapError> {
    save_private_json_state(path, state, "journal de reprise")
}

/// Enveloppe privée `0600` conservant les octets canoniques exacts et la clé d'idempotence d'un
/// `/batch-report` avant envoi (`ASTRA-030`, supporte jusqu'à 2 Mio de rapport).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersistedPendingBatchReportEnvelope {
    pub(crate) schema_version: String,
    pub(crate) mission_id: String,
    pub(crate) attempt_id: String,
    pub(crate) shard_id: String,
    pub(crate) idempotency_key: String,
    pub(crate) report_sha256: String,
    pub(crate) request_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) effective_resume_after_index: Option<u32>,
    pub(crate) committed_items: usize,
    pub(crate) canonical_request_b64: String,
}

impl PersistedPendingBatchReportEnvelope {
    #[expect(
        clippy::too_many_arguments,
        reason = "Construction explicite de l'enveloppe canonique batch-report avant envoi (ASTRA-030)"
    )]
    pub(crate) fn from_canonical_bytes(
        mission_id: Uuid,
        attempt_id: Uuid,
        shard_id: Uuid,
        idempotency_key: &str,
        report_sha256: &str,
        effective_resume_after_index: Option<u32>,
        committed_items: usize,
        canonical_request_bytes: &[u8],
    ) -> Result<Self, BootstrapError> {
        validate_idempotency_key(idempotency_key)?;
        if canonical_request_bytes.len() > MAX_BATCH_REPORT_REQUEST_BYTES {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "enveloppe batch-report dépasse {MAX_BATCH_REPORT_REQUEST_BYTES} octets ({})",
                    canonical_request_bytes.len()
                ),
            });
        }
        Ok(Self {
            schema_version: String::from(SCHEMA_BATCH_REPORT_ENVELOPE_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            shard_id: shard_id.hyphenated().to_string(),
            idempotency_key: idempotency_key.to_owned(),
            report_sha256: report_sha256.to_owned(),
            request_digest: prefixed_sha256(canonical_request_bytes),
            effective_resume_after_index,
            committed_items,
            canonical_request_b64: BASE64_STANDARD.encode(canonical_request_bytes),
        })
    }
}

pub(crate) fn save_pending_batch_report_envelope(
    path: &Path,
    envelope: &PersistedPendingBatchReportEnvelope,
) -> Result<(), BootstrapError> {
    assert_not_under_claude(path)?;
    save_private_json_state_with_limit(
        path,
        envelope,
        "enveloppe batch-report",
        MAX_BATCH_REPORT_ENVELOPE_BYTES,
    )
}

pub(crate) fn load_pending_batch_report_envelope(
    path: &Path,
    mission_id: Uuid,
    attempt_id: Uuid,
    shard_id: Uuid,
) -> Result<
    Option<(
        PersistedPendingBatchReportEnvelope,
        Vec<u8>,
        WorkerBatchReportRequest,
    )>,
    BootstrapError,
> {
    assert_not_under_claude(path)?;
    let Some(content) =
        read_verified_private_state_file_with_limit(path, MAX_BATCH_REPORT_ENVELOPE_BYTES)?
    else {
        return Ok(None);
    };
    let parsed: PersistedPendingBatchReportEnvelope =
        from_json_str_strict(&content).map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("enveloppe batch-report JSON corrompue : {err}"),
        })?;
    if parsed.schema_version != SCHEMA_BATCH_REPORT_ENVELOPE_V2 {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!(
                "schema_version enveloppe batch-report inattendue '{}'",
                parsed.schema_version
            ),
        });
    }
    if parsed.mission_id != mission_id.hyphenated().to_string()
        || parsed.attempt_id != attempt_id.hyphenated().to_string()
        || parsed.shard_id != shard_id.hyphenated().to_string()
    {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: String::from(
                "enveloppe batch-report appartient à un autre triplet (mission_id, attempt_id, shard_id)",
            ),
        });
    }
    validate_idempotency_key(&parsed.idempotency_key)?;
    let raw_bytes = BASE64_STANDARD
        .decode(parsed.canonical_request_b64.as_bytes())
        .map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("enveloppe batch-report base64 invalide : {err}"),
        })?;
    if raw_bytes.len() > MAX_BATCH_REPORT_REQUEST_BYTES {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!(
                "corps d'enveloppe batch-report dépasse {MAX_BATCH_REPORT_REQUEST_BYTES} octets ({})",
                raw_bytes.len()
            ),
        });
    }
    let computed_req_digest = prefixed_sha256(&raw_bytes);
    if computed_req_digest != parsed.request_digest {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "digest d'enveloppe batch-report altéré : calculé {computed_req_digest}, persisté {}",
                parsed.request_digest
            ),
        });
    }
    let raw_str =
        std::str::from_utf8(&raw_bytes).map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("corps d'enveloppe batch-report non UTF-8 : {err}"),
        })?;
    let req: WorkerBatchReportRequest =
        from_json_str_strict(raw_str).map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("requête batch-report persistée invalide : {err}"),
        })?;
    req.validate()?;
    if req.report_sha256 != parsed.report_sha256
        || req.report.mission_id != parsed.mission_id
        || req.report.attempt_id != parsed.attempt_id
        || req.report.shard_id != parsed.shard_id
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "enveloppe batch-report incohérente avec le rapport canonique persisté",
            ),
        });
    }
    Ok(Some((parsed, raw_bytes, req)))
}

pub(crate) fn remove_pending_batch_report_envelope(path: &Path) -> Result<(), BootstrapError> {
    assert_not_under_claude(path)?;
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(BootstrapError::Io {
            operation: "remove_pending_batch_report_envelope",
            path: path.display().to_string(),
            source,
        }),
    }
}

pub(crate) fn save_private_json_state<T: Serialize>(
    path: &Path,
    state: &T,
    label: &str,
) -> Result<(), BootstrapError> {
    save_private_json_state_with_limit(path, state, label, MAX_STATE_FILE_BYTES)
}

pub(crate) fn save_private_json_state_with_limit<T: Serialize>(
    path: &Path,
    state: &T,
    label: &str,
    max_bytes: usize,
) -> Result<(), BootstrapError> {
    let serialized = serde_json::to_vec(state).map_err(|err| BootstrapError::StatePersistence {
        path: path.display().to_string(),
        reason: format!("sérialisation {label} impossible : {err}"),
    })?;
    if serialized.len() > max_bytes {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!(
                "{label} dépasse le plafond de {max_bytes} octets ({})",
                serialized.len()
            ),
        });
    }
    write_private_file_atomic(path, &serialized)?;
    Ok(())
}

/// Lit et valide de façon bornée (`O_NOFOLLOW`, UID, non inscriptible par autrui, `nlink == 1`) un
/// fichier d'entrée CLI (`--review-report-file`, `--artifact-file`, `--step-action-file`).
///
/// # Errors
/// Retourne [`BootstrapError`] si le chemin touche `.claude/`, est un lien symbolique ou matériel,
/// est inscriptible par le groupe/tiers (`& 0o022 != 0`) ou sort de `1..=max_bytes`.
#[cfg(unix)]
pub fn read_confined_cli_input_file(
    path: &Path,
    max_bytes: usize,
    flag_name: &str,
) -> Result<Vec<u8>, BootstrapError> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    use rustix::fs::{Mode, OFlags, open};
    use rustix::io::Errno;

    let max_file_bytes = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    assert_not_under_claude(path)?;
    let fd = match open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::LOOP) => {
            return Err(BootstrapError::ConfigValidation {
                reason: format!(
                    "{flag_name} '{}' refuse les liens symboliques",
                    path.display()
                ),
            });
        }
        Err(errno) => {
            return Err(BootstrapError::Io {
                operation: "open_cli_worker_input",
                path: path.display().to_string(),
                source: std::io::Error::from(errno),
            });
        }
    };

    let file = File::from(fd);
    let meta = file.metadata().map_err(|source| BootstrapError::Io {
        operation: "fstat_cli_worker_input",
        path: path.display().to_string(),
        source,
    })?;
    let expected_uid = unleash_platform::effective_uid();
    if !meta.is_file() || meta.nlink() != 1 || (meta.uid() != expected_uid && meta.uid() != 0) {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "{flag_name} '{}' doit être un fichier régulier direct sans lien matériel appartenant à l'utilisateur courant",
                path.display()
            ),
        });
    }
    if (meta.permissions().mode() & 0o022) != 0 {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "{flag_name} '{}' ne doit pas être inscriptible par le groupe ou les tiers",
                path.display()
            ),
        });
    }
    if meta.len() == 0 || meta.len() > max_file_bytes {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "{flag_name} '{}' hors bornes (1..={max_file_bytes} octets)",
                path.display()
            ),
        });
    }

    let mut bytes = Vec::new();
    file.take(max_file_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|source| BootstrapError::Io {
            operation: "read_cli_worker_input",
            path: path.display().to_string(),
            source,
        })?;
    if bytes.is_empty() || u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_file_bytes {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "{flag_name} '{}' hors bornes (1..={max_file_bytes} octets)",
                path.display()
            ),
        });
    }
    Ok(bytes)
}

#[cfg(not(unix))]
/// Lit et valide un fichier d'entrée CLI sur plateforme non-Unix.
///
/// # Errors
/// Retourne [`BootstrapError::ConfigValidation`] hors Unix.
pub fn read_confined_cli_input_file(
    path: &Path,
    _max_bytes: usize,
    _flag_name: &str,
) -> Result<Vec<u8>, BootstrapError> {
    assert_not_under_claude(path)?;
    Err(BootstrapError::ConfigValidation {
        reason: String::from("lecture POSIX sécurisée non prise en charge hors Unix"),
    })
}

/// Lit et valide de façon bornée (`O_NOFOLLOW`, UID, non inscriptible par autrui, UTF-8) un
/// fichier Markdown de rapport de revue fourni via CLI (`--review-report-file`).
///
/// # Errors
/// Retourne [`BootstrapError`] si le chemin touche `.claude/`, est un lien symbolique ou un
/// lien matériel, a des permissions trop larges (`& 0o022 != 0`), dépasse `65 536` octets, est
/// non UTF-8 ou viole les bornes `validate_report_markdown`.
pub fn read_verified_review_report_file(path: &Path) -> Result<String, BootstrapError> {
    const MAX_REPORT_FILE_BYTES: usize = 65_536;
    let bytes = read_confined_cli_input_file(path, MAX_REPORT_FILE_BYTES, "--review-report-file")?;
    let markdown = String::from_utf8(bytes).map_err(|_| BootstrapError::ConfigValidation {
        reason: format!(
            "--review-report-file '{}' doit contenir de l'UTF-8 valide",
            path.display()
        ),
    })?;
    validate_report_markdown(&markdown)?;
    Ok(markdown)
}

#[cfg(unix)]
pub(crate) fn read_verified_private_state_file(
    path: &Path,
) -> Result<Option<String>, BootstrapError> {
    read_verified_private_state_file_with_limit(path, MAX_STATE_FILE_BYTES)
}

#[cfg(unix)]
pub(crate) fn read_verified_private_state_file_with_limit(
    path: &Path,
    max_bytes: usize,
) -> Result<Option<String>, BootstrapError> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    use rustix::fs::{Mode, OFlags, open};
    use rustix::io::Errno;

    let fd = match open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP) => {
            return Err(BootstrapError::StatePersistence {
                path: path.display().to_string(),
                reason: String::from("lien symbolique refusé sur fichier d'état"),
            });
        }
        Err(errno) => {
            return Err(BootstrapError::StatePersistence {
                path: path.display().to_string(),
                reason: format!(
                    "ouverture O_NOFOLLOW de fichier d'état impossible : {}",
                    std::io::Error::from(errno)
                ),
            });
        }
    };

    let file = File::from(fd);
    let meta = file
        .metadata()
        .map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("fstat fichier d'état impossible : {err}"),
        })?;
    if !meta.is_file() {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: String::from("fichier d'état doit être un fichier régulier"),
        });
    }
    if meta.nlink() != 1 {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: String::from("fichier d'état refuse les liens matériels multiples"),
        });
    }
    let expected_uid = unleash_platform::effective_uid();
    if meta.uid() != expected_uid {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!(
                "propriétaire fichier d'état invalide : attendu UID {expected_uid}, observé {}",
                meta.uid()
            ),
        });
    }
    let raw_mode = meta.permissions().mode();
    let mode_full = raw_mode & 0o7777;
    if mode_full != 0o600 {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!(
                "permissions attendues 0600 sur fichier d'état, observées {mode_full:04o}"
            ),
        });
    }
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if meta.len() > max_u64 {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!(
                "fichier d'état dépasse le plafond de {max_bytes} octets ({})",
                meta.len()
            ),
        });
    }

    let mut bytes = Vec::new();
    file.take(max_u64.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("lecture bornée fichier d'état impossible : {err}"),
        })?;
    if bytes.len() > max_bytes {
        return Err(BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("fichier d'état dépasse le plafond de {max_bytes} octets"),
        });
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|err| BootstrapError::StatePersistence {
            path: path.display().to_string(),
            reason: format!("fichier d'état non UTF-8 : {err}"),
        })
}

#[cfg(not(unix))]
pub(crate) fn read_verified_private_state_file(
    path: &Path,
) -> Result<Option<String>, BootstrapError> {
    read_verified_private_state_file_with_limit(path, MAX_STATE_FILE_BYTES)
}

#[cfg(not(unix))]
pub(crate) fn read_verified_private_state_file_with_limit(
    path: &Path,
    _max_bytes: usize,
) -> Result<Option<String>, BootstrapError> {
    Err(BootstrapError::StatePersistence {
        path: path.display().to_string(),
        reason: String::from("persistance POSIX 0600 non prise en charge hors Unix"),
    })
}

#[cfg(target_os = "macos")]
const fn raw_mode_to_u32(raw: rustix::fs::RawMode) -> u32 {
    raw as u32
}

#[cfg(all(unix, not(target_os = "macos")))]
const fn raw_mode_to_u32(raw: rustix::fs::RawMode) -> u32 {
    raw
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn flock_prevents_concurrent_workers_and_rejects_hardlinks_and_over_limit() {
        use std::os::unix::fs::PermissionsExt as _;
        use unleash_testkit::local_test_dir;

        let dir = local_test_dir("aifm-journal-lock").unwrap();
        let state_path = dir.path().join("state.json");

        let guard = JournalLock::acquire(&state_path).expect("first lock succeeds");
        let second = JournalLock::acquire(&state_path);
        assert!(matches!(
            second,
            Err(BootstrapError::StatePersistence { .. })
        ));
        drop(guard);

        // Réacquisition après libération -> OK.
        let guard2 = JournalLock::acquire(&state_path).expect("lock released on drop");
        drop(guard2);

        // Lien matériel refusé sur state_file_path.
        let m = Uuid::from_u128(0xAA10);
        let a = Uuid::from_u128(0xBB10);
        let st = PersistedBootstrapState {
            schema_version: String::from(SCHEMA_BOOTSTRAP_STATE_V1),
            mission_id: m.hyphenated().to_string(),
            attempt_id: a.hyphenated().to_string(),
            admission_id: Uuid::from_u128(0xCC10).hyphenated().to_string(),
            acknowledgement_id: Uuid::from_u128(0xDD10).hyphenated().to_string(),
            ack_dispatched: true,
            ack_confirmed: true,
            report: None,
            stage: Some(BootstrapStage::AckConfirmed),
            run_id: None,
            tenant_id: None,
            policy_digest: None,
            claim_id: None,
            pinned_workflow: None,
            local_run_started: false,
            mission_kind: None,
            manifest_is_v2: None,
            manifest_allow_external: None,
            manifest_model_policy: None,
            manifest_egress_profile: None,
            materialized_bundle: None,
            data_workspace_id: None,
        };
        save_bootstrap_state(&state_path, &st).unwrap();
        let hl = dir.path().join("state-hl.json");
        std::fs::hard_link(&state_path, &hl).unwrap();
        assert!(matches!(
            load_bootstrap_state(&hl, m, a).unwrap_err(),
            BootstrapError::StatePersistence { .. }
        ));
        std::fs::remove_file(&hl).unwrap();

        // Garde de taille > 256 KiB.
        let oversized = dir.path().join("oversized.json");
        std::fs::write(&oversized, vec![b' '; MAX_STATE_FILE_BYTES + 1]).unwrap();
        std::fs::set_permissions(&oversized, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            load_bootstrap_state(&oversized, m, a).unwrap_err(),
            BootstrapError::StatePersistence { .. }
        ));
    }

    #[test]
    fn effective_stage_preserves_t_g0010_11_probe_and_never_downgrades_claiming() {
        let base = PersistedBootstrapState {
            schema_version: String::from(SCHEMA_BOOTSTRAP_STATE_V1),
            mission_id: Uuid::from_u128(1).hyphenated().to_string(),
            attempt_id: Uuid::from_u128(2).hyphenated().to_string(),
            admission_id: Uuid::from_u128(3).hyphenated().to_string(),
            acknowledgement_id: Uuid::from_u128(4).hyphenated().to_string(),
            ack_dispatched: true,
            ack_confirmed: false,
            report: None,
            stage: Some(BootstrapStage::AckConfirmed),
            run_id: None,
            tenant_id: None,
            policy_digest: None,
            claim_id: None,
            pinned_workflow: None,
            local_run_started: false,
            mission_kind: None,
            manifest_is_v2: None,
            manifest_allow_external: None,
            manifest_model_policy: None,
            manifest_egress_profile: None,
            materialized_bundle: None,
            data_workspace_id: None,
        };
        assert_eq!(base.effective_stage(), BootstrapStage::AckDispatched);

        let claiming = PersistedBootstrapState {
            stage: Some(BootstrapStage::Claiming),
            ..base
        };
        assert_eq!(claiming.effective_stage(), BootstrapStage::Claiming);
    }

    #[cfg(unix)]
    #[test]
    fn save_review_state_stores_deeply_nested_16k_task_compactly_under_256kib() {
        use serde_json::Value;
        use std::collections::BTreeMap;
        use unleash_testkit::local_test_dir;

        use crate::wire::{
            SCHEMA_REVIEW_CONTEXT_V1, SCHEMA_REVIEW_REPORT_REQUEST_V1, WorkerReviewContext,
            WorkerReviewReportRequest, WorkerReviewTask,
        };

        // Reproduit le motif d'imbrication profond (~100 niveaux, <= 16 KiB canoniques)
        // qui explose à ~977 KiB avec `serde_json::to_vec_pretty` (A03-006).
        let mut branch = Value::Array(vec![Value::from(1); 10]);
        for _ in 0..95 {
            branch = Value::Array(vec![branch]);
        }
        let limits = BTreeMap::from([(String::from("deep"), Value::Array(vec![branch; 60]))]);
        let task = WorkerReviewTask {
            agent_role: String::from("reviewer"),
            objective: String::from("Check deeply nested limits"),
            inputs: vec![String::from("commit")],
            tools: vec![String::from("read")],
            limits,
        };
        let canonical_task = task.canonical_ascii_bytes().expect("task <= 16 KiB");
        assert!(canonical_task.len() <= crate::wire::MAX_REVIEW_TASK_JSON_BYTES);
        assert!(canonical_task.len() > 10_000);
        let task_digest = task.canonical_ascii_digest().unwrap();

        let dir = local_test_dir("aifm-review-compact").unwrap();
        let review_path = dir.path().join("state.review.json");
        let u = |v: u128| Uuid::from_u128(v).hyphenated().to_string();
        let context = WorkerReviewContext {
            schema_version: String::from(SCHEMA_REVIEW_CONTEXT_V1),
            mission_id: u(1),
            attempt_id: u(2),
            run_id: u(3),
            generation: 1,
            tenant_id: u(4),
            project_id: u(5),
            installation_id: u(6),
            workflow_id: String::from("abc"),
            revision: 7,
            workflow_digest: format!("sha256:{}", "a".repeat(64)),
            policy_digest: format!("sha256:{}", "b".repeat(64)),
            expires_at: 1_893_456_000,
            admission_id: u(7),
            dispatch_operation_id: u(8),
            ticket_ref: String::from("AIFM-023"),
            source_commit: "c".repeat(40),
            acknowledgement_id: u(9),
            claim_id: u(10),
            task,
            task_digest,
        };
        let request = WorkerReviewReportRequest {
            schema_version: String::from(SCHEMA_REVIEW_REPORT_REQUEST_V1),
            mission_id: u(1),
            attempt_id: u(2),
            acknowledgement_id: u(9),
            claim_id: u(10),
            report_id: u(11),
            ticket_ref: String::from("AIFM-023"),
            source_commit: "c".repeat(40),
            report_markdown: String::from("# OK"),
        };
        let state = PersistedReviewState {
            schema_version: String::from(SCHEMA_REVIEW_JOURNAL_V1),
            binding_key: format!("sha256:{}", "e".repeat(64)),
            stage: ReviewStage::Ready,
            context,
            request: Some(request),
            receipt: None,
        };

        save_review_state(&review_path, &state).expect("compact serialization stays <= 256 KiB");
        let saved_len = std::fs::metadata(&review_path).unwrap().len();
        assert!(saved_len <= MAX_STATE_FILE_BYTES as u64);
        let reloaded = load_review_state(&review_path, &state.binding_key)
            .unwrap()
            .expect("reloaded review state");
        assert_eq!(reloaded.stage, ReviewStage::Ready);
    }

    #[cfg(unix)]
    #[test]
    fn journal_lock_drop_unlocks_even_with_cloned_fd() {
        let dir = unleash_testkit::local_test_dir("journal-lock-drop-unlock").unwrap();
        let state_path = dir.path().join("state.json");
        let lock = JournalLock::acquire(&state_path).expect("initial lock");
        // Simule un descripteur dupliqué transitoirement par un fork() concurrent avant execve().
        let dup_fd = lock.file.try_clone().expect("try_clone lock fd");
        drop(lock);
        // Sans LOCK_UN explicite dans Drop, `dup_fd` retiendrait le flock et ferait échouer
        // l'acquisition suivante en EWOULDBLOCK.
        let _reacquired =
            JournalLock::acquire(&state_path).expect("reacquire after explicit LOCK_UN on drop");
        drop(dup_fd);
    }
}
