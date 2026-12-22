// SPDX-License-Identifier: Apache-2.0
//! Espace `Agents` (`PAR-AGENTS-01..05`) : hiérarchie `N+2/N+1/N` des agents logiques et sessions,
//! file d'invocations et tentatives (`GetAgent`, `GetInvocation`), manifeste de contexte
//! (`autorisé`/`sélectionné`/`transmis`/`réception inconnue`) et actions explicites confirmées
//! (`PauseMission`, `ResumeMission`, `RequestInterruption`, `RequestAgentReassignment`,
//! `CreateAgent`, `AssignTask`).

use std::collections::{HashMap, HashSet};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use serde_json::{Map, Value};
use unleash_domain::{MissionId, ProjectId, Revision};
use unleash_protocol::OperationName;
use uuid::Uuid;

use crate::backend::BackendUpdate;
use crate::sanitize::sanitize_single_line;
use crate::spaces::theme::{
    ConfirmStep, PendingConfirmation, SelectableList, SpaceLoadState, TrackedMutation,
    ascii_fold_opt, draw_hints_bar, draw_selectable_list, draw_space_header_bar, draw_text_panel,
    format_ipc_error, move_index, request_query, restore_selection_by_id, split_space_frame,
    split_wide_columns, step_confirmation, step_list_navigation,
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
    /// Gouvernance propre à la portée consultée, sans la confondre avec l’état d’exécution.
    pub governance: Option<Value>,
    /// Gouvernance globale héritée, conservée séparément de la portée projet.
    pub global_governance: Option<Value>,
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
    /// Outil, motif d'attente ou étape attendue.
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

    const fn consequence(self) -> &'static str {
        match self {
            Self::Pause => "Mettre en pause la mission de rattachement",
            Self::Resume => "Reprendre la mission en pause",
            Self::Interrupt => "Demander l'interruption coopérative de l'invocation",
            Self::Reassign => "Réaffecter la tâche au prochain point sûr",
        }
    }
}

/// Coordonnées d'une tâche prête pour `CreateAgent` / `AssignTask`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyTaskTarget {
    /// Identifiant de la mission propriétaire.
    pub mission_id: MissionId,
    /// Révision de la mission.
    pub mission_revision: Revision,
    /// Identifiant de la tâche prête.
    pub task_id: Uuid,
    /// Révision de la tâche.
    pub task_revision: Revision,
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
    /// Coordonnées éventuelles d'une tâche prête pour `CreateAgent` / `AssignTask`.
    pub ready_task: Option<ReadyTaskTarget>,
    /// Confirmation explicite avant émission d'une mutation (`y`/`Entrée`).
    pub pending_confirm: Option<PendingConfirmation>,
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
            ready_task: None,
            pending_confirm: None,
            tracked_command: None,
        }
    }
}

impl AgentsState {
    pub(crate) fn selected_visible_agent(&self, filter: &str) -> Option<&AgentProjection> {
        self.visible_entries(filter)
            .get(self.selected_agent)
            .copied()
    }

    pub(crate) fn clamp_after_filter(&mut self, filter: &str) {
        let n = self.visible_entries(filter).len();
        self.selected_agent = self.selected_agent.min(n.saturating_sub(1));
    }

    fn visible_entries(&self, filter: &str) -> Vec<&AgentProjection> {
        let needle = filter.trim().to_lowercase();
        let parents: HashMap<&str, &str> = self
            .entries
            .iter()
            .filter_map(|entry| Some((entry.agent_id.as_str(), entry.parent_id.as_deref()?)))
            .collect();
        self.entries
            .iter()
            .filter(|entry| {
                if !needle.is_empty() {
                    return entry.name.to_lowercase().contains(&needle)
                        || entry.role.to_lowercase().contains(&needle)
                        || entry.logical_state.to_lowercase().contains(&needle);
                }
                let mut ancestor = entry.parent_id.as_deref();
                for _ in 0..self.entries.len() {
                    let Some(id) = ancestor else { break };
                    if self.collapsed_ids.contains(id) {
                        return false;
                    }
                    ancestor = parents.get(id).copied();
                }
                true
            })
            .collect()
    }

