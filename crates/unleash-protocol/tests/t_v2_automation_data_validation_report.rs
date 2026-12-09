// SPDX-License-Identifier: Apache-2.0
//! Closed, bounded wire summary and deterministic official TypeScript generation.
use serde_json::{Value, json};
use unleash_domain::Sha256Digest;
use unleash_protocol::dto::workflows_auto::AutomationDataRevisionProjection;
use unleash_protocol::generate_all_ts_files;
type TestResult = Result<(), Box<dyn std::error::Error>>;
fn revision() -> Value {
    json!({
        "data_revision_id":"dr-wire","source_binding_id":"sb-wire",
        "schema_hash":Sha256Digest::from_bytes(b"schema"),
        "parser_profile_hash":Sha256Digest::from_bytes(b"profile"),
        "content_hash":Sha256Digest::from_bytes(b"source"),
        "row_count":2,"validation_receipt_id":"00000000-0000-0000-0000-000000000001",
        "validation_report":null,"created_at_ms":1
    })
}
fn report() -> Value {
    json!({
        "schema_version":1,"evaluation_report_id":"aer-data-wire","subject_kind":"automation_data_revision",
        "subject_id":"dr-wire","judge_policy":"deterministic.csv.v1","result":"valid",
        "content_hash":Sha256Digest::from_bytes(b"complete checks"),"created_at_ms":2,
        "validated_binding":{"schema_version":1,"automation_version_id":"av-wire","automation_mode":"supervised","model_policy":"forbidden"}
    })
}
#[test]
fn csv_revision_report_is_required_nullable_and_closed() -> TestResult {
    let original = revision();
    let decoded: AutomationDataRevisionProjection = serde_json::from_value(original.clone())?;
    assert_eq!(
        serde_json::to_value(decoded)?.get("validation_report"),
        Some(&Value::Null)
    );
    let mut missing = original.clone();
    missing
        .as_object_mut()
        .ok_or("revision object")?
        .remove("validation_report");
    assert!(serde_json::from_value::<AutomationDataRevisionProjection>(missing).is_err());
    let mut retained = original;
    retained
        .as_object_mut()
        .ok_or("revision object")?
        .insert("validation_report".into(), report());
    let decoded: AutomationDataRevisionProjection = serde_json::from_value(retained.clone())?;
    assert!(decoded.validation_report.is_some());
    for pointer in [
        "",
        "/validation_report",
        "/validation_report/validated_binding",
    ] {
        let mut extra = retained.clone();
        extra
            .pointer_mut(pointer)
            .and_then(Value::as_object_mut)
            .ok_or("object")?
            .insert("extra".into(), json!(true));
        assert!(serde_json::from_value::<AutomationDataRevisionProjection>(extra).is_err());
    }
    let mut forbidden = retained;
    *forbidden
        .pointer_mut("/validation_report/validated_binding/model_policy")
        .ok_or("policy")? = json!("allowed_bounded");
    assert!(serde_json::from_value::<AutomationDataRevisionProjection>(forbidden).is_err());
    Ok(())
}
#[test]
fn csv_revision_typescript_summary_is_deterministic_and_matches_json_wire() -> TestResult {
    let files = generate_all_ts_files();
    assert_eq!(files, generate_all_ts_files());
    for name in [
        "GetAutomationDataRevisionQuery",
        "AutomationDataRevisionProjection",
        "AutomationDataValidationReportProjection",
        "AutomationDataValidationBinding",
        "AutomationDataValidationPolicy",
        "AutomationMode",
    ] {
        let output = files
            .get(&format!("{name}.ts"))
            .ok_or_else(|| format!("missing DTO {name}"))?;
        assert!(!output.contains("bigint"));
        assert!(!output.contains(": any"));
        assert!(!output.contains(": unknown"));
        assert!(
            files
                .get("index.ts")
                .ok_or("index")?
                .contains(&format!("export * from \"./{name}\";"))
        );
    }
    let revision = files
        .get("AutomationDataRevisionProjection.ts")
        .ok_or("revision")?;
    assert!(
        revision.contains("validation_report: AutomationDataValidationReportProjection | null,")
    );
    assert!(!revision.contains("validation_report?:"));
    assert!(revision.contains("content_hash: string,"));
    assert!(revision.contains("row_count: number,"));
    let report = files
        .get("AutomationDataValidationReportProjection.ts")
        .ok_or("report")?;
    assert!(report.contains("evaluation_report_id: string,"));
    assert!(report.contains("created_at_ms: number,"));
    assert!(report.contains("content_hash: string,"));
    assert!(report.contains("validated_binding: AutomationDataValidationBinding,"));
    for excluded in ["headers:", "parameters:", "required_checks:", "rows:"] {
        assert!(!report.contains(excluded));
    }
    assert!(
        files
            .get("AutomationDataValidationPolicy.ts")
            .ok_or("policy")?
            .contains("= \"forbidden\";")
    );
    assert!(
        files
            .get("AutomationMode.ts")
            .ok_or("mode")?
            .contains("= \"replay\" | \"supervised\";")
    );
    Ok(())
}
