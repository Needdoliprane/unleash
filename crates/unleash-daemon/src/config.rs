// SPDX-License-Identifier: Apache-2.0
//! Configuration du daemon Unleash et points d'injection déterministes pour les tests.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use unleash_browser::LocalInventorySearchPaths;
use unleash_domain::{ClockPort, IdGeneratorPort};
use unleash_protocol::CommandEnvelope;
use unleash_store::{
    CutpointObserver, DEFAULT_WRITER_QUEUE_CAPACITY, DiskSpaceProbe, MonotonicClockPort,
    SqliteBuildPolicy, StorageFaultInjector,
};

use crate::auth::{AuthVerifierPort, PeerUidAuthVerifier};
use crate::executors::{ExecutorDrainPort, RendezvousExecutorController};
use crate::recovery::RecoveryGate;
use crate::terminal_host_launcher::{PackagedTerminalHostLauncher, TerminalHostLauncher};

/// Action déclenchée juste après le commit durable d'une commande et avant l'envoi de la réponse IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostCommitAction {
    /// Poursuit normalement l'envoi du reçu sur le socket.
    Continue,
    /// Ferme immédiatement la connexion sans envoyer le reçu (`T-F001-005`).
    DropConnection,
}

/// Hook injectable après commit pour tester la perte de transport après commit (`T-F001-005`).
pub trait PostCommitHook: Send + Sync {
    /// Évalue l'action à exécuter après commit de `envelope`.
    fn after_commit(&self, envelope: &CommandEnvelope) -> PostCommitAction;
}

/// Surcharges optionnelles passées à `StoreConfig` (tests et qualification).
#[derive(Clone, Default)]
pub struct StoreOverrides {
    /// Politique de qualification `SQLite` (`source_id`).
    pub build_policy: Option<SqliteBuildPolicy>,
    /// Capacité de la file du writer (`8` par défaut).
    pub writer_queue_capacity: Option<usize>,
    /// Horloge UTC injectée.
    pub clock: Option<Arc<dyn ClockPort>>,
    /// Horloge monotone injectée.
    pub monotonic_clock: Option<Arc<dyn MonotonicClockPort>>,
    /// Générateur d'identifiants injecté.
    pub id_generator: Option<Arc<dyn IdGeneratorPort>>,
    /// Observateur de cutpoints injecté.
    pub cutpoints: Option<Arc<dyn CutpointObserver>>,
    /// Injecteur de pannes de stockage.
    pub fault_injector: Option<Arc<dyn StorageFaultInjector>>,
    /// Sonde d'espace disque injectée.
    pub disk_space_probe: Option<Arc<dyn DiskSpaceProbe>>,
    /// Répertoire explicite des sauvegardes (permet de stocker `backups/` hors `emptyDir`, `AUD-UNL-003`).
    pub backups_dir: Option<PathBuf>,
    /// Plafond optionnel du nombre de sauvegardes manuelles conservées (`CLD-077`).
    pub manual_backup_max_count: Option<usize>,
    /// Plafond optionnel du volume cumulé (octets) des sauvegardes manuelles (`CLD-077`).
    pub manual_backup_max_total_bytes: Option<u64>,
    /// Active/désactive la purge FIFO bornée des anciennes sauvegardes manuelles (`CLD-077`).
    pub manual_backup_auto_prune: Option<bool>,
}

impl std::fmt::Debug for StoreOverrides {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreOverrides")
            .field("build_policy", &self.build_policy)
            .field("writer_queue_capacity", &self.writer_queue_capacity)
            .finish_non_exhaustive()
    }
}

/// Moteur de stockage d'autorité demandé au démarrage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageBackend {
    /// Stockage local `SQLite` par défaut.
    Sqlite,
    /// Stockage distant `MySQL`, indisponible tant que l'adaptateur manque.
    MySql,
}

/// Versions locales disponibles pour le compilateur de workflow, l'évaluateur de contrat et le
/// catalogue de validateurs (`REQ-ROLE-005`). Aucun repli implicite vers `latest` n'est permis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionVersionsAvailability {
    /// Versions disponibles de `workflow-compiler`.
    pub compiler_versions: BTreeSet<u64>,
    /// Versions disponibles de `contract-evaluator`.
    pub evaluator_versions: BTreeSet<u64>,
    /// Versions disponibles de `validator-catalog`.
    pub validator_catalog_versions: BTreeSet<u64>,
}

impl Default for ExecutionVersionsAvailability {
    fn default() -> Self {
        Self {
            compiler_versions: BTreeSet::from([1, 2]),
            evaluator_versions: BTreeSet::from([1, 2]),
            validator_catalog_versions: BTreeSet::from([1, 2]),
        }
    }
}

