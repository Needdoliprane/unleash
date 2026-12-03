// SPDX-License-Identifier: Apache-2.0
//! Erreurs typées du bootstrap worker AIFM (`ADR-24`).

use std::io;

use thiserror::Error;
use unleash_client::ClientError;
use unleash_platform::PlatformError;

/// Erreur structurée et expurgée retournée par le pipeline de bootstrap worker AIFM.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum BootstrapError {
    /// Configuration locale invalide, origine non autorisée ou format interdit.
    #[error("Configuration bootstrap AIFM invalide : {reason}")]
    ConfigValidation {
        /// Motif fermé de validation (sans aucun secret).
        reason: String,
    },

    /// Espace disque libre insuffisant sur la racine de données locale du daemon.
    #[error(
        "Espace libre insuffisant sur '{path}' : {available_bytes} octets disponibles, \
         {required_bytes} requis"
    )]
    InsufficientStorage {
        /// Chemin vérifié.
        path: String,
        /// Espace disponible mesuré en octets.
        available_bytes: u64,
        /// Seuil minimal exigé en octets.
        required_bytes: u64,
    },

    /// Racine de données locale indisponible, non inscriptible ou non qualifiée pour `SQLite`.
    #[error("Racine de données locale inutilisable '{path}' : {reason}")]
    DataRootUnavailable {
        /// Chemin concerné.
        path: String,
        /// Détail d'indisponibilité ou de refus.
        reason: String,
    },

    /// Configuration `TLS`/`mTLS` invalide (CA serveur ou identité client illisible/rejetée).
    #[error("Configuration TLS/mTLS bootstrap invalide : {reason}")]
    TlsConfiguration {
        /// Détail sans matériel secret.
        reason: String,
    },

    /// Erreur de la couche plateforme locale (ex. garde `.claude/`, rendez-vous `0700`/`0600`).
    #[error("Erreur plateforme : {0}")]
    Platform(#[from] PlatformError),

    /// Erreur IPC lors des échanges avec `unleashd`.
    #[error("Erreur IPC unleashd : {0}")]
    Client(#[from] ClientError),

    /// Erreur réseau, timeout ou perte de réponse HTTP `mTLS` vers AIFM.
    #[error("Échec transport HTTP ({operation}) : {reason}")]
    HttpTransport {
        /// Nom fermé de l'opération HTTP (`fetch`, `acknowledge`, `acknowledgement`).
        operation: &'static str,
        /// Indique si la requête a expiré ou perdu sa réponse après envoi possible.
        timed_out: bool,
        /// Détail réseau expurgé.
        reason: String,
    },

    /// Refus explicite HTTP par AIFM (`400`, `403`, `404`, `405`, `413`, `415`).
    #[error("Rejet AIFM HTTP {status} ({code})")]
    AifmRejected {
        /// Statut HTTP observé.
        status: u16,
        /// Code d'erreur stable AIFM ou code de repli.
        code: String,
        /// Drapeau `retryable` retourné par le serveur.
        retryable: bool,
        /// Délai éventuel indiqué par `Retry-After` (secondes).
        retry_after_secs: Option<u64>,
    },

    /// Conflit durable retourné par AIFM (`409 ACKNOWLEDGEMENT_CONFLICT`).
    #[error("Conflit d'acquittement AIFM HTTP {status} ({code}) : {reason}")]
    AifmConflict {
        /// Statut HTTP (`409`).
        status: u16,
        /// Code stable (`ACKNOWLEDGEMENT_CONFLICT`).
        code: String,
        /// Contexte du conflit sans fuite d'autre tenant/mission.
        reason: String,
    },

    /// Indisponibilité persistante du service AIFM (`503`) ou dépassement d'échéance.
    #[error("Service AIFM indisponible après {attempts} tentative(s) : {reason}")]
    AifmUnavailable {
        /// Nombre total de tentatives effectuées.
        attempts: u32,
        /// Dernier statut HTTP reçu si disponible.
        last_status: Option<u16>,
        /// Dernier code d'erreur structuré si présent.
        code: Option<String>,
        /// Détail du dernier blocage ou échéance.
        reason: String,
    },

    /// Violation d'intégrité cryptographique, de schéma fermé ou de concordance avec `unleashd`.
    #[error("Violation d'intégrité ou de concordance bootstrap : {reason}")]
    IntegrityViolation {
        /// Détail exact de la vérification échouée.
        reason: String,
    },

    /// Commande `unleashd` refusée métierment (`Blocked` ou `Rejected`).
    #[error("Commande daemon '{operation}' refusée : {detail}")]
    DaemonCommandRejected {
        /// Nom de la commande IPC.
        operation: &'static str,
        /// État ou référence du reçu.
        detail: String,
    },

    /// Échec ou divergence d'état sur le fichier de reprise `0600`.
    #[error("État de reprise bootstrap invalide '{path}' : {reason}")]
    StatePersistence {
        /// Chemin du fichier d'état.
        path: String,
        /// Raison du refus.
        reason: String,
    },

    /// État de réclamation, exécution ou revue incertain interdisant toute réémission implicite (`ADR-24`).
    #[error("État incertain ({stage}) : {reason}")]
    UncertainStartState {
        /// Étape engagée au moment de l'interruption ou du refus (`claiming`, `starting`, `finished`, `reviewing`, `submitting`).
        stage: String,
        /// Motif interdisant tout redémarrage implicite sans réconciliation externe.
        reason: String,
    },

    /// Erreur I/O locale bornée lors du chargement d'un fichier de configuration ou de preuve.
    #[error("Erreur I/O lors de {operation} sur '{path}' : {source}")]
    Io {
        /// Opération locale ayant échoué.
        operation: &'static str,
        /// Chemin concerné.
        path: String,
        /// Erreur I/O source.
        #[source]
        source: io::Error,
    },
}
