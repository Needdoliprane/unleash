// SPDX-License-Identifier: Apache-2.0
//! Volet complémentaire de l'espace `Overview` (`PAR-OVERVIEW-01..05`, `PAR-ONBOARDING-01`) :
//! statut du daemon, capacité globale d'admission (`5/50`), tâches et approbations en attente,
//! alertes actives (y compris hors filtre), état de connexion/resynchronisation et démarrage guidé `Q-20`.
//!
//! Préserve intégralement `spaces/overview.rs` pour `Projects`/`Missions` et le suivi de `PauseMission`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::{Map, Value};
use unleash_domain::ProjectId;
use unleash_protocol::OperationName;
use uuid::Uuid;

use crate::backend::BackendUpdate;
use crate::sanitize::sanitize_single_line;
use crate::spaces::theme::{
    SemanticStatus, SpaceLoadState, TrackedMutation, dispatch_tracked_command, draw_hints_bar,
    draw_selectable_list, draw_space_header_bar, draw_text_panel, format_ipc_error, move_index,
    ovpt_muted_style, request_query, status_badge,
};
use crate::spaces::{KeyFlow, Transport, fit, overview};
use crate::state::{ConnectionBanner, TuiState};

/// Sous-vue active dans l'espace `Overview`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverviewSubView {
    /// Vue historique Projets & Missions (`spaces/overview.rs`).
    #[default]
    Missions,
    /// Tableau de bord Daemon, capacité `5/50`, alertes et démarrage guidé `Q-20`.
    DashboardAndOnboarding,
}

/// Alerte active projetée par `ListAlerts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertSummary {
    /// Identifiant de l'alerte.
    pub id: String,
    /// Sévérité (`blocking`, `attention`, `info`).
    pub severity: String,
    /// Indique si l'alerte bloque la progression et reste visible hors filtre (`PAR-OVERVIEW-05`).
    pub blocking: bool,
    /// Message assaini.
    pub message: String,
}

/// Gabarit `Q-20` de démarrage guidé (`PAR-ONBOARDING-01`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuidedTemplateEntry {
    /// Identifiant canonique (`template.reconcile-csv`, etc.).
    pub id: String,
    /// Titre lisible.
    pub title: String,
    /// Politique de modèle (`forbidden` ou `allowed_bounded`).
    pub model_policy: String,
    /// Indique si ce template est recommandé par défaut sur un profil vierge.
    pub recommended_default: bool,
    /// Prérequis éventuellement manquants (jamais masqués).
    pub missing_prerequisites: Vec<String>,
}

/// Statut daemon, capacité globale `5/50`, alertes et gabarits `Q-20` projetés dans `Overview`.
#[derive(Debug)]
pub struct OverviewMetaState {
    /// Sous-vue courante (`Missions` par défaut pour préserver `overview.rs`).
    pub sub_view: OverviewSubView,
    /// État de chargement des métadonnées daemon/alertes.
    pub load_state: SpaceLoadState,
    /// Mode du daemon lu par `GetDaemonStatus` (`ready`, `draining`, etc.).
    pub daemon_mode: Option<String>,
    /// Places d'admission actuellement occupées.
    pub active_slots: u16,
    /// Limite effective (défaut `5`, plafond `50`).
    pub effective_limit: u16,
    /// Limite demandée en attente d'abaissement éventuel (`ADR-13`).
    pub requested_limit: Option<u16>,
    /// Réserve de contrôle configurée.
    pub control_reserve: u16,
    /// Invocations/tâches en attente dans la file.
    pub pending_tasks: usize,
    /// Approbations `AI-Guard` en attente de décision humaine.
    pub pending_approvals: usize,
    /// Indique si une lecture réelle de capacité a déjà été reçue.
    pub capacity_loaded: bool,
    /// Alertes lues depuis `ListAlerts`.
    pub alerts: Vec<AlertSummary>,
    /// Gabarits `Q-20` (`ListGuidedTemplates` ou socle normatif).
    pub templates: Vec<GuidedTemplateEntry>,
    /// Index du template `Q-20` sélectionné.
    pub selected_template: usize,
    /// Mutation suivie (`ApplyGuidedSetup`, etc.) avec reçu explicite.
    pub tracked_command: Option<TrackedMutation>,
}

