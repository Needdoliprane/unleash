// SPDX-License-Identifier: Apache-2.0
//! # unleash-aifm-bootstrap
//!
//! Client opt-in strict d'amorçage d'un worker OVPT Unleash depuis le service privé
//! AIFM C12 (`/internal/v1/worker-missions/*`, `ADR-24`).
//!
//! ## Garanties fondamentales
//! - **Autonomie par défaut** : cette crate n'est invoquée que sur configuration explicite
//!   (`unleash worker bootstrap|claim-start|run --aifm-config <chemin>`) ; `unleashd`,
//!   `unleash`, `unleash-tui` et `unleash-gui` fonctionnent intégralement sans AIFM ni AI-Guard.
//! - **Séparation confiance / mission** : l'origine HTTPS autorisée, les certificats mTLS, le
//!   jeton porteur éventuel (relu dynamiquement à chaque POST sans mise en cache), l'identité
//!   d'installation et les digests attendus proviennent exclusivement de la configuration locale
//!   d'installation, jamais des octets téléchargés.
//! - **Zéro départ métier implicite (Tranche 1) & départ atomique at-most-once (Tranche 2)** :
//!   `bootstrap` s'arrête avec `0` run métier lancé après relecture et acquittement ; `claim-start`
//!   et `run` consomment `/claim-start` (`emit_once`) puis exécutent un unique `CreateRun` épinglé
//!   et un unique `StartRun`, suivis de `review-context` et de la réconciliation durable
//!   `review-report` / `/review-report/read`.
//! - **`#![forbid(unsafe_code)]`**, `#![deny(missing_docs)]`, aucune dépendance sur `rusqlite`,
//!   `unleash-store` ou `unleash-daemon`, aucune lecture/écriture `.claude/` (`INV-046`),
//!   aucun secret journalisé ni exposé dans `Debug` (`INV-052`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod bootstrap;
pub mod client;
pub mod config;
pub mod error;
pub mod journal;
pub mod runner;
pub mod v2;
pub mod wire;

