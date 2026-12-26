// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration `BARB2-188` : persistance atomique du reçu DAM dans `unleash-cli`.
//!
//! Couvre les 48 combinaisons réelles sur disque (4 modes fichier × 3 opérations DAM ×
//! 2 chemins CLI × 2 issues), l'issue `GuardApprovalRequired` (HTTP 409), la préservation
//! d'un registre précédent lors d'une panne de sauvegarde et la garde statique anti-oubli
//! dans `crates/unleash-cli/src/dam.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::error::Error as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempfile::TempDir;
use unleash_cli::dam::{DamReceiptInspectionContext, finalize_dam_grant_command};
use unleash_cli::{CliError, DamOperationWithPersistenceFailureError, DamReceiptMissingError};
use unleash_connectors::{
    ConnectorError, DamGrantExecutionLedger, DamGrantExecutionOutcome, DamGrantOperation,
    DamMandatedGrant,
};
use unleash_domain::TimestampMs;
use uuid::Uuid;

#[derive(Debug, Clone, Copy)]
enum FileMode {
    ParentAbsent,
    RemplacementImpossible,
    Nouveau,
    Precedent,
}

impl FileMode {
    const ALL: [Self; 4] = [
        Self::ParentAbsent,
        Self::RemplacementImpossible,
        Self::Nouveau,
        Self::Precedent,
    ];

    const fn slug(self) -> &'static str {
        match self {
            Self::ParentAbsent => "parent_absent",
            Self::RemplacementImpossible => "remplacement_impossible",
            Self::Nouveau => "nouveau",
            Self::Precedent => "precedent",
        }
    }

    const fn expects_save_ok(self) -> bool {
        matches!(self, Self::Nouveau | Self::Precedent)
    }
}

#[derive(Debug, Clone, Copy)]
struct DamOperationCase {
    slug: &'static str,
    op: DamGrantOperation,
    status: u16,
    state_label: &'static str,
}

const DAM_OPERATIONS: [DamOperationCase; 3] = [
    DamOperationCase {
        slug: "read_metadata",
        op: DamGrantOperation::ReadMetadata,
        status: 200,
        state_label: "ready",
    },
    DamOperationCase {
        slug: "read_content",
        op: DamGrantOperation::ReadContent,
        status: 200,
        state_label: "ready",
    },
    DamOperationCase {
        slug: "propose_metadata",
        op: DamGrantOperation::ProposeMetadata,
        status: 201,
        state_label: "pending",
    },
];

const CLI_PATHS: [&str; 2] = ["execute-grant", "reconcile-grant"];

fn sample_ledger(
    grant_id: Uuid,
    op: DamGrantOperation,
    idempotency_key: &str,
    run_id: &str,
    state_json: &Value,
) -> DamGrantExecutionLedger {
    let workspace_id = Uuid::from_u128(0x1001);
    let asset_id = Uuid::from_u128(0x2002);
    let version_id = Uuid::from_u128(0x3003);
    let grant = DamMandatedGrant::new(
        grant_id,
        workspace_id,
        run_id,
        BTreeSet::from([op]),
        BTreeSet::from([asset_id]),
        10,
        1_048_576,
        TimestampMs::new(1_900_000_000_000),
        false,
    )
    .expect("mandat valide");
    let raw = json!({
        "grants": {
            grant_id.to_string(): grant,
        },
        "executions": {
            idempotency_key: {
                "input": {
                    "workspace_id": workspace_id,
                    "grant_id": grant_id,
                    "run_id": run_id,
                    "asset_id": asset_id,
                    "version_id": version_id,
                    "operation": op.as_str(),
                    "fields": [],
                    "classification": "internal",
                    "parameters_hash": "a".repeat(64),
                    "bytes": 128,
                    "idempotency_key": idempotency_key,
                },
                "request_hash": "b".repeat(64),
                "state": state_json,
                "budget_charged": true,
                "dispatch_count": 1,
            }
        },
        "audit_log": [
            {
                "timestamp_ms": 1_800_000_000_000_i64,
                "kind": "dispatched",
                "grant_id": grant_id,
                "run_id": run_id,
                "idempotency_key": idempotency_key,
                "correlation_id": format!("corr-{idempotency_key}"),
                "detail": format!("operation={}", op.as_str()),
            }
        ]
    });
    serde_json::from_value(raw).expect("désérialisation DamGrantExecutionLedger valide")
}

