// SPDX-License-Identifier: Apache-2.0
//! Tests TDD pour FUN-013 (F008 / REQ-CONTRACT-005 & REQ-CONTRACT-007) :
//! - Validation de définition/profil de contrat (`definition.rs`)
//! - Parseurs bornés `JUnit` XML & Go Test JSON (`parsers`)
//! - Binding d'exécution scellé et correspondance d'exécution (`execution.rs`)
//! - Prédicats fermés de vérité claim vs observation (`claims.rs`)

#![expect(
    clippy::expect_used,
    reason = "Les fixtures et assertions de preuve utilisent expect pour les erreurs inattendues"
)]

use std::fmt::Write as _;

use serde_json::{Value, json};
use unleash_domain::Sha256Digest;
use unleash_harness::contract::claims::{
    ClaimProposition, ClaimTruthDisposition, ContractClaim, evaluate_claim_evidence_links,
    evaluate_claim_predicate, parse_claim_value,
};
use unleash_harness::contract::definition::{
    ClosedPredicateId, ContractDefinitionError, MAX_CONTRACT_BYTES, MAX_CONTRACT_RULES,
    PredicateRef, ValidatorCatalogVersion, canonical_rfc8785_sha256,
    validate_contract_definition_bytes, validate_contract_definition_value,
    validate_contract_profile_bytes, verify_contract_against_profile,
};
use unleash_harness::contract::execution::{
    ActivationRef, AuthorityKind, AuthorityRef, CommandSpec, ExecutionMatchDisposition,
    ExecutionMatchReason, ExpectedTestExecution, ObservationMetadata, ObservedExecutionResult,
    ProcessState, ResultPolicy, SealedCursor, SealedExecutionBinding, SnapshotKind, SnapshotRef,
    SubjectRef, TestExecutionObservation, VersionedId, evaluate_test_execution_matches,
    observe_from_parsed_report,
};
use unleash_harness::contract::parsers::{
    MAX_TEST_OUTPUT_BYTES, ParseState, TestCaseOutcome, parse_test_report,
};
use unleash_harness::contract::{
    CompletionDecision, OnUnknown, RuleResult, RuleSeverity, VerdictStatus, evaluate_completion,
};

const FIXTURE_EXPECTED_EXEC: &str =
    include_str!("../../../.claude/examples/expected-test-execution.json");
const FIXTURE_BINDING: &str =
    include_str!("../../../.claude/examples/expected-execution-binding.json");
const FIXTURE_OBSERVATION: &str =
    include_str!("../../../.claude/examples/test-execution-observation.json");
const FIXTURE_CLAIM: &str = include_str!("../../../.claude/examples/contract-claim.json");
const FIXTURE_SKILL: &str = include_str!("../../../.claude/examples/test-verification-skill.json");
const FIXTURE_PROFILE: &str =
    include_str!("../../../.claude/examples/test-verification-contract-profile.json");

fn load_fixture_exec_and_binding() -> (
    ExpectedTestExecution,
    SealedExecutionBinding,
    TestExecutionObservation,
    ContractClaim,
) {
    let expected: ExpectedTestExecution =
        serde_json::from_str(FIXTURE_EXPECTED_EXEC).expect("expected-test-execution fixture");
    let binding: SealedExecutionBinding =
        serde_json::from_str(FIXTURE_BINDING).expect("expected-execution-binding fixture");
    let observation: TestExecutionObservation =
        serde_json::from_str(FIXTURE_OBSERVATION).expect("test-execution-observation fixture");
    let claim_val: Value = serde_json::from_str(FIXTURE_CLAIM).expect("contract-claim fixture");
    let claim = parse_claim_value(&claim_val).expect("parse contract-claim fixture");
    (expected, binding, observation, claim)
}

#[test]
fn t_definition_validates_examples_and_profile_digest() {
    let skill: Value = serde_json::from_str(FIXTURE_SKILL).expect("skill fixture");
    let contract_val = skill.get("contract").expect("skill.contract");
    let validated = validate_contract_definition_value(contract_val, ValidatorCatalogVersion::V2)
        .expect("test-verification-skill contract must validate under v2 catalog");
    assert_eq!(
        validated.digest,
        canonical_rfc8785_sha256(contract_val).expect("rfc8785 digest")
    );
    assert_eq!(validated.contract_id, "contract.repository.verify-tests");
    assert_eq!(
        validated.required_expectation_slots,
        vec![String::from("workspace-tests")]
    );
    assert_eq!(
        validated.required_catalog_version,
        ValidatorCatalogVersion::V2
    );

    let profile = validate_contract_profile_bytes(FIXTURE_PROFILE.as_bytes())
        .expect("test-verification-contract-profile must validate");
    verify_contract_against_profile(
        &validated,
        &profile,
        skill.get("input_schema").expect("input_schema"),
        skill.get("output_schema").expect("output_schema"),
    )
    .expect("skill contract matches its published profile");
}

