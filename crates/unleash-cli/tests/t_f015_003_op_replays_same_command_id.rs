// SPDX-License-Identifier: Apache-2.0
//! `unleash op command` rejoué avec le même `command_id` : un seul effet, le même reçu.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "op_harness.rs"]
mod op_harness;

use std::fs;

use op_harness::{TestDaemon, run_unleash, single_document};
use serde_json::{Value, json};
use unleash_protocol::{ErrorCode, MAX_FRAME_BYTES, ReasonCode, RetryClass};

const COMMAND_ID: &str = "11111111-2222-4333-8444-555555555555";
const AGGREGATE: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const PAUSE_PAYLOAD: &str = r#"{"reason":"résumé éclairé\nseconde ligne","weight":3}"#;

// T-F015-003 / AC-F015-003 / REQ-CLI-003 — même command_id, même charge utile :
// un seul effet, le même reçu ; l'acceptation reste distincte du travail terminé.
#[test]
fn t_f015_003_op_replays_same_command_id() {
    let daemon = TestDaemon::start();
    let payload = daemon.dir().join("payload.json");
    fs::write(&payload, PAUSE_PAYLOAD).unwrap();
    let payload_argument = format!("@{}", payload.display());
    let authority_generation = daemon.authority_generation().to_string();
    let arguments = [
        "op",
        "command",
        "PauseMission",
        "--aggregate",
        AGGREGATE,
        "--expected-revision",
        "3",
        "--payload",
        &payload_argument,
        "--command-id",
        COMMAND_ID,
        "--authority-generation",
        &authority_generation,
    ];

    let first = run_unleash(daemon.socket_path(), &arguments);
    assert_eq!(
        first.code,
        Some(0),
        "premier appel : stdout={:?} stderr={:?}",
        first.stdout,
        first.stderr
    );
    assert!(
        first.stderr.is_empty(),
        "aucun diagnostic attendu : {:?}",
        first.stderr
    );
    let first_document = single_document(&first.stdout);
    assert_eq!(
        first_document
            .pointer("/receipt/command_id")
            .and_then(Value::as_str),
        Some(COMMAND_ID)
    );
    assert_eq!(
        first_document
            .pointer("/receipt/state")
            .and_then(Value::as_str),
        Some("accepted"),
        "une acceptation explicite n'est pas un travail terminé"
    );

    let second = run_unleash(daemon.socket_path(), &arguments);
    assert_eq!(
        second.code,
        Some(0),
        "rejeu : stdout={:?} stderr={:?}",
        second.stdout,
        second.stderr
    );
    let second_document = single_document(&second.stdout);

    // Le reçu original est rendu à l'identique ; seules les transmissions diffèrent.
    assert_eq!(
        first_document.get("receipt"),
        second_document.get("receipt"),
        "le rejeu doit rendre le reçu original"
    );
    assert_ne!(
        first_document.get("request_id"),
        second_document.get("request_id"),
        "chaque transmission porte son propre request_id"
    );

    // Un seul effet côté daemon.
    assert_eq!(daemon.effects(), 1, "le rejeu ne doit pas répéter l'effet");
    assert_eq!(daemon.receipts().len(), 1);

    // La deuxième trame porte la même intention que la première.
    let commands = daemon.commands();
    assert_eq!(commands.len(), 2, "deux transmissions attendues");
    let (first_frame, second_frame) = (commands.first().unwrap(), commands.last().unwrap());
    assert_eq!(first_frame.command_id.to_string(), COMMAND_ID);
    assert_eq!(first_frame.command_type, "PauseMission");
    assert_eq!(first_frame.aggregate_id.to_string(), AGGREGATE);
    assert_eq!(first_frame.expected_revision.as_u64(), 3);
    assert_eq!(
        first_frame.authority_generation,
        daemon.authority_generation()
    );
    assert_eq!(first_frame.actor_ref, None);
    assert_ne!(first_frame.request_id, second_frame.request_id);
    assert_eq!(first_frame.protocol_version, second_frame.protocol_version);
    assert_eq!(first_frame.command_id, second_frame.command_id);
    assert_eq!(
        first_frame.authority_generation,
        second_frame.authority_generation
    );
    assert_eq!(first_frame.actor_ref, second_frame.actor_ref);
    assert_eq!(first_frame.command_type, second_frame.command_type);
    assert_eq!(first_frame.aggregate_id, second_frame.aggregate_id);
    assert_eq!(
        first_frame.expected_revision,
        second_frame.expected_revision
    );
    assert_eq!(first_frame.project_id, second_frame.project_id);
    assert_eq!(
        serde_json::to_value(&first_frame.payload).unwrap(),
        json!({"reason": "résumé éclairé\nseconde ligne", "weight": 3})
    );
    assert_eq!(first_frame.payload, second_frame.payload);
}

