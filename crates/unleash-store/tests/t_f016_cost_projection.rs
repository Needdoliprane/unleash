// SPDX-License-Identifier: Apache-2.0
//! The `ListReports` cost label must retain an explicitly measured zero.
use serde_json::json;
use unleash_store::reports::summarize_report_costs_value;

#[test]
fn report_cost_distinguishes_a_zero_hold_from_absence() {
    let absent = json!({"status":"complete","coverage":"none_recorded",
        "reported_micros":null,"reserved_micros":null,"unknown_count":0,
        "model_calls_count":0,"by_currency":[]});
    let zero = json!({"status":"complete","coverage":"complete",
        "reported_micros":null,"reserved_micros":0,"unknown_count":0,
        "model_calls_count":0,"by_currency":[{"currency":"USD","reservations_count":1,
        "reported_micros":null,"reserved_micros":0,"unknown_count":0}]});
    assert_eq!(summarize_report_costs_value(&absent), None);
    assert_eq!(
        summarize_report_costs_value(&zero).as_deref(),
        Some("0 µUSD reserved"),
        "réservation nulle rendue absente"
    );
}

#[test]
fn report_cost_keeps_settled_held_and_unknown_separate() {
    for (reported, reserved, unknown, expected) in [
        (Some(0), None, 0, "0 µUSD settled"),
        (None, Some(12), 0, "12 µUSD reserved"),
        (
            Some(219),
            Some(0),
            1,
            "219 µUSD settled, 0 µUSD reserved, 1 unknown",
        ),
        (None, Some(0), 2, "0 µUSD reserved, 2 unknown"),
        (None, None, 1, "1 unknown"),
        (Some(12_500), None, 0, "12500 µUSD settled"),
    ] {
        let v = json!({"coverage":if unknown>0 {"partial"}else{"complete"},
                  "reported_micros":reported,"reserved_micros":reserved,"unknown_count":unknown});
        assert_eq!(
            summarize_report_costs_value(&v).as_deref(),
            Some(expected),
            "{v}"
        );
    }
}

#[test]
fn report_cost_does_not_invent_zero_from_an_empty_section() {
    for section in [
        json!({}),
        json!({"coverage":"none_recorded","reserved_micros":0}),
        json!({"coverage":"complete","reported_micros":null,"reserved_micros":null,"unknown_count":0}),
    ] {
        assert_eq!(summarize_report_costs_value(&section), None);
    }
}
