// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration `worker-missions.v2` (`ADR-25` · `ADR-26`) :
//! pic de 10 000 événements en micro-batches, isolation DLQ/`INV-035`, circuit-breaker,
//! reprise après crash Pod et décodage strict des reçus `v2`.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde_json::json;
use unleash_aifm_bootstrap::{
    ArtifactScanStatus, BatchCircuitBreakerState, BatchShardItem, BatchShardSpec, BootstrapError,
    CheckpointState, DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES, DEFAULT_CIRCUIT_BREAKER_RATIO_BPS,
    EventTriggerMetadata, ExecutionProfile, ItemDisposition, LlmRelayAccountingStatus,
    LlmRelayCapability, LlmRelayEgressClass, MAX_BATCH_SHARD_ITEMS, MissionKind,
    SCHEMA_ARTIFACT_RECEIPT_V2, SCHEMA_BATCH_REPORT_RECEIPT_V2, SCHEMA_BATCH_SHARD_V2,
    SCHEMA_CHECKPOINT_RECEIPT_V2, SCHEMA_EVENT_RECEIPT_V2, SCHEMA_ITEM_COMMIT_RECEIPT_V2,
    SCHEMA_LLM_RELAY_RESPONSE_V2, SCHEMA_RESUME_CONTEXT_V2, SCHEMA_SHARD_CONTEXT_V2,
    SCHEMA_TOOL_PROXY_EXECUTE_RESPONSE_V2, ToolExecutionOutcome, WorkerBatchReportRequest,
    canonical_ascii_json_bytes, decode_artifact_receipt_strict, decode_batch_report_receipt_strict,
    decode_checkpoint_receipt_strict, decode_event_receipt_strict,
    decode_item_commit_receipt_strict, decode_llm_relay_response_strict,
    decode_resume_context_strict, decode_shard_context_strict, decode_tool_proxy_response_strict,
    decode_v2_error_strict, execute_batch_shard, execute_batch_shard_with_state, prefixed_sha256,
};
use uuid::Uuid;

fn build_shard(
    shard_num: u32,
    count: u32,
    tenant_id: &str,
) -> Result<BatchShardSpec, BootstrapError> {
    let shard_id =
        Uuid::from_u128(0x2600_0000_0000_4000_8000_0000_0000_0000 | u128::from(shard_num))
            .hyphenated()
            .to_string();
    let base_event_num = shard_num.saturating_mul(count);
    let mut items = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
    for i in 0..count {
        let global_id = base_event_num.saturating_add(i);
        let payload = json!({
            "event_type": "event_c",
            "global_seq": global_id,
            "entity": format!("dossier-{}", global_id % 64),
        });
        let canonical = canonical_ascii_json_bytes(&payload)?;
        items.push(BatchShardItem {
            item_index: i,
            trigger: EventTriggerMetadata {
                event_id: format!("evt-c-{global_id:06}"),
                ordering_key: Some(format!("dossier-{}", global_id % 64)),
                ingested_at_unix_ms: 1_796_590_000_000 + i64::from(global_id),
                nats_stream_seq: Some(u64::from(global_id) + 1),
            },
            payload_sha256: prefixed_sha256(&canonical),
            payload,
        });
    }

    Ok(BatchShardSpec {
        schema_version: String::from(SCHEMA_BATCH_SHARD_V2),
        shard_id,
        tenant_id: tenant_id.to_owned(),
        workflow: String::from("workflow-a"),
        workflow_revision: 1,
        mission_kind: MissionKind::AutomationReplay,
        execution_profile: ExecutionProfile::MicroBatch,
        max_items: MAX_BATCH_SHARD_ITEMS,
        circuit_breaker_failure_ratio_bps: DEFAULT_CIRCUIT_BREAKER_RATIO_BPS,
        circuit_breaker_min_samples: DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES,
        items,
    })
}

