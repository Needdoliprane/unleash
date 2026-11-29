// SPDX-License-Identifier: Apache-2.0
//! Jeu de données de développement `unleash-dev-seed-v1` (ADR-23).
//!
//! Identifiants, noms et textes déterministes : deux amorçages donnent le même état. Aucun
//! secret, aucun chemin réseau : les profils déclarés ne désignent que des moteurs locaux en
//! boucle, et l'outil ne pose jamais de clé distante.

use serde_json::json;
use unleash_domain::{CommandId, MissionId, ProjectId, RequestId};
use unleash_protocol::SetProviderProfilePayload;
use uuid::Uuid;

use super::DevSeedError;

/// Identité du jeu, inscrite dans le marqueur de la racine et dans le compte rendu.
pub const ID: &str = "unleash-dev-seed-v1";

/// Nombre de commandes du plan d'amorçage.
pub const STEP_COUNT: usize = 13;

/// Base des identifiants : UUID de forme v4 dont les 48 bits bas portent un numéro stable.
const ID_BASE: u128 = 0x0de5_eed0_0000_4000_8000_0000_0000_0000;

/// Numéro du projet alpha, qui porte le dépôt Git de fixture.
const PROJECT_ALPHA: u128 = 0x0001;
/// Numéro du projet beta, sans racine ni dépôt.
const PROJECT_BETA: u128 = 0x0002;
/// Numéro de la mission du projet alpha.
const MISSION_ALPHA: u128 = 0x0003;
/// Numéro de la mission du projet beta.
const MISSION_BETA: u128 = 0x0004;
/// Numéro du profil `Ollama` global.
const PROFILE_OLLAMA: u128 = 0x0011;
/// Numéro du profil LM Studio global.
const PROFILE_LMSTUDIO: u128 = 0x0012;
/// Numéro du profil llama.cpp global.
const PROFILE_LLAMACPP: u128 = 0x0013;
/// Numéro du profil `Ollama` propre au projet alpha.
const PROFILE_OLLAMA_ALPHA: u128 = 0x0014;
/// Premier numéro d'identité de commande : le pas `n` (dès 1) prend `2n` et `2n + 1`.
const COMMAND_BASE: u128 = 0x1000;

const fn id(offset: u128) -> Uuid {
    Uuid::from_u128(ID_BASE | offset)
}

/// Mission possédée par un projet du jeu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissionSeed {
    /// Identité stable de la mission.
    pub id: MissionId,
    /// Politique de complétion (`mechanical`, `human`, `owner_agent`).
    pub completion_policy: &'static str,
    /// État initial (`active`, `ready`, `proposed`).
    pub state: &'static str,
}

/// Projet du jeu et sa mission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectSeed {
    /// Identité stable du projet.
    pub id: ProjectId,
    /// Nom lisible.
    pub name: &'static str,
    /// Description lisible.
    pub description: &'static str,
    /// Poids d'équité (`1..=10`).
    pub weight: i64,
    /// Le projet porte une racine, des sources et un dépôt Git de fixture locale.
    pub with_repository: bool,
    /// Mission du projet.
    pub mission: MissionSeed,
}

/// Les deux projets du jeu, dans l'ordre du plan : alpha puis beta.
#[must_use]
pub const fn projects() -> [ProjectSeed; 2] {
    [
        ProjectSeed {
            id: ProjectId::from_u128(ID_BASE | PROJECT_ALPHA),
            name: "devseed-alpha",
            description: "Projet de développement avec dépôt Git de fixture.",
            weight: 2,
            with_repository: true,
            mission: MissionSeed {
                id: MissionId::from_u128(ID_BASE | MISSION_ALPHA),
                completion_policy: "mechanical",
                state: "active",
            },
        },
        ProjectSeed {
            id: ProjectId::from_u128(ID_BASE | PROJECT_BETA),
            name: "devseed-beta",
            description: "Projet de développement sans dépôt ni racine.",
            weight: 1,
            with_repository: false,
            mission: MissionSeed {
                id: MissionId::from_u128(ID_BASE | MISSION_BETA),
                completion_policy: "human",
                state: "proposed",
            },
        },
    ]
}

/// Profil fournisseur déclaré du jeu ; sa charge utile typée ne porte aucun secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSeed {
    /// Identité stable du profil.
    pub profile_id: Uuid,
    /// Portée du profil : globale, ou portée du projet propriétaire.
    pub scope: Option<ProjectId>,
    /// Déclaration complète, validée par le DTO du protocole.
    pub payload: SetProviderProfilePayload,
}

