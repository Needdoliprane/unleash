// SPDX-License-Identifier: Apache-2.0
//! Producteur de découverte (F009) : charges utiles fermées de `DeclareWorkIntent`,
//! `DiscoverResources`, `RecordDiscoveryDecision` et `GetDiscoveryReceipt`.
//!
//! Les règles de forme des schémas `ipc-command` et `ipc-query` sont reprises ici pour que le
//! daemon refuse, avant tout engagement, ce que le contrat fermé interdit (`REQ-KNOW-005`,
//! `REQ-KNOW-008`). Aucune règle d'autorité ne vit dans ces types : le serveur résout
//! l'origine, le principal et la cause depuis la session et les objets durables.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use unleash_domain::{MissionId, ProjectId};
use uuid::Uuid;

use crate::worktrees::is_well_formed_cursor;

/// Plus grand nombre de candidats ou de références demandé par page.
pub const MAX_DISCOVERY_PAGE: u64 = 100;

/// Charge utile fermée de `DeclareWorkIntent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclareWorkIntentPayload {
    /// Catégorie de la ressource visée.
    pub category: DiscoveryResourceKind,
    /// Objectif de travail, en texte non blanc.
    pub objective: String,
    /// Mission de rattachement, ou `None` pour une intention sans mission.
    pub mission_id: Option<MissionId>,
    /// Contraintes déclarées.
    pub constraints: Vec<String>,
    /// Échéance déclarée.
    pub deadline_at: Option<DateTime<Utc>>,
}

/// Catégorie de ressource connue du registre.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryResourceKind {
    /// Fonction.
    Function,
    /// Helper.
    Helper,
    /// Classe.
    Class,
    /// Composant.
    Component,
    /// Interface publique.
    Api,
    /// Contrat.
    Contract,
    /// Test.
    Test,
    /// Skill.
    Skill,
    /// Rôle.
    Role,
    /// Automatisation.
    Automation,
    /// Ressource technique.
    TechnicalResource,
}

impl DiscoveryResourceKind {
    /// Clé de registre de la catégorie.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Helper => "helper",
            Self::Class => "class",
            Self::Component => "component",
            Self::Api => "api",
            Self::Contract => "contract",
            Self::Test => "test",
            Self::Skill => "skill",
            Self::Role => "role",
            Self::Automation => "automation",
            Self::TechnicalResource => "technical_resource",
        }
    }
}

/// Portée de registre visitée par une recherche.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryScope {
    /// Registre global de l'utilisateur.
    Global,
    /// Registre du projet de la commande.
    Project,
    /// Registre d'un dépôt rattaché.
    Repository,
}

impl RegistryScope {
    /// Clé de portée stockée dans le registre.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Repository => "repository",
        }
    }
}

/// Portée autorisée d'une recherche.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryScope {
    /// Projet de la commande.
    pub project_id: ProjectId,
    /// Dépôts rattachés à visiter ; vide pour un projet sans dépôt.
    pub repo_ids: Vec<String>,
    /// Liaisons de sources autorisées.
    pub source_binding_ids: Vec<String>,
    /// Registres à visiter.
    pub registry_scopes: Vec<RegistryScope>,
}

/// Exigence de fraîcheur d'une recherche.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequiredFreshness {
    /// Refuse toute source périmée ou inconnue.
    Current,
    /// Admet une réponse partielle dont les limites sont listées.
    CurrentOrExplicitlyPartial,
}

