// SPDX-License-Identifier: Apache-2.0
//! Tests rapides d'intégration de `unleash op` (query, receipt, command --wait, watch, matrice F015).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "op_harness.rs"]
mod op_harness;

use std::fs;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use op_harness::{TestDaemon, ndjson, run_unleash, run_unleash_timeout, single_document, v4};
use serde_json::{Value, json};
use unleash_domain::{CommandId, ProjectId, Sequence};
use unleash_protocol::{ErrorCode, EventCursor, IpcError, ReasonCode, ReceiptState, RetryClass};

const AGGREGATE: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

fn assert_error_fields(
    stderr: &str,
    expected_exit: u8,
    expected_code: &str,
    has_cmd: bool,
) -> Value {
    let doc = single_document(stderr);
    assert_eq!(doc.get("exit_code"), Some(&json!(expected_exit)));
    assert_eq!(doc.get("code"), Some(&json!(expected_code)));
    assert!(
        doc.get("reason_code").is_some(),
        "clé reason_code requise : {doc}"
    );
    assert!(
        doc.get("retry_class").and_then(Value::as_str).is_some(),
        "{doc}"
    );
    if has_cmd {
        assert!(
            doc.get("command_id").and_then(Value::as_str).is_some(),
            "{doc}"
        );
        assert!(
            doc.get("authority_generation")
                .and_then(Value::as_str)
                .is_some(),
            "{doc}"
        );
    }
    doc
}

