// SPDX-License-Identifier: Apache-2.0
//! Compilateur déterministe d'intentions en langage naturel vers des brouillons de workflows
//! `unleash.workflow.v1.2` (`F006`, `FUN-005`, `REQ-COMP-001`..`007`).
//!
//! Architecture en port pur ([`IntentSynthesisPort`]) :
//! - par défaut et sous `model_policy = forbidden` / `local_only`, le compilateur structuré local
//!   ([`StructuredIntentCompiler`]) analyse l'intention (français / anglais), produit un DAG
//!   multi-étapes typé, détecte les ambiguïtés/conflits et consigne une provenance exacte sans
//!   aucun appel modèle ;
//! - toute sortie brute candidate (y compris issue d'un futur adaptateur modèle autorisé) passe
//!   systématiquement par le même pipeline de décodage strict (`ast::decode`), références locales,
//!   visibilité des résultats, capacités qualifiées et calcul de borne statique.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Number, Value, json};
use thiserror::Error;
use unleash_domain::Sha256Digest;

use crate::ast::{ActionInput, DecodeError, Definition, ModelPolicy, Node, NodeKind, decode};
use crate::compiler::{
    CompilationBounds, LocalReferenceDiagnostic, LocalReferenceProblem, ResultVisibilityDiagnostic,
    ResultVisibilityProblem, validate_local_references, validate_result_visibility,
};
use crate::engine::automation::{
    AutomationError, ExecutionMode, IsolationGuarantee, OperationCapability,
    OperationModelRequirement, builtin_replay_capabilities, validate_workflow_for_mode,
};
use crate::profile::Profile;
use crate::templates::compute_activation_bound;
use crate::values::{Counter, Identifier};

/// Opérations locales pures reconnues par le compilateur d'intentions (`version = 1`).
pub const INTENT_LOCAL_OPERATIONS: &[&str] = &[
    "workflow.input.acquire",
    "workflow.document.parse",
    "workflow.date.extract",
    "workflow.records.sort_by_date",
    "workflow.table.discover",
    "workflow.table.count_rows",
    "workflow.aggregate.summarize",
    "workflow.extract.pattern",
    "workflow.index.build",
    "workflow.build.compile",
    "workflow.tests.execute",
    "workflow.output.verify",
    "workflow.artifact.render",
    "workflow.step.prepare",
    "workflow.step.execute",
    "workflow.clarify.specify",
];

/// Contrainte effective de politique modèle applicable à la compilation d'intention.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentModelConstraint {
    /// Aucune restriction explicite (synthèse locale par défaut, modèle autorisé si configuré).
    Unbounded,
    /// Exigence de localité stricte (`local_only`) : tout profil distant/cloud est refusé.
    LocalOnly,
    /// Interdiction de tout appel modèle (`model_policy = forbidden`).
    Forbidden,
}

impl IntentModelConstraint {
    /// Nom canonique de la contrainte pour les traces et hypothèses.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unbounded => "unbounded",
            Self::LocalOnly => "local_only",
            Self::Forbidden => "forbidden",
        }
    }
}

/// Localité connue d'un profil fournisseur résolu dans le registre du projet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentProfileLocality {
    /// Profil strictement local.
    LocalOnly,
    /// Profil distant approuvé.
    ApprovedRemote,
}

/// Référence de contexte réellement consommée lors de la compilation d'une intention.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntentContextRef {
    /// Catégorie de source (`wire_digest`, `intent_id`, `target_workflow_id`, `provider_profile_ref`, `project_root`, etc.).
    pub kind: String,
    /// Valeur ou empreinte non sensible effectivement prise en compte.
    pub value: String,
}

/// Mode de synthèse réellement utilisé lors de la mise en brouillon depuis intention.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentSynthesisMode {
    /// Synthèse structurée purement déterministe et locale (zéro appel modèle).
    DeterministicLocal,
    /// Synthèse assistée par modèle autorisé puis validée strictement par le compilateur.
    AuthorizedModel,
}

impl IntentSynthesisMode {
    /// Représentation textuelle canonique du mode de synthèse.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DeterministicLocal => "deterministic_local",
            Self::AuthorizedModel => "authorized_model",
        }
    }
}

impl fmt::Display for IntentSynthesisMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Politique modèle effective inscrite dans un brouillon de workflow compilé.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveWorkflowModelPolicy {
    /// Aucun appel modèle autorisé (`model_policy = forbidden`).
    Forbidden,
    /// Appels restreints aux profils strictement locaux sous budgets bornés.
    LocalOnly,
    /// Appels bornés vers un profil approuvé sous budgets explicites.
    ApprovedRemote,
}

impl EffectiveWorkflowModelPolicy {
    /// Représentation textuelle canonique de la politique effective.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Forbidden => "forbidden",
            Self::LocalOnly => "local_only",
            Self::ApprovedRemote => "approved_remote",
        }
    }
}

impl fmt::Display for EffectiveWorkflowModelPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Provenance structurée et vérifiable produite lors de la mise en brouillon (`REQ-COMP-001`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextProvenance {
    /// Empreinte SHA-256 exacte de l'intention source nettoyée (`trim`).
    pub intent_digest: Sha256Digest,
    /// Empreinte SHA-256 de l'intention normalisée (minuscules, sans accents, espaces repliés).
    pub normalized_intent_digest: Sha256Digest,
    /// Mode de synthèse réellement utilisé.
    pub synthesis_mode: IntentSynthesisMode,
    /// Profil fournisseur demandé si présent sur la requête.
    pub requested_profile_ref: Option<String>,
    /// Politique modèle effective inscrite dans le workflow compilé.
    pub model_policy_effective: EffectiveWorkflowModelPolicy,
    /// Nombre réel d'appels modèle exécutés (`0` en compilation locale déterministe).
    pub model_calls_executed: u64,
    /// Plafond budgétaire déclaré en micro-USD si présent.
    pub budget_microusd: Option<u64>,
    /// Références de contexte réellement reçues et inspectées.
    pub consumed_context_refs: Vec<IntentContextRef>,
    /// Résumé factuel des passes de validation appliquées au brouillon généré.
    pub validation_summary: String,
}

/// Statut de complétude sémantique du brouillon produit depuis l'intention.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompiledIntentStatus {
    /// Intention claire et non conflictuelle : brouillon prêt pour validation puis publication.
    Ready,
    /// Intention ambiguë, sous-spécifiée ou conflictuelle : brouillon inspectable avec questions ouvertes bloquantes avant publication.
    NeedsClarification,
}

/// Requête pure soumise au port de compilation d'intention.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntentCompilationRequest<'a> {
    /// Identifiant canonique cible du workflow (`workflow_id` valide).
    pub workflow_id: &'a str,
    /// Texte brut de l'intention utilisateur.
    pub intent_text: &'a str,
    /// Identifiant logique optionnel de l'intention.
    pub intent_id: Option<&'a str>,
    /// Référence optionnelle de profil fournisseur demandée.
    pub provider_profile_ref: Option<&'a str>,
    /// Localité du profil fournisseur résolue par le store s'il existe.
    pub provider_locality: Option<IntentProfileLocality>,
    /// Indique si le profil configuré demandé est autorisé par les politiques modèles actives.
    pub requested_profile_allowed_by_policy: bool,
    /// Contrainte modèle effective du projet/scope.
    pub model_constraint: IntentModelConstraint,
    /// Plafond budgétaire optionnel en micro-USD.
    pub budget_micros: Option<u64>,
    /// Contexte réellement fourni (jamais inventé).
    pub context_refs: Vec<IntentContextRef>,
}

/// Résultat validé produit par [`IntentSynthesisPort`].
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledIntentDraft {
    /// Statut de clarté (`Ready` ou `NeedsClarification`).
    pub status: CompiledIntentStatus,
    /// Document JSON `unleash.workflow.v1.2` compilé.
    pub document: Value,
    /// Octets canoniques RFC 8785 (JCS) du document compilé.
    pub normalized_bytes: Vec<u8>,
    /// Empreinte SHA-256 des octets canoniques.
    pub normalized_digest: Sha256Digest,
    /// AST décodé et validé.
    pub definition: Definition,
    /// Borne statique d'activations calculée sur le DAG.
    pub activation_upper_bound: u64,
    /// Provenance structurée des entrées réellement consommées.
    pub provenance: ContextProvenance,
    /// Hypothèses explicites retenues (inclut les marqueurs de provenance et, en cas d'ambiguïté, le verrou `unresolved_canonical_sha256`).
    pub assumptions: Vec<String>,
    /// Questions ouvertes bloquantes en cas d'ambiguïté ou de conflit.
    pub open_questions: Vec<String>,
}

/// Erreur typée lors de la compilation d'intention ou de la vérification locale d'un DAG sans liaison.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum IntentCompilerError {
    /// L'intention textuelle est vide après nettoyage.
    #[error("l'intention textuelle ne peut pas être vide")]
    EmptyIntent,
    /// Identifiant de workflow invalide pour le DSL.
    #[error("identifiant de workflow invalide (`{0}`)")]
    InvalidWorkflowId(String),
    /// Un appel ou profil modèle distant est demandé sous `model_policy = forbidden`.
    #[error("synthèse par modèle `{profile_ref}` refusée sous model_policy=forbidden : {detail}")]
    ModelPolicyForbidden {
        /// Profil demandé.
        profile_ref: String,
        /// Motif détaillé.
        detail: String,
    },
    /// Un profil distant/cloud est demandé alors que la politique impose `local_only`.
    #[error("synthèse distante `{profile_ref}` refusée sous politique local_only : {detail}")]
    DataLocalityViolation {
        /// Profil demandé.
        profile_ref: String,
        /// Motif détaillé.
        detail: String,
    },
    /// Un profil distant est demandé sans adaptateur distant configuré ou activé.
    #[error(
        "synthèse par modèle distant `{profile_ref}` indisponible sur cette instance : {detail}"
    )]
    RemoteSynthesisUnavailable {
        /// Profil demandé.
        profile_ref: String,
        /// Motif détaillé.
        detail: String,
    },
    /// Validation structurelle ou sémantique du document compilé en échec.
    #[error("validation du workflow compilé impossible : {0}")]
    ValidationFailed(String),
}

