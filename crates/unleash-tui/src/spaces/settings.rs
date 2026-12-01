// SPDX-License-Identifier: Apache-2.0
//! Espace `Settings` (`PAR-SETTINGS-01..05`, `PAR-LOCAL-01`) : profils fournisseurs locaux et
//! distants (`LM Studio`, `Ollama`, `llama.cpp`, `OpenAI`, `Anthropic`), politiques de modèles,
//! connecteurs (`Google Drive`, `OneDrive` via `OAuth PKCE`, `Notion` via jeton interne `SecretRef`),
//! santé `AI-Guard` (`ReadGuardHealth`), isolation (`standard`/`strict`), rétention/reprise et
//! flux masqué `BeginSecretImport` ne stockant ni n'affichant JAMAIS aucun octet de secret.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::Line;
use serde_json::{Map, Value};
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::OperationName;
use uuid::Uuid;

use crate::backend::BackendUpdate;
use crate::sanitize::sanitize_single_line;
use crate::spaces::theme::{
    DispatchAttempt, SpaceLoadState, TrackedMutation, dispatch_tracked_command, draw_hints_bar,
    draw_selectable_list, draw_space_header_bar, draw_text_panel, format_ipc_error, move_index,
    request_query,
};
use crate::spaces::{KeyFlow, Transport};
use crate::state::{InputMode, TuiState};

/// Panneau actif dans `Settings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsPane {
    /// Profils fournisseurs (`LM Studio`/`Ollama`/`llama.cpp`/cloud) et politiques de modèles.
    #[default]
    ProvidersAndModels,
    /// Connecteurs (`Google Drive`, `OneDrive`, `Notion`), état `OAuth PKCE`, portées et provenance.
    ConnectorsOAuth,
    /// Santé `AI-Guard` (`ReadGuardHealth`) et mode d'isolation (`standard` / `strict`).
    GuardAndIsolation,
    /// Coffre de secrets (`BeginSecretImport`), limites `5/50`, rétention et arrêt daemon.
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

/// Mode d'isolation projet (`Q-05`, `security-boundaries.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IsolationMode {
    /// Mode standard : non confiné pour le code lancé sous le même `UID`.
    #[default]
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

/// Profil fournisseur projeté (`PAR-SETTINGS-01`, `PAR-LOCAL-01`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProfileView {
    /// Identifiant du profil.
    pub profile_id: String,
    /// Dialecte (`openai`, `anthropic`, `lmstudio`, `ollama`, `llama_cpp`, `openai_compatible`).
    pub dialect: String,
    /// Politique de modèle (`allowed`, `allowed_bounded`, `forbidden`).
    pub model_policy: String,
    /// Exigence stricte `local_only` (jamais déduite de loopback seul).
    pub local_only: bool,
    /// Placement vérifié (`verified_local`, `remote`, `unknown`).
    pub placement: String,
    /// État de santé passif observé (aucune génération lancée à l'ouverture).
    pub health: String,
    /// Référence opaque `SecretRef` éventuelle (facultative en local sans jeton).
    pub secret_ref: Option<String>,
    /// Révision d'agrégat.
    pub revision: Revision,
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

/// État `AI-Guard` projeté par `ReadGuardHealth` (`PAR-SETTINGS-03`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GuardHealthProjection {
    /// Statut (`healthy`, `degraded`, `offline`, `unconfigured`).
    pub status: String,
    /// Garanties présentes.
    pub present_guarantees: Vec<String>,
    /// Garanties manquantes.
    pub missing_guarantees: Vec<String>,
    /// Approbations en attente (`action_id`).
    pub pending_approvals: usize,
}

