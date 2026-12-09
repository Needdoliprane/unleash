// SPDX-License-Identifier: Apache-2.0
//! Profils fermés des définitions de workflow et bornes du décodeur.

use serde::Deserialize;

/// Taille maximale du document JSON en octets pour le décodeur.
///
/// Borne de ressources de cette implémentation, indépendante de l'admission
/// IPC des brouillons et de la taille autorisée des artefacts.
pub const MAX_DEFINITION_BYTES: usize = 8 * 1024 * 1024;

/// Nombre maximal de conteneurs JSON imbriqués, racine incluse.
///
/// Cette borne du parseur s'applique aussi aux données littérales. Les nœuds
/// et les gardes ont leurs propres limites de profondeur dans le DSL.
pub const MAX_JSON_DEPTH: usize = 64;

pub(crate) const MAX_NODES: usize = 256;
pub(crate) const MAX_NODE_DEPTH: usize = 16;
pub(crate) const MAX_GUARD_DEPTH: usize = 8;
pub(crate) const MAX_GUARD_TERMS: usize = 64;

/// Version du format de définition, distincte de la version du workflow.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub enum Profile {
    /// Nœuds de contrôle et tâches agentes.
    #[serde(rename = "unleash.workflow.v1")]
    V1,
    /// Actions déterministes et politique modèle explicite.
    #[serde(rename = "unleash.workflow.v1.1")]
    V1_1,
    /// Itération sur une collection immuable et portée `/items`.
    #[serde(rename = "unleash.workflow.v1.2")]
    V1_2,
}

impl Profile {
    /// Tag exact du profil dans une définition JSON.
    pub const fn schema_version(self) -> &'static str {
        match self {
            Self::V1 => "unleash.workflow.v1",
            Self::V1_1 => "unleash.workflow.v1.1",
            Self::V1_2 => "unleash.workflow.v1.2",
        }
    }

    pub(crate) const fn supports_actions(self) -> bool {
        !matches!(self, Self::V1)
    }

    pub(crate) const fn supports_iteration(self) -> bool {
        matches!(self, Self::V1_2)
    }
}