/// Port extensible de synthèse d'intention vers un brouillon de workflow compilé et validé.
pub trait IntentSynthesisPort {
    /// Compile l'intention fournie en un brouillon `unleash.workflow.v1.2` structuré, validé et traçable.
    ///
    /// # Errors
    /// Retourne [`IntentCompilerError`] si l'intention est vide, si la politique modèle ou de
    /// localité interdit le profil demandé (fail-closed) ou si le DAG produit échoue aux passes
    /// de validation.
    fn synthesize_draft(
        &self,
        request: &IntentCompilationRequest<'_>,
    ) -> Result<CompiledIntentDraft, IntentCompilerError>;
}

/// Résultat d'une validation locale pure d'une définition `v1.1`/`v1.2` sans liaison sous `model_policy=forbidden`.
#[derive(Debug, PartialEq)]
pub struct CompiledLocalWorkflow {
    /// Profil exact déclaré.
    pub profile: Profile,
    /// Octets JSON canoniques RFC 8785.
    pub normalized_bytes: Vec<u8>,
    /// Empreinte SHA-256 des octets canoniques.
    pub normalized_digest: Sha256Digest,
    /// Bornes statiques calculées et plafonds déclarés.
    pub bounds: CompilationBounds,
    /// Identifiants d'opérations d'action requis par le graphe, triés et dédupliqués.
    pub required_capabilities: Vec<String>,
}

/// Erreur détaillée lors de la compilation locale d'une définition `v1.1`/`v1.2` sans liaison.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum LocalWorkflowCompileError {
    /// Échec du décodeur strict AST.
    #[error(transparent)]
    Decode(#[from] DecodeError),
    /// Profil ou mode non couvert par la compilation locale sans liaison.
    #[error("définition hors du sous-ensemble local sans liaison : {0}")]
    UnsupportedSubset(String),
    /// Référence locale invalide (nœud inconnu, doublon ou binding inconnu).
    #[error("référence locale invalide à {}", .0.pointer)]
    LocalReference(LocalReferenceDiagnostic),
    /// Problème de visibilité ou de portée des résultats.
    #[error("visibilité de résultat invalide à {}", .0.pointer)]
    ResultVisibility(ResultVisibilityDiagnostic),
    /// Incompatibilité avec le mode `DeterministicReplay` ou capacité non qualifiée.
    #[error(transparent)]
    Automation(#[from] AutomationError),
    /// Erreur ou dépassement arithmétique lors du calcul de borne statique.
    #[error("calcul de borne statique d'activations refusé : {detail}")]
    BoundLimitExceeded {
        /// Diagnostic exact issu du calculateur de borne statique.
        detail: String,
    },
    /// Borne statique d'activations dépassée ou supérieure au budget déclaré.
    #[error("borne statique {actual} hors du plafond autorisé {limit}")]
    BoundOverflow {
        /// Borne calculée.
        actual: u64,
        /// Plafond déclaré ou maximal.
        limit: u64,
    },
    /// Échec de canonisation JSON RFC 8785.
    #[error("normalisation JSON canonique impossible : {0}")]
    Canonicalization(String),
}

/// Catalogue fermé complet des capacités mécaniques sans modèle utilisables par les workflows
/// compilés localement (`builtin_replay_capabilities()` + opérations locales `workflow.*`).
#[must_use]
pub fn intent_replay_capabilities() -> Vec<OperationCapability> {
    let mut caps = builtin_replay_capabilities();
    caps.extend(
        INTENT_LOCAL_OPERATIONS
            .iter()
            .map(|operation_id| OperationCapability {
                operation_id: (*operation_id).to_owned(),
                version: 1,
                model_requirement: OperationModelRequirement::None,
                isolation: IsolationGuarantee::MediatedPure,
            }),
    );
    caps
}

/// Indique si `(operation_id, version)` fait partie du catalogue fermé d'opérations locales
/// purement déterministes sans modèle.
#[must_use]
pub fn is_intent_replay_operation(operation_id: &str, version: u64) -> bool {
    version == 1
        && (INTENT_LOCAL_OPERATIONS.contains(&operation_id)
            || builtin_replay_capabilities()
                .iter()
                .any(|cap| cap.operation_id == operation_id && cap.version == version))
}

/// Compile et vérifie une définition `unleash.workflow.v1.1` ou `unleash.workflow.v1.2` sans
/// liaison sous `model_policy = forbidden`.
///
/// Cette fonction sert à la fois le compilateur d'intentions et `ValidateWorkflowDraft` :
/// aucune passe n'est contournée (décodage strict, références locales, visibilité/domination,
/// capacités qualifiées `DeterministicReplay`, borne statique d'activations, canonisation JCS).
///
/// # Errors
/// Retourne [`LocalWorkflowCompileError`] au premier défaut détecté.
pub fn compile_local_bindingless_workflow(
    bytes: &[u8],
) -> Result<CompiledLocalWorkflow, LocalWorkflowCompileError> {
    let definition = decode(bytes)?;
    verify_local_bindingless_definition(bytes, &definition)
}

fn verify_local_bindingless_definition(
    bytes: &[u8],
    definition: &Definition,
) -> Result<CompiledLocalWorkflow, LocalWorkflowCompileError> {
    if !matches!(definition.profile(), Profile::V1_1 | Profile::V1_2) {
        return Err(LocalWorkflowCompileError::UnsupportedSubset(format!(
            "profil `{}` non pris en charge",
            definition.schema_version()
        )));
    }
    if definition.bindings().next().is_some() {
        return Err(LocalWorkflowCompileError::UnsupportedSubset(
            "la compilation sans liaison exige `bindings` vide".to_owned(),
        ));
    }
    if definition.model_policy() != Some(ModelPolicy::Forbidden) {
        return Err(LocalWorkflowCompileError::UnsupportedSubset(
            "le sous-ensemble déterministe exige `model_policy = forbidden`".to_owned(),
        ));
    }

    if let Some(diag) = validate_local_references(definition).into_iter().next() {
        return Err(LocalWorkflowCompileError::LocalReference(diag));
    }
    if let Some(diag) = validate_result_visibility(definition).into_iter().next() {
        return Err(LocalWorkflowCompileError::ResultVisibility(diag));
    }

    let caps = intent_replay_capabilities();
    validate_workflow_for_mode(definition, ExecutionMode::DeterministicReplay, &caps)?;

    let activation_upper_bound = compute_activation_bound(definition.body()).map_err(|err| {
        LocalWorkflowCompileError::BoundLimitExceeded {
            detail: err.to_string(),
        }
    })?;
    let max_step_activations = definition.budget().max_step_activations().get();
    if activation_upper_bound > max_step_activations {
        return Err(LocalWorkflowCompileError::BoundOverflow {
            actual: activation_upper_bound,
            limit: max_step_activations,
        });
    }

    let value: Value = serde_json::from_slice(bytes)
        .map_err(|err| LocalWorkflowCompileError::Canonicalization(err.to_string()))?;
    let normalized_bytes = serde_jcs::to_vec(&value)
        .map_err(|err| LocalWorkflowCompileError::Canonicalization(err.to_string()))?;
    let normalized_def = decode(&normalized_bytes)?;
    if !equivalent_definition(definition, &normalized_def) {
        return Err(LocalWorkflowCompileError::Canonicalization(
            "la canonisation JCS a modifié la définition décodée".to_owned(),
        ));
    }
    let normalized_digest = Sha256Digest::from_bytes(&normalized_bytes);
    let required_capabilities = collect_sorted_required_capabilities(&normalized_def);
    let budget = definition.budget();

    Ok(CompiledLocalWorkflow {
        profile: definition.profile(),
        normalized_bytes,
        normalized_digest,
        bounds: CompilationBounds {
            activation_upper_bound,
            max_step_activations,
            max_agent_executions: budget.max_agent_executions().get(),
            max_concurrent_action_executions: budget
                .max_concurrent_action_executions()
                .map_or(0, Counter::get),
        },
        required_capabilities,
    })
}

fn collect_sorted_required_capabilities(definition: &Definition) -> Vec<String> {
    let mut capabilities = BTreeSet::new();
    for node in definition.body().walk() {
        if let NodeKind::Action(action) = node.kind() {
            let _ = capabilities.insert(action.operation().id.as_str().to_owned());
        }
    }
    capabilities.into_iter().collect()
}

fn equivalent_definition(left: &Definition, right: &Definition) -> bool {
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
                left.len() == right.len() && left.zip(right).all(|(l, r)| equivalent_node(l, r))
            }
            (NodeKind::Parallel(left), NodeKind::Parallel(right)) => {
                let left_branches = left.branches();
                let right_branches = right.branches();
                left.join() == right.join()
                    && left.required_successes() == right.required_successes()
                    && left_branches.len() == right_branches.len()
                    && left_branches
                        .zip(right_branches)
                        .all(|(l, r)| equivalent_node(l, r))
            }
            (NodeKind::Choice(left), NodeKind::Choice(right)) => {
                let left_cases = left.cases();
                let right_cases = right.cases();
                left_cases.len() == right_cases.len()
                    && left_cases
                        .zip(right_cases)
                        .all(|(l, r)| l.when() == r.when() && equivalent_node(l.then(), r.then()))
                    && equivalent_node(left.otherwise(), right.otherwise())
            }
            (NodeKind::Repeat(left), NodeKind::Repeat(right)) => {
                left.until() == right.until()
                    && left.max_iterations() == right.max_iterations()
                    && equivalent_node(left.body(), right.body())
            }
            (NodeKind::ForEach(left), NodeKind::ForEach(right)) => {
                left.items_path() == right.items_path()
                    && left.max_items() == right.max_items()
                    && left.batch_size() == right.batch_size()
                    && equivalent_node(left.body(), right.body())
                    && match (left.after_batch(), right.after_batch()) {
                        (Some(l), Some(r)) => equivalent_node(l, r),
                        (None, None) => true,
                        _ => false,
                    }
            }
            (NodeKind::Action(left), NodeKind::Action(right)) => {
                left.operation() == right.operation()
                    && left.contract_profile() == right.contract_profile()
                    && left.scope_key() == right.scope_key()
                    && left.timeout_seconds() == right.timeout_seconds()
                    && left.max_attempts() == right.max_attempts()
                    && left.retry_policy() == right.retry_policy()
                    && left.inputs().len() == right.inputs().len()
                    && left.inputs().iter().all(|(key, value)| {
                        right
                            .inputs()
                            .get(key)
                            .is_some_and(|other| equivalent_action_input(value, other))
                    })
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

fn equivalent_action_input(left: &ActionInput, right: &ActionInput) -> bool {
    match (left, right) {
        (ActionInput::Path { path: l }, ActionInput::Path { path: r }) => l == r,
        (ActionInput::Literal(l), ActionInput::Literal(r)) => equivalent_literal(l, r),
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
                    .all(|(l, r)| equivalent_literal(l, r))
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
        reason = "Le flottant est entier et toute saturation i128 reste hors plage i64/u64"
    )]
    let decimal = decimal as i128;
    integer == Some(decimal)
}

/// Compilateur déterministe local d'intentions (`model_policy = forbidden`, zéro appel modèle).
#[derive(Clone, Copy, Debug, Default)]
pub struct StructuredIntentCompiler;

impl IntentSynthesisPort for StructuredIntentCompiler {
    fn synthesize_draft(
        &self,
        request: &IntentCompilationRequest<'_>,
    ) -> Result<CompiledIntentDraft, IntentCompilerError> {
        let intent_trimmed = request.intent_text.trim();
        if intent_trimmed.is_empty() {
            return Err(IntentCompilerError::EmptyIntent);
        }
        request
            .workflow_id
            .parse::<Identifier>()
            .map_err(|_| IntentCompilerError::InvalidWorkflowId(request.workflow_id.to_owned()))?;

        enforce_synthesis_policy(request)?;

        let analysis = analyze_intent(intent_trimmed);
        let clarity = evaluate_clarity(&analysis);
        let blueprint = select_workflow_blueprint(&analysis, &clarity);
        let document = build_workflow_document(request.workflow_id, intent_trimmed, &blueprint);

        let raw_bytes = serde_json::to_vec(&document)
            .map_err(|err| IntentCompilerError::ValidationFailed(err.to_string()))?;
        let compiled = compile_local_bindingless_workflow(&raw_bytes)
            .map_err(|err| IntentCompilerError::ValidationFailed(err.to_string()))?;
        let definition = decode(&compiled.normalized_bytes)
            .map_err(|err| IntentCompilerError::ValidationFailed(err.to_string()))?;

        let consumed_context_refs = collect_consumed_context_refs(request);
        let node_count = definition.body().walk().count();
        let validation_summary = format!(
            "validated_{}_deterministic_replay(nodes={node_count},bound={},ops={})",
            definition.profile().schema_version(),
            compiled.bounds.activation_upper_bound,
            blueprint.operations_label
        );
        let provenance = ContextProvenance {
            intent_digest: analysis.raw_digest,
            normalized_intent_digest: analysis.normalized_digest,
            synthesis_mode: IntentSynthesisMode::DeterministicLocal,
            requested_profile_ref: request.provider_profile_ref.map(ToOwned::to_owned),
            model_policy_effective: EffectiveWorkflowModelPolicy::Forbidden,
            model_calls_executed: 0,
            budget_microusd: request.budget_micros,
            consumed_context_refs,
            validation_summary,
        };

        let (status, open_questions) = match clarity {
            ClarityOutcome::Clear => (CompiledIntentStatus::Ready, Vec::new()),
            ClarityOutcome::Ambiguous { questions, .. } => {
                (CompiledIntentStatus::NeedsClarification, questions)
            }
        };

        let canonical_root: Value = serde_json::from_slice(&compiled.normalized_bytes)
            .map_err(|err| IntentCompilerError::ValidationFailed(err.to_string()))?;
        let body_value = canonical_root.get("body").ok_or_else(|| {
            IntentCompilerError::ValidationFailed(
                "champ `body` absent après normalisation".to_owned(),
            )
        })?;
        let body_jcs_bytes = serde_jcs::to_vec(body_value)
            .map_err(|err| IntentCompilerError::ValidationFailed(err.to_string()))?;
        let body_digest = Sha256Digest::from_bytes(&body_jcs_bytes);

        let assumptions = build_assumptions(
            &provenance,
            request.model_constraint,
            &blueprint,
            status,
            &body_digest,
        );

        Ok(CompiledIntentDraft {
            status,
            document,
            normalized_bytes: compiled.normalized_bytes,
            normalized_digest: compiled.normalized_digest,
            definition,
            activation_upper_bound: compiled.bounds.activation_upper_bound,
            provenance,
            assumptions,
            open_questions,
        })
    }
}

/// Vérifie et compile un document `unleash.workflow.v1.2` candidat produit par un port de
/// synthèse externe (traité comme entrée non fiable par le compilateur).
///
/// # Errors
/// Retourne [`IntentCompilerError`] si le document échoue aux passes strictes AST / visibilité / capacités / bornes.
pub fn verify_untrusted_candidate_document(
    candidate_document: &Value,
) -> Result<CompiledLocalWorkflow, IntentCompilerError> {
    let bytes = serde_json::to_vec(candidate_document)
        .map_err(|err| IntentCompilerError::ValidationFailed(err.to_string()))?;
    compile_local_bindingless_workflow(&bytes)
        .map_err(|err| IntentCompilerError::ValidationFailed(err.to_string()))
}

// ---------------------------------------------------------------------------
// Politique modèle / localité (fail-closed)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProfileClassification {
    DeterministicLocalPreset,
    LocalOnlyConfigured,
    RemoteOrCloud,
    UnknownUnverified,
}