fn prepare_destination(case_dir: &Path, mode: FileMode, prev_grant_id: Uuid) -> PathBuf {
    fs::create_dir_all(case_dir).expect("création répertoire de cas");
    match mode {
        FileMode::ParentAbsent => case_dir.join("manquant").join("dam-ledger.json"),
        FileMode::RemplacementImpossible => {
            let dir = case_dir.join("repertoire-cible");
            fs::create_dir(&dir).expect("création répertoire cible");
            dir
        }
        FileMode::Nouveau => case_dir.join("dam-ledger.json"),
        FileMode::Precedent => {
            let dest = case_dir.join("dam-ledger.json");
            let prev = sample_ledger(
                prev_grant_id,
                DamGrantOperation::ReadMetadata,
                "idem-precedent",
                "run-precedent",
                &json!({
                    "state": "executed",
                    "status": 200,
                    "payload": { "marker": "precedent" },
                }),
            );
            prev.save_atomic(&dest)
                .expect("préparation fichier précédent");
            dest
        }
    }
}

fn primary_error_for_operation(op: DamOperationCase) -> ConnectorError {
    match op.op {
        DamGrantOperation::ReadMetadata => ConnectorError::ScopeDenied {
            reason: "scope refusé sur read_metadata".to_owned(),
        },
        DamGrantOperation::ReadContent => ConnectorError::ContractViolation {
            reason: "signature réponse DAM invalide sur read_content".to_owned(),
        },
        DamGrantOperation::ProposeMetadata => ConnectorError::OutcomeUnknown {
            operation: "propose_metadata".to_owned(),
            reason: "coupure réseau après dispatch".to_owned(),
        },
    }
}

fn assert_display_forbids_blind_retry(display: &str) {
    let lower = display.to_ascii_lowercase();
    assert!(
        lower.contains("inspecter"),
        "Display doit demander une inspection : {display}"
    );
    assert!(
        lower.contains("ne jamais répéter aveuglément"),
        "Display doit interdire toute répétition aveugle : {display}"
    );
}

#[derive(Default)]
struct MatrixCounters {
    saved_reloaded: usize,
    ok_save_ok: usize,
    err_save_ok: usize,
    ok_save_fail: usize,
    err_save_fail: usize,
}

struct ExpectedFailureContext<'a> {
    cli_path: &'static str,
    idempotency_key: &'a str,
    grant_id: Uuid,
    dest: &'a Path,
}

