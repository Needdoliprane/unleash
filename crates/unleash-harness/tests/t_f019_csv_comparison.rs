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