// T-F015-003 — la lignée de Hello ne remplace jamais la lignée de l'intention.
#[test]
fn t_f015_003_op_refuses_replay_without_original_authority() {
    let daemon = TestDaemon::start();
    let original = daemon.authority_generation();
    let original_text = original.to_string();
    let arguments = [
        "op",
        "command",
        "PauseMission",
        "--aggregate",
        AGGREGATE,
        "--expected-revision",
        "3",
        "--command-id",
        COMMAND_ID,
    ];
    let with_lineage = [
        arguments.as_slice(),
        &["--authority-generation", original_text.as_str()],
    ]
    .concat();
    let first = run_unleash(daemon.socket_path(), &with_lineage);
    assert_eq!(first.code, Some(0), "{:?}", first.stderr);
    assert_eq!(daemon.commands().len(), 1);
    assert_eq!(daemon.effects(), 1);

    let (restored, _) = daemon.restore();
    assert_ne!(restored, original);
    let replay = run_unleash(daemon.socket_path(), &arguments);
    assert_eq!(
        daemon.commands().len(),
        1,
        "le rejeu sans lignée doit être refusé avant envoi"
    );
    assert_eq!(replay.code, Some(2), "{:?}", replay.stderr);
    assert!(replay.stdout.is_empty());
    assert!(replay.stderr.contains("--authority-generation"));

    let stale = run_unleash(daemon.socket_path(), &with_lineage);
    assert_eq!(stale.code, Some(4), "{:?}", stale.stderr);
    assert!(stale.stdout.is_empty());
    let refusal = single_document(&stale.stderr);
    assert_eq!(refusal.get("code"), Some(&json!(ErrorCode::StaleFence)));
    assert_eq!(
        refusal.get("reason_code"),
        Some(&json!(ReasonCode::StaleAuthorityGeneration))
    );
    assert_eq!(refusal.get("retry_class"), Some(&json!(RetryClass::Never)));
    assert_eq!(refusal.get("command_id"), Some(&json!(COMMAND_ID)));
    let commands = daemon.commands();
    assert_eq!(commands.len(), 2);
    assert_eq!(commands.last().unwrap().authority_generation, original);
    assert_eq!(daemon.effects(), 1);
    assert_eq!(daemon.receipts().len(), 1);
}

// T-F015-002 — la taille du fichier borne la lecture, même pour un petit objet JSON.
#[test]
fn t_f015_002_op_refuses_payload_over_frame_limit() {
    let daemon = TestDaemon::start();
    let payload = daemon.dir().join("oversized.json");
    let mut contents = b"{}".to_vec();
    contents.resize(MAX_FRAME_BYTES + 1, b' ');
    fs::write(&payload, contents).unwrap();
    let payload_argument = format!("@{}", payload.display());

    let invocation = run_unleash(
        daemon.socket_path(),
        &[
            "op",
            "command",
            "PauseMission",
            "--aggregate",
            AGGREGATE,
            "--expected-revision",
            "3",
            "--payload",
            &payload_argument,
        ],
    );
    assert!(
        daemon.commands().is_empty(),
        "le fichier dépasse la limite avant tout envoi"
    );
    assert_eq!(invocation.code, Some(2), "{:?}", invocation.stderr);
    assert!(invocation.stdout.is_empty());
    assert_eq!(daemon.effects(), 0);
}
