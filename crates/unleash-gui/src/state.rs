// SPDX-License-Identifier: Apache-2.0
//! État de présentation et adaptateur IPC de l'hôte Tauri `unleash-gui`.
//!
//! `GuiAppState` délègue l'ensemble des opérations de présentation, de corrélation IPC et
//! d'abonnement `SubscribeEvents` au cœur agnostique [`PresentationCore`] de `unleash-gui-core`,
//! et n'ajoute que les ponts natifs desktop (trousseau OS / invite secrète et mise à jour signée).

use std::sync::Arc;

use tauri::ipc::Channel;
use unleash_client::{ClientConfig, CommandCorrelationQueue};
pub use unleash_gui_core::current_unix_ms_nonneg;
pub use unleash_gui_core::{
    EventStreamSink, GuiStreamNotification, PresentationCore, StreamLimits,
};
use unleash_platform::KeyringPort;
use unleash_platform::keyring::OsNativeKeyring;
use unleash_protocol::{CommandReceipt, EventCursor, OperationName, QueryResponse};

use crate::commands::{GuiCommandInput, GuiQueryInput, GuiSubscribeInput};
use crate::errors::GuiError;
use crate::secret_bridge::{
    NativeSecretReader, PlatformSecretPromptReader, SecretImportSessionRegistry,
};
use crate::update_bridge::GuiUpdaterPolicy;

const MAX_CONCURRENT_EVENT_STREAMS: usize = 16;
const DESKTOP_STREAM_SESSION_KEY: &str = "tauri-desktop";

/// Adaptateur [`EventStreamSink`] reliant le cœur de présentation [`PresentationCore`] à un
/// [`tauri::ipc::Channel`] de la fenêtre desktop.
struct TauriChannelSink(Channel<GuiStreamNotification>);

impl EventStreamSink for TauriChannelSink {
    fn send(&self, notification: GuiStreamNotification) -> Result<(), String> {
        self.0.send(notification).map_err(|err| err.to_string())
    }
}

/// État partagé de l'hôte Tauri `unleash-gui` (présentation et adaptateur IPC uniquement).
pub struct GuiAppState {
    core: PresentationCore,
    secret_reader: Arc<dyn NativeSecretReader>,
    secret_keyring: Arc<dyn KeyringPort>,
    secret_prompt_lock: Arc<std::sync::Mutex<()>>,
    secret_import_sessions: Arc<std::sync::Mutex<SecretImportSessionRegistry>>,
    updater_policy: Option<GuiUpdaterPolicy>,
}

impl core::fmt::Debug for GuiAppState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("GuiAppState")
            .field("core", &self.core)
            .field("secret_reader", &"[REDACTED_NATIVE_READER]")
            .field("secret_keyring", &"[REDACTED_KEYRING]")
            .field("updater_configured", &self.updater_policy.is_some())
            .finish_non_exhaustive()
    }
}

impl Drop for GuiAppState {
    fn drop(&mut self) {
        self.core.stop_all_streams();
    }
}

impl GuiAppState {
    /// Crée un état de présentation vierge avec ou sans configuration IPC daemon initiale.
    #[must_use]
    pub fn new(client_config: Option<ClientConfig>) -> Self {
        Self::with_correlation_queue(client_config, CommandCorrelationQueue::in_memory())
    }

    /// Crée un état de présentation avec une file de corrélation persistable injectée.
    #[must_use]
    pub fn with_correlation_queue(
        client_config: Option<ClientConfig>,
        correlation_queue: CommandCorrelationQueue,
    ) -> Self {
        Self {
            core: PresentationCore::new(
                client_config,
                correlation_queue,
                StreamLimits::new(MAX_CONCURRENT_EVENT_STREAMS, MAX_CONCURRENT_EVENT_STREAMS),
            ),
            secret_reader: Arc::new(PlatformSecretPromptReader::default()),
            secret_keyring: OsNativeKeyring::detect_default(),
            secret_prompt_lock: Arc::new(std::sync::Mutex::new(())),
            secret_import_sessions: Arc::new(std::sync::Mutex::new(
                SecretImportSessionRegistry::default(),
            )),
            updater_policy: GuiUpdaterPolicy::from_compile_time_env(),
        }
    }

