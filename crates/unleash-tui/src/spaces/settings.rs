// SPDX-License-Identifier: Apache-2.0
//! Espace `Settings` (`PAR-SETTINGS-01..05`, `PAR-LOCAL-01`, `ADR-28`) : profils fournisseurs
//! locaux, auto-hébergés CA/mTLS et cloud natifs (20 presets `ProviderKind` incluant Google
//! Gemini, Vertex AI, MLX, vLLM, `SGLang`, TGI, `LiteLLM`, `OpenRouter`, Mistral, Ollama,
//! LM Studio, llama.cpp, `RamaLama`, `LocalAI`, Jan, compatibles et relais AIFM), politiques de
//! modèles, connecteurs (`Google Drive`, `OneDrive` via `OAuth PKCE`, `Notion` via jeton interne
//! `SecretRef`), santé `AI-Guard` (`ReadGuardHealth`), politique d'isolation (`ReadPolicySummary`),
//! réglages (`ReadSettings`) et flux masqué `BeginSecretImport` ne stockant ni n'affichant JAMAIS
//! aucun octet de secret.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use serde_json::{Map, Value, json};
use unleash_domain::{AuthorityGeneration, CommandId, ProjectId, Revision};
use unleash_protocol::OperationName;
use uuid::Uuid;

use crate::backend::BackendUpdate;
use crate::sanitize::sanitize_single_line;
use crate::secret_vault::{OS_KEYRING_SERVICE, RedactedSecretBuffer, SecretVaultBackend};
use crate::spaces::command_form::CommandFormState;
use crate::spaces::theme::{
    ConfirmStep, PendingConfirmation, SelectableList, SpaceLoadState, TrackedMutation,
    ascii_fold_opt, draw_hints_bar, draw_selectable_list, draw_space_header_bar, draw_text_panel,
    format_ipc_error, request_query, resolve_aggregate_id, restore_selection_by_id,
    split_space_frame, split_wide_columns, step_confirmation, step_list_vim_navigation,
};
use crate::spaces::{KeyFlow, Transport};
use crate::state::{ConnectionBanner, InputMode, TuiState};

/// Panneau actif dans `Settings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsPane {
    /// Profils fournisseurs (`LM Studio`/`Ollama`/`llama.cpp`/cloud) et politiques de modèles.
    #[default]
    ProvidersAndModels,
    /// Connecteurs (`Google Drive`, `OneDrive`, `Notion`), état `OAuth PKCE`, portées et provenance.
    ConnectorsOAuth,
    /// Santé `AI-Guard` (`ReadGuardHealth`) et mode d'isolation (`ReadPolicySummary`).
    GuardAndIsolation,
    /// Coffre de secrets (`BeginSecretImport`), limites `5/50`, rétention et réglages daemon.
    SecretsAndRecovery,
}

impl SettingsPane {
    const fn next(self) -> Self {
        match self {
            Self::ProvidersAndModels => Self::ConnectorsOAuth,
            Self::ConnectorsOAuth => Self::GuardAndIsolation,
            Self::GuardAndIsolation => Self::SecretsAndRecovery,
            Self::SecretsAndRecovery => Self::ProvidersAndModels,
        }
    }

    const fn prev(self) -> Self {
        match self {
            Self::ProvidersAndModels => Self::SecretsAndRecovery,
            Self::ConnectorsOAuth => Self::ProvidersAndModels,
            Self::GuardAndIsolation => Self::ConnectorsOAuth,
            Self::SecretsAndRecovery => Self::GuardAndIsolation,
        }
    }
}

/// Mode d'isolation effectif lu depuis `ReadPolicySummary` (`Q-05`, `security-boundaries.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationMode {
    /// Mode standard : non confiné pour le code lancé sous le même `UID`.
    Standard,
    /// Mode strict avec isolation renforcée vérifiée.
    Strict,
}

impl IsolationMode {
    /// Libellé normatif explicite.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Standard => "standard (attention : non confiné sous même UID)",
            Self::Strict => "strict (isolation renforcée active)",
        }
    }
}

/// Profil fournisseur projeté depuis `ListProviderProfiles` / `GetProviderProfile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProfileView {
    /// Identifiant du profil.
    pub profile_id: String,
    /// Version active du profil.
    pub profile_version: u64,
    /// Référence versionnée (`prof:2`).
    pub profile_version_ref: String,
    /// Type de fournisseur exact retourné (`lmstudio`, `ollama`, `openai`, ...).
    pub provider_kind: String,
    /// Identifiant du modèle déclaré.
    pub model: String,
    /// Qualification réelle (`untested`, `validated`, `failed`, ...).
    pub qualification: String,
    /// Dialecte détaillé (renseigné uniquement par `GetProviderProfile`).
    pub dialect: Option<String>,
    /// Politique de modèle éventuelle (jamais fabriquée).
    pub model_policy: Option<String>,
    /// Localité canonique déclarée, jamais inférée du fournisseur ou de son adresse.
    pub data_locality: Option<String>,
    /// Placement vérifié éventuel.
    pub placement: Option<String>,
    /// Santé passive observée éventuelle.
    pub health: Option<String>,
    /// Résultat de la dernière sonde connue sur cette version.
    pub latest_probe_outcome: Option<ProviderProbeOutcomeView>,
    /// Référence opaque `SecretRef` éventuelle.
    pub secret_ref: Option<String>,
    /// Révision d'agrégat.
    pub revision: Revision,
}

/// Lecture de la dernière sonde, avec ses références d'observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProbeOutcomeView {
    probe_id: Option<String>,
    phase: Option<String>,
    state: Option<String>,
    outcome: String,
    reason: Option<String>,
    observed_at_ms: Option<i64>,
    models: Option<Vec<String>>,
}

impl ProviderProbeOutcomeView {
    fn summary(&self, ascii: bool) -> String {
        let outcome = match self.outcome.as_str() {
            "succeeded" => "Sonde réussie",
            "refused" => "Sonde refusée",
            "pending" => "Sonde en cours",
            "unknown" => "Résultat inconnu",
            "failed" => "Sonde en échec",
            other => other,
        };
        let phase = match self.phase.as_deref() {
            Some("validate_config") => "Configuration",
            Some("connect") => "Connexion",
            Some("inventory") => "Inventaire",
            Some("generation_probe") => "Génération",
            Some(other) => other,
            None => "Phase non fournie",
        };
        let sep = if ascii { "|" } else { "·" };
        ascii_fold_opt(ascii, &format!("{outcome} {sep} {phase}"))
    }

    fn lines(&self, ascii: bool, technical: bool) -> Vec<Line<'static>> {
        let mut lines = vec![Line::from(self.summary(ascii))];
        if let Some(reason) = &self.reason {
            lines.push(Line::from(probe_reason_label(reason, ascii)));
        }
        if let Some(models) = &self.models {
            let text = if models.is_empty() {
                ascii_fold_opt(ascii, "Aucun modèle détecté.")
            } else {
                let label = ascii_fold_opt(ascii, "Modèles détectés");
                format!("{label} : {}", models.join(", "))
            };
            lines.push(Line::from(text));
        }
        if technical {
            let state_label = ascii_fold_opt(ascii, "État");
            let phase = self.phase.as_deref().unwrap_or("?");
            let state = self.state.as_deref().unwrap_or("?");
            lines.push(Line::from(format!(
                "Phase : {phase} | Issue : {} | {state_label} : {state}",
                self.outcome
            )));
            if let Some(id) = &self.probe_id {
                lines.push(Line::from(format!("Identifiant de sonde : {id}")));
            }
            if let Some(reason) = &self.reason {
                lines.push(Line::from(format!("Motif technique : {reason}")));
            }
            if let Some(time) = self.observed_at_ms {
                let label = ascii_fold_opt(ascii, "Horodatage observé");
                lines.push(Line::from(format!("{label} : {time} ms Unix")));
            }
        }
        lines
    }
}

fn probe_reason_label(reason: &str, ascii: bool) -> String {
    let label = match reason {
        "inference_locality_unknown" => "Localité non attestée.",
        "provider_probe_queue_deadline_expired" => "Délai dépassé avant exécution.",
        "deadline_expired" => "Délai de la sonde dépassé.",
        "provider_probe_deadline_expired" => "Délai de réponse dépassé.",
        "provider_probe_cancelled" => "La sonde a été arrêtée.",
        "model_calls_forbidden" => "La politique interdit les appels de modèle.",
        "provider_probe_mandate_expired" => "L’autorisation de cette sonde a expiré.",
        "daemon_draining" => "Arrêt du daemon en cours.",
        "pre_dispatch_aborted" => "Sonde interrompue avant l’envoi.",
        "policy_changed" => "Politique modifiée avant l’envoi.",
        "authorization_denied" => "La sonde n’est pas autorisée.",
        "provider_probe_preparing" => "Préparation de la sonde.",
        "provider_probe_transport_unqualified" => "Transport non qualifié.",
        "provider_authentication_refused" => "Authentification refusée par le fournisseur (401).",
        "provider_access_refused" => "Accès refusé par le fournisseur (403).",
        "provider_model_unavailable" => "Modèle introuvable ou indisponible sur le serveur (404).",
        "provider_request_rejected" => "Requête rejetée par le fournisseur (400/422).",
        "provider_rate_limited" | "provider_rate_limited_unmapped" => {
            "Quota ou limite de débit fournisseur dépassé (429)."
        }
        "remote_probe_outcome_unknown" => "Issue distante inconnue : réconciliation requise.",
        "tls_ca_untrusted" | "tls_handshake_failed" => {
            "Échec TLS : vérifier le certificat CA privé ou mTLS."
        }
        "provider_oom" | "out_of_memory" => {
            "Mémoire GPU/RAM saturée (OOM) : réduire la concurrence ou la taille du modèle."
        }
        other => return other.to_owned(),
    };
    ascii_fold_opt(ascii, label)
}

/// Métadonnées complémentaires ADR-28 d'un profil fournisseur (jamais d'octet secret).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProviderProfileExtras {
    /// Endpoint configuré si renvoyé par le daemon.
    pub endpoint: Option<String>,
    /// Concurrence maximale configurée (`limits.max_inflight`).
    pub max_inflight: Option<u64>,
    /// Présence d'un bundle CA PEM privé (`tls.ca_cert_file`).
    pub tls_ca_configured: bool,
    /// Présence d'une paire mTLS client (`tls.client_cert_file` + `tls.client_key_file`).
    pub tls_mtls_configured: bool,
    /// Capacités déclarées du profil (jamais confondues avec des preuves de probe).
    pub declared_capabilities: Vec<String>,
}

/// Compte connecteur (`Google Drive`, `OneDrive`, `Notion`) (`PAR-SETTINGS-02`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorView {
    /// Identifiant du compte.
    pub account_id: String,
    /// Fournisseur (`google_drive`, `onedrive`, `notion`).
    pub provider: String,
    /// Mécanisme (`oauth_pkce` pour Drive/OneDrive, `internal_token_secret_ref` pour Notion V1).
    pub auth_mode: String,
    /// État du flux (`idle`, `user_action_required`, `connected`, `refused`, `expired`, `cancelled`).
    pub flow_state: String,
    /// Portées autorisées.
    pub scopes: Vec<String>,
    /// Dernière provenance / synchronisation observée.
    pub changes_summary: String,
    /// Révision.
    pub revision: Revision,
}

/// Métadonnées complémentaires d'un connecteur conservées séparément de `ConnectorView`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConnectorExtras {
    /// Profil client OAuth / token canonique (`ovpt_official`, `bring_your_own`, `internal_token`).
    pub client_profile: Option<String>,
    /// Référence profil client lorsque `client_profile == bring_your_own`.
    pub profile_ref: Option<String>,
    /// Référence opaque `SecretRef` associée si présente.
    pub secret_ref_id: Option<String>,
}

/// État `AI-Guard` projeté par `ReadGuardHealth` (`PAR-SETTINGS-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardHealthProjection {
    /// Statut réel (`non lu (ReadGuardHealth)`, `non configuré`, `unknown`, `healthy`, `degraded`, `unavailable`).
    pub status: String,
    /// Mode de garde (`broker_only`, `guard_optional`, `guard_required`).
    pub guard_mode: Option<String>,
    /// Profil de mapping (`none_accepted`, `unverified`, ...).
    pub guard_mapping_profile: Option<String>,
    /// Capacités annoncées par la dernière sonde.
    pub capabilities: Vec<String>,
    /// Garanties présentes.
    pub present_guarantees: Vec<String>,
    /// Garanties manquantes.
    pub missing_guarantees: Vec<String>,
    /// Approbations en attente (`action_id`).
    pub pending_approvals: usize,
}

impl Default for GuardHealthProjection {
    fn default() -> Self {
        Self {
            status: String::from("non lu (ReadGuardHealth)"),
            guard_mode: None,
            guard_mapping_profile: None,
            capabilities: Vec::new(),
            present_guarantees: Vec::new(),
            missing_guarantees: Vec::new(),
            pending_approvals: 0,
        }
    }
}

/// État du flux masqué `BeginSecretImport` : stocke UNIQUEMENT métadonnées et compteur de
/// caractères saisis — JAMAIS aucun octet de secret en clair dans l'état TUI (`REQ-CLI-012`) !
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretImportPrompt {
    /// Namespace de destination (`provider`, `connector`, `guard`).
    pub namespace: String,
    /// Finalité (`api_key`, `integration_token`, `oauth_refresh_token`).
    pub purpose: String,
    /// Catégorie fonctionnelle (`bearer_token`, `internal_token`, `oauth2_refresh`).
    pub secret_kind: String,
    /// Nature de la cible (`provider_profile`, `connector_account`, `guard_config`).
    pub target_kind: String,
    /// Cible opaque (`provider_id`, `account_id`, `default`).
    pub target_id: String,
    /// Nombre de glyphes saisis pour affichage masqué (`*`) uniquement ; zéro octet conservé.
    pub masked_len: usize,
}

/// Métadonnée opaque d'une référence `SecretRef` (sans valeur secrète).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretRefMetadata {
    /// Référence opaque.
    pub ref_id: String,
    /// Namespace / cible.
    pub scope: String,
    /// Statut (`configured`, `revoked_local`, `missing`).
    pub status: String,
}

/// Configuration complète du pool d'exécution lue par `ReadSettings` (`Q-15`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionPoolView {
    /// Mode de réserve contrôle (`soft` ou `hard`).
    pub control_reserve_mode: String,
    /// Unités réservées pour le contrôle.
    pub control_reserved_units: u64,
    /// Plafond de rafale contrôle.
    pub control_burst_limit: u64,
    /// Délai d'escalade checkpoint en secondes.
    pub checkpoint_escalation_s: u64,
    /// Poids projet.
    pub project_weight: u64,
}

impl Default for ExecutionPoolView {
    fn default() -> Self {
        Self {
            control_reserve_mode: String::from("soft"),
            control_reserved_units: 1,
            control_burst_limit: 2,
            checkpoint_escalation_s: 60,
            project_weight: 1,
        }
    }
}

/// Contexte éphémère d'une session d'import secret en attente du reçu `BeginSecretImport` (`TUI-010`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSecretImport {
    /// Identifiant de la commande `BeginSecretImport`.
    pub command_id: CommandId,
    /// Namespace cible (`provider`, `connector`, `guard`).
    pub namespace: String,
    /// Type de cible (`provider_profile`, `connector_account`, `guard_config`).
    pub target_kind: String,
    /// Identifiant de cible.
    pub target_id: String,
    /// Projet éventuel.
    pub project_id: Option<ProjectId>,
}

/// Portée attendue pour corréler une réponse `ReadPolicySummary` / `ReadSettings` avec la
/// sélection projet active (`Q19`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsScopeExpectation {
    /// Lecture scopée au projet actif au moment de l'émission.
    SelectedProject(Option<ProjectId>),
    /// Lecture explicite hors changement de projet (ex. rafraîchissement post-`SetSettings`).
    Explicit,
    ChatUserFallback(Option<ProjectId>),
}

