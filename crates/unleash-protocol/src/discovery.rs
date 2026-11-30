// SPDX-License-Identifier: Apache-2.0
//! Charges utiles fermées de l'intention, de la recherche et de la décision (REQ-KNOW-005/009).

use std::{collections::HashSet, hash::Hash};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use unleash_domain::{MissionId, ProjectId};
use uuid::Uuid;

use crate::wire_object::{MAX_WIRE_REVISION, WireObject};
use crate::worktrees::is_well_formed_cursor;

const MAX_DISCOVERY_PAGE: u64 = 100;

/// Référence publique du résultat durable d'une recherche.
#[must_use]
pub fn discovery_query_result_ref(query_id: Uuid) -> String {
    format!("discovery-query:{query_id}")
}

/// Charge utile de `DeclareWorkIntent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(try_from = "WireObject<RawDeclareWorkIntent>")]
pub struct DeclareWorkIntentPayload {
    /// Catégorie de la ressource visée.
    pub category: DiscoveryResourceKind,
    /// Objectif de travail, en texte non blanc.
    pub objective: String,
    /// Mission de rattachement, ou `None` pour une intention sans mission.
    pub mission_id: Option<MissionId>,
    /// Contraintes déclarées, dans l'ordre de la proposition.
    pub constraints: Vec<String>,
    /// Échéance déclarée, ou `None` sans échéance.
    pub deadline_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDeclareWorkIntent {
    category: DiscoveryResourceKind,
    objective: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    mission_id: Option<MissionId>,
    constraints: Vec<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    deadline_at: Option<DateTime<Utc>>,
}

impl TryFrom<WireObject<RawDeclareWorkIntent>> for DeclareWorkIntentPayload {
    type Error = DiscoveryPayloadError;

    fn try_from(WireObject(raw): WireObject<RawDeclareWorkIntent>) -> Result<Self, Self::Error> {
        if raw.objective.trim().is_empty()
            || raw.constraints.iter().any(|value| value.trim().is_empty())
        {
            return Err(DiscoveryPayloadError::BlankText);
        }
        if raw
            .mission_id
            .is_some_and(|mission| mission.as_uuid().is_nil())
        {
            return Err(DiscoveryPayloadError::InvalidMissionId);
        }
        Ok(Self {
            category: raw.category,
            objective: raw.objective,
            mission_id: raw.mission_id,
            constraints: raw.constraints,
            deadline_at: raw.deadline_at,
        })
    }
}

/// Erreur de forme d'une commande de découverte.
#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiscoveryPayloadError {
    /// L'objectif ou une contrainte est vide ou blanc.
    #[error("un texte de découverte est vide ou blanc")]
    BlankText,
    /// L'identifiant de mission fourni est l'UUID nul.
    #[error("l'identifiant de mission doit être non nul")]
    InvalidMissionId,
    /// L'intention est nulle ou sa révision sort des bornes du protocole.
    #[error("l'intention doit être non nulle et sa révision positive")]
    InvalidIntentRevision,
    /// Les catégories doivent former une liste non vide sans doublons.
    #[error("les catégories recherchées doivent être non vides et distinctes")]
    InvalidResourceKinds,
    /// La portée contient un identifiant nul, blanc ou répété.
    #[error("les identifiants et registres de la portée doivent être valides et distincts")]
    InvalidScope,
    /// Le nombre de résultats souhaité sort de l'intervalle 1 à 100.
    #[error("la taille de page doit être comprise entre 1 et 100")]
    PageSizeOutOfRange,
    /// Le curseur ne respecte pas la forme opaque du protocole.
    #[error("le curseur de découverte est mal formé")]
    MalformedCursor,
    /// La décision ne désigne pas une recherche et une révision de catalogue valides.
    #[error("les coordonnées de la recherche ou du catalogue sont invalides")]
    InvalidDecisionCoordinates,
    /// La décision sort du profil de création actuellement pris en charge.
    #[error("seul le profil pre_creation/create/new sur une recherche est pris en charge")]
    UnsupportedDecision,
}

