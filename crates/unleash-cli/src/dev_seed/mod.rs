// SPDX-License-Identifier: Apache-2.0
//! `unleash dev seed` : repose le jeu de données de développement sur une racine désignée.
//!
//! ADR-23 — avant la V1, aucune migration : les données de développement sont jetables et
//! reposées par les opérations publiques du daemon. L'outil admet une racine explicite, y lance
//! un daemon éphémère, lui soumet le plan déterministe de [`dataset`] puis l'arrête par
//! `StopDaemon`. Il n'ouvre jamais la base `SQLite` et ne décide d'aucune transition métier :
//! hors recréation `--reset` (extérieure au daemon) et gardes ci-dessous, tout vient de lui.
//!
//! ## Sécurités
//! - La décision sur une racine se prend sans effet : chemin relatif ou non canonique, dossier
//!   de conception, racine d'un dépôt, emplacements de la plateforme et base d'un autre plan
//!   sont refusés avant qu'aucun fichier soit créé ; `--reset` ne vide qu'une racine marquée par
//!   l'outil ou déjà base Unleash, jamais un répertoire étranger.
//! - Un daemon en cours sur le répertoire de rendez-vous visé écarte toute destruction et tout
//!   amorçage : l'outil refuse sans rien toucher et ne le tue pas.
//! - Le daemon éphémère appartient à la CLI : erreur, panique ou signal reçu par la seule CLI,
//!   il est arrêté ou tué avant que le processus sorte.
//! - Un rejeu rend les reçus enregistrés des mêmes `command_id`, sans effet ; une base posée par
//!   un autre plan est refusée plutôt que rejouée en silence.
//!
//! ## Jalons du contrat
//! Le jeu couvre projets, missions portées, profils moteurs locaux, politiques de sécurité,
//! brouillon et validation de workflow, version publiée, run opérationnel préparé (état
//! `prepared`, prêt à démarrer) et politique de modèle.

mod daemon;
pub mod dataset;
mod fixture;
mod guard;
mod plan;
mod root;
mod signals;

use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Args;
use serde_json::{Value, json};
use thiserror::Error;
use unleash_client::ClientError;
use unleash_domain::{CommandId, RequestId};
use unleash_platform::{PlatformError, PlatformPaths, canonical_rendezvous_dir};

use crate::{CliError, next_uuid};

/// Arguments de `unleash dev seed`.
#[derive(Debug, Args)]
pub struct DevSeedArgs {
    /// Racine de données de développement : absente, vide, déjà amorcée, ou recréée par --reset.
    #[arg(long)]
    pub data_root: PathBuf,

    /// Recrée la base : détruit le contenu de la racine désignée avant l'amorçage.
    #[arg(long)]
    pub reset: bool,

    /// Binaire `unleashd` (défaut : à côté du binaire `unleash` courant).
    #[arg(long)]
    pub daemon_bin: Option<PathBuf>,

    /// Répertoire de rendez-vous privé du daemon éphémère.
    ///
    /// Par défaut le daemon prend le rendez-vous canonique de l'UID et devient celui de
    /// l'utilisateur le temps de l'amorçage. Sous Linux, sans racine runtime `/run/user/<uid>`
    /// privée, ce répertoire (`0700`) est requis.
    #[arg(long)]
    pub rendezvous_dir: Option<PathBuf>,
}

