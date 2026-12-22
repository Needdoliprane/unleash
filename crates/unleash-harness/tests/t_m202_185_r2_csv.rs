// SPDX-License-Identifier: Apache-2.0
//! Tests de non-régression M202 (`185-R2`) pour `FIAB-236`, `FIAB-237`, `FIAB-238`, `FIAB-239`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use unleash_harness::engine::automation::{
    AutomationError, ModelDispatchGate, NullModelPort,
    csv::{
        ColumnType, CsvColumnSchema, CsvParseProfile, CsvSchema, TypedCellValue,
        import_csv_revision,
    },
    replay::{ReconcileCsvConfig, ReconciliationDiscrepancy, execute_reconcile_csv},
};
use unleash_harness::templates::DuplicateKeyPolicy;

fn reconcile_cfg() -> ReconcileCsvConfig {
    ReconcileCsvConfig {
        left_profile: CsvParseProfile::default(),
        right_profile: CsvParseProfile::default(),
        join_key: String::from("id"),
        compare_columns: Vec::new(),
        amount_columns: vec![String::from("minor")],
        duplicate_policy: DuplicateKeyPolicy::Report,
        max_items: 10,
        max_bytes: 4096,
        max_steps: 20,
    }
}

fn multiplicity_table(count: usize) -> Vec<u8> {
    let mut out = String::from("id,minor\nbase,1\n");
    for idx in 0..count {
        let _ = writeln!(out, "009,{}", idx + 10);
    }
    out.into_bytes()
}

/// FIAB-236 : une clé absente ne disparaît plus des écarts quand plusieurs lignes la portent dans l'autre export.
#[test]
fn fiab_236_missing_keys_are_counted_even_if_present_side_has_multiple_rows() {
    let mut failed = Vec::new();
    for left_count in 0..=3 {
        for right_count in 0..=3 {
            let mut port = NullModelPort;
            let mut gate = ModelDispatchGate::forbidden(&mut port);
            let report = execute_reconcile_csv(
                &multiplicity_table(left_count),
                &multiplicity_table(right_count),
                &reconcile_cfg(),
                &mut gate,
            )
            .unwrap();
            let summary = &report.summary;
            let left: BTreeSet<_> = (0..left_count).map(|_| "009").collect();
            let right: BTreeSet<_> = (0..right_count).map(|_| "009").collect();
            let expected = (
                right.difference(&left).count(),
                left.difference(&right).count(),
            );
            let actual = (summary.missing_left_count, summary.missing_right_count);
            let details = report
                .discrepancies
                .iter()
                .filter(|item| {
                    matches!(
                        item,
                        ReconciliationDiscrepancy::MissingInLeft { key, .. }
                            | ReconciliationDiscrepancy::MissingInRight { key, .. }
                            if key == "009"
                    )
                })
                .count();
            assert_eq!(
                summary.duplicate_count,
                usize::from(left_count > 1) + usize::from(right_count > 1)
            );
            assert_eq!(
                summary.matched_count,
                1 + usize::from(left_count == 1 && right_count == 1)
            );
            assert_eq!(
                summary.amount_totals[0].left_total_minor,
                1 + (0..left_count)
                    .map(|idx| i128::try_from(idx).unwrap() + 10)
                    .sum::<i128>()
            );
            assert_eq!(
                summary.amount_totals[0].right_total_minor,
                1 + (0..right_count)
                    .map(|idx| i128::try_from(idx).unwrap() + 10)
                    .sum::<i128>()
            );
            assert_eq!(gate.dispatch_count(), 0);
            if actual != expected || details != expected.0 + expected.1 {
                failed.push((left_count, right_count));
            }
            if left_count > 1 || right_count > 1 {
                let mut block = reconcile_cfg();
                block.duplicate_policy = DuplicateKeyPolicy::Block;
                assert!(
                    execute_reconcile_csv(
                        &multiplicity_table(left_count),
                        &multiplicity_table(right_count),
                        &block,
                        &mut gate,
                    )
                    .is_err()
                );
            }
        }
    }
    assert!(failed.is_empty(), "key-count errors: {failed:?}");
}

