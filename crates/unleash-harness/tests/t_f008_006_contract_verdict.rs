// SPDX-License-Identifier: Apache-2.0
//! T-F008-006 / AC-F008-006 / REQ-CONTRACT-006 — verdict et conséquence de clôture.

use serde_json::json;
use unleash_harness::contract::{
    CompletionDecision, OnUnknown, RuleResult, RuleSeverity, SchemaCheck, SchemaVerdict,
    VerdictStatus, evaluate_completion, evaluate_schema_rule,
};

const REQUIRED_UNKNOWN_BLOCK: RuleResult = RuleResult {
    severity: RuleSeverity::Required,
    on_unknown: OnUnknown::Block,
    status: VerdictStatus::Unknown,
};

const REQUIRED_UNKNOWN_FAIL: RuleResult = RuleResult {
    on_unknown: OnUnknown::Fail,
    ..REQUIRED_UNKNOWN_BLOCK
};

fn assert_completion(rules: &[RuleResult], status: VerdictStatus, completion: CompletionDecision) {
    let verdict = evaluate_completion(rules);
    assert_eq!(verdict.rule_results(), rules);
    assert_eq!(
        (verdict.status(), verdict.completion()),
        (status, completion)
    );
}

#[test]
fn required_failure_overrides_unknown_and_prevents_completion() {
    let failure = RuleResult {
        status: VerdictStatus::Fail,
        ..REQUIRED_UNKNOWN_BLOCK
    };
    for rules in [
        [REQUIRED_UNKNOWN_BLOCK, REQUIRED_UNKNOWN_FAIL, failure],
        [failure, REQUIRED_UNKNOWN_FAIL, REQUIRED_UNKNOWN_BLOCK],
    ] {
        assert_completion(&rules, VerdictStatus::Fail, CompletionDecision::Failed);
    }
}

#[test]
fn schema_pass_with_required_unknown_waits_for_evidence() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "required": ["reported"],
        "properties": {"reported": {"type": "boolean"}}
    });
    let value = json!({"reported": true});
    let check = SchemaCheck {
        schema: &schema,
        instance: &value,
    };
    let shape = evaluate_schema_rule("json_schema", &json!({"target": "output"}), check, check);
    assert_eq!(shape, Ok(SchemaVerdict::Pass));

    let required_pass = RuleResult {
        status: VerdictStatus::Pass,
        ..REQUIRED_UNKNOWN_BLOCK
    };
    assert_completion(
        &[required_pass, REQUIRED_UNKNOWN_BLOCK],
        VerdictStatus::Unknown,
        CompletionDecision::NeedEvidence,
    );
}

#[test]
fn published_fail_policy_overrides_block_without_changing_the_unknown_verdict() {
    let cases: [&[RuleResult]; 3] = [
        &[REQUIRED_UNKNOWN_FAIL],
        &[REQUIRED_UNKNOWN_BLOCK, REQUIRED_UNKNOWN_FAIL],
        &[REQUIRED_UNKNOWN_FAIL, REQUIRED_UNKNOWN_BLOCK],
    ];
    for rules in cases {
        assert_completion(rules, VerdictStatus::Unknown, CompletionDecision::Failed);
    }
}

#[test]
fn informational_rules_do_not_change_the_outcome() {
    let failure = RuleResult {
        severity: RuleSeverity::Informational,
        status: VerdictStatus::Fail,
        ..REQUIRED_UNKNOWN_BLOCK
    };
    let unknown = RuleResult {
        severity: RuleSeverity::Informational,
        ..REQUIRED_UNKNOWN_FAIL
    };
    assert_completion(
        &[failure, unknown],
        VerdictStatus::Pass,
        CompletionDecision::Allowed,
    );
    let required_pass = RuleResult {
        status: VerdictStatus::Pass,
        ..REQUIRED_UNKNOWN_BLOCK
    };
    assert_completion(
        &[failure, required_pass, unknown],
        VerdictStatus::Pass,
        CompletionDecision::Allowed,
    );
}