/// Profils des trois moteurs locaux en boucle (`Ollama`, LM Studio, llama.cpp), puis un profil
/// `Ollama` propre au projet alpha. Tous sont déclarés `local_only`, sans secret et sans tarif.
///
/// # Errors
/// Retourne [`DevSeedError::Dataset`] si une déclaration quitte la forme du DTO du protocole :
/// c'est ainsi qu'un changement de contrat arrête l'outil.
pub fn provider_profiles() -> Result<Vec<ProviderSeed>, DevSeedError> {
    let [alpha, _] = projects();
    [
        (
            PROFILE_OLLAMA,
            None,
            "ollama",
            "ollama_chat",
            "http://127.0.0.1:11434/",
            "devseed-ollama",
        ),
        (
            PROFILE_LMSTUDIO,
            None,
            "lmstudio",
            "openai_chat_completions",
            "http://127.0.0.1:1234/v1",
            "devseed-lmstudio",
        ),
        (
            PROFILE_LLAMACPP,
            None,
            "llama_cpp",
            "openai_chat_completions",
            "http://127.0.0.1:8080/v1",
            "devseed-llamacpp",
        ),
        (
            PROFILE_OLLAMA_ALPHA,
            Some(alpha.id),
            "ollama",
            "ollama_chat",
            "http://127.0.0.1:11434/",
            "devseed-ollama-alpha",
        ),
    ]
    .into_iter()
    .map(|(offset, scope, kind, dialect, endpoint, model)| {
        let payload = serde_json::from_value::<SetProviderProfilePayload>(json!({
            "provider_kind": kind,
            "dialect": {"kind": dialect, "version": 1},
            "endpoint": endpoint,
            "model": model,
            "locality": "local_only",
            "server_management": "user_managed",
            "auth": {"kind": "none"},
            "limits": {
                "max_inflight": 1,
                "connect_timeout_ms": 2000,
                "queue_timeout_ms": 1000,
                "load_timeout_ms": 180_000,
                "first_token_timeout_ms": 60_000,
                "generation_timeout_ms": 300_000
            },
            "declared_capabilities": ["text"],
            "pricing": {"kind": "none_local"}
        }))
        .map_err(|error| DevSeedError::Dataset(format!("profil {kind} : {error}")))?;
        Ok(ProviderSeed {
            profile_id: id(offset),
            scope,
            payload,
        })
    })
    .collect()
}

/// Politique de sécurité publiée par le jeu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicySeed {
    /// Portée de la politique : globale, ou portée du projet propriétaire.
    pub scope: Option<ProjectId>,
    /// Mode d'isolation (`standard` ou `strict`).
    pub isolation_mode: &'static str,
    /// Version logique de la politique.
    pub policy_version: &'static str,
    /// Motif tracé de la publication.
    pub reason: &'static str,
}

/// La politique standard de la base, puis la politique stricte du projet beta.
#[must_use]
pub const fn policies() -> [PolicySeed; 2] {
    [
        PolicySeed {
            scope: None,
            isolation_mode: "standard",
            policy_version: "devseed-global-1",
            reason: "Politique standard de la base de développement.",
        },
        PolicySeed {
            scope: Some(ProjectId::from_u128(ID_BASE | PROJECT_BETA)),
            isolation_mode: "strict",
            policy_version: "devseed-beta-1",
            reason: "Politique stricte du projet de développement.",
        },
    ]
}

/// Plafonds de la politique de modèle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelPolicyLimits {
    /// Nombre maximal d'appels de modèle.
    pub max_llm_calls: u64,
    /// Tokens de sortie cumulés autorisés.
    pub max_output_tokens: u64,
    /// Coût maximal, en millionièmes de dollar ; nul pour des moteurs locaux.
    pub max_cost_microusd: u64,
    /// Durée maximale, en secondes.
    pub max_duration_seconds: u64,
}

/// Politique de modèle publiée sur les réglages de l'utilisateur (REQ-MODEL-002).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelPolicySeed {
    /// Identité stable de la politique.
    pub policy_id: &'static str,
    /// Capacités admises.
    pub allowed_capabilities: &'static [&'static str],
    /// Profils autorisés : les trois moteurs locaux.
    pub allowed: [Uuid; 3],
    /// Profil de repli ; il doit figurer parmi les profils autorisés.
    pub fallback: Uuid,
    /// Plafonds de la politique.
    pub limits: ModelPolicyLimits,
}

/// La politique de modèle standard du jeu.
#[must_use]
pub const fn model_policy() -> ModelPolicySeed {
    ModelPolicySeed {
        policy_id: "policy.standard",
        allowed_capabilities: &["text"],
        allowed: [
            id(PROFILE_OLLAMA),
            id(PROFILE_LMSTUDIO),
            id(PROFILE_LLAMACPP),
        ],
        fallback: id(PROFILE_LMSTUDIO),
        limits: ModelPolicyLimits {
            max_llm_calls: 1_000,
            max_output_tokens: 100_000,
            max_cost_microusd: 0,
            max_duration_seconds: 3_600,
        },
    }
}

/// Identité stable de la commande du pas `step` (dès 1, jusqu'à [`STEP_COUNT`]).
#[must_use]
pub const fn command_id(step: usize) -> CommandId {
    // Élargissement sans perte : `u128` couvre tout `usize`.
    CommandId::from_u128(ID_BASE | (COMMAND_BASE + 2 * (step as u128)))
}

/// Identité stable de la requête du pas `step` (dès 1) : un numéro après sa commande.
#[must_use]
pub const fn request_id(step: usize) -> RequestId {
    RequestId::from_u128(ID_BASE | (COMMAND_BASE + 2 * (step as u128) + 1))
}