/// Charge utile fermée de `DiscoverResources`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverResourcesPayload {
    /// Intention de travail rattachée.
    pub intent_id: Uuid,
    /// Révision attendue de l'intention.
    pub intent_revision: u64,
    /// Catégories de ressource recherchées.
    pub resource_kinds: Vec<DiscoveryResourceKind>,
    /// Texte de la recherche.
    pub query: String,
    /// Portée autorisée.
    pub scope: DiscoveryScope,
    /// Contexte consommateur, ou `None` pour le contexte résolu par le serveur.
    pub consumer_context_ref: Option<String>,
    /// Inclut les travaux non intégrés.
    pub include_unmerged: bool,
    /// Exigence de fraîcheur.
    pub required_freshness: RequiredFreshness,
    /// Nombre maximal de candidats, de 1 à 100.
    pub limit: u64,
    /// Curseur opaque d'une page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Raison d'une décision de découverte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryPurpose {
    /// Avant une création.
    PreCreation,
    /// Revalidation à la clôture.
    CompletionRevalidation,
    /// Rapprochement tardif.
    PosthocReconciliation,
}

/// Décision de découverte : réutiliser ou créer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryDecision {
    /// Réutiliser une ressource existante.
    Reuse,
    /// Créer une ressource.
    Create,
}

/// Stratégie retenue par la décision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryStrategy {
    /// Utiliser l'existant.
    UseExisting,
    /// Coordonner avec le propriétaire.
    Coordinate,
    /// Attendre une ressource en cours.
    Wait,
    /// Copier un candidat.
    Copy,
    /// Adapter un candidat.
    Adapt,
    /// Créer du neuf.
    New,
}

/// Charge utile fermée de `RecordDiscoveryDecision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordDiscoveryDecisionPayload {
    /// Intention de travail rattachée.
    pub intent_id: Uuid,
    /// Révision attendue de l'intention.
    pub intent_revision: u64,
    /// Recherches dont la décision dérive.
    pub query_ids: Vec<Uuid>,
    /// Raison de la décision.
    pub purpose: DiscoveryPurpose,
    /// Décision.
    pub decision: DiscoveryDecision,
    /// Stratégie.
    pub strategy: DiscoveryStrategy,
    /// Candidats retenus.
    pub candidate_ids: Vec<String>,
    /// Justification.
    pub justification: String,
    /// Ressource cible, obligatoire pour `reuse`.
    pub target_resource_id: Option<String>,
    /// Version cible, obligatoire pour `reuse`.
    pub target_version_ref: Option<String>,
    /// Reçu remplacé, obligatoire pour une revalidation.
    pub supersedes_receipt_id: Option<Uuid>,
    /// Usage de création, nul hors revalidation à la clôture.
    pub creation_use_id: Option<String>,
    /// Révision de catalogue attendue.
    pub expected_catalog_revision: u64,
}

/// Charge utile fermée de `GetDiscoveryReceipt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetDiscoveryReceiptPayload {
    /// Identifiant opaque du reçu.
    pub receipt_id: String,
    /// Nombre maximal de références d'historique, de 1 à 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u64>,
    /// Curseur opaque d'une page suivante.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

/// Rejet d'une charge utile de découverte mal formée.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum DiscoveryPayloadError {
    /// Un texte requis est vide ou blanc.
    #[error("un texte de découverte est vide ou blanc")]
    BlankText,
    /// Un identifiant est nul, ou une liste d'identifiants est vide ou répétée.
    #[error("identifiants invalides : UUID nul, liste vide ou répétition")]
    InvalidIdentifiers,
    /// La liste des catégories recherchées est vide ou répétée.
    #[error("la liste des catégories recherchées est vide ou répétée")]
    InvalidResourceKinds,
    /// Le nombre d'éléments demandé est hors de 1 à 100.
    #[error("le nombre d'éléments demandé est hors de 1 à 100")]
    PageSizeOutOfRange,
    /// La révision d'intention attendue est nulle.
    #[error("la révision d'intention attendue doit valoir au moins 1")]
    InvalidIntentRevision,
    /// Le projet de la portée diffère de celui de l'enveloppe.
    #[error("le projet de la portée diffère de celui de l'enveloppe")]
    ScopeProjectMismatch,
    /// Décision, stratégie, candidats et cibles ne sont pas cohérents entre eux.
    #[error("décision, stratégie, candidats et cibles incohérents")]
    InconsistentDecision,
    /// Le curseur opaque est mal formé.
    #[error("curseur opaque mal formé")]
    MalformedCursor,
}

