// SPDX-License-Identifier: Apache-2.0
//! Espace `Agents` (`PAR-AGENTS-01..05`) : hiérarchie `N+2/N+1/N` des agents logiques et sessions,
//! file d'invocations et tentatives, manifeste de contexte (`autorisé`/`sélectionné`/`transmis`/
//! `réception inconnue`) et actions explicites (`PauseMission`, `ResumeMission`,
//! `RequestInterruption`, `RequestAgentReassignment`).

use std::collections::HashSet;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::Line;
use serde_json::{Map, Value};
use unleash_domain::{MissionId, ProjectId, Revision};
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
use crate::state::TuiState;

/// Panneau actif dans `Agents`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentsPane {
    /// Arbre hiérarchique `N+2 / N+1 / N`.
    #[default]
    Tree,
    /// File d'invocations et tentatives.
    Invocations,
    /// Manifeste contexte & provenance.
    Context,
}

impl AgentsPane {
    const fn next(self) -> Self {
        match self {
            Self::Tree => Self::Invocations,
            Self::Invocations => Self::Context,
            Self::Context => Self::Tree,
        }
    }

    const fn prev(self) -> Self {
        match self {
            Self::Tree => Self::Context,
            Self::Invocations => Self::Tree,
            Self::Context => Self::Invocations,
        }
    }
}

/// Agent logique projeté depuis `ListAgents` / `GetAgent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProjection {
    /// Identifiant de l'agent.
    pub agent_id: String,
    /// Parent hiérarchique (`N+2` -> `N+1` -> `N`).
    pub parent_id: Option<String>,
    /// Niveau hiérarchique (`N+2`, `N+1`, `N`).
    pub level: String,
    /// Nom assaini.
    pub name: String,
    /// Rôle exact.
    pub role: String,
    /// État logique (`active`, `dormant`, `blocked`, `queued`, `waiting_tool`, `error`, `retired`).
    pub logical_state: String,
    /// Session durable active éventuelle.
    pub session_id: Option<String>,
    /// Invocation en cours ou dernière tentative.
    pub invocation_state: String,
    /// Modèle effectif.
    pub model: String,
    /// Mission de rattachement éventuelle pour les actions pause/reprise.
    pub mission_id: Option<MissionId>,
    /// Révision courante de l'agent/mission.
    pub revision: Revision,
    /// Profondeur d'affichage.
    pub depth: u8,
}

/// Entrée de file d'invocations et tentatives (`ListInvocations` / `GetInvocation`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvocationEntry {
    /// Identifiant de l'invocation.
    pub invocation_id: String,
    /// Agent logique propriétaire.
    pub agent_id: String,
    /// Numéro de tentative.
    pub attempt_ordinal: u32,
    /// Statut (`queued`, `running`, `waiting_tool`, `completed`, `failed`, `interrupted`).
    pub state: String,
    /// Outil ou étape attendue.
    pub detail: String,
}

/// Manifeste de contexte distinguant autorisé, sélectionné, transmis et réception inconnue.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ContextManifestProjection {
    /// Éléments autorisés par la politique de portée.
    pub authorized_count: usize,
    /// Éléments sélectionnés pour l'appel.
    pub selected_count: usize,
    /// Éléments effectivement transmis au modèle.
    pub transmitted_count: usize,
    /// Éléments dont la réception fournisseur reste inconnue.
    pub unknown_reception_count: usize,
    /// Nombre de compactions exécutées.
    pub compaction_count: usize,
    /// Résumé des sources & exclusions.
    pub notes: Vec<String>,
}

/// Action demandée sur un agent ou sa mission en attente de confirmation clavier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentActionKind {
    /// Mettre en pause la mission associée (`PauseMission`).
    Pause,
    /// Reprendre la mission associée (`ResumeMission`).
    Resume,
    /// Interrompre l'invocation en cours (`RequestInterruption`).
    Interrupt,
    /// Réaffecter au prochain point sûr (`RequestAgentReassignment`).
    Reassign,
}