// T-F015-001 / T-F015-002 / REQ-CLI-001 / REQ-CLI-002
#[test]
fn t_f015_002_op_query_and_receipt_roundtrip_and_exit_codes() {
    let daemon = TestDaemon::start();
    let project_id = ProjectId::from_uuid(v4(0x101));
    daemon.set_query_result("GetProject", json!({"name": "Alpha", "revision": 2}));
    let payload_path = daemon.dir().join("query.json");
    fs::write(&payload_path, r#"{"include":"summary"}"#).unwrap();
    let payload_arg = format!("@{}", payload_path.display());
    let project_arg = project_id.to_string();

    let queried = run_unleash(
        daemon.socket_path(),
        &[
            "op",
            "query",
            "GetProject",
            "--project",
            &project_arg,
            "--payload",
            &payload_arg,
        ],
    );
    assert_eq!(queried.code, Some(0), "stderr={:?}", queried.stderr);
    assert!(queried.stderr.is_empty());
    let qdoc = single_document(&queried.stdout);
    assert_eq!(qdoc.get("operation"), Some(&json!("GetProject")));
    assert_eq!(qdoc.pointer("/result/name"), Some(&json!("Alpha")));
    assert!(qdoc.get("watermark").is_some());

    let cmd_id = v4(0x2001).to_string();
    let lineage = daemon.authority_generation().to_string();
    let submitted = run_unleash(
        daemon.socket_path(),
        &[
            "op",
            "command",
            "PauseMission",
            "--aggregate",
            AGGREGATE,
            "--expected-revision",
            "1",
            "--command-id",
            &cmd_id,
            "--authority-generation",
            &lineage,
        ],
    );
    assert_eq!(submitted.code, Some(0));

    let ok_receipt = run_unleash(daemon.socket_path(), &["op", "receipt", &cmd_id]);
    assert_eq!(ok_receipt.code, Some(0), "stderr={:?}", ok_receipt.stderr);
    assert!(ok_receipt.stderr.is_empty());
    let rdoc = single_document(&ok_receipt.stdout);
    assert_eq!(rdoc.get("operation"), Some(&json!("GetCommandReceipt")));
    assert_eq!(
        rdoc.pointer("/result/receipt/command_id"),
        Some(&json!(cmd_id))
    );

    let parsed_cmd: CommandId = cmd_id.parse().unwrap();
    daemon.script_receipt_states(parsed_cmd, &[ReceiptState::Blocked, ReceiptState::Rejected]);
    for expected_state in ["blocked", "rejected"] {
        let fail_receipt = run_unleash(daemon.socket_path(), &["op", "receipt", &cmd_id]);
        assert_eq!(fail_receipt.code, Some(6));
        assert!(fail_receipt.stderr.is_empty());
        let doc = single_document(&fail_receipt.stdout);
        assert_eq!(
            doc.pointer("/result/receipt/state"),
            Some(&json!(expected_state))
        );
    }
}

// T-F015-003 / T-F015-008 / REQ-CLI-003 / REQ-CLI-008
#[test]
fn t_f015_008_op_command_wait_covers_terminal_states_and_timeout() {
    let daemon = TestDaemon::start();
    let lineage = daemon.authority_generation().to_string();

    for (idx, final_state, expected_exit, expected_str) in [
        (1_u64, ReceiptState::Completed, 0, "completed"),
        (2, ReceiptState::Blocked, 6, "blocked"),
        (3, ReceiptState::Rejected, 6, "rejected"),
    ] {
        let cmd_id = CommandId::from_uuid(v4(0x3000 + idx));
        daemon.script_receipt_states(cmd_id, &[ReceiptState::Accepted, final_state]);
        let cmd_str = cmd_id.to_string();
        let res = run_unleash_timeout(
            daemon.socket_path(),
            2000,
            &[
                "op",
                "command",
                "PauseMission",
                "--aggregate",
                AGGREGATE,
                "--expected-revision",
                "1",
                "--command-id",
                &cmd_str,
                "--authority-generation",
                &lineage,
                "--wait",
            ],
        );
        assert_eq!(res.code, Some(expected_exit), "stderr={:?}", res.stderr);
        assert!(res.stderr.is_empty());
        let doc = single_document(&res.stdout);
        assert_eq!(doc.pointer("/receipt/state"), Some(&json!(expected_str)));
    }

    let timeout_cmd = v4(0x3009).to_string();
    let timed_out = run_unleash_timeout(
        daemon.socket_path(),
        150,
        &[
            "op",
            "command",
            "PauseMission",
            "--aggregate",
            AGGREGATE,
            "--expected-revision",
            "1",
            "--command-id",
            &timeout_cmd,
            "--authority-generation",
            &lineage,
            "--wait",
        ],
    );
    assert_eq!(timed_out.code, Some(7), "stderr={:?}", timed_out.stderr);
    let out_doc = single_document(&timed_out.stdout);
    assert_eq!(out_doc.pointer("/receipt/state"), Some(&json!("accepted")));
    let err_doc = assert_error_fields(&timed_out.stderr, 7, "OutcomeUnknown", true);
    assert_eq!(err_doc.get("diagnostic"), Some(&json!("wait_timeout")));
    assert_eq!(err_doc.get("command_id"), Some(&json!(timeout_cmd)));
    assert_eq!(err_doc.get("authority_generation"), Some(&json!(lineage)));
}

// E1 / E2 : coupure, timeout, lignée historique dans follow, et identité générée lors d'une coupure
#[test]
fn t_f015_008_op_wait_follow_failures_and_generated_identity_always_exit_7_with_fields() {
    let daemon = TestDaemon::start();
    let lineage = daemon.authority_generation().to_string();

    // 1. Coupure GetCommandReceipt dans follow -> code 7 (jamais 5)
    daemon.drop_next_receipt_inspection();
    let cmd1 = v4(0x4001).to_string();
    let drop_follow = run_unleash(
        daemon.socket_path(),
        &[
            "op",
            "command",
            "PauseMission",
            "--aggregate",
            AGGREGATE,
            "--expected-revision",
            "1",
            "--command-id",
            &cmd1,
            "--authority-generation",
            &lineage,
            "--wait",
        ],
    );
    assert_eq!(drop_follow.code, Some(7), "stderr={:?}", drop_follow.stderr);
    assert_eq!(
        single_document(&drop_follow.stdout).pointer("/receipt/state"),
        Some(&json!("accepted"))
    );
    assert_error_fields(&drop_follow.stderr, 7, "OutcomeUnknown", true);

    // 2. Timeout GetCommandReceipt dans follow -> code 7
    daemon.hang_next_receipt_inspection();
    let cmd2 = v4(0x4002).to_string();
    let hang_follow = run_unleash_timeout(
        daemon.socket_path(),
        150,
        &[
            "op",
            "command",
            "PauseMission",
            "--aggregate",
            AGGREGATE,
            "--expected-revision",
            "1",
            "--command-id",
            &cmd2,
            "--authority-generation",
            &lineage,
            "--wait",
        ],
    );
    assert_eq!(hang_follow.code, Some(7), "stderr={:?}", hang_follow.stderr);
    assert_error_fields(&hang_follow.stderr, 7, "OutcomeUnknown", true);

    // 3. Reçu Historical (même Completed) ne résout jamais --wait -> code 7, stdout reste accepted
    let cmd3 = CommandId::from_uuid(v4(0x4003));
    daemon.script_receipt_states(cmd3, &[ReceiptState::Completed]);
    daemon.restore_on_next_receipt_inspection();
    let cmd3_str = cmd3.to_string();
    let historical = run_unleash(
        daemon.socket_path(),
        &[
            "op",
            "command",
            "PauseMission",
            "--aggregate",
            AGGREGATE,
            "--expected-revision",
            "1",
            "--command-id",
            &cmd3_str,
            "--authority-generation",
            &lineage,
            "--wait",
        ],
    );
    assert_eq!(historical.code, Some(7), "stderr={:?}", historical.stderr);
    assert_eq!(
        single_document(&historical.stdout).pointer("/receipt/state"),
        Some(&json!("accepted"))
    );
    assert_error_fields(&historical.stderr, 7, "OutcomeUnknown", true);
}

#[test]
fn t_f015_008_op_command_generated_identity_preserved_on_reply_drop() {
    let daemon = TestDaemon::start();
    let current_lineage = daemon.authority_generation().to_string();
    daemon.drop_next_command_reply();
    let generated_drop = run_unleash(
        daemon.socket_path(),
        &[
            "op",
            "command",
            "PauseMission",
            "--aggregate",
            AGGREGATE,
            "--expected-revision",
            "1",
        ],
    );
    assert_eq!(
        generated_drop.code,
        Some(7),
        "stderr={:?}",
        generated_drop.stderr
    );
    assert!(generated_drop.stdout.is_empty());
    let gen_err = assert_error_fields(&generated_drop.stderr, 7, "OutcomeUnknown", true);
    assert_eq!(
        gen_err.get("authority_generation"),
        Some(&json!(current_lineage))
    );
}

// T-F015-002 / REQ-CLI-002 : déduplication watch et ResyncRequired (trame + IpcError)
#[test]
fn t_f015_002_op_watch_deduplicates_events_and_exits_8_on_resync() {
    let daemon = TestDaemon::start();
    let seq1 = daemon.emit_event("One", json!({"n": 1}));
    daemon.duplicate_next_batch();
    let start = EventCursor::new(daemon.stream_id(), Sequence::new(0));
    let after = serde_json::to_string(&start).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_unleash"))
        .arg("--socket")
        .arg(daemon.socket_path())
        .args(["op", "watch", "--after", &after])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let started: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(started.get("kind"), Some(&json!("started")));

    line.clear();
    reader.read_line(&mut line).unwrap();
    let first_event: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(first_event.get("kind"), Some(&json!("event")));
    assert_eq!(first_event.pointer("/event/payload/n"), Some(&json!(1)));

    let seq2 = daemon.emit_event("Two", json!({"n": 2}));
    assert_eq!(seq2, seq1 + 1);
    line.clear();
    reader.read_line(&mut line).unwrap();
    let second_event: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(second_event.pointer("/event/payload/n"), Some(&json!(2)));

    drop(reader);
    // Sur macOS, `pipe()` sans `O_CLOEXEC` atomique peut laisser brièvement le bout lecture
    // ouvert dans un processus fils lancé par un test parallèle du même binaire. On émet donc
    // des événements jusqu'à observation effective de `EPIPE` et sortie du fils (borné à 10 s).
    let close_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut after_close_n = 3_u64;
    loop {
        daemon.emit_event("AfterClose", json!({"n": after_close_n}));
        after_close_n += 1;
        if child.try_wait().unwrap().is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < close_deadline,
            "unleash op watch n'a pas quitté après fermeture de stdout (EPIPE)"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());

    // ResyncRequired en trame puis en erreur IPC -> code 8
    let old_cursor =
        serde_json::to_string(&EventCursor::new(daemon.stream_id(), Sequence::new(seq2))).unwrap();
    let _ = daemon.restore();

    let resync_frame = run_unleash(
        daemon.socket_path(),
        &["op", "watch", "--after", &old_cursor],
    );
    assert_eq!(
        resync_frame.code,
        Some(8),
        "stderr={:?}",
        resync_frame.stderr
    );
    let recs = ndjson(&resync_frame.stdout);
    assert_eq!(
        recs.last().and_then(|v| v.get("kind")),
        Some(&json!("resync_required"))
    );

    daemon.resync_as_error();
    let resync_err = run_unleash(
        daemon.socket_path(),
        &["op", "watch", "--after", &old_cursor],
    );
    assert_eq!(resync_err.code, Some(8), "stderr={:?}", resync_err.stderr);
    let err_recs = ndjson(&resync_err.stdout);
    assert_eq!(
        err_recs.last().and_then(|v| v.get("kind")),
        Some(&json!("resync_required"))
    );
}

// T-F015-008 / REQ-CLI-008 : matrice complète des codes de sortie 0, 2..=8 et champs JSON
#[test]
fn t_f015_008_op_exit_code_matrix_covers_0_and_2_through_8() {
    let daemon = TestDaemon::start();
    let cases = [
        (ErrorCode::InvalidArgument, None, RetryClass::Never, 2_u8),
        (ErrorCode::ProtocolIncompatible, None, RetryClass::Never, 2),
        (ErrorCode::NotFoundOrHidden, None, RetryClass::Never, 2),
        (ErrorCode::AuthenticationFailed, None, RetryClass::Never, 3),
        (ErrorCode::CapabilityDenied, None, RetryClass::Never, 3),
        (ErrorCode::ScopeDenied, None, RetryClass::Never, 3),
        (
            ErrorCode::RevisionConflict,
            None,
            RetryClass::AfterRefresh,
            4,
        ),
        (ErrorCode::IdempotencyConflict, None, RetryClass::Never, 4),
        (ErrorCode::StaleFence, None, RetryClass::Never, 4),
        (
            ErrorCode::ContractViolation,
            Some(ReasonCode::IdempotencyWindowExpired),
            RetryClass::Never,
            4,
        ),
        (
            ErrorCode::BudgetExceeded,
            None,
            RetryClass::AfterHumanDecision,
            6,
        ),
        (
            ErrorCode::IsolationUnavailable,
            None,
            RetryClass::AfterHumanDecision,
            6,
        ),
        (
            ErrorCode::ContractViolation,
            Some(ReasonCode::DoneNotMet),
            RetryClass::AfterHumanDecision,
            6,
        ),
        (
            ErrorCode::OutcomeUnknown,
            None,
            RetryClass::AfterReconciliation,
            7,
        ),
        (
            ErrorCode::ResourceBusy,
            Some(ReasonCode::Backpressure),
            RetryClass::AfterBackoff,
            8,
        ),
        (ErrorCode::RateLimited, None, RetryClass::AfterBackoff, 8),
        (ErrorCode::ResyncRequired, None, RetryClass::AfterRefresh, 8),
        (ErrorCode::InternalFailure, None, RetryClass::Never, 8),
    ];

    for (idx, (code, reason, retry, expected_exit)) in cases.iter().enumerate() {
        let ipc_error = IpcError::new(*code, *reason, "refus matrice F015", *retry);
        daemon.refuse_next_command(Some("PauseMission"), ipc_error);
        let cmd_id = v4(0x5000 + idx as u64).to_string();
        let lineage = daemon.authority_generation().to_string();
        let res = run_unleash(
            daemon.socket_path(),
            &[
                "op",
                "command",
                "PauseMission",
                "--aggregate",
                AGGREGATE,
                "--expected-revision",
                "1",
                "--command-id",
                &cmd_id,
                "--authority-generation",
                &lineage,
            ],
        );
        assert_eq!(res.code, Some(i32::from(*expected_exit)), "{code:?}");
        assert!(res.stdout.is_empty());
        let doc = assert_error_fields(&res.stderr, *expected_exit, code.as_str(), true);
        assert_eq!(doc.get("retry_class"), Some(&json!(retry.as_str())));
        assert_eq!(doc.get("command_id"), Some(&json!(cmd_id)));
    }

    // Code 2 usage local (--payload littéral refusé)
    let bad_arg = run_unleash(
        daemon.socket_path(),
        &["op", "query", "GetOverview", "--payload", "{}"],
    );
    assert_eq!(bad_arg.code, Some(2));
    assert!(bad_arg.stdout.is_empty());
    assert_error_fields(&bad_arg.stderr, 2, "InvalidArgument", false);

    // Code 5 socket absent
    let missing_socket = daemon.dir().join("missing-op.sock");
    let unavailable = run_unleash(&missing_socket, &["op", "query", "GetOverview"]);
    assert_eq!(unavailable.code, Some(5));
    assert!(unavailable.stdout.is_empty());
    assert_error_fields(&unavailable.stderr, 5, "InternalFailure", false);
}
