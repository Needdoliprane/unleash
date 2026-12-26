// SPDX-License-Identifier: Apache-2.0
//! # unleash-cli
//!
//! Responsabilité exclusive : Interface en ligne de commande d'OVPT Unleash (`unleash`),
//! passant exclusivement par [`unleash_client::UnleashClient`] et le protocole IPC `unleash.ipc.v2`.
//!
//! ## Garanties et frontières
//! - `#![forbid(unsafe_code)]` strict.
//! - Aucune dépendance vers `rusqlite`, `unleash-store` ou `unleash-daemon`.
//! - Aucune règle métier locale : toute transition et révision appartient au daemon.
//! - `unleash-protocol`, `unleash-domain` et `unleash-platform` sont importés uniquement pour les
//!   DTO de transport, types d'identifiants et résolution du chemin socket canonique en attendant
//!   leur réexport éventuel par `unleash-client`.
//! - `unleash dev seed` (ADR-23) lance le binaire `unleashd`, jamais la crate, et ne parle qu'à
//!   ses opérations publiques.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use serde_json::{Map, Value, json};
use thiserror::Error;
use unleash_client::{
    ClientConfig, ClientError, DiagnosticClient, EventStreamReader, UnleashClient,
};
use unleash_domain::{AuthorityGeneration, CommandId, ProjectId, RequestId, Revision, Sequence};
use unleash_platform::{PlatformError, SOCKET_FILENAME, canonical_rendezvous_dir};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, ReasonCode, SubscribeEventsFrame,
    SubscribeEventsRequest,
};
use uuid::Uuid;

pub mod configuration;
pub mod conversation;
pub mod dam;
pub mod dev_seed;
pub mod k8s_init;
pub mod persistent_ui;
pub mod provider;
pub mod terminal;
pub mod update;
pub mod web;
pub mod worker_bootstrap;
pub mod worker_mission;

use configuration::{ConfigurationArgs, ConfigurationTarget};
use provider::ProviderCommand;
use terminal::ProcessCommand;
use update::UpdateCommand;
use worker_bootstrap::{
    WorkerBatchArgs, WorkerBootstrapArgs, WorkerLlmRelayArgs, WorkerPairArgs, WorkerResumeArgs,
    WorkerRunArgs,
};

static UUID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Détails d'inspection d'une réponse DAM reçue dont la sauvegarde locale n'est pas confirmée
/// (`BARB2-188`).
///
/// Encapsulé derrière `Box` dans [`CliError::DamReceiptMissing`] pour maintenir la taille de
/// [`CliError`] sous le seuil `clippy::result_large_err`.
#[derive(Debug)]
pub struct DamReceiptMissingError {
    /// Nom canonique de l'opération CLI (`execute-grant` ou `reconcile-grant`).
    pub operation: &'static str,
    /// Clé d'idempotence de l'exécution DAM à inspecter.
    pub idempotency_key: String,
    /// Identifiant du mandat DAM lorsqu'il est connu.
    pub grant_id: Option<Uuid>,
    /// Identifiant de corrélation `x-ovpt-correlation-id` retourné par le DAM.
    pub correlation_id: String,
    /// Nature de l'issue distante reçue (`executed` ou `guard_approval_required`).
    pub outcome_kind: &'static str,
    /// Statut HTTP vérifié de la réponse distante (`200`, `201` ou `409`).
    pub outcome_status: u16,
    /// Identifiant d'évaluation `AI-Guard` lorsque `outcome_kind == "guard_approval_required"`.
    pub evaluation_id: Option<String>,
    /// Référence d'audit `AI-Guard` lorsque `outcome_kind == "guard_approval_required"`.
    pub audit_ref: Option<String>,
    /// Chemin du registre JSON local dont la persistance a échoué.
    pub ledger_file: PathBuf,
    /// Erreur locale retournée lors de la persistance atomique du registre.
    pub source: unleash_connectors::ConnectorError,
}

impl std::fmt::Display for DamReceiptMissingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Réponse DAM reçue ({}, {}, HTTP {}, idempotency_key={}, correlation_id={}",
            self.operation,
            self.outcome_kind,
            self.outcome_status,
            self.idempotency_key,
            self.correlation_id,
        )?;
        if let Some(grant_id) = self.grant_id {
            write!(f, ", grant_id={grant_id}")?;
        }
        if let Some(evaluation_id) = &self.evaluation_id {
            write!(f, ", evaluation_id={evaluation_id}")?;
        }
        if let Some(audit_ref) = &self.audit_ref {
            write!(f, ", audit_ref={audit_ref}")?;
        }
        write!(
            f,
            "), mais sauvegarde locale non confirmée ({}) : {}. Inspecter l'état avant toute action et ne jamais répéter aveuglément un effet distant potentiellement déjà appliqué.",
            self.ledger_file.display(),
            self.source,
        )
    }
}

impl std::error::Error for DamReceiptMissingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Détails d'une erreur métier DAM doublée d'un échec de sauvegarde locale du registre
/// (`BARB2-188`).
///
/// Encapsulé derrière `Box` dans [`CliError::DamOperationWithPersistenceFailure`] pour maintenir
/// la taille de [`CliError`] sous le seuil `clippy::result_large_err` tout en exposant
/// directement [`Self::primary`] comme `Error::source()` sans indirection supplémentaire.
#[derive(Debug)]
pub struct DamOperationWithPersistenceFailureError {
    /// Nom canonique de l'opération CLI (`execute-grant` ou `reconcile-grant`).
    pub operation: &'static str,
    /// Clé d'idempotence de l'exécution DAM à inspecter.
    pub idempotency_key: String,
    /// Identifiant du mandat DAM lorsqu'il est connu.
    pub grant_id: Option<Uuid>,
    /// Chemin du registre JSON local dont la persistance a échoué.
    pub ledger_file: PathBuf,
    /// Erreur métier primaire retournée par le connecteur DAM.
    pub primary: unleash_connectors::ConnectorError,
    /// Erreur secondaire retournée lors de la persistance atomique locale.
    pub persistence_error: unleash_connectors::ConnectorError,
}

impl std::fmt::Display for DamOperationWithPersistenceFailureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (échec secondaire de sauvegarde locale pour {}, idempotency_key={}",
            self.primary, self.operation, self.idempotency_key,
        )?;
        if let Some(grant_id) = self.grant_id {
            write!(f, ", grant_id={grant_id}")?;
        }
        write!(
            f,
            ", ledger_file={} : {} ; inspecter l'état et ne jamais répéter aveuglément)",
            self.ledger_file.display(),
            self.persistence_error,
        )
    }
}

