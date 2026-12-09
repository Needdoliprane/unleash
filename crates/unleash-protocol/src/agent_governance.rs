// SPDX-License-Identifier: Apache-2.0
//! Gouvernance d'un agent lue avec la révision propre du sujet.

use crate::dto::ScopeKind;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// État durable d'autorisation du sujet, distinct de l'activité de l'agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentGovernanceStatus {
    /// Aucune restriction active dans cette portée.
    Active,
    /// Nouvelles actions suspendues jusqu'à une reprise autorisée.
    Suspended,
    /// Révocation définitive dans cette portée.
    Revoked,
}

/// Projection fermée de la gouvernance d'un agent dans une portée exacte.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AgentGovernanceProjection {
    /// Portée globale ou de projet.
    pub scope_kind: ScopeKind,
    /// Projet UUID ou identifiant global.
    pub scope_id: String,
    /// État observé de la restriction.
    pub status: AgentGovernanceStatus,
    /// Révision CAS de `subject_suspensions`, zéro en l'absence de ligne.
    #[ts(type = "number")]
    pub revision: u64,
    /// Justification enregistrée de la dernière transition.
    pub reason: Option<String>,
    /// Propagation réellement constatée ou limitation locale.
    pub guard_propagation_state: Option<String>,
}
