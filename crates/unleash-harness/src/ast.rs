// SPDX-License-Identifier: Apache-2.0
//! AST des définitions de workflow `unleash.workflow.v1`, `v1.1` et `v1.2`, et son décodage strict et borné.

mod decode;
mod json;

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;

use crate::profile::Profile;
use crate::values::{
    Counter, Identifier, Level, MAX_SAFE_INTEGER, ProjectionPath, SafeInteger, Scalar, Text,
    Version, VersionRef,
};

pub use decode::decode;

/// Refus du décodeur avant toute analyse sémantique ou exécution.
#[derive(Debug, Error)]
pub enum DecodeError {
    /// Taille du document supérieure à la borne du parseur.
    #[error("taille de définition {actual} supérieure à la limite {limit}")]
    TooLarge {
        /// Taille reçue, en octets.
        actual: usize,
        /// Borne du parseur, en octets.
        limit: usize,
    },
    /// Document JSON mal formé ou non UTF-8.
    #[error("syntaxe JSON invalide à la ligne {line}, colonne {column}")]
    InvalidSyntax {
        /// Ligne du diagnostic.
        line: usize,
        /// Colonne du diagnostic.
        column: usize,
    },
    /// Un membre d'objet apparaît plusieurs fois.
    #[error("clé JSON dupliquée à la ligne {line}, colonne {column}")]
    DuplicateKey {
        /// Pointeur JSON de la clé dupliquée depuis la racine.
        pointer: String,
        /// Ligne de la seconde occurrence.
        line: usize,
        /// Colonne de la seconde occurrence.
        column: usize,
    },
    /// Profondeur excessive des conteneurs JSON.
    #[error("profondeur JSON excessive à la ligne {line}, colonne {column}")]
    JsonDepth {
        /// Ligne du diagnostic.
        line: usize,
        /// Colonne du diagnostic.
        column: usize,
    },
    /// Une valeur ou une structure ne respecte pas le profil déclaré.
    #[error("définition invalide au pointeur JSON {pointer:?} ({reason})")]
    InvalidStructure {
        /// Pointeur JSON depuis la racine de la définition.
        pointer: String,
        /// Règle de décodage qui a refusé la valeur.
        reason: &'static str,
    },
}

/// Définition dans le profil déclaré, après contrôle de sa forme et de ses limites.
#[derive(Debug, Clone, PartialEq)]
pub struct Definition {
    profile: Profile,
    workflow_id: Identifier,
    version: Version,
    name: Text<1, 256>,
    description: Text<1, 8192>,
    model_policy: Option<ModelPolicy>,
    bindings: BTreeMap<Identifier, Binding>,
    budget: Budget,
    body: Node,
    success_when: Guard,
}

impl Definition {
    /// Profil exact déclaré par le document.
    pub const fn profile(&self) -> Profile {
        self.profile
    }

    /// Tag du profil sur le fil.
    pub const fn schema_version(&self) -> &'static str {
        self.profile.schema_version()
    }

    /// Identifiant stable du workflow.
    pub const fn workflow_id(&self) -> &Identifier {
        &self.workflow_id
    }

    /// Version métier de la définition.
    pub const fn version(&self) -> Version {
        self.version
    }

    /// Nom affichable.
    pub const fn name(&self) -> &Text<1, 256> {
        &self.name
    }

    /// Description affichable.
    pub const fn description(&self) -> &Text<1, 8192> {
        &self.description
    }

    /// Politique explicite dans les profils v1.1 et v1.2.
    pub const fn model_policy(&self) -> Option<ModelPolicy> {
        self.model_policy
    }

    /// Liaisons déclarées, dans l'ordre des identifiants de slot.
    pub fn bindings(&self) -> impl ExactSizeIterator<Item = (&Identifier, &Binding)> {
        self.bindings.iter()
    }

    /// Liaison du slot demandé.
    pub fn binding(&self, slot: &Identifier) -> Option<&Binding> {
        self.bindings.get(slot)
    }

    /// Plafonds déclarés par la définition.
    pub const fn budget(&self) -> &Budget {
        &self.budget
    }

    /// Racine de l'arbre de contrôle.
    pub const fn body(&self) -> &Node {
        &self.body
    }

    /// Garde de réussite évaluée après le corps du workflow.
    pub const fn success_when(&self) -> &Guard {
        &self.success_when
    }
}

