// SPDX-License-Identifier: Apache-2.0
//! # unleash-daemon
//!
//! Responsabilité exclusive : Orchestration locale et autorité unique du daemon utilisateur
//! Unleash (`unleashd`). Compose les adaptateurs OS (`unleash-platform`), la persistance WAL
//! (`unleash-store`), l'inventaire passif navigateur (`unleash-browser`), le protocole IPC v2
//! (`unleash-protocol`) et la machine d'état domaine (`unleash-domain`).
//!
//! ## Garanties et frontières
//! - `#![forbid(unsafe_code)]` strict.
//! - Verrou d'autorité exclusif par UID effectif avant toute ouverture de base ou socket.
//! - Barrière de démarrage (`starting -> recovering -> ready`) refusant toute admission métier
//!   avant qualification `SQLite`, verrou OS et classification de reprise.
//! - Aucune écriture d'état opérationnel dans `.claude/`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(test)]
#[allow(
    dead_code,
    reason = "Shared admission fixture also covers other executor kinds"
)]
#[path = "../../unleash-store/tests/common/admission_fixture.rs"]
mod admission_fixture;
pub mod auth;
mod backup_service;
mod broker_activity;
#[allow(
    dead_code,
    reason = "Raccordement runtime différé à la publication des événements et au producteur qualifié"
)]
mod broker_journal;
pub mod browser_runtime;
pub mod config;
pub mod connector_runtime;
mod conversation_service;
pub mod daemon;
pub mod diagnostic;
mod discovery_receipt_service;
pub mod error;
pub mod execution_scheduler;
pub mod executors;
mod git_inspector;
#[cfg(test)]
mod git_ref_adoption;
mod guard_runtime;
pub mod ha_leader;
pub mod ipc;
mod managed_workers;
mod prepare_integration_service;
mod provider_probe_connect_service;
mod provider_probe_generation_service;
mod provider_profile_service;
mod provider_profile_validation_service;
pub mod provider_service_evaluation;
pub mod recovery;
mod scheduler_wakeup;
pub mod subscriptions;
pub mod terminal_host_launcher;
mod terminal_lifecycle;
mod terminal_service;
pub mod worker_launch;
#[cfg(test)]
mod worker_shutdown_tests;
#[cfg(test)]
#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod workflow_run;
mod workflow_validation_catalogue;
mod workflow_validation_service;
pub mod worktree_inventory;

pub use auth::{AuthVerifierPort, AuthenticatedSession, Capability, PeerUidAuthVerifier};
pub use config::{
    DaemonConfig, ExecutionVersionsAvailability, PostCommitAction, PostCommitHook, StorageBackend,
    StoreOverrides,
};
pub use connector_runtime::{
    AccountVerificationVerdict, ConnectorOAuthClientConfig, ConnectorRuntimeConfig,
    ConnectorVerificationPort, ConnectorWatchRunner, DefaultConnectorVerificationPort,
    NotionConnectorEndpointConfig, VerificationAccountInput, WatchPollBatchSummary,
    store_provider_to_connector_provider,
};
pub use daemon::{DaemonHandle, DaemonStartOutcome, UnleashDaemon};
pub use error::DaemonError;
pub use executors::{
    DrainReport, ExecutorDrainPort, ExecutorRegistration, ExecutorState,
    RendezvousExecutorController,
};
pub use recovery::RecoveryGate;
pub use subscriptions::SubscriptionHub;
pub use worktree_inventory::{IntegrationReadiness, integration_readiness};

#[cfg(test)]
mod start_assignment_attestation_tests;
#[cfg(test)]
mod start_assignment_tests;
#[cfg(test)]
mod terminal_control_secret_tests;