impl std::error::Error for DamOperationWithPersistenceFailureError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.primary)
    }
}

/// Erreur typée retournée par les commandes de la CLI Unleash.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CliError {
    /// Erreur plateforme lors de la résolution du socket par défaut.
    #[error("Erreur plateforme CLI : {0}")]
    Platform(#[from] PlatformError),

    /// Erreur du client IPC `unleash-client`.
    #[error("Erreur client IPC : {0}")]
    Client(#[from] ClientError),

    /// Demande de sauvegarde sans reçu obtenu par le client.
    #[error(
        "Reçu indisponible pour la sauvegarde {backup_id}, commande {command_id}, lignée {authority_generation}. {source}"
    )]
    BackupReceiptMissing {
        /// Agrégat ciblé par la demande.
        backup_id: Uuid,
        /// Identité immuable de la commande pour l'inspection.
        command_id: CommandId,
        /// Lignée épinglée avant l'envoi.
        authority_generation: AuthorityGeneration,
        /// Erreur retournée lors de l'envoi ou de la lecture du reçu.
        source: Box<ClientError>,
    },

    /// Demande de terminal dont le client n'a pas obtenu le reçu.
    #[error(
        "Reçu indisponible pour le terminal {terminal_id} du projet {project_id}, commande {command_id}, lignée {authority_generation}. {source}"
    )]
    TerminalReceiptMissing {
        /// Terminal visé par l'enveloppe.
        terminal_id: Uuid,
        /// Projet de la commande.
        project_id: ProjectId,
        /// Identifiant à utiliser pour retrouver le reçu.
        command_id: CommandId,
        /// Lignée épinglée avant l'envoi.
        authority_generation: AuthorityGeneration,
        /// Erreur de transport ou refus du daemon.
        source: Box<ClientError>,
    },

    /// Mutation de configuration dont le reçu n'a pas été obtenu.
    #[error(
        "Reçu de configuration indisponible pour l’agrégat {aggregate_id}, commande {command_id}, lignée {authority_generation}. {source}"
    )]
    ConfigurationReceiptMissing {
        /// Agrégat visé.
        aggregate_id: Uuid,
        /// Identifiant à utiliser pour inspecter le reçu.
        command_id: CommandId,
        /// Lignée épinglée avant l'envoi.
        authority_generation: AuthorityGeneration,
        /// Erreur du client ou issue inconnue retournée par le daemon.
        source: Box<ClientError>,
    },

    /// Amorçage d'une base de développement refusé ou interrompu (`unleash dev seed`, ADR-23).
    #[error("Erreur d'amorçage de développement : {0}")]
    DevSeed(#[from] dev_seed::DevSeedError),

    /// Argument utilisateur invalide.
    #[error("Argument CLI invalide : {0}")]
    InvalidArgument(String),

    /// Erreur de sérialisation JSON.
    #[error("Erreur JSON CLI : {0}")]
    Json(#[from] serde_json::Error),

    /// Erreur I/O locale.
    #[error("Erreur I/O CLI : {0}")]
    Io(#[from] std::io::Error),

    /// Erreur de cycle de vie terminal lors du lancement de `unleash tui`.
    #[error("Erreur TUI : {0}")]
    Tui(#[from] unleash_tui::TerminalLifecycleError),

    /// Erreur du pipeline de mise à jour signée (`unleash update`, `ADR-14`, `Q-16`).
    #[error("Erreur de mise à jour : {0}")]
    Update(#[from] unleash_update::UpdateError),

    /// Erreur du bootstrap worker opt-in AIFM (`unleash worker bootstrap`, `ADR-24`).
    #[error("Erreur de bootstrap worker AIFM : {0}")]
    Bootstrap(#[from] unleash_aifm_bootstrap::BootstrapError),

    /// Erreur de l'hôte Web distant opt-in (`unleash web serve`, `ADR-27`).
    #[error("Erreur hôte Web : {0}")]
    Web(#[from] unleash_web::WebError),

    /// Erreur du connecteur natif mandaté (`unleash dam`, `INT-015` / `INT-T11`).
    #[error("Erreur connecteur DAM : {0}")]
    Connector(#[from] unleash_connectors::ConnectorError),

    /// Réponse DAM reçue mais mise à jour atomique du registre local non confirmée (`BARB2-188`).
    #[error(transparent)]
    DamReceiptMissing(#[from] Box<DamReceiptMissingError>),

    /// Erreur métier DAM doublée d'un échec de sauvegarde locale du registre (`BARB2-188`).
    #[error(transparent)]
    DamOperationWithPersistenceFailure(#[from] Box<DamOperationWithPersistenceFailureError>),
}

/// Options et sous-commandes de la CLI `unleash`.
#[derive(Debug, Parser)]
#[command(name = "unleash", version, about = "OVPT Unleash CLI")]
pub struct Cli {
    /// Chemin du socket Unix du daemon (défaut : `$UNLEASH_SOCKET_PATH` ou rendez-vous canonique UID).
    #[arg(long, global = true)]
    pub socket: Option<PathBuf>,

    /// Émet une sortie JSON structurée sur stdout.
    #[arg(long, global = true)]
    pub json: bool,

    /// Délai maximal par requête IPC en millisecondes.
    #[arg(long, global = true, default_value_t = 30_000)]
    pub timeout_ms: u64,

    /// Sous-commande à exécuter.
    #[command(subcommand)]
    pub command: Commands,
}

/// Sous-commandes principales de `unleash`.
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Dialogue et réponses IA orchestrées par le daemon.
    Conversation {
        /// Opération sur les fils et leurs tours.
        #[command(subcommand)]
        action: conversation::ConversationCommand,
    },
    /// Interroge `GetDaemonStatus`.
    Status,
    /// Interroge `GetHealth`.
    Health,
    /// Interroge `GetStateSnapshot`.
    Snapshot {
        /// Filtre optionnel par projet.
        #[arg(long)]
        project_id: Option<Uuid>,
    },
    /// Inspecte un reçu durable par `command_id` (`GetCommandReceipt`).
    Receipt {
        /// Identifiant UUID de la commande.
        command_id: Uuid,
        /// Projet de l’acquisition de terminal observée.
        #[arg(long, requires = "result_ref")]
        project_id: Option<Uuid>,
        /// Référence exacte `result_ref` du reçu d’acquisition de terminal.
        #[arg(long, requires = "project_id")]
        result_ref: Option<String>,
    },
    /// Gestion des projets.
    Project {
        /// Action sur les projets.
        #[command(subcommand)]
        action: ProjectCommand,
    },
    /// Demande le contrôle d'un terminal supervisé.
    Process {
        /// Action sur un terminal.
        #[command(subcommand)]
        action: ProcessCommand,
    },
    /// Consulte les profils fournisseurs enregistrés.
    Provider {
        /// Action sur un profil fournisseur.
        #[command(subcommand)]
        action: ProviderCommand,
    },
    /// Rapport de récupération durable.
    Recovery,
    /// Demande ou consulte une sauvegarde manuelle.
    Backup {
        /// Action sur les sauvegardes.
        #[command(subcommand)]
        action: BackupCommand,
    },
    /// Pilotage des missions.
    Mission {
        /// Action sur les missions.
        #[command(subcommand)]
        action: MissionCommand,
    },
    /// Contrôle du cycle de vie daemon.
    Daemon {
        /// Action sur le daemon.
        #[command(subcommand)]
        action: DaemonCommand,
    },
    /// Lance l'interface terminal plein écran (`unleash-tui`).
    Tui {
        /// Désactive les couleurs (`NO_COLOR`).
        #[arg(long)]
        no_color: bool,
        /// Utilise uniquement des bordures ASCII (`TERM=dumb`).
        #[arg(long)]
        ascii: bool,
        /// Active la capture souris optionnelle.
        #[arg(long)]
        mouse: bool,
        /// Active le mode lecture linéaire accessible (`VoiceOver`/Orca).
        #[arg(long)]
        linear: bool,
    },
    /// Outillage de développement (ADR-23) : lance son propre daemon et l'arrête.
    Dev {
        /// Action de développement.
        #[command(subcommand)]
        action: DevCommand,
    },
    /// Vérification et application signées des mises à jour (`ADR-14`, `Q-16`, hors daemon).
    Update {
        /// Action de mise à jour (`check` ou `apply`).
        #[command(subcommand)]
        action: UpdateCommand,
    },
    /// Opérations worker opt-in (AIFM C12 / Hector Local Pro explicite uniquement, `ADR-24`, `ADR-25`).
    Worker {
        /// Action worker (`bootstrap`, `claim-start`, `run`, `resume` ou `pair`).
        #[command(subcommand)]
        action: WorkerCommand,
    },
    /// Hôte Web distant opt-in (`unleash web serve`, `ADR-27`).
    Web {
        /// Action hôte Web (`serve`).
        #[command(subcommand)]
        action: web::WebCommand,
    },
    /// Connecteur natif mandaté `Unleash <-> OVPT DAM` (`INT-015` / `INT-T11`).
    Dam {
        /// Action sur le service bridge DAM (`:3443`).
        #[command(subcommand)]
        action: dam::DamCommand,
    },
    /// Point d'entrée OCI interne : bascule vers `worker persistent-ui` si `UNLEASH_MODE=persistent_confined_ui`.
    #[command(hide = true)]
    AutoEntrypoint,
    /// Utilitaires d'initialisation et sondes natives pour conteneurs distroless (`M299` Lot B2).
    #[command(hide = true)]
    Runtime {
        /// Action d'exécution distroless (`init-dirs`, `stage-secrets`, `bootstrap-airgap-provider`, `probe-http`, `init-compose-local`).
        #[command(subcommand)]
        action: k8s_init::RuntimeCommand,
    },
}

/// Sous-commandes `unleash worker`.
#[derive(Debug, Subcommand)]
pub enum WorkerCommand {
    /// Initialise le daemon local à partir d'une configuration AIFM explicite, sans démarrer de run.
    Bootstrap(WorkerBootstrapArgs),
    /// Consomme `/claim-start` (`emit_once`) et lance exactement un `CreateRun`/`StartRun` épinglé.
    ClaimStart(WorkerBootstrapArgs),
    /// Exécute le parcours complet (`commit_review` v1/v2 ou `worker-missions.v2`).
    Run(Box<WorkerRunArgs>),
    /// Reprend un checkpoint `WAITING_HUMAN_APPROVAL` sur Pod 2 et déclenche au plus une fois le Tool Proxy `C15`.
    Resume(WorkerResumeArgs),
    /// Appaire en sortie HTTPS exclusive un worker personnel `Hector Local Pro` (`allow_external=false`, `0600`).
    Pair(WorkerPairArgs),
    /// Relais LLM Zero-Secret C14 (`POST /internal/v1/worker-missions/llm-relay`, `AUD-UNL-009`).
    LlmRelay(WorkerLlmRelayArgs),
    /// Pipeline batch par shards ADR-26 (`/shard-context` -> `/item-commit` -> `/batch-report`, `AUD-UNL-011`).
    Batch(WorkerBatchArgs),
    /// Superviseur Zero-Config `unleashd` + `unleash-web` confiné pour `ai-guard` (`Mandat 42`).
    PersistentUi(persistent_ui::WorkerPersistentUiArgs),
    /// Superviseur éphémère d'un Pod `worker-v2*` lancé par AI-Guard (`OPUS-027`, `ADR-25`).
    Mission(worker_mission::WorkerMissionArgs),
}

/// Sous-commandes `unleash dev`.
#[derive(Debug, Subcommand)]
pub enum DevCommand {
    /// Amorce une base de développement vide par les opérations publiques du daemon.
    Seed(dev_seed::DevSeedArgs),
}

/// Sous-commandes `unleash backup`.
#[derive(Debug, Subcommand)]
pub enum BackupCommand {
    /// Demande une sauvegarde manuelle et affiche le reçu d'acceptation.
    Request {
        /// Identifiant de la sauvegarde, généré si omis.
        #[arg(long)]
        backup_id: Option<Uuid>,
        /// Identifiant d'une commande à rejouer avec sa lignée d'origine.
        #[arg(long, requires_all = ["backup_id", "authority_generation"])]
        command_id: Option<Uuid>,
        /// Lignée d'origine de la commande lors d'un rejeu explicite.
        #[arg(long, requires = "command_id")]
        authority_generation: Option<Uuid>,
    },
    /// Consulte l'état d'une sauvegarde et son manifeste lorsqu'il est disponible.
    Show {
        /// Identifiant de la sauvegarde.
        backup_id: Uuid,
    },
}

/// Sous-commandes `unleash project`.
#[derive(Debug, Subcommand)]
pub enum ProjectCommand {
    /// Liste les projets autorisés avec leur watermark.
    List,
    /// Lit un projet autorisé avec son watermark.
    Show {
        /// Identifiant du projet.
        project_id: Uuid,
    },
    /// Crée un projet via `CreateProject`.
    Create {
        /// Nom du projet.
        #[arg(long)]
        name: String,
        /// Identifiant explicite optionnel.
        #[arg(long)]
        project_id: Option<Uuid>,
        /// Poids d'équité (`1..=10`).
        #[arg(long, default_value_t = 1)]
        weight: i64,
        /// Identifiant d'idempotence optionnel.
        #[arg(long)]
        command_id: Option<Uuid>,
    },
    /// Remplace la définition du projet par le contenu complet d'un fichier JSON.
    Revise {
        /// Identifiant du projet.
        project_id: Uuid,
        /// Fichier et révision de la définition à engager.
        #[command(flatten)]
        configuration: ConfigurationArgs,
    },
}

/// Sous-commandes `unleash mission`.
#[derive(Debug, Subcommand)]
pub enum MissionCommand {
    /// Assigne/crée une mission via `AssignMission`.
    Assign {
        /// Identifiant du projet propriétaire.
        #[arg(long)]
        project_id: Uuid,
        /// Identifiant explicite de la mission.
        #[arg(long)]
        mission_id: Option<Uuid>,
        /// Politique de complétion (`mechanical`, `human`, `owner_agent`).
        #[arg(long, default_value = "mechanical")]
        completion_policy: String,
        /// État initial (`active`, `ready`, `proposed`).
        #[arg(long, default_value = "active")]
        state: String,
        /// Identifiant d'idempotence optionnel.
        #[arg(long)]
        command_id: Option<Uuid>,
    },
    /// Met une mission en pause (`PauseMission`).
    Pause {
        /// Identifiant UUID de la mission.
        mission_id: Uuid,
        /// Projet optionnel associé.
        #[arg(long)]
        project_id: Option<Uuid>,
        /// Révision attendue explicite.
        #[arg(long)]
        expected_revision: Option<u64>,
        /// Motif optionnel.
        #[arg(long)]
        reason: Option<String>,
        /// Identifiant d'idempotence optionnel.
        #[arg(long)]
        command_id: Option<Uuid>,
    },
    /// Reprend une mission en pause (`ResumeMission`).
    Resume {
        /// Identifiant UUID de la mission.
        mission_id: Uuid,
        /// Projet optionnel associé.
        #[arg(long)]
        project_id: Option<Uuid>,
        /// Révision attendue explicite.
        #[arg(long)]
        expected_revision: Option<u64>,
        /// Motif optionnel.
        #[arg(long)]
        reason: Option<String>,
        /// Identifiant d'idempotence optionnel.
        #[arg(long)]
        command_id: Option<Uuid>,
    },
    /// Annule une mission (`CancelMission`).
    Cancel {
        /// Identifiant UUID de la mission.
        mission_id: Uuid,
        /// Projet optionnel associé.
        #[arg(long)]
        project_id: Option<Uuid>,
        /// Révision attendue explicite.
        #[arg(long)]
        expected_revision: Option<u64>,
        /// Motif optionnel.
        #[arg(long)]
        reason: Option<String>,
        /// Identifiant d'idempotence optionnel.
        #[arg(long)]
        command_id: Option<Uuid>,
    },
}

/// Sous-commandes `unleash daemon`.
#[derive(Debug, Subcommand)]
pub enum DaemonCommand {
    /// Arrête proprement le daemon (`StopDaemon`).
    Stop {
        /// Révision attendue explicite de `daemon_state`.
        #[arg(long)]
        expected_revision: Option<u64>,
        /// Motif d'arrêt.
        #[arg(long)]
        reason: Option<String>,
        /// Délai de drainage souhaité en ms.
        #[arg(long)]
        drain_timeout_ms: Option<u64>,
        /// Retour immédiat après réception du reçu `accepted` sans attendre `DaemonStopped`.
        #[arg(long)]
        no_wait: bool,
        /// Identifiant d'idempotence optionnel.
        #[arg(long)]
        command_id: Option<Uuid>,
    },
}

/// Exécute une commande CLI parsée et retourne la valeur JSON résultat.
///
/// # Errors
/// Retourne [`CliError`] en cas d'erreur de transport, protocole ou argument.
pub async fn run_cli(cli: &Cli) -> Result<Value, CliError> {
    let timeout = Duration::from_millis(cli.timeout_ms.max(100));
    match &cli.command {
        Commands::Update { action } => return update::run_update_command(action, timeout).await,
        Commands::Worker { action } => {
            return Box::pin(run_worker_command(action, cli.socket.as_deref(), timeout)).await;
        }
        Commands::Web { action } => {
            return web::run_web_command(action, cli.socket.as_deref(), timeout).await;
        }
        Commands::Dam { action } => {
            return dam::run_dam_command(action).await;
        }
        Commands::AutoEntrypoint => {
            if persistent_ui::is_persistent_confined_ui_env_enabled() {
                return Box::pin(persistent_ui::run_persistent_ui(
                    &persistent_ui::WorkerPersistentUiArgs::default(),
                    timeout,
                ))
                .await;
            }
            return Ok(json!({ "status": "help_requested" }));
        }
        Commands::Runtime { action } => {
            return Box::pin(k8s_init::run_runtime_command(
                action,
                cli.socket.as_deref(),
                timeout,
            ))
            .await;
        }
        Commands::Provider {
            action: ProviderCommand::Presets,
        } => {
            return Ok(provider::presets_json());
        }
        _ => {}
    }

    let explicit_socket = cli.socket.clone();
    let socket_path =
        tokio::task::spawn_blocking(move || resolve_socket_path(explicit_socket.as_deref()))
            .await
            .map_err(|e| CliError::InvalidArgument(format!("Join error socket resolve: {e}")))??;
    if let Commands::Tui {
        no_color,
        ascii,
        mouse,
        linear,
    } = &cli.command
    {
        return run_tui_command(socket_path, timeout, *no_color, *ascii, *mouse, *linear).await;
    }
    if let Commands::Dev {
        action: DevCommand::Seed(seed),
    } = &cli.command
    {
        // L'amorçage lance et arrête son propre daemon sur la racine désignée (ADR-23).
        if cli.socket.is_some() {
            return Err(CliError::InvalidArgument(String::from(
                "--socket ne s'applique pas à `unleash dev seed` : la commande lance son propre daemon",
            )));
        }
        return dev_seed::run(seed, timeout).await;
    }

    match connect_cli_or_diagnostic(&cli.command, socket_path, timeout).await? {
        CliSession::Client(mut client) => {
            dispatch_connected_command(&cli.command, &mut client).await
        }
        CliSession::Diagnostic(value) => Ok(value),
    }
}

enum CliSession {
    Client(Box<UnleashClient>),
    Diagnostic(Value),
}

async fn run_worker_command(
    action: &WorkerCommand,
    socket: Option<&Path>,
    timeout: Duration,
) -> Result<Value, CliError> {
    match action {
        WorkerCommand::Bootstrap(args) => worker_bootstrap::run(args, socket, timeout).await,
        WorkerCommand::ClaimStart(args) => {
            worker_bootstrap::run_claim_start(args, socket, timeout).await
        }
        WorkerCommand::Run(args) => {
            Box::pin(worker_bootstrap::run_pipeline(args, socket, timeout)).await
        }
        WorkerCommand::Resume(args) => {
            Box::pin(worker_bootstrap::run_resume(args, socket, timeout)).await
        }
        WorkerCommand::Pair(args) => worker_bootstrap::run_pair(args, socket).await,
        WorkerCommand::LlmRelay(args) => worker_bootstrap::run_llm_relay(args, socket).await,
        WorkerCommand::Batch(args) => worker_bootstrap::run_batch(args, socket).await,
        WorkerCommand::PersistentUi(args) => {
            Box::pin(persistent_ui::run_persistent_ui(args, timeout)).await
        }
        WorkerCommand::Mission(args) => {
            Box::pin(worker_mission::run_mission(args, socket, timeout)).await
        }
    }
}

async fn connect_cli_or_diagnostic(
    command: &Commands,
    socket_path: PathBuf,
    timeout: Duration,
) -> Result<CliSession, CliError> {
    let client_cfg = ClientConfig::new(socket_path, ClientKind::Cli, env!("CARGO_PKG_VERSION"))
        .with_timeouts(timeout, timeout);
    match UnleashClient::connect(client_cfg.clone()).await {
        Ok(client) => Ok(CliSession::Client(Box::new(client))),
        Err(ClientError::Remote(error))
            if error.reason_code == Some(ReasonCode::StorageCorrupt)
                && matches!(command, Commands::Status | Commands::Recovery) =>
        {
            let mut diagnostic = DiagnosticClient::connect(client_cfg).await?;
            let request_id = RequestId::from_uuid(next_uuid());
            if matches!(command, Commands::Status) {
                return Ok(CliSession::Diagnostic(
                    diagnostic.status(request_id).await?.result,
                ));
            }
            let response = diagnostic.inspect_recovery(request_id).await?;
            Ok(CliSession::Diagnostic(json!({
                "watermark": response.watermark,
                "result": response.result
            })))
        }
        Err(error) => Err(error.into()),
    }
}

async fn dispatch_connected_command(
    command: &Commands,
    client: &mut UnleashClient,
) -> Result<Value, CliError> {
    match command {
        Commands::Status => {
            let resp = query_simple(client, "GetDaemonStatus", None, Map::new()).await?;
            Ok(resp.result)
        }
        Commands::Health => {
            let resp = query_simple(client, "GetHealth", None, Map::new()).await?;
            Ok(resp.result)
        }
        Commands::Snapshot { project_id } => {
            let (snapshot, watermark) = client
                .get_state_snapshot(
                    RequestId::from_uuid(next_uuid()),
                    project_id.map(ProjectId::from_uuid),
                    Map::new(),
                )
                .await?;
            Ok(json!({
                "watermark": watermark,
                "snapshot": snapshot,
            }))
        }
        Commands::Receipt {
            command_id,
            project_id,
            result_ref,
        } => run_receipt_command(client, *command_id, *project_id, result_ref.as_deref()).await,
        Commands::Recovery => {
            let resp = query_simple(client, "InspectRecovery", None, Map::new()).await?;
            Ok(json!({"watermark": resp.watermark, "result": resp.result}))
        }
        Commands::Backup { action } => run_backup_command(client, action).await,
        Commands::Project { action } => run_project_command(client, action).await,
        Commands::Process { action } => terminal::run_process_command(client, action).await,
        Commands::Provider { action } => provider::run_provider_command(client, action).await,
        Commands::Conversation { action } => {
            conversation::run_conversation_command(client, action).await
        }
        Commands::Mission { action } => run_mission_command(client, action).await,
        Commands::Daemon { action } => run_daemon_command(client, action).await,
        Commands::Tui { .. } => Ok(json!({ "status": "exited" })),
        // L'amorçage, les mises à jour, le bootstrap worker, l'hôte Web et auto-entrypoint sont dispatchés avant connexion.
        Commands::Dev { .. }
        | Commands::Update { .. }
        | Commands::Worker { .. }
        | Commands::Web { .. }
        | Commands::Dam { .. }
        | Commands::AutoEntrypoint
        | Commands::Runtime { .. } => Err(CliError::InvalidArgument(String::from(
            "sous-commande hors ligne inattendue",
        ))),
    }
}

async fn run_receipt_command(
    client: &mut UnleashClient,
    command_id: Uuid,
    project_id: Option<Uuid>,
    result_ref: Option<&str>,
) -> Result<Value, CliError> {
    match (project_id, result_ref) {
        (None, None) => {
            let inspection = client
                .get_command_receipt(
                    RequestId::from_uuid(next_uuid()),
                    CommandId::from_uuid(command_id),
                )
                .await?;
            Ok(serde_json::to_value(inspection)?)
        }
        (Some(project), Some(reference)) => {
            let payload = Map::from_iter([
                (
                    String::from("command_id"),
                    Value::String(command_id.to_string()),
                ),
                (
                    String::from("result_ref"),
                    Value::String(reference.to_owned()),
                ),
            ]);
            let response = query_simple(
                client,
                "GetCommandReceipt",
                Some(ProjectId::from_uuid(project)),
                payload,
            )
            .await?;
            Ok(json!({"watermark": response.watermark, "result": response.result}))
        }
        _ => Err(CliError::InvalidArgument(String::from(
            "La lecture causale exige --project-id et --result-ref ensemble",
        ))),
    }
}

async fn run_backup_command(
    client: &mut UnleashClient,
    action: &BackupCommand,
) -> Result<Value, CliError> {
    match action {
        BackupCommand::Request {
            backup_id,
            command_id,
            authority_generation,
        } => {
            let envelope = CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(next_uuid()),
                command_id: CommandId::from_uuid(command_id.unwrap_or_else(next_uuid)),
                authority_generation: authority_generation
                    .map(AuthorityGeneration::from_uuid)
                    .unwrap_or(client.hello().authority_generation),
                actor_ref: None,
                project_id: None,
                aggregate_id: backup_id.unwrap_or_else(next_uuid),
                expected_revision: Revision::INITIAL,
                command_type: String::from("RequestBackup"),
                payload: Map::new(),
            };
            let receipt = client.send_command(&envelope).await.map_err(|source| {
                CliError::BackupReceiptMissing {
                    backup_id: envelope.aggregate_id,
                    command_id: envelope.command_id,
                    authority_generation: envelope.authority_generation,
                    source: Box::new(source),
                }
            })?;
            Ok(json!({
                "authority_generation": envelope.authority_generation,
                "receipt": receipt,
            }))
        }
        BackupCommand::Show { backup_id } => {
            let payload = Map::from_iter([(String::from("backup_id"), json!(backup_id))]);
            let resp = query_simple(client, "GetBackupManifest", None, payload).await?;
            Ok(json!({"watermark": resp.watermark, "result": resp.result}))
        }
    }
}

async fn run_project_command(
    client: &mut UnleashClient,
    action: &ProjectCommand,
) -> Result<Value, CliError> {
    match action {
        ProjectCommand::List => {
            let resp = query_simple(client, "ListProjects", None, Map::new()).await?;
            Ok(json!({"watermark": resp.watermark, "result": resp.result}))
        }
        ProjectCommand::Show { project_id } => {
            let resp = query_simple(
                client,
                "GetProject",
                Some(ProjectId::from_uuid(*project_id)),
                Map::new(),
            )
            .await?;
            Ok(json!({"watermark": resp.watermark, "result": resp.result}))
        }
        ProjectCommand::Revise {
            project_id,
            configuration,
        } => {
            configuration
                .apply(client, ConfigurationTarget::Project(*project_id))
                .await
        }
        ProjectCommand::Create {
            name,
            project_id,
            weight,
            command_id,
        } => {
            let pid = ProjectId::from_uuid(project_id.unwrap_or_else(next_uuid));
            let cmd_id = CommandId::from_uuid(command_id.unwrap_or_else(next_uuid));
            let mut payload = Map::new();
            payload.insert(String::from("name"), Value::String(name.clone()));
            payload.insert(String::from("weight"), Value::from(*weight));
            let env = CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(next_uuid()),
                command_id: cmd_id,
                authority_generation: client.hello().authority_generation,
                actor_ref: None,
                project_id: Some(pid),
                aggregate_id: pid.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: String::from("CreateProject"),
                payload,
            };
            let receipt = client.send_command(&env).await?;
            Ok(serde_json::to_value(receipt)?)
        }
    }
}

#[expect(
    clippy::fn_params_excessive_bools,
    reason = "Drapeaux booléens issus directement des options CLI clap de `unleash tui`"
)]
async fn run_tui_command(
    socket_path: PathBuf,
    timeout: Duration,
    no_color: bool,
    ascii: bool,
    mouse: bool,
    linear: bool,
) -> Result<Value, CliError> {
    let mut caps = unleash_tui::TerminalCapabilities::detect_from_env();
    if no_color {
        caps.no_color = true;
    }
    if ascii {
        caps.ascii_only = true;
    }
    if mouse {
        caps.enable_mouse = true;
    }
    if linear {
        caps.linear_reader_mode = true;
    }
    let tui_cfg = ClientConfig::new(socket_path, ClientKind::Tui, env!("CARGO_PKG_VERSION"))
        .with_timeouts(timeout, timeout);
    unleash_tui::run_tui(Some(tui_cfg), caps).await?;
    Ok(json!({ "status": "exited" }))
}

async fn run_mission_command(
    client: &mut UnleashClient,
    action: &MissionCommand,
) -> Result<Value, CliError> {
    match action {
        MissionCommand::Assign {
            project_id,
            mission_id,
            completion_policy,
            state,
            command_id,
        } => {
            let pid = ProjectId::from_uuid(*project_id);
            let mid = mission_id.unwrap_or_else(next_uuid);
            let cmd_id = CommandId::from_uuid(command_id.unwrap_or_else(next_uuid));
            let mut payload = Map::new();
            payload.insert(
                String::from("completion_policy"),
                Value::String(completion_policy.clone()),
            );
            payload.insert(String::from("state"), Value::String(state.clone()));
            let env = CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(next_uuid()),
                command_id: cmd_id,
                authority_generation: client.hello().authority_generation,
                actor_ref: None,
                project_id: Some(pid),
                aggregate_id: mid,
                expected_revision: Revision::INITIAL,
                command_type: String::from("AssignMission"),
                payload,
            };
            let receipt = client.send_command(&env).await?;
            Ok(serde_json::to_value(receipt)?)
        }
        MissionCommand::Pause {
            mission_id,
            project_id,
            expected_revision,
            reason,
            command_id,
        } => {
            run_mission_transition(
                client,
                "PauseMission",
                *mission_id,
                *project_id,
                *expected_revision,
                reason.as_deref(),
                *command_id,
            )
            .await
        }
        MissionCommand::Resume {
            mission_id,
            project_id,
            expected_revision,
            reason,
            command_id,
        } => {
            run_mission_transition(
                client,
                "ResumeMission",
                *mission_id,
                *project_id,
                *expected_revision,
                reason.as_deref(),
                *command_id,
            )
            .await
        }
        MissionCommand::Cancel {
            mission_id,
            project_id,
            expected_revision,
            reason,
            command_id,
        } => {
            run_mission_transition(
                client,
                "CancelMission",
                *mission_id,
                *project_id,
                *expected_revision,
                reason.as_deref(),
                *command_id,
            )
            .await
        }
    }
}

async fn run_mission_transition(
    client: &mut UnleashClient,
    command_type: &str,
    mission_id: Uuid,
    project_id: Option<Uuid>,
    expected_revision: Option<u64>,
    reason: Option<&str>,
    command_id: Option<Uuid>,
) -> Result<Value, CliError> {
    let resolved_rev = match expected_revision {
        Some(r) => Revision::new(r),
        None => resolve_mission_revision(client, mission_id, project_id).await?,
    };
    let mut payload = Map::new();
    if let Some(r) = reason {
        payload.insert(String::from("reason"), Value::String(r.to_owned()));
    }
    let env = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(next_uuid()),
        command_id: CommandId::from_uuid(command_id.unwrap_or_else(next_uuid)),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: project_id.map(ProjectId::from_uuid),
        aggregate_id: mission_id,
        expected_revision: resolved_rev,
        command_type: command_type.to_owned(),
        payload,
    };
    let receipt = client.send_command(&env).await?;
    Ok(serde_json::to_value(receipt)?)
}

async fn resolve_mission_revision(
    client: &mut UnleashClient,
    mission_id: Uuid,
    project_id: Option<Uuid>,
) -> Result<Revision, CliError> {
    let (snapshot, _) = client
        .get_state_snapshot(
            RequestId::from_uuid(next_uuid()),
            project_id.map(ProjectId::from_uuid),
            Map::new(),
        )
        .await?;
    let needle = mission_id.to_string();
    let missions = snapshot
        .get("missions")
        .and_then(Value::as_array)
        .ok_or_else(|| CliError::InvalidArgument(String::from("Snapshot missions manquant")))?;
    for m in missions {
        if m.get("mission_id").and_then(Value::as_str) == Some(needle.as_str()) {
            let rev = m.get("revision").and_then(Value::as_u64).ok_or_else(|| {
                CliError::InvalidArgument(format!("Révision absente pour mission {needle}"))
            })?;
            return Ok(Revision::new(rev));
        }
    }
    Err(CliError::InvalidArgument(format!(
        "Mission {needle} introuvable dans le snapshot pour résoudre expected_revision"
    )))
}

async fn run_daemon_command(
    client: &mut UnleashClient,
    action: &DaemonCommand,
) -> Result<Value, CliError> {
    let DaemonCommand::Stop {
        expected_revision,
        reason,
        drain_timeout_ms,
        no_wait,
        command_id,
    } = action;

    let status_resp = query_simple(client, "GetDaemonStatus", None, Map::new()).await?;
    let daemon_rev = match expected_revision {
        Some(r) => *r,
        None => status_resp
            .result
            .get("revision")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                CliError::InvalidArgument(String::from("daemon_state.revision absente"))
            })?,
    };

    let auth = client.hello().authority_generation;
    let stream_id = client.hello().stream_id;
    let watermark_seq = status_resp
        .watermark
        .map_or(Sequence::new(0), |wm| wm.sequence);

    let status_mode = status_resp
        .result
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("ready");

    // Ouvrir l'abonnement AVANT StopDaemon afin d'observer DaemonStopped de façon déterministe
    // (hors mode `recovering`, qui n'autorise que `GetDaemonStatus` en lecture avant arrêt).
    let sub_reader: Option<EventStreamReader> = if *no_wait || status_mode == "recovering" {
        None
    } else {
        Some(
            client
                .subscribe_events(&SubscribeEventsRequest {
                    stream_id,
                    after_sequence: watermark_seq,
                    project_id: None,
                    aggregate_id: Some(auth.as_uuid()),
                    batch_limit: 32,
                })
                .await?,
        )
    };

    let mut payload = Map::new();
    if let Some(r) = reason {
        payload.insert(String::from("reason"), Value::String(r.clone()));
    }
    if let Some(ms) = drain_timeout_ms {
        payload.insert(String::from("drain_timeout_ms"), Value::from(*ms));
    }
    let env = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(next_uuid()),
        command_id: CommandId::from_uuid(command_id.unwrap_or_else(next_uuid)),
        authority_generation: auth,
        actor_ref: None,
        project_id: None,
        aggregate_id: auth.as_uuid(),
        expected_revision: Revision::new(daemon_rev),
        command_type: String::from("StopDaemon"),
        payload,
    };
    let receipt = client.send_command(&env).await?;

    let (stop_outcome, retained_services, unknown_services) = match sub_reader {
        Some(mut reader) => wait_for_daemon_stopped(&mut reader).await,
        None => (Value::Null, Vec::new(), Vec::new()),
    };

    Ok(json!({
        "receipt": receipt,
        "stop_outcome": stop_outcome,
        "retained_services": retained_services,
        "unknown_services": unknown_services,
    }))
}