/// Erreurs de l'amorçage d'une base de développement.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DevSeedError {
    /// Racine refusée : rien n'a été lancé ni modifié.
    #[error("Racine de développement refusée ({path}) ; {reason}")]
    RootRefused {
        /// Racine désignée.
        path: String,
        /// Motif du refus.
        reason: String,
    },

    /// Dépôt Git de fixture locale.
    #[error("Dépôt Git de fixture : {0}")]
    Fixture(String),

    /// Daemon éphémère : lancement, mise en service ou arrêt.
    #[error("Daemon d'amorçage : {0}")]
    Daemon(String),

    /// Jeu de données qui quitte la forme d'un DTO du protocole : le contrat a changé.
    #[error("Jeu de données incohérent avec le protocole : {0}")]
    Dataset(String),

    /// Lecture publique refusée ou interrompue.
    #[error("Lecture {operation} : {source}")]
    Read {
        /// Opération de lecture du catalogue.
        operation: &'static str,
        /// Erreur du client IPC.
        source: Box<ClientError>,
    },

    /// Commande d'amorçage refusée ou interrompue par le daemon.
    #[error("Amorçage « {step} » ({operation}, commande {command_id}) : {source}")]
    Step {
        /// Pas du plan.
        step: &'static str,
        /// Opération du catalogue.
        operation: &'static str,
        /// Identité stable de la commande, à inspecter par `unleash receipt`.
        command_id: CommandId,
        /// Erreur du client IPC.
        source: Box<ClientError>,
    },

    /// Erreur du client IPC.
    #[error("Erreur client IPC : {0}")]
    Client(#[from] ClientError),

    /// Signal reçu par la seule CLI : le daemon possédé a été arrêté avant de sortir.
    #[error("Amorçage interrompu par {0} ; le daemon possédé a été arrêté avant de sortir")]
    Interrupted(&'static str),

    /// Chemin ou fichier refusé par la plateforme locale.
    #[error(transparent)]
    Platform(#[from] PlatformError),

    /// Erreur d'entrée-sortie locale.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl DevSeedError {
    /// Erreur distante transportée : son code, son motif et sa classe de reprise rejoignent la
    /// sortie d'erreur structurée.
    #[must_use]
    pub fn client_error(&self) -> Option<&ClientError> {
        match self {
            Self::Client(source) => Some(source),
            Self::Read { source, .. } | Self::Step { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

/// Amorce la racine désignée et rend le compte rendu de l'opération.
///
/// # Errors
/// Racine refusée, daemon en cours sur le rendez-vous visé, signal reçu par la CLI, dépôt de
/// fixture impossible, daemon éphémère non mis en service ou mal arrêté, commande refusée par le
/// daemon, ou lecture publique interrompue.
pub async fn run(args: &DevSeedArgs, timeout: Duration) -> Result<Value, CliError> {
    // Les signaux reçus par la seule CLI sont pris en compte avant tout lancement.
    let mut interrupts = signals::Interrupts::install()?;
    let root = tokio::select! {
        result = prepare(args) => result?,
        signal = interrupts.reason() => return Err(DevSeedError::Interrupted(signal).into()),
    };
    let daemon_bin = args
        .daemon_bin
        .clone()
        .map_or_else(daemon::sibling_daemon, Ok)?;
    // Le daemon précède la fixture locale : tout ce qui suit se fait avec lui, et tout chemin
    // de sortie l'arrête — erreur, signal, panique.
    let mut session =
        daemon::SeedDaemon::start(&daemon_bin, &root, args.rendezvous_dir.as_deref(), timeout)
            .await?;
    let seeded = tokio::select! {
        result = seed(&mut session, &root) => result,
        signal = interrupts.reason() => Err(DevSeedError::Interrupted(signal)),
    };
    let stopped = session.stop(timeout).await;
    let seeded = seeded?;
    stopped?;
    Ok(build_report(&root, &seeded.outcome, &seeded.fixture))
}

/// Pose le jeu et le dépôt de fixture sur un daemon déjà démarré et connecté (tests et
/// qualification sans capture des signaux du processus).
///
/// # Errors
/// Dépôt de fixture impossible, commande refusée par le daemon, ou lecture publique interrompue.
pub async fn seed_connected(
    client: &mut unleash_client::UnleashClient,
    root: &Path,
) -> Result<Value, CliError> {
    let owned_root = root.to_path_buf();
    let canonical_root =
        blocking(move || Ok(std::fs::canonicalize(&owned_root).unwrap_or(owned_root))).await?;
    let seeded = seed_with_client(client, &canonical_root).await?;
    Ok(build_report(
        &canonical_root,
        &seeded.outcome,
        &seeded.fixture,
    ))
}

fn build_report(root: &Path, outcome: &Outcome, fixture: &fixture::Fixture) -> Value {
    let mode = if outcome.replayed.is_empty() {
        "seeded"
    } else if outcome.applied.is_empty() {
        "replayed"
    } else {
        "resumed"
    };
    json!({
        "dataset": dataset::ID,
        "data_root": root,
        "mode": mode,
        "applied": outcome.applied,
        "replayed": outcome.replayed,
        "steps": outcome.steps,
        "fixture": {
            "repository": fixture.repository,
            "commit": fixture.commit,
        },
    })
}

/// Ce que le daemon a posé : les reçus du plan et la fixture locale.
struct Seeded {
    outcome: Outcome,
    fixture: fixture::Fixture,
}

#[derive(Default)]
struct Outcome {
    steps: Vec<Value>,
    applied: Vec<&'static str>,
    replayed: Vec<&'static str>,
}

/// Pose la fixture locale sur la racine, puis soumet le plan au daemon.
///
/// # Errors
/// Dépôt de fixture impossible, commande refusée par le daemon, ou lecture publique interrompue.
async fn seed(session: &mut daemon::SeedDaemon, root: &Path) -> Result<Seeded, DevSeedError> {
    seed_with_client(session.client(), root).await
}

async fn seed_with_client(
    client: &mut unleash_client::UnleashClient,
    root: &Path,
) -> Result<Seeded, DevSeedError> {
    let fixture_root = root.to_path_buf();
    let fixture = blocking(move || fixture::ensure(&fixture_root)).await?;
    let outcome = apply(client, root).await?;
    Ok(Seeded { outcome, fixture })
}

/// Examine la racine sans rien toucher, écarte tout daemon en cours sur le rendez-vous visé,
/// puis la pose (création ou recréation), la rend canonique et la marque du plan courant.
///
/// # Errors
/// Racine refusée, daemon en cours, ou erreur d'entrée-sortie.
async fn prepare(args: &DevSeedArgs) -> Result<PathBuf, DevSeedError> {
    let rendezvous = rendezvous_dir(args.rendezvous_dir.as_deref())?;
    let plan = plan::plan_digest()?;
    let platform = blocking(|| PlatformPaths::resolve().map_err(DevSeedError::Platform)).await?;
    let examined = args.data_root.clone();
    let reset = args.reset;
    let decision = blocking(move || root::examine(&examined, reset, &platform, &plan)).await?;
    // Aucun daemon ne doit répondre sur le rendez-vous visé : sans quoi rien n'est détruit ni
    // amorcé (ADR-23).
    if let Some(occupant) = guard::occupant(&rendezvous).await? {
        return Err(guard::refusal(&args.data_root, &rendezvous, &occupant));
    }
    let data_root = args.data_root.clone();
    let root = blocking(move || root::settle(&data_root, decision)).await?;
    // La racine est marquée du plan courant avant tout lancement : un amorçage interrompu se
    // reprend, et une base d'un autre plan n'est jamais rejouée en silence.
    let claimed = root.clone();
    blocking(move || root::write_marker(&claimed, &plan)).await?;
    Ok(root)
}

/// Répertoire de rendez-vous visé par l'amorçage : l'argument explicite, sinon celui que le
/// daemon prend par défaut.
fn rendezvous_dir(explicit: Option<&Path>) -> Result<PathBuf, DevSeedError> {
    explicit.map_or_else(
        || canonical_rendezvous_dir().map_err(DevSeedError::Platform),
        |path| Ok(path.to_path_buf()),
    )
}

/// Soumet le plan au daemon ; un pas déjà enregistré rend son reçu, sans effet. La politique de
/// modèle vient en dernier : elle référence les profils que le daemon vient de configurer.
async fn apply(
    client: &mut unleash_client::UnleashClient,
    root: &Path,
) -> Result<Outcome, DevSeedError> {
    let context = plan::Context::new(client.hello().authority_generation, root);
    let mut outcome = Outcome::default();
    for step in plan::core(&context)? {
        submit(client, &step, &mut outcome).await?;
    }
    let policy = plan::model_policy(client, &context).await?;
    submit(client, &policy, &mut outcome).await?;
    Ok(outcome)
}

async fn submit(
    client: &mut unleash_client::UnleashClient,
    step: &plan::Step,
    outcome: &mut Outcome,
) -> Result<(), DevSeedError> {
    let envelope = &step.envelope;
    let recorded = match client
        .get_command_receipt(RequestId::from_uuid(next_uuid()), envelope.command_id)
        .await
    {
        Ok(inspection) => Some(inspection.receipt.receipt_id),
        Err(ClientError::Remote(_)) => None,
        Err(source) => return Err(refused(step, source)),
    };
    let receipt = client
        .send_command(envelope)
        .await
        .map_err(|source| refused(step, source))?;
    if recorded.is_some_and(|recorded| recorded != receipt.receipt_id) {
        return Err(DevSeedError::Dataset(format!(
            "le pas « {} » a rendu un autre reçu que celui enregistré",
            step.name
        )));
    }
    if recorded.is_some() {
        outcome.replayed.push(step.name);
    } else {
        outcome.applied.push(step.name);
    }
    outcome.steps.push(json!({
        "step": step.name,
        "operation": step.operation.as_str(),
        "command_id": envelope.command_id,
        "receipt_id": receipt.receipt_id,
        "state": receipt.state,
        "new_revision": receipt.new_revision,
        "result_ref": receipt.result_ref,
    }));
    Ok(())
}

fn refused(step: &plan::Step, source: ClientError) -> DevSeedError {
    DevSeedError::Step {
        step: step.name,
        operation: step.operation.as_str(),
        command_id: step.envelope.command_id,
        source: Box::new(source),
    }
}

async fn blocking<T, F>(work: F) -> Result<T, DevSeedError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, DevSeedError> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(error) => Err(DevSeedError::Daemon(format!(
            "tâche locale interrompue : {error}"
        ))),
    }
}
