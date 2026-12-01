// SPDX-License-Identifier: Apache-2.0
//! Catalogue immuable et recommandation déterministe des 6 templates guidés Q-20.

use core::fmt;
use core::str::FromStr;

use serde::{Deserialize, Serialize};
use unleash_domain::{ModelPolicy, Sha256Digest};

use crate::engine::automation::ExecutionMode;

use super::TemplateError;

/// Identifiant canonique d'un template guidé V1 (décision Q-20).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
pub enum GuidedTemplateId {
    /// Rapprochement de deux exports CSV sans modèle (`template.reconcile-csv`).
    #[serde(rename = "template.reconcile-csv")]
    ReconcileCsv,
    /// Rejeu d'une procédure publiée ligne par ligne sur un CSV (`template.replay-rows`).
    #[serde(rename = "template.replay-rows")]
    ReplayRows,
    /// Rapport avec revue supervisée bornée par blocs (`template.supervised-report`).
    #[serde(rename = "template.supervised-report")]
    SupervisedReport,
    /// Apprentissage d'une procédure navigateur sous mandat (`template.learn-browser`).
    #[serde(rename = "template.learn-browser")]
    LearnBrowser,
    /// Développement puis intégration directe sans test ni audit imposé (`template.dev-merge-only`).
    #[serde(rename = "template.dev-merge-only")]
    DevMergeOnly,
    /// Feature parallèle avec décision d'intégration (`template.dev-feature`).
    #[serde(rename = "template.dev-feature")]
    DevFeature,
}

impl GuidedTemplateId {
    /// Liste canonique figée des six templates Q-20.
    pub const ALL: [Self; 6] = [
        Self::ReconcileCsv,
        Self::ReplayRows,
        Self::SupervisedReport,
        Self::LearnBrowser,
        Self::DevMergeOnly,
        Self::DevFeature,
    ];

    /// Identifiant textuel canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReconcileCsv => "template.reconcile-csv",
            Self::ReplayRows => "template.replay-rows",
            Self::SupervisedReport => "template.supervised-report",
            Self::LearnBrowser => "template.learn-browser",
            Self::DevMergeOnly => "template.dev-merge-only",
            Self::DevFeature => "template.dev-feature",
        }
    }
}

impl fmt::Display for GuidedTemplateId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for GuidedTemplateId {
    type Err = TemplateError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "template.reconcile-csv" => Ok(Self::ReconcileCsv),
            "template.replay-rows" => Ok(Self::ReplayRows),
            "template.supervised-report" => Ok(Self::SupervisedReport),
            "template.learn-browser" => Ok(Self::LearnBrowser),
            "template.dev-merge-only" => Ok(Self::DevMergeOnly),
            "template.dev-feature" => Ok(Self::DevFeature),
            _ => Err(TemplateError::UnknownTemplate(s.to_owned())),
        }
    }
}

/// Prérequis déclarés pour qu'un template soit immédiatement prêt à l'exécution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplatePrerequisite {
    /// Un fournisseur de modèle actif (local ou API) est configuré.
    ActiveModelProvider,
    /// Un dépôt Git local est enregistré dans le projet.
    RegisteredRepository,
    /// Une automatisation publiée existe dans le registre.
    PublishedAutomation,
    /// Un runtime navigateur épinglé (Chrome for Testing + chromedriver) est préparé.
    BrowserRuntime,
}

/// Type d'un champ exposé par le schéma de paramètres d'un template.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateFieldKind {
    /// Chemin de ressource validé.
    ResourcePath,
    /// Origine HTTP/HTTPS validée.
    OriginUrl,
    /// Référence Git `refs/heads/...`.
    GitRef,
    /// Chaîne bornée.
    Text,
    /// Identifiant de colonne ou d'objet.
    Identifier,
    /// Liste de noms de colonnes.
    ColumnList,
    /// Entier borné.
    Integer,
    /// Énumération fermée.
    Enum,
}

