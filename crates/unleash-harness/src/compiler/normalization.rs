//! Compilation mécanique du sous-ensemble séquentiel v1 (REQ-COMP-007).

use serde_json::Value;
use thiserror::Error;
use unleash_domain::Sha256Digest;

use crate::ast::{Binding, DecodeError, Definition, NodeKind, NodeKindName, TaskType, decode};
use crate::profile::Profile;
use crate::values::{Identifier, Version, VersionRef};

use super::{
    LocalReferenceDiagnostic, ResultVisibilityDiagnostic, validate_local_references,
    validate_result_visibility,
};

const MAX_ACTIVATION_BOUND: u64 = 100_000;

/// Bornes statiques et plafonds du budget déclaré.
#[derive(Debug, PartialEq, Eq)]
pub struct CompilationBounds {
    /// Borne calculée en comptant les blocs et les tentatives de tâche.
    pub activation_upper_bound: u64,
    /// Budget cumulé d'activations déclaré pour le run.
    pub max_step_activations: u64,
    /// Sous-plafond d'invocations agentes simultanées.
    pub max_agent_executions: u64,
    /// Sous-plafond d'actions simultanées, nul dans le profil v1.
    pub max_concurrent_action_executions: u64,
}

/// Diagnostic localisé des passes structurelles du compilateur.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompilationDiagnostic {
    /// Référence locale incohérente.
    LocalReference(LocalReferenceDiagnostic),
    /// Lecture de résultat hors de sa portée.
    ResultVisibility(ResultVisibilityDiagnostic),
}

/// Valeur par défaut ajoutée au document pendant la normalisation.
#[derive(Debug, PartialEq)]
pub struct NormalizationDefault {
    /// Pointeur JSON du champ matérialisé.
    pub pointer: String,
    /// Valeur définie par le profil.
    pub value: Value,
}

/// Résultat de la compilation mécanique précédant la validation des contrats et des droits.
#[derive(Debug, PartialEq)]
#[non_exhaustive]
pub struct CompiledWorkflow {
    /// Profil exact de la définition.
    pub profile: Profile,
    /// Octets JSON canoniques RFC 8785.
    pub normalized_bytes: Vec<u8>,
    /// SHA-256 des octets normalisés.
    pub normalized_digest: Sha256Digest,
    /// Valeurs par défaut matérialisées par le profil.
    pub normalization_diff: Vec<NormalizationDefault>,
    /// Diagnostics conservés par la compilation.
    pub diagnostics: Vec<CompilationDiagnostic>,
    /// Indique que des diagnostics ont été omis.
    pub diagnostics_truncated: bool,
    /// Borne d'activation et plafonds déclarés.
    pub bounds: CompilationBounds,
}

/// Refus de produire une définition normalisée.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CompileWorkflowError {
    /// Échec du décodeur strict de l'AST.
    #[error(transparent)]
    Decode(#[from] DecodeError),
    /// Le profil déclaré relève d'une autre tranche.
    #[error("profil de workflow hors de la compilation séquentielle v1 ({0:?})")]
    UnsupportedProfile(Profile),
    /// Les liaisons tardives exigent la résolution d'un profil contractuel.
    #[error("liaison tardive hors de la compilation séquentielle v1 ({0:?})")]
    UnsupportedLateBinding(Identifier),
    /// Variante de nœud ou de tâche hors du sous-ensemble séquentiel.
    #[error("nœud {id:?} hors de la compilation séquentielle v1 ({kind:?}, {task_type:?})")]
    UnsupportedNode {
        /// Identifiant du nœud refusé.
        id: Identifier,
        /// Variante du nœud.
        kind: NodeKindName,
        /// Variante de tâche si le nœud est une tâche.
        task_type: Option<TaskType>,
    },
    /// Premier diagnostic localisé produit par une passe du compilateur.
    #[error("référence ou portée invalide ({0:?})")]
    Diagnostic(CompilationDiagnostic),
    /// Version exacte de rôle indisponible.
    #[error("version de rôle absente du catalogue ({0:?})")]
    RoleUnavailable(VersionRef),
    /// Plusieurs entrées subsistent pour une même référence de rôle.
    #[error("version de rôle ambiguë dans le catalogue ({0:?})")]
    AmbiguousRole(VersionRef),
    /// Incohérence entre le rôle et son skill d'entrée.
    #[error("documents de catalogue incohérents pour le rôle ({0:?})")]
    CatalogueMismatch(VersionRef),
    /// L'arithmétique ou le plafond du DSL refuse la borne calculée.
    #[error("borne d'activations supérieure à {}", MAX_ACTIVATION_BOUND)]
    BoundOverflow,
    /// Échec de la représentation JSON canonique.
    #[error("normalisation JSON impossible ({0})")]
    Canonicalization(String),
    /// Les octets normalisés modifieraient la définition décodée.
    #[error("la normalisation modifie la définition décodée")]
    NormalizationChangedDefinition,
}