fn classify_profile(
    profile_ref: &str,
    locality: Option<IntentProfileLocality>,
) -> ProfileClassification {
    match locality {
        Some(IntentProfileLocality::ApprovedRemote) => return ProfileClassification::RemoteOrCloud,
        Some(IntentProfileLocality::LocalOnly) => {
            return ProfileClassification::LocalOnlyConfigured;
        }
        None => {}
    }
    let lower = profile_ref.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "prof-local" | "local" | "deterministic-local" | "deterministic_local" | "local_only"
    ) {
        return ProfileClassification::DeterministicLocalPreset;
    }
    let remote_markers = [
        "openai",
        "anthropic",
        "claude",
        "gpt",
        "gemini",
        "remote",
        "cloud",
        "mistral",
        "bedrock",
        "vertex",
        "azure",
        "cohere",
        "groq",
        "xai",
        "deepseek",
    ];
    if remote_markers.iter().any(|m| lower.contains(m)) {
        return ProfileClassification::RemoteOrCloud;
    }
    ProfileClassification::UnknownUnverified
}

fn enforce_synthesis_policy(
    request: &IntentCompilationRequest<'_>,
) -> Result<(), IntentCompilerError> {
    let Some(profile_ref) = request
        .provider_profile_ref
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    let classification = classify_profile(profile_ref, request.provider_locality);
    match classification {
        ProfileClassification::DeterministicLocalPreset => Ok(()),
        ProfileClassification::LocalOnlyConfigured => {
            if !request.requested_profile_allowed_by_policy {
                return Err(IntentCompilerError::ModelPolicyForbidden {
                    profile_ref: profile_ref.to_owned(),
                    detail: "profil fournisseur local non autorisé par la politique modèle active"
                        .to_owned(),
                });
            }
            if request.model_constraint == IntentModelConstraint::Forbidden {
                return Err(IntentCompilerError::ModelPolicyForbidden {
                    profile_ref: profile_ref.to_owned(),
                    detail:
                        "politique `model_policy = forbidden` active sur le périmètre : profil LLM configuré refusé"
                            .to_owned(),
                });
            }
            if request.budget_micros == Some(0) {
                return Err(IntentCompilerError::ModelPolicyForbidden {
                    profile_ref: profile_ref.to_owned(),
                    detail: "budget nul (`budget_micros = 0`) incompatible avec un profil LLM configuré"
                        .to_owned(),
                });
            }
            Ok(())
        }
        ProfileClassification::RemoteOrCloud => match request.model_constraint {
            IntentModelConstraint::Forbidden => Err(IntentCompilerError::ModelPolicyForbidden {
                profile_ref: profile_ref.to_owned(),
                detail: "politique `model_policy = forbidden` active sur le périmètre".to_owned(),
            }),
            IntentModelConstraint::LocalOnly => Err(IntentCompilerError::DataLocalityViolation {
                profile_ref: profile_ref.to_owned(),
                detail: "politique `local_only` active : tout profil distant est interdit"
                    .to_owned(),
            }),
            IntentModelConstraint::Unbounded => {
                if !request.requested_profile_allowed_by_policy {
                    return Err(IntentCompilerError::ModelPolicyForbidden {
                        profile_ref: profile_ref.to_owned(),
                        detail:
                            "profil fournisseur distant non autorisé par la politique modèle active"
                                .to_owned(),
                    });
                }
                if request.budget_micros == Some(0) {
                    return Err(IntentCompilerError::ModelPolicyForbidden {
                        profile_ref: profile_ref.to_owned(),
                        detail:
                            "budget nul (`budget_micros = 0`) incompatible avec un profil modèle distant"
                                .to_owned(),
                    });
                }
                Err(IntentCompilerError::RemoteSynthesisUnavailable {
                    profile_ref: profile_ref.to_owned(),
                    detail:
                        "aucun routeur de synthèse distante activé ; omettre `provider_profile_ref` ou utiliser un preset déterministe"
                            .to_owned(),
                })
            }
        },
        ProfileClassification::UnknownUnverified => match request.model_constraint {
            IntentModelConstraint::Forbidden => Err(IntentCompilerError::ModelPolicyForbidden {
                profile_ref: profile_ref.to_owned(),
                detail:
                    "profil non qualifié comme preset déterministe refusé sous `model_policy = forbidden`"
                        .to_owned(),
            }),
            IntentModelConstraint::LocalOnly => Err(IntentCompilerError::DataLocalityViolation {
                profile_ref: profile_ref.to_owned(),
                detail:
                    "profil non qualifié sans localité vérifiée refusé sous politique `local_only`"
                        .to_owned(),
            }),
            IntentModelConstraint::Unbounded => {
                if request.budget_micros == Some(0) {
                    return Err(IntentCompilerError::ModelPolicyForbidden {
                        profile_ref: profile_ref.to_owned(),
                        detail:
                            "budget nul (`budget_micros = 0`) incompatible avec un profil non vérifié"
                                .to_owned(),
                    });
                }
                Err(IntentCompilerError::RemoteSynthesisUnavailable {
                    profile_ref: profile_ref.to_owned(),
                    detail: "profil fournisseur inconnu sans preuve de localité déterministe"
                        .to_owned(),
                })
            }
        },
    }
}

