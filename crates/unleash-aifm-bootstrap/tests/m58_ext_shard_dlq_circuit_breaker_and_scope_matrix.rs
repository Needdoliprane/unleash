// SPDX-License-Identifier: Apache-2.0
//! Suite adversaire M58 `unleash-aifm-bootstrap` (`ADR-25`, `ADR-26`, `M55`) :
//! isolation `per_event` / `micro_batch` DLQ (`INV-035`), ouverture coupe-circuit + reprise Pod,
//! verrou `DataWorkspaceScope` fail-closed, anti-tamper reçus v2 et garde-fous `Hector Local Pro`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use serde_json::json;
use unleash_aifm_bootstrap::workspace_scope::DataWorkspaceScope;
use unleash_aifm_bootstrap::{
    BatchCircuitBreakerState, BatchShardItem, BatchShardSpec, BootstrapError,
    DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES, DEFAULT_CIRCUIT_BREAKER_RATIO_BPS, EventTriggerMetadata,
    ExecutionProfile, ItemDisposition, MAX_BATCH_SHARD_ITEMS, MissionKind, SCHEMA_BATCH_SHARD_V2,
    canonical_ascii_json_bytes, decode_batch_report_receipt_strict,
    decode_item_commit_receipt_strict, decode_shard_context_strict, execute_batch_shard,
    execute_batch_shard_with_state, parse_hector_intent_bytes, prefixed_sha256,
    validate_pairing_ref, validate_run_observe_timeout_ms,
};
use uuid::Uuid;

const MISSION_UUID: &str = "22222222-2222-4222-8222-222222222222";
const ATTEMPT_UUID: &str = "33333333-3333-4333-8333-333333333333";

fn make_shard(count: u32, min_samples: u32, ratio_bps: u16) -> BatchShardSpec {
    let mut items = Vec::with_capacity(usize::try_from(count).unwrap());
    for i in 0..count {
        let payload = json!({ "invoice_id": format!("INV-2026-{i:04}"), "amount_eur": 120 + i });
        let canonical = canonical_ascii_json_bytes(&payload).expect("canonical");
        items.push(BatchShardItem {
            item_index: i,
            trigger: EventTriggerMetadata {
                event_id: format!("evt-m58-{i:04}"),
                ordering_key: Some(format!("client-{}", i % 4)),
                ingested_at_unix_ms: 1_796_590_000_000 + i64::from(i),
                nats_stream_seq: Some(u64::from(i) + 1),
            },
            payload_sha256: prefixed_sha256(&canonical),
            payload,
        });
    }
    BatchShardSpec {
        schema_version: String::from(SCHEMA_BATCH_SHARD_V2),
        shard_id: Uuid::from_u128(0x5800_0000_0000_4000_8000_0000_0000_0001)
            .hyphenated()
            .to_string(),
        tenant_id: String::from("11111111-1111-4111-8111-111111111111"),
        workflow: String::from("reconcile-invoices"),
        workflow_revision: 1,
        mission_kind: MissionKind::AutomationReplay,
        execution_profile: ExecutionProfile::MicroBatch,
        max_items: MAX_BATCH_SHARD_ITEMS,
        circuit_breaker_failure_ratio_bps: ratio_bps,
        circuit_breaker_min_samples: min_samples,
        items,
    }
}

#[test]
fn m58_01_micro_batch_isolates_single_dlq_failure_without_stopping_siblings() {
    let shard = make_shard(
        6,
        DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES,
        DEFAULT_CIRCUIT_BREAKER_RATIO_BPS,
    );
    let ok_digest = prefixed_sha256(b"ok");
    let report = execute_batch_shard(
        &shard,
        MISSION_UUID,
        ATTEMPT_UUID,
        None,
        |item| {
            if item.item_index == 2 {
                ItemDisposition::FailedDlq {
                    error_code: String::from("SCHEMA_VALIDATION_FAILED"),
                    reason: String::from("champ montant négatif"),
                }
            } else {
                ItemDisposition::Succeeded {
                    result_sha256: ok_digest.clone(),
                }
            }
        },
        || 1_796_591_000,
    )
    .expect("execute shard");

    assert_eq!(report.succeeded_count, 5);
    assert_eq!(report.failed_dlq_count, 1);
    assert_eq!(report.skipped_circuit_open_count, 0);
    assert!(!report.circuit_breaker_tripped);
}

#[test]
fn m58_02_circuit_breaker_opens_at_threshold_and_skips_remaining_items() {
    let shard = make_shard(20, 4, 5_000);
    let report = execute_batch_shard(
        &shard,
        MISSION_UUID,
        ATTEMPT_UUID,
        None,
        |_item| ItemDisposition::FailedDlq {
            error_code: String::from("DOWNSTREAM_503"),
            reason: String::from("service indisponible"),
        },
        || 1_796_591_000,
    )
    .expect("execute shard");

    assert!(report.circuit_breaker_tripped);
    assert_eq!(report.failed_dlq_count, 4);
    assert_eq!(report.skipped_circuit_open_count, 16);
}

#[test]
fn m58_03_circuit_breaker_resume_state_preserves_open_status_across_pod_restart() {
    let shard = make_shard(10, 4, 5_000);
    let mut cb = BatchCircuitBreakerState {
        executed_samples: 4,
        hard_failures: 3,
        tripped: true,
    };
    let mut executed = 0u32;
    let report = execute_batch_shard_with_state(
        &shard,
        MISSION_UUID,
        ATTEMPT_UUID,
        None,
        &mut cb,
        |_item| {
            executed += 1;
            ItemDisposition::Succeeded {
                result_sha256: prefixed_sha256(b"never"),
            }
        },
        || 1_796_591_000,
    )
    .expect("resume shard");

    assert_eq!(
        executed, 0,
        "open circuit breaker must execute 0 items after Pod restart"
    );
    assert!(report.circuit_breaker_tripped);
    assert_eq!(report.skipped_circuit_open_count, 10);
}

