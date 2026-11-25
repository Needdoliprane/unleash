// SPDX-License-Identifier: Apache-2.0
//! `unleash op command` rejoué avec le même `command_id` : un seul effet, le même reçu.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "op_harness.rs"]
mod op_harness;

use std::fs;

use op_harness::{TestDaemon, run_unleash, single_document};

const COMMAND_ID: &str = "11111111-2222-4333-8444-555555555555";
const AGGREGATE: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

// T-F015-003 / AC-F015-003 / REQ-CLI-003 — même command_id, même charge utile :
// un seul effet, le même reçu ; l'acceptation reste distincte du travail terminé.
#[test]
fn t_f015_003_op_replays_same_command_id() {
    let daemon = TestDaemon::start();
    let payload = daemon.dir().join("payload.json");
    fs::write(
        &payload,
        r#"{"reason":"résumé éclairé\nseconde ligne","weight":3}"#,
    )
    .unwrap();
    let payload_argument = format!("@{}", payload.display());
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
        first_document["receipt"]["command_id"].as_str(),
        Some(COMMAND_ID)
    );
    assert_eq!(
        first_document["receipt"]["state"].as_str(),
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
        first_document["receipt"], second_document["receipt"],
        "le rejeu doit rendre le reçu original"
    );
    assert_ne!(
        first_document["request_id"], second_document["request_id"],
        "chaque transmission porte son propre request_id"
    );

    // Un seul effet côté daemon.
    assert_eq!(daemon.effects(), 1, "le rejeu ne doit pas répéter l'effet");
    assert_eq!(daemon.receipts().len(), 1);

    // La deuxième trame porte la même intention que la première.
    let commands = daemon.commands();
    assert_eq!(commands.len(), 2, "deux transmissions attendues");
    let (first_frame, second_frame) = (
        commands.first().unwrap(),
        commands.last().unwrap(),
    );
    assert_eq!(first_frame.command_id.to_string(), COMMAND_ID);
    assert_eq!(first_frame.command_type, "PauseMission");
    assert_eq!(first_frame.aggregate_id.to_string(), AGGREGATE);
    assert_eq!(first_frame.expected_revision.as_u64(), 3);
    assert_eq!(first_frame.authority_generation, daemon.authority_generation());
    assert_eq!(first_frame.actor_ref, None);
    assert_ne!(first_frame.request_id, second_frame.request_id);
    assert_eq!(first_frame.command_id, second_frame.command_id);
    assert_eq!(first_frame.authority_generation, second_frame.authority_generation);
    assert_eq!(first_frame.command_type, second_frame.command_type);
    assert_eq!(first_frame.aggregate_id, second_frame.aggregate_id);
    assert_eq!(first_frame.expected_revision, second_frame.expected_revision);
    assert_eq!(first_frame.project_id, second_frame.project_id);
    assert_eq!(first_frame.payload, second_frame.payload);
}