/// Descripteur déclaratif d'un champ de paramètre d'un template guidé.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateFieldSpec {
    /// Nom JSON exact du paramètre.
    pub name: String,
    /// Type attendu.
    pub kind: TemplateFieldKind,
    /// Indique si le champ est obligatoire.
    pub required: bool,
    /// Description lisible pour GUI/TUI/CLI.
    pub description: String,
}

/// Contexte minimal utilisé par la recommandation déterministe sans modèle (Q-20).
#[expect(
    clippy::struct_excessive_bools,
    reason = "Quatre indicateurs booléens orthogonaux de disponibilité de prérequis Q-20"
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecommendationContext {
    /// Un fournisseur modèle (cloud ou local) est actif.
    pub has_active_provider: bool,
    /// Au moins un dépôt Git est enregistré.
    pub has_registered_repo: bool,
    /// Au moins une procédure publiée est disponible pour rejeu.
    pub has_published_automation: bool,
    /// Un runtime navigateur épinglé est préparé.
    pub has_browser_runtime: bool,
}

/// Fiche immuable d'un template guidé V1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedTemplateSpec {
    /// Identifiant canonique du template.
    pub template_id: GuidedTemplateId,
    /// Version entière immuable du template.
    pub version: u64,
    /// Identifiant du workflow cible compilé.
    pub workflow_id: String,
    /// Titre affichable en français.
    pub name: String,
    /// Résumé de l'usage et des limites.
    pub description: String,
    /// Mode d'exécution par défaut.
    pub default_mode: ExecutionMode,
    /// Politique d'accès aux modèles imposée par défaut.
    pub model_policy: ModelPolicy,
    /// Plafond monétaire modèle par défaut en micro-USD (`0` si `forbidden`).
    pub max_cost_microusd: u64,
    /// Indique si le template est recommandé par défaut sur un profil vierge.
    pub recommended_on_blank_profile: bool,
    /// Prérequis fonctionnels du template.
    pub prerequisites: Vec<TemplatePrerequisite>,
    /// Champs du formulaire typé.
    pub parameter_fields: Vec<TemplateFieldSpec>,
    /// Empreinte SHA-256 RFC 8785 de cette spécification.
    pub spec_digest: Sha256Digest,
}

/// Résultat ordonné de `ListGuidedTemplates` / recommandation déterministe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidedTemplateRecommendation {
    /// Spécification du template.
    pub spec: GuidedTemplateSpec,
    /// Rang de classement déterministe (base 0).
    pub rank: usize,
    /// Indique si le template est mis en avant comme recommandé dans ce contexte.
    pub recommended: bool,
    /// Indique si tous ses prérequis sont satisfaits.
    pub ready: bool,
    /// Prérequis actuellement absents (le template reste inspectable).
    pub missing_prerequisites: Vec<TemplatePrerequisite>,
}

/// Catalogue immuable des 6 templates guidés Q-20.
#[derive(Clone, Copy, Debug, Default)]
pub struct GuidedTemplateCatalog;

impl GuidedTemplateCatalog {
    /// Retourne la liste complète et ordonnée des 6 templates guidés Q-20.
    #[must_use]
    pub fn list_templates() -> Vec<GuidedTemplateSpec> {
        GuidedTemplateId::ALL.into_iter().map(Self::get).collect()
    }

    /// Retourne la spécification canonique exacte d'un template Q-20.
    #[must_use]
    pub fn get(id: GuidedTemplateId) -> GuidedTemplateSpec {
        build_spec(id)
    }

