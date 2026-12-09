// SPDX-License-Identifier: Apache-2.0
//! Moteur de contrats (F008), sans juge modèle.
//!
//! - [`catalog`], [`definition`], [`verdict`] : noyau, validation des définitions et agrégation (REQ-CONTRACT-001, 002, 006, 009).
//! - [`claims`], [`execution`], [`parsers`] : bindings scellés, parseurs bornés et vérité des claims (REQ-CONTRACT-005, 007).

pub mod catalog;
pub mod claims;
pub mod definition;
pub mod execution;
pub mod parsers;
pub mod verdict;

pub use catalog::{SchemaCheck, SchemaRuleError, SchemaVerdict, evaluate_schema_rule};
pub use claims::{
    ClaimProposition, ClaimTruthDisposition, ClaimTruthEvaluation, ContractClaim,
    StructuralLinksEvaluation, evaluate_claim_evidence_links, evaluate_claim_predicate,
    parse_claim_value,
};
pub use definition::{
    ClosedPredicateId, ContractDefinitionError, ExecutionVersionsPin, MAX_CONTRACT_BYTES,
    MAX_CONTRACT_JSON_DEPTH, MAX_CONTRACT_RULES, PredicateRef, RequiredRuleDigest, RuleParameters,
    RulePhase, SchemaTarget, ValidatedContractDefinition, ValidatedContractProfile,
    ValidatedContractRule, ValidatorCatalogVersion, ValidatorKind, VersionedComponentRef,
    canonical_rfc8785_sha256, validate_contract_definition_bytes,
    validate_contract_definition_value, validate_contract_profile_bytes,
    validate_contract_profile_value, validate_rule_value, verify_contract_against_profile,
};
pub use execution::{
    ActivationRef, AuthorityKind, AuthorityRef, CommandSpec, ExactRef, ExecutionMatchDisposition,
    ExecutionMatchEvaluation, ExecutionMatchReason, ExecutionValidationError,
    ExpectedTestExecution, ObservationMetadata, ObservedExecutionResult, ProcessState,
    ResultPolicy, SealedCursor, SealedExecutionBinding, SnapshotKind, SnapshotRef, SubjectRef,
    TestExecutionObservation, VersionedId, evaluate_test_execution_matches,
    observe_from_parsed_report,
};
pub use parsers::{
    CaseCounts, MAX_GO_TEST_LINES, MAX_JUNIT_ATTRS_PER_TAG, MAX_JUNIT_XML_DEPTH,
    MAX_JUNIT_XML_ELEMENTS, MAX_PARSED_CASES, MAX_TEST_OUTPUT_BYTES, PackageOutcome, ParseState,
    ParsedPackageOutcome, ParsedTestCase, ParsedTestReport, TestCaseOutcome, parse_go_test_json,
    parse_junit_xml, parse_test_report,
};
pub use verdict::{
    CompletionDecision, CompletionVerdict, OnUnknown, RuleResult, RuleSeverity, VerdictStatus,
    evaluate_completion,
};