impl ExecutionVersionsAvailability {
    /// Vérifie sans repli vers une version plus récente que le triplet épinglé est disponible.
    ///
    /// # Errors
    /// Retourne [`unleash_store::StoreError::EvidenceUnavailable`] lorsqu'une version épinglée
    /// du compilateur, de l'évaluateur ou du catalogue de validateurs est indisponible.
    pub fn validate_pinned(
        &self,
        versions: &unleash_harness::contract::ExecutionVersionsPin,
    ) -> Result<unleash_harness::contract::ValidatorCatalogVersion, unleash_store::StoreError> {
        if versions.compiler.id != "workflow-compiler"
            || !self.compiler_versions.contains(&versions.compiler.version)
        {
            return Err(unleash_store::StoreError::EvidenceUnavailable(format!(
                "compilateur épinglé {}@{} indisponible (aucun repli vers latest)",
                versions.compiler.id, versions.compiler.version
            )));
        }
        if versions.evaluator.id != "contract-evaluator"
            || !self
                .evaluator_versions
                .contains(&versions.evaluator.version)
        {
            return Err(unleash_store::StoreError::EvidenceUnavailable(format!(
                "évaluateur de contrat épinglé {}@{} indisponible (aucun repli vers latest)",
                versions.evaluator.id, versions.evaluator.version
            )));
        }
        if versions.validator_catalog.id != "validator-catalog"
            || !self
                .validator_catalog_versions
                .contains(&versions.validator_catalog.version)
        {
            return Err(unleash_store::StoreError::EvidenceUnavailable(format!(
                "catalogue de validateurs épinglé {}@{} indisponible (aucun repli vers latest)",
                versions.validator_catalog.id, versions.validator_catalog.version
            )));
        }
        unleash_harness::contract::ValidatorCatalogVersion::from_u64(
            versions.validator_catalog.version,
        )
        .map_err(|err| unleash_store::StoreError::EvidenceUnavailable(err.to_string()))
    }
}

/// Configuration complète d'une instance [`crate::UnleashDaemon`].
#[derive(Clone)]
pub struct DaemonConfig {
    /// Racine de données explicite (défaut : `PlatformPaths::resolve()?.data_dir`).
    pub data_root: Option<PathBuf>,
    /// Répertoire de rendez-vous explicite, créateur (tests et isolement). Par défaut, le
    /// rendez-vous canonique de l'UID effectif, préparé par `prepare_canonical_rendezvous_dir()` :
    /// sous Linux, sa racine runtime doit préexister, sinon le démarrage échoue avant toute création.
    pub rendezvous_dir: Option<PathBuf>,
    /// Moteur choisi par l'appelant avant l'ouverture de l'autorité.
    pub storage_backend: StorageBackend,
    /// Racine runtime du rendez-vous canonique par défaut, sans `rendezvous_dir` explicite.
    /// Réservé aux tests et à l'isolation : ni la ligne de commande ni l'environnement ne la fixent.
    /// Absente : la racine runtime de l'OS pour l'UID effectif (`/run/user/<uid>` sous Linux), qui
    /// doit préexister et être privée, sinon le démarrage échoue avant toute création (`REQ-CORE-001`).
    pub runtime_root: Option<PathBuf>,
    /// Version du consommateur outbox (`dead_letter` rearm).
    pub consumer_version: String,
    /// Nombre maximal de connexions IPC simultanées.
    pub max_connections: usize,
    /// Nombre maximal de mutations en vol simultanées côté serveur IPC.
    pub max_in_flight_mutations: usize,
    /// Capacité de la file bornée de chaque abonné `SubscribeEvents`.
    pub subscriber_queue_capacity: usize,
    /// Délai maximal d'écriture d'une trame vers un abonné lent.
    pub subscriber_write_timeout: Duration,
    /// Délai maximal accordé au drainage des exécuteurs lors de l'arrêt.
    pub shutdown_drain_timeout: Duration,
    /// Si vrai, un démarrage sur la même racine rejoint l'instance active via `Hello`.
    pub attach_if_running: bool,
    /// Surcharges de stockage (horloge, cutpoints, politique `SQLite`).
    pub store_overrides: StoreOverrides,
    /// Contrôleur des exécuteurs persistants et du drainage.
    pub executor_controller: Arc<dyn ExecutorDrainPort>,
    /// Binaire du paquet choisi par le bootstrap de confiance pour les skills Rust natifs.
    pub invocation_worker_executable: Option<PathBuf>,
    /// Trusted Rust launch port, invoked only after the durable effect permit.
    /// It has no IPC or environment-controlled selection path.
    pub terminal_host_launcher: Arc<dyn TerminalHostLauncher>,
    /// Vérificateur d'authentification des pairs.
    pub auth_verifier: Arc<dyn AuthVerifierPort>,
    /// Barrière optionnelle de test pour observer le mode `recovering`.
    pub recovery_gate: Option<Arc<RecoveryGate>>,
    /// Hook optionnel post-commit pour tester la coupure réseau après commit.
    pub post_commit_hook: Option<Arc<dyn PostCommitHook>>,
    /// Chemins passifs d'inventaire des runtimes navigateur pour `GetHealth`.
    pub browser_search_paths: Option<LocalInventorySearchPaths>,
    /// Racines TLS (DER) qui remplacent la validation de la plateforme pour les sondes distantes.
    /// Réservé aux tests et à l'isolation : ni la ligne de commande ni l'environnement ne la
    /// fixent. Le produit valide les fournisseurs distants avec le magasin de la plateforme.
    pub provider_fixture_tls_roots: Vec<Vec<u8>>,
    /// Coffre des secrets fournisseurs ; le courtier seul le résout, au dispatch autorisé.
    /// Le défaut refuse tout accès tant qu'un coffre OS n'est pas qualifié (`REQ-SEC-003`).
    pub provider_keyring: Arc<dyn unleash_platform::KeyringPort>,
    /// Configuration runtime des connecteurs documentaires (`OAuth` `PKCE`, Notion, sonde MCP).
    pub connector_runtime: Arc<crate::connector_runtime::ConnectorRuntimeConfig>,
    /// Autorise `http://` sur loopback explicite pour l'adaptateur AI-Guard
    /// (tests d'intégration locaux uniquement ; défaut `false`, HTTPS exigé sinon).
    pub allow_loopback_http_guard: bool,
    /// Endpoint AI-Guard épinglé en `guard_required` pour toute la vie du processus
    /// (`unleashd --pinned-guard-endpoint`, posé par `unleash worker persistent-ui`) : toute autre
    /// configuration Guard est refusée à la mutation et à l'autorisation. Défaut `None`.
    pub pinned_guard_endpoint: Option<String>,
    /// Répertoire mTLS monté en lecture seule (`tls.crt`, `tls.key`, `ca.crt` optionnel) épinglé
    /// au démarrage (`unleashd --pinned-guard-mtls-dir`, posé par `unleash worker persistent-ui`)
    /// pour authentifier l'adaptateur `GuardTransport::HttpsMtls` sans stocker de clé dans `SQLite`.
    pub pinned_guard_mtls_dir: Option<PathBuf>,
    /// Secrets canaris additionnels à expurger des journaux terminal et à transmettre via `canaries.secret` (`SEC-001`).
    pub terminal_canary_secrets: Vec<unleash_platform::keyring::SecretString>,
    /// Versions locales disponibles de compilateur, d'évaluateur et de catalogue (`REQ-ROLE-005`).
    pub supported_execution_versions: ExecutionVersionsAvailability,
    /// `RestoreBackup` activable sur cette racine (défaut `true`). `unleashd` le désactive sous
    /// `--persist-sync-dir` : la base restaurée sous `restored/<cid>` n'y serait ni publiée ni
    /// adoptée, et la source figée en `read_only_recovery` serait réhydratée à chaque pod.
    pub restore_activation_supported: bool,
}

