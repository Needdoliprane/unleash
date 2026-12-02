// SPDX-License-Identifier: Apache-2.0
//! # unleash-aifm-bootstrap
//!
//! Client opt-in strict d'amorçage d'un worker OVPT Unleash depuis le service privé
//! AIFM C12 (`/internal/v1/worker-missions/*`, `ADR-24`).
//!
//! ## Garanties fondamentales
//! - **Autonomie par défaut** : cette crate n'est invoquée que sur configuration explicite
//!   (`unleash worker bootstrap --aifm-config <chemin>`) ; `unleashd`, `unleash`, `unleash-tui`
//!   et `unleash-gui` fonctionnent intégralement sans AIFM ni AI-Guard.
//! - **Séparation confiance / mission** : l'origine HTTPS autorisée, les certificats mTLS, le
//!   jeton porteur éventuel, l'identité d'installation et les digests attendus proviennent
//!   exclusivement de la configuration locale d'installation, jamais des octets téléchargés.
//! - **Zéro départ métier implicite** : la séquence s'arrête après relecture locale dans
//!   `unleashd` (`GetWorkflowDraft`, `GetWorkflowValidation`, `GetWorkflowVersion`) et
//!   acquittement vérifié (`WORKER_DECLARATION_RECORDED`), avec `0` run métier lancé.
//! - **`#![forbid(unsafe_code)]`**, `#![deny(missing_docs)]`, aucune dépendance sur `rusqlite`,
//!   `unleash-store` ou `unleash-daemon`, aucune lecture/écriture `.claude/` (`INV-046`),
//!   aucun secret journalisé ni exposé dans `Debug` (`INV-052`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod bootstrap;
pub mod client;
pub mod config;
pub mod error;
pub mod wire;

pub use bootstrap::{
    AcknowledgementSummary, BootstrapOptions, BootstrapOutcome, DaemonBootstrapIdentity,
    PinnedWorkflowBinding, run_worker_bootstrap, run_worker_bootstrap_with_options,
};
pub use client::AifmHttpClient;
pub use config::{
    AifmBootstrapConfig, DEFAULT_MIN_FREE_BYTES, DaemonBootstrapCoordinates,
    InstallationTrustConfig, LoadedTrustMaterial, MissionCoordinates,
    ValidatedAifmBootstrapConfig,
};
pub use error::BootstrapError;
pub use wire::{
    AppliedWorkflowReport, ManifestMission, ManifestWorkflow, MAX_MANIFEST_BYTES,
    MAX_RECEIPT_BYTES, MAX_REQUEST_BYTES, MAX_WORKFLOW_BYTES, SCHEMA_ACK_READ_REQUEST_V1,
    SCHEMA_ACK_RECEIPT_V1, SCHEMA_ACK_REQUEST_V1, SCHEMA_ERROR_V1, SCHEMA_MANIFEST_V1,
    SCHEMA_MISSION_REQUEST_V1, ServerVerifiedReceipt, VerifiedAssignment,
    VerifiedWorkloadIdentity, WorkerAcknowledgementReadRequest, WorkerAcknowledgementReceipt,
    WorkerAcknowledgementRequest, WorkerMissionError, WorkerMissionManifest, WorkerMissionRequest,
};