// ---------------------------------------------------------------------------
// Normalisation et analyse sémantique (FR + EN)
// ---------------------------------------------------------------------------

struct IntentAnalysis {
    raw_digest: Sha256Digest,
    normalized_text: String,
    normalized_digest: Sha256Digest,
    tokens: Vec<String>,
    keyword_slug: String,
    focus_terms: Vec<String>,
    short_hash: String,
}

fn analyze_intent(raw_trimmed: &str) -> IntentAnalysis {
    let raw_digest = Sha256Digest::from_bytes(raw_trimmed.as_bytes());
    let folded = fold_ascii_lowercase(raw_trimmed);
    let normalized_text = folded.split_whitespace().collect::<Vec<_>>().join(" ");
    let normalized_digest = Sha256Digest::from_bytes(normalized_text.as_bytes());
    let tokens = tokenize_normalized(&normalized_text);
    let focus_terms = extract_focus_terms(&tokens);
    let keyword_slug = build_keyword_slug(&focus_terms, &normalized_digest);
    let hex = normalized_digest.hex();
    let short_hash = hex.get(..8).unwrap_or(&hex).to_owned();
    IntentAnalysis {
        raw_digest,
        normalized_text,
        normalized_digest,
        tokens,
        keyword_slug,
        focus_terms,
        short_hash,
    }
}

fn fold_ascii_lowercase(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let mapped = match ch {
            'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' | 'À' | 'Á' | 'Â' | 'Ä' | 'Ã' | 'Å' => {
                'a'
            }
            'ç' | 'Ç' => 'c',
            'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'Ì' | 'Í' | 'Î' | 'Ï' => 'i',
            'ñ' | 'Ñ' => 'n',
            'ò' | 'ó' | 'ô' | 'ö' | 'õ' | 'Ò' | 'Ó' | 'Ô' | 'Ö' | 'Õ' => 'o',
            'ù' | 'ú' | 'û' | 'ü' | 'Ù' | 'Ú' | 'Û' | 'Ü' => 'u',
            'ý' | 'ÿ' | 'Ý' => 'y',
            'œ' | 'Œ' => {
                out.push_str("oe");
                continue;
            }
            'æ' | 'Æ' => {
                out.push_str("ae");
                continue;
            }
            other if other.is_ascii_alphanumeric() => other.to_ascii_lowercase(),
            _ => ' ',
        };
        out.push(mapped);
    }
    out
}