/// Indique si un texte satisfait `discovery_text` : non vide et contenant un caractère non blanc.
fn is_discovery_text(value: &str) -> bool {
    !value.is_empty() && value.chars().any(|character| !character.is_whitespace())
}

fn has_repetition<T: PartialEq>(values: &[T]) -> bool {
    values
        .iter()
        .enumerate()
        .any(|(index, value)| values.iter().skip(index + 1).any(|later| *later == *value))
}

fn cursor_is_well_formed(cursor: Option<&str>) -> bool {
    cursor.is_none_or(is_well_formed_cursor)
}

impl DeclareWorkIntentPayload {
    /// Contrôle la charge utile selon `declare_work_intent`.
    ///
    /// # Errors
    /// Retourne [`DiscoveryPayloadError::BlankText`] pour un objectif ou une contrainte vide.
    pub fn validate(&self) -> Result<(), DiscoveryPayloadError> {
        if !is_discovery_text(&self.objective)
            || self
                .constraints
                .iter()
                .any(|constraint| !is_discovery_text(constraint))
        {
            return Err(DiscoveryPayloadError::BlankText);
        }
        Ok(())
    }
}

impl DiscoverResourcesPayload {
    /// Contrôle la charge utile selon `discover_resources` et la règle de portée : le projet du
    /// scope doit égaler celui de l'enveloppe.
    ///
    /// # Errors
    /// Retourne le premier [`DiscoveryPayloadError`] observé.
    pub fn validate(&self, project: ProjectId) -> Result<(), DiscoveryPayloadError> {
        if self.scope.project_id != project {
            return Err(DiscoveryPayloadError::ScopeProjectMismatch);
        }
        if self.intent_id.is_nil() || self.intent_revision == 0 {
            return Err(DiscoveryPayloadError::InvalidIntentRevision);
        }
        if self.resource_kinds.is_empty() || has_repetition(&self.resource_kinds) {
            return Err(DiscoveryPayloadError::InvalidResourceKinds);
        }
        if has_repetition(&self.scope.registry_scopes)
            || self.scope.repo_ids.iter().any(String::is_empty)
            || self
                .scope
                .source_binding_ids
                .iter()
                .any(String::is_empty)
        {
            return Err(DiscoveryPayloadError::InvalidIdentifiers);
        }
        if !is_discovery_text(&self.query)
            || self
                .consumer_context_ref
                .as_deref()
                .is_some_and(|reference| !is_discovery_text(reference))
        {
            return Err(DiscoveryPayloadError::BlankText);
        }
        if !(1..=MAX_DISCOVERY_PAGE).contains(&self.limit) {
            return Err(DiscoveryPayloadError::PageSizeOutOfRange);
        }
        if !cursor_is_well_formed(self.opaque_cursor.as_deref()) {
            return Err(DiscoveryPayloadError::MalformedCursor);
        }
        Ok(())
    }
}