impl std::fmt::Debug for DaemonConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonConfig")
            .field("data_root", &self.data_root)
            .field("rendezvous_dir", &self.rendezvous_dir)
            .field("consumer_version", &self.consumer_version)
            .field("max_connections", &self.max_connections)
            .field("max_in_flight_mutations", &self.max_in_flight_mutations)
            .field("subscriber_queue_capacity", &self.subscriber_queue_capacity)
            .finish_non_exhaustive()
    }
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            data_root: None,
            rendezvous_dir: None,
            storage_backend: StorageBackend::Sqlite,
            runtime_root: None,
            consumer_version: env!("CARGO_PKG_VERSION").to_owned(),
            max_connections: 64,
            max_in_flight_mutations: DEFAULT_WRITER_QUEUE_CAPACITY * 2,
            subscriber_queue_capacity: 32,
            subscriber_write_timeout: Duration::from_secs(2),
            shutdown_drain_timeout: Duration::from_secs(5),
            attach_if_running: false,
            store_overrides: StoreOverrides::default(),
            executor_controller: Arc::new(RendezvousExecutorController),
            invocation_worker_executable: None,
            terminal_host_launcher: Arc::new(PackagedTerminalHostLauncher),
            auth_verifier: Arc::new(PeerUidAuthVerifier),
            recovery_gate: None,
            post_commit_hook: None,
            browser_search_paths: None,
            provider_fixture_tls_roots: Vec::new(),
            provider_keyring: Arc::new(unleash_platform::UnavailableOsKeyring::new(
                "Coffre fournisseur du daemon non qualifié",
            )),
            connector_runtime: Arc::new(crate::connector_runtime::ConnectorRuntimeConfig::default()),
            allow_loopback_http_guard: false,
            pinned_guard_endpoint: None,
            pinned_guard_mtls_dir: None,
            terminal_canary_secrets: Vec::new(),
            supported_execution_versions: ExecutionVersionsAvailability::default(),
            restore_activation_supported: true,
        }
    }
}
