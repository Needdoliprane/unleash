// SPDX-License-Identifier: Apache-2.0
//! Tranche TR-B — compilateur de workflow (REQ-COMP-002 à 007) : structure fermée par profil,
//! références, types, bornes et normalisation déterministe ; TR-I y ajoute le simulateur borné.

mod guard_paths;
mod normalization;
mod references;
mod result_types;
mod result_visibility;

pub use normalization::{
    CompilationBounds, CompilationDiagnostic, CompileWorkflowError, CompiledWorkflow,
    NormalizationDefault, compile_workflow,
};
pub use references::{LocalReferenceDiagnostic, LocalReferenceProblem, validate_local_references};
pub use result_types::ResultOutputType;
pub use result_visibility::{
    ResultVisibilityDiagnostic, ResultVisibilityProblem, validate_result_visibility,
};