/// État complet de l'espace `Settings` (`Providers`, `Connectors`, `AI-Guard`, `Isolation`, `Secrets`).
#[derive(Debug)]
pub struct SettingsState {
    /// État de projection.
    pub load_state: SpaceLoadState,
    /// Panneau focalisé.
    pub pane: SettingsPane,
    /// Profils fournisseurs.
    pub providers: Vec<ProviderProfileView>,
    /// Métadonnées complémentaires ADR-28 (endpoint, TLS CA/mTLS, `max_inflight`, capacités) par `profile_id`.
    pub provider_extras: BTreeMap<String, ProviderProfileExtras>,
    /// Portée explicitement choisie pour les profils (utilisateur par défaut).
    pub provider_scope: Option<ProjectId>,
    requested_profile_scopes: VecDeque<Option<ProjectId>>,
    configuration_receipts: BTreeMap<(String, u64), Uuid>,
    /// Sélection dans `providers`.
    pub selected_provider: usize,
    pub(crate) chat_profile_selection: Option<(String, u64)>,
    /// Comptes connecteurs (`Google Drive`, `OneDrive`, `Notion`).
    pub connectors: Vec<ConnectorView>,
    /// Métadonnées complémentaires (`client_profile`, `profile_ref`, `secret_ref_id`) par `account_id`.
    pub connector_extras: BTreeMap<String, ConnectorExtras>,
    /// Sélection dans `connectors`.
    pub selected_connector: usize,
    /// Santé `AI-Guard` (`ReadGuardHealth`).
    pub guard_health: GuardHealthProjection,
    /// Mode d'isolation effectif lu depuis `ReadPolicySummary` (`None` tant que non lu).
    pub isolation_mode: Option<IsolationMode>,
    /// Révision politique observée.
    pub policy_revision: Revision,
    /// Révision des réglages (`ReadSettings`).
    pub settings_revision: Revision,
    /// Préférence de chat exacte lue dans la portée sélectionnée.
    pub chat_default_profile: Option<Value>,
    pub(crate) chat_default_profile_read: bool,
    pub(crate) chat_user_default_profile: Option<Value>,
    /// Résumé de rétention lu depuis l'objet `retention_policy` de `ReadSettings`.
    pub retention_summary: Option<String>,
    /// Préavis de raccourcissement éventuel.
    pub pending_retention_notice: Option<String>,
    /// Limite active du pool lue dans `execution_pool.max_active_executions`.
    pub execution_pool_limit: Option<u64>,
    /// Autres champs `Q-15` du pool d'exécution conservés depuis `ReadSettings`.
    pub execution_pool: ExecutionPoolView,
    /// Suspensions / révocations actives lues via `ReadPolicySummary`.
    pub active_suspensions: u64,
    /// Nombre de sujets révoqués lus via `ReadPolicySummary`.
    pub active_revocations: u64,
    /// Indique si Settings/politique a déjà été demandé durant la session (`Q19`).
    pub(crate) policy_requested: bool,
    /// File FIFO des portées `ReadPolicySummary` émises pour ignorer toute réponse périmée (`Q19`).
    pub(crate) requested_policy_scopes: VecDeque<SettingsScopeExpectation>,
    /// File FIFO des portées `ReadSettings` émises pour ignorer toute réponse périmée (`Q19`).
    pub(crate) requested_settings_scopes: VecDeque<SettingsScopeExpectation>,
    /// Références opaques `SecretRef` connues.
    pub secret_refs: Vec<SecretRefMetadata>,
    /// Index du preset cible sélectionné pour `BeginSecretImport`.
    pub secret_target_index: usize,
    /// Prompt actif pour saisie masquée `BeginSecretImport`.
    pub secret_prompt: Option<SecretImportPrompt>,
    /// Tampon secret masqué rédigé en `Debug` et remis à zéro immédiatement après écriture coffre (`TUI-010`).
    pub(crate) secret_buffer: RedactedSecretBuffer,
    /// Métadonnées de l'import en cours en attente de `BeginSecretImport` (`TUI-010`).
    pub(crate) pending_secret_import: Option<PendingSecretImport>,
    /// Dernière erreur explicite de l'import de secret (affichée à la place d'un faux `[OK]`).
    pub last_secret_error: Option<String>,
    /// Mutation sensible en attente de confirmation clavier explicite (`y`/`Entrée`).
    pub pending_confirm: Option<PendingConfirmation>,
    /// Dernière commande suivie.
    pub tracked_command: Option<TrackedMutation>,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            load_state: SpaceLoadState::Empty,
            pane: SettingsPane::ProvidersAndModels,
            providers: Vec::new(),
            provider_extras: BTreeMap::new(),
            provider_scope: None,
            requested_profile_scopes: VecDeque::new(),
            configuration_receipts: BTreeMap::new(),
            selected_provider: 0,
            chat_profile_selection: None,
            connectors: Vec::new(),
            connector_extras: BTreeMap::new(),
            selected_connector: 0,
            guard_health: GuardHealthProjection::default(),
            isolation_mode: None,
            policy_revision: Revision::INITIAL,
            settings_revision: Revision::INITIAL,
            chat_default_profile: None,
            chat_default_profile_read: false,
            chat_user_default_profile: None,
            retention_summary: None,
            pending_retention_notice: None,
            execution_pool_limit: None,
            execution_pool: ExecutionPoolView::default(),
            active_suspensions: 0,
            active_revocations: 0,
            policy_requested: false,
            requested_policy_scopes: VecDeque::new(),
            requested_settings_scopes: VecDeque::new(),
            secret_refs: Vec::new(),
            secret_target_index: 0,
            secret_prompt: None,
            secret_buffer: RedactedSecretBuffer::default(),
            pending_secret_import: None,
            last_secret_error: None,
            pending_confirm: None,
            tracked_command: None,
        }
    }
}

impl SettingsState {
    /// Lit les profils de la portée choisie et conserve l’ordre des réponses.
    pub(crate) fn request_profiles(
        &mut self,
        transport: Transport<'_>,
        scope: Option<ProjectId>,
    ) -> bool {
        let sent = request_query(
            transport,
            OperationName::ListProviderProfiles,
            scope,
            Map::from_iter([("limit".into(), json!(50))]),
        );
        if sent {
            self.requested_profile_scopes.push_back(scope);
        }
        sent
    }

    /// Décrit les cibles de coffre disponibles pour `BeginSecretImport`.
    #[must_use]
    pub fn current_secret_target(
        &self,
    ) -> (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        String,
    ) {
        let provider_target = self
            .providers
            .get(self.selected_provider)
            .map_or_else(|| String::from("default"), |p| p.profile_id.clone());
        let connector_target = self
            .connectors
            .get(self.selected_connector)
            .map_or_else(|| String::from("notion"), |c| c.account_id.clone());
        match self.secret_target_index % 3 {
            0 => (
                "provider",
                "api_key",
                "bearer_token",
                "provider_profile",
                provider_target,
            ),
            1 => (
                "connector",
                "integration_token",
                "internal_token",
                "connector_account",
                connector_target,
            ),
            _ => (
                "guard",
                "mtls_client_token",
                "bearer_token",
                "guard_config",
                String::from("default"),
            ),
        }
    }

    /// Cycle la cible sélectionnée de `BeginSecretImport` (fournisseur / connecteur / garde).
    pub fn cycle_secret_target(&mut self) {
        self.secret_target_index = (self.secret_target_index + 1) % 3;
        if self.secret_prompt.is_some() {
            let (ns, purpose, kind, t_kind, t_id) = self.current_secret_target();
            self.secret_prompt = Some(SecretImportPrompt {
                namespace: String::from(ns),
                purpose: String::from(purpose),
                secret_kind: String::from(kind),
                target_kind: String::from(t_kind),
                target_id: t_id,
                masked_len: self.secret_buffer.masked_char_len(),
            });
        }
    }

    /// Ouvre le flux masqué `BeginSecretImport` en réinitialisant tout tampon antérieur.
    pub fn open_secret_import(&mut self, namespace: &str, purpose: &str, target: &str) {
        self.open_secret_import_full(
            namespace,
            purpose,
            "bearer_token",
            "provider_profile",
            target,
        );
    }

    /// Ouvre le flux masqué avec cible typée complète (`namespace`, `secret_kind`, `target_id`).
    pub fn open_secret_import_full(
        &mut self,
        namespace: &str,
        purpose: &str,
        secret_kind: &str,
        target_kind: &str,
        target_id: &str,
    ) {
        self.pane = SettingsPane::SecretsAndRecovery;
        self.secret_buffer.wipe();
        self.pending_secret_import = None;
        self.last_secret_error = None;
        self.secret_prompt = Some(SecretImportPrompt {
            namespace: sanitize_single_line(namespace),
            purpose: sanitize_single_line(purpose),
            secret_kind: sanitize_single_line(secret_kind),
            target_kind: sanitize_single_line(target_kind),
            target_id: sanitize_single_line(target_id),
            masked_len: 0,
        });
    }

    /// Ajoute un caractère secret dans le tampon rédigé à zéro et met à jour la longueur masquée (`TUI-010`).
    pub fn push_secret_char(&mut self, c: char) {
        self.secret_buffer.push_char(c);
        if let Some(prompt) = &mut self.secret_prompt {
            prompt.masked_len = self.secret_buffer.masked_char_len();
        }
    }

    /// Ajoute une chaîne collée dans le tampon rédigé à zéro et met à jour la longueur masquée (`TUI-010`).
    pub fn push_secret_pasted(&mut self, text: &str) {
        self.secret_buffer.push_pasted(text);
        if let Some(prompt) = &mut self.secret_prompt {
            prompt.masked_len = self.secret_buffer.masked_char_len();
        }
    }

    /// Supprime le dernier caractère secret saisi (`Backspace`).
    pub fn pop_secret_char(&mut self) {
        self.secret_buffer.pop_char();
        if let Some(prompt) = &mut self.secret_prompt {
            prompt.masked_len = self.secret_buffer.masked_char_len();
        }
    }

    /// Incrémente uniquement la longueur affichée en masqué (`*`), en écartant l'octet en clair.
    pub fn push_masked_secret_char(&mut self) {
        if let Some(prompt) = &mut self.secret_prompt {
            prompt.masked_len = prompt.masked_len.saturating_add(1);
        }
    }

    /// Décrémente la longueur affichée en masqué.
    pub fn pop_masked_secret_char(&mut self) {
        self.secret_buffer.pop_char();
        if let Some(prompt) = &mut self.secret_prompt {
            prompt.masked_len = prompt.masked_len.saturating_sub(1);
        }
    }

    /// Annule la saisie masquée sans rien émettre et remet le tampon à zéro.
    pub fn cancel_secret_import(&mut self) {
        self.secret_prompt = None;
        self.secret_buffer.wipe();
        self.pending_secret_import = None;
    }