fn assert_ok_save_fail(
    returned: Result<Value, CliError>,
    expected: &ExpectedFailureContext<'_>,
    correlation_id: &str,
    expected_status: u16,
) {
    let err = returned.expect_err("Ok + save_fail doit retourner DamReceiptMissing");
    let display = err.to_string();
    assert_display_forbids_blind_retry(&display);
    assert!(
        display.contains(expected.cli_path),
        "Display sans operation"
    );
    assert!(
        display.contains(expected.idempotency_key),
        "Display sans idempotency_key"
    );
    assert!(
        display.contains(correlation_id),
        "Display sans correlation_id"
    );
    assert!(
        display.contains(&expected.dest.display().to_string()),
        "Display sans ledger_file"
    );
    assert!(
        display.contains(&expected.grant_id.to_string()),
        "Display double échec doit exposer grant_id : {display}"
    );
    assert!(
        display.to_ascii_lowercase().contains("réponse dam reçue")
            && display
                .to_ascii_lowercase()
                .contains("sauvegarde locale non confirmée"),
        "Display doit distinguer réponse reçue et sauvegarde non confirmée : {display}"
    );
    assert!(
        display.contains(&expected.grant_id.to_string()),
        "Display doit exposer grant_id pour l'opérateur humain : {display}"
    );
    let source_err = err
        .source()
        .and_then(|s| s.downcast_ref::<ConnectorError>())
        .expect("source() doit exposer ConnectorError");
    match &err {
        CliError::DamReceiptMissing(detail) => {
            let DamReceiptMissingError {
                operation: actual_op,
                idempotency_key: actual_key,
                grant_id: actual_grant,
                correlation_id: actual_corr,
                outcome_kind,
                outcome_status,
                evaluation_id,
                audit_ref,
                ledger_file,
                source,
            } = detail.as_ref();
            assert_eq!(*actual_op, expected.cli_path);
            assert_eq!(actual_key, expected.idempotency_key);
            assert_eq!(*actual_grant, Some(expected.grant_id));
            assert_eq!(actual_corr, correlation_id);
            assert_eq!(*outcome_kind, "executed");
            assert_eq!(*outcome_status, expected_status);
            assert_eq!(*evaluation_id, None);
            assert_eq!(*audit_ref, None);
            assert_eq!(ledger_file.as_path(), expected.dest);
            assert_eq!(source_err, source);
        }
        other => panic!("attendu CliError::DamReceiptMissing, observé {other:?}"),
    }
}

fn assert_err_save_fail(
    returned: Result<Value, CliError>,
    expected: &ExpectedFailureContext<'_>,
    expected_primary: &ConnectorError,
) {
    let err =
        returned.expect_err("Err + save_fail doit retourner DamOperationWithPersistenceFailure");
    let display = err.to_string();
    assert!(
        display.starts_with(&expected_primary.to_string()),
        "Display doit préserver l'erreur primaire en tête : {display}"
    );
    assert_display_forbids_blind_retry(&display);
    assert!(
        display.contains(expected.cli_path),
        "Display sans operation"
    );
    assert!(
        display.contains(expected.idempotency_key),
        "Display sans idempotency_key"
    );
    assert!(
        display.contains(&expected.dest.display().to_string()),
        "Display sans ledger_file"
    );
    assert!(
        display.contains(&expected.grant_id.to_string()),
        "Display double échec doit exposer grant_id : {display}"
    );
    let source_err = err
        .source()
        .and_then(|s| s.downcast_ref::<ConnectorError>())
        .expect("source() doit exposer l'erreur primaire ConnectorError");
    assert_eq!(source_err, expected_primary);
    match &err {
        CliError::DamOperationWithPersistenceFailure(detail) => {
            let DamOperationWithPersistenceFailureError {
                operation: actual_op,
                idempotency_key: actual_key,
                grant_id: actual_grant,
                ledger_file,
                primary,
                persistence_error,
            } = detail.as_ref();
            assert_eq!(*actual_op, expected.cli_path);
            assert_eq!(actual_key, expected.idempotency_key);
            assert_eq!(*actual_grant, Some(expected.grant_id));
            assert_eq!(ledger_file.as_path(), expected.dest);
            assert_eq!(primary, expected_primary);
            assert!(
                display.contains(&persistence_error.to_string()),
                "Display doit exposer l'erreur secondaire de persistance : {display}"
            );
        }
        other => {
            panic!("attendu CliError::DamOperationWithPersistenceFailure, observé {other:?}")
        }
    }
}

