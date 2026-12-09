// SPDX-License-Identifier: Apache-2.0
//! Compilation mécanique de la séquence v1 et de l'échec local v1.1 (REQ-COMP-007).

use std::{collections::BTreeMap, fmt};

use serde_json::{Number, Value};
use thiserror::Error;
use unleash_domain::{Sha256Digest, skill::is_supported_skill_format};

use crate::ast::{
    Binding, DecodeError, Definition, GuardOp, ModelPolicy, Node, NodeKind, NodeKindName, TaskType,
    decode,
};
use crate::profile::Profile;
use crate::values::{Counter, Identifier, Version, VersionRef};

use super::result_types::{ResultOutputType, first_incompatible_result_guard};
use super::{
    LocalReferenceDiagnostic, ResultVisibilityDiagnostic, validate_local_references,
    validate_result_visibility,
};

const MAX_ACTIVATION_BOUND: u64 = 100_000;

/// Bornes statiques et plafonds du budget déclaré.
#[derive(Debug, PartialEq, Eq)]
pub struct CompilationBounds {
    /// Borne calculée pour les blocs, tentatives de tâche et échecs locaux.
    pub activation_upper_bound: u64,
    /// Budget cumulé d'activations déclaré pour le run.
    pub max_step_activations: u64,
    /// Sous-plafond d'invocations agentes simultanées.
    pub max_agent_executions: u64,
    /// Sous-plafond d'actions simultanées, nul dans le profil v1.
    pub max_concurrent_action_executions: u64,
}

/// Diagnostic localisé des passes du compilateur.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompilationDiagnostic {
    /// Référence locale incohérente.
    LocalReference(LocalReferenceDiagnostic),
    /// Lecture de résultat hors de sa portée.
    ResultVisibility(ResultVisibilityDiagnostic),
    /// Comparaison incompatible avec le type textuel d'un statut de résultat.
    IncompatibleResultStatus {
        /// JSON Pointer du champ `path` dans la garde source.
        pointer: String,
        /// Nœud qui produit le résultat lu.
        producer: Identifier,
        /// Comparaison appliquée au statut.
        operator: GuardOp,
    },
    /// Comparaison incompatible avec un type de sortie déclaré par le skill d'entrée.
    IncompatibleResultOutput {
        /// JSON Pointer du champ `path` dans la garde source.
        pointer: String,
        /// Nœud dont la garde lit le résultat.
        producer: Identifier,
        /// Comparaison appliquée à la sortie.
        operator: GuardOp,
        /// Type déclaré pour la valeur lue.
        expected: ResultOutputType,
    },
}