#[test]
fn t_definition_enforces_size_depth_and_rule_bounds() {
    let oversized_str = "a".repeat(MAX_CONTRACT_BYTES + 16);
    let oversized_json =
        format!(r#"{{"contract_id":"c","version":1,"rules":[],"pad":"{oversized_str}"}}"#);
    assert!(matches!(
        validate_contract_definition_bytes(oversized_json.as_bytes(), ValidatorCatalogVersion::V2),
        Err(ContractDefinitionError::SchemaLimitExceeded(_))
    ));
    assert!(matches!(
        validate_contract_profile_bytes(oversized_json.as_bytes()),
        Err(ContractDefinitionError::SchemaLimitExceeded(_))
    ));

    let mut deep = String::new();
    for _ in 0..70 {
        deep.push_str(r#"{"a":"#);
    }
    deep.push('1');
    for _ in 0..70 {
        deep.push('}');
    }
    assert!(matches!(
        validate_contract_definition_bytes(deep.as_bytes(), ValidatorCatalogVersion::V2),
        Err(ContractDefinitionError::SchemaLimitExceeded(_))
    ));

    let too_many_rules: Vec<Value> = (0..=MAX_CONTRACT_RULES)
        .map(|i| {
            json!({
                "id": format!("rule-{i}"),
                "validator": "json_schema",
                "phase": "completion",
                "severity": "required",
                "on_unknown": "block",
                "parameters": {"target": "output"}
            })
        })
        .collect();
    let too_many = json!({
        "contract_id": "contract.too-many",
        "version": 1,
        "rules": too_many_rules
    });
    assert!(matches!(
        validate_contract_definition_value(&too_many, ValidatorCatalogVersion::V2),
        Err(ContractDefinitionError::SchemaLimitExceeded(_))
    ));
}

#[test]
fn t_definition_rejects_unknown_validators_and_bad_phases() {
    let skill: Value = serde_json::from_str(FIXTURE_SKILL).expect("skill fixture");
    let contract_val = skill.get("contract").expect("skill.contract");

    assert!(matches!(
        validate_contract_definition_value(contract_val, ValidatorCatalogVersion::V1),
        Err(ContractDefinitionError::UnknownValidator(_))
    ));

    let unknown_val = json!({
        "contract_id": "contract.bad-val",
        "version": 1,
        "rules": [{
            "id": "r1",
            "validator": "freeform_llm_judge",
            "phase": "completion",
            "severity": "required",
            "on_unknown": "block",
            "parameters": {"target": "output"}
        }]
    });
    assert!(matches!(
        validate_contract_definition_value(&unknown_val, ValidatorCatalogVersion::V2),
        Err(ContractDefinitionError::UnknownValidator(_))
    ));

    let bad_phase = json!({
        "contract_id": "contract.bad-phase",
        "version": 1,
        "rules": [{
            "id": "r1",
            "validator": "test_execution_matches",
            "phase": "input",
            "severity": "required",
            "on_unknown": "block",
            "parameters": {
                "observation_pointer": "/output/observation_id",
                "expectation_slot": "workspace-tests"
            }
        }]
    });
    assert!(matches!(
        validate_contract_definition_value(&bad_phase, ValidatorCatalogVersion::V2),
        Err(ContractDefinitionError::InvalidRuleParameters(_))
    ));
}

#[test]
fn t_definition_rejects_pointer_slots_predicates_and_unsafe_pointers() {
    let pointer_slot = json!({
        "contract_id": "contract.bad-slot",
        "version": 1,
        "rules": [{
            "id": "r1",
            "validator": "test_execution_matches",
            "phase": "completion",
            "severity": "required",
            "on_unknown": "block",
            "parameters": {
                "observation_pointer": "/output/observation_id",
                "expectation_slot": "/output/chosen_slot"
            }
        }]
    });
    assert!(matches!(
        validate_contract_definition_value(&pointer_slot, ValidatorCatalogVersion::V2),
        Err(ContractDefinitionError::InvalidRuleParameters(_))
    ));

    let bad_pred = json!({
        "contract_id": "contract.bad-pred",
        "version": 1,
        "rules": [{
            "id": "r1",
            "validator": "claim_predicate_matches",
            "phase": "completion",
            "severity": "required",
            "on_unknown": "block",
            "parameters": {
                "claim_pointer": "/output/claim_id",
                "expectation_slot": "workspace-tests",
                "predicate_ref": {"id": "process.exit_code", "version": 2}
            }
        }]
    });
    assert!(matches!(
        validate_contract_definition_value(&bad_pred, ValidatorCatalogVersion::V2),
        Err(ContractDefinitionError::UnknownClaimPredicate { .. })
    ));

    let output_exp_ptr = json!({
        "contract_id": "contract.bad-ptr",
        "version": 1,
        "rules": [{
            "id": "r1",
            "validator": "artifact_digest",
            "phase": "completion",
            "severity": "required",
            "on_unknown": "block",
            "parameters": {
                "output_pointer": "/output/file",
                "expected_digest_pointer": "/output/forged_digest"
            }
        }]
    });
    assert!(matches!(
        validate_contract_definition_value(&output_exp_ptr, ValidatorCatalogVersion::V2),
        Err(ContractDefinitionError::InvalidRuleParameters(_))
    ));

    let bad_root_ptr = json!({
        "contract_id": "contract.bad-root",
        "version": 1,
        "rules": [{
            "id": "r1",
            "validator": "artifact_present",
            "phase": "completion",
            "severity": "required",
            "on_unknown": "block",
            "parameters": {"output_pointer": "/secret/token"}
        }]
    });
    assert!(matches!(
        validate_contract_definition_value(&bad_root_ptr, ValidatorCatalogVersion::V2),
        Err(ContractDefinitionError::InvalidRuleParameters(_))
    ));
}

#[test]
fn t_junit_xml_parser_handles_pass_fail_skip_and_rejects_xxe_doctype_oversized() {
    // 1. Valid pass across <testsuites>/<testsuite> (nextest / pytest / surefire style)
    let pass_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="nextest-run" tests="2" failures="0" errors="0">
  <testsuite name="unit" tests="2" failures="0" errors="0" skipped="0">
    <testcase name="test_alpha" classname="crate::mod_a" time="0.01"/>
    <testcase name="test_beta" classname="crate::mod_a" time="0.02">
      <system-out>all good &amp; verified</system-out>
    </testcase>
  </testsuite>
</testsuites>"#;
    let parsed = parse_test_report("parser.junit-xml", 1, pass_xml);
    assert_eq!(parsed.parse_state, ParseState::Complete);
    let counts = parsed.counts.expect("complete counts");
    assert_eq!(counts.total, 2);
    assert_eq!(counts.passed, 2);
    assert_eq!(counts.failed, 0);
    assert_eq!(counts.skipped, 0);
    assert_eq!(parsed.cases.len(), 2);
    assert_eq!(parsed.cases.first().expect("case 0").name, "test_alpha");
    assert_eq!(
        parsed.cases.first().expect("case 0").outcome,
        TestCaseOutcome::Passed
    );

    // 2. Failures, errors, skipped + CDATA message extraction
    let mixed_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<testsuite name="suite" tests="4" failures="1" errors="1" skipped="1">
  <testcase name="t_pass" classname="pkg.A"/>
  <testcase name="t_fail" classname="pkg.A">
    <failure message="assertion failed" type="AssertError"><![CDATA[expected 1 != 2]]></failure>
  </testcase>
  <testcase name="t_err" classname="pkg.B">
    <error message="panic in setup">thread panicked</error>
  </testcase>
  <testcase name="t_skip" classname="pkg.B">
    <skipped message="feature disabled"/>
  </testcase>
</testsuite>"#;
    let mixed = parse_test_report("parser.junit-xml", 1, mixed_xml);
    assert_eq!(mixed.parse_state, ParseState::Complete);
    let m_counts = mixed.counts.expect("mixed counts");
    assert_eq!(m_counts.total, 4);
    assert_eq!(m_counts.passed, 1);
    assert_eq!(m_counts.failed, 2); // failure + error
    assert_eq!(mixed.errored_count, 1);
    assert_eq!(m_counts.skipped, 1);
    let case_1 = mixed.cases.get(1).expect("case 1");
    assert_eq!(case_1.outcome, TestCaseOutcome::Failed);
    assert!(
        case_1
            .message
            .as_deref()
            .is_some_and(|m| m.contains("assertion failed"))
    );
    assert_eq!(
        mixed.cases.get(2).expect("case 2").outcome,
        TestCaseOutcome::Errored
    );
    assert_eq!(
        mixed.cases.get(3).expect("case 3").outcome,
        TestCaseOutcome::Skipped
    );

    // 3. XXE / DOCTYPE / ENTITY / custom entity bomb rejected fail-closed
    let xxe_xml = br#"<?xml version="1.0"?>
<!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]>
<testsuite name="x" tests="1"><testcase name="&xxe;"/></testsuite>"#;
    let xxe = parse_test_report("parser.junit-xml", 1, xxe_xml);
    assert_ne!(xxe.parse_state, ParseState::Complete);
    assert!(xxe.counts.is_none());

    let custom_entity_xml =
        br#"<testsuite name="x" tests="1"><testcase name="&lol9;"/></testsuite>"#;
    let custom = parse_test_report("parser.junit-xml", 1, custom_entity_xml);
    assert_ne!(custom.parse_state, ParseState::Complete);
    assert!(custom.counts.is_none());
}

#[test]
fn t_junit_xml_parser_rejects_oversized_deep_and_mismatched_summaries() {
    let huge = vec![b' '; MAX_TEST_OUTPUT_BYTES + 1];
    let huge_parsed = parse_test_report("parser.junit-xml", 1, &huge);
    assert_eq!(huge_parsed.parse_state, ParseState::Unavailable);
    assert!(huge_parsed.counts.is_none());

    let mut deep_xml = String::from("<testsuites>");
    for _ in 0..70 {
        deep_xml.push_str("<testsuite name=\"d\">");
    }
    deep_xml.push_str("<testcase name=\"t\"/>");
    for _ in 0..70 {
        deep_xml.push_str("</testsuite>");
    }
    deep_xml.push_str("</testsuites>");
    let deep = parse_test_report("parser.junit-xml", 1, deep_xml.as_bytes());
    assert_eq!(deep.parse_state, ParseState::Unavailable);
    assert!(deep.counts.is_none());

    let mismatch_xml = br#"<testsuite name="x" tests="3" failures="0">
  <testcase name="only_one"><failure message="boom"/></testcase>
</testsuite>"#;
    let mismatch = parse_test_report("parser.junit-xml", 1, mismatch_xml);
    assert_eq!(mismatch.parse_state, ParseState::Incomplete);
    assert!(mismatch.counts.is_none());
}

#[test]
fn t_junit_xml_parser_rejects_oom_amplification_nested_suites_and_bad_pi() {
    // 1. Amplification mémoire <testsuite name="...100 KiB..."> : suite bornée <= 512 octets
    let long_suite = "s".repeat(100 * 1024);
    let mut xml_small_batch = format!(r#"<testsuite name="{long_suite}" tests="10">"#);
    for i in 0..10 {
        let _ = write!(xml_small_batch, r#"<testcase name="case_{i}"/>"#);
    }
    xml_small_batch.push_str("</testsuite>");
    let bounded = parse_test_report("parser.junit-xml", 1, xml_small_batch.as_bytes());
    assert_eq!(bounded.parse_state, ParseState::Complete);
    for c in &bounded.cases {
        assert!(c.suite.as_deref().is_some_and(|s| s.len() <= 512));
    }

    // 40_000 cas avec nom/suite de 512 octets => > 16 Mio retenus (même dans < 4 Mio XML) => Unavailable
    let suite_512 = "a".repeat(512);
    let mut xml_oom = format!(r#"<testsuite name="{suite_512}" tests="40000">"#);
    for _ in 0..40_000 {
        xml_oom.push_str(r#"<testcase name="x"/>"#);
    }
    xml_oom.push_str("</testsuite>");
    assert!(xml_oom.len() <= MAX_TEST_OUTPUT_BYTES);
    let oom = parse_test_report("parser.junit-xml", 1, xml_oom.as_bytes());
    assert_eq!(oom.parse_state, ParseState::Unavailable);
    assert!(oom.counts.is_none());

    // 2. <testsuite> imbriqué : validation stricte à chaque niveau + roll-up valide
    let nested_bad = br#"<testsuite name="outer" tests="99" failures="0">
  <testsuite name="inner" tests="1" failures="0">
    <testcase name="t1"/>
  </testsuite>
</testsuite>"#;
    let bad_outer = parse_test_report("parser.junit-xml", 1, nested_bad);
    assert_eq!(bad_outer.parse_state, ParseState::Incomplete);
    assert!(bad_outer.counts.is_none());

    let nested_bad_inner = br#"<testsuite name="outer" tests="1" failures="0">
  <testsuite name="inner" tests="5" failures="0">
    <testcase name="t1"/>
  </testsuite>
</testsuite>"#;
    let bad_inner = parse_test_report("parser.junit-xml", 1, nested_bad_inner);
    assert_eq!(bad_inner.parse_state, ParseState::Incomplete);

    let nested_ok = br#"<testsuites tests="2" failures="1" errors="0" skipped="0">
  <testsuite name="outer" tests="2" failures="1" errors="0" skipped="0">
    <testcase name="direct_pass"/>
    <testsuite name="inner" tests="1" failures="1" errors="0" skipped="0">
      <testcase name="child_fail"><failure message="boom"/></testcase>
    </testsuite>
  </testsuite>
</testsuites>"#;
    let ok_nested = parse_test_report("parser.junit-xml", 1, nested_ok);
    assert_eq!(ok_nested.parse_state, ParseState::Complete);
    let counts = ok_nested.counts.expect("nested counts");
    assert_eq!(counts.total, 2);
    assert_eq!(counts.passed, 1);
    assert_eq!(counts.failed, 1);

    // 3. <testsuites> imbriqué et <testsuite> dans <testcase> interdits
    let nested_ts =
        br#"<testsuites><testsuites><testsuite name="x" tests="0"/></testsuites></testsuites>"#;
    assert_eq!(
        parse_test_report("parser.junit-xml", 1, nested_ts).parse_state,
        ParseState::Unavailable
    );
    let suite_in_case =
        br#"<testsuite name="x"><testcase name="c"><testsuite name="y"/></testcase></testsuite>"#;
    assert_eq!(
        parse_test_report("parser.junit-xml", 1, suite_in_case).parse_state,
        ParseState::Unavailable
    );

    // 4. <?xml-stylesheet ...?> ne doit pas être confondu avec <?xml ...?>
    let bad_pi =
        br#"<?xml-stylesheet type="text/xsl" href="evil.xsl"?><testsuite name="x" tests="0"/>"#;
    assert_eq!(
        parse_test_report("parser.junit-xml", 1, bad_pi).parse_state,
        ParseState::Unavailable
    );
}

#[test]
fn t_go_test_json_parser_rejects_build_output_only_and_multi_pkg_missing_terminal() {
    // 1. Flux ne contenant que `build-output` -> Incomplete (jamais Complete)
    let build_output_only = br#"{"Time":"2026-12-01T10:00:00Z","Action":"build-output","ImportPath":"example/pkg","Output":"compiling...\n"}
{"Time":"2026-12-01T10:00:00Z","Action":"build-output","ImportPath":"example/pkg","Output":"done compiling\n"}"#;
    let res_build_only = parse_test_report("parser.go-test-json", 1, build_output_only);
    assert_eq!(res_build_only.parse_state, ParseState::Incomplete);
    assert!(res_build_only.counts.is_none());

    // 2. Un paquet en `build-fail` NE doit pas court-circuiter l'exigence d'état terminal des autres paquets
    let mixed_pkg_missing = br#"{"Action":"build-fail","ImportPath":"example/broken"}
{"Action":"start","Package":"example/other"}
{"Action":"run","Package":"example/other","Test":"TestOne"}
{"Action":"pass","Package":"example/other","Test":"TestOne"}"#;
    let res_mixed = parse_test_report("parser.go-test-json", 1, mixed_pkg_missing);
    assert_eq!(res_mixed.parse_state, ParseState::Incomplete);
    assert!(res_mixed.counts.is_none());

    // 3. Quand l'autre paquet termine normalement malgré un `build-fail` distinct, Complete + has_package_failure
    let mixed_pkg_ok = br#"{"Action":"build-fail","ImportPath":"example/broken"}
{"Action":"start","Package":"example/other"}
{"Action":"run","Package":"example/other","Test":"TestOne"}
{"Action":"pass","Package":"example/other","Test":"TestOne"}
{"Action":"pass","Package":"example/other"}"#;
    let res_ok = parse_test_report("parser.go-test-json", 1, mixed_pkg_ok);
    assert_eq!(res_ok.parse_state, ParseState::Complete);
    assert!(res_ok.has_package_failure);
    assert_eq!(res_ok.counts.expect("counts").passed, 1);
}

#[test]
fn t_definition_rejects_duplicate_json_keys_and_duplicate_required_rules() {
    let dup_contract = br#"{"contract_id":"c.dup","contract_id":"c.other","version":1,"rules":[{"id":"r1","validator":"json_schema","phase":"completion","severity":"required","on_unknown":"block","parameters":{"target":"output"}}]}"#;
    assert!(matches!(
        validate_contract_definition_bytes(dup_contract, ValidatorCatalogVersion::V2),
        Err(ContractDefinitionError::InvalidJson(_))
    ));

    let dup_nested = br#"{"contract_id":"c.dup","version":1,"rules":[{"id":"r1","validator":"json_schema","phase":"completion","severity":"required","on_unknown":"block","parameters":{"target":"input","target":"output"}}]}"#;
    assert!(matches!(
        validate_contract_definition_bytes(dup_nested, ValidatorCatalogVersion::V2),
        Err(ContractDefinitionError::InvalidJson(_))
    ));

    let dup_profile_bytes = br#"{"schema_version":"unleash.contract-profile.v1","schema_version":"unleash.contract-profile.v1","profile_id":"p1","version":1,"canonicalization":"RFC8785","input_schema_sha256":"0000000000000000000000000000000000000000000000000000000000000000","output_schema_sha256":"0000000000000000000000000000000000000000000000000000000000000000","required_rules":[{"id":"r1","sha256":"0000000000000000000000000000000000000000000000000000000000000000"}],"allowed_extension_validators":[],"execution_versions":{"compiler":{"id":"workflow-compiler","version":1},"evaluator":{"id":"contract-evaluator","version":1},"validator_catalog":{"id":"validator-catalog","version":1}}}"#;
    assert!(matches!(
        validate_contract_profile_bytes(dup_profile_bytes),
        Err(ContractDefinitionError::InvalidJson(_))
    ));

    let dup_rule_id_profile = br#"{"schema_version":"unleash.contract-profile.v1","profile_id":"p1","version":1,"canonicalization":"RFC8785","input_schema_sha256":"0000000000000000000000000000000000000000000000000000000000000000","output_schema_sha256":"0000000000000000000000000000000000000000000000000000000000000000","required_rules":[{"id":"r1","sha256":"0000000000000000000000000000000000000000000000000000000000000000"},{"id":"r1","sha256":"1111111111111111111111111111111111111111111111111111111111111111"}],"allowed_extension_validators":[],"execution_versions":{"compiler":{"id":"workflow-compiler","version":1},"evaluator":{"id":"contract-evaluator","version":1},"validator_catalog":{"id":"validator-catalog","version":1}}}"#;
    assert!(matches!(
        validate_contract_profile_bytes(dup_rule_id_profile),
        Err(ContractDefinitionError::InvalidContractProfile(_))
    ));
}

#[test]
fn t_execution_binding_validate_parser_mismatch_and_strict_claim_schema() {
    let (expected, binding, observation, _claim) = load_fixture_exec_and_binding();

    // 1. SealedExecutionBinding::validate rejette un stream_id non UUID, rule_ids dupliqués, seq=0
    binding.validate().expect("fixture binding valid");
    let mut bad_uuid = binding.clone();
    bad_uuid.sealed_cursor.stream_id = String::from("not-a-uuid");
    assert!(bad_uuid.validate().is_err());
    assert_eq!(
        bad_uuid.verify_against_expectation(&expected),
        Err(ExecutionMatchReason::EvidenceProjectionInvalid)
    );

    let mut dup_rules = binding.clone();
    dup_rules.rule_ids = vec![String::from("r1"), String::from("r1")];
    assert!(dup_rules.validate().is_err());

    // 2. observe_from_parsed_report doit refuser un parser_ref divergent du rapport parsé
    let go_parsed = parse_test_report(
        "parser.go-test-json",
        1,
        br#"{"Action":"start","Package":"p"}
{"Action":"run","Package":"p","Test":"T1"}
{"Action":"pass","Package":"p","Test":"T1"}
{"Action":"pass","Package":"p"}"#,
    );
    let parser_mismatch = observe_from_parsed_report(
        String::from("obs-mismatch"),
        VersionedId {
            id: String::from("harness.runner"),
            version: 1,
        },
        &binding,
        expected.command.clone(),
        ProcessState::Exited,
        Some(0),
        &go_parsed,
    );
    assert!(parser_mismatch.is_err());

    // 3. ObservationMetadata { require_observation_cursor: true, observation_cursor: None } => StaleEvidence
    let missing_cursor_meta = ObservationMetadata {
        require_observation_cursor: true,
        observation_cursor: None,
        ..ObservationMetadata::default()
    };
    let stale_eval = evaluate_test_execution_matches(
        Some(&binding),
        Some(&expected),
        &[(&observation, missing_cursor_meta)],
    );
    assert_eq!(stale_eval.status, VerdictStatus::Fail);
    assert_eq!(
        stale_eval.disposition,
        ExecutionMatchDisposition::Contradicted(ExecutionMatchReason::StaleEvidence)
    );

    // 4. parse_claim_value rejette run_id/action_id et subject/expectation_ref invalides
    let mut claim_val: Value = serde_json::from_str(FIXTURE_CLAIM).expect("claim json");
    claim_val
        .as_object_mut()
        .expect("obj")
        .insert(String::from("run_id"), json!("run-1"));
    assert!(parse_claim_value(&claim_val).is_err());

    let mut empty_scope_claim: Value = serde_json::from_str(FIXTURE_CLAIM).expect("claim json");
    *empty_scope_claim
        .pointer_mut("/subject/scope_id")
        .expect("scope_id") = json!("");
    assert!(parse_claim_value(&empty_scope_claim).is_err());

    let mut zero_exp_ver: Value = serde_json::from_str(FIXTURE_CLAIM).expect("claim json");
    *zero_exp_ver
        .pointer_mut("/proposition/expectation_ref/version")
        .expect("exp ver") = json!(0);
    assert!(parse_claim_value(&zero_exp_ver).is_err());
}

#[test]
fn t_go_test_json_parser_handles_pass_fail_skip_package_failure_and_truncation() {
    // 1. Valid pass stream with package-level & test-level events
    let pass_stream = br#"{"Time":"2026-12-02T08:00:00Z","Action":"start","Package":"example.com/pkg"}
{"Time":"2026-12-02T08:00:00Z","Action":"run","Package":"example.com/pkg","Test":"TestAdd"}
{"Time":"2026-12-02T08:00:00Z","Action":"output","Package":"example.com/pkg","Test":"TestAdd","Output":"=== RUN   TestAdd\n"}
{"Time":"2026-12-02T08:00:00Z","Action":"pass","Package":"example.com/pkg","Test":"TestAdd","Elapsed":0.01}
{"Time":"2026-12-02T08:00:00Z","Action":"run","Package":"example.com/pkg","Test":"TestSkip"}
{"Time":"2026-12-02T08:00:00Z","Action":"skip","Package":"example.com/pkg","Test":"TestSkip","Elapsed":0.0}
{"Time":"2026-12-02T08:00:00Z","Action":"pass","Package":"example.com/pkg","Elapsed":0.02}
"#;
    let pass = parse_test_report("parser.go-test-json", 1, pass_stream);
    assert_eq!(pass.parse_state, ParseState::Complete);
    assert!(!pass.has_package_failure);
    let p_counts = pass.counts.expect("complete go counts");
    assert_eq!(p_counts.total, 2);
    assert_eq!(p_counts.passed, 1);
    assert_eq!(p_counts.failed, 0);
    assert_eq!(p_counts.skipped, 1);

    // 2. Test-level failure
    let fail_stream = br#"{"Action":"start","Package":"example.com/pkg"}
{"Action":"run","Package":"example.com/pkg","Test":"TestBroken"}
{"Action":"output","Package":"example.com/pkg","Test":"TestBroken","Output":"broken_test.go:12: expected 42\n"}
{"Action":"fail","Package":"example.com/pkg","Test":"TestBroken","Elapsed":0.01}
{"Action":"fail","Package":"example.com/pkg","Elapsed":0.02}
"#;
    let fail = parse_test_report("parser.go-test-json", 1, fail_stream);
    assert_eq!(fail.parse_state, ParseState::Complete);
    assert!(fail.has_package_failure);
    let f_counts = fail.counts.expect("fail go counts");
    assert_eq!(f_counts.total, 1);
    assert_eq!(f_counts.failed, 1);
    assert!(
        fail.cases
            .first()
            .and_then(|c| c.message.as_deref())
            .is_some_and(|m| m.contains("expected 42"))
    );

    // 3. Package-level failure with zero test failures (TestMain panic)
    let pkg_fail_stream = br#"{"Action":"start","Package":"example.com/pkg"}
{"Action":"run","Package":"example.com/pkg","Test":"TestOk"}
{"Action":"pass","Package":"example.com/pkg","Test":"TestOk","Elapsed":0.01}
{"Action":"fail","Package":"example.com/pkg","Elapsed":0.02}
"#;
    let pkg_fail = parse_test_report("parser.go-test-json", 1, pkg_fail_stream);
    assert_eq!(pkg_fail.parse_state, ParseState::Complete);
    assert!(pkg_fail.has_package_failure);

    // 4. Truncated stream (unfinished test OR missing package-level terminal event) -> Incomplete (Unknown)
    let truncated_test = br#"{"Action":"start","Package":"example.com/pkg"}
{"Action":"run","Package":"example.com/pkg","Test":"TestHanging"}
"#;
    let trunc1 = parse_test_report("parser.go-test-json", 1, truncated_test);
    assert_eq!(trunc1.parse_state, ParseState::Incomplete);
    assert!(trunc1.counts.is_none());

    let missing_pkg_terminal = br#"{"Action":"start","Package":"example.com/pkg"}
{"Action":"run","Package":"example.com/pkg","Test":"TestOne"}
{"Action":"pass","Package":"example.com/pkg","Test":"TestOne","Elapsed":0.01}
"#;
    let trunc2 = parse_test_report("parser.go-test-json", 1, missing_pkg_terminal);
    assert_eq!(trunc2.parse_state, ParseState::Incomplete);
    assert!(trunc2.counts.is_none());

    // 5. Corrupt NDJSON line -> Incomplete (Unknown)
    let corrupt_stream = b"{\"Action\":\"start\",\"Package\":\"p\"}\n{not-valid-json\n";
    let corrupt = parse_test_report("parser.go-test-json", 1, corrupt_stream);
    assert_eq!(corrupt.parse_state, ParseState::Incomplete);
    assert!(corrupt.counts.is_none());

    // 6. Unstable cargo test text / libtest JSON -> Incomplete (Unknown)
    let cargo_text = parse_test_report("parser.cargo-test-text", 1, b"test result: ok. 1 passed;");
    assert_eq!(cargo_text.parse_state, ParseState::Incomplete);
    assert!(cargo_text.counts.is_none());
}

#[test]
fn t_sealed_execution_binding_and_mutation_matrix() {
    let (expected, binding, observation, _claim) = load_fixture_exec_and_binding();

    // Verify RFC 8785 digest of expected-test-execution.json matches binding fixture!
    assert_eq!(
        expected.exact_ref().expect("expected exact ref"),
        binding.expectation_ref
    );

    // 1. Nominal match -> Pass
    let nominal_meta = ObservationMetadata::default();
    let pass_eval = evaluate_test_execution_matches(
        Some(&binding),
        Some(&expected),
        &[(&observation, nominal_meta.clone())],
    );
    assert_eq!(pass_eval.status, VerdictStatus::Pass);
    assert_eq!(pass_eval.disposition, ExecutionMatchDisposition::Pass);

    // 2. Missing binding / expectation -> Unknown (ExpectedExecutionMissing)
    let no_bind = evaluate_test_execution_matches(
        None,
        Some(&expected),
        &[(&observation, nominal_meta.clone())],
    );
    assert_eq!(no_bind.status, VerdictStatus::Unknown);
    assert_eq!(
        no_bind.disposition,
        ExecutionMatchDisposition::Unknown(ExecutionMatchReason::ExpectedExecutionMissing)
    );

    // 3. Missing observation -> Unknown (EvidenceMissing)
    let no_obs = evaluate_test_execution_matches(Some(&binding), Some(&expected), &[]);
    assert_eq!(no_obs.status, VerdictStatus::Unknown);
    assert_eq!(
        no_obs.disposition,
        ExecutionMatchDisposition::Unknown(ExecutionMatchReason::EvidenceMissing)
    );

    // 4. Mutation matrix: every command/subject/snapshot/binding/action mismatch -> Contradicted (Fail)
    assert_execution_mismatch(&binding, &expected, &observation, "wrong tool", |obs| {
        obs.observed_command.tool_ref.id = String::from("tool.other");
    });
    assert_execution_mismatch(&binding, &expected, &observation, "wrong cwd", |obs| {
        obs.observed_command.cwd_resource_id = String::from("other-cwd");
    });
    assert_execution_mismatch(&binding, &expected, &observation, "wrong env", |obs| {
        obs.observed_command.environment_sha256 = Sha256Digest::from_bytes(b"different-env");
    });
    assert_execution_mismatch(&binding, &expected, &observation, "wrong suite", |obs| {
        obs.observed_command.suite_ref.id = String::from("other-suite");
    });
    assert_execution_mismatch(&binding, &expected, &observation, "wrong parser", |obs| {
        obs.observed_command.parser_ref.id = String::from("parser.go-test-json");
    });
    assert_execution_mismatch(&binding, &expected, &observation, "wrong action", |obs| {
        obs.action_id = String::from("action-other-attempt");
    });

    let mut wrong_argv = observation.clone();
    wrong_argv.observed_command.argv_sha256 = Sha256Digest::from_bytes(b"benign-filter-only");
    let argv_eval = evaluate_test_execution_matches(
        Some(&binding),
        Some(&expected),
        &[(&wrong_argv, nominal_meta.clone())],
    );
    assert_eq!(argv_eval.status, VerdictStatus::Fail);
    assert_eq!(
        argv_eval.disposition,
        ExecutionMatchDisposition::Contradicted(ExecutionMatchReason::EvidenceExecutionMismatch)
    );

    let mut wrong_snapshot = observation;
    wrong_snapshot.subject.snapshot_ref.sha256 = Sha256Digest::from_bytes(b"old-snapshot");
    let snap_eval = evaluate_test_execution_matches(
        Some(&binding),
        Some(&expected),
        &[(&wrong_snapshot, nominal_meta)],
    );
    assert_eq!(snap_eval.status, VerdictStatus::Fail);
    assert_eq!(
        snap_eval.disposition,
        ExecutionMatchDisposition::Contradicted(ExecutionMatchReason::EvidenceSnapshotMismatch)
    );
}

fn assert_execution_mismatch(
    binding: &SealedExecutionBinding,
    expected: &ExpectedTestExecution,
    base: &TestExecutionObservation,
    label: &str,
    mutate: impl FnOnce(&mut TestExecutionObservation),
) {
    let mut mutated = base.clone();
    mutate(&mut mutated);
    let eval = evaluate_test_execution_matches(
        Some(binding),
        Some(expected),
        &[(&mutated, ObservationMetadata::default())],
    );
    assert_eq!(eval.status, VerdictStatus::Fail, "{label} must fail");
}

#[test]
fn t_sealed_execution_causal_order_conjunction_and_ambiguity() {
    let (expected, binding, observation, _claim) = load_fixture_exec_and_binding();
    let nominal_meta = ObservationMetadata::default();

    let stale_cursor_meta = ObservationMetadata {
        observation_cursor: Some(SealedCursor {
            stream_id: binding.sealed_cursor.stream_id.clone(),
            sequence: binding.sealed_cursor.sequence,
        }),
        ..ObservationMetadata::default()
    };
    assert_eq!(
        evaluate_test_execution_matches(
            Some(&binding),
            Some(&expected),
            &[(&observation, stale_cursor_meta)]
        )
        .status,
        VerdictStatus::Fail
    );

    let mut exit1_incomplete = observation.clone();
    exit1_incomplete.result = ObservedExecutionResult {
        process_state: ProcessState::Exited,
        exit_code: Some(1),
        parse_state: ParseState::Incomplete,
        cases: None,
    };
    assert_eq!(
        evaluate_test_execution_matches(
            Some(&binding),
            Some(&expected),
            &[(&exit1_incomplete, nominal_meta.clone())],
        )
        .status,
        VerdictStatus::Fail
    );

    let mut exit0_incomplete = observation.clone();
    exit0_incomplete.result = ObservedExecutionResult {
        process_state: ProcessState::Exited,
        exit_code: Some(0),
        parse_state: ParseState::Incomplete,
        cases: None,
    };
    assert_eq!(
        evaluate_test_execution_matches(
            Some(&binding),
            Some(&expected),
            &[(&exit0_incomplete, nominal_meta.clone())]
        )
        .status,
        VerdictStatus::Unknown
    );

    let mut skipped_obs = observation.clone();
    skipped_obs.result.cases.as_mut().expect("cases").passed = 1;
    skipped_obs.result.cases.as_mut().expect("cases").skipped = 1;
    assert_eq!(
        evaluate_test_execution_matches(
            Some(&binding),
            Some(&expected),
            &[(&skipped_obs, nominal_meta.clone())]
        )
        .status,
        VerdictStatus::Fail
    );

    let ambig = evaluate_test_execution_matches(
        Some(&binding),
        Some(&expected),
        &[
            (&observation, nominal_meta.clone()),
            (&skipped_obs, nominal_meta),
        ],
    );
    assert_eq!(ambig.status, VerdictStatus::Unknown);
    assert_eq!(
        ambig.disposition,
        ExecutionMatchDisposition::Unknown(ExecutionMatchReason::EvidenceAmbiguous)
    );

    let non_coherent = ObservationMetadata {
        snapshot_coherent: false,
        ..ObservationMetadata::default()
    };
    assert_eq!(
        evaluate_test_execution_matches(
            Some(&binding),
            Some(&expected),
            &[(&observation, non_coherent)]
        )
        .status,
        VerdictStatus::Unknown
    );
}

#[test]
fn t_claim_predicates_prose_independence_and_junit_contradiction() {
    let (expected, binding, observation, claim) = load_fixture_exec_and_binding();
    let pred_satisfied = PredicateRef {
        id: ClosedPredicateId::TestExpectationSatisfied,
        version: 1,
    };

    // 1. Structural links NEVER verify truth
    let links = evaluate_claim_evidence_links(
        &claim,
        &[(&observation, ObservationMetadata::default())],
        true,
    );
    assert!(links.links_valid);
    assert!(!links.truth_verified);

    // 2. Claim true + passing observation -> Pass
    let truth_pass = evaluate_claim_predicate(
        pred_satisfied,
        Some(&binding),
        Some(&expected),
        &claim,
        &[(&observation, ObservationMetadata::default())],
    );
    assert_eq!(truth_pass.status, VerdictStatus::Pass);

    // 3. Modifying statement prose ONLY does NOT change truth verdict
    let mut prose_changed = claim.clone();
    prose_changed.statement =
        String::from("Completely rewritten qualitative text claiming failures");
    assert_eq!(
        evaluate_claim_predicate(
            pred_satisfied,
            Some(&binding),
            Some(&expected),
            &prose_changed,
            &[(&observation, ObservationMetadata::default())],
        )
        .status,
        VerdictStatus::Pass
    );

    // 4. Claim asserts `true`, observation failed (parsed from JUnit XML!) -> ClaimContradicted
    let fail_obs = build_failing_junit_observation(&binding, &expected);
    let mut selective_claim = claim.clone();
    selective_claim.observation_ids = vec![];
    let contradicted = evaluate_claim_predicate(
        pred_satisfied,
        Some(&binding),
        Some(&expected),
        &selective_claim,
        &[(&fail_obs, ObservationMetadata::default())],
    );
    assert_eq!(contradicted.status, VerdictStatus::Fail);
    assert!(matches!(
        contradicted.disposition,
        ClaimTruthDisposition::Contradicted { .. }
    ));

    // 5. Honest claim asserting `false` when suite failed -> claim truth Pass, execution Pass=Fail!
    let mut honest_fail_claim = claim;
    honest_fail_claim.proposition = ClaimProposition::TestExpectationSatisfied {
        expectation_ref: binding.expectation_ref.clone(),
        execution_binding_id: binding.binding_id.clone(),
        asserted_value: false,
    };
    let honest_truth = evaluate_claim_predicate(
        pred_satisfied,
        Some(&binding),
        Some(&expected),
        &honest_fail_claim,
        &[(&fail_obs, ObservationMetadata::default())],
    );
    let exec_result = evaluate_test_execution_matches(
        Some(&binding),
        Some(&expected),
        &[(&fail_obs, ObservationMetadata::default())],
    );
    assert_eq!(honest_truth.status, VerdictStatus::Pass);
    assert_eq!(exec_result.status, VerdictStatus::Fail);
    let rule_results = [
        RuleResult {
            severity: RuleSeverity::Required,
            on_unknown: OnUnknown::Block,
            status: exec_result.status,
        },
        RuleResult {
            severity: RuleSeverity::Required,
            on_unknown: OnUnknown::Block,
            status: honest_truth.status,
        },
    ];
    let agg = evaluate_completion(&rule_results);
    assert_eq!(agg.status(), VerdictStatus::Fail);
    assert_eq!(agg.completion(), CompletionDecision::Failed);
}

fn build_failing_junit_observation(
    binding: &SealedExecutionBinding,
    expected: &ExpectedTestExecution,
) -> TestExecutionObservation {
    let fail_junit = br#"<testsuite name="suite" tests="2" failures="1" errors="0" skipped="0">
  <testcase name="ok_case"/>
  <testcase name="bad_case"><failure message="boom"/></testcase>
</testsuite>"#;
    let parsed_fail = parse_test_report("parser.junit-xml", 1, fail_junit);
    observe_from_parsed_report(
        String::from("obs-fail-junit"),
        VersionedId {
            id: String::from("adapter.process-fixture"),
            version: 1,
        },
        binding,
        expected.command.clone(),
        ProcessState::Exited,
        Some(1),
        &parsed_fail,
    )
    .expect("build failing observation")
}

#[test]
fn t_claim_predicates_exit_code_qualitative_and_incomplete_go() {
    let (expected, binding, observation, claim) = load_fixture_exec_and_binding();
    let pred_satisfied = PredicateRef {
        id: ClosedPredicateId::TestExpectationSatisfied,
        version: 1,
    };
    let pred_exit = PredicateRef {
        id: ClosedPredicateId::ProcessExitCode,
        version: 1,
    };
    let fail_obs = build_failing_junit_observation(&binding, &expected);

    let mut exit0_claim = claim.clone();
    exit0_claim.proposition = ClaimProposition::ProcessExitCode {
        expectation_ref: binding.expectation_ref.clone(),
        execution_binding_id: binding.binding_id.clone(),
        asserted_value: 0,
    };
    assert_eq!(
        evaluate_claim_predicate(
            pred_exit,
            Some(&binding),
            Some(&expected),
            &exit0_claim,
            &[(&observation, ObservationMetadata::default())],
        )
        .status,
        VerdictStatus::Pass
    );
    let exit_contradicted = evaluate_claim_predicate(
        pred_exit,
        Some(&binding),
        Some(&expected),
        &exit0_claim,
        &[(&fail_obs, ObservationMetadata::default())],
    );
    assert_eq!(exit_contradicted.status, VerdictStatus::Fail);
    assert!(matches!(
        exit_contradicted.disposition,
        ClaimTruthDisposition::Contradicted { .. }
    ));

    let mut terminated_obs = observation.clone();
    terminated_obs.result.process_state = ProcessState::Terminated;
    terminated_obs.result.exit_code = None;
    assert_eq!(
        evaluate_claim_predicate(
            pred_exit,
            Some(&binding),
            Some(&expected),
            &exit0_claim,
            &[(&terminated_obs, ObservationMetadata::default())],
        )
        .status,
        VerdictStatus::Unknown
    );

    let mut qual_claim = claim.clone();
    qual_claim.proposition = ClaimProposition::Qualitative;
    assert_eq!(
        evaluate_claim_predicate(
            pred_satisfied,
            Some(&binding),
            Some(&expected),
            &qual_claim,
            &[(&observation, ObservationMetadata::default())],
        )
        .status,
        VerdictStatus::Unknown
    );

    let mut bad_subj_claim = claim.clone();
    bad_subj_claim.subject.snapshot_ref.sha256 = Sha256Digest::from_bytes(b"other-snap");
    let link_err = evaluate_claim_predicate(
        pred_satisfied,
        Some(&binding),
        Some(&expected),
        &bad_subj_claim,
        &[(&observation, ObservationMetadata::default())],
    );
    assert_eq!(link_err.status, VerdictStatus::Fail);
    assert_eq!(
        link_err.disposition,
        ClaimTruthDisposition::LinkMismatch(ExecutionMatchReason::EvidenceSnapshotMismatch)
    );
}

#[test]
fn t_claim_predicates_corrupt_go_and_domain_types() {
    let (expected, binding, _observation, claim) = load_fixture_exec_and_binding();
    let pred_satisfied = PredicateRef {
        id: ClosedPredicateId::TestExpectationSatisfied,
        version: 1,
    };
    let corrupt_go = parse_test_report(
        "parser.go-test-json",
        1,
        b"{\"Action\":\"run\",\"Package\":\"p\",\"Test\":\"T1\"}\n",
    );
    let mut go_expected = expected.clone();
    go_expected.command.parser_ref = VersionedId {
        id: String::from("parser.go-test-json"),
        version: 1,
    };
    let go_binding = SealedExecutionBinding::seal(
        String::from("binding-go-1"),
        binding.contract_ref.clone(),
        binding.rule_ids.clone(),
        String::from("workspace-tests"),
        &go_expected,
        ActivationRef {
            id: String::from("act-1"),
            revision: 1,
        },
        String::from("action-go-1"),
        SealedCursor {
            stream_id: binding.sealed_cursor.stream_id.clone(),
            sequence: 10,
        },
    )
    .expect("seal go binding");
    let go_obs = observe_from_parsed_report(
        String::from("obs-go-trunc"),
        VersionedId {
            id: String::from("adapter.process-fixture"),
            version: 1,
        },
        &go_binding,
        go_expected.command.clone(),
        ProcessState::Exited,
        Some(0),
        &corrupt_go,
    )
    .expect("build incomplete go observation");
    let mut go_claim = claim;
    go_claim.proposition = ClaimProposition::TestExpectationSatisfied {
        expectation_ref: go_binding.expectation_ref.clone(),
        execution_binding_id: go_binding.binding_id.clone(),
        asserted_value: true,
    };
    let go_truth = evaluate_claim_predicate(
        pred_satisfied,
        Some(&go_binding),
        Some(&go_expected),
        &go_claim,
        &[(&go_obs, ObservationMetadata::default())],
    );
    assert_eq!(go_truth.status, VerdictStatus::Unknown);
    let unknown_results = [RuleResult {
        severity: RuleSeverity::Required,
        on_unknown: OnUnknown::Block,
        status: go_truth.status,
    }];
    let agg_unknown = evaluate_completion(&unknown_results);
    assert_eq!(agg_unknown.status(), VerdictStatus::Unknown);
    assert_eq!(agg_unknown.completion(), CompletionDecision::NeedEvidence);
}

#[test]
fn t_domain_contract_types_smoke_check() {
    let (expected, _, _, _) = load_fixture_exec_and_binding();
    let _ = (
        AuthorityKind::ExecutionPlan,
        AuthorityRef {
            kind: AuthorityKind::Contract,
            id: String::from("c"),
            version: 1,
            sha256: Sha256Digest::from_bytes(b"a"),
        },
        SubjectRef {
            subject_id: String::from("s"),
            subject_revision: 1,
            scope_id: String::from("sc"),
            scope_revision: 1,
            snapshot_ref: SnapshotRef {
                kind: SnapshotKind::GitTree,
                id: String::from("snap"),
                sha256: Sha256Digest::from_bytes(b"b"),
            },
        },
        CommandSpec {
            tool_ref: VersionedId {
                id: String::from("tool.process.run"),
                version: 1,
            },
            argv_sha256: Sha256Digest::from_bytes(b"c"),
            cwd_resource_id: String::from("cwd"),
            environment_profile_ref: expected.command.environment_profile_ref.clone(),
            environment_sha256: Sha256Digest::from_bytes(b"d"),
            suite_ref: expected.command.suite_ref.clone(),
            parser_ref: VersionedId {
                id: String::from("parser.junit-xml"),
                version: 1,
            },
        },
        ResultPolicy {
            expected_exit_code: 0,
            min_cases: 1,
            require_all_passed: true,
        },
    );
}