fn tokenize_normalized(normalized: &str) -> Vec<String> {
    normalized
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn extract_focus_terms(tokens: &[String]) -> Vec<String> {
    const STOPWORDS: &[&str] = &[
        "a", "an", "and", "au", "aux", "avec", "by", "ce", "ces", "dans", "de", "des", "do", "du",
        "en", "et", "for", "from", "in", "into", "l", "la", "le", "les", "mes", "mon", "ma", "my",
        "of", "on", "or", "ou", "par", "per", "pour", "sur", "the", "this", "to", "un", "une",
        "with", "d", "s", "est", "are", "is",
    ];
    let mut seen = BTreeSet::new();
    let mut focus = Vec::new();
    for tok in tokens {
        if tok.len() >= 2 && !STOPWORDS.contains(&tok.as_str()) && seen.insert(tok.as_str()) {
            focus.push(tok.clone());
            if focus.len() >= 5 {
                break;
            }
        }
    }
    if focus.is_empty() {
        focus.push("workflow".to_owned());
    }
    focus
}

fn build_keyword_slug(focus: &[String], digest: &Sha256Digest) -> String {
    let hex = digest.hex();
    let suffix = hex.get(..8).unwrap_or(&hex);
    let mut parts: Vec<String> = focus
        .iter()
        .take(3)
        .filter_map(|t| {
            let clean: String = t
                .chars()
                .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                .take(16)
                .collect();
            (!clean.is_empty()).then_some(clean)
        })
        .collect();
    if parts.is_empty() {
        parts.push("intent".to_owned());
    }
    parts.push(suffix.to_owned());
    let joined = parts.join("_");
    if joined.len() <= 64 {
        joined
    } else {
        format!("intent_{suffix}")
    }
}

fn has_any(tokens: &[String], candidates: &[&str]) -> bool {
    tokens.iter().any(|tok| candidates.contains(&tok.as_str()))
}

// ---------------------------------------------------------------------------
// Détection d'ambiguïtés et conflits
// ---------------------------------------------------------------------------

enum ClarityOutcome {
    Clear,
    Ambiguous {
        reason: &'static str,
        questions: Vec<String>,
    },
}

fn evaluate_clarity(analysis: &IntentAnalysis) -> ClarityOutcome {
    if let Some(conflict) = detect_conflict_or_destruction(&analysis.tokens) {
        return conflict;
    }
    if let Some(underspecified) =
        detect_underspecified_intent(&analysis.tokens, &analysis.normalized_text)
    {
        return underspecified;
    }
    ClarityOutcome::Clear
}

fn detect_conflict_or_destruction(tokens: &[String]) -> Option<ClarityOutcome> {
    const DESTRUCTIVE: &[&str] = &[
        "supprime",
        "supprimer",
        "efface",
        "effacer",
        "detruit",
        "detruire",
        "detruis",
        "purge",
        "purger",
        "ecrase",
        "ecraser",
        "delete",
        "erase",
        "wipe",
        "truncate",
        "drop",
        "destroy",
        "overwrite",
    ];
    const PRESERVE: &[&str] = &[
        "classe",
        "classer",
        "trie",
        "trier",
        "archive",
        "archiver",
        "conserve",
        "conserver",
        "garde",
        "garder",
        "preserve",
        "keep",
        "sort",
        "classify",
    ];
    let has_destructive = has_any(tokens, DESTRUCTIVE);
    let has_preserve_or_classify = has_any(tokens, PRESERVE);
    let has_bulk_target = has_any(tokens, &["tout", "tous", "toutes", "all", "everything"]);

    if has_destructive && has_preserve_or_classify {
        return Some(ClarityOutcome::Ambiguous {
            reason: "conflict_preserve_vs_delete",
            questions: vec![
                "Conflit détecté entre conservation/classement et suppression : confirmer s'il faut archiver avant suppression ou limiter la suppression à une sélection explicite.".to_owned(),
                "Action destructrice détectée : préciser les critères exacts des éléments à supprimer et confirmer l'approbation humaine préalable requise.".to_owned(),
            ],
        });
    }

    if (has_any(tokens, &["croissant", "ascending"])
        && has_any(tokens, &["decroissant", "descending"]))
        || (has_any(tokens, &["local", "locale", "locaux"])
            && has_any(tokens, &["cloud", "distant", "distante", "remote"]))
    {
        return Some(ClarityOutcome::Ambiguous {
            reason: "conflicting_constraints",
            questions: vec![
                "Contrainte contradictoire détectée dans l'intention : préciser l'ordre ou la politique de localité prioritaire à retenir.".to_owned(),
            ],
        });
    }

    if has_destructive {
        let question = if has_bulk_target {
            "Action destructrice de masse détectée : préciser le périmètre exact et confirmer qu'une barrière d'approbation humaine est requise avant exécution.".to_owned()
        } else {
            "Action destructrice détectée : confirmer la cible exacte, les sauvegardes attendues et la validation humaine requise.".to_owned()
        };
        return Some(ClarityOutcome::Ambiguous {
            reason: "unconfirmed_destructive_action",
            questions: vec![question],
        });
    }

    None
}

fn detect_underspecified_intent(tokens: &[String], text: &str) -> Option<ClarityOutcome> {
    const CONCRETE_OPS: &[&str] = &[
        "classer",
        "classe",
        "trier",
        "trie",
        "compter",
        "compte",
        "extraire",
        "extrait",
        "comparer",
        "compare",
        "reconcilier",
        "reconcile",
        "rapprocher",
        "rapprochement",
        "valider",
        "valide",
        "simuler",
        "simule",
        "construire",
        "compiler",
        "compile",
        "tester",
        "teste",
        "verifier",
        "verifie",
        "verify",
        "generer",
        "genere",
        "produire",
        "produit",
        "indexer",
        "index",
        "sort",
        "classify",
        "count",
        "extract",
        "parse",
        "build",
        "test",
        "validate",
        "simulate",
        "generate",
        "render",
        "export",
        "exporter",
        "convertir",
        "convert",
        "filtrer",
        "filter",
        "agreger",
        "aggregate",
        "confidentiel",
        "confidential",
    ];
    let has_concrete_operation = has_any(tokens, CONCRETE_OPS);
    let has_vague_filler = text.contains("le necessaire")
        || text.contains("ce qu il faut")
        || text.contains("whatever is needed")
        || text.contains("do the needful")
        || has_any(
            tokens,
            &[
                "traite",
                "traiter",
                "gere",
                "gerer",
                "fais",
                "faire",
                "handle",
                "process",
                "manage",
                "arrange",
                "something",
                "anything",
                "stuff",
                "things",
                "somehow",
                "truc",
                "trucs",
                "machin",
                "choses",
                "necessary",
                "necessaire",
                "needful",
            ],
        );

    if !has_concrete_operation || has_vague_filler {
        return Some(ClarityOutcome::Ambiguous {
            reason: "underspecified_intent",
            questions: vec![
                "Quelle opération métier exacte doit être exécutée (extraction, tri, comptage, rapprochement, validation ou génération de rapport) ?".to_owned(),
                "Quelles sources d'entrée exactes (chemins/tables/formats) et quel format de sortie attendu doivent être configurés ?".to_owned(),
            ],
        });
    }

    None
}

// ---------------------------------------------------------------------------
// Sélection du plan de workflow v1.2 structuré (<= 4 feuilles pour simulation bornée)
// ---------------------------------------------------------------------------

struct WorkflowBlueprint {
    name_prefix: String,
    operations_label: &'static str,
    assumption_note: String,
    max_step_activations: u64,
    max_concurrent_action_executions: u64,
    body: Value,
    success_when: Value,
}

fn select_workflow_blueprint(
    analysis: &IntentAnalysis,
    clarity: &ClarityOutcome,
) -> WorkflowBlueprint {
    if let ClarityOutcome::Ambiguous { reason, questions } = clarity {
        return build_clarification_blueprint(analysis, reason, questions.len());
    }

    let tokens = &analysis.tokens;
    let is_csv_reconcile = has_any(
        tokens,
        &[
            "reconcile",
            "reconcilier",
            "rapprocher",
            "rapprochement",
            "comparer",
            "compare",
            "diff",
        ],
    ) || (has_any(tokens, &["csv"])
        && has_any(
            tokens,
            &["bank", "banque", "montant", "amount", "export", "exports"],
        ));
    if is_csv_reconcile {
        return build_csv_reconciliation_blueprint(analysis);
    }

    let is_table_count = (has_any(tokens, &["compter", "compte", "count", "nombre"])
        && has_any(
            tokens,
            &[
                "ligne", "lignes", "row", "rows", "tableau", "tableaux", "table", "tables",
                "chaque", "each",
            ],
        ))
        || (has_any(tokens, &["chaque", "each", "every"])
            && has_any(
                tokens,
                &[
                    "tableau", "tableaux", "table", "tables", "ligne", "lignes", "row", "rows",
                ],
            ));
    if is_table_count {
        return build_table_row_count_blueprint(analysis);
    }

    let is_invoice_date = has_any(tokens, &["facture", "factures", "invoice", "invoices"])
        || (has_any(
            tokens,
            &["classer", "classe", "trier", "trie", "sort", "classify"],
        ) && has_any(tokens, &["date", "dates", "chronologique", "chronological"]));
    if is_invoice_date {
        return build_invoice_date_blueprint(analysis);
    }

    let is_build_test_verify = has_any(tokens, &["build", "compiler", "compile", "construire"])
        || (has_any(tokens, &["test", "tests", "tester"])
            && has_any(
                tokens,
                &["verify", "verifier", "audit", "report", "rapport"],
            ));
    if is_build_test_verify {
        return build_ci_verify_blueprint(analysis);
    }

    let is_extract_index = has_any(
        tokens,
        &[
            "extraire",
            "extrait",
            "extract",
            "extraction",
            "parse",
            "parser",
        ],
    ) || has_any(
        tokens,
        &["email", "emails", "adresses", "log", "logs", "index"],
    );
    if is_extract_index {
        return build_extraction_index_blueprint(analysis);
    }

    let is_confidential = has_any(
        tokens,
        &[
            "confidentiel",
            "confidential",
            "isolated",
            "isole",
            "secret",
        ],
    );
    if is_confidential {
        return build_confidential_local_blueprint(analysis);
    }

    let is_local_validation = has_any(tokens, &["valider", "validate", "validation"])
        && has_any(
            tokens,
            &["simuler", "simulate", "simulation", "flux", "flow", "local"],
        );
    if is_local_validation {
        return build_local_validation_blueprint(analysis);
    }

    build_generic_clear_blueprint(analysis)
}

fn action_node(
    id: &str,
    operation_id: &str,
    contract_id: &str,
    scope_key: &str,
    inputs: &Value,
    retry_policy: &str,
) -> Value {
    json!({
        "id": id,
        "kind": "action",
        "operation": { "id": operation_id, "version": 1 },
        "contract_profile": { "id": contract_id, "version": 1 },
        "scope_key": scope_key,
        "inputs": inputs,
        "timeout_seconds": 60,
        "max_attempts": 1,
        "retry_policy": retry_policy
    })
}

fn build_invoice_date_blueprint(analysis: &IntentAnalysis) -> WorkflowBlueprint {
    let descending = has_any(&analysis.tokens, &["decroissant", "descending", "recent"]);
    let order = if descending {
        "descending"
    } else {
        "ascending"
    };
    let body = json!({
        "id": "invoice_date_classification_pipeline",
        "kind": "sequence",
        "steps": [
            action_node(
                "acquire_invoice_batch",
                "workflow.input.acquire",
                "contract.local.acquire",
                "workspace.invoices",
                &json!({
                    "source_collection": { "source": "path", "path": "/input/invoices" },
                    "document_kind": { "source": "literal", "value": "invoice" },
                    "intent_digest": { "source": "literal", "value": analysis.raw_digest.as_prefixed_str() }
                }),
                "read_only",
            ),
            action_node(
                "extract_invoice_dates",
                "workflow.date.extract",
                "contract.local.parse",
                "workspace.invoices",
                &json!({
                    "documents": { "source": "path", "path": "/results/acquire_invoice_batch/outputs" },
                    "date_field": { "source": "literal", "value": "invoice_date" },
                    "date_format": { "source": "literal", "value": "iso_8601" }
                }),
                "idempotent",
            ),
            action_node(
                "sort_invoices_by_date",
                "workflow.records.sort_by_date",
                "contract.local.sort",
                "workspace.invoices",
                &json!({
                    "dated_records": { "source": "path", "path": "/results/extract_invoice_dates/outputs" },
                    "sort_key": { "source": "literal", "value": "date" },
                    "order": { "source": "literal", "value": order }
                }),
                "idempotent",
            ),
            action_node(
                "verify_sorted_invoices",
                "workflow.output.verify",
                "contract.local.verify",
                "workspace.invoices",
                &json!({
                    "sorted_records": { "source": "path", "path": "/results/sort_invoices_by_date/outputs" },
                    "expected_invariant": { "source": "literal", "value": "monotonic_date_order" }
                }),
                "read_only",
            ),
        ]
    });
    WorkflowBlueprint {
        name_prefix: "Classement des factures par date".to_owned(),
        operations_label: "acquire+date_extract+sort_by_date+verify",
        assumption_note: format!(
            "Pipeline séquentiel de classement chronologique ({order}) généré localement sans appel modèle."
        ),
        max_step_activations: 10,
        max_concurrent_action_executions: 1,
        body,
        success_when: json!({
            "op": "eq",
            "path": "/results/verify_sorted_invoices/outputs/verified",
            "value": true
        }),
    }
}

fn build_table_row_count_blueprint(analysis: &IntentAnalysis) -> WorkflowBlueprint {
    let body = json!({
        "id": "table_row_counting_pipeline",
        "kind": "sequence",
        "steps": [
            action_node(
                "discover_tables",
                "workflow.table.discover",
                "contract.local.acquire",
                "workspace.tables",
                &json!({
                    "source_scope": { "source": "path", "path": "/input/tables" },
                    "target_unit": { "source": "literal", "value": "table_rows" },
                    "intent_digest": { "source": "literal", "value": analysis.raw_digest.as_prefixed_str() }
                }),
                "read_only",
            ),
            {
                "id": "count_each_table",
                "kind": "for_each",
                "items": { "source": "path", "path": "/input/tables" },
                "max_items": 500,
                "batch_size": 25,
                "body": action_node(
                    "count_table_rows",
                    "workflow.table.count_rows",
                    "contract.local.iterate",
                    "workspace.tables",
                    &json!({
                        "table": { "source": "path", "path": "/items/count_each_table/value" },
                        "table_index": { "source": "path", "path": "/items/count_each_table/index" },
                        "item_digest": { "source": "path", "path": "/items/count_each_table/item_digest" }
                    }),
                    "read_only",
                ),
                "after_batch": action_node(
                    "summarize_table_counts",
                    "workflow.aggregate.summarize",
                    "contract.local.aggregate",
                    "workspace.tables",
                    &json!({
                        "batch": { "source": "path", "path": "/items/count_each_table/batch" },
                        "metric": { "source": "literal", "value": "row_count_per_table" }
                    }),
                    "idempotent",
                )
            },
            action_node(
                "render_row_count_summary",
                "workflow.artifact.render",
                "contract.local.verify",
                "workspace.tables",
                &json!({
                    "discovered_tables": { "source": "path", "path": "/results/discover_tables/outputs" },
                    "iteration_summary": { "source": "path", "path": "/results/count_each_table/outputs" },
                    "output_format": { "source": "literal", "value": "row_count_summary" }
                }),
                "idempotent",
            ),
        ]
    });
    WorkflowBlueprint {
        name_prefix: "Comptage des lignes par tableau".to_owned(),
        operations_label: "discover+for_each(count_rows,summarize)+render",
        assumption_note: "Pipeline v1.2 itératif borné (`for_each`, max_items=500, batch_size=25) compilé localement sans appel modèle.".to_owned(),
        max_step_activations: 600,
        max_concurrent_action_executions: 1,
        body,
        success_when: json!({
            "op": "eq",
            "path": "/results/render_row_count_summary/outputs/complete",
            "value": true
        }),
    }
}

fn build_csv_reconciliation_blueprint(analysis: &IntentAnalysis) -> WorkflowBlueprint {
    let seq_id = format!("csv_reconciliation_{}", analysis.short_hash);
    let body = json!({
        "id": seq_id,
        "kind": "sequence",
        "steps": [
            action_node(
                "acquire_csv_inputs",
                "workflow.input.acquire",
                "contract.local.acquire",
                "workspace.csv",
                &json!({
                    "data_revision": { "source": "path", "path": "/input/data_revision_id" },
                    "focus_terms": { "source": "literal", "value": analysis.focus_terms },
                    "intent_digest": { "source": "literal", "value": analysis.raw_digest.as_prefixed_str() }
                }),
                "read_only",
            ),
            action_node(
                "reconcile_csv_tables",
                "demo.data.reconcile",
                "demo.contract.reconciliation",
                "workspace.csv",
                &json!({
                    "acquired": { "source": "path", "path": "/results/acquire_csv_inputs/outputs" },
                    "reconcile_scope": { "source": "literal", "value": analysis.keyword_slug }
                }),
                "idempotent",
            ),
            action_node(
                "verify_csv_reconciliation",
                "workflow.output.verify",
                "contract.local.verify",
                "workspace.csv",
                &json!({
                    "reconciliation": { "source": "path", "path": "/results/reconcile_csv_tables/outputs" },
                    "check": { "source": "literal", "value": "reconciliation_balanced" }
                }),
                "read_only",
            ),
        ]
    });
    WorkflowBlueprint {
        name_prefix: "Rapprochement CSV déterministe".to_owned(),
        operations_label: "acquire+reconcile+verify",
        assumption_note:
            "Pipeline de rapprochement CSV structuré (`demo.data.reconcile`) sans appel modèle."
                .to_owned(),
        max_step_activations: 10,
        max_concurrent_action_executions: 1,
        body,
        success_when: json!({
            "op": "eq",
            "path": "/results/verify_csv_reconciliation/outputs/verified",
            "value": true
        }),
    }
}

fn build_ci_verify_blueprint(analysis: &IntentAnalysis) -> WorkflowBlueprint {
    let seq_id = format!("build_verify_pipeline_{}", analysis.short_hash);
    let body = json!({
        "id": seq_id,
        "kind": "sequence",
        "steps": [
            action_node(
                "prepare_build_target",
                "workflow.build.compile",
                "contract.local.build",
                "workspace.build",
                &json!({
                    "workspace_revision": { "source": "path", "path": "/input/workspace_revision" },
                    "focus_terms": { "source": "literal", "value": analysis.focus_terms },
                    "intent_digest": { "source": "literal", "value": analysis.raw_digest.as_prefixed_str() }
                }),
                "idempotent",
            ),
            {
                "id": "parallel_verification_checks",
                "kind": "parallel",
                "join": "all",
                "branches": [
                    action_node(
                        "execute_test_suite",
                        "workflow.tests.execute",
                        "contract.local.tests",
                        "workspace.build",
                        &json!({
                            "build_outputs": { "source": "path", "path": "/results/prepare_build_target/outputs" }
                        }),
                        "read_only",
                    ),
                    action_node(
                        "verify_quality_gates",
                        "workflow.output.verify",
                        "contract.local.verify",
                        "workspace.build",
                        &json!({
                            "build_outputs": { "source": "path", "path": "/results/prepare_build_target/outputs" },
                            "target_slug": { "source": "literal", "value": analysis.keyword_slug }
                        }),
                        "read_only",
                    ),
                ]
            },
            action_node(
                "render_verification_report",
                "workflow.artifact.render",
                "contract.local.render",
                "workspace.build",
                &json!({
                    "checks_summary": { "source": "path", "path": "/results/parallel_verification_checks/outputs" },
                    "report_format": { "source": "literal", "value": "audit_report" }
                }),
                "idempotent",
            ),
        ]
    });
    WorkflowBlueprint {
        name_prefix: "Pipeline build, tests et vérification".to_owned(),
        operations_label: "compile+parallel(tests,verify)+render",
        assumption_note: "Pipeline DAG parallèle borné (`max_concurrent_action_executions = 2`) sans appel modèle.".to_owned(),
        max_step_activations: 12,
        max_concurrent_action_executions: 2,
        body,
        success_when: json!({
            "op": "eq",
            "path": "/results/render_verification_report/outputs/complete",
            "value": true
        }),
    }
}

fn build_extraction_index_blueprint(analysis: &IntentAnalysis) -> WorkflowBlueprint {
    let seq_id = format!("extraction_index_pipeline_{}", analysis.short_hash);
    let entity_kind = if has_any(&analysis.tokens, &["email", "emails", "mail", "adresses"]) {
        "email_address"
    } else {
        "structured_entity"
    };
    let output_format = if has_any(&analysis.tokens, &["json"]) {
        "json_index"
    } else if has_any(&analysis.tokens, &["csv"]) {
        "csv_index"
    } else {
        "structured_index"
    };
    let body = json!({
        "id": seq_id,
        "kind": "sequence",
        "steps": [
            action_node(
                "parse_input_records",
                "workflow.document.parse",
                "contract.local.parse",
                "workspace.extract",
                &json!({
                    "source_stream": { "source": "path", "path": "/input/source_stream" },
                    "focus_terms": { "source": "literal", "value": analysis.focus_terms },
                    "intent_digest": { "source": "literal", "value": analysis.raw_digest.as_prefixed_str() }
                }),
                "read_only",
            ),
            action_node(
                "extract_target_entities",
                "workflow.extract.pattern",
                "contract.local.extract",
                "workspace.extract",
                &json!({
                    "parsed_records": { "source": "path", "path": "/results/parse_input_records/outputs" },
                    "entity_kind": { "source": "literal", "value": entity_kind }
                }),
                "idempotent",
            ),
            action_node(
                "build_structured_index",
                "workflow.index.build",
                "contract.local.index",
                "workspace.extract",
                &json!({
                    "entities": { "source": "path", "path": "/results/extract_target_entities/outputs" },
                    "output_format": { "source": "literal", "value": output_format }
                }),
                "idempotent",
            ),
        ]
    });
    WorkflowBlueprint {
        name_prefix: "Extraction et indexation structurée".to_owned(),
        operations_label: "parse+extract_pattern+index_build",
        assumption_note: format!(
            "Pipeline d'extraction (`{entity_kind}`) et d'indexation (`{output_format}`) compilé localement sans modèle."
        ),
        max_step_activations: 10,
        max_concurrent_action_executions: 1,
        body,
        success_when: json!({
            "op": "eq",
            "path": "/results/build_structured_index/outputs/indexed",
            "value": true
        }),
    }
}

fn build_confidential_local_blueprint(analysis: &IntentAnalysis) -> WorkflowBlueprint {
    let seq_id = format!("confidential_local_flow_{}", analysis.short_hash);
    let body = json!({
        "id": seq_id,
        "kind": "sequence",
        "steps": [
            action_node(
                "observe_isolated_inputs",
                "demo.data.observe",
                "demo.contract.observe",
                "confidential.local",
                &json!({
                    "data_revision": { "source": "path", "path": "/input/data_revision_id" },
                    "isolation_policy": { "source": "literal", "value": "strict_local_no_egress" },
                    "intent_digest": { "source": "literal", "value": analysis.raw_digest.as_prefixed_str() }
                }),
                "read_only",
            ),
            action_node(
                "verify_confidential_isolation",
                "workflow.output.verify",
                "contract.local.verify",
                "confidential.local",
                &json!({
                    "observed": { "source": "path", "path": "/results/observe_isolated_inputs/outputs" },
                    "egress_policy": { "source": "literal", "value": "forbidden" }
                }),
                "read_only",
            ),
        ]
    });
    WorkflowBlueprint {
        name_prefix: "Flux confidentiel strictement local".to_owned(),
        operations_label: "observe+verify_isolation",
        assumption_note:
            "Workflow isolé sous `model_policy = forbidden` sans sortie réseau ni appel modèle."
                .to_owned(),
        max_step_activations: 8,
        max_concurrent_action_executions: 1,
        body,
        success_when: json!({
            "op": "eq",
            "path": "/results/verify_confidential_isolation/outputs/verified",
            "value": true
        }),
    }
}

fn build_local_validation_blueprint(analysis: &IntentAnalysis) -> WorkflowBlueprint {
    let seq_id = format!("local_validation_flow_{}", analysis.short_hash);
    let body = json!({
        "id": seq_id,
        "kind": "sequence",
        "steps": [
            action_node(
                "observe_local_flow",
                "demo.data.observe",
                "demo.contract.observe",
                "local.validation",
                &json!({
                    "input_payload": { "source": "path", "path": "/input/payload" },
                    "focus_terms": { "source": "literal", "value": analysis.focus_terms },
                    "intent_digest": { "source": "literal", "value": analysis.raw_digest.as_prefixed_str() }
                }),
                "read_only",
            ),
            action_node(
                "verify_local_invariants",
                "workflow.output.verify",
                "contract.local.verify",
                "local.validation",
                &json!({
                    "observed": { "source": "path", "path": "/results/observe_local_flow/outputs" },
                    "expected_mode": { "source": "literal", "value": "deterministic_replay" }
                }),
                "read_only",
            ),
            action_node(
                "render_local_validation",
                "demo.data.render",
                "demo.contract.render",
                "local.validation",
                &json!({
                    "verification": { "source": "path", "path": "/results/verify_local_invariants/outputs" }
                }),
                "idempotent",
            ),
        ]
    });
    WorkflowBlueprint {
        name_prefix: "Validation et simulation de flux local".to_owned(),
        operations_label: "observe+verify+render",
        assumption_note:
            "Flux déterministe v1.2 prêt pour validation, simulation bornée et publication locale."
                .to_owned(),
        max_step_activations: 10,
        max_concurrent_action_executions: 1,
        body,
        success_when: json!({
            "op": "eq",
            "path": "/results/render_local_validation/outputs/complete",
            "value": true
        }),
    }
}

fn build_generic_clear_blueprint(analysis: &IntentAnalysis) -> WorkflowBlueprint {
    let seq_id = format!("workflow_plan_{}", analysis.keyword_slug);
    let prepare_id = format!("prepare_{}", analysis.short_hash);
    let execute_id = format!("execute_{}", analysis.short_hash);
    let verify_id = format!("verify_{}", analysis.short_hash);
    let prepare_path = format!("/results/{prepare_id}/outputs");
    let execute_path = format!("/results/{execute_id}/outputs");
    let success_path = format!("/results/{verify_id}/outputs/verified");

    let body = json!({
        "id": seq_id,
        "kind": "sequence",
        "steps": [
            action_node(
                &prepare_id,
                "workflow.step.prepare",
                "contract.local.prepare",
                "workspace.data",
                &json!({
                    "input_context": { "source": "path", "path": "/input/context" },
                    "focus_terms": { "source": "literal", "value": analysis.focus_terms },
                    "intent_digest": { "source": "literal", "value": analysis.raw_digest.as_prefixed_str() }
                }),
                "read_only",
            ),
            action_node(
                &execute_id,
                "workflow.step.execute",
                "contract.local.execute",
                "workspace.data",
                &json!({
                    "prepared": { "source": "path", "path": prepare_path },
                    "plan_slug": { "source": "literal", "value": analysis.keyword_slug }
                }),
                "idempotent",
            ),
            action_node(
                &verify_id,
                "workflow.output.verify",
                "contract.local.verify",
                "workspace.data",
                &json!({
                    "executed": { "source": "path", "path": execute_path },
                    "intent_digest": { "source": "literal", "value": analysis.raw_digest.as_prefixed_str() }
                }),
                "read_only",
            ),
        ]
    });
    WorkflowBlueprint {
        name_prefix: format!("Plan local : {}", analysis.focus_terms.join(" ")),
        operations_label: "prepare+execute+verify",
        assumption_note: "Pipeline déterministe en 3 étapes généré localement depuis les termes clés de l'intention.".to_owned(),
        max_step_activations: 10,
        max_concurrent_action_executions: 1,
        body,
        success_when: json!({
            "op": "eq",
            "path": success_path,
            "value": true
        }),
    }
}

fn build_clarification_blueprint(
    analysis: &IntentAnalysis,
    reason: &str,
    question_count: usize,
) -> WorkflowBlueprint {
    let seq_id = format!("clarification_pending_{}", analysis.short_hash);
    let capture_id = format!("capture_scope_{}", analysis.short_hash);
    let clarify_id = format!("clarify_requirements_{}", analysis.short_hash);
    let capture_path = format!("/results/{capture_id}/outputs");
    let success_path = format!("/results/{clarify_id}/outputs/clarified");

    let body = json!({
        "id": seq_id,
        "kind": "sequence",
        "steps": [
            action_node(
                &capture_id,
                "workflow.step.prepare",
                "contract.local.prepare",
                "draft.clarification",
                &json!({
                    "raw_input": { "source": "path", "path": "/input/context" },
                    "focus_terms": { "source": "literal", "value": analysis.focus_terms },
                    "ambiguity_reason": { "source": "literal", "value": reason },
                    "intent_digest": { "source": "literal", "value": analysis.raw_digest.as_prefixed_str() }
                }),
                "read_only",
            ),
            action_node(
                &clarify_id,
                "workflow.clarify.specify",
                "contract.local.clarify",
                "draft.clarification",
                &json!({
                    "captured_scope": { "source": "path", "path": capture_path },
                    "open_questions_count": { "source": "literal", "value": question_count },
                    "requires_save_before_publish": { "source": "literal", "value": true }
                }),
                "never",
            ),
        ]
    });
    WorkflowBlueprint {
        name_prefix: format!("Brouillon à clarifier : {}", analysis.focus_terms.join(" ")),
        operations_label: "prepare+clarify_specify",
        assumption_note: format!(
            "Brouillon inspectable généré malgré l'ambiguïté ({reason}) : publication bloquée tant que les questions ouvertes n'ont pas été résolues."
        ),
        max_step_activations: 6,
        max_concurrent_action_executions: 1,
        body,
        success_when: json!({
            "op": "eq",
            "path": success_path,
            "value": true
        }),
    }
}

fn build_workflow_document(
    workflow_id: &str,
    intent_trimmed: &str,
    blueprint: &WorkflowBlueprint,
) -> Value {
    let title_suffix = truncate_chars(intent_trimmed, 72);
    let name = truncate_chars(&format!("{} ({title_suffix})", blueprint.name_prefix), 240);
    let description = truncate_chars(intent_trimmed, 2000);
    json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": workflow_id,
        "version": 1,
        "name": name,
        "description": description,
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 300,
            "max_step_activations": blueprint.max_step_activations,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": blueprint.max_concurrent_action_executions
        },
        "body": blueprint.body,
        "completion": {
            "success_when": blueprint.success_when
        }
    })
}

