// SPDX-License-Identifier: Apache-2.0
//! Catalogue immuable des 6 templates guidés Q-20, validation fermée des paramètres
//! et compilation déterministe vers `unleash.workflow.v1.2` + empreinte RFC 8785.

mod catalog;
mod compile;
mod params;

use thiserror::Error;

pub use catalog::{
    GuidedTemplateCatalog, GuidedTemplateId, GuidedTemplateRecommendation, GuidedTemplateSpec,
    RecommendationContext, TemplateFieldKind, TemplateFieldSpec, TemplatePrerequisite,
};
pub use compile::{
    CompiledTemplateWorkflow, MAX_WORKFLOW_ACTIVATIONS, compile_template,
    compile_template_from_value, compile_template_with_capabilities, compute_activation_bound,
};
pub use params::{
    CsvSeparator, DevFeatureParams, DevMergeOnlyParams, DuplicateKeyPolicy, GitRefName,
    GuidedTemplateParams, LearnBrowserParams, MAX_COLUMN_LIST_LEN, MAX_COLUMN_NAME_LEN,
    MAX_LEARN_BROWSER_COST_MICROUSD, MAX_PARAM_TEXT_LEN, MAX_RESOURCE_PATH_LEN,
    MAX_SUPERVISED_REPORT_COST_MICROUSD, MAX_TEMPLATE_BATCH_SIZE, MAX_TEMPLATE_BYTES,
    MAX_TEMPLATE_ITEMS, ReconcileCsvParams, ReplayRowsParams, SupervisedReportParams,
    ValidatedOrigin, ValidatedResourcePath, contains_literal_secret, validate_template_params,
};

/// Erreur typée lors de la sélection, validation ou compilation d'un template guidé Q-20.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum TemplateError {
    /// Identifiant de template inconnu hors du catalogue fermé V1.
    #[error("template guidé inconnu : `{0}`")]
    UnknownTemplate(String),
    /// Les paramètres typés ne correspondent pas au template demandé.
    #[error("incompatibilité entre le template `{expected}` et les paramètres de `{actual}`")]
    ParameterTemplateMismatch {
        /// Template demandé.
        expected: GuidedTemplateId,
        /// Template porté par les paramètres.
        actual: GuidedTemplateId,
    },
    /// Paramètre utilisateur invalide, hors bornes, chemin interdit ou secret littéral détecté.
    #[error("paramètre invalide (`{field}`) : {reason}")]
    InvalidParameter {
        /// Champ ou objet rejeté.
        field: String,
        /// Raison détaillée.
        reason: String,
    },
    /// Échec de compilation vers le profil `unleash.workflow.v1.2` canonique.
    #[error("échec de compilation du template vers v1.2 : {0}")]
    Compilation(String),
}