impl Default for OverviewMetaState {
    fn default() -> Self {
        Self {
            sub_view: OverviewSubView::Missions,
            load_state: SpaceLoadState::Loading,
            daemon_mode: None,
            active_slots: 0,
            effective_limit: 5,
            requested_limit: None,
            control_reserve: 1,
            pending_tasks: 0,
            pending_approvals: 0,
            capacity_loaded: false,
            alerts: Vec::new(),
            templates: default_q20_templates(),
            selected_template: 0,
            tracked_command: None,
        }
    }
}

fn default_q20_templates() -> Vec<GuidedTemplateEntry> {
    vec![
        GuidedTemplateEntry {
            id: String::from("template.reconcile-csv"),
            title: String::from("Rapprocher deux exports CSV (GEN-03)"),
            model_policy: String::from("forbidden"),
            recommended_default: true,
            missing_prerequisites: Vec::new(),
        },
        GuidedTemplateEntry {
            id: String::from("template.replay-rows"),
            title: String::from("Rejouer une procédure ligne par ligne (v1.2 for_each)"),
            model_policy: String::from("forbidden"),
            recommended_default: false,
            missing_prerequisites: vec![String::from("Procédure publiée")],
        },
        GuidedTemplateEntry {
            id: String::from("template.supervised-report"),
            title: String::from("Rapport avec revue de bloc (GEN-05)"),
            model_policy: String::from("allowed_bounded"),
            recommended_default: false,
            missing_prerequisites: vec![String::from("Fournisseur actif")],
        },
        GuidedTemplateEntry {
            id: String::from("template.learn-browser"),
            title: String::from("Préparer une procédure navigateur (GEN-01/02)"),
            model_policy: String::from("allowed_bounded"),
            recommended_default: false,
            missing_prerequisites: vec![
                String::from("Fournisseur actif"),
                String::from("Runtime navigateur"),
            ],
        },
        GuidedTemplateEntry {
            id: String::from("template.dev-merge-only"),
            title: String::from("Développer puis intégrer (workflow.merge-only)"),
            model_policy: String::from("allowed_bounded"),
            recommended_default: false,
            missing_prerequisites: vec![String::from("Dépôt enregistré")],
        },
        GuidedTemplateEntry {
            id: String::from("template.dev-feature"),
            title: String::from("Feature parallèle et intégration (workflow.feature)"),
            model_policy: String::from("allowed_bounded"),
            recommended_default: false,
            missing_prerequisites: vec![String::from("Dépôt enregistré")],
        },
    ]
}

impl OverviewMetaState {
    /// Résumé concis de la capacité globale (`défaut 5 / max 50`), sans jamais inventer `Pool 3/5`.
    #[must_use]
    pub fn capacity_summary(&self) -> String {
        if !self.capacity_loaded {
            return String::from("Admission : non lue (défaut 5 / plafond 50)");
        }
        let pending_drop = self.requested_limit.map_or_else(String::new, |req| {
            format!(" (cible demandée {req})")
        });
        format!(
            "Admission : {}/{}{} (plafond 50, réserve {})",
            self.active_slots, self.effective_limit, pending_drop, self.control_reserve
        )
    }

    /// Résumé des alertes, en isolant les alertes bloquantes toujours visibles hors filtre.
    #[must_use]
    pub fn alerts_summary(&self) -> String {
        let blocking = self.alerts.iter().filter(|a| a.blocking).count();
        format!(
            "Alertes : {} ({} bloquantes) · Tâches attente : {} · Approbations : {}",
            self.alerts.len(),
            blocking,
            self.pending_tasks,
            self.pending_approvals
        )
    }