    /// Gère les touches propres à `Settings`.
    pub(crate) fn handle_key(
        state: &mut TuiState,
        key: KeyEvent,
        transport: Transport<'_>,
    ) -> KeyFlow {
        if !matches!(
            step_confirmation(
                &mut state.spaces.settings.pending_confirm,
                key,
                &state.connection,
                state.authority_generation,
                &mut state.spaces.settings.tracked_command,
                transport,
                &mut state.status_line,
            ),
            ConfirmStep::NonePending
        ) {
            return KeyFlow::Handled;
        }
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if !plain {
            return KeyFlow::Unhandled;
        }
        let cfg = &mut state.spaces.settings;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                cfg.pane = cfg.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
                cfg.pane = cfg.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down
            | KeyCode::Up
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageDown
            | KeyCode::PageUp
            | KeyCode::Char('j' | 'k') => {
                if move_settings_selection(cfg, key.code) {
                    KeyFlow::Handled
                } else {
                    KeyFlow::Unhandled
                }
            }
            _ => handle_settings_action_key(state, key.code, transport),
        }
    }

    fn abort_secret_import_local(state: &mut TuiState, clear_any_tracked: bool, msg: &str) {
        let ascii = state.capabilities.ascii_only;
        state.spaces.settings.secret_buffer.wipe();
        state.spaces.settings.pending_secret_import = None;
        let preserve_in_flight = !clear_any_tracked
            && state
                .spaces
                .settings
                .tracked_command
                .as_ref()
                .is_some_and(|t| t.is_awaiting_receipt() || t.is_outcome_unknown());
        if !preserve_in_flight {
            state.spaces.settings.tracked_command = None;
        }
        state.spaces.settings.last_secret_error = Some(msg.to_owned());
        state.status_line = ascii_fold_opt(ascii, msg);
    }

    /// Soumet `BeginSecretImport` avec les seules métadonnées (`namespace`, `purpose`, `secret_kind`,
    /// `target_kind`, `target_id`), sans JAMAIS inclure d'octet secret dans `CommandEnvelope`, les
    /// logs ou l'état TUI.
    pub(crate) fn submit_secret_import(state: &mut TuiState, transport: Transport<'_>) {
        let Some(prompt) = state.spaces.settings.secret_prompt.take() else {
            return;
        };
        if state.secret_vault.backend_kind() == "unavailable" {
            Self::abort_secret_import_local(
                state,
                true,
                "[BLOQUE] Import secret refuse (fail-closed) : coffre OS indisponible — BeginSecretImport non emis",
            );
            return;
        }
        if state.spaces.settings.secret_buffer.is_empty() {
            Self::abort_secret_import_local(
                state,
                false,
                "[BLOQUE] Import secret impossible : aucun octet secret saisi — BeginSecretImport non emis",
            );
            return;
        }
        let mut payload = Map::new();
        payload.insert(
            String::from("namespace"),
            Value::String(prompt.namespace.clone()),
        );
        payload.insert(String::from("purpose"), Value::String(prompt.purpose));
        payload.insert(
            String::from("secret_kind"),
            Value::String(prompt.secret_kind),
        );
        payload.insert(
            String::from("target_kind"),
            Value::String(prompt.target_kind.clone()),
        );
        payload.insert(
            String::from("target_id"),
            Value::String(prompt.target_id.clone()),
        );

        let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
        let parsed_target = resolve_aggregate_id(Some(&prompt.target_id), None);
        let aggregate_id = if parsed_target.is_nil() {
            crate::backend::fresh_uuid()
        } else {
            parsed_target
        };
        match crate::spaces::theme::dispatch_tracked_command(
            &state.connection,
            state.authority_generation,
            state.spaces.settings.tracked_command.as_ref(),
            transport,
            crate::spaces::theme::CommandTarget {
                operation: OperationName::BeginSecretImport,
                label: format!("{}/{}", prompt.namespace, prompt.target_id),
                project_id,
                aggregate_id,
                expected_revision: Revision::INITIAL,
            },
            payload,
        ) {
            crate::spaces::theme::DispatchAttempt::Sent(tracked) => {
                state.spaces.settings.last_secret_error = None;
                state.status_line = tracked.status_line();
                state.spaces.settings.pending_secret_import = Some(PendingSecretImport {
                    command_id: tracked.envelope.command_id,
                    namespace: prompt.namespace,
                    target_kind: prompt.target_kind,
                    target_id: prompt.target_id,
                    project_id,
                });
                state.spaces.settings.tracked_command = Some(*tracked);
            }
            crate::spaces::theme::DispatchAttempt::Blocked(reason) => {
                Self::abort_secret_import_local(state, false, &format!("[BLOQUE] {reason}"));
            }
        }
    }

    /// Projette les réponses backend, finalise l'écriture coffre + `SetSecretReference` pour
    /// `BeginSecretImport` (`TUI-010`) et rafraîchit les projections Settings après succès.
    pub(crate) fn apply_update_with_context(
        &mut self,
        update: &BackendUpdate,
        selected_project: Option<ProjectId>,
        transport: Transport<'_>,
        connection: &ConnectionBanner,
        authority_generation: Option<AuthorityGeneration>,
        vault: &Arc<dyn SecretVaultBackend>,
    ) -> Option<String> {
        if self
            .tracked_command
            .as_mut()
            .is_some_and(|tracked| tracked.apply_backend_update(update))
        {
            return Some(self.finish_tracked_command_update(
                selected_project,
                transport,
                connection,
                authority_generation,
                vault,
            ));
        }
        match update {
            BackendUpdate::Connected { .. } => {
                if matches!(self.load_state, SpaceLoadState::Disconnected(_)) {
                    self.load_state = if self.providers.is_empty() && self.connectors.is_empty() {
                        SpaceLoadState::Empty
                    } else {
                        SpaceLoadState::Ready
                    };
                }
                None
            }
            BackendUpdate::Disconnected { reason } => {
                self.requested_profile_scopes.clear();
                self.requested_policy_scopes.clear();
                self.requested_settings_scopes.clear();
                self.load_state.mark_disconnected(reason);
                None
            }
            BackendUpdate::QueryAnswered {
                operation, result, ..
            } => self.project_query(*operation, result, selected_project),
            BackendUpdate::QueryRefused { operation, error }
                if matches!(
                    operation,
                    OperationName::ListProviderProfiles
                        | OperationName::GetProviderProfile
                        | OperationName::ListConnectorAccounts
                        | OperationName::ReadGuardHealth
                        | OperationName::ReadPolicySummary
                        | OperationName::ReadSettings
                        | OperationName::GetSecretReferenceStatus
                ) =>
            {
                if *operation == OperationName::ListProviderProfiles {
                    let _ = self.requested_profile_scopes.pop_front();
                }
                if self.pop_is_stale_scope_reply(*operation, selected_project) {
                    return None;
                }
                let msg = format_ipc_error(error);
                self.load_state = SpaceLoadState::Error(msg.clone());
                Some(format!("Settings ({}) : {msg}", operation.as_str()))
            }
            _ => None,
        }
    }

    fn finish_tracked_command_update(
        &mut self,
        selected_project: Option<ProjectId>,
        transport: Transport<'_>,
        connection: &ConnectionBanner,
        authority_generation: Option<AuthorityGeneration>,
        vault: &Arc<dyn SecretVaultBackend>,
    ) -> String {
        let Some(tracked) = self.tracked_command.as_ref() else {
            return String::new();
        };
        let op_name = tracked.operation.clone();
        let tracked_pid = tracked.envelope.project_id;
        let outcome = tracked.outcome.clone();
        let status = tracked.status_line();

        if op_name == OperationName::BeginSecretImport.as_str() {
            if let crate::spaces::overview::CommandOutcome::Receipted(ref receipt) = outcome
                && receipt.state == unleash_protocol::ReceiptState::Completed
            {
                emit_settings_refresh_for_op(
                    Some(self),
                    selected_project,
                    transport,
                    OperationName::BeginSecretImport,
                    tracked_pid,
                    receipt.aggregate_id,
                    receipt.new_revision,
                );
                return self.finalize_secret_import_into_vault(
                    receipt,
                    tracked_pid,
                    transport,
                    connection,
                    authority_generation,
                    vault,
                );
            }
            let should_wipe = match outcome {
                crate::spaces::overview::CommandOutcome::Receipted(receipt) => matches!(
                    receipt.state,
                    unleash_protocol::ReceiptState::Blocked
                        | unleash_protocol::ReceiptState::Rejected
                ),
                crate::spaces::overview::CommandOutcome::Refused(_)
                | crate::spaces::overview::CommandOutcome::OutcomeUnknown { .. }
                | crate::spaces::overview::CommandOutcome::NotSent { .. } => true,
                crate::spaces::overview::CommandOutcome::AwaitingReceipt => false,
            };
            if should_wipe {
                self.secret_buffer.wipe();
                self.pending_secret_import = None;
            }
            return status;
        }
        if let crate::spaces::overview::CommandOutcome::Receipted(receipt) = outcome
            && receipt.state == unleash_protocol::ReceiptState::Completed
            && let Ok(op) = op_name.parse::<OperationName>()
        {
            emit_settings_refresh_for_op(
                Some(self),
                selected_project,
                transport,
                op,
                tracked_pid,
                receipt.aggregate_id,
                receipt.new_revision,
            );
        }
        status
    }

    fn pop_is_stale_scope_reply(
        &mut self,
        operation: OperationName,
        selected_project: Option<ProjectId>,
    ) -> bool {
        let popped = match operation {
            OperationName::ReadPolicySummary => self.requested_policy_scopes.pop_front(),
            OperationName::ReadSettings => self.requested_settings_scopes.pop_front(),
            _ => return false,
        };
        matches!(
            popped,
            Some(SettingsScopeExpectation::SelectedProject(req_scope))
                if req_scope != selected_project
        )
    }

    pub(crate) fn discard_stale_query_expectation(
        &mut self,
        operation: OperationName,
        response_project_id: ProjectId,
    ) {
        match operation {
            OperationName::ListProviderProfiles => {
                if self
                    .requested_profile_scopes
                    .front()
                    .is_some_and(|scope| *scope == Some(response_project_id))
                {
                    let _ = self.requested_profile_scopes.pop_front();
                }
            }
            OperationName::ReadPolicySummary => {
                if matches!(
                    self.requested_policy_scopes.front(),
                    Some(SettingsScopeExpectation::SelectedProject(Some(pid)))
                        if *pid == response_project_id
                ) {
                    let _ = self.requested_policy_scopes.pop_front();
                }
            }
            OperationName::ReadSettings => {
                if matches!(
                    self.requested_settings_scopes.front(),
                    Some(
                        SettingsScopeExpectation::SelectedProject(Some(pid))
                            | SettingsScopeExpectation::ChatUserFallback(Some(pid))
                    ) if *pid == response_project_id
                ) {
                    let _ = self.requested_settings_scopes.pop_front();
                }
            }
            _ => {}
        }
    }

    /// Consigne une requête `ReadPolicySummary` émise vers le daemon (`Q19`).
    pub(crate) fn note_policy_summary_requested(&mut self, scope: SettingsScopeExpectation) {
        self.policy_requested = true;
        self.requested_policy_scopes.push_back(scope);
    }

    /// Consigne une requête `ReadSettings` émise vers le daemon (`Q19`).
    pub(crate) fn note_read_settings_requested(&mut self, scope: SettingsScopeExpectation) {
        self.policy_requested = true;
        self.requested_settings_scopes.push_back(scope);
    }

    /// Émet `ReadPolicySummary` scopé au projet fourni et enregistre l'attente FIFO (`Q19`).
    pub(crate) fn request_policy_summary(
        &mut self,
        transport: Transport<'_>,
        project_id: Option<ProjectId>,
    ) -> bool {
        let sent = request_query(
            transport,
            OperationName::ReadPolicySummary,
            project_id,
            Map::new(),
        );
        if sent {
            self.note_policy_summary_requested(SettingsScopeExpectation::SelectedProject(
                project_id,
            ));
        }
        sent
    }

    /// Émet `ReadSettings` scopé au projet fourni et enregistre l'attente FIFO (`Q19`).
    pub(crate) fn request_settings(
        &mut self,
        transport: Transport<'_>,
        project_id: Option<ProjectId>,
    ) -> bool {
        let (settings_proj, settings_payload) = settings_query_target(project_id);
        let sent = request_query(
            transport,
            OperationName::ReadSettings,
            settings_proj,
            settings_payload,
        );
        if sent {
            self.note_read_settings_requested(SettingsScopeExpectation::SelectedProject(
                project_id,
            ));
        }
        sent
    }

    pub(crate) fn request_chat_preferences(
        &mut self,
        transport: Transport<'_>,
        project: Option<ProjectId>,
    ) {
        self.chat_default_profile_read = false;
        self.chat_user_default_profile = None;
        let _ = self.request_settings(transport, project);
        if project.is_some() {
            let (scope, payload) = settings_query_target(None);
            if request_query(transport, OperationName::ReadSettings, scope, payload) {
                self.requested_settings_scopes
                    .push_back(SettingsScopeExpectation::ChatUserFallback(project));
            }
        }
    }

    /// Efface les projections politique / réglages liées à l'ancien projet sélectionné (`Q19`).
    pub(crate) fn clear_project_scoped_cache(&mut self) {
        self.isolation_mode = None;
        self.active_suspensions = 0;
        self.active_revocations = 0;
        self.retention_summary = None;
        self.pending_retention_notice = None;
        self.execution_pool_limit = None;
        self.chat_default_profile = None;
        self.chat_default_profile_read = false;
        self.chat_user_default_profile = None;
        self.chat_profile_selection = None;
    }

    fn finalize_secret_import_into_vault(
        &mut self,
        receipt: &unleash_protocol::CommandReceipt,
        project_id: Option<ProjectId>,
        transport: Transport<'_>,
        connection: &ConnectionBanner,
        authority_generation: Option<AuthorityGeneration>,
        vault: &Arc<dyn SecretVaultBackend>,
    ) -> String {
        let pending = self.pending_secret_import.take();
        let session_id_str = receipt
            .result_ref
            .as_deref()
            .and_then(|r| r.strip_prefix("secret-import-session:"))
            .filter(|s| !s.is_empty())
            .map_or_else(|| receipt.aggregate_id.to_string(), str::to_owned);
        let opaque_ref = format!("keyring://{OS_KEYRING_SERVICE}/{session_id_str}");

        let store_result = if self.secret_buffer.is_empty() {
            Err(crate::secret_vault::SecretVaultError::InvalidInput {
                reason: String::from("aucun octet secret saisi"),
            })
        } else {
            match unleash_domain::SecretRef::new(opaque_ref.clone()) {
                Ok(secret_ref) => vault.store_secret(&secret_ref, self.secret_buffer.as_bytes()),
                Err(err) => Err(crate::secret_vault::SecretVaultError::InvalidInput {
                    reason: err.to_string(),
                }),
            }
        };
        self.secret_buffer.wipe();

        if let Err(err) = store_result {
            let msg = format!(
                "[BLOQUE] Import secret incomplet ({session_id_str}) — persistance coffre {} echouee ({err}) ; SetSecretReference non emis",
                vault.backend_kind()
            );
            // Ne jamais conserver BeginSecretImport `[OK] reçu completed` dans Settings après échec coffre.
            self.tracked_command = None;
            self.last_secret_error = Some(msg.clone());
            return msg;
        }

        let Some(meta) = pending else {
            let msg = format!(
                "[BLOQUE] Import secret incomplet ({session_id_str}) — cible SetSecretReference absente"
            );
            self.tracked_command = None;
            self.last_secret_error = Some(msg.clone());
            return msg;
        };

        let effective_proj = meta.project_id.or(project_id);
        let (scope_kind, scope_id) = match effective_proj {
            Some(pid) => ("project", pid.to_string()),
            None => ("user", String::from("default")),
        };
        let mut payload = Map::new();
        payload.insert(
            String::from("secret_ref_id"),
            Value::String(session_id_str.clone()),
        );
        payload.insert(String::from("opaque_secret_ref"), Value::String(opaque_ref));
        payload.insert(String::from("target_kind"), Value::String(meta.target_kind));
        payload.insert(String::from("target_id"), Value::String(meta.target_id));
        payload.insert(
            String::from("scope_kind"),
            Value::String(String::from(scope_kind)),
        );
        payload.insert(String::from("scope_id"), Value::String(scope_id));

        let ref_agg = session_id_str
            .parse::<Uuid>()
            .unwrap_or(receipt.aggregate_id);
        match crate::spaces::theme::dispatch_tracked_command(
            connection,
            authority_generation,
            None,
            transport,
            crate::spaces::theme::CommandTarget {
                operation: OperationName::SetSecretReference,
                label: format!("SecretRef {session_id_str}"),
                project_id: effective_proj,
                aggregate_id: ref_agg,
                expected_revision: Revision::INITIAL,
            },
            payload,
        ) {
            crate::spaces::theme::DispatchAttempt::Sent(next_tracked) => {
                self.last_secret_error = None;
                self.tracked_command = Some(*next_tracked);
                format!(
                    "[ATTENTE] Secret persiste dans coffre {} ; SetSecretReference emis ({session_id_str})",
                    vault.backend_kind()
                )
            }
            crate::spaces::theme::DispatchAttempt::Blocked(reason) => {
                let msg = format!(
                    "[BLOQUE] Secret stocke dans coffre {} mais SetSecretReference non emis : {reason}",
                    vault.backend_kind()
                );
                self.tracked_command = None;
                self.last_secret_error = Some(msg.clone());
                msg
            }
        }
    }

    fn project_query(
        &mut self,
        operation: OperationName,
        result: &Value,
        selected_project: Option<ProjectId>,
    ) -> Option<String> {
        match operation {
            OperationName::ListProviderProfiles => {
                if self
                    .requested_profile_scopes
                    .pop_front()
                    .is_none_or(|scope| scope == self.provider_scope)
                {
                    self.project_provider_profiles(result);
                }
            }
            OperationName::GetProviderProfile => self.project_provider_detail(result),
            OperationName::ListConnectorAccounts => self.project_connector_accounts(result),
            OperationName::ReadGuardHealth => self.project_guard_health(result),
            OperationName::ReadPolicySummary => {
                if let Some(SettingsScopeExpectation::SelectedProject(req_scope)) =
                    self.requested_policy_scopes.pop_front()
                    && req_scope != selected_project
                {
                    return None;
                }
                self.project_policy_summary(result);
            }
            OperationName::ReadSettings => match self.requested_settings_scopes.pop_front() {
                Some(SettingsScopeExpectation::SelectedProject(scope))
                    if scope != selected_project =>
                {
                    return None;
                }
                Some(SettingsScopeExpectation::ChatUserFallback(scope)) => {
                    if scope == selected_project {
                        self.chat_user_default_profile = result
                            .get("chat_default_profile")
                            .filter(|v| v.is_object())
                            .cloned();
                    }
                    return None;
                }
                _ => self.project_read_settings(result),
            },
            OperationName::GetSecretReferenceStatus => self.project_secret_ref_status(result),
            _ => {}
        }
        None
    }

    fn project_secret_ref_status(&mut self, result: &Value) {
        let Some(arr) = result
            .get("items")
            .and_then(Value::as_array)
            .or_else(|| result.as_array())
        else {
            return;
        };
        self.secret_refs = arr
            .iter()
            .filter_map(|item| {
                let ref_id = item.get("secret_ref_id").and_then(Value::as_str)?;
                let ns = item.get("namespace").and_then(Value::as_str).unwrap_or("-");
                let tid = item.get("target_id").and_then(Value::as_str).unwrap_or("-");
                let status = item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                Some(SecretRefMetadata {
                    ref_id: sanitize_single_line(ref_id),
                    scope: sanitize_single_line(&format!("{ns}/{tid}")),
                    status: sanitize_single_line(status),
                })
            })
            .collect();
        self.load_state = if self.providers.is_empty()
            && self.connectors.is_empty()
            && self.secret_refs.is_empty()
        {
            SpaceLoadState::Empty
        } else {
            SpaceLoadState::Ready
        };
    }

    fn project_provider_profiles(&mut self, result: &Value) {
        let Some(arr) = result
            .get("profiles")
            .or_else(|| result.get("items"))
            .and_then(Value::as_array)
            .or_else(|| result.as_array())
        else {
            return;
        };
        let previous_id = self
            .providers
            .get(self.selected_provider)
            .map(|p| p.profile_id.clone());
        let mut extras_map = BTreeMap::new();
        self.providers = arr
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let qualification = item
                    .get("qualification")
                    .and_then(|q| {
                        q.as_str()
                            .or_else(|| q.get("status").and_then(Value::as_str))
                    })
                    .map_or_else(|| String::from("untested"), sanitize_single_line);
                let profile_id = item
                    .get("profile_id")
                    .and_then(Value::as_str)
                    .map_or_else(|| format!("prof-{i}"), sanitize_single_line);
                extras_map.insert(profile_id.clone(), parse_provider_extras(item));
                ProviderProfileView {
                    profile_id,
                    profile_version: item
                        .get("profile_version")
                        .and_then(Value::as_u64)
                        .unwrap_or(1),
                    profile_version_ref: item
                        .get("profile_version_ref")
                        .and_then(Value::as_str)
                        .map_or_else(|| String::from("v1"), sanitize_single_line),
                    provider_kind: item
                        .get("provider_kind")
                        .and_then(Value::as_str)
                        .map_or_else(|| String::from("non fourni"), sanitize_single_line),
                    model: item
                        .get("model")
                        .and_then(Value::as_str)
                        .map_or_else(|| String::from("non fourni"), sanitize_single_line),
                    qualification,
                    dialect: item
                        .get("dialect")
                        .and_then(|d| d.as_str().or_else(|| d.get("kind").and_then(Value::as_str)))
                        .map(sanitize_single_line),
                    model_policy: item
                        .get("model_policy")
                        .and_then(Value::as_str)
                        .map(sanitize_single_line),
                    data_locality: item
                        .get("data_locality")
                        .and_then(Value::as_str)
                        .map(sanitize_single_line),
                    placement: item
                        .get("placement_class")
                        .or_else(|| item.get("placement"))
                        .and_then(Value::as_str)
                        .map(sanitize_single_line),
                    health: item
                        .get("health")
                        .and_then(Value::as_str)
                        .map(sanitize_single_line),
                    latest_probe_outcome: project_latest_probe_outcome(item),
                    secret_ref: item
                        .get("secret_ref")
                        .and_then(Value::as_str)
                        .map(sanitize_single_line),
                    revision: Revision::new(
                        item.get("revision").and_then(Value::as_u64).unwrap_or(0),
                    ),
                }
            })
            .collect();
        self.provider_extras = extras_map;
        restore_selection_by_id(
            &self.providers,
            previous_id.as_deref(),
            &mut self.selected_provider,
            |p| p.profile_id.as_str(),
        );
        self.load_state = if self.providers.is_empty() && self.connectors.is_empty() {
            SpaceLoadState::Empty
        } else {
            SpaceLoadState::Ready
        };
    }

    fn project_provider_detail(&mut self, result: &Value) {
        if let (Some(id), Some(version), Some(receipt)) = (
            result.get("profile_id").and_then(Value::as_str),
            result.get("profile_version").and_then(Value::as_u64),
            result
                .get("configuration_receipt_id")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<Uuid>().ok())
                .filter(|id| !id.is_nil()),
        ) {
            self.configuration_receipts
                .insert((id.to_owned(), version), receipt);
        }
        let Some(pid) = result.get("profile_id").and_then(Value::as_str) else {
            return;
        };
        if let Some(existing) = self.providers.iter_mut().find(|p| {
            p.profile_id == pid
                && result
                    .get("profile_version")
                    .and_then(Value::as_u64)
                    .is_none_or(|v| v == p.profile_version)
        }) {
            if let Some(d) = result
                .get("dialect")
                .and_then(|v| v.as_str().or_else(|| v.get("kind").and_then(Value::as_str)))
            {
                existing.dialect = Some(sanitize_single_line(d));
            }
            existing.data_locality = result
                .get("data_locality")
                .and_then(Value::as_str)
                .map(sanitize_single_line);
            if let Some(pl) = result
                .get("placement_class")
                .or_else(|| result.get("placement"))
                .and_then(Value::as_str)
            {
                existing.placement = Some(sanitize_single_line(pl));
            }
            if let Some(h) = result.get("health").and_then(Value::as_str) {
                existing.health = Some(sanitize_single_line(h));
            }
            existing.latest_probe_outcome = project_latest_probe_outcome(result);
            if let Some(rev) = result.get("revision").and_then(Value::as_u64) {
                existing.revision = Revision::new(rev);
            }
            let detail_extras = parse_provider_extras(result);
            let entry = self.provider_extras.entry(pid.to_owned()).or_default();
            if detail_extras.endpoint.is_some() {
                entry.endpoint = detail_extras.endpoint;
            }
            if detail_extras.max_inflight.is_some() {
                entry.max_inflight = detail_extras.max_inflight;
            }
            if detail_extras.tls_ca_configured {
                entry.tls_ca_configured = true;
            }
            if detail_extras.tls_mtls_configured {
                entry.tls_mtls_configured = true;
            }
            if !detail_extras.declared_capabilities.is_empty() {
                entry.declared_capabilities = detail_extras.declared_capabilities;
            }
            self.load_state = SpaceLoadState::Ready;
        }
    }

    fn project_connector_accounts(&mut self, result: &Value) {
        let Some(arr) = result
            .get("accounts")
            .or_else(|| result.get("items"))
            .and_then(Value::as_array)
            .or_else(|| result.as_array())
        else {
            return;
        };
        let previous_id = self
            .connectors
            .get(self.selected_connector)
            .map(|c| c.account_id.clone());
        let mut extras_map = BTreeMap::new();
        self.connectors = arr
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let (view, extras) = parse_connector_account(i, item);
                extras_map.insert(view.account_id.clone(), extras);
                view
            })
            .collect();
        self.connector_extras = extras_map;
        restore_selection_by_id(
            &self.connectors,
            previous_id.as_deref(),
            &mut self.selected_connector,
            |c| c.account_id.as_str(),
        );
        self.load_state = if self.providers.is_empty() && self.connectors.is_empty() {
            SpaceLoadState::Empty
        } else {
            SpaceLoadState::Ready
        };
    }

    fn project_guard_health(&mut self, result: &Value) {
        if result.is_null() {
            self.guard_health = GuardHealthProjection {
                status: String::from("non configuré"),
                guard_mode: None,
                guard_mapping_profile: None,
                capabilities: Vec::new(),
                present_guarantees: Vec::new(),
                missing_guarantees: Vec::new(),
                pending_approvals: 0,
            };
            self.load_state = SpaceLoadState::Ready;
            return;
        }
        let list_str = |key: &str| {
            result
                .get(key)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(sanitize_single_line)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let status = result
            .get("health_status")
            .or_else(|| result.get("status"))
            .and_then(Value::as_str)
            .map_or_else(|| String::from("unknown"), sanitize_single_line);
        self.guard_health = GuardHealthProjection {
            status,
            guard_mode: result
                .get("guard_mode")
                .and_then(Value::as_str)
                .map(sanitize_single_line),
            guard_mapping_profile: result
                .get("guard_mapping_profile")
                .and_then(Value::as_str)
                .map(sanitize_single_line),
            capabilities: list_str("capabilities"),
            present_guarantees: list_str("present_guarantees"),
            missing_guarantees: list_str("missing_guarantees"),
            pending_approvals: usize::try_from(
                result
                    .get("pending_approvals")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            )
            .unwrap_or(usize::MAX),
        };
        self.load_state = SpaceLoadState::Ready;
    }

    fn project_policy_summary(&mut self, result: &Value) {
        self.isolation_mode = match result
            .get("effective_isolation_mode")
            .and_then(Value::as_str)
        {
            Some("strict") => Some(IsolationMode::Strict),
            Some("standard") => Some(IsolationMode::Standard),
            _ => None,
        };
        if let Some(rev) = result
            .get("global_policy")
            .and_then(|p| p.get("revision"))
            .and_then(Value::as_u64)
        {
            self.policy_revision = Revision::new(rev);
        }
        self.active_suspensions = result
            .get("active_suspensions_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        self.active_revocations = result
            .get("active_revocations_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if let Some(guard_val) = result.get("guard_config") {
            if guard_val.is_null() {
                if self.guard_health.status == "non lu (ReadGuardHealth)" {
                    self.guard_health.status = String::from("non configuré");
                }
            } else {
                self.project_guard_health(guard_val);
            }
        }
        self.load_state = SpaceLoadState::Ready;
    }

    fn project_read_settings(&mut self, result: &Value) {
        self.chat_default_profile_read = result.get("chat_default_profile").is_some();
        self.chat_default_profile = result
            .get("chat_default_profile")
            .filter(|v| v.is_object())
            .cloned();
        if let Some(rev) = result.get("revision").and_then(Value::as_u64) {
            self.settings_revision = Revision::new(rev);
        }
        if let Some(pool) = result.get("execution_pool") {
            self.execution_pool_limit = pool.get("max_active_executions").and_then(Value::as_u64);
            let mode = match pool.get("control_reserve_mode").and_then(Value::as_str) {
                Some("hard") => "hard",
                _ => "soft",
            };
            self.execution_pool = ExecutionPoolView {
                control_reserve_mode: String::from(mode),
                control_reserved_units: pool
                    .get("control_reserved_units")
                    .and_then(Value::as_u64)
                    .unwrap_or(1),
                control_burst_limit: pool
                    .get("control_burst_limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(2),
                checkpoint_escalation_s: pool
                    .get("checkpoint_escalation_s")
                    .and_then(Value::as_u64)
                    .unwrap_or(60),
                project_weight: pool
                    .get("project_weight")
                    .and_then(Value::as_u64)
                    .unwrap_or(1),
            };
        } else {
            self.execution_pool_limit = None;
        }
        self.retention_summary = match result.get("retention_policy") {
            Some(Value::Object(map)) => {
                let version = map
                    .get("policy_version")
                    .and_then(Value::as_str)
                    .map_or("version inconnue", |v| v);
                let receipts = map
                    .get("command_receipts_min_days")
                    .and_then(Value::as_u64)
                    .map_or_else(|| String::from("?"), |d| d.to_string());
                let logs = map
                    .get("tool_terminal_logs_days")
                    .and_then(Value::as_u64)
                    .map_or_else(|| String::from("?"), |d| d.to_string());
                Some(sanitize_single_line(&format!(
                    "{version} (receipts>={receipts}j, logs={logs}j)"
                )))
            }
            Some(Value::String(s)) => Some(sanitize_single_line(s)),
            _ => None,
        };
        self.pending_retention_notice = result
            .get("pending_retention")
            .filter(|v| !v.is_null())
            .map(|v| sanitize_single_line(&v.to_string()));
        self.load_state = SpaceLoadState::Ready;
    }
}

fn parse_provider_extras(item: &Value) -> ProviderProfileExtras {
    let endpoint = item
        .get("endpoint")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(sanitize_single_line);
    let max_inflight = item
        .pointer("/limits/max_inflight")
        .or_else(|| item.get("max_inflight"))
        .and_then(Value::as_u64);
    let tls_obj = item.get("tls").and_then(Value::as_object);
    let tls_ca_configured = tls_obj
        .and_then(|t| t.get("ca_cert_file"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let tls_mtls_configured = tls_obj
        .and_then(|t| t.get("client_cert_file"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
        && tls_obj
            .and_then(|t| t.get("client_key_file"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
    let declared_capabilities = item
        .get("declared_capabilities")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(sanitize_single_line)
                .collect()
        })
        .unwrap_or_default();
    ProviderProfileExtras {
        endpoint,
        max_inflight,
        tls_ca_configured,
        tls_mtls_configured,
        declared_capabilities,
    }
}

fn project_latest_probe_outcome(profile: &Value) -> Option<ProviderProbeOutcomeView> {
    let obj = profile.get("latest_probe_outcome")?.as_object()?;
    let text = |key| {
        obj.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
    };
    let phase = text("phase");
    let outcome = text("outcome")?;
    let probe_id = text("probe_id");
    let models = match (phase, outcome, probe_id) {
        (Some("inventory"), "succeeded", Some(id)) => observed_probe_models(profile, id),
        _ => None,
    };
    Some(ProviderProbeOutcomeView {
        probe_id: probe_id.map(sanitize_single_line),
        phase: phase.map(sanitize_single_line),
        state: text("state").map(sanitize_single_line),
        outcome: sanitize_single_line(outcome),
        reason: text("reason").map(sanitize_single_line),
        observed_at_ms: obj.get("observed_at_ms").and_then(Value::as_i64),
        models,
    })
}

fn observed_probe_models(profile: &Value, id: &str) -> Option<Vec<String>> {
    let observation = profile
        .get("observations")?
        .as_array()?
        .iter()
        .find(|observation| {
            observation.get("probe_id").and_then(Value::as_str) == Some(id)
                && observation.get("phase").and_then(Value::as_str) == Some("inventory")
                && observation.get("status").and_then(Value::as_str) == Some("inventory_observed")
        })?;
    observation
        .get("inventory")?
        .get("models")?
        .as_array()?
        .iter()
        .map(|model| model.get("name")?.as_str().map(sanitize_single_line))
        .collect()
}

/// Construit le payload exact de `ReadSettings` (`scope_kind` / `scope_id`).
pub(crate) fn settings_query_target(
    project_id: Option<ProjectId>,
) -> (Option<ProjectId>, Map<String, Value>) {
    let mut payload = Map::new();
    if let Some(pid) = project_id {
        payload.insert(
            String::from("scope_kind"),
            Value::String(String::from("project")),
        );
        payload.insert(String::from("scope_id"), Value::String(pid.to_string()));
        (Some(pid), payload)
    } else {
        payload.insert(
            String::from("scope_kind"),
            Value::String(String::from("user")),
        );
        payload.insert(
            String::from("scope_id"),
            Value::String(String::from("default")),
        );
        (None, payload)
    }
}

/// Émet les requêtes de rafraîchissement exactes pour les mutations Settings / Providers / Connectors / Secrets.
pub(crate) fn emit_settings_refresh_for_op(
    settings_state: Option<&mut SettingsState>,
    selected_project: Option<ProjectId>,
    transport: Transport<'_>,
    op: OperationName,
    project_id: Option<ProjectId>,
    aggregate_id: uuid::Uuid,
    new_revision: Revision,
) {
    match op {
        OperationName::SetProviderProfile | OperationName::TestProviderProfile => {
            let profile = settings_state
                .as_ref()
                .and_then(|cfg| cfg.providers.get(cfg.selected_provider))
                .map(|p| (p.profile_id.clone(), p.profile_version));
            let scope = settings_state.as_ref().and_then(|cfg| cfg.provider_scope);
            if let Some(cfg) = settings_state {
                let _ = cfg.request_profiles(transport, scope);
            } else {
                let _ = request_query(
                    transport,
                    OperationName::ListProviderProfiles,
                    None,
                    Map::from_iter([("limit".into(), json!(50))]),
                );
            }
            let target = if op == OperationName::TestProviderProfile {
                profile
            } else {
                (!aggregate_id.is_nil())
                    .then(|| (aggregate_id.to_string(), new_revision.as_u64().max(1)))
            };
            if let Some((id, version)) = target {
                let _ = request_query(
                    transport,
                    OperationName::GetProviderProfile,
                    project_id,
                    Map::from_iter([
                        ("profile_id".into(), json!(id)),
                        ("profile_version".into(), json!(version)),
                    ]),
                );
            }
        }
        OperationName::ConnectAccount
        | OperationName::CancelAccountConnection
        | OperationName::DisconnectAccount
        | OperationName::TestConnectorAccount => {
            let _ = request_query(
                transport,
                OperationName::ListConnectorAccounts,
                None,
                Map::new(),
            );
        }
        OperationName::SetPolicy => {
            if let Some(cfg) = settings_state {
                let _ = cfg.request_policy_summary(transport, selected_project);
            } else {
                let _ = request_query(
                    transport,
                    OperationName::ReadPolicySummary,
                    selected_project.or(project_id),
                    Map::new(),
                );
            }
        }
        OperationName::ConfigureGuard => {
            let _ = request_query(transport, OperationName::ReadGuardHealth, None, Map::new());
        }
        OperationName::SetSettings => {
            let (sp, spayload) = settings_query_target(None);
            if request_query(transport, OperationName::ReadSettings, sp, spayload)
                && let Some(cfg) = settings_state
            {
                cfg.note_read_settings_requested(SettingsScopeExpectation::Explicit);
            }
            let _ = request_query(
                transport,
                OperationName::GetOverview,
                project_id,
                Map::new(),
            );
        }
        OperationName::SetSecretReference
        | OperationName::RevokeSecretReference
        | OperationName::BeginSecretImport => {
            let _ = request_query(
                transport,
                OperationName::GetSecretReferenceStatus,
                project_id,
                Map::new(),
            );
        }
        _ => {}
    }
}

/// Met à jour les projections Settings/politique lorsque `selected_project` change (`Q19`).
pub(crate) fn on_selected_project_changed(
    state: &mut TuiState,
    previous: Option<ProjectId>,
    next: Option<ProjectId>,
    transport: Transport<'_>,
) {
    if previous == next {
        return;
    }
    state.spaces.automations.clear_csv_observation();
    crate::app::clear_csv_inspector(state);
    state.spaces.settings.clear_project_scoped_cache();
    if state.spaces.settings.provider_scope.is_some() {
        state.spaces.settings.provider_scope = next;
        state.spaces.settings.providers.clear();
        state.spaces.settings.configuration_receipts.clear();
        let _ = state.spaces.settings.request_profiles(transport, next);
    }
    if !state.fixture
        && matches!(state.connection, ConnectionBanner::Connected { .. })
        && (state.active_space == crate::state::Space::Settings
            || state.spaces.settings.policy_requested)
    {
        let _ = state
            .spaces
            .settings
            .request_policy_summary(transport, next);
        let _ = state.spaces.settings.request_settings(transport, next);
    }
}

fn handle_settings_action_key(
    state: &mut TuiState,
    code: KeyCode,
    transport: Transport<'_>,
) -> KeyFlow {
    match code {
        KeyCode::Char('p') => {
            let scope = if state.spaces.settings.provider_scope.is_some() {
                None
            } else {
                state.spaces.overview.selected_project
            };
            state.spaces.settings.provider_scope = scope;
            state.spaces.settings.chat_profile_selection = None;
            state.spaces.settings.providers.clear();
            state.spaces.settings.configuration_receipts.clear();
            state.spaces.settings.selected_provider = 0;
            let _ = state.spaces.settings.request_profiles(transport, scope);
            if scope.is_some() {
                "Profils du projet sélectionné"
            } else {
                "Profils utilisateur"
            }
            .clone_into(&mut state.status_line);
        }
        KeyCode::Enter => {
            if let Some(profile) = state
                .spaces
                .settings
                .providers
                .get(state.spaces.settings.selected_provider)
            {
                state.spaces.settings.chat_profile_selection =
                    Some((profile.profile_id.clone(), profile.profile_version));
                let payload = Map::from_iter([
                    ("profile_id".into(), json!(profile.profile_id)),
                    ("profile_version".into(), json!(profile.profile_version)),
                ]);
                let _ = request_query(
                    transport,
                    OperationName::GetProviderProfile,
                    state.spaces.settings.provider_scope,
                    payload,
                );
            }
        }

        KeyCode::Char('d') => queue_chat_default(state, false),
        KeyCode::Char('D') => queue_chat_default(state, true),

        KeyCode::Char('r') => refresh_settings(state, transport),
        KeyCode::Char('t') => {
            state.spaces.settings.cycle_secret_target();
            let (ns, purpose, kind, _, target_id) = state.spaces.settings.current_secret_target();
            state.status_line =
                format!("Cible secret sélectionnée : {ns}/{purpose} ({kind}) -> {target_id}");
        }
        KeyCode::Char('s') => open_secret_entry_modal(state),
        KeyCode::Char('o') => queue_connector_action(state),
        KeyCode::Char('v') => queue_test_provider(state),
        KeyCode::Char('u') => queue_set_provider_profile(state),
        KeyCode::Char('m') => queue_toggle_isolation(state),
        KeyCode::Char('g') => queue_configure_guard(state),
        KeyCode::Char('G') => {
            if let Some(drawer) =
                CommandFormState::open_operation(state, OperationName::ConfigureGuard)
            {
                state.status_line = String::from(
                    "Configuration AI-Guard (Tab: champ · Espace: option · Ctrl+S: appliquer)",
                );
                state.command_drawer = Some(drawer);
            }
        }
        KeyCode::Char('A') => crate::spaces::terminals::open_selected_approval_form(state),
        KeyCode::Char('{') => crate::spaces::terminals::cycle_selected_approval(state, false),
        KeyCode::Char('}') => crate::spaces::terminals::cycle_selected_approval(state, true),
        KeyCode::Char('B') => crate::spaces::terminals::cycle_selected_backup(state),
        KeyCode::Char('w') => queue_set_settings(state),
        _ => return KeyFlow::Unhandled,
    }
    KeyFlow::Handled
}

fn parse_connector_account(i: usize, item: &Value) -> (ConnectorView, ConnectorExtras) {
    let account_id = item
        .get("account_id")
        .and_then(Value::as_str)
        .map_or_else(|| format!("acc-{i}"), sanitize_single_line);
    let provider = item
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("non fourni");
    let raw_client_profile = item
        .get("client_profile")
        .and_then(Value::as_str)
        .map(sanitize_single_line);
    let profile_ref = item
        .get("profile_ref")
        .and_then(Value::as_str)
        .map(sanitize_single_line)
        .filter(|s| !s.is_empty());
    let secret_ref_id = item
        .get("secret_ref_id")
        .and_then(Value::as_str)
        .map(sanitize_single_line)
        .filter(|s| !s.is_empty());
    let extras = ConnectorExtras {
        client_profile: raw_client_profile.clone(),
        profile_ref,
        secret_ref_id: secret_ref_id.clone(),
    };
    let explicit_auth = item.get("auth_mode").and_then(Value::as_str);
    let auth_mode = if provider == "notion"
        || explicit_auth == Some("secret_ref")
        || raw_client_profile.as_deref() == Some("internal_token")
        || secret_ref_id.is_some()
    {
        String::from("internal_token_secret_ref")
    } else {
        String::from("oauth_pkce")
    };
    let flow_state = item
        .get("status")
        .or_else(|| item.get("flow_state"))
        .and_then(Value::as_str)
        .map_or_else(|| String::from("unknown"), sanitize_single_line);
    let scopes = item
        .get("consented_scopes")
        .or_else(|| item.get("scopes"))
        .and_then(Value::as_array)
        .map_or_else(
            || {
                item.get("scope")
                    .and_then(Value::as_str)
                    .map(|raw| raw.split_whitespace().map(sanitize_single_line).collect())
                    .unwrap_or_default()
            },
            |s| {
                s.iter()
                    .filter_map(Value::as_str)
                    .map(sanitize_single_line)
                    .collect::<Vec<_>>()
            },
        );
    let changes_summary = item
        .get("changes_summary")
        .and_then(Value::as_str)
        .map(sanitize_single_line)
        .or_else(|| {
            secret_ref_id
                .as_deref()
                .map(|sr| format!("SecretRef: {sr}"))
        })
        .unwrap_or_else(|| String::from("non lu"));
    (
        ConnectorView {
            account_id,
            provider: sanitize_single_line(provider),
            auth_mode,
            flow_state,
            scopes,
            changes_summary,
            revision: Revision::new(item.get("revision").and_then(Value::as_u64).unwrap_or(0)),
        },
        extras,
    )
}

fn move_settings_selection(cfg: &mut SettingsState, code: KeyCode) -> bool {
    match cfg.pane {
        SettingsPane::ProvidersAndModels => {
            step_list_vim_navigation(&mut cfg.selected_provider, cfg.providers.len(), code)
        }
        SettingsPane::ConnectorsOAuth => {
            step_list_vim_navigation(&mut cfg.selected_connector, cfg.connectors.len(), code)
        }
        SettingsPane::GuardAndIsolation | SettingsPane::SecretsAndRecovery => false,
    }
}

fn open_secret_entry_modal(state: &mut TuiState) {
    let ascii = state.capabilities.ascii_only;
    let (ns, purpose, kind, target_kind, target_id) = state.spaces.settings.current_secret_target();
    state
        .spaces
        .settings
        .open_secret_import_full(ns, purpose, kind, target_kind, &target_id);
    state.inspector_open = true;
    state.mode = InputMode::SecretEntry;
    state.status_line = ascii_fold_opt(
        ascii,
        &format!(
            "Import secret masqué ({ns}/{target_id} — Tab: cible · Entrée: BeginSecretImport · Esc: annuler)"
        ),
    );
}

fn refresh_settings(state: &mut TuiState, transport: Transport<'_>) {
    let project_id = state.spaces.overview.selected_project;
    let scope = state.spaces.settings.provider_scope;
    let sent_profiles = state.spaces.settings.request_profiles(transport, scope);
    let _ = request_query(
        transport,
        OperationName::ListConnectorAccounts,
        None,
        Map::new(),
    );
    let _ = request_query(transport, OperationName::ReadGuardHealth, None, Map::new());
    let _ = state
        .spaces
        .settings
        .request_policy_summary(transport, project_id);
    let sent_settings = state
        .spaces
        .settings
        .request_settings(transport, project_id);
    if sent_profiles || sent_settings {
        state.spaces.settings.load_state = SpaceLoadState::Loading;
        state.status_line = ascii_fold_opt(
            state.capabilities.ascii_only,
            "Settings : lecture profils, connecteurs, AI-Guard, politique et réglages...",
        );
    } else {
        state.status_line = ascii_fold_opt(
            state.capabilities.ascii_only,
            "Transport indisponible : lecture Settings non émise",
        );
    }
}

pub(crate) fn canonical_connector_auth_mode(raw: &str) -> &'static str {
    if matches!(
        raw.trim(),
        "secret_ref" | "internal_token_secret_ref" | "internal_token"
    ) {
        "secret_ref"
    } else {
        "oauth_pkce"
    }
}

pub(crate) fn canonical_connector_client_profile(
    raw: Option<&str>,
    profile_ref: Option<&str>,
    is_secret_ref: bool,
) -> &'static str {
    if is_secret_ref {
        return "internal_token";
    }
    if raw == Some("bring_your_own") && profile_ref.is_some_and(|p| !p.trim().is_empty()) {
        return "bring_your_own";
    }
    "ovpt_official"
}

fn build_test_connector_payload(acc: &ConnectorView) -> Map<String, Value> {
    let mut payload = Map::new();
    payload.insert(
        String::from("connector_account_id"),
        Value::String(acc.account_id.clone()),
    );
    payload.insert(
        String::from("provider"),
        Value::String(acc.provider.clone()),
    );
    payload.insert(
        String::from("auth_mode"),
        Value::String(String::from(canonical_connector_auth_mode(&acc.auth_mode))),
    );
    payload.insert(String::from("bounded_check"), Value::Bool(true));
    payload.insert(String::from("max_items"), Value::from(10u64));
    payload
}

fn build_connect_account_parts(
    state: &TuiState,
    acc: &ConnectorView,
    extras: Option<&ConnectorExtras>,
    project_id: Option<ProjectId>,
) -> Result<(Uuid, Revision, Map<String, Value>), &'static str> {
    let is_secret_ref = acc.provider == "notion"
        || canonical_connector_auth_mode(&acc.auth_mode) == "secret_ref"
        || extras.and_then(|e| e.secret_ref_id.as_ref()).is_some();
    let mut payload = Map::new();
    payload.insert(
        String::from("provider"),
        Value::String(acc.provider.clone()),
    );
    if !acc.scopes.is_empty() {
        payload.insert(
            String::from("requested_scopes"),
            Value::Array(acc.scopes.iter().cloned().map(Value::String).collect()),
        );
    }
    if is_secret_ref {
        let resolved_secret = extras
            .and_then(|e| e.secret_ref_id.clone())
            .or_else(|| {
                state
                    .spaces
                    .settings
                    .secret_refs
                    .iter()
                    .find(|s| s.scope.starts_with("connector/") && s.status == "configured")
                    .map(|s| s.ref_id.clone())
            })
            .ok_or(
                "ConnectAccount (secret_ref) requiert d'abord un SecretRef configuré ('s' ou formulaire ConnectAccount)",
            )?;
        payload.insert(
            String::from("auth_mode"),
            Value::String(String::from("secret_ref")),
        );
        payload.insert(
            String::from("client_profile"),
            Value::String(String::from("internal_token")),
        );
        payload.insert(
            String::from("secret_ref_id"),
            Value::String(resolved_secret),
        );
        let (agg, rev) = if acc.revision > Revision::INITIAL {
            payload.insert(
                String::from("account_id"),
                Value::String(acc.account_id.clone()),
            );
            (
                resolve_aggregate_id(Some(&acc.account_id), project_id),
                acc.revision,
            )
        } else {
            (crate::backend::fresh_uuid(), Revision::INITIAL)
        };
        return Ok((agg, rev, payload));
    }
    let profile_ref = extras.and_then(|e| e.profile_ref.as_deref());
    let client_profile = canonical_connector_client_profile(
        extras.and_then(|e| e.client_profile.as_deref()),
        profile_ref,
        false,
    );
    payload.insert(
        String::from("auth_mode"),
        Value::String(String::from("oauth_pkce")),
    );
    payload.insert(
        String::from("client_profile"),
        Value::String(String::from(client_profile)),
    );
    if client_profile == "bring_your_own"
        && let Some(pref) = profile_ref
    {
        payload.insert(String::from("profile_ref"), Value::String(pref.to_owned()));
    }
    payload.insert(String::from("pkce"), Value::Bool(true));
    Ok((crate::backend::fresh_uuid(), Revision::INITIAL, payload))
}

fn queue_connector_action(state: &mut TuiState) {
    let Some(acc) = state
        .spaces
        .settings
        .connectors
        .get(state.spaces.settings.selected_connector)
        .cloned()
    else {
        state.status_line = String::from("Aucun connecteur sélectionné");
        return;
    };
    let extras = state
        .spaces
        .settings
        .connector_extras
        .get(&acc.account_id)
        .cloned();
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let op = if matches!(acc.flow_state.as_str(), "connected" | "active") {
        OperationName::TestConnectorAccount
    } else {
        OperationName::ConnectAccount
    };
    let (aggregate_id, revision, payload) = if op == OperationName::TestConnectorAccount {
        (
            resolve_aggregate_id(Some(&acc.account_id), project_id),
            acc.revision,
            build_test_connector_payload(&acc),
        )
    } else {
        match build_connect_account_parts(state, &acc, extras.as_ref(), project_id) {
            Ok(parts) => parts,
            Err(msg) => {
                state.status_line = String::from(msg);
                return;
            }
        }
    };
    let confirm = PendingConfirmation::new(
        op,
        format!("{} ({})", acc.account_id, acc.provider),
        "Connexion OAuth PKCE / SecretRef ou test passif du connecteur autorisé",
        project_id,
        aggregate_id,
        revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.settings.pending_confirm = Some(confirm);
}

fn queue_test_provider(state: &mut TuiState) {
    let Some(prof) = state
        .spaces
        .settings
        .providers
        .get(state.spaces.settings.selected_provider)
        .cloned()
    else {
        state.status_line = String::from("Aucun profil fournisseur sélectionné pour test");
        return;
    };
    let Some(receipt) = state
        .spaces
        .settings
        .configuration_receipts
        .get(&(prof.profile_id.clone(), prof.profile_version))
        .copied()
    else {
        state.status_line = String::from(
            "Reçu de configuration requis : Entrée pour lire la version avant validation",
        );
        return;
    };
    let mut payload = Map::new();
    payload.insert(
        String::from("profile_id"),
        Value::String(prof.profile_id.clone()),
    );
    payload.insert(
        String::from("profile_version"),
        Value::from(prof.profile_version),
    );
    payload.insert(
        String::from("phase"),
        Value::String(String::from("validate_config")),
    );
    payload.insert(String::from("capability_set"), Value::Array(Vec::new()));
    payload.insert(
        String::from("limits"),
        json!({
            "timeout_ms": 5000,
            "max_calls": 1,
            "max_output_tokens": 64,
            "max_cost_usd_micros": 0
        }),
    );
    let Some(locality @ ("local_only" | "approved_remote")) = prof.data_locality.as_deref() else {
        state.status_line =
            String::from("Localité du profil non fournie : relire sa version avant de tester");
        return;
    };
    payload.insert(
        String::from("locality"),
        Value::String(String::from(locality)),
    );
    payload.insert(
        String::from("mandate_ref"),
        Value::String(receipt.to_string()),
    );
    let project_id: Option<ProjectId> = state.spaces.settings.provider_scope;
    let aggregate_id = crate::backend::fresh_uuid();
    let confirm = PendingConfirmation::new(
        OperationName::TestProviderProfile,
        format!("{} (v{})", prof.profile_id, prof.profile_version),
        "Validation de configuration fournisseur (sans génération implicite)",
        project_id,
        aggregate_id,
        Revision::INITIAL,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.settings.pending_confirm = Some(confirm);
}

fn queue_chat_default(state: &mut TuiState, clear: bool) {
    let patch = if clear {
        json!({"operation":"clear"})
    } else {
        let Some(profile) = state
            .spaces
            .settings
            .providers
            .get(state.spaces.settings.selected_provider)
        else {
            state.status_line =
                String::from("Choisir un profil exact avant de le définir par défaut");
            return;
        };
        json!({"operation":"set","profile_id":profile.profile_id,"profile_version":profile.profile_version})
    };
    let project = state.spaces.overview.selected_project;
    let Some(aggregate) = project
        .map(|p| p.as_uuid())
        .or(state.authority_generation.map(|g| g.as_uuid()))
    else {
        state.status_line =
            String::from("Connexion et autorité requises pour définir le profil par défaut");
        return;
    };
    let (scope_kind, scope_id) = project.map_or_else(
        || ("user", "default".to_owned()),
        |p| ("project", p.to_string()),
    );
    let confirm = PendingConfirmation::new(
        OperationName::SetSettings,
        scope_id.clone(),
        if clear {
            "Effacer le profil préféré du chat"
        } else {
            "Définir ce profil exact pour le chat"
        },
        project,
        aggregate,
        state.spaces.settings.settings_revision,
        Map::from_iter([
            ("scope_kind".into(), json!(scope_kind)),
            ("scope_id".into(), json!(scope_id)),
            ("patch".into(), json!({"chat_default_profile":patch})),
        ]),
    );
    state.status_line = confirm.banner_line();
    state.spaces.settings.pending_confirm = Some(confirm);
}

/// Liste canonique des 20 fournisseurs ADR-28 (cloud natif, locaux modernes et auto-hébergés).
pub(crate) const ALL_PROVIDER_KINDS: [&str; 20] = [
    "openai",
    "anthropic",
    "google_gemini",
    "google_vertex",
    "mistral",
    "openrouter",
    "ollama",
    "lmstudio",
    "llama_cpp",
    "mlx",
    "ramalama",
    "localai",
    "jan",
    "vllm",
    "sglang",
    "tgi",
    "litellm",
    "openai_compatible",
    "anthropic_compatible",
    "aifm_relay",
];

#[derive(Clone, Copy)]
pub(crate) struct ProviderProfilePreset {
    pub(crate) dialect: &'static str,
    pub(crate) endpoint: &'static str,
    pub(crate) placement_class: &'static str,
    pub(crate) default_max_inflight: u64,
    pub(crate) is_local: bool,
    pub(crate) requires_secret_ref: bool,
    pub(crate) default_model: &'static str,
}

/// Options complémentaires facultatives de construction de `SetProviderProfile` (ADR-28).
#[derive(Debug, Clone, Default)]
pub(crate) struct ProviderProfileBuildOptions {
    pub(crate) endpoint_override: Option<String>,
    pub(crate) placement_override: Option<String>,
    pub(crate) max_inflight_override: Option<u64>,
    pub(crate) ca_cert_file: Option<String>,
    pub(crate) client_cert_file: Option<String>,
    pub(crate) client_key_file: Option<String>,
}

const fn cloud_preset(
    dialect: &'static str,
    endpoint: &'static str,
    default_model: &'static str,
) -> ProviderProfilePreset {
    ProviderProfilePreset {
        dialect,
        endpoint,
        placement_class: "external_cloud",
        default_max_inflight: 4,
        is_local: false,
        requires_secret_ref: true,
        default_model,
    }
}

const fn local_preset(
    dialect: &'static str,
    endpoint: &'static str,
    default_model: &'static str,
) -> ProviderProfilePreset {
    ProviderProfilePreset {
        dialect,
        endpoint,
        placement_class: "local_loopback",
        default_max_inflight: 1,
        is_local: true,
        requires_secret_ref: false,
        default_model,
    }
}

const fn self_hosted_preset(
    dialect: &'static str,
    endpoint: &'static str,
    default_max_inflight: u64,
    default_model: &'static str,
) -> ProviderProfilePreset {
    ProviderProfilePreset {
        dialect,
        endpoint,
        placement_class: "self_hosted_private",
        default_max_inflight,
        is_local: false,
        requires_secret_ref: false,
        default_model,
    }
}

const PROVIDER_PRESET_TABLE: &[(&str, ProviderProfilePreset)] = &[
    (
        "openai",
        cloud_preset(
            "openai_responses",
            "https://api.openai.com/v1",
            "gpt-6-luna",
        ),
    ),
    (
        "anthropic",
        cloud_preset(
            "anthropic_messages",
            "https://api.anthropic.com/v1",
            "claude-haiku-5-5",
        ),
    ),
    (
        "google_gemini",
        cloud_preset(
            "google_gemini_native",
            "https://generativelanguage.googleapis.com",
            "gemini-2.5-flash",
        ),
    ),
    (
        "google_vertex",
        cloud_preset(
            "google_gemini_native",
            "https://europe-west4-aiplatform.googleapis.com/v1/projects/PROJECT/locations/europe-west4/publishers/google",
            "gemini-2.5-flash",
        ),
    ),
    (
        "mistral",
        cloud_preset(
            "openai_chat_completions",
            "https://api.mistral.ai/v1",
            "mistral-large-latest",
        ),
    ),
    (
        "openrouter",
        cloud_preset(
            "openai_chat_completions",
            "https://openrouter.ai/api/v1",
            "google/gemini-2.5-pro",
        ),
    ),
    (
        "ollama",
        local_preset("ollama_chat", "http://127.0.0.1:11434", "qwen3:8b"),
    ),
    (
        "lmstudio",
        local_preset(
            "openai_chat_completions",
            "http://127.0.0.1:1234/v1",
            "qwen3-8b-instruct",
        ),
    ),
    (
        "llama_cpp",
        local_preset(
            "openai_chat_completions",
            "http://127.0.0.1:8080/v1",
            "qwen3-8b-q4_k_m.gguf",
        ),
    ),
    (
        "mlx",
        local_preset(
            "openai_chat_completions",
            "http://127.0.0.1:8080/v1",
            "mlx-community/Qwen3-8B-4bit",
        ),
    ),
    (
        "ramalama",
        local_preset(
            "openai_chat_completions",
            "http://127.0.0.1:8080/v1",
            "qwen3:8b",
        ),
    ),
    (
        "localai",
        local_preset(
            "openai_chat_completions",
            "http://127.0.0.1:8080/v1",
            "qwen3-8b",
        ),
    ),
    (
        "jan",
        local_preset(
            "openai_chat_completions",
            "http://127.0.0.1:1337/v1",
            "qwen3-8b",
        ),
    ),
    (
        "vllm",
        self_hosted_preset(
            "openai_chat_completions",
            "https://vllm.internal/v1",
            4,
            "Qwen/Qwen3-32B",
        ),
    ),
    (
        "sglang",
        self_hosted_preset(
            "openai_chat_completions",
            "https://sglang.internal/v1",
            4,
            "Qwen/Qwen3-32B",
        ),
    ),
    (
        "tgi",
        self_hosted_preset(
            "openai_chat_completions",
            "https://tgi.internal/v1",
            4,
            "tgi",
        ),
    ),
    (
        "litellm",
        self_hosted_preset(
            "openai_chat_completions",
            "https://litellm.internal/v1",
            4,
            "gemini-2.5-flash",
        ),
    ),
    (
        "openai_compatible",
        self_hosted_preset(
            "openai_chat_completions",
            "https://llm.internal/v1",
            2,
            "custom-model",
        ),
    ),
    (
        "anthropic_compatible",
        self_hosted_preset(
            "anthropic_messages",
            "https://anthropic-proxy.internal/v1",
            2,
            "claude-sonnet-5-0",
        ),
    ),
    (
        "aifm_relay",
        self_hosted_preset(
            "openai_chat_completions",
            "https://aifm-c14.internal/internal/v1/worker-missions/llm-relay",
            2,
            "aifm-managed",
        ),
    ),
];

pub(crate) fn provider_profile_preset(kind: &str) -> ProviderProfilePreset {
    PROVIDER_PRESET_TABLE
        .iter()
        .find_map(|(k, preset)| (*k == kind).then_some(*preset))
        .unwrap_or_else(|| local_preset("ollama_chat", "http://127.0.0.1:11434", "qwen3:8b"))
}

fn build_optional_tls_object(options: &ProviderProfileBuildOptions) -> Option<Value> {
    let mut tls = Map::new();
    for (key, value) in [
        ("ca_cert_file", options.ca_cert_file.as_deref()),
        ("client_cert_file", options.client_cert_file.as_deref()),
        ("client_key_file", options.client_key_file.as_deref()),
    ] {
        if let Some(path) = value.map(str::trim).filter(|s| !s.is_empty()) {
            tls.insert(String::from(key), Value::String(path.to_owned()));
        }
    }
    (!tls.is_empty()).then_some(Value::Object(tls))
}

fn default_provider_pricing(effective_placement: &str, requires_secret_ref: bool) -> Value {
    let use_none_local = !requires_secret_ref
        && matches!(
            effective_placement,
            "local_loopback" | "self_hosted_private"
        );
    if use_none_local {
        json!({ "kind": "none_local" })
    } else {
        json!({
            "kind": "user_declared",
            "entry": {
                "currency": "USD",
                "input_micros_per_million": null,
                "cached_input_micros_per_million": null,
                "cache_write_micros_per_million": null,
                "output_micros_per_million": null,
                "observed_at_ms": 0,
                "valid_until_ms": 0,
                "source_url": null
            },
            "stale_policy": "warn"
        })
    }
}

pub(crate) fn build_set_provider_profile_payload_with_options(
    provider_kind: String,
    model: String,
    auth: Value,
    locality: &str,
    preset: &ProviderProfilePreset,
    options: &ProviderProfileBuildOptions,
) -> Map<String, Value> {
    let endpoint = options
        .endpoint_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(preset.endpoint)
        .to_owned();
    let effective_placement = options
        .placement_override
        .as_deref()
        .filter(|s| {
            matches!(
                *s,
                "local_loopback" | "self_hosted_private" | "external_cloud"
            )
        })
        .unwrap_or(preset.placement_class);
    let effective_locality =
        if effective_placement == "local_loopback" && locality != "approved_remote" {
            "local_only"
        } else {
            "approved_remote"
        };
    let max_inflight = options
        .max_inflight_override
        .unwrap_or(preset.default_max_inflight)
        .clamp(1, 50);
    let mut payload = Map::from_iter([
        (String::from("provider_kind"), Value::String(provider_kind)),
        (
            String::from("dialect"),
            json!({ "kind": preset.dialect, "version": 1 }),
        ),
        (String::from("endpoint"), Value::String(endpoint)),
        (String::from("model"), Value::String(model)),
        (
            String::from("locality"),
            Value::String(String::from(effective_locality)),
        ),
        (
            String::from("placement_class"),
            Value::String(String::from(effective_placement)),
        ),
        (
            String::from("server_management"),
            Value::String(String::from("user_managed")),
        ),
        (String::from("auth"), auth),
        (
            String::from("limits"),
            json!({
                "max_inflight": max_inflight,
                "connect_timeout_ms": 2000,
                "queue_timeout_ms": 5000,
                "load_timeout_ms": 15000,
                "first_token_timeout_ms": 15000,
                "generation_timeout_ms": 60000
            }),
        ),
        (String::from("declared_capabilities"), json!(["chat"])),
        (
            String::from("pricing"),
            default_provider_pricing(effective_placement, preset.requires_secret_ref),
        ),
    ]);
    if let Some(tls) = build_optional_tls_object(options) {
        payload.insert(String::from("tls"), tls);
    }
    payload
}

fn queue_set_provider_profile(state: &mut TuiState) {
    let selected = state
        .spaces
        .settings
        .providers
        .get(state.spaces.settings.selected_provider)
        .cloned();
    let (profile_id, revision, provider_kind, model, secret_ref, explicit_local, placement) =
        match selected {
            Some(p) => {
                let pk = if ALL_PROVIDER_KINDS.contains(&p.provider_kind.as_str()) {
                    p.provider_kind
                } else {
                    String::from("ollama")
                };
                (
                    p.profile_id,
                    p.revision,
                    pk,
                    p.model,
                    p.secret_ref,
                    p.data_locality,
                    p.placement,
                )
            }
            None => (
                crate::backend::fresh_uuid().to_string(),
                Revision::INITIAL,
                String::from("ollama"),
                String::from("qwen3:8b"),
                None,
                Some(String::from("local_only")),
                Some(String::from("local_loopback")),
            ),
        };
    let preset = provider_profile_preset(&provider_kind);
    let auth = match secret_ref {
        Some(sr) => json!({ "kind": "secret_ref", "secret_ref": sr }),
        None if preset.requires_secret_ref => {
            state.status_line = format!(
                "SetProviderProfile ({provider_kind}) requiert d'abord un SecretRef configuré ('s')"
            );
            return;
        }
        None => json!({ "kind": "none" }),
    };
    let Some(locality @ ("local_only" | "approved_remote")) = explicit_local.as_deref() else {
        state.status_line =
            String::from("Localité du profil non fournie : relire sa version avant de le modifier");
        return;
    };
    let extras = state.spaces.settings.provider_extras.get(&profile_id);
    let options = ProviderProfileBuildOptions {
        endpoint_override: extras.and_then(|e| e.endpoint.clone()),
        placement_override: placement,
        max_inflight_override: extras.and_then(|e| e.max_inflight),
        ..ProviderProfileBuildOptions::default()
    };
    let payload = build_set_provider_profile_payload_with_options(
        provider_kind,
        model,
        auth,
        locality,
        &preset,
        &options,
    );

    let project_id: Option<ProjectId> = state.spaces.settings.provider_scope;
    let aggregate_id = resolve_aggregate_id(Some(&profile_id), project_id);
    let confirm = PendingConfirmation::new(
        OperationName::SetProviderProfile,
        profile_id,
        "Enregistrer la révision de profil fournisseur (vérification serveur requise)",
        project_id,
        aggregate_id,
        revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.settings.pending_confirm = Some(confirm);
}

fn queue_toggle_isolation(state: &mut TuiState) {
    let Some(lineage) = state.authority_generation else {
        state.status_line =
            String::from("Lignée d'autorité absente (Hello requis avant SetPolicy)");
        return;
    };
    let target_mode = match state.spaces.settings.isolation_mode {
        Some(IsolationMode::Strict) => "standard",
        Some(IsolationMode::Standard) | None => "strict",
    };
    let mut payload = Map::new();
    payload.insert(
        String::from("scope_kind"),
        Value::String(String::from("global")),
    );
    payload.insert(
        String::from("scope_id"),
        Value::String(String::from("global")),
    );
    payload.insert(
        String::from("isolation_mode"),
        Value::String(String::from(target_mode)),
    );
    payload.insert(
        String::from("policy_version"),
        Value::String(String::from("unleash.security.v1")),
    );
    payload.insert(
        String::from("reason"),
        Value::String(String::from("Changement explicite depuis TUI Settings")),
    );
    let confirm = PendingConfirmation::new(
        OperationName::SetPolicy,
        format!("global -> {target_mode}"),
        "Basculer le mode d'isolation effectif (standard vs strict)",
        None,
        lineage.as_uuid(),
        state.spaces.settings.policy_revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.settings.pending_confirm = Some(confirm);
}

fn queue_configure_guard(state: &mut TuiState) {
    let Some(lineage) = state.authority_generation else {
        state.status_line =
            String::from("Lignée d'autorité absente (Hello requis avant ConfigureGuard)");
        return;
    };
    let mut payload = Map::new();
    payload.insert(
        String::from("config"),
        json!({
            "config_id": "default",
            "guard_mode": "broker_only",
            "endpoint": null,
            "transport": "none",
            "secret_ref_id": null,
            "evaluate_timeout_ms": 2000,
            "health_check_interval_s": 30,
            "decision_cache_max_age_s": 300,
            "fallback_policy_ref": null,
            "guard_mapping_profile": "none_accepted",
            "reason": "Configuration AI-Guard broker_only depuis TUI Settings"
        }),
    );
    let confirm = PendingConfirmation::new(
        OperationName::ConfigureGuard,
        "default (broker_only)",
        "Configurer AI-Guard en mode broker_only sans endpoint externe",
        None,
        lineage.as_uuid(),
        state.spaces.settings.policy_revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.settings.pending_confirm = Some(confirm);
}

fn queue_set_settings(state: &mut TuiState) {
    let Some(lineage) = state.authority_generation else {
        state.status_line =
            String::from("Lignée d'autorité absente (Hello requis avant SetSettings)");
        return;
    };
    let current_limit = state.spaces.settings.execution_pool_limit.unwrap_or(5);
    let next_limit = if current_limit >= 10 { 5 } else { 10 };
    let mut payload = Map::new();
    payload.insert(
        String::from("scope_kind"),
        Value::String(String::from("user")),
    );
    payload.insert(
        String::from("scope_id"),
        Value::String(String::from("default")),
    );
    let pool = &state.spaces.settings.execution_pool;
    payload.insert(
        String::from("patch"),
        json!({
            "confirm_retention_shortening": false,
            "execution_pool": {
                "max_active_executions": next_limit,
                "control_reserve_mode": pool.control_reserve_mode,
                "control_reserved_units": pool.control_reserved_units,
                "control_burst_limit": pool.control_burst_limit,
                "checkpoint_escalation_s": pool.checkpoint_escalation_s,
                "project_weight": pool.project_weight
            }
        }),
    );
    let confirm = PendingConfirmation::new(
        OperationName::SetSettings,
        format!("user/default max_active_executions={next_limit}"),
        "Mettre à jour la capacité du pool d'admission (plafond 50)",
        None,
        lineage.as_uuid(),
        state.spaces.settings.settings_revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.settings.pending_confirm = Some(confirm);
}

/// Dessine l'espace `Settings` (`120x40` multi-panneaux, `80x24` compact).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let Some((hdr, body, hints)) = split_space_frame(area) else {
        return;
    };
    let cfg = &state.spaces.settings;
    let caps = &state.capabilities;

    draw_space_header_bar(
        frame,
        hdr,
        "Settings",
        "Fournisseurs, Connecteurs OAuth PKCE, AI-Guard & Secrets",
        &cfg.load_state,
        caps,
    );

    let prov_rows = provider_rows(cfg, caps.ascii_only);
    let conn_rows = connector_rows(cfg, caps.ascii_only);
    let guard_lines = guard_and_secrets_lines(state, state.mode == InputMode::SecretEntry);

    if area.width >= 100 {
        draw_wide(frame, body, state, &prov_rows, &conn_rows, guard_lines);
    } else {
        draw_narrow(frame, body, state, &prov_rows, &conn_rows, guard_lines);
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l/Tab: panneau · r: relire · p: portée profils · Entrée: sonde · d/D: profil préféré/effacer · t/s: SecretImport · o: Connect · v/u: Profil · m: Isolation · g/G: Guard · A: Approuver · w: Pool",
        caps,
    );
}

fn locality_label(value: Option<&str>, ascii: bool) -> String {
    ascii_fold_opt(
        ascii,
        match value {
            Some("local_only") => "Local uniquement",
            Some("approved_remote") => "Distant autorisé",
            _ => "Localité non fournie",
        },
    )
}

fn placement_badge(placement: Option<&str>, locality: Option<&str>) -> Option<&'static str> {
    match placement {
        Some("local_loopback") => Some("local"),
        Some("self_hosted_private") => Some("self-hosted"),
        Some("external_cloud") => Some("cloud"),
        _ if locality == Some("local_only") => Some("local"),
        _ => None,
    }
}

fn provider_rows(cfg: &SettingsState, ascii: bool) -> Vec<String> {
    let sep = if ascii { "|" } else { "·" };
    cfg.providers
        .iter()
        .map(|p| {
            let dialect = p.dialect.as_deref().unwrap_or("non lu");
            let local_tag = locality_label(p.data_locality.as_deref(), ascii);
            let placement_tag = placement_badge(p.placement.as_deref(), p.data_locality.as_deref())
                .map_or_else(String::new, |b| format!(" [{b}]"));
            let tls_tag = cfg.provider_extras.get(&p.profile_id).map_or_else(
                String::new,
                |extras| match (extras.tls_ca_configured, extras.tls_mtls_configured) {
                    (true, true) => String::from(" [CA+mTLS]"),
                    (true, false) => String::from(" [CA]"),
                    (false, true) => String::from(" [mTLS]"),
                    (false, false) => String::new(),
                },
            );
            let health = p.latest_probe_outcome.as_ref().map_or_else(
                || {
                    p.health
                        .as_deref()
                        .map_or_else(|| ascii_fold_opt(ascii, "non testé"), str::to_owned)
                },
                |probe| probe.summary(ascii),
            );
            let short_id: String = p.profile_id.chars().take(8).collect();
            format!(
                "{}:{} ({}) [{}]{placement_tag}{tls_tag} {short_id} {sep} {local_tag} {sep} {health} {sep} {dialect}",
                p.provider_kind, p.model, p.profile_version_ref, p.qualification
            )
        })
        .collect()
}

fn connector_rows(cfg: &SettingsState, ascii: bool) -> Vec<String> {
    let sep = if ascii { "|" } else { "·" };
    cfg.connectors
        .iter()
        .map(|c| {
            let status_lbl = match c.flow_state.as_str() {
                "active" | "connected" => ascii_fold_opt(ascii, "actif"),
                "revoked" => ascii_fold_opt(ascii, "révoqué"),
                "expired" => ascii_fold_opt(ascii, "expiré"),
                "user_action_required" => String::from("action requise"),
                other => other.to_owned(),
            };
            let auth_lbl = if c.provider == "notion" || c.auth_mode == "internal_token_secret_ref" {
                "Notion: SecretRef"
            } else {
                c.auth_mode.as_str()
            };
            let scopes_lbl = if c.scopes.is_empty() {
                ascii_fold_opt(ascii, "aucune portée")
            } else {
                c.scopes.join(",")
            };
            let short_id: String = c.account_id.chars().take(8).collect();
            format!(
                "{} [{status_lbl}] {scopes_lbl} {sep} {auth_lbl} ({short_id})",
                c.provider
            )
        })
        .collect()
}

fn selected_provider_lines(cfg: &SettingsState, ascii: bool) -> Vec<Line<'static>> {
    let Some(profile) = cfg.providers.get(cfg.selected_provider) else {
        return Vec::new();
    };
    let mut lines = vec![Line::from(locality_label(
        profile.data_locality.as_deref(),
        ascii,
    ))];
    if let Some(badge) = placement_badge(
        profile.placement.as_deref(),
        profile.data_locality.as_deref(),
    ) {
        lines.push(Line::from(format!("Placement : {badge}")));
    }
    if let Some(extras) = cfg.provider_extras.get(&profile.profile_id) {
        let mut meta = Vec::new();
        if let Some(inflight) = extras.max_inflight {
            meta.push(format!("max_inflight={inflight}"));
        }
        match (extras.tls_ca_configured, extras.tls_mtls_configured) {
            (true, true) => meta.push(ascii_fold_opt(ascii, "TLS: CA privée + mTLS")),
            (true, false) => meta.push(ascii_fold_opt(ascii, "TLS: CA privée")),
            (false, true) => meta.push(String::from("TLS: mTLS")),
            (false, false) => {}
        }
        if !meta.is_empty() {
            let sep = if ascii { " | " } else { " · " };
            lines.push(Line::from(meta.join(sep)));
        }
        if !extras.declared_capabilities.is_empty() {
            lines.push(Line::from(format!(
                "{} : {}",
                ascii_fold_opt(ascii, "Capacités"),
                extras.declared_capabilities.join(", ")
            )));
        }
    }
    if let Some(probe) = &profile.latest_probe_outcome {
        lines.extend(probe.lines(ascii, false));
    } else {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Issue de sonde non fournie",
        )));
    }
    if cfg.chat_default_profile.as_ref().is_some_and(|p| {
        p.get("profile_id").and_then(Value::as_str) == Some(profile.profile_id.as_str())
            && p.get("profile_version").and_then(Value::as_u64) == Some(profile.profile_version)
    }) {
        lines.push(Line::from(ascii_fold_opt(ascii, "Préféré pour le chat")));
    }
    if let Some(dialect) = &profile.dialect {
        lines.push(Line::from(dialect.clone()));
    }
    lines
}

fn draw_wide(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    prov_rows: &[String],
    conn_rows: &[String],
    guard_lines: Vec<Line<'static>>,
) {
    let cfg = &state.spaces.settings;
    let caps = &state.capabilities;
    let (left, center, right) =
        split_wide_columns(body, state.inspector_open, (34, 34, 32), (50, 50));
    if let Some(area) = left {
        let sections = ratatui::layout::Layout::vertical([
            ratatui::layout::Constraint::Min(3),
            ratatui::layout::Constraint::Length(8),
        ])
        .split(area);
        draw_text_panel(
            frame,
            sections.get(1).copied().unwrap_or_default(),
            " Profil sélectionné ",
            selected_provider_lines(cfg, caps.ascii_only),
            false,
            caps,
        );
        let area = sections.first().copied().unwrap_or_default();
        draw_selectable_list(
            frame,
            area,
            &SelectableList {
                title: " Profils Fournisseurs & Modèles ",
                rows: prov_rows,
                selected: cfg.selected_provider,
                focused: cfg.pane == SettingsPane::ProvidersAndModels,
                empty_label: "Aucun profil configuré (r: ListProviderProfiles)",
            },
            caps,
        );
    }
    if let Some(area) = center {
        draw_selectable_list(
            frame,
            area,
            &SelectableList {
                title: " Connecteurs (Drive/OneDrive PKCE, Notion) ",
                rows: conn_rows,
                selected: cfg.selected_connector,
                focused: cfg.pane == SettingsPane::ConnectorsOAuth,
                empty_label: "Aucun connecteur configuré",
            },
            caps,
        );
    }
    if let Some(area) = right {
        draw_text_panel(
            frame,
            area,
            " AI-Guard, Isolation & Secrets ",
            guard_lines,
            matches!(
                cfg.pane,
                SettingsPane::GuardAndIsolation | SettingsPane::SecretsAndRecovery
            ),
            caps,
        );
    }
}

fn draw_narrow(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    prov_rows: &[String],
    conn_rows: &[String],
    guard_lines: Vec<Line<'static>>,
) {
    let cfg = &state.spaces.settings;
    let caps = &state.capabilities;
    match cfg.pane {
        SettingsPane::ProvidersAndModels => {
            let sections = ratatui::layout::Layout::vertical([
                ratatui::layout::Constraint::Min(3),
                ratatui::layout::Constraint::Length(8),
            ])
            .split(body);
            draw_text_panel(
                frame,
                sections.get(1).copied().unwrap_or_default(),
                " Profil sélectionné ",
                selected_provider_lines(cfg, caps.ascii_only),
                false,
                caps,
            );
            draw_selectable_list(
                frame,
                sections.first().copied().unwrap_or_default(),
                &SelectableList {
                    title: " Profils Fournisseurs & Modèles ",
                    rows: prov_rows,
                    selected: cfg.selected_provider,
                    focused: true,
                    empty_label: "Aucun profil configuré (r: ListProviderProfiles)",
                },
                caps,
            );
        }
        SettingsPane::ConnectorsOAuth => draw_selectable_list(
            frame,
            body,
            &SelectableList {
                title: " Connecteurs (Drive/OneDrive PKCE, Notion) ",
                rows: conn_rows,
                selected: cfg.selected_connector,
                focused: true,
                empty_label: "Aucun connecteur configuré",
            },
            caps,
        ),
        SettingsPane::GuardAndIsolation | SettingsPane::SecretsAndRecovery => {
            draw_text_panel(
                frame,
                body,
                " AI-Guard, Isolation & Secrets ",
                guard_lines,
                true,
                caps,
            );
        }
    }
}

fn project_scope_lines(state: &TuiState) -> Vec<Line<'static>> {
    let ascii = state.capabilities.ascii_only;
    let Some(pid) = state.spaces.overview.selected_project else {
        return vec![Line::from("Projet : global (tous projets)")];
    };
    let name = state
        .spaces
        .overview
        .projects
        .iter()
        .find(|p| p.project_id == pid)
        .map_or_else(
            || ascii_fold_opt(ascii, "projet sélectionné"),
            |p| sanitize_single_line(&p.name),
        );
    vec![
        Line::from(format!("Projet : {name}")),
        Line::from(pid.to_string()),
    ]
}

fn guard_and_secrets_lines(state: &TuiState, secret_entry: bool) -> Vec<Line<'static>> {
    let cfg = &state.spaces.settings;
    let ascii = state.capabilities.ascii_only;
    let sep = if ascii { "|" } else { "·" };
    let mut lines = guard_status_summary_lines(state, cfg, ascii);
    append_connector_and_backup_lines(
        &mut lines,
        cfg,
        state.spaces.terminals.selected_backup_entry(),
        ascii,
        sep,
    );
    if let Some(notice) = &cfg.pending_retention_notice {
        lines.push(Line::from(format!(
            "{} : {notice}",
            ascii_fold_opt(ascii, "Préavis rétention")
        )));
    }
    if secret_entry && let Some(prompt) = &cfg.secret_prompt {
        let mask = "*".repeat(prompt.masked_len.min(64));
        lines.push(Line::from(format!(
            "[SAISIE MASQUEE] {}/{}/{}/{}: [{mask}] ({}: BeginSecretImport, Esc: annuler)",
            prompt.namespace,
            prompt.purpose,
            prompt.secret_kind,
            prompt.target_id,
            ascii_fold_opt(ascii, "Entrée")
        )));
    }
    if let Some(confirm) = &cfg.pending_confirm {
        lines.push(Line::from(ascii_fold_opt(ascii, &confirm.banner_line())));
    }
    if let Some(tracked) = &cfg.tracked_command {
        lines.push(Line::from(tracked.status_line_for(ascii)));
    }
    if let Some(secret_err) = &cfg.last_secret_error {
        lines.push(Line::from(ascii_fold_opt(ascii, secret_err)));
    }
    lines.extend(crate::spaces::terminals::approval_lines(
        &state.spaces.terminals.approvals,
        state.spaces.terminals.selected_approval,
        ascii,
    ));
    lines
}

