// SPDX-License-Identifier: Apache-2.0
//! Commande de préparation d'un candidat d'intégration Git.

use serde::{Deserialize, Serialize};
use unleash_domain::{MissionId, RunId};

use crate::GitObjectId;

/// Stratégie que le client a observée sur le Run épinglé.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationStrategy {
    /// Exige une avance rapide.
    FfOnly,
    /// Préserve l'histoire, avec un commit de merge si nécessaire.
    MergeCommitOrFf,
    /// Rebase autorisé avant une avance rapide.
    RebaseThenFf,
}

/// Préparation sur une cible existante dont l'OID exact a été observé.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareIntegrationPayload {
    /// Dépôt rattaché au projet de l'enveloppe.
    pub repo_id: String,
    /// Mission de la contribution.
    pub mission_id: MissionId,
    /// Commit source exact.
    pub source_oid: GitObjectId,
    /// Branche cible complète.
    pub target_ref: String,
    /// Commit attendu de la branche cible.
    pub expected_target_oid: GitObjectId,
    /// Stratégie attendue, à comparer à celle du Run.
    pub strategy: IntegrationStrategy,
    /// Run opérationnel ayant engagé la définition et le mandat.
    pub workflow_run_id: RunId,
    /// Version de politique observée par le client.
    pub policy_version: String,
    /// Validations requises pour ce candidat.
    pub required_validation_ids: Vec<String>,
}