/// FIAB-237 : l'unicité numérique vérifie la valeur entière typée tout en préservant les clés textuelles littérales.
#[test]
fn fiab_237_numeric_unique_checks_typed_value_and_text_keys_remain_literal() {
    let mut schema = CsvSchema {
        columns: vec![CsvColumnSchema {
            name: String::from("value"),
            column_type: ColumnType::IdentifierString,
            required: true,
            unique: true,
        }],
        row_id_column: Some(String::from("id")),
    };
    let profile = CsvParseProfile::default();
    let mut bad = Vec::new();
    for (kind, first, second) in [
        (ColumnType::IntegerMinorUnits, "12", "0012"),
        (ColumnType::IntegerMinorUnits, "-0", "+0"),
        (
            ColumnType::IntegerMinorUnits,
            "9007199254740993",
            " 9007199254740993 ",
        ),
        (ColumnType::PositiveQuantity, "12", "+12"),
        (ColumnType::NonNegativeInteger, "0", "00"),
    ] {
        let bytes = format!("id,value\nA,{first}\nB,{second}\n");
        schema.columns[0].column_type = ColumnType::IdentifierString;
        let text = import_csv_revision(bytes.as_bytes(), &profile, Some(&schema), 1, None).unwrap();
        assert_eq!(
            text.rows[0].typed_cells["value"],
            TypedCellValue::Text(first.into())
        );
        assert_eq!(
            text.rows[1].typed_cells["value"],
            TypedCellValue::Text(second.into())
        );

        schema.columns[0].column_type = kind;
        schema.columns[0].unique = false;
        let typed =
            import_csv_revision(bytes.as_bytes(), &profile, Some(&schema), 1, None).unwrap();
        assert_eq!(
            typed.rows[0].typed_cells["value"],
            typed.rows[1].typed_cells["value"]
        );

        schema.columns[0].unique = true;
        let unique = import_csv_revision(bytes.as_bytes(), &profile, Some(&schema), 1, None);
        if !matches!(unique, Err(AutomationError::InputInvalid { .. })) {
            bad.push((first, second));
        }
        assert!(
            import_csv_revision(b"id,value\nA,1\nB,2\n", &profile, Some(&schema), 1, None).is_ok()
        );
    }
    assert!(
        bad.is_empty(),
        "duplicate typed values accepted in unique column: {bad:?}"
    );
}

/// FIAB-238 : un import vide sans en-tête refuse les champs obligatoires ou `row_id` absents.
#[test]
fn fiab_238_headerless_empty_input_rejects_missing_required_field() {
    let profile = CsvParseProfile {
        has_header: false,
        ..CsvParseProfile::default()
    };
    let mut bad = Vec::new();
    for bytes in [b"".as_slice(), b"\xef\xbb\xbf".as_slice()] {
        assert!(
            import_csv_revision(bytes, &profile, None, 1, None)
                .unwrap()
                .headers
                .is_empty()
        );
        for selector in ["required", "row_id", "optional"] {
            let schema = CsvSchema {
                columns: vec![CsvColumnSchema {
                    name: String::from("col_0"),
                    column_type: ColumnType::IdentifierString,
                    required: selector == "required",
                    unique: false,
                }],
                row_id_column: (selector == "row_id").then(|| String::from("col_0")),
            };
            let result = import_csv_revision(bytes, &profile, Some(&schema), 1, None);
            if result.is_ok() != (selector == "optional") {
                bad.push((bytes.len(), selector));
            }
            assert!(import_csv_revision(b"01\n", &profile, Some(&schema), 1, None).is_ok());
        }
    }

    let mut cfg = reconcile_cfg();
    cfg.left_profile = profile.clone();
    cfg.right_profile = profile;
    cfg.join_key = String::from("col_0");
    cfg.amount_columns = vec![String::from("col_1")];
    let mut port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut port);
    let res = execute_reconcile_csv(b"", b"", &cfg, &mut gate);
    assert!(
        res.is_err() && bad.is_empty(),
        "schema checks missed: {bad:?}"
    );
}

/// FIAB-239 : le diagnostic de dépassement `csv_rows` rapporte les lignes de données hors en-tête.
#[test]
fn fiab_239_row_limit_reports_data_rows_and_limit_excluding_header() {
    let mut bad = Vec::new();
    for has_header in [false, true] {
        for max_rows in [0_usize, 1, 2] {
            let profile = CsvParseProfile {
                has_header,
                max_rows,
                ..CsvParseProfile::default()
            };
            let mut data = if has_header {
                String::from("id,note\r\n")
            } else {
                String::new()
            };
            for idx in 0..max_rows {
                let _ = write!(data, "{idx},\"two\nlines\"\r\n");
            }
            let accepted = import_csv_revision(data.as_bytes(), &profile, None, 1, None).unwrap();
            assert_eq!(accepted.rows.len(), max_rows);

            data.push_str("3,extra\r\n");
            let err = import_csv_revision(data.as_bytes(), &profile, None, 1, None).unwrap_err();
            if !matches!(
                err,
                AutomationError::BoundExceeded {
                    resource: "csv_rows",
                    actual,
                    limit
                } if actual == u64::try_from(max_rows + 1).unwrap()
                    && limit == u64::try_from(max_rows).unwrap()
            ) {
                bad.push((has_header, max_rows));
            }
        }
    }
    assert!(bad.is_empty(), "limits counting the header: {bad:?}");
}