    /// Retourne une référence au cœur de présentation agnostique [`PresentationCore`].
    #[must_use]
    pub const fn presentation_core(&self) -> &PresentationCore {
        &self.core
    }

    /// Remplace le lecteur natif de secrets (utilisé par les tests d'intégration `BeginSecretImport`).
    #[must_use]
    pub fn with_secret_reader(mut self, reader: Arc<dyn NativeSecretReader>) -> Self {
        self.secret_reader = reader;
        self
    }

    /// Injecte le backend [`KeyringPort`] utilisé pour persister réellement les secrets importés.
    #[must_use]
    pub fn with_secret_keyring(mut self, keyring: Arc<dyn KeyringPort>) -> Self {
        self.secret_keyring = keyring;
        self
    }

    /// Épingle la politique hôte de mise à jour [`GuiUpdaterPolicy`] (`ADR-14`, `Q-16`, `EXT-DIST`).
    #[must_use]
    pub fn with_updater_policy(mut self, policy: GuiUpdaterPolicy) -> Self {
        self.updater_policy = Some(policy);
        self
    }

    /// Retourne le lecteur natif de secrets actif pour l'hôte desktop.
    #[must_use]
    pub fn secret_reader(&self) -> Arc<dyn NativeSecretReader> {
        Arc::clone(&self.secret_reader)
    }

    /// Retourne le coffre [`KeyringPort`] actif pour la persistance des secrets importés.
    #[must_use]
    pub fn secret_keyring(&self) -> Arc<dyn KeyringPort> {
        Arc::clone(&self.secret_keyring)
    }

    /// Retourne le verrou sérialisant les captures natives concurrentes sur le terminal/dialogue.
    #[must_use]
    pub fn secret_prompt_lock(&self) -> Arc<std::sync::Mutex<()>> {
        Arc::clone(&self.secret_prompt_lock)
    }

    pub(crate) fn secret_import_sessions(
        &self,
    ) -> Arc<std::sync::Mutex<SecretImportSessionRegistry>> {
        Arc::clone(&self.secret_import_sessions)
    }

    /// Lie explicitement un `import_session_id` (issu de `BeginSecretImport`) à son `secret_ref_id`
    /// et à un `purpose` attendu afin d'empêcher tout détournement ou réattribution côté `WebView`.
    ///
    /// # Errors
    /// Retourne [`GuiError::InvalidInput`] si un identifiant est invalide, si la capacité est atteinte
    /// ou si l'appel contredit une liaison existante.
    pub fn register_secret_import_binding(
        &self,
        import_session_id: impl AsRef<str>,
        secret_ref_id: impl AsRef<str>,
    ) -> Result<(), GuiError> {
        let mut guard = self
            .secret_import_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.register_binding(import_session_id.as_ref(), secret_ref_id.as_ref())
    }

    /// Lie explicitement un `import_session_id` à `secret_ref_id` et `expected_purpose`.
    ///
    /// # Errors
    /// Retourne [`GuiError::InvalidInput`] si un champ est invalide ou contredit une liaison existante.
    pub fn register_secret_import_session(
        &self,
        import_session_id: impl AsRef<str>,
        secret_ref_id: impl AsRef<str>,
        expected_purpose: impl AsRef<str>,
    ) -> Result<(), GuiError> {
        let mut guard = self
            .secret_import_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.register_begin_session(
            import_session_id.as_ref(),
            secret_ref_id.as_ref(),
            expected_purpose.as_ref(),
        )
    }

    /// Retourne la politique hôte de mise à jour épinglée si configurée (`None` = *fail-closed*).
    #[must_use]
    pub fn updater_policy(&self) -> Option<&GuiUpdaterPolicy> {
        self.updater_policy.as_ref()
    }