impl AgentActionKind {
    const fn operation(self) -> OperationName {
        match self {
            Self::Pause => OperationName::PauseMission,
            Self::Resume => OperationName::ResumeMission,
            Self::Interrupt => OperationName::RequestInterruption,
            Self::Reassign => OperationName::RequestAgentReassignment,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Pause => "PauseMission",
            Self::Resume => "ResumeMission",
            Self::Interrupt => "RequestInterruption",
            Self::Reassign => "RequestAgentReassignment",
        }
    }
}

/// État complet de l'espace `Agents`.
#[derive(Debug)]
pub struct AgentsState {
    /// État de cycle de vie de projection.
    pub load_state: SpaceLoadState,
    /// Panneau focalisé.
    pub pane: AgentsPane,
    /// Agents lus dans le daemon.
    pub entries: Vec<AgentProjection>,
    /// Identifiants d'agents repliés dans l'arbre.
    pub collapsed_ids: HashSet<String>,
    /// Sélection dans la liste visible d'agents.
    pub selected_agent: usize,
    /// File des invocations / tentatives.
    pub invocations: Vec<InvocationEntry>,
    /// Sélection dans `invocations`.
    pub selected_invocation: usize,
    /// Manifeste de contexte de l'agent/invocation sélectionné.
    pub context_manifest: Option<ContextManifestProjection>,
    /// Confirmation explicite avant émission d'une interruption/pause/réaffectation.
    pub pending_action: Option<(AgentActionKind, String)>,
    /// Dernière commande suivie.
    pub tracked_command: Option<TrackedMutation>,
}

impl Default for AgentsState {
    fn default() -> Self {
        Self {
            load_state: SpaceLoadState::Empty,
            pane: AgentsPane::Tree,
            entries: Vec::new(),
            collapsed_ids: HashSet::new(),
            selected_agent: 0,
            invocations: Vec::new(),
            selected_invocation: 0,
            context_manifest: None,
            pending_action: None,
            tracked_command: None,
        }
    }
}

impl AgentsState {
    fn visible_entries(&self, filter: &str) -> Vec<&AgentProjection> {
        let needle = filter.trim().to_lowercase();
        self.entries
            .iter()
            .filter(|entry| {
                if !needle.is_empty() {
                    return entry.name.to_lowercase().contains(&needle)
                        || entry.role.to_lowercase().contains(&needle)
                        || entry.logical_state.to_lowercase().contains(&needle);
                }
                !entry
                    .parent_id
                    .as_ref()
                    .is_some_and(|p| self.collapsed_ids.contains(p))
            })
            .collect()
    }

