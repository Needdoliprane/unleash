// SPDX-License-Identifier: Apache-2.0
//! Typage strict des erreurs du pipeline de mise à jour (`Q-16`, `ADR-14`).

use std::path::PathBuf;

use crate::manifest::ReleaseChannel;

/// Erreur typée d'une opération de vérification, téléchargement, échange ou retour arrière.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// Le manifeste de release ou son format JSON strict est invalide.
    #[error("manifeste de mise à jour invalide : {0}")]
    InvalidManifest(String),

    /// Une clé publique de confiance Ed25519 est mal formée.
    #[error("clé publique Ed25519 invalide : {0}")]
    InvalidPublicKey(String),

    /// La canonicalisation RFC 8785 du manifeste a échoué.
    #[error("échec de canonicalisation RFC 8785 : {0}")]
    CanonicalizationFailed(String),

    /// L'identifiant de clé de la signature ne figure pas dans le trousseau de confiance.
    #[error("clé de signature inconnue : {key_id}")]
    UnknownKeyId {
        /// Identifiant de clé inconnu.
        key_id: String,
    },

    /// La signature détachée n'est pas un base64 Ed25519 valide de 64 octets.
    #[error("encodage de signature Ed25519 invalide : {0}")]
    InvalidSignatureEncoding(String),

    /// La signature cryptographique Ed25519 est invalide pour la charge canonique.
    #[error("signature Ed25519 invalide")]
    InvalidSignature,

    /// Une rétrogradation vers une version inférieure est refusée.
    #[error("rétrogradation refusée : version courante {current}, candidate {candidate}")]
    DowngradeRejected {
        /// Version actuellement installée.
        current: semver::Version,
        /// Version candidate refusée.
        candidate: semver::Version,
    },

    /// La réinstallation de la version identique est refusée par défaut.
    #[error("réinstallation silencieuse refusée pour la version {version}")]
    SameVersionRejected {
        /// Version déjà installée.
        version: semver::Version,
    },

    /// Une pré-release est refusée sur le canal stable.
    #[error("pré-release {version} refusée sur le canal stable")]
    PrereleaseRejectedOnStable {
        /// Version pré-release refusée.
        version: semver::Version,
    },

    /// Le canal du manifeste ne respecte pas le canal autorisé.
    #[error("canal incompatible : attendu {expected}, reçu {actual}")]
    ChannelMismatch {
        /// Canal autorisé par la politique.
        expected: ReleaseChannel,
        /// Canal déclaré dans le manifeste.
        actual: ReleaseChannel,
    },

    /// La version installée est antérieure à la version minimale compatible requise.
    #[error("version courante {current} inférieure au minimum compatible {min_compatible}")]
    BelowMinCompatibleVersion {
        /// Version installée.
        current: semver::Version,
        /// Version minimale compatible du manifeste.
        min_compatible: semver::Version,
    },

    /// La cible plateforme du manifeste diffère de la plateforme courante.
    #[error("plateforme incompatible : attendue {expected}, reçue {actual}")]
    PlatformMismatch {
        /// Plateforme attendue.
        expected: String,
        /// Plateforme déclarée dans le manifeste.
        actual: String,
    },

    /// Une URL non HTTPS (hors loopback explicite) ou mal formée a été refusée.
    #[error("URL de téléchargement refusée (HTTPS requis) : {0}")]
    InsecureUrlRejected(String),

    /// La configuration de téléchargement borné est invalide.
    #[error("configuration de téléchargement invalide : {0}")]
    InvalidDownloadConfig(String),

    /// Le serveur a répondu par un code HTTP d'échec.
    #[error("échec HTTP lors du téléchargement : statut {status}")]
    HttpStatus {
        /// Statut HTTP observé.
        status: u16,
    },

    /// Le téléchargement dépasse la borne maximale configurée.
    #[error("téléchargement borné dépassé : {observed_bytes} octets > max {max_bytes}")]
    DownloadTooLarge {
        /// Nombre d'octets annoncés ou déjà reçus.
        observed_bytes: u64,
        /// Plafond maximal autorisé.
        max_bytes: u64,
    },

    /// La taille reçue diffère de la taille déclarée dans le manifeste.
    #[error("taille inattendue : attendue {expected_bytes} octets, observée {actual_bytes}")]
    SizeMismatch {
        /// Taille attendue selon le manifeste.
        expected_bytes: u64,
        /// Taille réellement observée.
        actual_bytes: u64,
    },

    /// L'empreinte SHA-256 observée diffère de l'empreinte attendue.
    #[error("empreinte SHA-256 invalide : attendue {expected_sha256}, observée {actual_sha256}")]
    ChecksumMismatch {
        /// Empreinte attendue.
        expected_sha256: String,
        /// Empreinte calculée.
        actual_sha256: String,
    },

    /// Erreur de transport ou délai dépassé pendant le téléchargement.
    #[error("erreur de transport lors du téléchargement : {0}")]
    Transport(String),

    /// Le chemin cible à remplacer est introuvable.
    #[error("cible introuvable : {0}")]
    TargetNotFound(PathBuf),

    /// Le chemin cible ou de staging est invalide.
    #[error("chemin cible invalide : {0}")]
    InvalidTargetPath(String),

    /// Une ou plusieurs sauvegardes de rollback orphelines existent déjà avant l'échange.
    #[error("sauvegarde de rollback orpheline détectée ; réconciliation requise")]
    OrphanRollbackPresent {
        /// Chemins des sauvegardes orphelines détectées.
        backup_paths: Vec<PathBuf>,
    },

    /// La vérification post-échange a échoué et le retour arrière atomique a restauré la cible.
    #[error("vérification post-échange échouée ({reason}) ; retour arrière atomique réussi")]
    PostSwapVerificationFailedRolledBack {
        /// Raison de l'échec de vérification post-échange.
        reason: String,
    },

    /// La vérification post-échange a échoué ET le retour arrière atomique a également échoué.
    #[error(
        "échec critique : vérification post-échange échouée ({verification_reason}) et retour arrière impossible ({rollback_error}) ; sauvegarde conservée sous {backup_path}"
    )]
    PostSwapRollbackFailed {
        /// Raison initiale de l'échec post-échange.
        verification_reason: String,
        /// Raison de l'échec du retour arrière.
        rollback_error: String,
        /// Emplacement de la sauvegarde conservée.
        backup_path: PathBuf,
    },

    /// Erreur d'entrée/sortie disque lors de la mise en cache ou de l'échange.
    #[error("erreur I/O ({operation}) : {source}")]
    Io {
        /// Opération système ayant échoué.
        operation: &'static str,
        /// Erreur système sous-jacente.
        #[source]
        source: std::io::Error,
    },
}

impl UpdateError {
    /// Indique si l'erreur correspond à un échec post-échange proprement restauré.
    pub const fn is_rolled_back(&self) -> bool {
        matches!(self, Self::PostSwapVerificationFailedRolledBack { .. })
    }

    /// Indique si l'erreur correspond à un échec critique où le retour arrière a aussi échoué.
    pub const fn is_critical_rollback_failure(&self) -> bool {
        matches!(self, Self::PostSwapRollbackFailed { .. })
    }
}
