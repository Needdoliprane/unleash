// SPDX-License-Identifier: Apache-2.0
//! Contre-épreuves automatisées M298 C7 (`Unleash ↔ AIFM`, 3/3 essais) :
//! 1. Alignement du domaine de séquence `WorkerEventRequest` / `WorkerEventReceipt` et de
//!    `checked_next_event_sequence` sur `1..=i32::MAX` (`2_147_483_647`, colonne SQL `INTEGER`
//!    côté AIFM C12) — rejet avant émission réseau de `i32::MAX + 1` (`2_147_483_648`) et `i64::MAX`.
//! 2. Préservation exacte de la carte `counters` à la frontière de sérialisation canonique
//!    (`RFC 8785` UTF-8 + `canonical_digest_sha256` / `X-Request-Digest`) et de désérialisation.
//! 3. Détection stricte d'une divergence de `counters` lors d'un rejeu sur même
//!    `(mission_id, attempt_id, sequence)` via `canonical_digest_sha256` et `same_semantic_event`
//!    (jamais assimilé à un rejeu idempotent).

use std::collections::BTreeMap;

use serde_json::json;
use unleash_aifm_bootstrap::{
    MAX_EVENT_REQUEST_BYTES, MAX_EVENT_SEQUENCE, WorkerEventKind, WorkerEventRequest,
    checked_next_event_sequence, decode_event_receipt_strict,
    encode_bounded_utf8_request_with_limit,
};
use uuid::Uuid;

fn sample_ids() -> (Uuid, Uuid) {
    (
        Uuid::from_u128(0x1111_0000_4000_8000_0000_0000_0000_00c7),
        Uuid::from_u128(0x2222_0000_4000_8000_0000_0000_0000_00c7),
    )
}

#[test]
fn c7_essai1_sequence_contract_matches_aifm_i32_max() {
    let (mission_id, attempt_id) = sample_ids();
    assert_eq!(MAX_EVENT_SEQUENCE, 2_147_483_647);
    assert_eq!(MAX_EVENT_SEQUENCE, i32::MAX as u64);

    let overflow_i32_seq = MAX_EVENT_SEQUENCE + 1;

    // Incrément contrôlé (`runner.rs` / reprise Pod 2) : `0 -> 1`, `MAX - 1 -> MAX`, `MAX -> Err`.
    assert_eq!(checked_next_event_sequence(0).expect("0 -> 1"), 1);
    assert_eq!(
        checked_next_event_sequence(MAX_EVENT_SEQUENCE - 1).expect("MAX - 1 -> MAX"),
        MAX_EVENT_SEQUENCE
    );
    assert!(
        checked_next_event_sequence(MAX_EVENT_SEQUENCE).is_err(),
        "incrément au-delà de i32::MAX doit échouer sans saturer ni déborder"
    );
    assert!(
        checked_next_event_sequence(overflow_i32_seq).is_err(),
        "base_seq déjà hors bornes doit échouer"
    );

    // Borne haute exactement admise par PostgreSQL INTEGER côté AIFM C12 (`2_147_483_647`).
    let at_limit = WorkerEventRequest::new(
        mission_id,
        attempt_id,
        MAX_EVENT_SEQUENCE,
        WorkerEventKind::StepProgress,
        String::from("c7-seq-check"),
        String::from("RUNNING"),
        50,
        None,
        None,
    )
    .expect("sequence == i32::MAX doit être acceptée");
    assert_eq!(at_limit.sequence, 2_147_483_647);

    // `i32::MAX + 1` (`2_147_483_648`) et `i64::MAX` rejetés avant émission réseau.
    for rejected in [0_u64, overflow_i32_seq, i64::MAX as u64] {
        let res = WorkerEventRequest::new(
            mission_id,
            attempt_id,
            rejected,
            WorkerEventKind::StepProgress,
            String::from("c7-seq-check"),
            String::from("RUNNING"),
            50,
            None,
            None,
        );
        assert!(
            res.is_err(),
            "sequence={rejected} hors 1..=i32::MAX doit être rejetée avant émission"
        );
    }

    // Désérialisation directe d'une requête avec `sequence = 2_147_483_648` également rejetée.
    let over_limit_json = json!({
        "schema_version": "aifm.worker.event.publish.v2",
        "mission_id": mission_id.hyphenated().to_string(),
        "attempt_id": attempt_id.hyphenated().to_string(),
        "sequence": overflow_i32_seq,
        "event_kind": "STEP_PROGRESS",
        "step_id": "c7-seq-check",
        "status": "RUNNING",
        "progress_percent": 50
    });
    let parsed: Result<WorkerEventRequest, _> = serde_json::from_value(over_limit_json);
    assert!(
        parsed.is_err(),
        "désérialisation WorkerEventRequest avec sequence > i32::MAX doit échouer"
    );

    // Reçu serveur `/events` avec `sequence > i32::MAX` rejeté par `decode_event_receipt_strict`.
    let receipt_overflow = serde_json::to_vec(&json!({
        "schema_version": "aifm.worker.event.v2",
        "correlation_id": Uuid::from_u128(0x3333_0000_4000_8000_0000_0000_0000_00c7).hyphenated().to_string(),
        "event_id": Uuid::from_u128(0x4444_0000_4000_8000_0000_0000_0000_00c7).hyphenated().to_string(),
        "sequence": overflow_i32_seq,
        "accepted": true
    }))
    .expect("json receipt");
    assert!(
        decode_event_receipt_strict(&receipt_overflow).is_err(),
        "WorkerEventReceipt avec sequence > i32::MAX doit être rejeté"
    );

    // Reçu valide à la borne haute exacte `2_147_483_647` accepté.
    let receipt_ok = serde_json::to_vec(&json!({
        "schema_version": "aifm.worker.event.v2",
        "correlation_id": Uuid::from_u128(0x3333_0000_4000_8000_0000_0000_0000_00c7).hyphenated().to_string(),
        "event_id": Uuid::from_u128(0x4444_0000_4000_8000_0000_0000_0000_00c7).hyphenated().to_string(),
        "sequence": MAX_EVENT_SEQUENCE,
        "accepted": true
    }))
    .expect("json receipt ok");
    let decoded_receipt =
        decode_event_receipt_strict(&receipt_ok).expect("receipt à i32::MAX valide");
    assert_eq!(decoded_receipt.sequence, MAX_EVENT_SEQUENCE);
}

