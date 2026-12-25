// SPDX-License-Identifier: Apache-2.0
//! T-F008-007. Chaque événement run de go test -count=2 ouvre un cas distinct.

use unleash_harness::contract::{CaseCounts, ParseState, parse_go_test_json};

const START: &str = r#"{"Action":"start","Package":"example"}
{"Action":"run","Package":"example","Test":"TestAmount"}
{"Action":"output","Package":"example","Test":"TestAmount","Output":"premier passage"}
{"Action":"pass","Package":"example","Test":"TestAmount"}
{"Action":"run","Package":"example","Test":"TestAmount"}
"#;

#[test]
fn go_count_preserves_two_successes() {
    let report = parse_go_test_json(
        format!(
            "{START}{}",
            r#"{"Action":"pass","Package":"example","Test":"TestAmount"}
{"Action":"pass","Package":"example"}"#
        )
        .as_bytes(),
    );
    assert_eq!(report.parse_state, ParseState::Complete);
    assert_eq!(
        report.counts,
        Some(CaseCounts {
            total: 2,
            passed: 2,
            failed: 0,
            skipped: 0
        })
    );
    assert_eq!(report.cases.len(), 2);
}

#[test]
fn go_count_keeps_the_failure_and_its_own_output() {
    let report = parse_go_test_json(
        format!(
            "{START}{}",
            r#"{"Action":"output","Package":"example","Test":"TestAmount","Output":"second passage"}
{"Action":"fail","Package":"example","Test":"TestAmount"}
{"Action":"fail","Package":"example"}"#
        )
        .as_bytes(),
    );
    assert_eq!(report.parse_state, ParseState::Complete);
    assert_eq!(
        report.counts,
        Some(CaseCounts {
            total: 2,
            passed: 1,
            failed: 1,
            skipped: 0
        })
    );
    assert!(report.has_package_failure);
    assert_eq!(
        report.cases.last().and_then(|case| case.message.as_deref()),
        Some("second passage")
    );
}

#[test]
fn go_count_cannot_borrow_the_first_result_for_an_unfinished_repeat() {
    let report = parse_go_test_json(
        format!("{START}{}", r#"{"Action":"pass","Package":"example"}"#).as_bytes(),
    );
    assert_eq!(report.parse_state, ParseState::Incomplete);
    assert_eq!(report.counts, None);
}