/// Registre demandé dans la portée d'une recherche.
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

/// Portée d'une recherche de ressources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(try_from = "WireObject<RawDiscoveryScope>")]
pub struct DiscoveryScope {
    /// Projet visé par la commande.
    pub project_id: ProjectId,
    /// Dépôts demandés.
    pub repo_ids: Vec<String>,
    /// Liaisons de sources demandées.
    pub source_binding_ids: Vec<String>,
    /// Registres à visiter.
    pub registry_scopes: Vec<RegistryScope>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDiscoveryScope {
    project_id: ProjectId,
    repo_ids: Vec<String>,
    source_binding_ids: Vec<String>,
    registry_scopes: Vec<RegistryScope>,
}

impl TryFrom<WireObject<RawDiscoveryScope>> for DiscoveryScope {
    type Error = DiscoveryPayloadError;

    fn try_from(WireObject(raw): WireObject<RawDiscoveryScope>) -> Result<Self, Self::Error> {
        if raw.project_id.as_uuid().is_nil()
            || raw
                .repo_ids
                .iter()
                .chain(&raw.source_binding_ids)
                .any(|id| id.trim().is_empty())
            || has_duplicates(&raw.repo_ids)
            || has_duplicates(&raw.source_binding_ids)
            || has_duplicates(&raw.registry_scopes)
        {
            return Err(DiscoveryPayloadError::InvalidScope);
        }
        Ok(Self {
            project_id: raw.project_id,
            repo_ids: raw.repo_ids,
            source_binding_ids: raw.source_binding_ids,
            registry_scopes: raw.registry_scopes,
        })
    }
}

/// Exigence de fraîcheur de la recherche.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequiredFreshness {
    /// Les sources requises doivent être à jour.
    Current,
    /// Une couverture partielle est admise avec ses limites explicites.
    CurrentOrExplicitlyPartial,
}

/// Charge utile fermée de `DiscoverResources`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(try_from = "WireObject<RawDiscoverResources>")]
pub struct DiscoverResourcesPayload {
    /// Intention rattachée.
    pub intent_id: Uuid,
    /// Révision engagée de l'intention.
    pub intent_revision: u64,
    /// Catégories de ressources recherchées.
    pub resource_kinds: Vec<DiscoveryResourceKind>,
    /// Texte de la recherche.
    pub query: String,
    /// Portée demandée.
    pub scope: DiscoveryScope,
    /// Contexte consommateur, ou `None` pour la résolution côté serveur.
    pub consumer_context_ref: Option<String>,
    /// Inclusion des travaux non intégrés.
    pub include_unmerged: bool,
    /// Exigence de fraîcheur.
    pub required_freshness: RequiredFreshness,
    /// Nombre maximal de candidats de la page.
    pub limit: u64,
    /// Curseur opaque de continuation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opaque_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDiscoverResources {
    intent_id: Uuid,
    intent_revision: u64,
    resource_kinds: Vec<DiscoveryResourceKind>,
    query: String,
    scope: DiscoveryScope,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    consumer_context_ref: Option<String>,
    include_unmerged: bool,
    required_freshness: RequiredFreshness,
    limit: u64,
    opaque_cursor: Option<String>,
}

impl TryFrom<WireObject<RawDiscoverResources>> for DiscoverResourcesPayload {
    type Error = DiscoveryPayloadError;