/// Politique d'accès aux modèles déclarée dans un profil d'automatisation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ModelPolicy {
    /// Aucun appel modèle.
    Forbidden,
    /// Appels sous les bornes déclarées et les autorisations applicables.
    AllowedBounded,
}

/// Liaison de slot publiée dans la définition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Binding {
    /// Slot associé à une version exacte de rôle.
    Fixed {
        /// Rôle épinglé.
        role: VersionRef,
    },
    /// Slot à lier par une commande explicite avant sa première activation.
    Late {
        /// Niveau requis.
        level: Level,
        /// Capacités permises, dans l'ordre déclaré.
        capability_ceiling: Vec<Identifier>,
        /// Profil de contrat exact.
        contract_profile: VersionRef,
    },
}

/// Plafonds demandés par le workflow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Budget {
    duration_seconds: Counter<1, 2_592_000>,
    step_activations: Counter<1, 100_000>,
    llm_calls: Counter<0, 10_000>,
    output_tokens: Counter<0, 10_000_000>,
    cost_microusd: Counter<0, MAX_SAFE_INTEGER>,
    agent_executions: Counter<0, 50>,
    concurrent_action_executions: Option<Counter<0, 50>>,
}

impl Budget {
    /// Durée maximale du run en secondes.
    pub const fn max_duration_seconds(&self) -> Counter<1, 2_592_000> {
        self.duration_seconds
    }

    /// Plafond cumulé d'activations.
    pub const fn max_step_activations(&self) -> Counter<1, 100_000> {
        self.step_activations
    }

    /// Nombre maximal d'appels modèle.
    pub const fn max_llm_calls(&self) -> Counter<0, 10_000> {
        self.llm_calls
    }

    /// Nombre maximal de tokens de sortie.
    pub const fn max_output_tokens(&self) -> Counter<0, 10_000_000> {
        self.output_tokens
    }

    /// Coût maximal des appels modèle en micro-USD.
    pub const fn max_cost_microusd(&self) -> Counter<0, MAX_SAFE_INTEGER> {
        self.cost_microusd
    }

    /// Plafond d'invocations agentes simultanées.
    pub const fn max_agent_executions(&self) -> Counter<0, 50> {
        self.agent_executions
    }

    /// Plafond de workers d'action simultanés dans les profils v1.1 et v1.2.
    pub const fn max_concurrent_action_executions(&self) -> Option<Counter<0, 50>> {
        self.concurrent_action_executions
    }
}

/// Nœud identifié de l'AST.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    id: Identifier,
    kind: NodeKind,
}

impl Node {
    /// Identifiant du nœud dans la définition.
    pub const fn id(&self) -> &Identifier {
        &self.id
    }

    /// Forme et contenu du nœud.
    pub const fn kind(&self) -> &NodeKind {
        &self.kind
    }

    /// Tag de la variante du nœud.
    pub const fn kind_name(&self) -> NodeKindName {
        match &self.kind {
            NodeKind::Task(_) => NodeKindName::Task,
            NodeKind::Sequence(_) => NodeKindName::Sequence,
            NodeKind::Parallel(_) => NodeKindName::Parallel,
            NodeKind::Choice(_) => NodeKindName::Choice,
            NodeKind::Repeat(_) => NodeKindName::Repeat,
            NodeKind::Fail(_) => NodeKindName::Fail,
            NodeKind::Action(_) => NodeKindName::Action,
            NodeKind::ForEach(_) => NodeKindName::ForEach,
        }
    }

    /// Type d'une tâche agente, si le nœud est une tâche.
    pub const fn task_type(&self) -> Option<TaskType> {
        match &self.kind {
            NodeKind::Task(task) => Some(task.task_type()),
            _ => None,
        }
    }

    /// Parcours en préordre, dans l'ordre des enfants déclaré par le document.
    pub fn walk(&self) -> impl Iterator<Item = &Node> {
        let mut pending = vec![self];
        std::iter::from_fn(move || {
            let node = pending.pop()?;
            match node.kind() {
                NodeKind::Sequence(sequence) => pending.extend(sequence.steps.iter().rev()),
                NodeKind::Parallel(parallel) => pending.extend(parallel.branches.iter().rev()),
                NodeKind::Choice(choice) => {
                    pending.push(choice.otherwise());
                    pending.extend(choice.cases.iter().rev().map(ChoiceCase::then));
                }
                NodeKind::Repeat(repeat) => pending.push(repeat.body()),
                NodeKind::ForEach(iteration) => {
                    pending.extend(iteration.after_batch());
                    pending.push(iteration.body());
                }
                NodeKind::Task(_) | NodeKind::Fail(_) | NodeKind::Action(_) => {}
            }
            Some(node)
        })
    }