    /// Gère les touches propres à `Agents`.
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
        let visible_len = state
            .spaces
            .agents
            .visible_entries(&state.filter_query)
            .len();
        let ag = &mut state.spaces.agents;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') => {
                ag.pane = ag.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') => {
                ag.pane = ag.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                match ag.pane {
                    AgentsPane::Tree => move_index(&mut ag.selected_agent, visible_len, true),
                    AgentsPane::Invocations => {
                        move_index(&mut ag.selected_invocation, ag.invocations.len(), true);
                    }
                    AgentsPane::Context => {}
                }
                KeyFlow::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                match ag.pane {
                    AgentsPane::Tree => move_index(&mut ag.selected_agent, visible_len, false),
                    AgentsPane::Invocations => {
                        move_index(&mut ag.selected_invocation, ag.invocations.len(), false);
                    }
                    AgentsPane::Context => {}
                }
                KeyFlow::Handled
            }
            KeyCode::Enter => {
                if ag.pane == AgentsPane::Tree {
                    let target_id = ag
                        .visible_entries(&state.filter_query)
                        .get(ag.selected_agent)
                        .map(|e| e.agent_id.clone());
                    if let Some(id) = target_id
                        && !ag.collapsed_ids.remove(&id)
                    {
                        ag.collapsed_ids.insert(id);
                    }
                }
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                let project_id = state.spaces.overview.selected_project;
                let sent =
                    request_query(transport, OperationName::ListAgents, project_id, Map::new());
                let _ = request_query(
                    transport,
                    OperationName::ListInvocations,
                    project_id,
                    Map::new(),
                );
                if sent {
                    state.spaces.agents.load_state = SpaceLoadState::Loading;
                    state.status_line =
                        String::from("Agents : lecture de l'arbre et des invocations…");
                } else {
                    state.status_line =
                        String::from("Transport indisponible : lecture Agents non émise");
                }
                KeyFlow::Handled
            }
            KeyCode::Char('p') => {
                request_agent_action(state, AgentActionKind::Pause, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('u') => {
                request_agent_action(state, AgentActionKind::Resume, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('x') => {
                request_agent_action(state, AgentActionKind::Interrupt, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('t') => {
                request_agent_action(state, AgentActionKind::Reassign, transport);
                KeyFlow::Handled
            }
            KeyCode::Esc => {
                if state.spaces.agents.pending_action.take().is_some() {
                    state.status_line = String::from("Action agent annulée");
                    return KeyFlow::Handled;
                }
                KeyFlow::Unhandled
            }
            _ => KeyFlow::Unhandled,
        }
    }

    /// Projette les réponses backend dans `AgentsState`.
    pub(crate) fn apply_update(&mut self, update: &BackendUpdate) -> Option<String> {
        if let Some(tracked) = self.tracked_command.as_mut()
            && tracked.apply_backend_update(update)
        {
            return Some(tracked.status_line());
        }
        match update {
            BackendUpdate::Connected { .. } => {
                if matches!(self.load_state, SpaceLoadState::Disconnected(_)) {
                    self.load_state = if self.entries.is_empty() {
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
                    OperationName::ListAgents
                        | OperationName::GetAgent
                        | OperationName::ListInvocations
                        | OperationName::GetInvocation
                        | OperationName::GetContextManifest
                ) =>
            {
                let msg = format_ipc_error(error);
                self.load_state = SpaceLoadState::Error(msg.clone());
                Some(format!("Agents ({}) : {msg}", operation.as_str()))
            }
            _ => None,
        }
    }

    fn project_query(&mut self, operation: OperationName, result: &Value) -> Option<String> {
        match operation {
            OperationName::ListAgents => {
                let items = result
                    .get("agents")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array());
                if let Some(arr) = items {
                    self.entries = arr
                        .iter()
                        .enumerate()
                        .map(|(i, item)| AgentProjection {
                            agent_id: item
                                .get("agent_id")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("agent-{i}"), sanitize_single_line),
                            parent_id: item
                                .get("parent_id")
                                .and_then(Value::as_str)
                                .map(sanitize_single_line),
                            level: item
                                .get("level")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("N"), sanitize_single_line),
                            name: item
                                .get("name")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("Agent-{i}"), sanitize_single_line),
                            role: item
                                .get("role")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("worker"), sanitize_single_line),
                            logical_state: item
                                .get("logical_state")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("dormant"), sanitize_single_line),
                            session_id: item
                                .get("session_id")
                                .and_then(Value::as_str)
                                .map(sanitize_single_line),
                            invocation_state: item
                                .get("invocation_state")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("none"), sanitize_single_line),
                            model: item
                                .get("model")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("non défini"), sanitize_single_line),
                            mission_id: item
                                .get("mission_id")
                                .and_then(Value::as_str)
                                .and_then(|s| s.parse().ok()),
                            revision: Revision::new(
                                item.get("revision").and_then(Value::as_u64).unwrap_or(0),
                            ),
                            depth: u8::try_from(
                                item.get("depth").and_then(Value::as_u64).unwrap_or(0),
                            )
                            .unwrap_or(2),
                        })
                        .collect();
                    self.selected_agent = 0;
                    self.load_state = if self.entries.is_empty() {
                        SpaceLoadState::Empty
                    } else {
                        SpaceLoadState::Ready
                    };
                }
                None
            }
            OperationName::ListInvocations => {
                if let Some(arr) = result
                    .get("invocations")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.invocations = arr
                        .iter()
                        .enumerate()
                        .map(|(i, item)| InvocationEntry {
                            invocation_id: item
                                .get("invocation_id")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("inv-{i}"), sanitize_single_line),
                            agent_id: item
                                .get("agent_id")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("-"), sanitize_single_line),
                            attempt_ordinal: u32::try_from(
                                item.get("attempt_ordinal")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1),
                            )
                            .unwrap_or(u32::MAX),
                            state: item
                                .get("state")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("queued"), sanitize_single_line),
                            detail: item
                                .get("detail")
                                .and_then(Value::as_str)
                                .map_or_else(String::new, sanitize_single_line),
                        })
                        .collect();
                    self.selected_invocation = 0;
                }
                None
            }
            OperationName::GetContextManifest | OperationName::GetInvocationManifest => {
                let usize_field = |name: &str| {
                    usize::try_from(result.get(name).and_then(Value::as_u64).unwrap_or(0))
                        .unwrap_or(usize::MAX)
                };
                self.context_manifest = Some(ContextManifestProjection {
                    authorized_count: usize_field("authorized_count"),
                    selected_count: usize_field("selected_count"),
                    transmitted_count: usize_field("transmitted_count"),
                    unknown_reception_count: usize_field("unknown_reception_count"),
                    compaction_count: usize_field("compaction_count"),
                    notes: result
                        .get("notes")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(sanitize_single_line)
                                .collect()
                        })
                        .unwrap_or_default(),
                });
                None
            }
            _ => None,
        }
    }
}