/// État du flux masqué `BeginSecretImport` : stocke UNIQUEMENT métadonnées et compteur de
/// caractères saisis — JAMAIS aucun octet de secret en clair dans l'état TUI (`REQ-CLI-012`) !
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretImportPrompt {
    /// Namespace de destination (`provider`, `connector`).
    pub namespace: String,
    /// Finalité (`api_key`, `integration_token`).
    pub purpose: String,
    /// Cible opaque (`openai`, `notion`, etc.).
    pub target: String,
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

/// État complet de l'espace `Settings` (`Providers`, `Connectors`, `AI-Guard`, `Isolation`, `Secrets`).
#[derive(Debug)]
pub struct SettingsState {
    /// État de projection.
    pub load_state: SpaceLoadState,
    /// Panneau focalisé.
    pub pane: SettingsPane,
    /// Profils fournisseurs.
    pub providers: Vec<ProviderProfileView>,
    /// Sélection dans `providers`.
    pub selected_provider: usize,
    /// Comptes connecteurs (`Google Drive`, `OneDrive`, `Notion`).
    pub connectors: Vec<ConnectorView>,
    /// Sélection dans `connectors`.
    pub selected_connector: usize,
    /// Santé `AI-Guard` (`ReadGuardHealth`).
    pub guard_health: GuardHealthProjection,
    /// Mode d'isolation du projet actif (`standard` ou `strict`).
    pub isolation_mode: IsolationMode,
    /// Politique de rétention (`unleash.retention.default.v1`).
    pub retention_policy: String,
    /// Références opaques `SecretRef` connues.
    pub secret_refs: Vec<SecretRefMetadata>,
    /// Prompt actif pour saisie masquée `BeginSecretImport` (zéro secret stocké).
    pub secret_prompt: Option<SecretImportPrompt>,
    /// Dernière commande suivie.
    pub tracked_command: Option<TrackedMutation>,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            load_state: SpaceLoadState::Empty,
            pane: SettingsPane::ProvidersAndModels,
            providers: Vec::new(),
            selected_provider: 0,
            connectors: Vec::new(),
            selected_connector: 0,
            guard_health: GuardHealthProjection {
                status: String::from("non lu (ReadGuardHealth)"),
                present_guarantees: Vec::new(),
                missing_guarantees: Vec::new(),
                pending_approvals: 0,
            },
            isolation_mode: IsolationMode::Standard,
            retention_policy: String::from("unleash.retention.default.v1"),
            secret_refs: Vec::new(),
            secret_prompt: None,
            tracked_command: None,
        }
    }
}

impl SettingsState {
    /// Ouvre le flux masqué `BeginSecretImport` sans jamais stocker d'octet de secret.
    pub fn open_secret_import(&mut self, namespace: &str, purpose: &str, target: &str) {
        self.pane = SettingsPane::SecretsAndRecovery;
        self.secret_prompt = Some(SecretImportPrompt {
            namespace: sanitize_single_line(namespace),
            purpose: sanitize_single_line(purpose),
            target: sanitize_single_line(target),
            masked_len: 0,
        });
    }

    /// Incrémente uniquement la longueur affichée en masqué (`*`), en écartant l'octet en clair.
    pub fn push_masked_secret_char(&mut self) {
        if let Some(prompt) = &mut self.secret_prompt {
            prompt.masked_len = prompt.masked_len.saturating_add(1);
        }
    }

    /// Décrémente la longueur affichée en masqué.
    pub fn pop_masked_secret_char(&mut self) {
        if let Some(prompt) = &mut self.secret_prompt {
            prompt.masked_len = prompt.masked_len.saturating_sub(1);
        }
    }

    /// Annule la saisie masquée sans rien émettre.
    pub fn cancel_secret_import(&mut self) {
        self.secret_prompt = None;
    }