#[test]
fn c7_essai2_counters_preserved_at_storage_and_digest_boundary() {
    let (mission_id, attempt_id) = sample_ids();
    let counters = BTreeMap::from([
        (String::from("artifacts_deposited"), 2),
        (String::from("callback_operations_completed"), 1),
        (String::from("llm_calls"), 3),
        (String::from("steps_completed"), 4),
        (String::from("steps_total"), 5),
    ]);

    let req = WorkerEventRequest::new(
        mission_id,
        attempt_id,
        7,
        WorkerEventKind::RunCompleted,
        String::from("complete"),
        String::from("completed"),
        100,
        None,
        Some(counters.clone()),
    )
    .expect("WorkerEventRequest avec counters valide");

    let canonical = encode_bounded_utf8_request_with_limit(&req, MAX_EVENT_REQUEST_BYTES)
        .expect("encodage canonique UTF-8");
    let decoded: WorkerEventRequest =
        serde_json::from_slice(&canonical).expect("relecture fidèle à la frontière de stockage");
    assert_eq!(decoded.counters, Some(counters));
    assert!(req.same_semantic_event(&decoded));
    assert_eq!(
        req.canonical_digest_sha256().expect("digest 1"),
        decoded.canonical_digest_sha256().expect("digest 2")
    );
}

#[test]
fn c7_essai3_replay_counters_change_detected_and_never_aliased() {
    let (mission_id, attempt_id) = sample_ids();
    let first = WorkerEventRequest::new(
        mission_id,
        attempt_id,
        9,
        WorkerEventKind::StepProgress,
        String::from("step-callback"),
        String::from("RUNNING"),
        60,
        None,
        Some(BTreeMap::from([
            (String::from("callback_operations_completed"), 1),
            (String::from("steps_completed"), 1),
        ])),
    )
    .expect("first event");

    let mutated_counters = WorkerEventRequest::new(
        mission_id,
        attempt_id,
        9,
        WorkerEventKind::StepProgress,
        String::from("step-callback"),
        String::from("RUNNING"),
        60,
        None,
        Some(BTreeMap::from([
            (String::from("callback_operations_completed"), 2),
            (String::from("steps_completed"), 1),
        ])),
    )
    .expect("mutated counters event");

    let dropped_counters = WorkerEventRequest::new(
        mission_id,
        attempt_id,
        9,
        WorkerEventKind::StepProgress,
        String::from("step-callback"),
        String::from("RUNNING"),
        60,
        None,
        None,
    )
    .expect("dropped counters event");

    let digest_first = first.canonical_digest_sha256().expect("digest first");
    let digest_mutated = mutated_counters
        .canonical_digest_sha256()
        .expect("digest mutated");
    let digest_dropped = dropped_counters
        .canonical_digest_sha256()
        .expect("digest dropped");

    assert_ne!(
        digest_first, digest_mutated,
        "un changement de counters sur même sequence doit produire un X-Request-Digest distinct"
    );
    assert_ne!(
        digest_first, digest_dropped,
        "la disparition silencieuse de counters doit produire un X-Request-Digest distinct"
    );
    assert!(
        !first.same_semantic_event(&mutated_counters),
        "rejeu avec counters modifiés ne doit jamais être assimilé à un rejeu idempotent"
    );
    assert!(
        !first.same_semantic_event(&dropped_counters),
        "rejeu avec counters absents ne doit jamais être assimilé à un rejeu idempotent"
    );
    assert!(first.same_semantic_event(&first.clone()));
}