fn guard_status_summary_lines(
    state: &TuiState,
    cfg: &SettingsState,
    ascii: bool,
) -> Vec<Line<'static>> {
    let mode_label = cfg.guard_health.guard_mode.as_deref().unwrap_or("non lu");
    let map_label = cfg
        .guard_health
        .guard_mapping_profile
        .as_deref()
        .unwrap_or("non lu");
    let iso_label = ascii_fold_opt(
        ascii,
        cfg.isolation_mode
            .map_or("non lu", IsolationMode::description),
    );
    let ret_label = cfg
        .retention_summary
        .as_deref()
        .unwrap_or("non lue (ReadSettings)");
    let pool_label = cfg
        .execution_pool_limit
        .map_or_else(|| String::from("non lu"), |v| format!("{v} slots"));
    let (ns, purpose, kind, _, target_id) = cfg.current_secret_target();
    let mut lines = project_scope_lines(state);
    lines.extend([
        Line::from(format!(
            "AI-Guard : {}",
            ascii_fold_opt(ascii, &cfg.guard_health.status)
        )),
        Line::from(format!(
            "Mode ('G': cfg) : {mode_label} | Map : {map_label}"
        )),
        Line::from(format!(
            "{} : {} | Approbations : {} | Garanties : +{} / -{}",
            ascii_fold_opt(ascii, "Capacités"),
            if cfg.guard_health.capabilities.is_empty() {
                String::from("aucune")
            } else {
                cfg.guard_health.capabilities.join(",")
            },
            cfg.guard_health
                .pending_approvals
                .max(state.spaces.terminals.approvals.len()),
            cfg.guard_health.present_guarantees.len(),
            cfg.guard_health.missing_guarantees.len()
        )),
        Line::from(format!(
            "Isolation (ReadPolicySummary) : {iso_label} (susp {}, {} {})",
            cfg.active_suspensions,
            ascii_fold_opt(ascii, "rév"),
            cfg.active_revocations
        )),
        Line::from(format!(
            "{} : {ret_label} | Pool : {pool_label} (rev {})",
            ascii_fold_opt(ascii, "Rétention"),
            cfg.settings_revision.as_u64()
        )),
        Line::from(format!(
            "SecretRefs : {} | Cible import ('t') : {ns}/{purpose} ({kind}) -> {target_id}",
            cfg.secret_refs.len()
        )),
    ]);
    lines
}

