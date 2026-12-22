// SPDX-License-Identifier: Apache-2.0
//! REQ-AUTO-005, REQ-AUTO-010. Comparisons require the selected columns.

use unleash_harness::engine::automation::csv::CsvParseProfile;
use unleash_harness::engine::automation::replay::{ReconcileCsvConfig, execute_reconcile_csv};
use unleash_harness::engine::automation::{AutomationError, ModelDispatchGate, NullModelPort};
use unleash_harness::templates::DuplicateKeyPolicy;

#[test]
fn explicit_column_must_exist_even_when_its_cells_are_empty() {
    let config = ReconcileCsvConfig {
        left_profile: CsvParseProfile::default(),
        right_profile: CsvParseProfile::default(),
        join_key: "id".into(),
        compare_columns: vec!["note".into()],
        amount_columns: vec!["minor".into()],
        duplicate_policy: DuplicateKeyPolicy::Block,
        max_items: 10,
        max_bytes: 4096,
        max_steps: 20,
    };
    let mut port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut port);
    let empty = b"id,minor,note\n01,9007199254740993,\n";
    let missing = b"id,minor\n01,9007199254740993\n";
    assert!(
        execute_reconcile_csv(empty, empty, &config, &mut gate)
            .is_ok_and(|report| report.all_matched)
    );
    for (left, right) in [
        (missing.as_slice(), empty.as_slice()),
        (empty.as_slice(), missing.as_slice()),
        (missing.as_slice(), missing.as_slice()),
        (b"id,minor\n".as_slice(), b"id,minor,note\n".as_slice()),
    ] {
        let result = execute_reconcile_csv(left, right, &config, &mut gate);
        assert!(
            matches!(&result, Err(AutomationError::InputInvalid { message }) if message.contains("note")),
            "Missing selected column was not reported: {result:?}"
        );
    }
}

// T-F019-005 / REQ-AUTO-015. A duplicated selection must not invent discrepancies or totals.
#[test]
fn repeated_column_names_count_each_invoice_difference_only_once() {
    use unleash_harness::templates::{
        GuidedTemplateId, GuidedTemplateParams, validate_template_params,
    };

    let parameters = serde_json::json!({
        "left_source": "a.csv", "right_source": "b.csv", "join_key": "id",
        "compare_columns": ["note","status","note"],
        "amount_columns": ["tax","net","tax"]
    });
    let GuidedTemplateParams::ReconcileCsv(params) =
        validate_template_params(GuidedTemplateId::ReconcileCsv, &parameters)
            .expect("guided input")
    else {
        unreachable!()
    };
    let config = ReconcileCsvConfig {
        left_profile: CsvParseProfile::default(),
        right_profile: CsvParseProfile::default(),
        join_key: params.join_key,
        compare_columns: params.compare_columns,
        amount_columns: params.amount_columns,
        duplicate_policy: params.duplicate_policy,
        max_items: 10,
        max_bytes: 4096,
        max_steps: 20,
    };
    let left = b"id,note,status,tax,net\n01,A,OK,10,90\n02,B,OK,20,180\n";
    let right = b"id,note,status,tax,net\n01,C,OK,10,90\n02,B,OK,25,180\n";
    let mut port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut port);
    let report = execute_reconcile_csv(left, right, &config, &mut gate).expect("report");
    let totals: Vec<_> = report
        .summary
        .amount_totals
        .iter()
        .map(|t| {
            (
                t.column.as_str(),
                t.left_total_minor,
                t.right_total_minor,
                t.delta_minor,
            )
        })
        .collect();
    assert_eq!(report.summary.mismatch_count, 2); // 01.note and 02.tax
    assert_eq!(report.discrepancies.len(), 2);
    assert_eq!(totals, vec![("tax", 30, 35, -5), ("net", 270, 270, 0)]);
    assert_eq!(report.compare_columns, ["note", "status"]);
    assert_eq!(report.amount_columns, ["tax", "net"]);
    assert_eq!(gate.dispatch_count(), 0);
}