    /// Gère les touches propres à `Overview` en préservant `overview::handle_navigation_key`.
    pub(crate) fn handle_key(
        state: &mut TuiState,
        key: KeyEvent,
        transport: Transport<'_>,
    ) -> KeyFlow {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match (state.spaces.overview_meta.sub_view, key.code) {
            (OverviewSubView::Missions, KeyCode::Char('g' | 'v')) if plain => {
                state.spaces.overview_meta.sub_view = OverviewSubView::DashboardAndOnboarding;
                state.status_line =
                    String::from("Overview : tableau de bord daemon & démarrage guidé Q-20");
                KeyFlow::Handled
            }
            (OverviewSubView::Missions, _) => overview::handle_navigation_key(state, key, transport),
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Char('g' | 'v') | KeyCode::Esc)
                if plain =>
            {
                state.spaces.overview_meta.sub_view = OverviewSubView::Missions;
                state.status_line = String::from("Overview : vue Projets & Missions");
                KeyFlow::Handled
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Down | KeyCode::Char('j'))
                if plain =>
            {
                let meta = &mut state.spaces.overview_meta;
                move_index(&mut meta.selected_template, meta.templates.len(), true);
                KeyFlow::Handled
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Up | KeyCode::Char('k'))
                if plain =>
            {
                let meta = &mut state.spaces.overview_meta;
                move_index(&mut meta.selected_template, meta.templates.len(), false);
                KeyFlow::Handled
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Char('r')) if plain => {
                let sent_status =
                    request_query(transport, OperationName::GetDaemonStatus, None, Map::new());
                let _ = request_query(transport, OperationName::ListAlerts, None, Map::new());
                let _ = request_query(
                    transport,
                    OperationName::ListGuidedTemplates,
                    None,
                    Map::new(),
                );
                if sent_status {
                    state.spaces.overview_meta.load_state = SpaceLoadState::Loading;
                    state.status_line = String::from(
                        "Overview : lecture statut daemon, alertes et gabarits Q-20…",
                    );
                } else {
                    state.status_line =
                        String::from("Transport indisponible : lecture Overview non émise");
                }
                KeyFlow::Handled
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Char('a')) if plain => {
                apply_selected_template(state, transport);
                KeyFlow::Handled
            }
            _ => KeyFlow::Unhandled,
        }
    }

    /// Projette les réponses daemon concernant `OverviewMetaState`.
    pub(crate) fn apply_update(&mut self, update: &BackendUpdate) -> Option<String> {
        if let Some(tracked) = self.tracked_command.as_mut()
            && tracked.apply_backend_update(update)
        {
            return Some(tracked.status_line());
        }
        match update {
            BackendUpdate::Connected { .. } => {
                if matches!(self.load_state, SpaceLoadState::Disconnected(_)) {
                    self.load_state = SpaceLoadState::Ready;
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
                    OperationName::GetDaemonStatus
                        | OperationName::GetOverview
                        | OperationName::ListAlerts
                        | OperationName::ListGuidedTemplates
                ) =>
            {
                let msg = format_ipc_error(error);
                self.load_state = SpaceLoadState::Error(msg.clone());
                Some(format!("Overview ({}) : {msg}", operation.as_str()))
            }
            _ => None,
        }
    }

    fn project_query(&mut self, operation: OperationName, result: &Value) -> Option<String> {
        match operation {
            OperationName::GetDaemonStatus | OperationName::GetOverview => {
                if let Some(mode) = result.get("mode").and_then(Value::as_str) {
                    self.daemon_mode = Some(sanitize_single_line(mode));
                }
                if let Some(pool) = result.get("pool").or_else(|| result.get("admission")) {
                    if let Some(v) = pool.get("active_slots").and_then(Value::as_u64) {
                        self.active_slots = u16::try_from(v).unwrap_or(u16::MAX);
                    }
                    if let Some(v) = pool.get("effective_limit").and_then(Value::as_u64) {
                        self.effective_limit = u16::try_from(v).unwrap_or(50).min(50);
                    }
                    self.requested_limit = pool
                        .get("requested_limit")
                        .and_then(Value::as_u64)
                        .map(|v| u16::try_from(v).unwrap_or(50).min(50));
                    if let Some(v) = pool.get("control_reserve").and_then(Value::as_u64) {
                        self.control_reserve = u16::try_from(v).unwrap_or(1);
                    }
                    if let Some(v) = pool.get("queued_count").and_then(Value::as_u64) {
                        self.pending_tasks = usize::try_from(v).unwrap_or(usize::MAX);
                    }
                    self.capacity_loaded = true;
                }
                if let Some(approvals) = result.get("pending_approvals").and_then(Value::as_u64) {
                    self.pending_approvals = usize::try_from(approvals).unwrap_or(usize::MAX);
                }
                self.load_state = SpaceLoadState::Ready;
                None
            }
            OperationName::GetStateSnapshot => {
                if let Some(daemon) = result.get("daemon")
                    && let Some(mode) = daemon.get("mode").and_then(Value::as_str)
                {
                    self.daemon_mode = Some(sanitize_single_line(mode));
                }
                self.load_state = SpaceLoadState::Ready;
                None
            }
            OperationName::ListAlerts => {
                let items = result
                    .get("alerts")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array());
                if let Some(arr) = items {
                    self.alerts = arr
                        .iter()
                        .enumerate()
                        .map(|(i, item)| AlertSummary {
                            id: item
                                .get("alert_id")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("alert-{i}"), sanitize_single_line),
                            severity: item
                                .get("severity")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("info"), sanitize_single_line),
                            blocking: item
                                .get("blocking")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            message: item
                                .get("message")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("Alerte"), sanitize_single_line),
                        })
                        .collect();
                    self.load_state = SpaceLoadState::Ready;
                }
                None
            }
            OperationName::ListGuidedTemplates => {
                if let Some(arr) = result
                    .get("templates")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    let parsed: Vec<GuidedTemplateEntry> = arr
                        .iter()
                        .filter_map(|item| {
                            let id = item.get("template_id").and_then(Value::as_str)?;
                            let title = item
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or(id);
                            let model_policy = item
                                .get("model_policy")
                                .and_then(Value::as_str)
                                .unwrap_or("forbidden");
                            let recommended = item
                                .get("recommended")
                                .and_then(Value::as_bool)
                                .unwrap_or(id == "template.reconcile-csv");
                            let missing = item
                                .get("missing_prerequisites")
                                .and_then(Value::as_array)
                                .map(|list| {
                                    list.iter()
                                        .filter_map(Value::as_str)
                                        .map(sanitize_single_line)
                                        .collect()
                                })
                                .unwrap_or_default();
                            Some(GuidedTemplateEntry {
                                id: sanitize_single_line(id),
                                title: sanitize_single_line(title),
                                model_policy: sanitize_single_line(model_policy),
                                recommended_default: recommended,
                                missing_prerequisites: missing,
                            })
                        })
                        .collect();
                    if !parsed.is_empty() {
                        self.templates = parsed;
                        self.selected_template = 0;
                    }
                    self.load_state = SpaceLoadState::Ready;
                }
                None
            }
            _ => None,
        }
    }
}

