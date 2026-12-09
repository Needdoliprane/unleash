// SPDX-License-Identifier: Apache-2.0
//! F006 validation arguments and report projections use the closed IPC shapes.

#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    reason = "Each assertion checks the documented IPC fixture or a changed field"
)]

use serde_json::{Value, json};
use unleash_protocol::{
    GetWorkflowValidationPayload, ValidateWorkflowDraftPayload, WorkflowValidationProjection,
};

const VALIDATE: &str = include_str!("../../../.claude/examples/ipc-validate-workflow-draft.json");
const GET: &str = include_str!("../../../.claude/examples/ipc-get-workflow-validation-query.json");
const VALID: &str =
    include_str!("../../../.claude/examples/ipc-get-workflow-validation-valid-response.json");
const INVALID: &str =
    include_str!("../../../.claude/examples/ipc-get-workflow-validation-invalid-response.json");

#[test]
fn validation_coordinates_require_a_closed_object_and_an_explicit_catalogue_choice() {
    let command: Value = serde_json::from_str(VALIDATE).unwrap();
    let mut payload = command["payload"].clone();
    let retained = serde_json::from_value::<ValidateWorkflowDraftPayload>(payload.clone()).unwrap();
    assert_eq!(serde_json::to_value(retained).unwrap(), payload);

    payload["catalogue_snapshot_ref"] = Value::Null;
    let current = serde_json::from_value::<ValidateWorkflowDraftPayload>(payload.clone()).unwrap();
    assert!(current.catalogue_snapshot_ref.is_none());
    assert_eq!(serde_json::to_value(current).unwrap(), payload);
    let mut missing = payload.clone();
    missing
        .as_object_mut()
        .unwrap()
        .remove("catalogue_snapshot_ref");
    let mut zero_revision = payload.clone();
    zero_revision["draft_revision"] = json!(0);
    let mut overflowing_revision = payload.clone();
    overflowing_revision["draft_revision"] = json!(9_007_199_254_740_992_u64);
    let mut extra = payload.clone();
    extra["digest"] = Value::Null;
    for candidate in [
        missing,
        zero_revision,
        overflowing_revision,
        extra,
        json!([payload["draft_id"], 1, null]),
    ] {
        assert!(
            serde_json::from_value::<ValidateWorkflowDraftPayload>(candidate.clone()).is_err(),
            "unexpected validation arguments: {candidate}"
        );
    }

    let reference = &command["payload"]["catalogue_snapshot_ref"];
    let mut version_two = reference.clone();
    version_two["schema_version"] = json!(2);
    let mut bare_digest = reference.clone();
    bare_digest["digest"] = json!("a".repeat(64));
    let mut extra = reference.clone();
    extra["manifest"] = json!({});
    for candidate in [
        version_two,
        bare_digest,
        extra,
        json!([1, reference["digest"]]),
    ] {
        payload["catalogue_snapshot_ref"] = candidate;
        assert!(
            serde_json::from_value::<ValidateWorkflowDraftPayload>(payload.clone()).is_err(),
            "unexpected catalogue reference: {payload}"
        );
    }

    let query: Value = serde_json::from_str(GET).unwrap();
    let get =
        serde_json::from_value::<GetWorkflowValidationPayload>(query["payload"].clone()).unwrap();
    assert_eq!(serde_json::to_value(get).unwrap(), query["payload"]);
    let id = &query["payload"]["validation_report_id"];
    for candidate in [
        json!([id]),
        json!({"validation_report_id": id, "draft_id": id}),
    ] {
        assert!(serde_json::from_value::<GetWorkflowValidationPayload>(candidate).is_err());
    }
}

#[test]
fn report_projection_preserves_both_documented_outcomes() {
    for fixture in [VALID, INVALID] {
        let response: Value = serde_json::from_str(fixture).unwrap();
        let result = response["result"].clone();
        let report =
            serde_json::from_value::<WorkflowValidationProjection>(result.clone()).unwrap();
        assert_eq!(serde_json::to_value(report).unwrap(), result);
    }
}

#[test]
fn report_projection_rejects_impossible_outcomes_and_open_nested_shapes() {
    let valid: Value = serde_json::from_str(VALID).unwrap();
    let valid = &valid["result"];
    let invalid: Value = serde_json::from_str(INVALID).unwrap();
    let invalid = &invalid["result"];
    let mut invalid_without_diagnostic = invalid.clone();
    invalid_without_diagnostic["diagnostics"] = json!([]);
    let mut invalid_with_digest = invalid.clone();
    invalid_with_digest["normalized_digest"] = invalid["draft_digest"].clone();
    let mut missing_profile = invalid.clone();
    missing_profile
        .as_object_mut()
        .unwrap()
        .remove("workflow_profile");
    let mut sequence_diagnostic = invalid.clone();
    sequence_diagnostic["diagnostics"] = json!([["DuplicateKey", "error", "/nom", "duplicate"]]);
    let mut bad_pointer = invalid.clone();
    bad_pointer["diagnostics"][0]["pointer"] = json!("/nom~2");
    let mut null_valid_bounds = valid.clone();
    null_valid_bounds["bounds"] = Value::Null;
    let mut v1_with_actions = valid.clone();
    v1_with_actions["bounds"]["max_concurrent_action_executions"] = json!(1);
    let mut out_of_range = valid.clone();
    out_of_range["bounds"]["activation_upper_bound"] = json!(100_001);
    let mut open_capabilities = valid.clone();
    open_capabilities["required_capabilities"] = json!(["workspace.read", "workspace.read"]);
    for candidate in [
        invalid_without_diagnostic,
        invalid_with_digest,
        missing_profile,
        sequence_diagnostic,
        bad_pointer,
        null_valid_bounds,
        v1_with_actions,
        out_of_range,
        open_capabilities,
        json!([]),
    ] {
        assert!(
            serde_json::from_value::<WorkflowValidationProjection>(candidate.clone()).is_err(),
            "unexpected validation report: {candidate}"
        );
    }
}