impl fmt::Display for CompilationDiagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::LocalReference(_) | Self::ResultVisibility(_) => "référence ou portée invalide",
            Self::IncompatibleResultStatus { .. } => {
                "comparaison incompatible avec un statut de résultat textuel"
            }
            Self::IncompatibleResultOutput { .. } => {
                "comparaison incompatible avec le type déclaré de la sortie"
            }
        };
        write!(formatter, "{message} ({self:?})")
    }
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
    #[error("{0}")]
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
/// Admet aussi un `fail` racine v1.1 sans liaison sous `model_policy: forbidden`.
///
/// Chaque paire du catalogue fournit le document exact d'un rôle résolu et
/// celui de son `entry_skill` qualifié. La garde de fin est contrôlée pour
/// le statut natif et les types de sortie explicites `integer`, `boolean`,
/// `string` et `null`. Une séquence exporte le schéma de son dernier enfant.
/// Ce contrôle parcourt les propriétés déclarées des objets explicitement
/// typés. Les types issus de références ou de compositions, l'éligibilité
/// du catalogue et les droits relèvent d'autres passes.
///
/// # Errors
/// Retourne un refus typé pour une définition hors de ce sous-ensemble, une
/// référence ou un type de garde invalide, une entrée de catalogue indisponible
/// ou incohérente, un dépassement de borne ou un échec de normalisation.
pub fn compile_workflow(
    bytes: &[u8],
    catalogue: &[(Value, Value)],
) -> Result<CompiledWorkflow, CompileWorkflowError> {
    let definition = decode(bytes)?;
    let profile = definition.profile();
    let supported = match profile {
        Profile::V1 => true,
        Profile::V1_1 => {
            matches!(definition.body().kind(), NodeKind::Fail(_))
                && definition.model_policy() == Some(ModelPolicy::Forbidden)
                && definition.bindings().next().is_none()
        }
        Profile::V1_2 => false,
    };
    if !supported {
        return Err(CompileWorkflowError::UnsupportedProfile(profile));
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
    let mut binding_schemas = BTreeMap::new();
    for (slot, binding) in definition.bindings() {
        let Binding::Fixed { role } = binding else {
            return Err(CompileWorkflowError::UnsupportedLateBinding(slot.clone()));
        };
        let skill = resolve_role(role, catalogue)?;
        if let Some(schema) = skill.get("output_schema") {
            let _ = binding_schemas.insert(slot.as_str(), schema);
        }
    }
    // Dans ce sous-ensemble, la seule garde est celle de fin.
    if let Some(diagnostic) = first_incompatible_result_guard(&definition, &binding_schemas) {
        return Err(CompileWorkflowError::Diagnostic(diagnostic));
    }

    // Le décodage strict a déjà contrôlé les clés et les limites structurelles.
    let document: Value = serde_json::from_slice(bytes)
        .map_err(|error| CompileWorkflowError::Canonicalization(error.to_string()))?;
    let normalized_bytes = serde_jcs::to_vec(&document)
        .map_err(|error| CompileWorkflowError::Canonicalization(error.to_string()))?;
    if !decode(&normalized_bytes)
        .is_ok_and(|normalized| equivalent_definition(&definition, &normalized))
    {
        return Err(CompileWorkflowError::NormalizationChangedDefinition);
    }
    let normalized_digest = Sha256Digest::from_bytes(&normalized_bytes);
    Ok(CompiledWorkflow {
        profile,
        normalized_bytes,
        normalized_digest,
        normalization_diff: Vec::new(),
        diagnostics: Vec::new(),
        diagnostics_truncated: false,
        bounds,
    })
}

fn equivalent_definition(left: &Definition, right: &Definition) -> bool {
    // Les champs du DSL conservent leur égalité typée. Seuls les littéraux
    // JSON des entrées de tâche acceptent des écritures numériques équivalentes.
    left.profile() == right.profile()
        && left.workflow_id() == right.workflow_id()
        && left.version() == right.version()
        && left.name() == right.name()
        && left.description() == right.description()
        && left.model_policy() == right.model_policy()
        && left.bindings().eq(right.bindings())
        && left.budget() == right.budget()
        && left.success_when() == right.success_when()
        && equivalent_node(left.body(), right.body())
}

fn equivalent_node(left: &Node, right: &Node) -> bool {
    left.id() == right.id()
        && match (left.kind(), right.kind()) {
            (NodeKind::Sequence(left), NodeKind::Sequence(right)) => {
                let left = left.steps();
                let right = right.steps();
                left.len() == right.len()
                    && left
                        .zip(right)
                        .all(|(left, right)| equivalent_node(left, right))
            }
            (NodeKind::Task(left), NodeKind::Task(right)) => {
                left.binding() == right.binding()
                    && left.task_type() == right.task_type()
                    && left.scope_key() == right.scope_key()
                    && left.timeout_seconds() == right.timeout_seconds()
                    && left.max_attempts() == right.max_attempts()
                    && left.inputs().len() == right.inputs().len()
                    && left.inputs().iter().all(|(key, value)| {
                        right
                            .inputs()
                            .get(key)
                            .is_some_and(|other| equivalent_literal(value, other))
                    })
            }
            (NodeKind::Fail(left), NodeKind::Fail(right)) => left == right,
            _ => false,
        }
}

fn equivalent_literal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => {
            left == right || same_integer_and_decimal(left, right)
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| equivalent_literal(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    right
                        .get(key)
                        .is_some_and(|other| equivalent_literal(value, other))
                })
        }
        _ => left == right,
    }
}

fn same_integer_and_decimal(left: &Number, right: &Number) -> bool {
    let (integer, decimal) = if left.is_f64() {
        (right, left)
    } else {
        (left, right)
    };
    if !decimal.is_f64() {
        return false;
    }
    let Some(decimal) = decimal.as_f64().filter(|value| value.fract() == 0.0) else {
        return false;
    };
    let integer = integer
        .as_i64()
        .map(i128::from)
        .or_else(|| integer.as_u64().map(i128::from));
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Le flottant est entier et toute saturation i128 est hors de la plage i64/u64"
    )]
    let decimal = decimal as i128;
    integer == Some(decimal)
}

fn compilation_bounds(definition: &Definition) -> Result<CompilationBounds, CompileWorkflowError> {
    let activation_upper_bound = definition.body().walk().try_fold(0_u64, |total, node| {
        let activations = match node.kind() {
            NodeKind::Sequence(_) => 1,
            NodeKind::Fail(_) if definition.profile() == Profile::V1_1 => 1,
            NodeKind::Task(task)
                if matches!(
                    task.task_type(),
                    TaskType::ExecuteSkill | TaskType::Integrate
                ) =>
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
        max_concurrent_action_executions: budget
            .max_concurrent_action_executions()
            .map_or(0, Counter::get),
    })
}

fn resolve_role<'a>(
    role: &VersionRef,
    catalogue: &'a [(Value, Value)],
) -> Result<&'a Value, CompileWorkflowError> {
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
    Ok(skill)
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
        && is_supported_skill_format(skill)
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