async fn wait_for_daemon_stopped(
    reader: &mut EventStreamReader,
) -> (Value, Vec<Value>, Vec<Value>) {
    let mut stop_outcome = Value::Null;
    let mut retained_services = Vec::new();
    let mut unknown_services = Vec::new();

    while let Ok(Some(frame)) = reader.next_frame().await {
        let SubscribeEventsFrame::Events { events, .. } = frame else {
            continue;
        };
        for ev in events {
            if ev.event_type != "DaemonStopped" {
                continue;
            }
            stop_outcome = ev
                .payload
                .get("stop_outcome")
                .cloned()
                .unwrap_or(Value::Null);
            if let Some(arr) = ev
                .payload
                .get("retained_services")
                .and_then(Value::as_array)
            {
                retained_services.clone_from(arr);
            }
            if let Some(arr) = ev.payload.get("unknown_services").and_then(Value::as_array) {
                unknown_services.clone_from(arr);
            }
            return (stop_outcome, retained_services, unknown_services);
        }
    }

    (stop_outcome, retained_services, unknown_services)
}

async fn query_simple(
    client: &mut UnleashClient,
    query_type: &str,
    project_id: Option<ProjectId>,
    payload: Map<String, Value>,
) -> Result<unleash_protocol::QueryResponse, CliError> {
    let q = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(next_uuid()),
        query_type: query_type.to_owned(),
        project_id,
        payload,
    };
    client.query(&q).await.map_err(CliError::from)
}