#[test]
fn m58_04_unknown_outcome_is_counted_separately_and_never_as_success() {
    let shard = make_shard(3, 10, 8_000);
    let report = execute_batch_shard(
        &shard,
        MISSION_UUID,
        ATTEMPT_UUID,
        None,
        |item| {
            if item.item_index == 1 {
                ItemDisposition::OutcomeUnknown {
                    action_id: String::from("act-m58-1"),
                    reconciliation_ref: String::from("rec-m58-1"),
                }
            } else {
                ItemDisposition::Succeeded {
                    result_sha256: prefixed_sha256(b"ok"),
                }
            }
        },
        || 1_796_591_000,
    )
    .expect("execute");

    assert_eq!(report.succeeded_count, 2);
    assert_eq!(report.outcome_unknown_count, 1);
}

#[test]
fn m58_05_data_workspace_scope_rejects_nil_uuid_and_invalid_slug() {
    assert!(matches!(
        DataWorkspaceScope::new(Uuid::nil(), "finance", false, None),
        Err(BootstrapError::ConfigValidation { .. })
    ));
    let valid_id = Uuid::parse_str("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa").unwrap();
    assert!(matches!(
        DataWorkspaceScope::new(valid_id, "../escape", false, None),
        Err(BootstrapError::ConfigValidation { .. })
    ));
    assert!(matches!(
        DataWorkspaceScope::new(valid_id, "finance", true, Some(Uuid::nil())),
        Err(BootstrapError::ConfigValidation { .. })
    ));
}

#[test]
fn m58_06_data_workspace_scope_blocks_cross_workspace_and_controls_public_read() {
    let ws_a = Uuid::parse_str("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa").unwrap();
    let ws_b = Uuid::parse_str("bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb").unwrap();
    let ws_pub = Uuid::parse_str("cccccccc-cccc-4ccc-8ccc-cccccccccccc").unwrap();

    let strict = DataWorkspaceScope::new(ws_a, "finance", false, Some(ws_pub)).expect("scope");
    assert_eq!(
        strict
            .enforce_target_workspace(Some(ws_a), Some("finance"), true)
            .expect("own ws write"),
        ws_a
    );
    assert!(
        strict
            .enforce_target_workspace(Some(ws_b), None, false)
            .is_err()
    );
    assert!(
        strict
            .enforce_target_workspace(Some(ws_pub), Some("public"), false)
            .is_err()
    );

    let with_public =
        DataWorkspaceScope::new(ws_a, "finance", true, Some(ws_pub)).expect("scope public");
    assert_eq!(
        with_public
            .enforce_target_workspace(Some(ws_pub), Some("public"), false)
            .expect("public read allowed"),
        ws_pub
    );
    assert!(
        with_public
            .enforce_target_workspace(Some(ws_pub), Some("public"), true)
            .is_err(),
        "public workspace must never allow writes"
    );
    assert!(
        with_public
            .enforce_target_workspace(Some(ws_b), None, false)
            .is_err()
    );
}

#[test]
fn m58_07_decode_item_commit_receipt_rejects_unknown_fields_and_corrupt_json() {
    let bad = br#"{"schema_version":"ovpt.aifm.item-commit-receipt.v2","unknown_field":1}"#;
    assert!(decode_item_commit_receipt_strict(bad).is_err());
    assert!(decode_item_commit_receipt_strict(b"{truncated").is_err());
}

#[test]
fn m58_08_decode_batch_report_receipt_rejects_unknown_fields() {
    let bad = br#"{"schema_version":"ovpt.aifm.batch-report-receipt.v2","extra":"x"}"#;
    assert!(decode_batch_report_receipt_strict(bad).is_err());
}

#[test]
fn m58_09_decode_shard_context_rejects_oversized_or_malformed_payload() {
    assert!(decode_shard_context_strict(b"").is_err());
    assert!(decode_shard_context_strict(br#"{"schema_version":"wrong.v99"}"#).is_err());
}

#[test]
fn m58_10_validate_pairing_ref_rejects_empty_control_chars_and_oversized() {
    assert!(validate_pairing_ref("pair-2026-asterive-001").is_ok());
    assert!(validate_pairing_ref("").is_err());
    assert!(validate_pairing_ref("pair\r\ninjected").is_err());
    assert!(validate_pairing_ref(&"a".repeat(2048)).is_err());
}

#[test]
fn m58_11_parse_hector_intent_bytes_rejects_invalid_utf8_controls_and_redacts_debug() {
    assert!(parse_hector_intent_bytes(b"").is_err());
    assert!(parse_hector_intent_bytes(&[0xff, 0xfe, 0x00]).is_err());
    assert!(parse_hector_intent_bytes(b"pair-ref\x00null").is_err());
    let parsed = parse_hector_intent_bytes(b"hector-pair-secret-token-m58\n").expect("valid ref");
    let dbg = format!("{parsed:?}");
    assert!(
        !dbg.contains("hector-pair-secret-token-m58"),
        "RedactedPairingRef Debug output must never leak the raw pairing token"
    );
}

#[test]
fn m58_12_run_observe_timeout_bounds_reject_zero_and_excessive_values() {
    assert!(validate_run_observe_timeout_ms(0).is_err());
    assert!(validate_run_observe_timeout_ms(u64::MAX).is_err());
    assert!(validate_run_observe_timeout_ms(30_000).is_ok());
}