/// Normalise une définition v1 à liaisons fixes et à nœuds `sequence` ou
/// `task` de type `execute_skill` ou `integrate`.
///
/// Chaque paire du catalogue fournit le document exact d'un rôle résolu et
/// celui de son `entry_skill` qualifié. Le typage des valeurs, l'éligibilité
/// du catalogue et les droits relèvent des autres passes de validation.
///
/// # Errors
/// Retourne un refus typé pour une définition hors de ce sous-ensemble, une
/// référence invalide, une entrée de catalogue indisponible ou incohérente,
/// un dépassement de borne ou un échec de normalisation.
pub fn compile_workflow(
    bytes: &[u8],
    catalogue: &[(Value, Value)],
) -> Result<CompiledWorkflow, CompileWorkflowError> {
    let definition = decode(bytes)?;
    if definition.profile() != Profile::V1 {
        return Err(CompileWorkflowError::UnsupportedProfile(definition.profile()));
    }
    if let Some(diagnostic) = validate_local_references(&definition).into_iter().next() {
        return Err(CompileWorkflowError::Diagnostic(
            CompilationDiagnostic::LocalReference(diagnostic),
        ));
    }
    if let Some(diagnostic) = validate_result_visibility(&definition).into_iter().next() {
        return Err(CompileWorkflowError::Diagnostic(
            CompilationDiagnostic::ResultVisibility(diagnostic),
        ));
    }
    let bounds = compilation_bounds(&definition)?;
    for (slot, binding) in definition.bindings() {
        let Binding::Fixed { role } = binding else {
            return Err(CompileWorkflowError::UnsupportedLateBinding(slot.clone()));
        };
        resolve_role(role, catalogue)?;
    }

    // Le décodage strict a déjà contrôlé les clés et les limites structurelles.
    let document: Value = serde_json::from_slice(bytes)
        .map_err(|error| CompileWorkflowError::Canonicalization(error.to_string()))?;
    let normalized_bytes = serde_jcs::to_vec(&document)
        .map_err(|error| CompileWorkflowError::Canonicalization(error.to_string()))?;
    if !decode(&normalized_bytes).is_ok_and(|normalized| normalized == definition) {
        return Err(CompileWorkflowError::NormalizationChangedDefinition);
    }
    let normalized_digest = Sha256Digest::from_bytes(&normalized_bytes);
    Ok(CompiledWorkflow {
        profile: definition.profile(),
        normalized_bytes,
        normalized_digest,
        normalization_diff: Vec::new(),
        diagnostics: Vec::new(),
        diagnostics_truncated: false,
        bounds,
    })
}

fn compilation_bounds(definition: &Definition) -> Result<CompilationBounds, CompileWorkflowError> {
    let activation_upper_bound = definition.body().walk().try_fold(0_u64, |total, node| {
        let activations = match node.kind() {
            NodeKind::Sequence(_) => 1,
            NodeKind::Task(task)
                if matches!(task.task_type(), TaskType::ExecuteSkill | TaskType::Integrate) =>
            {
                task.max_attempts().get()
            }
            _ => {
                return Err(CompileWorkflowError::UnsupportedNode {
                    id: node.id().clone(),
                    kind: node.kind_name(),
                    task_type: node.task_type(),
                });
            }
        };
        total
            .checked_add(activations)
            .filter(|bound| *bound <= MAX_ACTIVATION_BOUND)
            .ok_or(CompileWorkflowError::BoundOverflow)
    })?;
    let budget = definition.budget();
    Ok(CompilationBounds {
        activation_upper_bound,
        max_step_activations: budget.max_step_activations().get(),
        max_agent_executions: budget.max_agent_executions().get(),
        max_concurrent_action_executions: 0,
    })
}

fn resolve_role(
    role: &VersionRef,
    catalogue: &[(Value, Value)],
) -> Result<(), CompileWorkflowError> {
    let mut candidates = catalogue.iter().filter(|(document, _)| {
        document.get("role_id").and_then(Value::as_str) == Some(role.id.as_str())
            && document.get("version").and_then(Value::as_u64) == Some(role.version.get())
    });
    let (role_document, skill) = candidates
        .next()
        .ok_or_else(|| CompileWorkflowError::RoleUnavailable(role.clone()))?;
    if candidates.next().is_some() {
        return Err(CompileWorkflowError::AmbiguousRole(role.clone()));
    }
    if !entry_skill_matches(role_document, skill) {
        return Err(CompileWorkflowError::CatalogueMismatch(role.clone()));
    }
    Ok(())
}

fn entry_skill_matches(role: &Value, skill: &Value) -> bool {
    let Some(entry) = role.get("entry_skill") else {
        return false;
    };
    let (Some(id), Some(version), Some(scope)) = (
        entry.get("id").and_then(Value::as_str),
        entry.get("version").and_then(Value::as_u64),
        entry.get("scope").filter(|scope| scope.is_object()),
    ) else {
        return false;
    };
    role.get("schema_version").and_then(Value::as_str) == Some("unleash.role.v1")
        && skill.get("schema_version").and_then(Value::as_str) == Some("unleash.skill.v1")
        && id.parse::<Identifier>().is_ok()
        && Version::new(version).is_ok()
        && skill.get("skill_id").and_then(Value::as_str) == Some(id)
        && skill.get("version").and_then(Value::as_u64) == Some(version)
        && skill.get("scope") == Some(scope)
        && role
            .get("skills")
            .and_then(Value::as_array)
            .is_some_and(|skills| skills.contains(entry))
}
