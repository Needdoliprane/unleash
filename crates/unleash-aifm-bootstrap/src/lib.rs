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
pub mod pair;
pub mod runner;
pub mod v2;
pub mod wire;
pub mod wire_v2;
pub mod workspace_scope;

pub use bootstrap::{
    AcknowledgementSummary, BootstrapOptions, BootstrapOutcome, DaemonBootstrapIdentity,
    MaterializedSanitizedPageV1, MaterializedWebhookAttachmentV1, MaterializedWorkflowBundleV1,
    PinnedWorkflowBinding, SCHEMA_BOOTSTRAP_OUTCOME_V1, format_human_summary,
    materialize_workflow_execution_bundle, run_worker_bootstrap,
    run_worker_bootstrap_v2_with_options, run_worker_bootstrap_with_options,
};
pub use client::AifmHttpClient;
pub use config::{
    AifmBootstrapConfig, DEFAULT_MIN_FREE_BYTES, DaemonBootstrapCoordinates,
    InstallationTrustConfig, LoadedTrustMaterial, MAX_RUN_OBSERVE_TIMEOUT_MS,
    MIN_RUN_OBSERVE_TIMEOUT_MS, MissionCoordinates, SCHEMA_BOOTSTRAP_CONFIG_V1,
    SCHEMA_BOOTSTRAP_CONFIG_V2, ValidatedAifmBootstrapConfig, WorkerBootstrapConfig,
    WorkerBootstrapConfigV2, read_bearer_token_file, read_hector_intent_file,
    validate_bearer_token_path, validate_run_observe_timeout_ms,
};
pub use error::BootstrapError;
pub use journal::{
    BootstrapStage, CheckpointJournalStage, ResumeDispatchStage, ReviewStage,
    read_confined_cli_input_file, read_verified_review_report_file,
};
pub use pair::{
    HECTOR_PAIRING_CLAIM_PATH, HectorPairingClaimRequest, HectorPairingClaimResponse,
    MAX_PAIRING_REF_BYTES, PairedLocalProConfig, PairedWorkerIdentity, PairingOutcome,
    RedactedPairingRef, SCHEMA_HECTOR_PAIRING_CLAIM_REQUEST_V1, SCHEMA_HECTOR_PAIRING_CLAIM_V1,
    SCHEMA_LOCAL_PRO_CONFIG_V1, SCHEMA_PAIRED_IDENTITY_V1, SCHEMA_WORKER_PAIR_OUTCOME_V1,
    WorkerPairRequest, parse_hector_intent_bytes, read_hector_intent_stdin, run_worker_pair,
    validate_pairing_ref,
};
pub use runner::{
    ArtifactInputSpec, BATCH_REPORT_CONFIRMED_UNAVAILABLE_NOTICE, BatchReportReconciliationOutcome,
    CheckpointSuspendReport, ClaimStartOutcome, PendingApprovalSpec, ReviewReportInput,
    ReviewRunOptions, SCHEMA_CHECKPOINT_SUSPEND_REPORT_V2, SCHEMA_CLAIM_START_OUTCOME_V1,
    SCHEMA_WORKER_BATCH_OUTCOME_V2, SCHEMA_WORKER_LLM_RELAY_OUTCOME_V2,
    SCHEMA_WORKER_RESUME_OUTCOME_V2, SCHEMA_WORKER_RUN_OUTCOME_V1, SCHEMA_WORKER_V2_COMPLETION_V2,
    WorkerBatchOptions, WorkerBatchOutcome, WorkerLlmRelayOptions, WorkerLlmRelayOutcome,
    WorkerResumeOptions, WorkerResumeOutcome, WorkerRunOutcome, WorkerStepDecision,
    WorkerStepOutput, WorkerV2CompletionReport, WorkerV2Outcome, WorkerV2RunOptions,
    WorkerV2StepContext, format_claim_start_human_summary, format_worker_batch_human_summary,
    format_worker_llm_relay_human_summary, format_worker_resume_human_summary,
    format_worker_run_human_summary, format_worker_v2_human_summary,
    is_terminal_completed_run_state, reconcile_worker_batch_receipt,
    resume_worker_review_v2_with_options, resume_worker_review_with_options,
    run_worker_batch_shard, run_worker_claim_start, run_worker_claim_start_v2_with_options,
    run_worker_claim_start_with_options, run_worker_llm_relay, run_worker_pipeline,
    run_worker_pipeline_with_options, run_worker_resume_with_options,
    run_worker_review_after_claim_with_options, run_worker_v2_with_options,
    validate_worker_step_completion_state,
};
pub use v2::{
    BatchCircuitBreakerState, BatchItemOutcome, BatchShardItem, BatchShardReport, BatchShardSpec,
    DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES, DEFAULT_CIRCUIT_BREAKER_RATIO_BPS, EventTriggerMetadata,
    ExecutionProfile, ItemDisposition, MAX_BATCH_REPORT_READ_REQUEST_BYTES,
    MAX_BATCH_REPORT_READ_RESPONSE_BYTES, MAX_BATCH_REPORT_REQUEST_BYTES, MAX_BATCH_SHARD_ITEMS,
    MAX_EVENT_KEY_BYTES, MAX_ITEM_COMMIT_REQUEST_BYTES, MAX_SHARD_CONTEXT_REQUEST_BYTES,
    MAX_SHARD_RESPONSE_BYTES, SCHEMA_BATCH_REPORT_READ_REQUEST_V2,
    SCHEMA_BATCH_REPORT_READ_RESPONSE_V2, SCHEMA_BATCH_REPORT_RECEIPT_V2,
    SCHEMA_BATCH_REPORT_REQUEST_V2, SCHEMA_BATCH_SHARD_V2, SCHEMA_ITEM_COMMIT_RECEIPT_V2,
    SCHEMA_ITEM_COMMIT_REQUEST_V2, SCHEMA_SHARD_CONTEXT_REQUEST_V2, SCHEMA_SHARD_CONTEXT_V2,
    ShardCircuitBreakerResumeState, WorkerBatchAttemptStatus, WorkerBatchReportReadRequest,
    WorkerBatchReportReadResponse, WorkerBatchReportReceipt, WorkerBatchReportRequest,
    WorkerItemCommitReceipt, WorkerItemCommitRequest, WorkerShardContextRequest,
    WorkerShardContextResponse, decode_batch_report_read_response_strict,
    decode_batch_report_receipt_strict, decode_item_commit_receipt_strict,
    decode_shard_context_strict, execute_batch_shard, execute_batch_shard_with_state,
};
pub use wire::{
    AifmErrorCode, AppliedWorkflowReport, ERR_ACKNOWLEDGEMENT_CONFLICT, ERR_REVIEW_REPORT_CONFLICT,
    ERR_REVIEW_REPORT_NOT_RECORDED, ERR_START_CLAIM_CONFLICT, HEADER_MANIFEST_SHA256,
    HEADER_RECEIPT_SHA256, MAX_ATTACHMENT_PAGE_BYTES, MAX_MANIFEST_BYTES, MAX_RECEIPT_BYTES,
    MAX_REQUEST_BYTES, MAX_REVIEW_BYTES, MAX_REVIEW_MARKDOWN_JSON_BYTES,
    MAX_REVIEW_TASK_JSON_BYTES, MAX_WORKFLOW_BYTES, ManifestMission, ManifestWorkflow, MissionKind,
    SCHEMA_ACK_READ_REQUEST_V1, SCHEMA_ACK_RECEIPT_V1, SCHEMA_ACK_REQUEST_V1,
    SCHEMA_ATTACHMENT_PAGE_REQUEST_V1, SCHEMA_ATTACHMENT_PAGE_RESPONSE_V1, SCHEMA_ERROR_V1,
    SCHEMA_MANIFEST_V1, SCHEMA_MANIFEST_V2, SCHEMA_MISSION_REQUEST_V1,
    SCHEMA_REVIEW_CONTEXT_REQUEST_V1, SCHEMA_REVIEW_CONTEXT_V1, SCHEMA_REVIEW_REPORT_READ_V1,
    SCHEMA_REVIEW_REPORT_REQUEST_V1, SCHEMA_REVIEW_REPORT_V1, SCHEMA_START_CLAIM_REQUEST_V1,
    SCHEMA_START_CLAIM_V1, SCHEMA_WORKFLOW_EXECUTION_V1, STATUS_WORKER_DECLARATION_RECORDED,
    STATUS_WORKER_REVIEW_RECORDED, SanitizedAttachmentPageV1, ServerVerifiedReceipt,
    StartClaimDisposition, VerifiedAssignment, VerifiedWorkloadIdentity,
    WorkerAcknowledgementReadRequest, WorkerAcknowledgementReceipt, WorkerAcknowledgementRequest,
    WorkerMissionError, WorkerMissionManifest, WorkerMissionRequest, WorkerModelPolicy,
    WorkerReviewContext, WorkerReviewContextRequest, WorkerReviewReportReadRequest,
    WorkerReviewReportReceipt, WorkerReviewReportRequest, WorkerReviewTask, WorkerStartClaim,
    WorkerStartClaimRequest, WorkerWebhookAttachmentPageRequest,
    WorkerWebhookAttachmentPageResponse, WorkflowExecutionAttachmentV1, WorkflowExecutionBundleV1,
    WorkflowExecutionC14RelayV1, WorkflowExecutionGuardPortV1, canonical_ascii_json_bytes,
    canonical_utf8_json_bytes, decode_error_strict, decode_manifest_strict, decode_receipt_strict,
    decode_review_context_strict, decode_review_report_strict, decode_start_claim_strict,
    decode_webhook_attachment_page_strict, encode_bounded_request,
    encode_bounded_request_with_limit, encode_bounded_review_report_request,
    encode_bounded_utf8_request_with_limit, prefixed_sha256, validate_egress_profile,
    validate_git_revision_40, validate_report_markdown, validate_ticket_ref,
};
pub use wire_v2::{
    AifmLlmRelayRequest, AifmLlmRelayResponse, AifmV2ErrorResponse, ApprovalResolutionV1_1,
    ArtifactKind, ArtifactProvenance, ArtifactScanStatus, CHECKPOINT_STATE_PAUSED_RETRYABLE,
    CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL, CheckpointState, ERR_APPROVAL_DENIED_OR_REVOKED,
    ERR_IDEMPOTENCY_CONFLICT, ERR_MISSION_REVOKED, ERR_POD1_NOT_TERMINATED,
    ERR_PROVIDER_UNAVAILABLE_NO_EXTERNAL_FALLBACK, ERR_REPORT_DIGEST_CONFLICT,
    ERR_SECRET_MATERIAL_FORBIDDEN, ERR_STALE_ATTEMPT_FENCED, ERR_TOOL_PROXY_NONCE_ALREADY_CONSUMED,
    ERR_TOOL_PROXY_OUTCOME_UNKNOWN, HEADER_CORRELATION_ID, HEADER_IDEMPOTENCY_KEY,
    HEADER_REQUEST_DIGEST, HEADER_REQUEST_DIGEST_MODE, LlmRelayAccountingStatus,
    LlmRelayCapability, LlmRelayEgressClass, MAX_ACTION_PAYLOAD_BYTES, MAX_ARTIFACT_BASE64_BYTES,
    MAX_ARTIFACT_PAYLOAD_BYTES, MAX_ARTIFACT_RECEIPT_BYTES, MAX_ARTIFACT_REQUEST_BYTES,
    MAX_CHECKPOINT_BASE64_BYTES, MAX_CHECKPOINT_BLOB_BYTES, MAX_CHECKPOINT_REQUEST_BYTES,
    MAX_EVENT_COUNTERS, MAX_EVENT_REQUEST_BYTES, MAX_LLM_OUTPUT_TOKENS,
    MAX_LLM_RELAY_REQUEST_BYTES, MAX_LLM_RELAY_RESPONSE_BYTES, MAX_RESUME_CONTEXT_BYTES,
    MAX_RESUME_CONTEXT_REQUEST_BYTES, MAX_TOOL_PROXY_BYTES, PublishWorkerEventRequest,
    PublishWorkerEventResponse, REQUEST_DIGEST_MODE_RAW_BYTES_V1, ResumeContextRequest,
    ResumeContextResponse, SCHEMA_ARTIFACT_RECEIPT_V2, SCHEMA_ARTIFACT_REQUEST_V2,
    SCHEMA_CHECKPOINT_BLOB_V2, SCHEMA_CHECKPOINT_RECEIPT_V2, SCHEMA_CHECKPOINT_REQUEST_V2,
    SCHEMA_EVENT_RECEIPT_V2, SCHEMA_EVENT_REQUEST_V2, SCHEMA_LLM_RELAY_REQUEST_V2,
    SCHEMA_LLM_RELAY_RESPONSE_V2, SCHEMA_RESUME_CONTEXT_REQUEST_V2, SCHEMA_RESUME_CONTEXT_V2,
    SCHEMA_TOOL_PROXY_EXECUTE_REQUEST_V2, SCHEMA_TOOL_PROXY_EXECUTE_RESPONSE_V2,
    SaveCheckpointRequest, SaveCheckpointResponse, SubmitArtifactRequest, SubmitArtifactResponse,
    SuspendedCheckpointBlob, ToolExecutionOutcome, ToolProxyExecuteRequest,
    ToolProxyExecuteResponse, WorkerArtifactReceipt, WorkerArtifactRequest,
    WorkerCheckpointReceipt, WorkerCheckpointRequest, WorkerEventKind, WorkerEventReceipt,
    WorkerEventRequest, WorkerLlmRelayRequest, WorkerLlmRelayResponse, WorkerResumeContext,
    WorkerResumeContextRequest, decode_artifact_receipt_strict, decode_checkpoint_receipt_strict,
    decode_event_receipt_strict, decode_llm_relay_response_strict, decode_resume_context_strict,
    decode_tool_proxy_response_strict, decode_v2_error_strict, sanitize_empty_action_payload,
    validate_approval_request_id, validate_artifact_filename, validate_artifact_mime_type,
    validate_connector_id, validate_counter_key, validate_evaluation_id, validate_event_status,
    validate_idempotency_key, validate_pod_uid, validate_provenance_source_url,
    validate_sanitized_action_payload, validate_scrubbed_event_text, validate_step_identifier,
    validate_strict_https_endpoint_url,
};
pub use workspace_scope::{
    DataWorkspaceScope, DataWorkspaceSource, ENV_AIFM_ALLOW_PUBLIC_WORKSPACE_READ,
    ENV_AIFM_DATA_WORKSPACE_ID, ENV_AIFM_DATA_WORKSPACE_SLUG, ENV_AIFM_PUBLIC_WORKSPACE_ID,
    ENV_AIGUARD_ALLOW_PUBLIC_WORKSPACE_READ, ENV_AIGUARD_DATA_WORKSPACE_ID,
    ENV_AIGUARD_DATA_WORKSPACE_SLUG, ENV_AIGUARD_PUBLIC_WORKSPACE_ID, ENV_UNLEASH_MODE,
    HEADER_OVPT_WORKSPACE_ID, PUBLIC_WORKSPACE_SLUG, UNLEASH_MODE_AIFM_WORKFLOW,
    validate_workspace_slug,
};