/// Résout le chemin du socket daemon depuis `--socket`, `UNLEASH_SOCKET_PATH` ou le rendez-vous canonique.
///
/// # Errors
/// Retourne [`CliError::Platform`] si la résolution par défaut du rendez-vous échoue.
pub fn resolve_socket_path(explicit: Option<&Path>) -> Result<PathBuf, CliError> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    if let Some(env_val) = std::env::var_os("UNLEASH_SOCKET_PATH")
        && !env_val.is_empty()
    {
        return Ok(PathBuf::from(env_val));
    }
    Ok(canonical_rendezvous_dir()?.join(SOCKET_FILENAME))
}

fn next_uuid() -> Uuid {
    let nanos = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos()),
    )
    .unwrap_or(1);
    let pid = u64::from(std::process::id());
    let seq = UUID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let hi = nanos ^ pid.rotate_left(32);
    let mut bytes = [0u8; 16];
    bytes[0..8].copy_from_slice(&hi.to_be_bytes());
    bytes[8..16].copy_from_slice(&seq.to_be_bytes());
    uuid::Builder::from_random_bytes(bytes).into_uuid()
}

#[cfg(test)]
mod tests {
    #[test]
    fn t_v2_cli_conversation_command_accepts_exact_profile_and_policy() {
        use clap::Parser;
        assert!(
            super::Cli::try_parse_from([
                "unleash",
                "conversation",
                "send",
                "--project-id",
                "00000000-0000-4000-8000-000000000101",
                "--conversation-id",
                "00000000-0000-4000-8000-000000000102",
                "--expected-revision",
                "0",
                "--body",
                "Question",
                "--profile-id",
                "00000000-0000-4000-8000-000000000103",
                "--profile-version",
                "2",
                "--model-policy",
                "forbidden"
            ])
            .is_ok()
        );
    }