fn collect_consumed_context_refs(request: &IntentCompilationRequest<'_>) -> Vec<IntentContextRef> {
    let mut refs = request.context_refs.clone();
    refs.push(IntentContextRef {
        kind: "target_workflow_id".to_owned(),
        value: request.workflow_id.to_owned(),
    });
    if let Some(intent_id) = request.intent_id.map(str::trim).filter(|s| !s.is_empty()) {
        refs.push(IntentContextRef {
            kind: "intent_id".to_owned(),
            value: intent_id.to_owned(),
        });
    }
    if let Some(profile_ref) = request
        .provider_profile_ref
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        refs.push(IntentContextRef {
            kind: "provider_profile_ref".to_owned(),
            value: profile_ref.to_owned(),
        });
    }
    if let Some(budget) = request.budget_micros {
        refs.push(IntentContextRef {
            kind: "budget_microusd".to_owned(),
            value: budget.to_string(),
        });
    }
    refs
}

fn build_assumptions(
    provenance: &ContextProvenance,
    constraint: IntentModelConstraint,
    blueprint: &WorkflowBlueprint,
    status: CompiledIntentStatus,
    body_digest: &Sha256Digest,
) -> Vec<String> {
    let mut assumptions = Vec::with_capacity(6 + provenance.consumed_context_refs.len());
    assumptions.push(format!(
        "intent_digest:{}",
        provenance.intent_digest.as_prefixed_str()
    ));
    assumptions.push(format!(
        "normalized_intent_digest:{}",
        provenance.normalized_intent_digest.as_prefixed_str()
    ));
    assumptions.push(format!(
        "synthesis_mode={} model_policy={} constraint={} model_calls_executed={}",
        provenance.synthesis_mode,
        provenance.model_policy_effective,
        constraint.as_str(),
        provenance.model_calls_executed
    ));
    assumptions.push(format!(
        "validation_summary:{}",
        provenance.validation_summary
    ));
    for ctx_ref in &provenance.consumed_context_refs {
        assumptions.push(format!("context_ref:{}={}", ctx_ref.kind, ctx_ref.value));
    }
    assumptions.push(blueprint.assumption_note.clone());
    if status == CompiledIntentStatus::NeedsClarification {
        assumptions.push(format!(
            "unresolved_body_sha256:{}",
            body_digest.as_prefixed_str()
        ));
    }
    assumptions
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let truncated: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{truncated}…")
}