fn request_agent_action(state: &mut TuiState, kind: AgentActionKind, transport: Transport<'_>) {
    let target = state
        .spaces
        .agents
        .visible_entries(&state.filter_query)
        .get(state.spaces.agents.selected_agent)
        .cloned()
        .cloned();
    let Some(agent) = target else {
        state.status_line = String::from("Aucun agent sélectionné : action non émise");
        return;
    };
    let expected_key = (kind, agent.agent_id.clone());
    if state.spaces.agents.pending_action.as_ref() != Some(&expected_key) {
        state.spaces.agents.pending_action = Some(expected_key);
        state.status_line = format!(
            "Confirmation : rappuyer pour {} sur {} (Esc: annuler)",
            kind.label(),
            agent.agent_id
        );
        return;
    }
    state.spaces.agents.pending_action = None;

    let mut payload = Map::new();
    payload.insert(
        String::from("agent_id"),
        Value::String(agent.agent_id.clone()),
    );
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = agent
        .mission_id
        .map(MissionId::as_uuid)
        .or_else(|| agent.agent_id.parse::<Uuid>().ok())
        .unwrap_or_else(Uuid::nil);

    match dispatch_tracked_command(
        &state.connection,
        state.authority_generation,
        state.spaces.agents.tracked_command.as_ref(),
        transport,
        kind.operation(),
        agent.agent_id,
        project_id,
        aggregate_id,
        agent.revision,
        payload,
    ) {
        DispatchAttempt::Sent(tracked) => {
            state.status_line = tracked.status_line();
            state.spaces.agents.tracked_command = Some(tracked);
        }
        DispatchAttempt::Blocked(reason) => state.status_line = reason,
    }
}