    /// Premier nœud de cet identifiant dans le parcours en préordre.
    pub fn find(&self, id: &Identifier) -> Option<&Node> {
        self.walk().find(|node| node.id() == id)
    }
}

/// Variantes du nœud, avec leurs données.
#[derive(Clone, Debug, PartialEq)]
pub enum NodeKind {
    /// Tâche sous un rôle lié.
    Task(TaskNode),
    /// Enfants exécutés dans l'ordre.
    Sequence(SequenceNode),
    /// Branches concurrentes et jointure.
    Parallel(ParallelNode),
    /// Alternatives ordonnées.
    Choice(ChoiceNode),
    /// Boucle bornée conditionnelle.
    Repeat(RepeatNode),
    /// Échec local déclaré.
    Fail(FailNode),
    /// Feuille d'action des profils v1.1 et v1.2.
    Action(ActionNode),
    /// Itération bornée sur données, propre à v1.2.
    ForEach(ForEachNode),
}

/// Tags fermés des variantes de nœuds.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum NodeKindName {
    /// `task`.
    Task,
    /// `sequence`.
    Sequence,
    /// `parallel`.
    Parallel,
    /// `choice`.
    Choice,
    /// `repeat`.
    Repeat,
    /// `fail`.
    Fail,
    /// `action`.
    Action,
    /// `for_each`.
    ForEach,
}

/// Travail demandé à une tâche agente.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum TaskType {
    /// Exécution de l'entry skill du rôle.
    ExecuteSkill,
    /// Décision du leader.
    LeaderDecision,
    /// Intégration.
    Integrate,
}

/// Tâche sous un rôle, avec ses entrées littérales.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskNode {
    binding: Identifier,
    task_type: TaskType,
    scope_key: Identifier,
    inputs: BTreeMap<String, Value>,
    timeout_seconds: Counter<1, 86_400>,
    max_attempts: Counter<1, 10>,
}

impl TaskNode {
    /// Slot du rôle de la tâche.
    pub const fn binding(&self) -> &Identifier {
        &self.binding
    }

    /// Nature du travail demandé.
    pub const fn task_type(&self) -> TaskType {
        self.task_type
    }

    /// Clé locale du scope à résoudre par l'admission.
    pub const fn scope_key(&self) -> &Identifier {
        &self.scope_key
    }

    /// Entrées littérales de la tâche.
    pub const fn inputs(&self) -> &BTreeMap<String, Value> {
        &self.inputs
    }

    /// Délai par tentative, en secondes.
    pub const fn timeout_seconds(&self) -> Counter<1, 86_400> {
        self.timeout_seconds
    }

    /// Nombre maximal de tentatives.
    pub const fn max_attempts(&self) -> Counter<1, 10> {
        self.max_attempts
    }
}

/// Enfants ordonnés d'une séquence.
#[derive(Clone, Debug, PartialEq)]
pub struct SequenceNode {
    steps: Vec<Node>,
}

impl SequenceNode {
    /// Étapes dans l'ordre déclaré.
    pub fn steps(&self) -> impl ExactSizeIterator<Item = &Node> {
        self.steps.iter()
    }
}

/// Condition de succès du bloc parallèle.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Join {
    /// Toutes les branches doivent réussir.
    All,
    /// Au moins une branche doit réussir.
    AnySuccess,
    /// Un nombre fixé de branches doit réussir.
    Quorum,
}

/// Bloc de branches avec règle de jointure.
#[derive(Clone, Debug, PartialEq)]
pub struct ParallelNode {
    branches: Vec<Node>,
    join: Join,
    required_successes: Option<Counter<1, 50>>,
}

impl ParallelNode {
    /// Branches dans l'ordre déclaré.
    pub fn branches(&self) -> impl ExactSizeIterator<Item = &Node> {
        self.branches.iter()
    }

