// SPDX-License-Identifier: Apache-2.0
//! Amorçage d'une base de développement (ADR-23).
//!
//! Avant la V1, aucune migration : les données de développement sont jetables et reposées par
//! les opérations publiques du daemon. Ce module porte le jeu de données [`dataset`], les
//! arguments et les erreurs de l'outil qui le repose.

pub mod dataset;

use std::path::PathBuf;

use clap::Args;
use thiserror::Error;
use unleash_client::ClientError;
use unleash_domain::CommandId;
use unleash_platform::PlatformError;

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

    /// Répertoire de rendez-vous privé du daemon éphémère (isolation des tests).
    ///
    /// Par défaut le daemon prend le rendez-vous canonique de l'UID : le verrou d'autorité
    /// refuse alors tout autre daemon de l'utilisateur pendant l'amorçage.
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

    /// Chemin ou fichier refusé par la plateforme locale.
    #[error(transparent)]
    Platform(#[from] PlatformError),

    /// Erreur d'entrée-sortie locale.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