    use super::*;

    #[test]
    fn terminal_receipt_requires_project_and_result_reference_together() {
        let command = "00000000-0000-4000-8000-000000000001";
        let project = "00000000-0000-4000-8000-000000000002";
        let reference = "terminal-allocation:00000000-0000-4000-8000-000000000003";
        let args = ["unleash", "receipt", command];
        assert!(matches!(
            Cli::try_parse_from(args).unwrap().command,
            Commands::Receipt {
                project_id: None,
                result_ref: None,
                ..
            }
        ));
        assert!(Cli::try_parse_from(args.into_iter().chain(["--project-id", project])).is_err());
        assert!(Cli::try_parse_from(args.into_iter().chain(["--result-ref", reference])).is_err());
        let causal = Cli::try_parse_from(args.into_iter().chain([
            "--project-id",
            project,
            "--result-ref",
            reference,
        ]))
        .unwrap();
        assert!(matches!(
            causal.command,
            Commands::Receipt {
                command_id,
                project_id: Some(project_id),
                result_ref: Some(result_ref),
            } if command_id.to_string() == command
                && project_id.to_string() == project
                && result_ref == reference
        ));
    }

    #[test]
    fn backup_request_accepts_only_a_complete_retry_identity() {
        let request = ["unleash", "backup", "request"];
        assert!(Cli::try_parse_from(request).is_ok());

        let backup_id = "00000000-0000-4000-8000-000000000001";
        let command_id = "00000000-0000-4000-8000-000000000002";
        let authority_generation = "00000000-0000-4000-8000-000000000003";
        let with_ids =
            request
                .into_iter()
                .chain(["--backup-id", backup_id, "--command-id", command_id]);
        assert!(Cli::try_parse_from(with_ids.clone()).is_err());
        assert!(
            Cli::try_parse_from(with_ids.chain(["--authority-generation", authority_generation]))
                .is_ok()
        );
        assert!(Cli::try_parse_from(["unleash", "backup", "show", backup_id]).is_ok());
    }