    /// Condition de la jointure.
    pub const fn join(&self) -> Join {
        self.join
    }

    /// Seuil de succès d'une jointure quorum.
    pub const fn required_successes(&self) -> Option<Counter<1, 50>> {
        self.required_successes
    }
}

/// Une alternative publiée d'un choix.
#[derive(Clone, Debug, PartialEq)]
pub struct ChoiceCase {
    when: Guard,
    then: Node,
}

impl ChoiceCase {
    /// Garde de sélection de cette alternative.
    pub const fn when(&self) -> &Guard {
        &self.when
    }

    /// Branche sélectionnée lorsque la garde est vraie.
    pub const fn then(&self) -> &Node {
        &self.then
    }
}

/// Choix par gardes ordonnées avec alternative par défaut.
#[derive(Clone, Debug, PartialEq)]
pub struct ChoiceNode {
    cases: Vec<ChoiceCase>,
    otherwise: Box<Node>,
}

impl ChoiceNode {
    /// Alternatives dans leur ordre de sélection.
    pub fn cases(&self) -> impl ExactSizeIterator<Item = &ChoiceCase> {
        self.cases.iter()
    }

    /// Branche par défaut.
    pub fn otherwise(&self) -> &Node {
        &self.otherwise
    }
}

/// Boucle avec garde de sortie et plafond d'itérations.
#[derive(Clone, Debug, PartialEq)]
pub struct RepeatNode {
    body: Box<Node>,
    until: Guard,
    max_iterations: Counter<1, 100>,
}

impl RepeatNode {
    /// Corps répété.
    pub fn body(&self) -> &Node {
        &self.body
    }

    /// Garde de sortie.
    pub const fn until(&self) -> &Guard {
        &self.until
    }

    /// Nombre maximal d'itérations.
    pub const fn max_iterations(&self) -> Counter<1, 100> {
        self.max_iterations
    }
}

/// Échec local avec code et message déclarés.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FailNode {
    code: String,
    message: Text<1, 2048>,
}

impl FailNode {
    /// Code de l'échec.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// Message affichable attaché à l'échec.
    pub const fn message(&self) -> &Text<1, 2048> {
        &self.message
    }
}

/// Source d'une entrée d'action.
#[derive(Clone, Debug, PartialEq)]
pub enum ActionInput {
    /// Valeur littérale du document.
    Literal(Value),
    /// Lecture dans la projection d'activation.
    Path {
        /// Pointeur de projection déclaré.
        path: ProjectionPath,
    },
}

/// Politique de retry demandée pour une feuille action.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum RetryPolicy {
    /// Pas de retry.
    Never,
    /// Retry de lecture.
    ReadOnly,
    /// Retry d'opération idempotente.
    Idempotent,
    /// Réconciliation requise avant une nouvelle tentative.
    ReconcileBeforeRetry,
}

/// Feuille d'action liée à une opération et à un profil de contrat exacts.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionNode {
    operation: VersionRef,
    contract_profile: VersionRef,
    scope_key: Identifier,
    inputs: BTreeMap<String, ActionInput>,
    timeout_seconds: Counter<1, 86_400>,
    max_attempts: Counter<1, 10>,
    retry_policy: RetryPolicy,
}

impl ActionNode {
    /// Version exacte de l'opération.
    pub const fn operation(&self) -> &VersionRef {
        &self.operation
    }

    /// Version exacte du profil de contrat.
    pub const fn contract_profile(&self) -> &VersionRef {
        &self.contract_profile
    }

    /// Clé locale du scope à résoudre par l'admission.
    pub const fn scope_key(&self) -> &Identifier {
        &self.scope_key
    }

    /// Entrées versionnées de l'action.
    pub const fn inputs(&self) -> &BTreeMap<String, ActionInput> {
        &self.inputs
    }

    /// Délai par tentative, en secondes.
    pub const fn timeout_seconds(&self) -> Counter<1, 86_400> {
        self.timeout_seconds
    }

    /// Nombre maximal de tentatives.
    pub const fn max_attempts(&self) -> Counter<1, 10> {
        self.max_attempts
    }

    /// Politique de retry demandée.
    pub const fn retry_policy(&self) -> RetryPolicy {
        self.retry_policy
    }
}