#[test]
fn adr26_ten_thousand_events_across_twenty_shards_isolates_dlq_and_unknown_outcomes()
-> Result<(), Box<dyn std::error::Error>> {
    let tenant_c = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let mission_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    let attempt_id = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    let ok_digest = prefixed_sha256(b"workflow-a-ok");

    let mut total_succeeded = 0u32;
    let mut total_dlq = 0u32;
    let mut total_unknown = 0u32;

    for shard_num in 0..20u32 {
        let shard = build_shard(shard_num, 500, tenant_c)?;
        let report = execute_batch_shard(
            &shard,
            mission_id,
            attempt_id,
            None,
            |item| match (shard_num, item.item_index) {
                (3, 17) | (11, 250) => ItemDisposition::FailedDlq {
                    error_code: String::from("SCHEMA_INVALID"),
                    reason: String::from("poison pill isolé"),
                },
                (14, 99) => ItemDisposition::OutcomeUnknown {
                    action_id: String::from("ext-14-99"),
                    reconciliation_ref: String::from("rec-14-99"),
                },
                _ => ItemDisposition::Succeeded {
                    result_sha256: ok_digest.clone(),
                },
            },
            || 1_796_591_000,
        )?;

        assert!(!report.circuit_breaker_tripped);
        assert_eq!(report.tenant_id, tenant_c);
        assert_eq!(report.last_committed_index, Some(499));
        total_succeeded = total_succeeded.saturating_add(report.succeeded_count);
        total_dlq = total_dlq.saturating_add(report.failed_dlq_count);
        total_unknown = total_unknown.saturating_add(report.outcome_unknown_count);

        let request = WorkerBatchReportRequest::from_report(report)?;
        assert!(request.report_sha256.starts_with("sha256:"));
    }

    assert_eq!(total_succeeded, 9_997);
    assert_eq!(total_dlq, 2);
    assert_eq!(total_unknown, 1);
    assert_eq!(total_succeeded + total_dlq + total_unknown, 10_000);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn adr25_and_adr26_v2_receipt_decoders_enforce_closed_schemas()
-> Result<(), Box<dyn std::error::Error>> {
    let sha = prefixed_sha256(b"sample");
    let corr_id = "01010101-0101-4101-8101-010101010101";
    let mission_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let attempt_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    let shard_id = "11111111-1111-4111-8111-111111111111";
    let checkpoint_id = "22222222-2222-4222-8222-222222222222";
    let artifact_id = "33333333-3333-4333-8333-333333333333";
    let doc_id = "44444444-4444-4444-8444-444444444444";
    let event_id = "55555555-5555-4555-8555-555555555555";
    let action_id = "66666666-6666-4666-8666-666666666666";
    let approval_id = "77777777-7777-4777-8777-777777777777";
    let nonce_id = "88888888-8888-4888-8888-888888888888";
    let execution_id = "99999999-9999-4999-8999-999999999999";

    let batch_receipt_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_BATCH_REPORT_RECEIPT_V2,
        "shard_id": shard_id,
        "report_sha256": sha,
        "queue_paused": true,
        "dlq_routed_count": 3,
        "requeued_count": 40,
        "recorded_at_unix_secs": 1_796_591_234
    }))?;
    let batch_receipt = decode_batch_report_receipt_strict(&batch_receipt_json)?;
    assert!(batch_receipt.queue_paused);
    assert_eq!(batch_receipt.requeued_count, 40);

    let shard = build_shard(0, 2, mission_id)?;
    let shard_ctx_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_SHARD_CONTEXT_V2,
        "correlation_id": corr_id,
        "shard": shard,
        "resume_after_index": 0
    }))?;
    let shard_ctx = decode_shard_context_strict(&shard_ctx_json)?;
    assert_eq!(shard_ctx.resume_after_index, Some(0));

    let item_commit_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_ITEM_COMMIT_RECEIPT_V2,
        "correlation_id": corr_id,
        "shard_id": shard_id,
        "item_index": 0,
        "last_committed_index": 0
    }))?;
    let item_commit = decode_item_commit_receipt_strict(&item_commit_json)?;
    assert_eq!(item_commit.last_committed_index, 0);

    let llm_resp_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_LLM_RELAY_RESPONSE_V2,
        "correlation_id": corr_id,
        "mission_id": mission_id,
        "attempt_id": attempt_id,
        "step_id": "step_1",
        "capability": "generate",
        "provider_id": "local-vllm",
        "egress_class": "local",
        "accounting_status": "OBSERVED",
        "input_tokens": 120,
        "output_tokens": 48,
        "receipt_id": artifact_id,
        "output_text": "Diagnostic prêt."
    }))?;
    let llm_resp = decode_llm_relay_response_strict(&llm_resp_json)?;
    assert_eq!(llm_resp.capability, LlmRelayCapability::Generate);
    assert_eq!(llm_resp.egress_class, LlmRelayEgressClass::Local);
    assert_eq!(
        llm_resp.accounting_status,
        LlmRelayAccountingStatus::Observed
    );

    let events_receipt_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_EVENT_RECEIPT_V2,
        "correlation_id": corr_id,
        "event_id": event_id,
        "sequence": 12,
        "accepted": true
    }))?;
    let events_receipt = decode_event_receipt_strict(&events_receipt_json)?;
    assert_eq!(events_receipt.sequence, 12);
    assert!(events_receipt.accepted);

    let artifact_receipt_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_ARTIFACT_RECEIPT_V2,
        "correlation_id": corr_id,
        "artifact_id": artifact_id,
        "doc_id": doc_id,
        "sha256": sha,
        "byte_length": 4096,
        "scan_status": "CLEAN",
        "quarantined": false
    }))?;
    let artifact_receipt = decode_artifact_receipt_strict(&artifact_receipt_json)?;
    assert_eq!(artifact_receipt.byte_length, 4096);
    assert_eq!(artifact_receipt.scan_status, ArtifactScanStatus::Clean);

    let checkpoint_receipt_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_CHECKPOINT_RECEIPT_V2,
        "correlation_id": corr_id,
        "checkpoint_id": checkpoint_id,
        "mission_id": mission_id,
        "attempt_id": attempt_id,
        "checkpoint_digest": sha,
        "pod_release_requested": true
    }))?;
    let checkpoint_receipt = decode_checkpoint_receipt_strict(&checkpoint_receipt_json)?;
    assert!(checkpoint_receipt.pod_release_requested);

    let raw_ckpt = br#"{"cursor":1}"#;
    let ckpt_digest = prefixed_sha256(raw_ckpt);
    let ckpt_b64 = BASE64_STANDARD.encode(raw_ckpt);
    let resume_ctx_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_RESUME_CONTEXT_V2,
        "correlation_id": corr_id,
        "mission_id": mission_id,
        "attempt_id": attempt_id,
        "checkpoint_state": "WAITING_HUMAN_APPROVAL",
        "checkpoint_digest": ckpt_digest,
        "checkpoint_payload_b64": ckpt_b64,
        "approval_request_id": "appr_v1_0123456789abcdef0123456789abcdef",
        "action_id": action_id,
        "action_canonical_digest": sha,
        "approval_receipt_digest": sha,
        "approval_resolution": {
            "approval_id": approval_id,
            "previous_evaluation_id": "eval_phase1_0001",
            "decision": "approved",
            "actor_id": "user:alice@ovpt.fr",
            "decided_at_ms": 1_796_591_234_000_i64,
            "approval_digest": sha
        },
        "tool_proxy_execution_nonce": nonce_id
    }))?;
    let resume_ctx = decode_resume_context_strict(&resume_ctx_json)?;
    assert_eq!(
        resume_ctx.checkpoint_state,
        CheckpointState::WaitingHumanApproval
    );
    assert_eq!(
        resume_ctx
            .approval_resolution
            .as_ref()
            .map(|r| r.decision.as_str()),
        Some("approved")
    );

    let tpx_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_TOOL_PROXY_EXECUTE_RESPONSE_V2,
        "correlation_id": corr_id,
        "mission_id": mission_id,
        "attempt_id": attempt_id,
        "action_id": action_id,
        "connector_id": "erp-sage",
        "outcome": "EXECUTED",
        "execution_id": execution_id,
        "replayed": false,
        "reconcilable": true,
        "summary": { "order_ref": "ORD-42" }
    }))?;
    let tpx = decode_tool_proxy_response_strict(&tpx_json)?;
    assert_eq!(tpx.outcome, ToolExecutionOutcome::Executed);

    let err_json = serde_json::to_vec(&json!({
        "code": "provider_unavailable_no_external_fallback",
        "message": "local model down",
        "correlation_id": corr_id,
        "retryable": false
    }))?;
    let err_resp = decode_v2_error_strict(&err_json)?;
    assert!(!err_resp.retryable);
    assert_eq!(err_resp.code, "provider_unavailable_no_external_fallback");

    // Rejet strict d'un champ inconnu (`deny_unknown_fields`).
    let unknown_field_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_BATCH_REPORT_RECEIPT_V2,
        "shard_id": shard_id,
        "report_sha256": sha,
        "queue_paused": false,
        "dlq_routed_count": 0,
        "requeued_count": 0,
        "recorded_at_unix_secs": 1_796_591_234,
        "extra_unexpected": true
    }))?;
    assert!(matches!(
        decode_batch_report_receipt_strict(&unknown_field_json),
        Err(BootstrapError::IntegrityViolation { .. })
    ));
    Ok(())
}