fn apply_selected_template(state: &mut TuiState, transport: Transport<'_>) {
    let Some(tpl) = state
        .spaces
        .overview_meta
        .templates
        .get(state.spaces.overview_meta.selected_template)
        .cloned()
    else {
        state.status_line = String::from("Aucun gabarit Q-20 sélectionné");
        return;
    };
    let mut payload = Map::new();
    payload.insert(String::from("template_id"), Value::String(tpl.id.clone()));
    payload.insert(
        String::from("model_policy"),
        Value::String(tpl.model_policy.clone()),
    );
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = project_id.map_or_else(Uuid::nil, ProjectId::as_uuid);
    let attempt = dispatch_tracked_command(
        &state.connection,
        state.authority_generation,
        state.spaces.overview_meta.tracked_command.as_ref(),
        transport,
        OperationName::ApplyGuidedSetup,
        tpl.id,
        project_id,
        aggregate_id,
        state.draft_base_revision,
        payload,
    );
    match attempt {
        crate::spaces::theme::DispatchAttempt::Sent(tracked) => {
            state.status_line = tracked.status_line();
            state.spaces.overview_meta.tracked_command = Some(tracked);
        }
        crate::spaces::theme::DispatchAttempt::Blocked(reason) => {
            state.status_line = reason;
        }
    }
}