/// Itération bornée sur une collection, avec traitement de fin de lot optionnel.
#[derive(Clone, Debug, PartialEq)]
pub struct ForEachNode {
    items_path: ProjectionPath,
    max_items: Counter<1, 10_000>,
    batch_size: Counter<1, 1000>,
    body: Box<Node>,
    after_batch: Option<Box<Node>>,
}

impl ForEachNode {
    /// Chemin vers la collection immuable.
    pub const fn items_path(&self) -> &ProjectionPath {
        &self.items_path
    }

    /// Nombre maximal d'éléments.
    pub const fn max_items(&self) -> Counter<1, 10_000> {
        self.max_items
    }

    /// Nombre maximal d'éléments par lot.
    pub const fn batch_size(&self) -> Counter<1, 1000> {
        self.batch_size
    }

    /// Corps appliqué à chaque élément.
    pub fn body(&self) -> &Node {
        &self.body
    }

    /// Nœud publié à activer après chaque lot.
    pub fn after_batch(&self) -> Option<&Node> {
        self.after_batch.as_deref()
    }
}

/// Opérateurs fermés d'une garde.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum GuardOp {
    /// Égalité de scalaires.
    Eq,
    /// Inégalité de scalaires.
    Ne,
    /// Inférieur.
    Lt,
    /// Inférieur ou égal.
    Lte,
    /// Supérieur.
    Gt,
    /// Supérieur ou égal.
    Gte,
    /// Appartenance à une liste de scalaires.
    In,
    /// Existence d'une valeur.
    Exists,
    /// Conjonction.
    All,
    /// Disjonction.
    Any,
    /// Négation.
    Not,
}

/// Garde sur des données de projection ou combinaison d'autres gardes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Guard {
    /// Égalité sans conversion de type.
    Eq {
        /// Valeur lue dans la projection.
        path: ProjectionPath,
        /// Scalaire attendu.
        value: Scalar,
    },
    /// Inégalité sans conversion de type.
    Ne {
        /// Valeur lue dans la projection.
        path: ProjectionPath,
        /// Scalaire à comparer.
        value: Scalar,
    },
    /// Comparaison entière stricte inférieure.
    Lt {
        /// Entier lu dans la projection.
        path: ProjectionPath,
        /// Borne supérieure.
        value: SafeInteger,
    },
    /// Comparaison entière inférieure ou égale.
    Lte {
        /// Entier lu dans la projection.
        path: ProjectionPath,
        /// Borne supérieure.
        value: SafeInteger,
    },
    /// Comparaison entière stricte supérieure.
    Gt {
        /// Entier lu dans la projection.
        path: ProjectionPath,
        /// Borne inférieure.
        value: SafeInteger,
    },
    /// Comparaison entière supérieure ou égale.
    Gte {
        /// Entier lu dans la projection.
        path: ProjectionPath,
        /// Borne inférieure.
        value: SafeInteger,
    },
    /// Appartenance à une liste homogène de scalaires.
    In {
        /// Valeur lue dans la projection.
        path: ProjectionPath,
        /// Valeurs candidates.
        values: Vec<Scalar>,
    },
    /// Existence d'une valeur dans la projection.
    Exists {
        /// Chemin à consulter.
        path: ProjectionPath,
    },
    /// Conjonction de gardes.
    All {
        /// Termes dans l'ordre déclaré.
        terms: Vec<Guard>,
    },
    /// Disjonction de gardes.
    Any {
        /// Termes dans l'ordre déclaré.
        terms: Vec<Guard>,
    },
    /// Négation d'une garde.
    Not {
        /// Terme à nier.
        term: Box<Guard>,
    },
}

impl Guard {
    /// Opérateur de la garde.
    pub const fn op(&self) -> GuardOp {
        match self {
            Self::Eq { .. } => GuardOp::Eq,
            Self::Ne { .. } => GuardOp::Ne,
            Self::Lt { .. } => GuardOp::Lt,
            Self::Lte { .. } => GuardOp::Lte,
            Self::Gt { .. } => GuardOp::Gt,
            Self::Gte { .. } => GuardOp::Gte,
            Self::In { .. } => GuardOp::In,
            Self::Exists { .. } => GuardOp::Exists,
            Self::All { .. } => GuardOp::All,
            Self::Any { .. } => GuardOp::Any,
            Self::Not { .. } => GuardOp::Not,
        }
    }
}