    /// Classe et annote les 6 templates selon les règles déterministes Q-20 sans appel modèle.
    ///
    /// - Sur profil vierge (`!has_active_provider && !has_registered_repo`),
    ///   `template.reconcile-csv` est toujours recommandé en tête.
    /// - Sans fournisseur actif, les templates `forbidden` sont classés avant ceux nécessitant
    ///   un modèle, ces derniers affichant leur prérequis manquant.
    /// - Sans dépôt enregistré, les templates de développement restent accessibles mais ne sont
    ///   pas recommandés.
    #[must_use]
    pub fn recommend(context: &RecommendationContext) -> Vec<GuidedTemplateRecommendation> {
        let mut entries: Vec<(
            u8,
            usize,
            GuidedTemplateSpec,
            Vec<TemplatePrerequisite>,
            bool,
        )> = GuidedTemplateId::ALL
            .into_iter()
            .enumerate()
            .map(|(canon_idx, id)| {
                let spec = Self::get(id);
                let missing = missing_prerequisites(&spec, *context);
                let ready = missing.is_empty();
                let is_dev = matches!(
                    id,
                    GuidedTemplateId::DevMergeOnly | GuidedTemplateId::DevFeature
                );
                let recommended = if is_dev {
                    context.has_registered_repo && context.has_active_provider
                } else if id == GuidedTemplateId::ReconcileCsv {
                    true
                } else {
                    ready
                };
                // Priorité déterministe :
                // 0 = template.reconcile-csv (toujours en tête sur profil vierge ou prêt)
                // 1 = autres templates `forbidden` quand aucun fournisseur actif
                // 2 = autres templates prêts (non-dev ou dev avec dépôt)
                // 3 = templates non prêts hors dev
                // 4 = templates dev sans dépôt
                let tier = if id == GuidedTemplateId::ReconcileCsv {
                    0
                } else if !context.has_active_provider
                    && spec.model_policy == ModelPolicy::Forbidden
                {
                    1
                } else if is_dev && !context.has_registered_repo {
                    4
                } else if ready {
                    2
                } else {
                    3
                };
                (tier, canon_idx, spec, missing, recommended)
            })
            .collect();

        entries.sort_by_key(|(tier, canon_idx, _, _, _)| (*tier, *canon_idx));

        entries
            .into_iter()
            .enumerate()
            .map(|(rank, (_, _, spec, missing_prerequisites, recommended))| {
                let ready = missing_prerequisites.is_empty();
                GuidedTemplateRecommendation {
                    spec,
                    rank,
                    recommended,
                    ready,
                    missing_prerequisites,
                }
            })
            .collect()
    }
}

fn missing_prerequisites(
    spec: &GuidedTemplateSpec,
    context: RecommendationContext,
) -> Vec<TemplatePrerequisite> {
    spec.prerequisites
        .iter()
        .copied()
        .filter(|prereq| match prereq {
            TemplatePrerequisite::ActiveModelProvider => !context.has_active_provider,
            TemplatePrerequisite::RegisteredRepository => !context.has_registered_repo,
            TemplatePrerequisite::PublishedAutomation => !context.has_published_automation,
            TemplatePrerequisite::BrowserRuntime => !context.has_browser_runtime,
        })
        .collect()
}

#[derive(Serialize)]
struct SpecDigestPayload<'a> {
    template_id: GuidedTemplateId,
    version: u64,
    workflow_id: &'a str,
    name: &'a str,
    description: &'a str,
    default_mode: ExecutionMode,
    model_policy: ModelPolicy,
    max_cost_microusd: u64,
    recommended_on_blank_profile: bool,
    prerequisites: &'a [TemplatePrerequisite],
    parameter_fields: &'a [TemplateFieldSpec],
}