    #[test]
    fn cli_parses_all_core_m0_commands_and_json_flag() {
        let parsed = Cli::try_parse_from([
            "unleash",
            "--socket",
            "/tmp/test-daemon.sock",
            "--json",
            "status",
        ])
        .expect("parse status");
        assert!(parsed.json);
        assert_eq!(parsed.socket, Some(PathBuf::from("/tmp/test-daemon.sock")));
        assert!(matches!(parsed.command, Commands::Status));

        let mid = "00000000-0000-4000-8000-000000000001";
        let pause = Cli::try_parse_from([
            "unleash",
            "mission",
            "pause",
            mid,
            "--expected-revision",
            "2",
            "--reason",
            "inspection",
        ])
        .expect("parse mission pause");
        assert!(matches!(
            pause.command,
            Commands::Mission {
                action: MissionCommand::Pause {
                    expected_revision: Some(2),
                    ..
                }
            }
        ));

        let stop = Cli::try_parse_from(["unleash", "--json", "daemon", "stop", "--no-wait"])
            .expect("parse daemon stop");
        assert!(matches!(
            stop.command,
            Commands::Daemon {
                action: DaemonCommand::Stop { no_wait: true, .. }
            }
        ));

        let tui = Cli::try_parse_from([
            "unleash",
            "--socket",
            "/tmp/test-daemon.sock",
            "tui",
            "--no-color",
            "--ascii",
            "--mouse",
            "--linear",
        ])
        .expect("parse tui");
        assert!(matches!(
            tui.command,
            Commands::Tui {
                no_color: true,
                ascii: true,
                mouse: true,
                linear: true,
            }
        ));
    }