    /// Configure (ou remplace) la configuration IPC du daemon cible.
    pub async fn set_client_config(&self, config: ClientConfig) {
        self.core.set_client_config(config).await;
    }

    /// Exécute une opération de lecture du catalogue exposée à la GUI via `unleash-client`.
    ///
    /// # Sûreté à l'annulation
    /// Lecture pure sans effet durable côté daemon.
    ///
    /// # Errors
    /// Retourne [`GuiError`] si l'opération est interdite, invalide ou si le client IPC échoue.
    pub async fn execute_query(
        &self,
        op: OperationName,
        input: GuiQueryInput,
    ) -> Result<QueryResponse, GuiError> {
        self.core
            .execute_query(op, input)
            .await
            .map_err(GuiError::from)
    }

    /// Soumet une commande mutante exposée via la file de corrélation de `unleash-client`.
    ///
    /// L'identité `actor_ref` est toujours laissée à `None` afin que le daemon l'extraie du pair OS.
    ///
    /// # Sûreté à l'annulation
    /// En cas d'interruption après enregistrement dans `correlation_queue`, `command_id` et
    /// `authority_generation` restent épinglés pour réconciliation.
    ///
    /// # Errors
    /// Retourne [`GuiError`] en cas de rejet de frontière, de lignée obsolète ou d'issue inconnue IPC.
    pub async fn submit_command(
        &self,
        op: OperationName,
        input: GuiCommandInput,
    ) -> Result<CommandReceipt, GuiError> {
        let (receipt, begin_import_meta) = self
            .core
            .submit_command(op, input)
            .await
            .map_err(GuiError::from)?;
        if let Some(meta) = begin_import_meta {
            self.register_begin_import_session(&meta.session_id, &meta.target_ref, meta.purpose)?;
        }
        Ok(receipt)
    }

    fn register_begin_import_session(
        &self,
        session_id: &str,
        target_ref: &str,
        purpose_opt: Option<String>,
    ) -> Result<(), GuiError> {
        let purpose = purpose_opt.ok_or_else(|| GuiError::InvalidInput {
            detail: String::from("BeginSecretImport : purpose manquant dans la charge utile"),
        })?;
        let mut reg = self
            .secret_import_sessions
            .lock()
            .map_err(|_| GuiError::SecretImport {
                detail: String::from("Registre des sessions d'import secrètes corrompu"),
            })?;
        reg.register_begin_session(session_id, target_ref, &purpose)
    }

    /// Synchronise un snapshot initial + watermark puis lance une tâche continue consommant
    /// le flux `SubscribeEvents` (y compris resynchronisations `ResyncRequired`) vers le
    /// [`tauri::ipc::Channel`] jusqu'à fermeture du canal ou déconnexion.
    ///
    /// Plusieurs abonnements simultanés restent actifs indépendamment jusqu'à fermeture de leur
    /// canal ou déconnexion, et toutes les tâches sont annulées lors du [`Drop`] de [`GuiAppState`].
    ///
    /// # Sûreté à l'annulation
    /// Chaque tâche spawnée est bornée à `MAX_CONCURRENT_EVENT_STREAMS` et annulée automatiquement
    /// lors du [`Drop`] de [`GuiAppState`] ou d'un appel à [`Self::set_client_config`].
    ///
    /// # Errors
    /// Retourne [`GuiError`] si le plafond d'abonnements simultanés est atteint, si la connexion IPC
    /// ou l'envoi initial sur le canal Tauri échoue.
    pub async fn subscribe_events(
        &self,
        input: GuiSubscribeInput,
        channel: Channel<GuiStreamNotification>,
    ) -> Result<EventCursor, GuiError> {
        let sink: Arc<dyn EventStreamSink> = Arc::new(TauriChannelSink(channel));
        let (cursor, lease) = self
            .core
            .subscribe_events_with_sink(DESKTOP_STREAM_SESSION_KEY, input, None, sink)
            .await
            .map_err(GuiError::from)?;
        let _ = lease.detach();
        Ok(cursor)
    }
}