fn assert_ok_save_ok(
    returned: Result<Value, CliError>,
    expected: &ExpectedFailureContext<'_>,
    op_case: DamOperationCase,
    correlation_id: &str,
    payload: &Value,
) {
    let value = returned.expect("Ok + save_ok doit réussir");
    assert_eq!(value.get("audit_entries"), Some(&json!(1)));
    assert_eq!(
        value.pointer("/outcome/outcome"),
        Some(&json!("executed")),
        "sortie JSON rétrocompatible"
    );
    assert_eq!(
        value.pointer("/outcome/status"),
        Some(&json!(op_case.status))
    );
    assert_eq!(
        value.pointer("/outcome/correlation_id"),
        Some(&json!(correlation_id))
    );
    assert_eq!(value.pointer("/outcome/payload"), Some(payload));

    let reloaded = DamGrantExecutionLedger::load(expected.dest)
        .expect("registre persisté doit se relire depuis le disque");
    assert!(reloaded.grant(expected.grant_id).is_some());
    assert!(reloaded.execution(expected.idempotency_key).is_some());
    assert_eq!(reloaded.audit_log().len(), 1);
}

fn run_matrix_case(
    root: &Path,
    idx: u128,
    mode: FileMode,
    op_case: DamOperationCase,
    cli_path: &'static str,
    is_ok: bool,
    counters: &mut MatrixCounters,
) {
    let case_dir = root.join(format!(
        "{}-{}-{}-{}",
        mode.slug(),
        op_case.slug,
        cli_path,
        is_ok
    ));
    let grant_id = Uuid::from_u128(0xA000 + idx);
    let prev_grant_id = Uuid::from_u128(0xB000 + idx);
    let dest = prepare_destination(&case_dir, mode, prev_grant_id);
    let idempotency_key = format!("idem-{}-{}-{}", op_case.slug, cli_path, idx);
    let correlation_id = format!("corr-{}-{}-{}", op_case.slug, cli_path, idx);
    let payload = json!({
        "operation": op_case.slug,
        "status": op_case.status,
        "state": op_case.state_label,
        "total": 1245,
    });
    let state_json = if is_ok {
        json!({
            "state": "executed",
            "status": op_case.status,
            "payload": payload,
        })
    } else {
        json!({ "state": "outcome_unknown" })
    };
    let ledger = sample_ledger(
        grant_id,
        op_case.op,
        &idempotency_key,
        "run-barb2-188",
        &state_json,
    );
    let expected_primary = primary_error_for_operation(op_case);
    let res = if is_ok {
        Ok(DamGrantExecutionOutcome::Executed {
            status: op_case.status,
            correlation_id: correlation_id.clone(),
            payload: payload.clone(),
        })
    } else {
        Err(expected_primary.clone())
    };
    let ctx = DamReceiptInspectionContext {
        operation: cli_path,
        idempotency_key: idempotency_key.clone(),
        grant_id: Some(grant_id),
        ledger_file: dest.clone(),
    };
    let returned = finalize_dam_grant_command(&ledger, ctx, res);
    let expected = ExpectedFailureContext {
        cli_path,
        idempotency_key: &idempotency_key,
        grant_id,
        dest: &dest,
    };

    match (is_ok, mode.expects_save_ok()) {
        (true, true) => {
            counters.ok_save_ok += 1;
            assert_ok_save_ok(returned, &expected, op_case, &correlation_id, &payload);
            counters.saved_reloaded += 1;
        }
        (false, true) => {
            counters.err_save_ok += 1;
            let err = returned.expect_err("Err + save_ok doit retourner l'erreur métier");
            match err {
                CliError::Connector(actual) => assert_eq!(actual, expected_primary),
                other => panic!("attendu CliError::Connector, observé {other:?}"),
            }
            let reloaded = DamGrantExecutionLedger::load(&dest)
                .expect("registre persisté sur erreur métier doit se relire");
            assert!(reloaded.grant(grant_id).is_some());
            assert!(reloaded.execution(&idempotency_key).is_some());
            counters.saved_reloaded += 1;
        }
        (true, false) => {
            counters.ok_save_fail += 1;
            assert_ok_save_fail(returned, &expected, &correlation_id, op_case.status);
        }
        (false, false) => {
            counters.err_save_fail += 1;
            assert_err_save_fail(returned, &expected, &expected_primary);
        }
    }
}