    #[test]
    fn cli_parses_dam_connector_commands() {
        let dam_caps = Cli::try_parse_from([
            "unleash",
            "--json",
            "dam",
            "capabilities",
            "--bridge-dir",
            "/run/unleashd/dam-bridge",
        ])
        .expect("parse dam capabilities");
        assert!(matches!(
            dam_caps.command,
            Commands::Dam {
                action: dam::DamCommand::Capabilities(_),
            }
        ));

        let dam_exec = Cli::try_parse_from([
            "unleash",
            "--json",
            "dam",
            "execute-grant",
            "--ledger-file",
            "/tmp/dam-ledger.json",
            "--workspace-id",
            "00000000-0000-4000-8000-000000000010",
            "--grant-id",
            "00000000-0000-4000-8000-000000000011",
            "--run-id",
            "run-cli-test-1",
            "--tenant-id",
            "00000000-0000-4000-8000-000000000013",
            "--actor-iss",
            "https://sso.dev.k8s.home.arpa/realms/unleash",
            "--actor-sub",
            "unleash-operator",
            "--asset-id",
            "00000000-0000-4000-8000-000000000012",
            "--version-id",
            "00000000-0000-4000-8000-000000000014",
            "--operation",
            "propose-metadata",
            "--parameters-hash",
            "sha256:0000000000000000000000000000000000000000000000000000000000000000",
            "--idempotency-key",
            "idem-cli-test-1",
        ])
        .expect("parse dam execute-grant");
        assert!(matches!(
            dam_exec.command,
            Commands::Dam {
                action: dam::DamCommand::ExecuteGrant(_),
            }
        ));
    }

    #[tokio::test]
    async fn run_cli_tui_refuses_non_tty_cleanly() {
        if !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
            let parsed = Cli::try_parse_from([
                "unleash",
                "--socket",
                "/tmp/nonexistent-unleash.sock",
                "tui",
                "--no-color",
            ])
            .expect("parse tui");
            let err = Box::pin(run_cli(&parsed))
                .await
                .expect_err("`unleash tui` doit refuser un terminal non-TTY");
            assert!(matches!(
                err,
                CliError::Tui(unleash_tui::TerminalLifecycleError::NotATty)
            ));
        }
    }

    #[test]
    fn explicit_socket_precedes_env_and_generated_uuids_are_distinct() {
        let p =
            resolve_socket_path(Some(Path::new("/tmp/explicit.sock"))).expect("socket explicite");
        assert_eq!(p, PathBuf::from("/tmp/explicit.sock"));
        let a = next_uuid();
        let b = next_uuid();
        assert_ne!(a, b);
    }
}
