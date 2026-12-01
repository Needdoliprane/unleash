// SPDX-License-Identifier: Apache-2.0
//! DTOs normatifs fermés (`#[serde(deny_unknown_fields)]`) pour les 148 opérations V1
//! complémentaires du catalogue IPC (`unleash.ipc.v2`), répartis en six domaines cohérents.
//!
//! ## Garanties
//! - Chaque structure de requête et de réponse porte `#[serde(deny_unknown_fields)]`.
//! - Aucun octet de secret brut n'est transporté dans ces DTOs (uniquement des références opaques).
//! - Les noms de champs et énumérations reflètent le schéma `SQLite` v33 et les clients GUI/TUI.

use serde::{Deserialize, Serialize};
use unleash_domain::Sha256Digest;

pub mod connectors;
pub mod core_admin;
pub mod missions_conv;
pub mod security_recovery;
pub mod skills_reports;
pub mod workflows_auto;

/// Portée de configuration ou de registre adressée par une opération V1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ScopeKind {
    /// Portée globale de la distribution ou de l'autorité.
    Global,
    /// Portée utilisateur local (défaut `default`).
    User,
    /// Portée projet supervisé.
    Project,
    /// Portée dépôt Git enregistré.
    Repository,
    /// Portée espace de travail ou worktree.
    Workspace,
}

/// Mode d'isolation effectif appliqué par les politiques de sécurité (`effective_isolation_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum IsolationMode {
    /// Mode d'isolation standard.
    Standard,
    /// Mode d'isolation renforcé (`strict`).
    Strict,
}

/// Niveau de couverture d'une liste ou d'un inventaire retourné par le daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CoverageKind {
    /// Toutes les sources éligibles ont été observées.
    Complete,
    /// Une partie des sources n'était pas observable ou a été tronquée.
    Partial,
    /// L'état de couverture ne peut pas être établi.
    Unknown,
}

/// Sévérité structurée d'un diagnostic de brouillon ou de validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DiagnosticSeverity {
    /// Erreur bloquante empêchant la validation ou la publication.
    Error,
    /// Avertissement non bloquant.
    Warning,
    /// Information contextuelle.
    Info,
}

/// Diagnostic normatif émis par la validation d'un brouillon (workflow, setup guidé, skill, rôle, automatisation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticItem {
    /// Chemin logique ou champ concerné dans le document.
    pub path: String,
    /// Code machine stable du diagnostic.
    pub code: String,
    /// Message explicatif lisible par l'opérateur.
    pub message: String,
    /// Niveau de gravité.
    pub severity: DiagnosticSeverity,
    /// Référence source optionnelle (ligne, section ou artefact).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    /// Suggestion déclarative de correction sans application automatique.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

/// Référence typée vers une entité ou version immuable du domaine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypedRef {
    /// Catégorie de l'entité référencée (ex. `workflow_version`, `goal`, `mission`).
    pub kind: String,
    /// Identifiant exact de l'entité.
    pub id: String,
    /// Version exacte lorsque l'entité est versionnée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Empreinte cryptographique SHA-256 vérifiable si applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<Sha256Digest>,
}

/// Nature du propriétaire logique d'un goal ou d'une mission (`OwnerRef`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum OwnerKind {
    /// Propriétaire humain authentifié.
    User,
    /// Propriétaire agent supervisé.
    Agent,
}

/// Portée de révocation distinguant révocation locale et révocation distante éventuelle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RevocationScope {
    /// Révocation locale immédiate uniquement.
    LocalOnly,
    /// Révocation locale accompagnée d'une demande de révocation distante si supportée.
    LocalAndRemote,
}

pub use connectors::*;
pub use core_admin::*;
pub use missions_conv::*;
pub use security_recovery::*;
pub use skills_reports::*;
pub use workflows_auto::*;