/// Dessine l'espace `Overview` : préserve `overview::draw` en vue Missions tout en affichant
/// l'état daemon / capacité `5/50` / alertes et la sous-vue `DashboardAndOnboarding`.
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let meta = &state.spaces.overview_meta;
    if meta.sub_view == OverviewSubView::DashboardAndOnboarding {
        draw_dashboard(frame, area, state);
        return;
    }
    if area.height >= 26 {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(2), Constraint::Min(10)])
            .split(area);
        if let (Some(strip), Some(body)) = (split.first().copied(), split.get(1).copied()) {
            draw_meta_strip(frame, strip, state);
            overview::draw(frame, body, state);
            return;
        }
    }
    overview::draw(frame, area, state);
}

fn draw_meta_strip(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let meta = &state.spaces.overview_meta;
    let caps = &state.capabilities;
    let (badge, badge_style) = status_badge(
        match &state.connection {
            ConnectionBanner::Connected { .. } => SemanticStatus::Ready,
            ConnectionBanner::Connecting => SemanticStatus::Attention,
            ConnectionBanner::Disconnected { .. } => SemanticStatus::Disconnected,
            ConnectionBanner::ResyncRequired { .. } => SemanticStatus::ResyncRequired,
        },
        caps.no_color,
    );
    let daemon_label = meta.daemon_mode.as_deref().unwrap_or("non lu");
    let line1 = Line::from(vec![
        Span::styled(badge, badge_style),
        Span::raw(format!(
            " Daemon: {daemon_label} · {} · {}",
            meta.capacity_summary(),
            meta.alerts_summary()
        )),
    ]);
    let line2 = Line::from(Span::styled(
        fit(
            "g: Tableau daemon & démarrage guidé Q-20 · p: pause mission · r: actualiser · i: détail",
            area.width,
            caps,
        ),
        ovpt_muted_style(caps.no_color),
    ));
    frame.render_widget(Paragraph::new(vec![line1, line2]), area);
}