fn append_connector_and_backup_lines(
    lines: &mut Vec<Line<'static>>,
    cfg: &SettingsState,
    backup: Option<&crate::spaces::terminals::BackupEntry>,
    ascii: bool,
    sep: &str,
) {
    if let Some(conn) = cfg.connectors.get(cfg.selected_connector) {
        let scopes = if conn.scopes.is_empty() {
            String::from("aucune")
        } else {
            conn.scopes.join(", ")
        };
        lines.push(Line::from(format!(
            "Connecteur : {} ({}) {sep} {}",
            conn.provider, conn.auth_mode, conn.flow_state
        )));
        lines.push(Line::from(format!(
            "{} : {scopes}",
            ascii_fold_opt(ascii, "Portées")
        )));
    }
    if let Some(backup) = backup {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Sauvegarde sélectionnée ('B'):",
        )));
        lines.push(Line::from(backup.backup_id.clone()));
        lines.push(Line::from(format!(
            "validation: {}",
            backup.validation_status
        )));
        lines.push(Line::from(format!(
            "{}: {}",
            ascii_fold_opt(ascii, "lignée"),
            backup.lineage_status
        )));
    }
}

/// Lignes de `Settings` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let cfg = &state.spaces.settings;
    let ascii = state.capabilities.ascii_only;
    let mut lines = vec![Line::from(format!(
        "{} : {}",
        ascii_fold_opt(ascii, "État Settings"),
        cfg.load_state.summary_for(ascii)
    ))];
    lines.extend(project_scope_lines(state));
    if let Some(default) = &cfg.chat_default_profile {
        lines.push(Line::from(sanitize_single_line(&format!(
            "Profil préféré du chat : {} v{}",
            default
                .get("profile_id")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            default
                .get("profile_version")
                .map_or_else(|| "?".into(), Value::to_string)
        ))));
    }
    lines.push(Line::from(format!(
        "Fournisseurs : {}",
        cfg.providers.len()
    )));
    for (idx, p) in cfg.providers.iter().enumerate() {
        let mark = if idx == cfg.selected_provider {
            "> "
        } else {
            "  "
        };
        let badge = placement_badge(p.placement.as_deref(), p.data_locality.as_deref())
            .map_or_else(String::new, |b| format!(" [{b}]"));
        lines.push(Line::from(format!(
            "{mark}{} ({}) [{}|{}]{badge} {} qual={}",
            p.profile_id,
            p.profile_version_ref,
            p.provider_kind,
            p.model,
            locality_label(p.data_locality.as_deref(), ascii),
            p.qualification,
        )));
        if let Some(probe) = &p.latest_probe_outcome {
            lines.extend(probe.lines(ascii, true));
        }
    }
    lines.push(Line::from(format!(
        "Connecteurs : {}",
        cfg.connectors.len()
    )));
    for (idx, c) in cfg.connectors.iter().enumerate() {
        let mark = if idx == cfg.selected_connector {
            "> "
        } else {
            "  "
        };
        lines.push(Line::from(format!(
            "{mark}{} ({}) [{}|{}] scopes:{}",
            c.account_id,
            c.provider,
            c.auth_mode,
            c.flow_state,
            c.scopes.join(",")
        )));
    }
    lines.extend(guard_and_secrets_lines(
        state,
        state.mode == InputMode::SecretEntry,
    ));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        BackendCommand, BackendUpdate, apply_backend_update_with_transport, handle_terminal_event,
    };
    use crate::render_once;
    use crate::state::Space;
    use crate::terminal::TerminalCapabilities;
    use crossterm::event::Event;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc;

    fn key_event(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn drain_commands(rx: &mut mpsc::Receiver<BackendCommand>) -> Vec<BackendCommand> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            out.push(cmd);
        }
        out
    }

    fn buffer_text(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn policy_summary_answer(mode: &str) -> BackendUpdate {
        BackendUpdate::QueryAnswered {
            operation: OperationName::ReadPolicySummary,
            project_id: None,
            result: json!({
                "effective_isolation_mode": mode,
                "global_policy": { "revision": 1 },
                "active_suspensions_count": 0,
                "active_revocations_count": 0,
            }),
            watermark: None,
        }
    }

    fn projects_snapshot_answer(alpha: ProjectId, beta: ProjectId) -> BackendUpdate {
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetStateSnapshot,
            project_id: None,
            result: json!({
                "daemon": { "mode": "ready" },
                "projects": [
                    { "project_id": alpha, "name": "alpha", "state": "active", "revision": 1 },
                    { "project_id": beta, "name": "beta", "state": "active", "revision": 1 }
                ],
                "missions": []
            }),
            watermark: None,
        }
    }

    #[test]
    fn q19_early_settings_open_before_project_load_refreshes_policy_for_selected_project() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        state.set_live_auto_fetch(true);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(32);
        let transport = Some(&cmd_tx);
        let mut term = Terminal::new(TestBackend::new(120, 40)).expect("TestBackend 120x40");
        let alpha = ProjectId::from_u128(0xA1FA_0001);
        let beta = ProjectId::from_u128(0xBE7A_0002);

        apply_backend_update_with_transport(
            &mut state,
            BackendUpdate::Connected { cursor: None },
            transport,
        );
        let _ = drain_commands(&mut cmd_rx);

        // 1. L'utilisateur ouvre Settings tôt au démarrage avant que GetStateSnapshot sélectionne `alpha`.
        handle_terminal_event(&mut state, key_event(KeyCode::Char('0')), transport);
        assert_eq!(state.active_space, Space::Settings);
        let early_queries = drain_commands(&mut cmd_rx);
        assert!(early_queries.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::ReadPolicySummary,
                project_id: None,
                ..
            }
        )));

        // Le daemon répond à la lecture globale (`standard`).
        apply_backend_update_with_transport(
            &mut state,
            policy_summary_answer("standard"),
            transport,
        );
        assert_eq!(
            state.spaces.settings.isolation_mode,
            Some(IsolationMode::Standard)
        );

        // 2. GetStateSnapshot arrive et auto-sélectionne `alpha`.
        apply_backend_update_with_transport(
            &mut state,
            projects_snapshot_answer(alpha, beta),
            transport,
        );
        assert_eq!(state.spaces.overview.selected_project, Some(alpha));
        assert_eq!(
            state.spaces.settings.isolation_mode, None,
            "l'isolation globale standard périmée doit être invalidée sous l'en-tête alpha"
        );

        render_once(&mut term, &mut state).expect("render settings transitional");
        let mid_screen = buffer_text(&term);
        assert!(mid_screen.contains("Projet : alpha"));
        assert!(
            !mid_screen.contains("standard (attention"),
            "ne doit jamais afficher l'ancienne politique standard sous alpha : {mid_screen}"
        );

        let refresh_queries = drain_commands(&mut cmd_rx);
        assert!(
            refresh_queries.iter().any(|c| matches!(
                c,
                BackendCommand::Query {
                    operation: OperationName::ReadPolicySummary,
                    project_id: Some(pid),
                    ..
                } if *pid == alpha
            )),
            "changement automatique vers alpha doit réémettre ReadPolicySummary(alpha) : {refresh_queries:?}"
        );

        // La réponse scopée alpha (`strict`) arrive.
        apply_backend_update_with_transport(&mut state, policy_summary_answer("strict"), transport);
        assert_eq!(
            state.spaces.settings.isolation_mode,
            Some(IsolationMode::Strict)
        );
    }

    #[test]
    fn q19_late_global_policy_response_is_discarded_after_project_selected_and_switch_refreshes() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        state.set_live_auto_fetch(true);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(32);
        let transport = Some(&cmd_tx);
        let alpha = ProjectId::from_u128(0xA1FA_1001);
        let beta = ProjectId::from_u128(0xBE7A_1002);

        apply_backend_update_with_transport(
            &mut state,
            BackendUpdate::Connected { cursor: None },
            transport,
        );
        let _ = drain_commands(&mut cmd_rx);

        // Ouverture précoce de Settings -> ReadPolicySummary(None) en vol.
        handle_terminal_event(&mut state, key_event(KeyCode::Char('0')), transport);
        let _ = drain_commands(&mut cmd_rx);

        // GetStateSnapshot sélectionne `alpha` avant que la réponse globale n'arrive.
        apply_backend_update_with_transport(
            &mut state,
            projects_snapshot_answer(alpha, beta),
            transport,
        );
        let requeries = drain_commands(&mut cmd_rx);
        assert!(
            requeries.iter().any(|c| matches!(
                c,
                BackendCommand::Query {
                    operation: OperationName::ReadPolicySummary,
                    project_id: Some(pid),
                    ..
                } if *pid == alpha
            )),
            "ReadPolicySummary(alpha) attendu : {requeries:?}"
        );

        // Réponse tardive de la requête globale (standard) -> doit être ignorée.
        apply_backend_update_with_transport(
            &mut state,
            policy_summary_answer("standard"),
            transport,
        );
        assert_eq!(
            state.spaces.settings.isolation_mode, None,
            "réponse globale tardive ne doit pas écraser l'état après sélection d'alpha"
        );

        // Réponse pour alpha (`strict`).
        apply_backend_update_with_transport(&mut state, policy_summary_answer("strict"), transport);
        assert_eq!(
            state.spaces.settings.isolation_mode,
            Some(IsolationMode::Strict)
        );

        // Retour sur Overview et sélection manuelle de `beta` -> rafraîchit la politique pour `beta`.
        handle_terminal_event(&mut state, key_event(KeyCode::Char('1')), transport);
        let _ = drain_commands(&mut cmd_rx);
        handle_terminal_event(&mut state, key_event(KeyCode::Char('j')), transport);
        assert_eq!(state.spaces.overview.selected_project, Some(beta));
        assert_eq!(state.spaces.settings.isolation_mode, None);
        let beta_queries = drain_commands(&mut cmd_rx);
        assert!(
            beta_queries.iter().any(|c| matches!(
                c,
                BackendCommand::Query {
                    operation: OperationName::ReadPolicySummary,
                    project_id: Some(pid),
                    ..
                } if *pid == beta
            )),
            "changement de projet alpha -> beta doit rafraîchir ReadPolicySummary(beta) : {beta_queries:?}"
        );
    }

    #[test]
    fn t_v2_tui_profile_scope_discards_late_user_page_after_project_switch() {
        let mut cfg = SettingsState::default();
        let project = unleash_domain::ProjectId::from_u128(23);
        cfg.provider_scope = Some(project);
        cfg.requested_profile_scopes.extend([None, Some(project)]);
        cfg.project_query(
            OperationName::ListProviderProfiles,
            &json!({"profiles":[{
                "profile_id":"old-user","profile_version":1,"data_locality":"approved_remote"
            }]}),
            Some(project),
        );
        assert!(cfg.providers.is_empty());
        cfg.project_query(
            OperationName::ListProviderProfiles,
            &json!({"profiles":[{
                "profile_id":"new-project","profile_version":2,"data_locality":"local_only"
            }]}),
            Some(project),
        );
        assert_eq!(cfg.providers.first().unwrap().profile_id, "new-project");
        cfg.project_provider_detail(&json!({"profile_id":"new-project","profile_version":1,"data_locality":"approved_remote"}));
        assert_eq!(
            cfg.providers.first().unwrap().data_locality.as_deref(),
            Some("local_only")
        );
    }

    #[test]
    fn t_v2_tui_chat_default_is_scoped_and_pins_exact_profile_without_pool_patch() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        let project = unleash_domain::ProjectId::from_u128(101);
        state.spaces.overview.selected_project = Some(project);
        state.authority_generation = Some(unleash_domain::AuthorityGeneration::from_u128(1));
        state
            .spaces
            .settings
            .project_read_settings(&json!({"revision":7,"chat_default_profile":null}));
        state.spaces.settings.project_provider_profiles(&json!({"profiles":[{
            "profile_id":"00000000-0000-4000-8000-000000000103","profile_version":4,"data_locality":"local_only"
        }]}));
        queue_chat_default(&mut state, false);
        let confirmation = state.spaces.settings.pending_confirm.as_ref().unwrap();
        assert_eq!(confirmation.target.aggregate_id, project.as_uuid());
        assert_eq!(confirmation.target.project_id, Some(project));
        assert_eq!(confirmation.target.expected_revision, Revision::new(7));
        assert_eq!(
            json!(confirmation.payload),
            json!({
                "scope_kind":"project","scope_id":project.to_string(),
                "patch":{"chat_default_profile":{"operation":"set","profile_id":"00000000-0000-4000-8000-000000000103","profile_version":4}}
            })
        );
        queue_chat_default(&mut state, true);
        assert_eq!(
            state
                .spaces
                .settings
                .pending_confirm
                .as_ref()
                .unwrap()
                .payload
                .get("patch")
                .unwrap(),
            &json!({"chat_default_profile":{"operation":"clear"}})
        );
    }

    #[test]
    fn t_f02_rendered_terminal_keeps_locality_and_latest_probe_at_all_sizes() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        state.active_space = Space::Settings;
        state.spaces.settings.project_provider_profiles(&json!({"profiles":[{
            "profile_id":"render-v2","profile_version":1,"provider_kind":"ollama","model":"fixture",
            "data_locality":"approved_remote","qualification":"required",
            "latest_probe_outcome":{
                "probe_id":"00000000-0000-4000-8000-000000000098",
                "phase":"generation_probe","state":"ended","outcome":"refused",
                "reason":"provider_probe_queue_deadline_expired"
            }
        }]}));
        for (width, height) in [(160, 50), (100, 35), (80, 24)] {
            let backend = ratatui::backend::TestBackend::new(width, height);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| super::draw(frame, frame.area(), &state))
                .unwrap();
            let text = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>();
            assert!(
                text.contains("Distant autorisé"),
                "{width}x{height}: {text}"
            );
            assert!(text.contains("Sonde refusée"), "{width}x{height}: {text}");
            assert!(
                text.contains("Délai dépassé avant exécution."),
                "{width}x{height}: {text}"
            );
        }
    }

    #[test]
    fn t_f02_canonical_locality_and_latest_probe_render_without_inference() {
        for (locality, label) in [
            (Some("local_only"), "Local uniquement"),
            (Some("approved_remote"), "Distant autorisé"),
            (None, "Localité non fournie"),
        ] {
            let mut cfg = SettingsState::default();
            let mut profile = json!({
                "profile_id": "profile-v2", "profile_version": 1,
                "provider_kind": "ollama", "model": "fixture",
                "qualification": "required", "local_only": true
            });
            if let Some(value) = locality {
                profile
                    .as_object_mut()
                    .unwrap()
                    .insert("data_locality".into(), json!(value));
            }
            cfg.project_provider_profiles(&json!({"profiles":[profile]}));
            let rows = provider_rows(&cfg, false).join("\n");
            assert!(rows.contains(label), "{rows}");
            cfg.project_provider_detail(&json!({
                "profile_id":"profile-v2", "data_locality": "approved_remote",
                "dialect":"ollama",
                "latest_probe_outcome":{"phase":"generation_probe","state":"ended","outcome":"refused","reason":"inference_locality_unknown"}
            }));
            let rows = provider_rows(&cfg, false).join("\n");
            assert!(rows.contains("Distant autorisé"), "{rows}");
            assert!(rows.contains("Sonde refusée · Génération"), "{rows}");
            let detail = selected_provider_lines(&cfg, false)
                .into_iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(detail.contains("Localité non attestée."), "{detail}");
            assert!(!detail.contains("inference_locality_unknown"), "{detail}");
            cfg.project_provider_detail(&json!({
                "profile_id":"profile-v2", "data_locality":"approved_remote",
                "latest_probe_outcome":null
            }));
            assert!(
                cfg.providers
                    .first()
                    .unwrap()
                    .latest_probe_outcome
                    .is_none()
            );
        }
    }

    #[test]
    fn t_f02_inventory_shows_only_models_observed_for_the_successful_latest_probe() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        let current = "00000000-0000-4000-8000-000000000097";
        let previous = "00000000-0000-4000-8000-000000000096";
        state
            .spaces
            .settings
            .project_provider_profiles(&json!({"profiles":[{
                "profile_id":"inventory","profile_version":1,"data_locality":"local_only"
            }]}));
        let mut detail = json!({
            "profile_id":"inventory","profile_version":1,"data_locality":"local_only",
            "latest_probe_outcome":{
                "probe_id":current,"phase":"inventory","state":"ended","outcome":"succeeded",
                "observed_at_ms":42
            },
            "observations":[
                {"probe_id":previous,"phase":"inventory","status":"inventory_observed",
                 "inventory":{"models":[{"name":"ancien:1b"}]}},
                {"probe_id":current,"phase":"inventory","status":"inventory_observed",
                 "inventory":{"models":[{"name":"smollm2:135m"},{"name":"llama3.2:1b"}]}}
            ]
        });
        state.spaces.settings.project_provider_detail(&detail);
        let output = linear_lines(&state)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(output.contains("Sonde réussie · Inventaire"), "{output}");
        assert!(
            output.contains("Modèles détectés : smollm2:135m, llama3.2:1b"),
            "{output}"
        );
        assert!(output.contains(current), "{output}");
        assert!(output.contains("42 ms"), "{output}");
        assert!(!output.contains("ancien:1b"), "{output}");

        *detail.pointer_mut("/latest_probe_outcome/outcome").unwrap() = json!("refused");
        state.spaces.settings.project_provider_detail(&detail);
        let output = linear_lines(&state)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(output.contains("Sonde refusée · Inventaire"), "{output}");
        assert!(!output.contains("smollm2:135m"), "{output}");
    }

    #[test]
    fn t_f02_probe_keeps_unknown_codes_and_uses_ascii_labels_on_request() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        state.capabilities.ascii_only = true;
        state
            .spaces
            .settings
            .project_provider_profiles(&json!({"profiles":[{
                "profile_id":"probes","profile_version":1,
                "latest_probe_outcome":{
                    "phase":"connect","state":"failed","outcome":"failed","reason":"deadline_expired"
                }
            }]}));
        let lines = selected_provider_lines(&state.spaces.settings, true)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(lines.contains("Sonde en echec | Connexion"), "{lines}");
        assert!(lines.contains("Delai de la sonde depasse."), "{lines}");

        state.spaces.settings.project_provider_detail(&json!({
            "profile_id":"probes","profile_version":1,
            "latest_probe_outcome":{
                "phase":"phase_future","state":"state_future","outcome":"outcome_future",
                "reason":"reason_future"
            }
        }));
        let output = linear_lines(&state)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        for value in [
            "phase_future",
            "state_future",
            "outcome_future",
            "reason_future",
        ] {
            assert!(output.contains(value), "{output}");
        }
    }

    #[test]
    fn t_q10_tui_projects_latest_probe_outcome_on_refused_generation() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        state.active_space = Space::Settings;
        let (cmd_tx, _cmd_rx) = mpsc::channel(8);
        let transport = Some(&cmd_tx);
        apply_backend_update_with_transport(
            &mut state,
            BackendUpdate::QueryAnswered {
                operation: OperationName::ListProviderProfiles,
                project_id: None,
                result: json!({
                    "profiles": [{
                        "profile_id": "prof-q10",
                        "profile_version": 1,
                        "profile_version_ref": "prof-q10:1",
                        "provider_kind": "ollama",
                        "model": "smollm2:135m",
                        "qualification": "required"
                    }]
                }),
                watermark: None,
            },
            transport,
        );
        apply_backend_update_with_transport(
            &mut state,
            BackendUpdate::QueryAnswered {
                operation: OperationName::GetProviderProfile,
                project_id: None,
                result: json!({
                    "profile_id": "prof-q10",
                    "profile_version": 1,
                    "profile_version_ref": "prof-q10:1",
                    "qualification": "required",
                    "observations": [],
                    "latest_probe_outcome": {
                        "probe_id": "00000000-0000-4000-8000-000000000099",
                        "phase": "generation_probe",
                        "state": "ended",
                        "outcome": "refused",
                        "reason": "inference_locality_unknown"
                    }
                }),
                watermark: None,
            },
            transport,
        );

        let lines = linear_lines(&state)
            .into_iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            lines.contains("Sonde refusée · Génération")
                && lines.contains("Localité non attestée."),
            "La TUI doit expliquer la dernière sonde : {lines}"
        );
        assert!(
            lines.contains("Motif technique : inference_locality_unknown"),
            "{lines}"
        );
    }
    #[test]
    fn t_v2_provider_validation_requires_actual_configuration_receipt_and_new_probe() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        let id = "00000000-0000-4000-8000-000000000103";
        let receipt = "00000000-0000-4000-8000-000000000104";
        state
            .spaces
            .settings
            .project_provider_profiles(&json!({"profiles":[{
                "profile_id":id,"profile_version":4,"data_locality":"local_only","revision":9
            }]}));
        queue_test_provider(&mut state);
        assert!(state.spaces.settings.pending_confirm.is_none());
        state.spaces.settings.project_provider_detail(&json!({
            "profile_id":id,"profile_version":4,"data_locality":"local_only","configuration_receipt_id":receipt
        }));
        queue_test_provider(&mut state);
        let confirm = state.spaces.settings.pending_confirm.as_ref().unwrap();
        assert_eq!(confirm.payload.get("mandate_ref").unwrap(), &json!(receipt));
        assert_eq!(confirm.target.expected_revision, Revision::INITIAL);
        assert_ne!(confirm.target.aggregate_id.to_string(), id);
        assert!(!confirm.target.aggregate_id.is_nil());
    }
    #[test]
    fn t_v2_tui_chat_preference_discovery_emits_only_scoped_reads() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let mut settings = SettingsState::default();
        settings.request_chat_preferences(Some(&tx), Some(ProjectId::from_u128(101)));
        let mut reads = 0;
        while let Ok(command) = rx.try_recv() {
            assert!(matches!(
                command,
                crate::backend::BackendCommand::Query {
                    operation: OperationName::ReadSettings,
                    ..
                }
            ));
            reads += 1;
        }
        assert_eq!(reads, 2);
        assert!(!settings.chat_default_profile_read);
        assert!(settings.chat_user_default_profile.is_none());
        assert!(settings.pending_confirm.is_none());
    }

    #[test]
    fn t_adr28_tui_all_20_presets_resolve_validly_into_set_provider_profile_payload() {
        assert_eq!(ALL_PROVIDER_KINDS.len(), 20);
        for kind in ALL_PROVIDER_KINDS {
            let preset = provider_profile_preset(kind);
            let auth = if preset.requires_secret_ref {
                json!({ "kind": "secret_ref", "secret_ref": format!("secretref:provider:{kind}") })
            } else {
                json!({ "kind": "none" })
            };
            let locality = if preset.is_local {
                "local_only"
            } else {
                "approved_remote"
            };
            let payload = build_set_provider_profile_payload_with_options(
                kind.to_owned(),
                format!("custom-{kind}-model"),
                auth,
                locality,
                &preset,
                &ProviderProfileBuildOptions::default(),
            );
            let parsed = serde_json::from_value::<unleash_protocol::SetProviderProfilePayload>(
                Value::Object(payload),
            )
            .unwrap_or_else(|err| panic!("preset {kind} invalide : {err}"));
            assert_eq!(parsed.provider_kind().as_str(), kind);
            assert_eq!(parsed.model(), format!("custom-{kind}-model"));
            assert_eq!(
                parsed.effective_placement_class().as_str(),
                preset.placement_class
            );
            assert_eq!(parsed.limits().max_inflight, preset.default_max_inflight);
        }
    }

    #[test]
    fn t_adr28_tui_self_hosted_vllm_tls_mtls_and_settings_badges_render() {
        let preset = provider_profile_preset("vllm");
        let payload = build_set_provider_profile_payload_with_options(
            String::from("vllm"),
            String::from("Qwen/Qwen3-32B-LoRA"),
            json!({ "kind": "none" }),
            "approved_remote",
            &preset,
            &ProviderProfileBuildOptions {
                endpoint_override: Some(String::from("https://vllm.ovpt.internal/v1")),
                placement_override: Some(String::from("self_hosted_private")),
                max_inflight_override: Some(8),
                ca_cert_file: Some(String::from("/etc/ssl/certs/ovpt-ca.pem")),
                client_cert_file: Some(String::from("/etc/ssl/certs/client.pem")),
                client_key_file: Some(String::from("/etc/ssl/private/client.key")),
            },
        );
        let parsed = serde_json::from_value::<unleash_protocol::SetProviderProfilePayload>(
            Value::Object(payload),
        )
        .expect("vLLM self-hosted CA+mTLS payload must deserialize");
        assert_eq!(
            parsed.effective_placement_class(),
            unleash_protocol::PlacementClass::SelfHostedPrivate
        );
        assert_eq!(parsed.limits().max_inflight, 8);
        assert_eq!(
            parsed.tls().and_then(|t| t.ca_cert_file.as_deref()),
            Some("/etc/ssl/certs/ovpt-ca.pem")
        );

        let mut cfg = SettingsState::default();
        cfg.project_provider_profiles(&json!({
            "profiles": [
                {
                    "profile_id": "prof-vllm",
                    "profile_version": 1,
                    "profile_version_ref": "prof-vllm:1",
                    "provider_kind": "vllm",
                    "model": "Qwen/Qwen3-32B",
                    "data_locality": "approved_remote",
                    "placement_class": "self_hosted_private",
                    "qualification": "required",
                    "limits": { "max_inflight": 8 },
                    "tls": {
                        "ca_cert_file": "/etc/ssl/certs/ovpt-ca.pem",
                        "client_cert_file": "/etc/ssl/certs/client.pem",
                        "client_key_file": "/etc/ssl/private/client.key"
                    },
                    "declared_capabilities": ["text", "tools"],
                    "latest_probe_outcome": {
                        "phase": "connect",
                        "state": "ended",
                        "outcome": "failed",
                        "reason": "tls_ca_untrusted"
                    }
                },
                {
                    "profile_id": "prof-gemini",
                    "profile_version": 1,
                    "profile_version_ref": "prof-gemini:1",
                    "provider_kind": "google_gemini",
                    "model": "gemini-neon",
                    "data_locality": "approved_remote",
                    "placement_class": "external_cloud",
                    "qualification": "required"
                },
                {
                    "profile_id": "prof-mlx",
                    "profile_version": 1,
                    "profile_version_ref": "prof-mlx:1",
                    "provider_kind": "mlx",
                    "model": "mlx-community/Qwen3-8B-4bit",
                    "data_locality": "local_only",
                    "placement_class": "local_loopback",
                    "qualification": "required"
                }
            ]
        }));
        let rows = provider_rows(&cfg, false).join("\n");
        assert!(rows.contains("[self-hosted]"), "{rows}");
        assert!(rows.contains("[CA+mTLS]"), "{rows}");
        assert!(rows.contains("[cloud]"), "{rows}");
        assert!(rows.contains("[local]"), "{rows}");
        let detail = selected_provider_lines(&cfg, false)
            .into_iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(detail.contains("Placement : self-hosted"), "{detail}");
        assert!(detail.contains("max_inflight=8"), "{detail}");
        assert!(detail.contains("TLS: CA privée + mTLS"), "{detail}");
        assert!(detail.contains("Capacités : text, tools"), "{detail}");
        assert!(detail.contains("Échec TLS"), "{detail}");
    }
}