impl RecordDiscoveryDecisionPayload {
    /// Contrôle la charge utile selon `record_discovery_decision` : couple décision/stratégie,
    /// candidats requis, cibles et usages attendus selon la raison de la décision.
    ///
    /// # Errors
    /// Retourne le premier [`DiscoveryPayloadError`] observé.
    pub fn validate(&self) -> Result<(), DiscoveryPayloadError> {
        if self.intent_id.is_nil() || self.intent_revision == 0 {
            return Err(DiscoveryPayloadError::InvalidIntentRevision);
        }
        if self.query_ids.is_empty()
            || self.query_ids.iter().any(Uuid::is_nil)
            || has_repetition(&self.query_ids)
        {
            return Err(DiscoveryPayloadError::InvalidIdentifiers);
        }
        if !is_discovery_text(&self.justification) {
            return Err(DiscoveryPayloadError::BlankText);
        }
        if self
            .supersedes_receipt_id
            .is_some_and(Uuid::is_nil)
            || has_repetition(&self.candidate_ids)
            || self
                .candidate_ids
                .iter()
                .any(|candidate| !is_discovery_text(candidate))
        {
            return Err(DiscoveryPayloadError::InvalidIdentifiers);
        }
        let with_candidate = !self.candidate_ids.is_empty();
        let strategy_known = match self.decision {
            DiscoveryDecision::Reuse => {
                with_candidate
                    && matches!(
                        self.strategy,
                        DiscoveryStrategy::UseExisting
                            | DiscoveryStrategy::Coordinate
                            | DiscoveryStrategy::Wait
                            | DiscoveryStrategy::Adapt
                    )
            }
            DiscoveryDecision::Create => matches!(
                self.strategy,
                DiscoveryStrategy::Copy | DiscoveryStrategy::Adapt | DiscoveryStrategy::New
            ),
        };
        let copy_has_candidate = with_candidate
            || !matches!(
                self.strategy,
                DiscoveryStrategy::Copy | DiscoveryStrategy::Adapt
            );
        let targeted = self.target_resource_id.as_deref().is_some_and(is_discovery_text)
            && self
                .target_version_ref
                .as_deref()
                .is_some_and(is_discovery_text);
        // Pour `create` avant création, les cibles sont nulles ; elles sont obligatoirement
        // livrées pour `reuse` et pour toute création décidée après la création.
        let targets_known = match (self.decision, self.purpose) {
            (DiscoveryDecision::Reuse, _) => targeted,
            (DiscoveryDecision::Create, DiscoveryPurpose::PreCreation) => {
                self.target_resource_id.is_none() && self.target_version_ref.is_none()
            }
            (DiscoveryDecision::Create, _) => targeted,
        };
        let use_known = match self.purpose {
            DiscoveryPurpose::CompletionRevalidation => {
                self.supersedes_receipt_id.is_some()
                    && self
                        .creation_use_id
                        .as_deref()
                        .is_some_and(is_discovery_text)
            }
            DiscoveryPurpose::PreCreation | DiscoveryPurpose::PosthocReconciliation => {
                self.creation_use_id.is_none()
            }
        };
        if strategy_known && copy_has_candidate && targets_known && use_known {
            Ok(())
        } else {
            Err(DiscoveryPayloadError::InconsistentDecision)
        }
    }
}

impl GetDiscoveryReceiptPayload {
    /// Taille de page effective : celle de la requête, sinon 50.
    #[must_use]
    pub const fn effective_page_size(&self) -> u64 {
        match self.page_size {
            Some(size) => size,
            None => 50,
        }
    }