    /// Gère les touches propres à `Settings`.
    pub(crate) fn handle_key(
        state: &mut TuiState,
        key: KeyEvent,
        transport: Transport<'_>,
    ) -> KeyFlow {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if !plain {
            return KeyFlow::Unhandled;
        }
        let cfg = &mut state.spaces.settings;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') => {
                cfg.pane = cfg.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') => {
                cfg.pane = cfg.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                match cfg.pane {
                    SettingsPane::ProvidersAndModels => {
                        move_index(&mut cfg.selected_provider, cfg.providers.len(), true);
                    }
                    SettingsPane::ConnectorsOAuth => {
                        move_index(&mut cfg.selected_connector, cfg.connectors.len(), true);
                    }
                    SettingsPane::GuardAndIsolation | SettingsPane::SecretsAndRecovery => {}
                }
                KeyFlow::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                match cfg.pane {
                    SettingsPane::ProvidersAndModels => {
                        move_index(&mut cfg.selected_provider, cfg.providers.len(), false);
                    }
                    SettingsPane::ConnectorsOAuth => {
                        move_index(&mut cfg.selected_connector, cfg.connectors.len(), false);
                    }
                    SettingsPane::GuardAndIsolation | SettingsPane::SecretsAndRecovery => {}
                }
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                let project_id = state.spaces.overview.selected_project;
                let sent = request_query(
                    transport,
                    OperationName::ListProviderProfiles,
                    project_id,
                    Map::new(),
                );
                let _ = request_query(
                    transport,
                    OperationName::ListConnectorAccounts,
                    project_id,
                    Map::new(),
                );
                let _ = request_query(
                    transport,
                    OperationName::ReadGuardHealth,
                    project_id,
                    Map::new(),
                );
                let _ = request_query(
                    transport,
                    OperationName::ReadSettings,
                    project_id,
                    Map::new(),
                );
                if sent {
                    state.spaces.settings.load_state = SpaceLoadState::Loading;
                    state.status_line = String::from(
                        "Settings : lecture fournisseurs, connecteurs, AI-Guard et paramètres…",
                    );
                } else {
                    state.status_line =
                        String::from("Transport indisponible : lecture Settings non émise");
                }
                KeyFlow::Handled
            }
            KeyCode::Char('s') => {
                state
                    .spaces
                    .settings
                    .open_secret_import("provider", "api_key", "default");
                state.mode = InputMode::SecretEntry;
                state.status_line = String::from(
                    "Import secret masqué (Entrée: BeginSecretImport · Esc: annuler · zéro log)",
                );
                KeyFlow::Handled
            }
            KeyCode::Char('o') => {
                start_or_test_connector(state, transport);
                KeyFlow::Handled
            }
            _ => KeyFlow::Unhandled,
        }
    }

    /// Soumet `BeginSecretImport` avec les seules métadonnées (`namespace`, `purpose`, `target`),
    /// sans JAMAIS inclure d'octet secret dans `CommandEnvelope`, les logs ou l'état TUI.
    pub(crate) fn submit_secret_import(state: &mut TuiState, transport: Transport<'_>) {
        let Some(prompt) = state.spaces.settings.secret_prompt.take() else {
            return;
        };
        let mut payload = Map::new();
        payload.insert(
            String::from("namespace"),
            Value::String(prompt.namespace.clone()),
        );
        payload.insert(String::from("purpose"), Value::String(prompt.purpose));
        payload.insert(
            String::from("secret_type"),
            Value::String(String::from("opaque_token")),
        );
        payload.insert(String::from("target"), Value::String(prompt.target.clone()));

        let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
        let aggregate_id = project_id.map_or_else(Uuid::nil, ProjectId::as_uuid);
        match dispatch_tracked_command(
            &state.connection,
            state.authority_generation,
            state.spaces.settings.tracked_command.as_ref(),
            transport,
            OperationName::BeginSecretImport,
            format!("{}/{}", prompt.namespace, prompt.target),
            project_id,
            aggregate_id,
            state.draft_base_revision,
            payload,
        ) {
            DispatchAttempt::Sent(tracked) => {
                state.status_line = tracked.status_line();
                state.spaces.settings.tracked_command = Some(tracked);
            }
            DispatchAttempt::Blocked(reason) => state.status_line = reason,
        }
    }

    /// Projette les réponses backend dans `SettingsState`.
    pub(crate) fn apply_update(&mut self, update: &BackendUpdate) -> Option<String> {
        if let Some(tracked) = self.tracked_command.as_mut()
            && tracked.apply_backend_update(update)
        {
            return Some(tracked.status_line());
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
                self.load_state.mark_disconnected(reason);
                None
            }
            BackendUpdate::QueryAnswered {
                operation, result, ..
            } => self.project_query(*operation, result),
            BackendUpdate::QueryRefused { operation, error }
                if matches!(
                    operation,
                    OperationName::ListProviderProfiles
                        | OperationName::GetProviderProfile
                        | OperationName::ListConnectorAccounts
                        | OperationName::ReadGuardHealth
                        | OperationName::ReadSettings
                ) =>
            {
                let msg = format_ipc_error(error);
                self.load_state = SpaceLoadState::Error(msg.clone());
                Some(format!("Settings ({}) : {msg}", operation.as_str()))
            }
            _ => None,
        }
    }

    fn project_query(&mut self, operation: OperationName, result: &Value) -> Option<String> {
        match operation {
            OperationName::ListProviderProfiles => {
                if let Some(arr) = result
                    .get("profiles")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.providers = arr
                        .iter()
                        .enumerate()
                        .map(|(i, item)| ProviderProfileView {
                            profile_id: item
                                .get("profile_id")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("prof-{i}"), sanitize_single_line),
                            dialect: item
                                .get("dialect")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("openai"), sanitize_single_line),
                            model_policy: item
                                .get("model_policy")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("allowed"), sanitize_single_line),
                            local_only: item
                                .get("local_only")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            placement: item
                                .get("placement")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("unknown"), sanitize_single_line),
                            health: item
                                .get("health")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("non testé"), sanitize_single_line),
                            secret_ref: item
                                .get("secret_ref")
                                .and_then(Value::as_str)
                                .map(sanitize_single_line),
                            revision: Revision::new(
                                item.get("revision").and_then(Value::as_u64).unwrap_or(0),
                            ),
                        })
                        .collect();
                    self.selected_provider = 0;
                    self.load_state = SpaceLoadState::Ready;
                }
                None
            }
            OperationName::ListConnectorAccounts => {
                if let Some(arr) = result
                    .get("accounts")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.connectors = arr
                        .iter()
                        .enumerate()
                        .map(|(i, item)| {
                            let provider = item
                                .get("provider")
                                .and_then(Value::as_str)
                                .unwrap_or("google_drive");
                            let auth_mode = if provider == "notion" {
                                String::from("internal_token_secret_ref")
                            } else {
                                item.get("auth_mode").and_then(Value::as_str).map_or_else(
                                    || String::from("oauth_pkce"),
                                    sanitize_single_line,
                                )
                            };
                            ConnectorView {
                                account_id: item
                                    .get("account_id")
                                    .and_then(Value::as_str)
                                    .map_or_else(|| format!("acc-{i}"), sanitize_single_line),
                                provider: sanitize_single_line(provider),
                                auth_mode,
                                flow_state: item
                                    .get("flow_state")
                                    .and_then(Value::as_str)
                                    .map_or_else(|| String::from("idle"), sanitize_single_line),
                                scopes: item
                                    .get("scopes")
                                    .and_then(Value::as_array)
                                    .map(|s| {
                                        s.iter()
                                            .filter_map(Value::as_str)
                                            .map(sanitize_single_line)
                                            .collect()
                                    })
                                    .unwrap_or_default(),
                                changes_summary: item
                                    .get("changes_summary")
                                    .and_then(Value::as_str)
                                    .map_or_else(|| String::from("aucun"), sanitize_single_line),
                                revision: Revision::new(
                                    item.get("revision").and_then(Value::as_u64).unwrap_or(0),
                                ),
                            }
                        })
                        .collect();
                    self.selected_connector = 0;
                    self.load_state = SpaceLoadState::Ready;
                }
                None
            }
            OperationName::ReadGuardHealth => {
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
                self.guard_health = GuardHealthProjection {
                    status: result
                        .get("status")
                        .and_then(Value::as_str)
                        .map_or_else(|| String::from("healthy"), sanitize_single_line),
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
                None
            }
            OperationName::ReadSettings => {
                if let Some(iso) = result.get("isolation_mode").and_then(Value::as_str) {
                    self.isolation_mode = if iso == "strict" {
                        IsolationMode::Strict
                    } else {
                        IsolationMode::Standard
                    };
                }
                if let Some(ret) = result.get("retention_policy").and_then(Value::as_str) {
                    self.retention_policy = sanitize_single_line(ret);
                }
                self.load_state = SpaceLoadState::Ready;
                None
            }
            _ => None,
        }
    }
}