pub use bootstrap::{
    AcknowledgementSummary, BootstrapOptions, BootstrapOutcome, DaemonBootstrapIdentity,
    PinnedWorkflowBinding, SCHEMA_BOOTSTRAP_OUTCOME_V1, format_human_summary, run_worker_bootstrap,
    run_worker_bootstrap_with_options,
};
pub use client::AifmHttpClient;
pub use config::{
    AifmBootstrapConfig, DEFAULT_MIN_FREE_BYTES, DaemonBootstrapCoordinates,
    InstallationTrustConfig, LoadedTrustMaterial, MissionCoordinates, ValidatedAifmBootstrapConfig,
    read_bearer_token_file, validate_bearer_token_path,
};
pub use error::BootstrapError;
pub use journal::{BootstrapStage, ReviewStage, read_verified_review_report_file};
pub use runner::{
    ClaimStartOutcome, ReviewReportInput, ReviewRunOptions, SCHEMA_CLAIM_START_OUTCOME_V1,
    SCHEMA_WORKER_RUN_OUTCOME_V1, WorkerRunOutcome, format_claim_start_human_summary,
    format_worker_run_human_summary, resume_worker_review_with_options, run_worker_claim_start,
    run_worker_claim_start_with_options, run_worker_pipeline, run_worker_pipeline_with_options,
    run_worker_review_after_claim_with_options,
};
pub use v2::{
    BatchItemOutcome, BatchShardItem, BatchShardReport, BatchShardSpec,
    DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES, DEFAULT_CIRCUIT_BREAKER_RATIO_BPS, EventTriggerMetadata,
    ExecutionProfile, ItemDisposition, MAX_BATCH_REPORT_REQUEST_BYTES, MAX_BATCH_SHARD_ITEMS,
    MAX_EVENT_KEY_BYTES, MAX_WORKER_ARTIFACT_REQUEST_BYTES, MAX_WORKER_CHECKPOINT_BYTES,
    MAX_WORKER_EVENTS_PER_BATCH, MAX_WORKER_EVENTS_REQUEST_BYTES, MissionKind,
    ResumeApprovalDecision, SCHEMA_BATCH_REPORT_RECEIPT_V2, SCHEMA_BATCH_REPORT_REQUEST_V2,
    SCHEMA_BATCH_SHARD_V2, SCHEMA_WORKER_ARTIFACT_RECEIPT_V2, SCHEMA_WORKER_ARTIFACT_REQUEST_V2,
    SCHEMA_WORKER_CHECKPOINT_RECEIPT_V2, SCHEMA_WORKER_CHECKPOINT_REQUEST_V2,
    SCHEMA_WORKER_EVENTS_RECEIPT_V2, SCHEMA_WORKER_EVENTS_REQUEST_V2,
    SCHEMA_WORKER_RESUME_CONTEXT_REQUEST_V2, SCHEMA_WORKER_RESUME_CONTEXT_V2,
    WorkerArtifactUploadReceipt, WorkerArtifactUploadRequest, WorkerBatchReportReceipt,
    WorkerBatchReportRequest, WorkerCheckpointReceipt, WorkerCheckpointRequest,
    WorkerEventBatchReceipt, WorkerEventBatchRequest, WorkerExecutionEvent, WorkerResumeContext,
    WorkerResumeContextRequest, decode_batch_report_receipt_strict,
    decode_worker_artifact_receipt_strict, decode_worker_checkpoint_receipt_strict,
    decode_worker_events_receipt_strict, decode_worker_resume_context_strict, execute_batch_shard,
};
pub use wire::{
    AifmErrorCode, AppliedWorkflowReport, ERR_ACKNOWLEDGEMENT_CONFLICT, ERR_REVIEW_REPORT_CONFLICT,
    ERR_REVIEW_REPORT_NOT_RECORDED, ERR_START_CLAIM_CONFLICT, HEADER_MANIFEST_SHA256,
    HEADER_RECEIPT_SHA256, MAX_MANIFEST_BYTES, MAX_RECEIPT_BYTES, MAX_REQUEST_BYTES,
    MAX_REVIEW_BYTES, MAX_REVIEW_MARKDOWN_JSON_BYTES, MAX_REVIEW_TASK_JSON_BYTES,
    MAX_WORKFLOW_BYTES, ManifestMission, ManifestWorkflow, SCHEMA_ACK_READ_REQUEST_V1,
    SCHEMA_ACK_RECEIPT_V1, SCHEMA_ACK_REQUEST_V1, SCHEMA_ERROR_V1, SCHEMA_MANIFEST_V1,
    SCHEMA_MISSION_REQUEST_V1, SCHEMA_REVIEW_CONTEXT_REQUEST_V1, SCHEMA_REVIEW_CONTEXT_V1,
    SCHEMA_REVIEW_REPORT_READ_V1, SCHEMA_REVIEW_REPORT_REQUEST_V1, SCHEMA_REVIEW_REPORT_V1,
    SCHEMA_START_CLAIM_REQUEST_V1, SCHEMA_START_CLAIM_V1, STATUS_WORKER_DECLARATION_RECORDED,
    STATUS_WORKER_REVIEW_RECORDED, ServerVerifiedReceipt, StartClaimDisposition,
    VerifiedAssignment, VerifiedWorkloadIdentity, WorkerAcknowledgementReadRequest,
    WorkerAcknowledgementReceipt, WorkerAcknowledgementRequest, WorkerMissionError,
    WorkerMissionManifest, WorkerMissionRequest, WorkerReviewContext, WorkerReviewContextRequest,
    WorkerReviewReportReadRequest, WorkerReviewReportReceipt, WorkerReviewReportRequest,
    WorkerReviewTask, WorkerStartClaim, WorkerStartClaimRequest, canonical_ascii_json_bytes,
    decode_error_strict, decode_manifest_strict, decode_receipt_strict,
    decode_review_context_strict, decode_review_report_strict, decode_start_claim_strict,
    encode_bounded_request, encode_bounded_request_with_limit,
    encode_bounded_review_report_request, prefixed_sha256, validate_git_revision_40,
    validate_report_markdown, validate_ticket_ref,
};