#[test]
fn barb2_188_matrix_48_real_disk_combinations() {
    let work = TempDir::new().expect("tempdir");
    let mut counters = MatrixCounters::default();
    let mut idx = 0_u128;

    for mode in FileMode::ALL {
        for op_case in DAM_OPERATIONS {
            for cli_path in CLI_PATHS {
                for is_ok in [true, false] {
                    idx += 1;
                    run_matrix_case(
                        work.path(),
                        idx,
                        mode,
                        op_case,
                        cli_path,
                        is_ok,
                        &mut counters,
                    );
                }
            }
        }
    }

    assert_eq!(
        idx, 48,
        "la matrice doit exécuter exactement 48 combinaisons"
    );
    assert_eq!(counters.saved_reloaded, 24);
    assert_eq!(counters.ok_save_ok, 12);
    assert_eq!(counters.err_save_ok, 12);
    assert_eq!(counters.ok_save_fail, 12);
    assert_eq!(counters.err_save_fail, 12);
}

#[test]
fn barb2_188_guard_approval_required_save_failure_preserves_inspection_refs() {
    let work = TempDir::new().expect("tempdir");
    let dest = work.path().join("absent").join("dam-ledger.json");
    let grant_id = Uuid::from_u128(0xC409);
    let ledger = sample_ledger(
        grant_id,
        DamGrantOperation::ProposeMetadata,
        "idem-guard-409",
        "run-guard-409",
        &json!({
            "state": "guard_approval_required",
            "evaluation_id": "eval-guard-409",
            "audit_ref": "audit-guard-409",
        }),
    );
    let outcome = DamGrantExecutionOutcome::GuardApprovalRequired {
        correlation_id: "corr-guard-409".to_owned(),
        evaluation_id: "eval-guard-409".to_owned(),
        audit_ref: "audit-guard-409".to_owned(),
        constraints: json!({ "require_human": true }),
    };

    let err = finalize_dam_grant_command(
        &ledger,
        DamReceiptInspectionContext {
            operation: "execute-grant",
            idempotency_key: "idem-guard-409".to_owned(),
            grant_id: Some(grant_id),
            ledger_file: dest.clone(),
        },
        Ok(outcome),
    )
    .expect_err("GuardApprovalRequired + save_fail doit retourner DamReceiptMissing");

    let guard_display = err.to_string();
    assert_display_forbids_blind_retry(&guard_display);
    assert!(
        guard_display.contains(&grant_id.to_string()),
        "Display HTTP 409 doit exposer grant_id : {guard_display}"
    );
    assert!(
        guard_display.contains("eval-guard-409"),
        "Display HTTP 409 doit exposer evaluation_id : {guard_display}"
    );
    assert!(
        guard_display.contains("audit-guard-409"),
        "Display HTTP 409 doit exposer audit_ref : {guard_display}"
    );
    match err {
        CliError::DamReceiptMissing(detail) => {
            let DamReceiptMissingError {
                operation,
                idempotency_key,
                grant_id: actual_grant,
                correlation_id,
                outcome_kind,
                outcome_status,
                evaluation_id,
                audit_ref,
                ledger_file,
                ..
            } = *detail;
            assert_eq!(operation, "execute-grant");
            assert_eq!(idempotency_key, "idem-guard-409");
            assert_eq!(actual_grant, Some(grant_id));
            assert_eq!(correlation_id, "corr-guard-409");
            assert_eq!(outcome_kind, "guard_approval_required");
            assert_eq!(outcome_status, 409);
            assert_eq!(evaluation_id.as_deref(), Some("eval-guard-409"));
            assert_eq!(audit_ref.as_deref(), Some("audit-guard-409"));
            assert_eq!(ledger_file, dest);
        }
        other => panic!("attendu CliError::DamReceiptMissing, observé {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn barb2_188_precedent_ledger_preserved_intact_when_save_fails() {
    use std::os::unix::fs::PermissionsExt as _;

    struct RestoreDirMode(PathBuf);
    impl Drop for RestoreDirMode {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }

    let work = TempDir::new().expect("tempdir");
    let locked_dir = work.path().join("readonly-ledger-dir");
    fs::create_dir(&locked_dir).expect("création répertoire");
    let dest = locked_dir.join("dam-ledger.json");

    let prev_grant_id = Uuid::from_u128(0xD001);
    let prev_ledger = sample_ledger(
        prev_grant_id,
        DamGrantOperation::ReadMetadata,
        "idem-prev-intact",
        "run-prev-intact",
        &json!({
            "state": "executed",
            "status": 200,
            "payload": { "snapshot": "precedent-intact" },
        }),
    );
    prev_ledger
        .save_atomic(&dest)
        .expect("écriture initiale du registre précédent");
    let raw_before = fs::read(&dest).expect("lecture brute avant échec");

    let _guard = RestoreDirMode(locked_dir.clone());
    fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o500))
        .expect("passage répertoire en lecture seule");

    // Si le processus dispose de droits root contournant 0500, le test bascule sur un contrôle sûr.
    let probe = locked_dir.join(".probe-write");
    if fs::write(&probe, b"x").is_ok() {
        let _ = fs::remove_file(&probe);
        return;
    }

    let next_grant_id = Uuid::from_u128(0xD002);
    let next_ledger = sample_ledger(
        next_grant_id,
        DamGrantOperation::ProposeMetadata,
        "idem-next-failed-save",
        "run-next-failed-save",
        &json!({
            "state": "executed",
            "status": 201,
            "payload": { "state": "pending" },
        }),
    );
    let err = finalize_dam_grant_command(
        &next_ledger,
        DamReceiptInspectionContext {
            operation: "reconcile-grant",
            idempotency_key: "idem-next-failed-save".to_owned(),
            grant_id: Some(next_grant_id),
            ledger_file: dest.clone(),
        },
        Ok(DamGrantExecutionOutcome::Executed {
            status: 201,
            correlation_id: "corr-next-failed-save".to_owned(),
            payload: json!({ "state": "pending" }),
        }),
    )
    .expect_err("échec d'écriture sur répertoire lecture seule doit retourner DamReceiptMissing");

    assert!(matches!(err, CliError::DamReceiptMissing(_)));

    let raw_after = fs::read(&dest).expect("le fichier précédent doit rester lisible");
    assert_eq!(
        raw_after, raw_before,
        "un échec de sauvegarde ultérieure ne doit jamais altérer le registre précédent"
    );
    let reloaded = DamGrantExecutionLedger::load(&dest)
        .expect("le registre précédent doit rester chargeable et intact");
    assert!(reloaded.grant(prev_grant_id).is_some());
    assert!(reloaded.grant(next_grant_id).is_none());
    assert!(reloaded.execution("idem-prev-intact").is_some());
}

#[test]
fn barb2_188_dam_source_never_discards_save_atomic_and_uses_finalizer_on_both_paths() {
    let dam_src_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/dam.rs");
    let source = fs::read_to_string(&dam_src_path).expect("lecture crates/unleash-cli/src/dam.rs");

    assert!(
        !source.contains("let _ = ledger.save_atomic"),
        "crates/unleash-cli/src/dam.rs ne doit jamais écarter le résultat de ledger.save_atomic"
    );

    let reconcile_start = source
        .find("DamCommand::ReconcileGrant")
        .expect("branche DamCommand::ReconcileGrant introuvable");
    let execute_fn_start = source
        .find("async fn run_execute_grant")
        .expect("fonction run_execute_grant introuvable");
    let reconcile_section = &source[reconcile_start..execute_fn_start];
    let execute_section = &source[execute_fn_start..];

    assert!(
        reconcile_section.contains("finalize_dam_grant_command("),
        "DamCommand::ReconcileGrant doit déléguer à finalize_dam_grant_command"
    );
    assert!(
        execute_section.contains("finalize_dam_grant_command("),
        "run_execute_grant doit déléguer à finalize_dam_grant_command"
    );
}