    fn try_from(WireObject(raw): WireObject<RawDiscoverResources>) -> Result<Self, Self::Error> {
        if raw.intent_id.is_nil() || !(1..=MAX_WIRE_REVISION).contains(&raw.intent_revision) {
            return Err(DiscoveryPayloadError::InvalidIntentRevision);
        }
        if raw.resource_kinds.is_empty() || has_duplicates(&raw.resource_kinds) {
            return Err(DiscoveryPayloadError::InvalidResourceKinds);
        }
        if raw.query.trim().is_empty()
            || raw
                .consumer_context_ref
                .as_deref()
                .is_some_and(|value| value.trim().is_empty())
        {
            return Err(DiscoveryPayloadError::BlankText);
        }
        if !(1..=MAX_DISCOVERY_PAGE).contains(&raw.limit) {
            return Err(DiscoveryPayloadError::PageSizeOutOfRange);
        }
        if raw
            .opaque_cursor
            .as_deref()
            .is_some_and(|cursor| !is_well_formed_cursor(cursor))
        {
            return Err(DiscoveryPayloadError::MalformedCursor);
        }
        Ok(Self {
            intent_id: raw.intent_id,
            intent_revision: raw.intent_revision,
            resource_kinds: raw.resource_kinds,
            query: raw.query,
            scope: raw.scope,
            consumer_context_ref: raw.consumer_context_ref,
            include_unmerged: raw.include_unmerged,
            required_freshness: raw.required_freshness,
            limit: raw.limit,
            opaque_cursor: raw.opaque_cursor,
        })
    }
}

/// Charge utile du profil initial de `RecordDiscoveryDecision`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
#[serde(try_from = "WireObject<RawRecordDiscoveryDecision>")]
pub struct RecordDiscoveryDecisionPayload {
    /// Intention utilisée par la recherche.
    pub intent_id: Uuid,
    /// Révision engagée de l'intention.
    pub intent_revision: u64,
    /// Unique recherche du registre technique de projet.
    pub query_id: Uuid,
    /// Motif non blanc de la décision du demandeur.
    pub justification: String,
    /// Révision attendue du catalogue observé.
    pub expected_catalog_revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRecordDiscoveryDecision {
    intent_id: Uuid,
    intent_revision: u64,
    query_ids: [Uuid; 1],
    purpose: String,
    decision: String,
    strategy: String,
    candidate_ids: Vec<String>,
    justification: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    target_resource_id: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    target_version_ref: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    supersedes_receipt_id: Option<Uuid>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    creation_use_id: Option<String>,
    expected_catalog_revision: u64,
}

impl TryFrom<WireObject<RawRecordDiscoveryDecision>> for RecordDiscoveryDecisionPayload {
    type Error = DiscoveryPayloadError;

    fn try_from(
        WireObject(raw): WireObject<RawRecordDiscoveryDecision>,
    ) -> Result<Self, Self::Error> {
        let [query_id] = raw.query_ids;
        if raw.intent_id.is_nil() || !(1..=MAX_WIRE_REVISION).contains(&raw.intent_revision) {
            return Err(DiscoveryPayloadError::InvalidIntentRevision);
        }
        if query_id.is_nil()
            || query_id == raw.intent_id
            || raw.expected_catalog_revision > MAX_WIRE_REVISION
        {
            return Err(DiscoveryPayloadError::InvalidDecisionCoordinates);
        }
        if raw.justification.trim().is_empty() {
            return Err(DiscoveryPayloadError::BlankText);
        }
        if raw.purpose != "pre_creation"
            || raw.decision != "create"
            || raw.strategy != "new"
            || !raw.candidate_ids.is_empty()
            || raw.target_resource_id.is_some()
            || raw.target_version_ref.is_some()
            || raw.supersedes_receipt_id.is_some()
            || raw.creation_use_id.is_some()
        {
            return Err(DiscoveryPayloadError::UnsupportedDecision);
        }
        Ok(Self {
            intent_id: raw.intent_id,
            intent_revision: raw.intent_revision,
            query_id,
            justification: raw.justification,
            expected_catalog_revision: raw.expected_catalog_revision,
        })
    }
}

fn has_duplicates<T: Eq + Hash>(values: &[T]) -> bool {
    let mut seen = HashSet::new();
    values.iter().any(|value| !seen.insert(value))
}

/// Catégorie de ressource connue du registre de découverte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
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