#[test]
fn t_m11_2_4_shard_context_rejects_resume_after_index_ge_items_len_and_cb_persists_across_resume()
-> Result<(), Box<dyn std::error::Error>> {
    let corr_id = Uuid::from_u128(0x2600_9999_0000_4000_8000_0000_0000_0001)
        .hyphenated()
        .to_string();
    let mission_id = Uuid::from_u128(0x2600_9999_0000_4000_8000_0000_0000_0002)
        .hyphenated()
        .to_string();
    let attempt_id = Uuid::from_u128(0x2600_9999_0000_4000_8000_0000_0000_0003)
        .hyphenated()
        .to_string();

    let tenant_id = Uuid::from_u128(0x2600_9999_0000_4000_8000_0000_0000_0099)
        .hyphenated()
        .to_string();

    // 1. decode_shard_context_strict MUST reject resume_after_index >= shard.items.len() (not only >= 1000).
    let small_shard = build_shard(7, 3, &tenant_id)?;
    for bad_idx in [3_u32, 5_u32, 999_u32] {
        let raw = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_SHARD_CONTEXT_V2,
            "correlation_id": corr_id,
            "shard": small_shard,
            "resume_after_index": bad_idx
        }))?;
        let err = decode_shard_context_strict(&raw)
            .expect_err("resume_after_index >= items.len() must be rejected");
        assert!(
            matches!(err, BootstrapError::IntegrityViolation { .. }),
            "bad_idx={bad_idx} got: {err}"
        );
    }

    // 2. Circuit-breaker state preserved across shard resume:
    //    15-item shard with min_samples=10, ratio=5000 bps.
    //    Pass 1 fails items 0..=8 (9 hard failures), crashes before item 9.
    //    Pass 2 resumes after index 8 with persisted BatchCircuitBreakerState:
    //    item 9 fails -> 10/10 >= 50% -> circuit trips IMMEDIATELY, items 10..=14 are SkippedCircuitOpen!
    let mut shard = build_shard(8, 15, &tenant_id)?;
    shard.circuit_breaker_min_samples = 10;
    shard.circuit_breaker_failure_ratio_bps = 5_000;

    let mut cb_state = BatchCircuitBreakerState::default();
    for item in shard.items.iter().take(9) {
        let disp = ItemDisposition::FailedDlq {
            error_code: String::from("ERR_DOWNSTREAM"),
            reason: format!("fail {}", item.item_index),
        };
        cb_state.record_executed(&disp, &shard);
    }
    assert!(
        !cb_state.tripped,
        "9 samples < min_samples=10 -> still closed"
    );
    assert_eq!(cb_state.executed_samples, 9);
    assert_eq!(cb_state.hard_failures, 9);

    let mut resumed_exec_indices = Vec::new();
    let resumed_report = execute_batch_shard_with_state(
        &shard,
        &mission_id,
        &attempt_id,
        Some(8),
        &mut cb_state,
        |item| {
            resumed_exec_indices.push(item.item_index);
            ItemDisposition::FailedDlq {
                error_code: String::from("ERR_DOWNSTREAM"),
                reason: format!("fail {}", item.item_index),
            }
        },
        || 1_796_600_000,
    )?;

    assert_eq!(
        resumed_exec_indices,
        vec![9],
        "only item 9 may execute before circuit trips at cumulative 10/10"
    );
    assert!(resumed_report.circuit_breaker_tripped);
    assert_eq!(resumed_report.failed_dlq_count, 1);
    assert_eq!(resumed_report.skipped_circuit_open_count, 5);
    assert!(cb_state.tripped);
    assert_eq!(cb_state.executed_samples, 10);
    assert_eq!(cb_state.hard_failures, 10);
    Ok(())
}