fn draw_dashboard(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let meta = &state.spaces.overview_meta;
    let caps = &state.capabilities;
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(4),
            Constraint::Min(8),
            Constraint::Length(1),
        ])
        .split(area);
    let (Some(hdr), Some(summary), Some(body), Some(hints)) = (
        rows.first().copied(),
        rows.get(1).copied(),
        rows.get(2).copied(),
        rows.get(3).copied(),
    ) else {
        return;
    };

    draw_space_header_bar(
        frame,
        hdr,
        "Overview",
        "Statut Daemon, Capacité 5/50 & Démarrage guidé Q-20",
        &meta.load_state,
        caps,
    );

    let daemon_label = meta.daemon_mode.as_deref().unwrap_or("non lu");
    let mut summary_lines = vec![
        Line::from(format!(
            "Daemon : {daemon_label} | {} | {}",
            meta.capacity_summary(),
            meta.alerts_summary()
        )),
        Line::from(
            meta.tracked_command
                .as_ref()
                .map_or_else(
                    || String::from("Commande guidée : aucune demande (ApplyGuidedSetup ne lance pas StartRun)"),
                    TrackedMutation::status_line,
                ),
        ),
    ];
    if let Some(blocking) = meta.alerts.iter().find(|a| a.blocking) {
        summary_lines.push(Line::from(format!(
            "[BLOQUE] Alerte hors filtre : {} — {}",
            blocking.id, blocking.message
        )));
    }
    draw_text_panel(
        frame,
        summary,
        " Synthèse Daemon & Alertes ",
        summary_lines,
        false,
        caps,
    );

    let template_rows: Vec<String> = meta
        .templates
        .iter()
        .map(|t| {
            let rec = if t.recommended_default {
                "[RECOMMANDE] "
            } else {
                ""
            };
            let prereqs = if t.missing_prerequisites.is_empty() {
                String::from("prérequis OK")
            } else {
                format!("manque: {}", t.missing_prerequisites.join(", "))
            };
            format!("{rec}{} ({}) · {}", t.id, t.model_policy, prereqs)
        })
        .collect();

    if area.width >= 100 && state.inspector_open {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
            .split(body);
        if let (Some(left), Some(right)) = (cols.first().copied(), cols.get(1).copied()) {
            draw_selectable_list(
                frame,
                left,
                " Catalogue Q-20 (6 gabarits) ",
                &template_rows,
                meta.selected_template,
                true,
                caps,
                "(aucun gabarit)",
            );
            draw_text_panel(
                frame,
                right,
                " Détail Gabarit Q-20 ",
                selected_template_lines(meta),
                false,
                caps,
            );
        }
    } else {
        draw_selectable_list(
            frame,
            body,
            " Catalogue Q-20 (6 gabarits) ",
            &template_rows,
            meta.selected_template,
            true,
            caps,
            "(aucun gabarit)",
        );
    }

    draw_hints_bar(
        frame,
        hints,
        "j/k: choisir gabarit · a: ApplyGuidedSetup (sans StartRun) · r: actualiser · g/Esc: Missions",
        caps,
    );
}

fn selected_template_lines(meta: &OverviewMetaState) -> Vec<Line<'static>> {
    let Some(tpl) = meta.templates.get(meta.selected_template) else {
        return vec![Line::from("Aucun gabarit sélectionné")];
    };
    let mut lines = vec![
        Line::from(format!("ID : {}", tpl.id)),
        Line::from(format!("Titre : {}", tpl.title)),
        Line::from(format!("Politique modèle : {}", tpl.model_policy)),
        Line::from(format!(
            "Recommandé profil vierge : {}",
            if tpl.recommended_default { "oui" } else { "non" }
        )),
        Line::from("Règle : ApplyGuidedSetup prépare les agrégats locaux sans StartRun."),
    ];
    if tpl.missing_prerequisites.is_empty() {
        lines.push(Line::from("Prérequis : tous satisfaits"));
    } else {
        lines.push(Line::from(format!(
            "Prérequis manquants : {}",
            tpl.missing_prerequisites.join(", ")
        )));
    }
    lines
}

/// Lignes complètes de `Overview` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let mut lines = overview::linear_lines(state);
    let meta = &state.spaces.overview_meta;
    lines.push(Line::from(format!(
        "Daemon : {} | {}",
        meta.daemon_mode.as_deref().unwrap_or("non lu"),
        meta.capacity_summary()
    )));
    lines.push(Line::from(meta.alerts_summary()));
    for alert in &meta.alerts {
        lines.push(Line::from(format!(
            "Alerte [{}]{} : {}",
            alert.severity,
            if alert.blocking { " [BLOQUE]" } else { "" },
            alert.message
        )));
    }
    if let Some(tpl) = meta.templates.get(meta.selected_template) {
        lines.push(Line::from(format!(
            "Gabarit Q-20 sélectionné : {} ({})",
            tpl.id, tpl.model_policy
        )));
    }
    if let Some(tracked) = &meta.tracked_command {
        lines.push(Line::from(tracked.status_line()));
    }
    lines
}