    /// Gère les touches propres à `Agents`.
    pub(crate) fn handle_key(
        state: &mut TuiState,
        key: KeyEvent,
        transport: Transport<'_>,
    ) -> KeyFlow {
        if !matches!(
            step_confirmation(
                &mut state.spaces.agents.pending_confirm,
                key,
                &state.connection,
                state.authority_generation,
                &mut state.spaces.agents.tracked_command,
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
        let visible_len = state
            .spaces
            .agents
            .visible_entries(&state.filter_query)
            .len();
        let ag = &mut state.spaces.agents;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                ag.pane = ag.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
                ag.pane = ag.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                move_agents_selection(ag, visible_len, true);
                KeyFlow::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                move_agents_selection(ag, visible_len, false);
                KeyFlow::Handled
            }
            KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
                match ag.pane {
                    AgentsPane::Tree => {
                        let _ = step_list_navigation(&mut ag.selected_agent, visible_len, key.code);
                    }
                    AgentsPane::Invocations => {
                        let _ = step_list_navigation(
                            &mut ag.selected_invocation,
                            ag.invocations.len(),
                            key.code,
                        );
                    }
                    AgentsPane::Context => {}
                }
                KeyFlow::Handled
            }
            KeyCode::Enter => {
                toggle_selected_tree_node(ag, &state.filter_query);
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                refresh_agents(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('g') => {
                query_selected_agent_or_invocation(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('p') => {
                queue_agent_action(state, AgentActionKind::Pause);
                KeyFlow::Handled
            }
            KeyCode::Char('u') => {
                queue_agent_action(state, AgentActionKind::Resume);
                KeyFlow::Handled
            }
            KeyCode::Char('x') => {
                queue_agent_action(state, AgentActionKind::Interrupt);
                KeyFlow::Handled
            }
            KeyCode::Char('t') => {
                queue_agent_action(state, AgentActionKind::Reassign);
                KeyFlow::Handled
            }
            KeyCode::Char('c') => {
                queue_create_agent(state);
                KeyFlow::Handled
            }
            KeyCode::Char('a') => {
                queue_assign_task(state);
                KeyFlow::Handled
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
            OperationName::ListAgents => self.project_agents(result),
            OperationName::GetAgent => self.project_single_agent(result),
            OperationName::ListInvocations => self.project_invocations(result),
            OperationName::GetInvocation => self.project_single_invocation(result),
            OperationName::GetContextManifest | OperationName::GetInvocationManifest => {
                self.project_context_manifest(result);
            }
            _ => {}
        }
        None
    }

    fn compute_load_state(&self) -> SpaceLoadState {
        if self.entries.is_empty() && self.invocations.is_empty() && self.context_manifest.is_none()
        {
            SpaceLoadState::Empty
        } else {
            SpaceLoadState::Ready
        }
    }

    fn project_agents(&mut self, result: &Value) {
        let Some(arr) = result
            .get("agents")
            .or_else(|| result.get("items"))
            .and_then(Value::as_array)
            .or_else(|| result.as_array())
        else {
            return;
        };
        let previous_id = self
            .entries
            .get(self.selected_agent)
            .map(|a| a.agent_id.clone());
        self.entries = arr
            .iter()
            .enumerate()
            .map(|(i, item)| parse_agent_projection(i, item))
            .collect();
        restore_selection_by_id(
            &self.entries,
            previous_id.as_deref(),
            &mut self.selected_agent,
            |a| a.agent_id.as_str(),
        );
        self.load_state = self.compute_load_state();
    }

    fn project_single_agent(&mut self, result: &Value) {
        let Some(agent_id) = result.get("agent_id").and_then(Value::as_str) else {
            return;
        };
        let parsed = parse_agent_projection(self.entries.len(), result);
        if let Some(existing) = self.entries.iter_mut().find(|a| a.agent_id == agent_id) {
            existing.level = parsed.level;
            existing.logical_state = parsed.logical_state;
            existing.revision = parsed.revision;
            existing.session_id = parsed.session_id;
            existing.parent_id = parsed.parent_id;
            existing.governance = parsed.governance;
            existing.global_governance = parsed.global_governance;
        } else {
            self.entries.push(parsed);
        }
        self.load_state = self.compute_load_state();
    }

    fn project_invocations(&mut self, result: &Value) {
        let Some(arr) = result
            .get("invocations")
            .or_else(|| result.get("items"))
            .and_then(Value::as_array)
            .or_else(|| result.as_array())
        else {
            return;
        };
        let previous_id = self
            .invocations
            .get(self.selected_invocation)
            .map(|i| i.invocation_id.clone());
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
                    .or_else(|| item.get("wait_reason"))
                    .and_then(Value::as_str)
                    .map_or_else(String::new, sanitize_single_line),
            })
            .collect();
        restore_selection_by_id(
            &self.invocations,
            previous_id.as_deref(),
            &mut self.selected_invocation,
            |i| i.invocation_id.as_str(),
        );
        self.load_state = self.compute_load_state();
    }

    fn project_single_invocation(&mut self, result: &Value) {
        let Some(inv_id) = result.get("invocation_id").and_then(Value::as_str) else {
            return;
        };
        let attempt_ordinal = result
            .get("attempts")
            .and_then(Value::as_array)
            .and_then(|arr| arr.last())
            .and_then(|a| a.get("ordinal"))
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(1);
        let entry = InvocationEntry {
            invocation_id: sanitize_single_line(inv_id),
            agent_id: result
                .get("agent_id")
                .and_then(Value::as_str)
                .map_or_else(|| String::from("-"), sanitize_single_line),
            attempt_ordinal,
            state: result
                .get("state")
                .and_then(Value::as_str)
                .map_or_else(|| String::from("queued"), sanitize_single_line),
            detail: result
                .get("wait_reason")
                .and_then(Value::as_str)
                .map_or_else(String::new, sanitize_single_line),
        };
        if let Some(existing) = self
            .invocations
            .iter_mut()
            .find(|i| i.invocation_id == inv_id)
        {
            *existing = entry;
        } else {
            self.invocations.push(entry);
        }
        self.load_state = SpaceLoadState::Ready;
    }

    fn project_context_manifest(&mut self, result: &Value) {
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
    }
}

fn parse_agent_projection(idx: usize, item: &Value) -> AgentProjection {
    AgentProjection {
        agent_id: item
            .get("agent_id")
            .and_then(Value::as_str)
            .map_or_else(|| format!("agent-{idx}"), sanitize_single_line),
        parent_id: item
            .get("parent_id")
            .or_else(|| item.get("organization_parent_id"))
            .and_then(Value::as_str)
            .map(sanitize_single_line),
        level: item
            .get("level")
            .and_then(Value::as_str)
            .map_or_else(|| String::from("N"), sanitize_single_line),
        name: item
            .get("name")
            .and_then(Value::as_str)
            .map_or_else(|| format!("Agent-{idx}"), sanitize_single_line),
        role: item
            .get("role")
            .and_then(Value::as_str)
            .map_or_else(|| String::from("worker"), sanitize_single_line),
        logical_state: item
            .get("logical_state")
            .or_else(|| item.get("state"))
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
        revision: Revision::new(item.get("revision").and_then(Value::as_u64).unwrap_or(0)),
        depth: u8::try_from(item.get("depth").and_then(Value::as_u64).unwrap_or(0)).unwrap_or(2),
        governance: item.get("governance").filter(|v| v.is_object()).cloned(),
        global_governance: item
            .get("global_governance")
            .filter(|v| v.is_object())
            .cloned(),
    }
}

fn move_agents_selection(ag: &mut AgentsState, visible_len: usize, down: bool) {
    match ag.pane {
        AgentsPane::Tree => move_index(&mut ag.selected_agent, visible_len, down),
        AgentsPane::Invocations => {
            move_index(&mut ag.selected_invocation, ag.invocations.len(), down);
        }
        AgentsPane::Context => {}
    }
}

fn toggle_selected_tree_node(ag: &mut AgentsState, filter_query: &str) {
    if ag.pane != AgentsPane::Tree {
        return;
    }
    let target_id = ag
        .visible_entries(filter_query)
        .get(ag.selected_agent)
        .map(|e| e.agent_id.clone());
    if let Some(id) = target_id
        && !ag.collapsed_ids.remove(&id)
    {
        ag.collapsed_ids.insert(id);
    }
}

fn refresh_agents(state: &mut TuiState, transport: Transport<'_>) {
    let project_id = state.spaces.overview.selected_project;
    let sent = request_query(transport, OperationName::ListAgents, project_id, Map::new());
    let _ = request_query(
        transport,
        OperationName::ListInvocations,
        project_id,
        Map::new(),
    );
    if sent {
        state.spaces.agents.load_state = SpaceLoadState::Loading;
        state.status_line = String::from("Agents : lecture de l'arbre et des invocations...");
    } else {
        state.status_line = String::from("Transport indisponible : lecture Agents non émise");
    }
}

fn query_selected_agent_or_invocation(state: &mut TuiState, transport: Transport<'_>) {
    let project_id = state.spaces.overview.selected_project;
    if state.spaces.agents.pane == AgentsPane::Invocations {
        let Some(inv) = state
            .spaces
            .agents
            .invocations
            .get(state.spaces.agents.selected_invocation)
            .cloned()
        else {
            state.status_line = String::from("Aucune invocation sélectionnée pour GetInvocation");
            return;
        };
        let mut payload = Map::new();
        payload.insert(
            String::from("invocation_id"),
            Value::String(inv.invocation_id.clone()),
        );
        payload.insert(String::from("after_attempt_ordinal"), Value::from(0u64));
        payload.insert(String::from("limit"), Value::from(20u64));
        if request_query(transport, OperationName::GetInvocation, project_id, payload) {
            state.status_line = format!("GetInvocation {}...", inv.invocation_id);
        }
        return;
    }
    let Some(agent) = state
        .spaces
        .agents
        .visible_entries(&state.filter_query)
        .get(state.spaces.agents.selected_agent)
        .copied()
        .cloned()
    else {
        state.status_line = String::from("Aucun agent sélectionné pour GetAgent");
        return;
    };
    let mut payload = Map::new();
    payload.insert(
        String::from("agent_id"),
        Value::String(agent.agent_id.clone()),
    );
    if request_query(transport, OperationName::GetAgent, project_id, payload) {
        state.status_line = format!("GetAgent {}...", agent.agent_id);
    }
}

fn queue_agent_action(state: &mut TuiState, kind: AgentActionKind) {
    let target = state
        .spaces
        .agents
        .visible_entries(&state.filter_query)
        .get(state.spaces.agents.selected_agent)
        .copied()
        .cloned();
    let Some(agent) = target else {
        state.status_line = String::from("Aucun agent sélectionné : action non émise");
        return;
    };
    let mut payload = Map::new();
    match kind {
        AgentActionKind::Pause | AgentActionKind::Resume => {
            // MissionTransitionPayload (deny_unknown_fields) n'accepte QUE reason?: String.
            payload.insert(
                String::from("reason"),
                Value::String(String::from("Action explicite depuis TUI Agents")),
            );
        }
        AgentActionKind::Interrupt | AgentActionKind::Reassign => {
            payload.insert(
                String::from("agent_id"),
                Value::String(agent.agent_id.clone()),
            );
        }
    }
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = agent
        .mission_id
        .map(|id| id.as_uuid())
        .or_else(|| agent.agent_id.parse::<Uuid>().ok())
        .unwrap_or_else(Uuid::nil);

    let confirm = PendingConfirmation::new(
        kind.operation(),
        agent.agent_id,
        kind.consequence(),
        project_id,
        aggregate_id,
        agent.revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.agents.pending_confirm = Some(confirm);
}

fn queue_create_agent(state: &mut TuiState) {
    let Some(task) = state.spaces.agents.ready_task.clone() else {
        state.status_line = String::from(
            "CreateAgent requiert une tâche prête (mission_id, mission_revision, task_id, task_revision)",
        );
        return;
    };
    let mut payload = Map::new();
    payload.insert(
        String::from("mission_id"),
        Value::String(task.mission_id.to_string()),
    );
    payload.insert(
        String::from("mission_revision"),
        Value::from(task.mission_revision.as_u64()),
    );
    payload.insert(
        String::from("task_id"),
        Value::String(task.task_id.to_string()),
    );
    payload.insert(
        String::from("task_revision"),
        Value::from(task.task_revision.as_u64()),
    );
    let project_id = state.spaces.overview.selected_project;
    let agent_id = crate::backend::fresh_uuid();
    let confirm = PendingConfirmation::new(
        OperationName::CreateAgent,
        format!("task {}", task.task_id),
        "Créer un agent logique N et sa session durable sur la tâche prête",
        project_id,
        agent_id,
        Revision::INITIAL,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.agents.pending_confirm = Some(confirm);
}

fn queue_assign_task(state: &mut TuiState) {
    let Some(task) = state.spaces.agents.ready_task.clone() else {
        state.status_line = String::from("AssignTask requiert une tâche prête sélectionnée");
        return;
    };
    let Some(agent_id) = state
        .spaces
        .agents
        .visible_entries(&state.filter_query)
        .get(state.spaces.agents.selected_agent)
        .map(|a| a.agent_id.clone())
    else {
        state.status_line = String::from("Aucun agent sélectionné pour AssignTask");
        return;
    };
    let mut payload = Map::new();
    payload.insert(String::from("agent_id"), Value::String(agent_id.clone()));
    let project_id = state.spaces.overview.selected_project;
    let confirm = PendingConfirmation::new(
        OperationName::AssignTask,
        format!("task {} -> {agent_id}", task.task_id),
        "Affecter durablement la tâche et mettre l'invocation en file",
        project_id,
        task.task_id,
        task.task_revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.agents.pending_confirm = Some(confirm);
}

/// Dessine l'espace `Agents` (`120x40` multi-panneaux, `80x24` compact).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let Some((hdr, body, hints)) = split_space_frame(area) else {
        return;
    };
    let ag = &state.spaces.agents;
    let caps = &state.capabilities;

    draw_space_header_bar(
        frame,
        hdr,
        "Agents",
        "Arbre N+2/N+1/N, Sessions, Invocations & Contexte",
        &ag.load_state,
        caps,
    );

    let visible = ag.visible_entries(&state.filter_query);
    let tree_rows = build_tree_rows(&visible, caps.ascii_only);
    let inv_rows = build_invocation_rows(ag, caps.ascii_only);
    let ctx_lines = context_lines(ag, &visible, caps.ascii_only);

    if area.width >= 100 {
        draw_wide(frame, body, state, &tree_rows, &inv_rows, ctx_lines);
    } else {
        draw_narrow(frame, body, state, &tree_rows, &inv_rows, ctx_lines);
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l/Tab: panneau · g: GetAgent/Inv · p/u: Pause/Reprise · x/t: Interr/Réaff · c/a: Create/Assign · r: relire",
        caps,
    );
}

fn build_tree_rows(visible: &[&AgentProjection], ascii: bool) -> Vec<String> {
    visible
        .iter()
        .map(|a| {
            let indent = "  ".repeat(usize::from(a.depth));
            let model = if a.model == "non défini" {
                ascii_fold_opt(ascii, &a.model)
            } else {
                a.model.clone()
            };
            format!(
                "{indent}{} {} [{}|inv:{}] {model}",
                a.level, a.name, a.logical_state, a.invocation_state
            )
        })
        .collect()
}

fn build_invocation_rows(ag: &AgentsState, ascii: bool) -> Vec<String> {
    let sep = if ascii { "|" } else { "·" };
    ag.invocations
        .iter()
        .map(|inv| {
            format!(
                "{} {sep} agent {} {sep} tent.#{} [{}] {}",
                inv.invocation_id, inv.agent_id, inv.attempt_ordinal, inv.state, inv.detail
            )
        })
        .collect()
}

fn draw_wide(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    tree_rows: &[String],
    inv_rows: &[String],
    ctx_lines: Vec<Line<'static>>,
) {
    let ag = &state.spaces.agents;
    let caps = &state.capabilities;
    let (left, center, right) =
        split_wide_columns(body, state.inspector_open, (36, 34, 30), (52, 48));
    if let Some(area) = left {
        draw_selectable_list(
            frame,
            area,
            &SelectableList {
                title: " Arbre Agents & Sessions ",
                rows: tree_rows,
                selected: ag.selected_agent,
                focused: ag.pane == AgentsPane::Tree,
                empty_label: "Aucun agent actif (normal pour une mission mécanique sans agent)",
            },
            caps,
        );
    }
    if let Some(area) = center {
        draw_selectable_list(
            frame,
            area,
            &SelectableList {
                title: " File Invocations & Tentatives ",
                rows: inv_rows,
                selected: ag.selected_invocation,
                focused: ag.pane == AgentsPane::Invocations,
                empty_label: "Aucune invocation en file",
            },
            caps,
        );
    }
    if let Some(area) = right {
        draw_text_panel(
            frame,
            area,
            " Contexte & Actions ",
            ctx_lines,
            ag.pane == AgentsPane::Context,
            caps,
        );
    }
}

fn draw_narrow(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    tree_rows: &[String],
    inv_rows: &[String],
    ctx_lines: Vec<Line<'static>>,
) {
    let ag = &state.spaces.agents;
    let caps = &state.capabilities;
    match ag.pane {
        AgentsPane::Tree => draw_selectable_list(
            frame,
            body,
            &SelectableList {
                title: " Arbre Agents & Sessions ",
                rows: tree_rows,
                selected: ag.selected_agent,
                focused: true,
                empty_label: "Aucun agent actif (normal pour une mission mécanique sans agent)",
            },
            caps,
        ),
        AgentsPane::Invocations => draw_selectable_list(
            frame,
            body,
            &SelectableList {
                title: " File Invocations & Tentatives ",
                rows: inv_rows,
                selected: ag.selected_invocation,
                focused: true,
                empty_label: "Aucune invocation en file",
            },
            caps,
        ),
        AgentsPane::Context => {
            draw_text_panel(frame, body, " Contexte & Actions ", ctx_lines, true, caps);
        }
    }
}

fn governance_lines(agent: &AgentProjection) -> Vec<Line<'static>> {
    [
        ("Autorité", &agent.governance),
        ("Autorité globale", &agent.global_governance),
    ]
    .into_iter()
    .filter_map(|(label, value)| {
        let value = value.as_ref()?;
        Some(Line::from(sanitize_single_line(&format!(
            "{label} {} : {} · portée {}/{} · rév {}{}",
            agent.name,
            value
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("non observée"),
            value
                .get("scope_kind")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            value.get("scope_id").and_then(Value::as_str).unwrap_or("?"),
            value
                .get("revision")
                .map_or_else(|| "?".into(), Value::to_string),
            value
                .get("reason")
                .and_then(Value::as_str)
                .map_or_else(String::new, |r| format!(" · {r}")),
        ))))
    })
    .collect()
}

fn context_lines(
    ag: &AgentsState,
    visible: &[&AgentProjection],
    ascii: bool,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let sep = if ascii { "|" } else { "·" };
    if let Some(agent) = visible.get(ag.selected_agent) {
        lines.extend(governance_lines(agent));
        let role_lbl = ascii_fold_opt(ascii, "rôle");
        lines.push(Line::from(format!(
            "Agent : {} ({}) {sep} {role_lbl} {}",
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
        let auth_lbl = ascii_fold_opt(ascii, "autorisé");
        let sel_lbl = ascii_fold_opt(ascii, "sélectionné");
        lines.push(Line::from(format!(
            "Manifest : {auth_lbl} {} / {sel_lbl} {} / transmis {} / inconnu {}",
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
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Manifeste contexte : aucune lecture chargée",
        )));
    }
    if let Some(confirm) = &ag.pending_confirm {
        lines.push(Line::from(confirm.banner_line_for(ascii)));
    }
    if let Some(tracked) = &ag.tracked_command {
        lines.push(Line::from(tracked.status_line_for(ascii)));
    }
    lines
}

/// Lignes de `Agents` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let ag = &state.spaces.agents;
    let ascii = state.capabilities.ascii_only;
    let visible = ag.visible_entries(&state.filter_query);
    let etat_lbl = ascii_fold_opt(ascii, "État Agents");
    let loaded_lbl = ascii_fold_opt(ascii, "Agents chargés");
    let mut lines = vec![
        Line::from(format!("{etat_lbl} : {}", ag.load_state.summary_for(ascii))),
        Line::from(format!(
            "{loaded_lbl} : {} ({} visibles) | Invocations : {}",
            ag.entries.len(),
            visible.len(),
            ag.invocations.len()
        )),
    ];
    for (idx, a) in visible.iter().enumerate() {
        let mark = if idx == ag.selected_agent { "> " } else { "  " };
        let model = if a.model == "non défini" {
            ascii_fold_opt(ascii, &a.model)
        } else {
            a.model.clone()
        };
        lines.push(Line::from(format!(
            "{mark}{} {} [{}|inv:{}] {model}",
            a.level, a.name, a.logical_state, a.invocation_state
        )));
    }
    for agent in &visible {
        lines.extend(governance_lines(agent));
    }
    lines.extend(context_lines(ag, &visible, ascii));
    lines
}

#[cfg(test)]
mod v2_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn t_v2_tui_agent_governance_keeps_global_and_project_revisions_distinct() {
        let agent = parse_agent_projection(
            0,
            &json!({
                "agent_id":"leader","name":"Pilote","logical_state":"dormant",
                "governance":{"status":"suspended","scope_kind":"project","scope_id":"p","revision":7,"reason":"Pause locale"},
                "global_governance":{"status":"revoked","scope_kind":"global","scope_id":"global","revision":12,"reason":"Révocation globale"}
            }),
        );
        let lines = governance_lines(&agent)
            .into_iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(lines.contains("suspended · portée project/p · rév 7"));
        assert!(lines.contains("revoked · portée global/global · rév 12"));
        assert_eq!(agent.logical_state, "dormant");
    }
}