/// Formate un diagnostic de compilation locale sans liaison pour l'affichage ou le suivi.
#[must_use]
pub fn format_local_compile_problem(problem: &LocalReferenceProblem) -> &'static str {
    match problem {
        LocalReferenceProblem::DuplicateNode(_) => {
            "Identifiant de nœud dupliqué dans la définition."
        }
        LocalReferenceProblem::UnknownBinding(_) => "Slot de liaison absent de la définition.",
        LocalReferenceProblem::UnknownNode { .. } => {
            "Le nœud référencé est absent de la définition."
        }
    }
}

/// Formate un problème de visibilité de résultat pour la validation locale.
#[must_use]
pub fn format_visibility_problem(
    problem: &ResultVisibilityProblem,
) -> (&'static str, &'static str) {
    match problem {
        ResultVisibilityProblem::NotDominated(_) => (
            "NotDominated",
            "Le nœud producteur n'est pas garanti terminé avant cette lecture.",
        ),
        ResultVisibilityProblem::CrossBranchRead(_) => (
            "CrossBranchRead",
            "Lecture interdite entre branches parallèles concurrentes.",
        ),
        ResultVisibilityProblem::IterationLocalRead(_) => (
            "IterationLocalRead",
            "Lecture de résultat ou d'élément hors de la portée d'itération active.",
        ),
        ResultVisibilityProblem::ItemReadRequiresLoop => (
            "ItemReadRequiresLoop",
            "Une lecture de `/items` exige une boucle `for_each` englobante.",
        ),
    }
}