/// Dessine l'espace `Agents` (`120x40` multi-panneaux, `80x24` compact).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let ag = &state.spaces.agents;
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
        "Agents",
        "Arbre N+2/N+1/N, Sessions, Invocations & Contexte",
        &ag.load_state,
        caps,
    );

    let visible = ag.visible_entries(&state.filter_query);
    let tree_rows: Vec<String> = visible
        .iter()
        .map(|a| {
            let indent = "  ".repeat(usize::from(a.depth));
            format!(
                "{indent}{} {} [{}|inv:{}] {}",
                a.level, a.name, a.logical_state, a.invocation_state, a.model
            )
        })
        .collect();
    let inv_rows: Vec<String> = ag
        .invocations
        .iter()
        .map(|inv| {
            format!(
                "{} · agent {} · tent.#{} [{}] {}",
                inv.invocation_id, inv.agent_id, inv.attempt_ordinal, inv.state, inv.detail
            )
        })
        .collect();
    let ctx_lines = context_lines(ag, &visible);

    if area.width >= 100 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(if state.inspector_open {
                vec![
                    Constraint::Percentage(36),
                    Constraint::Percentage(34),
                    Constraint::Percentage(30),
                ]
            } else {
                vec![Constraint::Percentage(52), Constraint::Percentage(48)]
            })
            .split(body);
        if let Some(left) = cols.first().copied() {
            draw_selectable_list(
                frame,
                left,
                " Arbre Agents & Sessions ",
                &tree_rows,
                ag.selected_agent,
                ag.pane == AgentsPane::Tree,
                caps,
                "Aucun agent actif (normal pour une mission mécanique sans agent)",
            );
        }
        if let Some(center) = cols.get(1).copied() {
            draw_selectable_list(
                frame,
                center,
                " File Invocations & Tentatives ",
                &inv_rows,
                ag.selected_invocation,
                ag.pane == AgentsPane::Invocations,
                caps,
                "Aucune invocation en file",
            );
        }
        if state.inspector_open
            && let Some(right) = cols.get(2).copied()
        {
            draw_text_panel(
                frame,
                right,
                " Contexte & Actions ",
                ctx_lines,
                ag.pane == AgentsPane::Context,
                caps,
            );
        }
    } else {
        match ag.pane {
            AgentsPane::Tree => draw_selectable_list(
                frame,
                body,
                " Arbre Agents & Sessions ",
                &tree_rows,
                ag.selected_agent,
                true,
                caps,
                "Aucun agent actif (normal pour une mission mécanique sans agent)",
            ),
            AgentsPane::Invocations => draw_selectable_list(
                frame,
                body,
                " File Invocations & Tentatives ",
                &inv_rows,
                ag.selected_invocation,
                true,
                caps,
                "Aucune invocation en file",
            ),
            AgentsPane::Context => {
                draw_text_panel(frame, body, " Contexte & Actions ", ctx_lines, true, caps);
            }
        }
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l: panneau · j/k: naviguer · p: pause · u: reprise · x: interrompre · t: réaffecter · r: relire",
        caps,
    );
}

fn context_lines(ag: &AgentsState, visible: &[&AgentProjection]) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(String::from("Espace : Agents"))];
    if let Some(agent) = visible.get(ag.selected_agent) {
        lines.push(Line::from(format!(
            "Agent : {} ({}) · rôle {}",
            agent.name, agent.agent_id, agent.role
        )));
        lines.push(Line::from(format!(
            "Logique : {} | Session : {} | Invocation : {}",
            agent.logical_state,
            agent.session_id.as_deref().unwrap_or("aucune"),
            agent.invocation_state
        )));
    }
    if let Some(ctx) = &ag.context_manifest {
        lines.push(Line::from(format!(
            "Manifest : autorisé {} / sélectionné {} / transmis {} / inconnu {}",
            ctx.authorized_count,
            ctx.selected_count,
            ctx.transmitted_count,
            ctx.unknown_reception_count
        )));
        lines.push(Line::from(format!(
            "Compactions : {}",
            ctx.compaction_count
        )));
        for note in ctx.notes.iter().take(4) {
            lines.push(Line::from(format!("  - {note}")));
        }
    } else {
        lines.push(Line::from("Manifeste contexte : aucune lecture chargée"));
    }
    if let Some(tracked) = &ag.tracked_command {
        lines.push(Line::from(tracked.status_line()));
    }
    lines
}

/// Lignes de `Agents` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let ag = &state.spaces.agents;
    let visible = ag.visible_entries(&state.filter_query);
    let mut lines = vec![
        Line::from("Espace : Agents"),
        Line::from(format!("État Agents : {}", ag.load_state.summary())),
        Line::from(format!(
            "Agents chargés : {} ({} visibles) | Invocations : {}",
            ag.entries.len(),
            visible.len(),
            ag.invocations.len()
        )),
    ];
    for (idx, a) in visible.iter().enumerate() {
        let mark = if idx == ag.selected_agent { "> " } else { "  " };
        lines.push(Line::from(format!(
            "{mark}{} {} [{}|inv:{}] {}",
            a.level, a.name, a.logical_state, a.invocation_state, a.model
        )));
    }
    lines.extend(context_lines(ag, &visible));
    lines
}
