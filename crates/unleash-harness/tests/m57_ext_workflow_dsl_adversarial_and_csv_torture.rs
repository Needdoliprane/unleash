// SPDX-License-Identifier: Apache-2.0
//! Extension M57 — Torture CSV RFC 4180 (BOM, CRLF, guillemets imbriqués, Unicode, injection tableur),
//! barrière transitive `ModelPolicy::Forbidden` (`NullModelPort`) sur les 9 types d'appels et détection de secrets littéraux.

#![forbid(unsafe_code)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use unleash_harness::engine::automation::csv::{
    ColumnType, CsvColumnSchema, CsvParseProfile, CsvSchema, TypedCellValue, import_csv_revision,
    neutralize_spreadsheet_cell,
};
use unleash_harness::engine::automation::{
    ModelCallRequest, ModelDispatchGate, ModelRequestKind, NullModelPort,
};
use unleash_harness::templates::contains_literal_secret;

fn invoice_schema() -> CsvSchema {
    CsvSchema {
        columns: vec![
            CsvColumnSchema {
                name: String::from("invoice_id"),
                column_type: ColumnType::IdentifierString,
                required: true,
                unique: true,
            },
            CsvColumnSchema {
                name: String::from("customer"),
                column_type: ColumnType::Text,
                required: true,
                unique: false,
            },
            CsvColumnSchema {
                name: String::from("amount_cents"),
                column_type: ColumnType::IntegerMinorUnits,
                required: true,
                unique: false,
            },
        ],
        row_id_column: Some(String::from("invoice_id")),
    }
}

#[test]
fn m57_ext_csv_rfc4180_torture_bom_crlf_quoted_newlines_unicode_and_spreadsheet_neutralization() {
    let schema = invoice_schema();
    let profile = CsvParseProfile::default();

    // UTF-8 BOM + CRLF + embedded commas/newlines + escaped double quotes + heavy Unicode
    let raw = "\u{feff}invoice_id,customer,amount_cents\r\n\
               INV-001,\"Astérive, « Systèmes »\nÉlodie 🚀\",125000\r\n\
               INV-002,\"Béryl \"\"Conseil\"\" Paris\",48900\r\n";

    let imported = import_csv_revision(raw.as_bytes(), &profile, Some(&schema), 1, None)
        .expect("RFC 4180 torture CSV with BOM/CRLF/quotes/Unicode must parse cleanly");
    assert_eq!(imported.rows.len(), 2);
    assert_eq!(
        imported.rows[0].typed_cells.get("customer"),
        Some(&TypedCellValue::Text(String::from(
            "Astérive, « Systèmes »\nÉlodie 🚀"
        )))
    );
    assert_eq!(
        imported.rows[1].typed_cells.get("customer"),
        Some(&TypedCellValue::Text(String::from(
            "Béryl \"Conseil\" Paris"
        )))
    );
    assert_eq!(
        imported.rows[1].typed_cells.get("amount_cents"),
        Some(&TypedCellValue::Integer(48_900))
    );

    // Deterministic digest: re-importing identical bytes yields identical source & normalized hashes.
    let imported_again =
        import_csv_revision(raw.as_bytes(), &profile, Some(&schema), 1, None).expect("reimport");
    assert_eq!(imported.source_digest, imported_again.source_digest);
    assert_eq!(imported.normalized_digest, imported_again.normalized_digest);

    // Empty CSV (header only, 0 data rows) parses cleanly with 0 rows without panic.
    let empty_rows = import_csv_revision(
        b"invoice_id,customer,amount_cents\n",
        &profile,
        Some(&schema),
        1,
        None,
    )
    .expect("header-only CSV must produce 0 rows");
    assert!(empty_rows.rows.is_empty());

    // Duplicate unique key, unclosed quote, and invalid integer MUST all fail closed.
    let dup_key = b"invoice_id,customer,amount_cents\nINV-001,A,10\nINV-001,B,20\n";
    assert!(import_csv_revision(dup_key, &profile, Some(&schema), 1, None).is_err());
    let bad_quote = b"invoice_id,customer,amount_cents\nINV-BAD,\"unterminated,100\n";
    assert!(import_csv_revision(bad_quote, &profile, Some(&schema), 1, None).is_err());
    let bad_int = b"invoice_id,customer,amount_cents\nINV-BAD,Client,not_a_number\n";
    assert!(import_csv_revision(bad_int, &profile, Some(&schema), 1, None).is_err());

    // Spreadsheet formula injection neutralization (OWASP CSV Injection).
    for dangerous in [
        "=SUM(A1:A9)",
        "+cmd|' /C calc'!A0",
        "-2+3+cmd|' /C calc'!A0",
        "@HYPERLINK(\"https://evil.example\")",
        "\t=1+1",
        "\r=1+1",
    ] {
        let safe = neutralize_spreadsheet_cell(dangerous);
        assert!(
            safe.starts_with('\''),
            "formula cell `{dangerous}` must be neutralized with leading apostrophe, got `{safe}`"
        );
    }
    assert_eq!(
        neutralize_spreadsheet_cell("Astérive Systèmes"),
        "Astérive Systèmes"
    );
}

#[test]
fn m57_ext_model_policy_forbidden_blocks_all_nine_request_kinds_and_secret_detector_catches_canaries()
 {
    let mut port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut port);
    for kind in [
        ModelRequestKind::TextGeneration,
        ModelRequestKind::Vision,
        ModelRequestKind::Embedding,
        ModelRequestKind::Rerank,
        ModelRequestKind::Compaction,
        ModelRequestKind::Summary,
        ModelRequestKind::LocalModel,
        ModelRequestKind::Sampling,
        ModelRequestKind::ReportDrafting,
    ] {
        let req = ModelCallRequest {
            kind,
            caller_step: String::from("step-m57-forbidden"),
            request_ref: String::from("m57-ref"),
            estimated_cost_microusd: 1_000,
        };
        assert!(
            gate.request_call(&req).is_err(),
            "ModelPolicy::Forbidden MUST deny transitive model call kind={kind:?}"
        );
    }
    assert_eq!(gate.denied_attempts().len(), 9);

    for canary in [
        "sk-proj-M57OpenAiSecretCanary1234567890",
        "sk-ant-api03-M57AnthropicCanary1234567890",
        "AIzaSyM57GeminiCanary0123456789abcdef",
        "ghp_M57GitHubPersonalAccessToken1234567890",
        "-----BEGIN PRIVATE KEY-----",
    ] {
        assert!(
            contains_literal_secret(canary),
            "contains_literal_secret must flag `{canary}`"
        );
    }
    assert!(!contains_literal_secret(
        "Astérive Systèmes — Facturation 2026"
    ));
}
