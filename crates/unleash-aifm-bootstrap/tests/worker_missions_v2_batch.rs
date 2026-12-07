// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration `worker-missions.v2` (`ADR-25` · `ADR-26`) :
//! pic de 10 000 événements en micro-batches, isolation DLQ/`INV-035`, circuit-breaker,
//! reprise après crash Pod et décodage strict des reçus `v2`.

use serde_json::json;
use unleash_aifm_bootstrap::v2::ResumeApprovalDecision;
use unleash_aifm_bootstrap::{
    BatchShardItem, BatchShardSpec, BootstrapError, DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES,
    DEFAULT_CIRCUIT_BREAKER_RATIO_BPS, EventTriggerMetadata, ExecutionProfile, ItemDisposition,
    MAX_BATCH_SHARD_ITEMS, MissionKind, SCHEMA_BATCH_REPORT_RECEIPT_V2, SCHEMA_BATCH_SHARD_V2,
    SCHEMA_WORKER_ARTIFACT_RECEIPT_V2, SCHEMA_WORKER_CHECKPOINT_RECEIPT_V2,
    SCHEMA_WORKER_EVENTS_RECEIPT_V2, SCHEMA_WORKER_RESUME_CONTEXT_V2, WorkerBatchReportRequest,
    canonical_ascii_json_bytes, decode_batch_report_receipt_strict,
    decode_worker_artifact_receipt_strict, decode_worker_checkpoint_receipt_strict,
    decode_worker_events_receipt_strict, decode_worker_resume_context_strict, execute_batch_shard,
    prefixed_sha256,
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
fn adr25_and_adr26_v2_receipt_decoders_enforce_closed_schemas()
-> Result<(), Box<dyn std::error::Error>> {
    let sha = prefixed_sha256(b"sample");
    let shard_id = "11111111-1111-4111-8111-111111111111";
    let checkpoint_id = "22222222-2222-4222-8222-222222222222";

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

    let events_receipt_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_WORKER_EVENTS_RECEIPT_V2,
        "accepted_count": 5,
        "last_sequence": 12
    }))?;
    let events_receipt = decode_worker_events_receipt_strict(&events_receipt_json)?;
    assert_eq!(events_receipt.accepted_count, 5);

    let artifact_receipt_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_WORKER_ARTIFACT_RECEIPT_V2,
        "artifact_ref": "c07://tenant/art-001",
        "content_sha256": sha,
        "byte_length": 4096
    }))?;
    let artifact_receipt = decode_worker_artifact_receipt_strict(&artifact_receipt_json)?;
    assert_eq!(artifact_receipt.byte_length, 4096);

    let checkpoint_receipt_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_WORKER_CHECKPOINT_RECEIPT_V2,
        "checkpoint_id": checkpoint_id,
        "checkpoint_sha256": sha,
        "pod_release_authorized": true
    }))?;
    let checkpoint_receipt = decode_worker_checkpoint_receipt_strict(&checkpoint_receipt_json)?;
    assert!(checkpoint_receipt.pod_release_authorized);

    let resume_ctx_json = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_WORKER_RESUME_CONTEXT_V2,
        "checkpoint_id": checkpoint_id,
        "approval_request_id": "apr-001",
        "approval_decision": "approved",
        "action_digest_sha256": sha,
        "checkpoint_base64": "e30=",
        "checkpoint_sha256": sha
    }))?;
    let resume_ctx = decode_worker_resume_context_strict(&resume_ctx_json)?;
    assert_eq!(
        resume_ctx.approval_decision,
        ResumeApprovalDecision::Approved
    );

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
