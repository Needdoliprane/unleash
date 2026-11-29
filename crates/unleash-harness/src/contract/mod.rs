//! Moteur de contrats (F008), sans juge modèle.
//!
//! - [`catalog`], [`definition`], [`verdict`] : remplis par la tranche TR-C1 (noyau, REQ-CONTRACT-001, 002, 006, 009).
//! - [`claims`], [`execution`], [`parsers`] : remplis par la tranche TR-C2 (claims et attendus d'exécution, REQ-CONTRACT-005, 007).

pub mod catalog;
pub mod claims;
pub mod definition;
pub mod execution;
pub mod parsers;
pub mod verdict;

pub use catalog::{SchemaCheck, SchemaRuleError, SchemaVerdict, evaluate_schema_rule};

pub use verdict::{
    CompletionDecision, CompletionVerdict, OnUnknown, RuleResult, RuleSeverity, VerdictStatus,
    evaluate_completion,
};
