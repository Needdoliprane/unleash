// SPDX-License-Identifier: Apache-2.0
//! Charge utile fermée de la déclaration d'intention de travail (REQ-KNOW-005).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use unleash_domain::MissionId;

use crate::wire_object::WireObject;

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

/// Erreur de forme de la proposition d'intention.
#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiscoveryPayloadError {
    /// L'objectif ou une contrainte est vide ou blanc.
    #[error("un texte de découverte est vide ou blanc")]
    BlankText,
    /// L'identifiant de mission fourni est l'UUID nul.
    #[error("l'identifiant de mission doit être non nul")]
    InvalidMissionId,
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
