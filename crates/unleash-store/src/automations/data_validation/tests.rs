// SPDX-License-Identifier: Apache-2.0
//! Synthetic unit records exercise readback integrity only; the public IPC test
//! obtains its report exclusively from the real `ValidateAutomationData` producer.
use super::*;
use serde_json::json;
use unleash_domain::{ReceiptId, Sha256Digest, TimestampMs};
type TestResult = Result<(), Box<dyn std::error::Error>>;

fn fixture()
-> Result<(AutomationDataRevisionRecord, EvaluationReportRecord), Box<dyn std::error::Error>> {
    let checks = json!({
        "schema_version":1,"automation_version_id":"av-unit","automation_mode":"replay",
        "model_policy":"forbidden","separator":"comma","max_rows":100,"row_count":2,
        "headers":["private_header"],"normalized_digest":Sha256Digest::from_bytes(b"normalized"),
        "parameters":{"private_parameter":"private_value"}
    });
    let report = EvaluationReportRecord {
        evaluation_report_id: "aer-data-unit-integrity-fixture".into(),
        subject_kind: "automation_data_revision".into(),
        subject_id: "dr-unit".into(),
        required_checks: serde_json::to_string(&checks)?,
        judge_policy: "deterministic.csv.v1".into(),
        result: "valid".into(),
        content_hash: canonical_sha256(&checks)?,
        created_at_ms: TimestampMs::new(1),
    };
    let revision = AutomationDataRevisionRecord {
        data_revision_id: "dr-unit".into(),
        source_binding_id: "sb-unit".into(),
        parent_data_revision_id: None,
        correction_provenance_ref: None,
        schema_hash: Sha256Digest::from_bytes(b"schema"),
        parser_profile_hash: Sha256Digest::from_bytes(b"profile"),
        content_hash: Sha256Digest::from_bytes(b"CSV source never exposed"),
        row_count: 2,
        validation_receipt_id: ReceiptId::from_u128(1),
        validation_report_id: Some(report.evaluation_report_id.clone()),
        created_at_ms: TimestampMs::new(1),
    };
    Ok((revision, report))
}
#[test]
fn retained_csv_summary_preserves_digest_and_native_verdict_without_data() -> TestResult {
    let (revision, mut report) = fixture()?;
    let projection = retained_report_projection(&revision, &report)?;
    assert_eq!(projection.content_hash, report.content_hash);
    assert_eq!(projection.evaluation_report_id, report.evaluation_report_id);
    assert_eq!(
        projection.validated_binding.model_policy,
        AutomationDataValidationPolicy::Forbidden
    );
    let output = serde_json::to_string(&projection)?;
    for excluded in [
        "private_header",
        "private_parameter",
        "private_value",
        "headers",
        "parameters",
        "required_checks",
    ] {
        assert!(
            !output.contains(excluded),
            "data-bearing field leaked: {excluded}"
        );
    }
    report.result = "invalid".into();
    assert_eq!(
        retained_report_projection(&revision, &report)?.result,
        "invalid"
    );
    Ok(())
}
#[test]
fn retained_csv_summary_rejects_identity_digest_and_judge_divergence() -> TestResult {
    let (revision, report) = fixture()?;
    let mut variants = Vec::new();
    let mut item = report.clone();
    item.subject_kind = "automation_draft".into();
    variants.push(item);
    let mut item = report.clone();
    item.subject_id = "another-revision".into();
    variants.push(item);
    let mut item = report.clone();
    item.evaluation_report_id = "another-report".into();
    variants.push(item);
    let mut item = report.clone();
    item.content_hash = Sha256Digest::from_bytes(b"divergent");
    variants.push(item);
    let mut item = report.clone();
    item.judge_policy = "another-judge".into();
    variants.push(item);
    let mut item = report.clone();
    item.result.clear();
    variants.push(item);
    for changed in variants {
        assert!(matches!(
            retained_report_projection(&revision, &changed),
            Err(StoreError::InvariantViolation(_))
        ));
    }
    let mut missing = revision;
    missing.validation_report_id = None;
    assert!(retained_report_projection(&missing, &report).is_err());
    Ok(())
}
#[test]
fn retained_csv_summary_checks_closed_binding_even_with_matching_digest() -> TestResult {
    let (revision, report) = fixture()?;
    for (field, value) in [
        ("schema_version", json!(2)),
        ("model_policy", json!("allowed_bounded")),
        ("automation_mode", json!("learn")),
        ("row_count", json!(3)),
        ("automation_version_id", json!("")),
        ("extra_field", json!(true)),
    ] {
        let mut checks: Value = serde_json::from_str(&report.required_checks)?;
        checks
            .as_object_mut()
            .ok_or("checks object")?
            .insert(field.into(), value);
        let mut changed = report.clone();
        changed.required_checks = serde_json::to_string(&checks)?;
        changed.content_hash = canonical_sha256(&checks)?;
        assert!(
            retained_report_projection(&revision, &changed).is_err(),
            "{field}"
        );
    }
    let mut checks: Value = serde_json::from_str(&report.required_checks)?;
    checks
        .as_object_mut()
        .ok_or("checks object")?
        .insert("automation_mode".into(), json!("supervised"));
    let mut supervised = report;
    supervised.required_checks = serde_json::to_string(&checks)?;
    supervised.content_hash = canonical_sha256(&checks)?;
    let projection = retained_report_projection(&revision, &supervised)?;
    assert_eq!(
        projection.validated_binding.automation_mode,
        WireAutomationMode::Supervised
    );
    assert_eq!(
        projection.validated_binding.model_policy,
        AutomationDataValidationPolicy::Forbidden
    );
    Ok(())
}