fn field(
    name: &str,
    kind: TemplateFieldKind,
    required: bool,
    description: &str,
) -> TemplateFieldSpec {
    TemplateFieldSpec {
        name: name.to_owned(),
        kind,
        required,
        description: description.to_owned(),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Catalogue fermé et déclaratif des 6 templates Q-20"
)]
fn build_spec(id: GuidedTemplateId) -> GuidedTemplateSpec {
    let (
        workflow_id,
        name,
        description,
        default_mode,
        model_policy,
        max_cost_microusd,
        recommended_on_blank_profile,
        prerequisites,
        parameter_fields,
    ) = match id {
        GuidedTemplateId::ReconcileCsv => (
            "demo.reconcile.csv",
            "Rapprocher deux exports CSV",
            "Compare deux exports CSV par clé primaire et montants entiers mineurs sans aucun modèle ni dépôt.",
            ExecutionMode::DeterministicReplay,
            ModelPolicy::Forbidden,
            0,
            true,
            vec![],
            vec![
                field(
                    "left_source",
                    TemplateFieldKind::ResourcePath,
                    true,
                    "Export CSV de référence",
                ),
                field(
                    "right_source",
                    TemplateFieldKind::ResourcePath,
                    true,
                    "Export CSV à rapprocher",
                ),
                field(
                    "join_key",
                    TemplateFieldKind::Identifier,
                    true,
                    "Colonne clé primaire",
                ),
                field(
                    "compare_columns",
                    TemplateFieldKind::ColumnList,
                    false,
                    "Colonnes comparées",
                ),
                field(
                    "amount_columns",
                    TemplateFieldKind::ColumnList,
                    false,
                    "Colonnes de montants entiers",
                ),
                field(
                    "separator",
                    TemplateFieldKind::Enum,
                    false,
                    "Séparateur explicite (comma/semicolon)",
                ),
                field(
                    "duplicate_policy",
                    TemplateFieldKind::Enum,
                    false,
                    "Politique doublons (block/report)",
                ),
                field(
                    "max_items",
                    TemplateFieldKind::Integer,
                    false,
                    "Plafond de lignes (1..=10000)",
                ),
                field(
                    "max_bytes",
                    TemplateFieldKind::Integer,
                    false,
                    "Plafond d'octets (1..=10 MiB)",
                ),
            ],
        ),
        GuidedTemplateId::ReplayRows => (
            "fixture.rows-replay",
            "Rejouer une procédure publiée par lots CSV",
            "Exécute une procédure publiée ligne par ligne via le profil borné v1.2 for_each sous model_policy=forbidden.",
            ExecutionMode::DeterministicReplay,
            ModelPolicy::Forbidden,
            0,
            false,
            vec![TemplatePrerequisite::PublishedAutomation],
            vec![
                field(
                    "procedure_id",
                    TemplateFieldKind::Identifier,
                    true,
                    "Identifiant de procédure publiée",
                ),
                field(
                    "procedure_version",
                    TemplateFieldKind::Integer,
                    true,
                    "Version exacte publiée",
                ),
                field(
                    "data_source",
                    TemplateFieldKind::ResourcePath,
                    true,
                    "Révision CSV autorisée",
                ),
                field(
                    "target_scope",
                    TemplateFieldKind::Identifier,
                    true,
                    "Clé de portée cible",
                ),
                field(
                    "max_items",
                    TemplateFieldKind::Integer,
                    true,
                    "Plafond d'éléments (1..=10000)",
                ),
                field(
                    "batch_size",
                    TemplateFieldKind::Integer,
                    true,
                    "Taille de lot (1..=1000)",
                ),
            ],
        ),
        GuidedTemplateId::SupervisedReport => (
            "demo.supervised.report",
            "Rapport avec revue de bloc supervisée",
            "Alternance d'actions mécaniques et de checkpoints leader_decision bornés (max 1 USD par défaut).",
            ExecutionMode::SupervisedBlocks,
            ModelPolicy::AllowedBounded,
            1_000_000,
            false,
            vec![TemplatePrerequisite::ActiveModelProvider],
            vec![
                field(
                    "data_source",
                    TemplateFieldKind::ResourcePath,
                    true,
                    "Source de données",
                ),
                field(
                    "report_title",
                    TemplateFieldKind::Text,
                    true,
                    "Titre du rapport",
                ),
                field(
                    "checkpoint_batch_size",
                    TemplateFieldKind::Integer,
                    true,
                    "Taille de lot par revue",
                ),
                field(
                    "max_llm_calls",
                    TemplateFieldKind::Integer,
                    true,
                    "Plafond d'appels de supervision (= 1)",
                ),
                field(
                    "max_cost_microusd",
                    TemplateFieldKind::Integer,
                    true,
                    "Plafond en micro-USD (<= 1 USD)",
                ),
            ],
        ),
        GuidedTemplateId::LearnBrowser => (
            "automation.learn-browser",
            "Préparer une procédure navigateur",
            "Job de conception LearnAutomation borné (2 USD) produisant un brouillon inspectable avant qualification.",
            ExecutionMode::AgentWorkflow,
            ModelPolicy::AllowedBounded,
            2_000_000,
            false,
            vec![
                TemplatePrerequisite::ActiveModelProvider,
                TemplatePrerequisite::BrowserRuntime,
            ],
            vec![
                field(
                    "target_origin",
                    TemplateFieldKind::OriginUrl,
                    true,
                    "Origine cible autorisée",
                ),
                field(
                    "objective",
                    TemplateFieldKind::Text,
                    true,
                    "Objectif métier observable",
                ),
                field(
                    "sample_data_source",
                    TemplateFieldKind::ResourcePath,
                    false,
                    "Jeu CSV d'exemple",
                ),
                field(
                    "max_cost_microusd",
                    TemplateFieldKind::Integer,
                    true,
                    "Budget de conception (<= 2 USD)",
                ),
            ],
        ),
        GuidedTemplateId::DevMergeOnly => (
            "workflow.merge-only",
            "Développer puis intégrer (Dev → Merge)",
            "Workflow de développement borné sans test ni audit supplémentaire imposé.",
            ExecutionMode::AgentWorkflow,
            ModelPolicy::AllowedBounded,
            20_000_000,
            false,
            vec![
                TemplatePrerequisite::ActiveModelProvider,
                TemplatePrerequisite::RegisteredRepository,
            ],
            vec![
                field(
                    "repository_id",
                    TemplateFieldKind::Identifier,
                    true,
                    "Dépôt cible",
                ),
                field(
                    "change_request",
                    TemplateFieldKind::Text,
                    true,
                    "Modification demandée",
                ),
                field(
                    "base_snapshot",
                    TemplateFieldKind::Text,
                    true,
                    "Snapshot de départ",
                ),
                field(
                    "target_ref",
                    TemplateFieldKind::GitRef,
                    true,
                    "Branche cible refs/heads/...",
                ),
            ],
        ),
        GuidedTemplateId::DevFeature => (
            "workflow.feature",
            "Feature parallèle et intégration décidée",
            "Développement parallèle API/UI suivi d'une décision N+1 et d'une intégration contrôlée.",
            ExecutionMode::SupervisedBlocks,
            ModelPolicy::AllowedBounded,
            20_000_000,
            false,
            vec![
                TemplatePrerequisite::ActiveModelProvider,
                TemplatePrerequisite::RegisteredRepository,
            ],
            vec![
                field(
                    "repository_id",
                    TemplateFieldKind::Identifier,
                    true,
                    "Dépôt cible",
                ),
                field(
                    "api_change_request",
                    TemplateFieldKind::Text,
                    true,
                    "Modification API",
                ),
                field(
                    "ui_change_request",
                    TemplateFieldKind::Text,
                    true,
                    "Modification UI",
                ),
                field(
                    "base_snapshot",
                    TemplateFieldKind::Text,
                    true,
                    "Snapshot de départ",
                ),
                field(
                    "target_ref",
                    TemplateFieldKind::GitRef,
                    true,
                    "Branche cible refs/heads/...",
                ),
            ],
        ),
    };

    let payload = SpecDigestPayload {
        template_id: id,
        version: 1,
        workflow_id,
        name,
        description,
        default_mode,
        model_policy,
        max_cost_microusd,
        recommended_on_blank_profile,
        prerequisites: &prerequisites,
        parameter_fields: &parameter_fields,
    };
    let spec_digest = serde_jcs::to_vec(&payload).map_or_else(
        |_| Sha256Digest::from_bytes(id.as_str().as_bytes()),
        |bytes| Sha256Digest::from_bytes(&bytes),
    );

    GuidedTemplateSpec {
        template_id: id,
        version: 1,
        workflow_id: workflow_id.to_owned(),
        name: name.to_owned(),
        description: description.to_owned(),
        default_mode,
        model_policy,
        max_cost_microusd,
        recommended_on_blank_profile,
        prerequisites,
        parameter_fields,
        spec_digest,
    }
}