    /// Contrôle la charge utile selon la requête `GetDiscoveryReceipt`.
    ///
    /// # Errors
    /// Retourne le premier [`DiscoveryPayloadError`] observé.
    pub fn validate(&self) -> Result<(), DiscoveryPayloadError> {
        if !is_discovery_text(&self.receipt_id) {
            return Err(DiscoveryPayloadError::BlankText);
        }
        if let Some(size) = self.page_size
            && !(1..=MAX_DISCOVERY_PAGE).contains(&size)
        {
            return Err(DiscoveryPayloadError::PageSizeOutOfRange);
        }
        if !cursor_is_well_formed(self.opaque_cursor.as_deref()) {
            return Err(DiscoveryPayloadError::MalformedCursor);
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use serde_json::{Value, json};
    use unleash_protocol::from_json_str_strict;

    use super::*;

    const INTENT_EXAMPLE: &str = include_str!("../../../.claude/examples/ipc-declare-work-intent.json");
    const DISCOVER_EXAMPLE: &str =
        include_str!("../../../.claude/examples/ipc-discover-resources.json");
    const DECISION_EXAMPLE: &str =
        include_str!("../../../.claude/examples/ipc-record-discovery-decision.json");
    const RECEIPT_QUERY_EXAMPLE: &str =
        include_str!("../../../.claude/examples/ipc-get-discovery-receipt-query.json");

    fn example(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    // T-F009-005 / AC-F009-005 / REQ-KNOW-005 : l'intention de l'exemple de référence traverse
    // le DTO fermé sans changer ; un objectif blanc et un champ étranger sont refusés.
    #[test]
    fn declare_work_intent_example_round_trips_through_the_closed_payload() {
        let command = example(INTENT_EXAMPLE);
        let payload: DeclareWorkIntentPayload =
            from_json_str_strict(command["payload"].to_string()).unwrap();
        payload.validate().unwrap();
        assert_eq!(payload.category, DiscoveryResourceKind::TechnicalResource);
        assert!(payload.mission_id.is_none());
        assert_eq!(serde_json::to_value(&payload).unwrap(), command["payload"]);

        let mut blank = payload.clone();
        blank.objective = String::from("  ");
        assert_eq!(blank.validate(), Err(DiscoveryPayloadError::BlankText));
        blank.objective = String::from("Créer une procédure");
        blank.constraints = vec![String::new()];
        assert_eq!(blank.validate(), Err(DiscoveryPayloadError::BlankText));
        let foreign = r#"{"category":"function","objective":"x","mission_id":null,"constraints":[],"deadline_at":null,"repo_id":"r"}"#;
        assert!(serde_json::from_str::<DeclareWorkIntentPayload>(foreign).is_err());
    }

    // T-F009-005 / AC-F009-005 / REQ-KNOW-005 : la recherche de l'exemple de référence traverse
    // le DTO fermé, exige la concordance du projet et borne la page.
    #[test]
    fn discover_resources_example_round_trips_and_binds_its_project() {
        let command = example(DISCOVER_EXAMPLE);
        let project: ProjectId = from_json_str_strict(&command["project_id"].to_string()).unwrap();
        let payload: DiscoverResourcesPayload =
            from_json_str_strict(command["payload"].to_string()).unwrap();
        payload.validate(project).unwrap();
        assert_eq!(payload.limit, 20);
        assert!(payload.scope.repo_ids.is_empty());
        assert_eq!(payload.scope.registry_scopes, vec![RegistryScope::Project]);
        assert_eq!(serde_json::to_value(&payload).unwrap(), command["payload"]);

        let other = ProjectId::from_u128(0xf009_9999);
        assert_eq!(
            payload.validate(other),
            Err(DiscoveryPayloadError::ScopeProjectMismatch)
        );
        let mut changed = payload.clone();
        changed.limit = 101;
        assert_eq!(
            changed.validate(project),
            Err(DiscoveryPayloadError::PageSizeOutOfRange)
        );
        changed.limit = 20;
        changed.opaque_cursor = Some(String::from("a+b"));
        assert_eq!(
            changed.validate(project),
            Err(DiscoveryPayloadError::MalformedCursor)
        );
        let mut no_kind = payload.clone();
        no_kind.resource_kinds.clear();
        assert_eq!(
            no_kind.validate(project),
            Err(DiscoveryPayloadError::InvalidResourceKinds)
        );
        let mut repeated_scope = payload.clone();
        repeated_scope.scope.registry_scopes = vec![RegistryScope::Project, RegistryScope::Project];
        assert_eq!(
            repeated_scope.validate(project),
            Err(DiscoveryPayloadError::InvalidIdentifiers)
        );
        let mut blank_query = payload;
        blank_query.query = String::new();
        assert_eq!(
            blank_query.validate(project),
            Err(DiscoveryPayloadError::BlankText)
        );
    }

    // T-F009-008 / AC-F009-008 / REQ-KNOW-008 : la décision de l'exemple de référence traverse
    // le DTO fermé ; les couples interdits par le schéma sont refusés.
    #[test]
    fn record_decision_example_round_trips_and_refuses_inconsistent_decisions() {
        let command = example(DECISION_EXAMPLE);
        let payload: RecordDiscoveryDecisionPayload =
            from_json_str_strict(command["payload"].to_string()).unwrap();
        payload.validate().unwrap();
        assert_eq!(payload.purpose, DiscoveryPurpose::PreCreation);
        assert_eq!(payload.decision, DiscoveryDecision::Create);
        assert_eq!(payload.strategy, DiscoveryStrategy::New);
        assert_eq!(payload.expected_catalog_revision, 89);
        assert_eq!(serde_json::to_value(&payload).unwrap(), command["payload"]);

        let inconsistent = DiscoveryPayloadError::InconsistentDecision;
        let mut with_target = payload.clone();
        with_target.target_resource_id = Some(String::from("resource-1"));
        assert_eq!(with_target.validate(), Err(inconsistent));

        let mut no_candidate = payload.clone();
        no_candidate.strategy = DiscoveryStrategy::Copy;
        assert_eq!(no_candidate.validate(), Err(inconsistent));

        let mut reuse_new = payload.clone();
        reuse_new.decision = DiscoveryDecision::Reuse;
        assert_eq!(reuse_new.validate(), Err(inconsistent));

        let mut reused = payload.clone();
        reused.decision = DiscoveryDecision::Reuse;
        reused.strategy = DiscoveryStrategy::UseExisting;
        reused.candidate_ids = vec![String::from("symbol-7")];
        reused.target_resource_id = Some(String::from("resource-7"));
        reused.target_version_ref = Some(String::from("version-3"));
        reused.validate().unwrap();

        let mut no_query = payload.clone();
        no_query.query_ids.clear();
        assert_eq!(
            no_query.validate(),
            Err(DiscoveryPayloadError::InvalidIdentifiers)
        );

        let mut closing = payload.clone();
        closing.purpose = DiscoveryPurpose::CompletionRevalidation;
        assert_eq!(closing.validate(), Err(inconsistent));
        closing.supersedes_receipt_id = Some(Uuid::from_u128(1));
        closing.creation_use_id = Some(String::from("use-1"));
        closing.target_resource_id = Some(String::from("resource-1"));
        closing.target_version_ref = Some(String::from("version-1"));
        closing.validate().unwrap();

        let mut late = payload;
        late.purpose = DiscoveryPurpose::PosthocReconciliation;
        late.creation_use_id = Some(String::from("use-1"));
        assert_eq!(late.validate(), Err(inconsistent));
    }

    // T-F009-008 / AC-F009-008 / REQ-KNOW-008 : la lecture du reçu garde une charge utile
    // fermée et une page bornée.
    #[test]
    fn receipt_reading_keeps_a_closed_payload_and_a_bounded_page() {
        let query = example(RECEIPT_QUERY_EXAMPLE);
        let payload: GetDiscoveryReceiptPayload =
            from_json_str_strict(query["payload"].to_string()).unwrap();
        payload.validate().unwrap();
        assert_eq!(payload.effective_page_size(), 50);
        assert_eq!(serde_json::to_value(&payload).unwrap(), query["payload"]);

        let bare: GetDiscoveryReceiptPayload =
            from_json_str_strict(r#"{"receipt_id":"discovery-human-01"}"#).unwrap();
        assert_eq!(bare.effective_page_size(), 50);
        assert_eq!(
            serde_json::to_value(&bare).unwrap(),
            json!({"receipt_id": "discovery-human-01"})
        );
        for refused in [
            json!({"receipt_id": " ", "page_size": 50}),
            json!({"receipt_id": "r", "page_size": 0}),
            json!({"receipt_id": "r", "page_size": 101}),
            json!({"receipt_id": "r", "result_ref": "x"}),
            json!({"page_size": 50}),
        ] {
            let candidate = serde_json::from_value::<GetDiscoveryReceiptPayload>(refused.clone());
            assert!(candidate.is_err(), "accepté : {refused}");
        }
        let mut blank = bare.clone();
        blank.receipt_id = String::from(" ");
        assert_eq!(blank.validate(), Err(DiscoveryPayloadError::BlankText));
        let mut cursor = bare;
        cursor.opaque_cursor = Some(String::from("a+b"));
        assert_eq!(
            cursor.validate(),
            Err(DiscoveryPayloadError::MalformedCursor)
        );
    }
}