fn start_or_test_connector(state: &mut TuiState, transport: Transport<'_>) {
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
    let op = if acc.flow_state == "connected" {
        OperationName::TestConnectorAccount
    } else {
        OperationName::ConnectAccount
    };
    let mut payload = Map::new();
    payload.insert(
        String::from("account_id"),
        Value::String(acc.account_id.clone()),
    );
    payload.insert(String::from("provider"), Value::String(acc.provider));
    payload.insert(String::from("auth_mode"), Value::String(acc.auth_mode));
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = acc
        .account_id
        .parse::<Uuid>()
        .unwrap_or_else(|_| project_id.map_or_else(Uuid::nil, ProjectId::as_uuid));
    match dispatch_tracked_command(
        &state.connection,
        state.authority_generation,
        state.spaces.settings.tracked_command.as_ref(),
        transport,
        op,
        acc.account_id,
        project_id,
        aggregate_id,
        acc.revision,
        payload,
    ) {
        DispatchAttempt::Sent(tracked) => {
            state.status_line = tracked.status_line();
            state.spaces.settings.tracked_command = Some(tracked);
        }
        DispatchAttempt::Blocked(reason) => state.status_line = reason,
    }
}

/// Dessine l'espace `Settings` (`120x40` multi-panneaux, `80x24` compact).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let cfg = &state.spaces.settings;
    let caps = &state.capabilities;
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(8),
            Constraint::Length(1),
        ])
        .split(area);
    let (Some(hdr), Some(body), Some(hints)) = (
        rows.first().copied(),
        rows.get(1).copied(),
        rows.get(2).copied(),
    ) else {
        return;
    };

    draw_space_header_bar(
        frame,
        hdr,
        "Settings",
        "Fournisseurs, Connecteurs OAuth PKCE, AI-Guard & Secrets",
        &cfg.load_state,
        caps,
    );

    let prov_rows: Vec<String> = cfg
        .providers
        .iter()
        .map(|p| {
            let local_tag = if p.local_only {
                "local_only"
            } else {
                "cloud/hybride"
            };
            format!(
                "{} [{}|{}] {} ({}) · {}",
                p.profile_id, p.dialect, p.model_policy, local_tag, p.placement, p.health
            )
        })
        .collect();
    let conn_rows: Vec<String> = cfg
        .connectors
        .iter()
        .map(|c| {
            format!(
                "{} ({}) [{}|{}] scopes:{}",
                c.account_id,
                c.provider,
                c.auth_mode,
                c.flow_state,
                c.scopes.join(",")
            )
        })
        .collect();
    let guard_lines = guard_and_secrets_lines(cfg, state.mode == InputMode::SecretEntry);

    if area.width >= 100 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(if state.inspector_open {
                vec![
                    Constraint::Percentage(34),
                    Constraint::Percentage(34),
                    Constraint::Percentage(32),
                ]
            } else {
                vec![Constraint::Percentage(50), Constraint::Percentage(50)]
            })
            .split(body);
        if let Some(left) = cols.first().copied() {
            draw_selectable_list(
                frame,
                left,
                " Profils Fournisseurs & Modèles ",
                &prov_rows,
                cfg.selected_provider,
                cfg.pane == SettingsPane::ProvidersAndModels,
                caps,
                "Aucun profil configuré (r: ListProviderProfiles)",
            );
        }
        if let Some(center) = cols.get(1).copied() {
            draw_selectable_list(
                frame,
                center,
                " Connecteurs (Drive/OneDrive PKCE, Notion) ",
                &conn_rows,
                cfg.selected_connector,
                cfg.pane == SettingsPane::ConnectorsOAuth,
                caps,
                "Aucun connecteur configuré",
            );
        }
        if state.inspector_open
            && let Some(right) = cols.get(2).copied()
        {
            draw_text_panel(
                frame,
                right,
                " AI-Guard, Isolation & Secrets ",
                guard_lines,
                matches!(
                    cfg.pane,
                    SettingsPane::GuardAndIsolation | SettingsPane::SecretsAndRecovery
                ),
                caps,
            );
        }
    } else {
        match cfg.pane {
            SettingsPane::ProvidersAndModels => draw_selectable_list(
                frame,
                body,
                " Profils Fournisseurs & Modèles ",
                &prov_rows,
                cfg.selected_provider,
                true,
                caps,
                "Aucun profil configuré (r: ListProviderProfiles)",
            ),
            SettingsPane::ConnectorsOAuth => draw_selectable_list(
                frame,
                body,
                " Connecteurs (Drive/OneDrive PKCE, Notion) ",
                &conn_rows,
                cfg.selected_connector,
                true,
                caps,
                "Aucun connecteur configuré",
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

    draw_hints_bar(
        frame,
        hints,
        "h/l: panneau · j/k: sélection · r: relire · s: BeginSecretImport (masqué) · o: Connect/Test · i: détail",
        caps,
    );
}

fn guard_and_secrets_lines(cfg: &SettingsState, secret_entry: bool) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(format!(
            "AI-Guard (ReadGuardHealth) : {}",
            cfg.guard_health.status
        )),
        Line::from(format!(
            "Approbations en attente : {} | Garanties : +{} / -{}",
            cfg.guard_health.pending_approvals,
            cfg.guard_health.present_guarantees.len(),
            cfg.guard_health.missing_guarantees.len()
        )),
        Line::from(format!(
            "Isolation projet : {}",
            cfg.isolation_mode.description()
        )),
        Line::from(format!("Rétention : {}", cfg.retention_policy)),
        Line::from(format!("SecretRefs opaques : {}", cfg.secret_refs.len())),
    ];
    if secret_entry && let Some(prompt) = &cfg.secret_prompt {
        let mask = "*".repeat(prompt.masked_len);
        lines.push(Line::from(format!(
            "[SAISIE MASQUEE] {}/{}/{}: [{mask}] (Entrée: BeginSecretImport, Esc: annuler)",
            prompt.namespace, prompt.purpose, prompt.target
        )));
    }
    if let Some(tracked) = &cfg.tracked_command {
        lines.push(Line::from(tracked.status_line()));
    }
    lines
}

/// Lignes de `Settings` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let cfg = &state.spaces.settings;
    let mut lines = vec![
        Line::from("Espace : Settings"),
        Line::from(format!("État Settings : {}", cfg.load_state.summary())),
        Line::from(format!("Fournisseurs : {}", cfg.providers.len())),
    ];
    for (idx, p) in cfg.providers.iter().enumerate() {
        let mark = if idx == cfg.selected_provider {
            "> "
        } else {
            "  "
        };
        lines.push(Line::from(format!(
            "{mark}{} [{}|{}] placement={}",
            p.profile_id, p.dialect, p.model_policy, p.placement
        )));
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
            "{mark}{} ({}) [{}|{}]",
            c.account_id, c.provider, c.auth_mode, c.flow_state
        )));
    }
    lines.extend(guard_and_secrets_lines(
        cfg,
        state.mode == InputMode::SecretEntry,
    ));
    lines
}