impl fmt::Display for CompiledIntentStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ready => f.write_str("ready"),
            Self::NeedsClarification => f.write_str("needs_clarification"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile(intent_text: &str, workflow_id: &str) -> CompiledIntentDraft {
        StructuredIntentCompiler
            .synthesize_draft(&IntentCompilationRequest {
                workflow_id,
                intent_text,
                intent_id: Some("test-intent"),
                provider_profile_ref: None,
                provider_locality: None,
                requested_profile_allowed_by_policy: true,
                model_constraint: IntentModelConstraint::Unbounded,
                budget_micros: Some(0),
                context_refs: vec![IntentContextRef {
                    kind: "wire_digest".to_owned(),
                    value: "sha256:deadbeef".to_owned(),
                }],
            })
            .expect("compilation d'intention valide")
    }

    #[test]
    fn distinct_intents_produce_distinct_non_fail_validated_dags() {
        let invoices = compile("Classer des factures par date", "wf.factures.date");
        let tables = compile("Compter les lignes de chaque tableau", "wf.tableaux.lignes");

        assert_eq!(invoices.status, CompiledIntentStatus::Ready);
        assert_eq!(tables.status, CompiledIntentStatus::Ready);
        assert!(invoices.open_questions.is_empty());
        assert!(tables.open_questions.is_empty());
        assert_ne!(
            invoices.document.get("body"),
            tables.document.get("body"),
            "Deux intentions différentes doivent produire des DAG distincts"
        );
        assert_ne!(
            invoices.definition.body().kind_name(),
            crate::ast::NodeKindName::Fail
        );
        assert_ne!(
            tables.definition.body().kind_name(),
            crate::ast::NodeKindName::Fail
        );
        let serialized_tables =
            String::from_utf8(tables.normalized_bytes.clone()).expect("UTF-8 valide");
        assert!(serialized_tables.contains("for_each"));
        assert!(
            invoices
                .assumptions
                .iter()
                .any(|a| a.contains(&invoices.provenance.intent_digest.as_prefixed_str()))
        );
        assert_eq!(invoices.provenance.model_calls_executed, 0);
        let roundtrip: ContextProvenance = serde_json::from_value(
            serde_json::to_value(&invoices.provenance).expect("serialize provenance"),
        )
        .expect("deserialize provenance");
        assert_eq!(roundtrip, invoices.provenance);
        let compiled_local = compile_local_bindingless_workflow(&invoices.normalized_bytes)
            .expect("compilation locale");
        assert_eq!(
            compiled_local.required_capabilities,
            vec![
                "workflow.date.extract",
                "workflow.input.acquire",
                "workflow.output.verify",
                "workflow.records.sort_by_date",
            ]
        );
    }

    #[test]
    fn ambiguous_and_conflicting_intents_raise_open_questions() {
        for intent in [
            "Fais le nécessaire sur mes données",
            "Traite mes fichiers",
            "Classe les factures par date et supprime tout",
            "Do something with my files",
            "Organize my stuff later",
        ] {
            let compiled = compile(intent, "wf.ambig.unit");
            assert_eq!(
                compiled.status,
                CompiledIntentStatus::NeedsClarification,
                "intention `{intent}` attendue ambiguë"
            );
            assert!(
                !compiled.open_questions.is_empty(),
                "questions ouvertes attendues pour `{intent}`"
            );
            let body_jcs = serde_jcs::to_vec(
                compiled
                    .document
                    .get("body")
                    .expect("body dans document compilé"),
            )
            .expect("JCS body");
            let marker = format!(
                "unresolved_body_sha256:{}",
                Sha256Digest::from_bytes(&body_jcs).as_prefixed_str()
            );
            assert!(compiled.assumptions.contains(&marker));
            assert_ne!(
                compiled.definition.body().kind_name(),
                crate::ast::NodeKindName::Fail
            );
        }
    }

    #[test]
    fn policy_enforces_fail_closed_refusal_for_remote_local_and_unverified_profiles() {
        let forbidden_req = IntentCompilationRequest {
            workflow_id: "wf.policy",
            intent_text: "Classer des factures par date",
            intent_id: None,
            provider_profile_ref: Some("openai-cloud-gpt"),
            provider_locality: Some(IntentProfileLocality::ApprovedRemote),
            requested_profile_allowed_by_policy: true,
            model_constraint: IntentModelConstraint::Forbidden,
            budget_micros: Some(5_000),
            context_refs: Vec::new(),
        };
        assert!(matches!(
            StructuredIntentCompiler.synthesize_draft(&forbidden_req),
            Err(IntentCompilerError::ModelPolicyForbidden { .. })
        ));

        let local_only_req = IntentCompilationRequest {
            model_constraint: IntentModelConstraint::LocalOnly,
            ..forbidden_req.clone()
        };
        assert!(matches!(
            StructuredIntentCompiler.synthesize_draft(&local_only_req),
            Err(IntentCompilerError::DataLocalityViolation { .. })
        ));

        let unbounded_no_remote_port = IntentCompilationRequest {
            model_constraint: IntentModelConstraint::Unbounded,
            ..forbidden_req
        };
        assert!(matches!(
            StructuredIntentCompiler.synthesize_draft(&unbounded_no_remote_port),
            Err(IntentCompilerError::RemoteSynthesisUnavailable { .. })
        ));

        // Configured local_only LLM profile MUST fail closed under Forbidden or budget_micros = 0.
        let local_llm_forbidden = IntentCompilationRequest {
            workflow_id: "wf.policy",
            intent_text: "Classer des factures par date",
            intent_id: None,
            provider_profile_ref: Some("prof-configured-ollama"),
            provider_locality: Some(IntentProfileLocality::LocalOnly),
            requested_profile_allowed_by_policy: true,
            model_constraint: IntentModelConstraint::Forbidden,
            budget_micros: Some(5_000),
            context_refs: Vec::new(),
        };
        assert!(matches!(
            StructuredIntentCompiler.synthesize_draft(&local_llm_forbidden),
            Err(IntentCompilerError::ModelPolicyForbidden { .. })
        ));
        let local_llm_zero_budget = IntentCompilationRequest {
            model_constraint: IntentModelConstraint::LocalOnly,
            budget_micros: Some(0),
            ..local_llm_forbidden.clone()
        };
        assert!(matches!(
            StructuredIntentCompiler.synthesize_draft(&local_llm_zero_budget),
            Err(IntentCompilerError::ModelPolicyForbidden { .. })
        ));

        // Heuristic bypass strings like "ollama-local" or "local-proxy" MUST fail closed.
        for bad_local_alias in ["ollama-local", "local-vllm", "local-proxy"] {
            let alias_forbidden = IntentCompilationRequest {
                provider_profile_ref: Some(bad_local_alias),
                provider_locality: None,
                model_constraint: IntentModelConstraint::Forbidden,
                budget_micros: Some(5_000),
                ..local_llm_forbidden.clone()
            };
            assert!(matches!(
                StructuredIntentCompiler.synthesize_draft(&alias_forbidden),
                Err(IntentCompilerError::ModelPolicyForbidden { .. })
            ));
            let alias_local_only = IntentCompilationRequest {
                model_constraint: IntentModelConstraint::LocalOnly,
                ..alias_forbidden
            };
            assert!(matches!(
                StructuredIntentCompiler.synthesize_draft(&alias_local_only),
                Err(IntentCompilerError::DataLocalityViolation { .. })
            ));
        }
    }

    #[test]
    fn local_bindingless_compiler_rejects_unknown_operation() {
        let unknown_op = json!({
            "schema_version": "unleash.workflow.v1.2",
            "workflow_id": "wf.bad.op",
            "version": 1,
            "name": "Bad op",
            "description": "Opération non qualifiée",
            "model_policy": "forbidden",
            "bindings": {},
            "budget": {
                "max_duration_seconds": 60,
                "max_step_activations": 2,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 1
            },
            "body": {
                "id": "bad_action",
                "kind": "action",
                "operation": { "id": "untrusted.network.fetch", "version": 1 },
                "contract_profile": { "id": "contract.bad", "version": 1 },
                "scope_key": "workspace.net",
                "inputs": {},
                "timeout_seconds": 10,
                "max_attempts": 1,
                "retry_policy": "never"
            },
            "completion": {
                "success_when": { "op": "exists", "path": "/results/bad_action" }
            }
        });
        assert!(matches!(
            verify_untrusted_candidate_document(&unknown_op),
            Err(IntentCompilerError::ValidationFailed(_))
        ));

        let csv_reconcile = compile(
            "Reconcile monthly bank and invoice CSV exports",
            "wf.csv.bank",
        );
        let csv_json = String::from_utf8(csv_reconcile.normalized_bytes).expect("UTF-8 valide");
        assert!(csv_json.contains("demo.data.reconcile"));
    }

    #[test]
    fn local_bindingless_compiler_rejects_cross_branch_read() {
        let cross_branch = json!({
            "schema_version": "unleash.workflow.v1.2",
            "workflow_id": "wf.bad.parallel",
            "version": 1,
            "name": "Bad parallel",
            "description": "Lecture croisée parallèle",
            "model_policy": "forbidden",
            "bindings": {},
            "budget": {
                "max_duration_seconds": 60,
                "max_step_activations": 5,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 2
            },
            "body": {
                "id": "par",
                "kind": "parallel",
                "join": "all",
                "branches": [
                    {
                        "id": "b1",
                        "kind": "action",
                        "operation": { "id": "demo.data.observe", "version": 1 },
                        "contract_profile": { "id": "demo.contract.observe", "version": 1 },
                        "scope_key": "workspace.data",
                        "inputs": {},
                        "timeout_seconds": 10,
                        "max_attempts": 1,
                        "retry_policy": "read_only"
                    },
                    {
                        "id": "b2",
                        "kind": "action",
                        "operation": { "id": "demo.data.render", "version": 1 },
                        "contract_profile": { "id": "demo.contract.render", "version": 1 },
                        "scope_key": "workspace.data",
                        "inputs": {
                            "leak": { "source": "path", "path": "/results/b1/outputs" }
                        },
                        "timeout_seconds": 10,
                        "max_attempts": 1,
                        "retry_policy": "never"
                    }
                ]
            },
            "completion": {
                "success_when": { "op": "exists", "path": "/results/par" }
            }
        });
        let raw_cross = serde_json::to_vec(&cross_branch).expect("JSON");
        assert!(matches!(
            compile_local_bindingless_workflow(&raw_cross),
            Err(LocalWorkflowCompileError::ResultVisibility(
                ResultVisibilityDiagnostic {
                    problem: ResultVisibilityProblem::CrossBranchRead(_),
                    ..
                }
            ))
        ));
    }
}
