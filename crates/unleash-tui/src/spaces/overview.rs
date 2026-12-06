// SPDX-License-Identifier: Apache-2.0
//! Espace Overview : projets et missions lus dans le daemon, demande de pause à cible visible,
//! suivi du reçu (`PAR-OVERVIEW-01/03/04`, volet TUI).
//!
//! La TUI n'applique aucune transition : elle affiche l'état lu et le reçu, et restitue les refus
//! du daemon. Un reçu accepté n'est jamais présenté comme un état atteint ; seul un nouvel état lu
//! l'établit. Les réponses sont projetées ici, quel que soit l'espace actif.

use std::collections::{BTreeMap, BTreeSet};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Wrap};
use serde_json::{Map, Value};
use unleash_domain::{CommandId, MissionId, ProjectId, Revision};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, EventCursor, IpcError, OperationName, ReceiptState,
};
use uuid::Uuid;

use crate::backend::{BackendCommand, BackendUpdate, mission_transition_envelope};
use crate::sanitize::sanitize_single_line;
use crate::spaces::theme::{
    ascii_fold_opt, ovpt_accent_style, ovpt_muted_style, request_query, sanitize_lines,
    step_list_navigation,
};
use crate::spaces::{Emission, KeyFlow, Transport, emit, fit};
use crate::state::{ConnectionBanner, TuiState};
use crate::terminal::TerminalCapabilities;
use crate::ui::{border_set, focus_style};

/// Métadonnées éditables d'un projet conservées lors des lectures `GetStateSnapshot`/`GetProject`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDetailMeta {
    /// Description métier du projet.
    pub description: String,
    /// Poids relatif d'ordonnancement (`1..=10`).
    pub weight: i64,
    /// Racine locale principale optionnelle.
    pub primary_root_path: Option<String>,
    /// Sources déclarées conservées depuis `GetProject`.
    pub sources: Vec<Value>,
    /// Dépôts Git associés conservés depuis `GetProject`.
    pub repositories: Vec<Value>,
    /// Paramètres JSON structurés conservés depuis `GetProject`.
    pub settings_json: serde_json::Map<String, Value>,
    /// Vrai lorsque ces métadonnées proviennent d'une lecture complète `GetProject`.
    pub hydrated_from_get_project: bool,
}

impl Default for ProjectDetailMeta {
    fn default() -> Self {
        Self {
            description: String::new(),
            weight: 5,
            primary_root_path: None,
            sources: Vec::new(),
            repositories: Vec::new(),
            settings_json: serde_json::Map::new(),
            hydrated_from_get_project: false,
        }
    }
}

/// Projet lu dans le daemon (projection de `ListProjects` et de `GetStateSnapshot`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectEntry {
    /// Identifiant du projet.
    pub project_id: ProjectId,
    /// Nom affiché (assaini).
    pub name: String,
    /// État lu, tel que le daemon l'écrit ; jamais calculé par la TUI.
    pub state: String,
    /// Révision lue, portée par toute commande concernant le projet.
    pub revision: Revision,
}

/// Mission lue dans le daemon (projection de `GetStateSnapshot`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissionEntry {
    /// Identifiant de la mission : agrégat ciblé par les transitions.
    pub mission_id: MissionId,
    /// Projet de rattachement.
    pub project_id: ProjectId,
    /// Identifiant du goal tel que lu ; les goals ne sont pas exposés par le daemon.
    pub goal_id: Option<String>,
    /// État lu, tel que le daemon l'écrit ; jamais calculé par la TUI.
    pub state: String,
    /// Révision lue, portée par toute commande concernant la mission.
    pub revision: Revision,
}

/// Panneau focalisé de l'espace Overview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverviewPane {
    /// Liste des projets.
    #[default]
    Projects,
    /// Missions du projet sélectionné.
    Missions,
}

/// Fraîcheur de ce que l'Overview affiche.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum OverviewRead {
    /// Aucune lecture projetée.
    #[default]
    Unread,
    /// Données lues à jour du dernier curseur reçu.
    Loaded,
    /// Lecture refusée ou illisible ; l'affichage montre la lecture précédente.
    Failed {
        /// Refus ou défaut de projection, restitué tel quel.
        detail: String,
    },
}

/// Action de mission demandée à cible visible (`PAR-OVERVIEW-04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissionAction {
    /// `PauseMission`.
    Pause,
    /// `ResumeMission`.
    Resume,
    /// `CancelMission`.
    Cancel,
}

impl MissionAction {
    /// Nom canonique de l'opération de commande.
    #[must_use]
    pub const fn command_type(self) -> &'static str {
        match self {
            Self::Pause => "PauseMission",
            Self::Resume => "ResumeMission",
            Self::Cancel => "CancelMission",
        }
    }

    /// Libellé de la demande, tant que l'état lu n'a pas rattrapé le reçu.
    #[must_use]
    pub const fn request_label(self) -> &'static str {
        match self {
            Self::Pause => "pause demandée",
            Self::Resume => "reprise demandée",
            Self::Cancel => "annulation demandée",
        }
    }

    /// Nom de la demande, pour restituer son issue.
    #[must_use]
    pub const fn request_noun(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume => "reprise",
            Self::Cancel => "annulation",
        }
    }
}

/// Issue connue d'une commande suivie ; l'enveloppe d'origine reste conservée dans tous les cas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOutcome {
    /// Émise, aucun reçu : rien n'est affirmé sur l'effet.
    AwaitingReceipt,
    /// Reçu du daemon : accepté n'est pas un état atteint, seul un nouvel état lu l'établit.
    Receipted(CommandReceipt),
    /// Refus explicite du daemon, restitué tel quel.
    Refused(IpcError),
    /// Coupure ou délai après émission : ni succès ni échec, jamais de réémission automatique.
    OutcomeUnknown {
        /// Raison de la coupure.
        reason: String,
    },
    /// Jamais parvenue au worker I/O : aucun effet possible.
    NotSent {
        /// Raison.
        reason: String,
    },
}

impl CommandOutcome {
    /// Restitue l'issue telle qu'elle est connue : aucune réussite supposée.
    fn label(&self, action: MissionAction) -> String {
        match self {
            Self::AwaitingReceipt => {
                format!("{} · en attente du reçu", action.request_label())
            }
            Self::Receipted(receipt) => format!(
                "{} · reçu {}",
                action.request_label(),
                receipt_state(receipt.state)
            ),
            Self::Refused(error) => format!(
                "{} · refusée par le daemon : {}",
                action.request_label(),
                refusal_text(error)
            ),
            Self::OutcomeUnknown { reason } => format!(
                "{} · issue incertaine ({reason}) : reçu à inspecter, aucune réémission",
                action.request_label()
            ),
            Self::NotSent { reason } => {
                format!("{} · non émise : {reason}", action.request_label())
            }
        }
    }
}

/// Commande suivie par la TUI : enveloppe d'origine conservée et dernière issue connue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowedCommand {
    /// Action demandée.
    pub action: MissionAction,
    /// Mission ciblée, visible au moment de la demande.
    pub mission_id: MissionId,
    /// Enveloppe d'origine : jamais recalculée, jamais réémise, inspectée par `command_id`.
    pub envelope: CommandEnvelope,
    /// Dernière issue connue.
    pub outcome: CommandOutcome,
}

impl FollowedCommand {
    /// Marque de la ligne de mission indiquant la demande suivie et son issue connue.
    fn request_marker(&self) -> String {
        match &self.outcome {
            CommandOutcome::AwaitingReceipt | CommandOutcome::Receipted(_) => {
                self.outcome.label(self.action)
            }
            CommandOutcome::Refused(_) => format!("{} refusée", self.action.request_noun()),
            CommandOutcome::OutcomeUnknown { .. } => String::from("issue incertaine"),
            CommandOutcome::NotSent { .. } => String::from("non émise"),
        }
    }
}

/// État de l'espace Overview.
#[derive(Debug, Default)]
pub struct OverviewState {
    /// Projets lus.
    pub projects: Vec<ProjectEntry>,
    /// Métadonnées détaillées des projets (`description`, `weight`, `primary_root_path`).
    pub project_details: BTreeMap<ProjectId, ProjectDetailMeta>,
    /// Missions lues.
    pub missions: Vec<MissionEntry>,
    /// Panneau focalisé.
    pub pane: OverviewPane,
    /// Projet sélectionné, par identifiant : la sélection survit aux relectures.
    pub selected_project: Option<ProjectId>,
    /// Mission sélectionnée, par identifiant.
    pub selected_mission: Option<MissionId>,
    /// Curseur de la dernière lecture projetée.
    pub watermark: Option<EventCursor>,
    /// Fraîcheur de l'affichage.
    pub read: OverviewRead,
    /// Dernière commande demandée et son issue connue.
    pub followed: Option<FollowedCommand>,
}

/// Réponse du daemon que la TUI ne sait pas projeter ; elle est restituée telle quelle.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("champ `{field}` absent ou de type inattendu dans {kind}")]
pub struct UnreadableResponse {
    /// Nature de l'objet illisible (projet, mission, instantané).
    kind: &'static str,
    /// Champ en défaut.
    field: &'static str,
}

/// Lecteur strict d'un objet JSON de réponse : champ obligatoire, type attendu ; les champs
/// supplémentaires sont ignorés, pour tolérer les ajouts du daemon.
struct Fields<'a> {
    kind: &'static str,
    object: &'a Value,
}

impl<'a> Fields<'a> {
    fn new(kind: &'static str, object: &'a Value) -> Result<Self, UnreadableResponse> {
        if object.is_object() {
            Ok(Self { kind, object })
        } else {
            Err(UnreadableResponse {
                kind,
                field: "(objet)",
            })
        }
    }

    fn unreadable(&self, field: &'static str) -> UnreadableResponse {
        UnreadableResponse {
            kind: self.kind,
            field,
        }
    }

    fn text(&self, field: &'static str) -> Result<&'a str, UnreadableResponse> {
        self.object
            .get(field)
            .and_then(Value::as_str)
            .ok_or_else(|| self.unreadable(field))
    }

    fn optional_text(&self, field: &str) -> Option<&'a str> {
        self.object.get(field).and_then(Value::as_str)
    }

    fn number(&self, field: &'static str) -> Result<u64, UnreadableResponse> {
        self.object
            .get(field)
            .and_then(Value::as_u64)
            .ok_or_else(|| self.unreadable(field))
    }

    fn uuid(&self, field: &'static str) -> Result<Uuid, UnreadableResponse> {
        self.text(field)?
            .parse::<Uuid>()
            .map_err(|_| self.unreadable(field))
    }

    fn array(&self, field: &'static str) -> Result<&'a [Value], UnreadableResponse> {
        self.object
            .get(field)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .ok_or_else(|| self.unreadable(field))
    }
}

fn normalize_project_sources(value: &Value) -> Vec<Value> {
    value
        .get("sources")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let kind = item.get("kind").and_then(Value::as_str)?;
                    let path_or_uri = item.get("path_or_uri").and_then(Value::as_str)?;
                    let label = item
                        .get("label")
                        .and_then(Value::as_str)
                        .unwrap_or(path_or_uri);
                    let read_only = item
                        .get("read_only")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    Some(serde_json::json!({
                        "kind": kind,
                        "path_or_uri": path_or_uri,
                        "label": label,
                        "read_only": read_only,
                    }))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn normalize_project_repositories(value: &Value) -> Vec<Value> {
    value
        .get("repositories")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let repo_id = item.get("repo_id").and_then(Value::as_str)?;
                    let root_path = item
                        .get("root_path")
                        .or_else(|| item.get("local_path"))
                        .and_then(Value::as_str)?;
                    let default_branch = item
                        .get("default_branch")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    Some(serde_json::json!({
                        "repo_id": repo_id,
                        "root_path": root_path,
                        "default_branch": default_branch,
                    }))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn read_project_with_meta(
    value: &Value,
    from_get_project: bool,
) -> Result<(ProjectEntry, Option<ProjectDetailMeta>), UnreadableResponse> {
    let fields = Fields::new("un projet", value)?;
    let entry = ProjectEntry {
        project_id: ProjectId::from_uuid(fields.uuid("project_id")?),
        name: sanitize_single_line(fields.text("name")?),
        state: sanitize_single_line(fields.optional_text("state").unwrap_or("active")),
        revision: Revision::new(fields.number("revision")?),
    };
    let has_meta = from_get_project
        || value.get("description").is_some()
        || value.get("weight").is_some()
        || value.get("primary_root_path").is_some()
        || value.get("sources").is_some()
        || value.get("repositories").is_some()
        || value.get("settings_json").is_some();
    let meta = has_meta.then(|| ProjectDetailMeta {
        description: value
            .get("description")
            .and_then(Value::as_str)
            .map_or_else(String::new, sanitize_single_line),
        weight: value
            .get("weight")
            .and_then(Value::as_i64)
            .unwrap_or(5)
            .clamp(1, 10),
        primary_root_path: value
            .get("primary_root_path")
            .and_then(Value::as_str)
            .map(sanitize_single_line)
            .filter(|s| !s.is_empty()),
        sources: normalize_project_sources(value),
        repositories: normalize_project_repositories(value),
        settings_json: value
            .get("settings_json")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        hydrated_from_get_project: from_get_project,
    });
    Ok((entry, meta))
}

fn read_mission(value: &Value) -> Result<MissionEntry, UnreadableResponse> {
    let fields = Fields::new("une mission", value)?;
    Ok(MissionEntry {
        mission_id: MissionId::from_uuid(fields.uuid("mission_id")?),
        project_id: ProjectId::from_uuid(fields.uuid("project_id")?),
        goal_id: fields.optional_text("goal_id").map(sanitize_single_line),
        state: sanitize_single_line(fields.text("state")?),
        revision: Revision::new(fields.number("revision")?),
    })
}

fn read_snapshot(result: &Value) -> Result<Snapshot, UnreadableResponse> {
    let fields = Fields::new("l'instantané de l'état", result)?;
    let mut projects = Vec::new();
    let mut project_details = Vec::new();
    for item in fields.array("projects")? {
        let (entry, meta) = read_project_with_meta(item, false)?;
        if let Some(m) = meta {
            project_details.push((entry.project_id, m));
        }
        projects.push(entry);
    }
    let missions = fields
        .array("missions")?
        .iter()
        .map(read_mission)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Snapshot {
        projects,
        project_details,
        missions,
    })
}

fn read_projects(
    result: &Value,
) -> Result<(Vec<ProjectEntry>, Vec<(ProjectId, ProjectDetailMeta)>), UnreadableResponse> {
    let mut projects = Vec::new();
    let mut details = Vec::new();
    for item in result.as_array().ok_or(UnreadableResponse {
        kind: "la liste des projets",
        field: "(liste)",
    })? {
        let (entry, meta) = read_project_with_meta(item, false)?;
        if let Some(m) = meta {
            details.push((entry.project_id, m));
        }
        projects.push(entry);
    }
    Ok((projects, details))
}

struct Snapshot {
    projects: Vec<ProjectEntry>,
    project_details: Vec<(ProjectId, ProjectDetailMeta)>,
    missions: Vec<MissionEntry>,
}

/// Indique si la mission est dans le périmètre affiché : celui du projet sélectionné, ou toutes.
fn in_scope(ov: &OverviewState, mission: &MissionEntry) -> bool {
    ov.selected_project
        .is_none_or(|project_id| mission.project_id == project_id)
}

/// Rétablit des sélections qui désignent toujours une entrée lue : la première en l'absence de
/// sélection, et une mission du projet sélectionné.
fn reconcile_selections(ov: &mut OverviewState) {
    if ov
        .selected_project
        .is_some_and(|project_id| !ov.projects.iter().any(|p| p.project_id == project_id))
    {
        ov.selected_project = None;
    }
    if ov.selected_project.is_none() {
        ov.selected_project = ov.projects.first().map(|p| p.project_id);
    }
    if ov.selected_mission.is_some_and(|mission_id| {
        !ov.missions
            .iter()
            .any(|m| m.mission_id == mission_id && in_scope(ov, m))
    }) {
        ov.selected_mission = None;
    }
    if ov.selected_mission.is_none() {
        ov.selected_mission = ov
            .missions
            .iter()
            .find(|m| in_scope(ov, m))
            .map(|m| m.mission_id);
    }
}

fn merge_project_meta(ov: &mut OverviewState, pid: ProjectId, incoming: ProjectDetailMeta) {
    if !incoming.hydrated_from_get_project
        && ov
            .project_details
            .get(&pid)
            .is_some_and(|existing| existing.hydrated_from_get_project)
    {
        return;
    }
    ov.project_details.insert(pid, incoming);
}

/// Intègre un instantané lu : missions remplacées, projets mis à jour ou complétés.
fn project_snapshot(ov: &mut OverviewState, snapshot: Snapshot, watermark: Option<EventCursor>) {
    ov.missions = snapshot.missions;
    for (pid, meta) in snapshot.project_details {
        merge_project_meta(ov, pid, meta);
    }
    for read in snapshot.projects {
        match ov
            .projects
            .iter_mut()
            .find(|known| known.project_id == read.project_id)
        {
            Some(known) => *known = read,
            None => ov.projects.push(read),
        }
    }
    ov.watermark = watermark;
    reconcile_selections(ov);
}

fn project_projects(
    ov: &mut OverviewState,
    projects: Vec<ProjectEntry>,
    details: Vec<(ProjectId, ProjectDetailMeta)>,
    watermark: Option<EventCursor>,
) {
    ov.projects = projects;
    for (pid, meta) in details {
        merge_project_meta(ov, pid, meta);
    }
    ov.watermark = watermark;
    reconcile_selections(ov);
}

/// Indique si la lecture alimente l'Overview.
const fn is_overview_read(operation: OperationName) -> bool {
    matches!(
        operation,
        OperationName::GetStateSnapshot | OperationName::ListProjects | OperationName::GetProject
    )
}

/// Projette une réponse de lecture ; rend un échec de projection à signaler.
fn answer(
    state: &mut TuiState,
    operation: OperationName,
    result: &Value,
    watermark: Option<EventCursor>,
) -> Option<String> {
    if !is_overview_read(operation) {
        return Some(format!(
            "{} : lue, sans projection dans cette TUI",
            operation.as_str()
        ));
    }
    let ov = &mut state.spaces.overview;
    let projection = if operation == OperationName::GetStateSnapshot {
        read_snapshot(result).map(|snapshot| project_snapshot(ov, snapshot, watermark))
    } else if operation == OperationName::GetProject {
        read_project_with_meta(result, true).map(|(entry, meta)| {
            if let Some(m) = meta {
                merge_project_meta(ov, entry.project_id, m);
            }
            if let Some(known) = ov
                .projects
                .iter_mut()
                .find(|p| p.project_id == entry.project_id)
            {
                *known = entry;
            } else {
                ov.projects.push(entry);
            }
            ov.watermark = watermark;
            reconcile_selections(ov);
        })
    } else {
        read_projects(result)
            .map(|(projects, details)| project_projects(ov, projects, details, watermark))
    };
    ov.read = match &projection {
        Ok(()) => OverviewRead::Loaded,
        Err(error) => OverviewRead::Failed {
            detail: error.to_string(),
        },
    };
    projection
        .err()
        .map(|error| format!("{} : {error}", operation.as_str()))
}

/// Fixe l'issue d'une commande suivie, retrouvée par son `command_id` ; `None` si la TUI ne la
/// suit pas.
fn settle(
    ov: &mut OverviewState,
    command_id: CommandId,
    outcome: CommandOutcome,
) -> Option<&'static str> {
    let followed = ov
        .followed
        .as_mut()
        .filter(|followed| followed.envelope.command_id == command_id)?;
    followed.outcome = outcome;
    Some(followed.action.request_label())
}

/// Projette une réponse du daemon dans l'état de l'Overview, quel que soit l'espace actif.
pub(super) fn apply_update(state: &mut TuiState, update: BackendUpdate, transport: Transport<'_>) {
    let mut should_refresh_missions = false;
    let message = match update {
        BackendUpdate::QueryAnswered {
            operation,
            result,
            watermark,
            ..
        } => answer(state, operation, &result, watermark),
        BackendUpdate::QueryRefused { operation, error } => {
            let detail = refusal_text(&error);
            if is_overview_read(operation) {
                state.spaces.overview.read = OverviewRead::Failed {
                    detail: detail.clone(),
                };
            }
            Some(format!("Lecture {} refusée : {detail}", operation.as_str()))
        }
        BackendUpdate::Receipt { receipt } => {
            let state_text = receipt_state(receipt.state);
            let receipt_action = settle(
                &mut state.spaces.overview,
                receipt.command_id,
                CommandOutcome::Receipted(receipt.clone()),
            );
            if receipt_action.is_some()
                && matches!(
                    receipt.state,
                    ReceiptState::Accepted | ReceiptState::Completed
                )
            {
                should_refresh_missions = true;
            }
            receipt_action.map(|label| format!("{label} · reçu {state_text}"))
        }
        BackendUpdate::CommandRefused { command_id, error } => {
            let detail = refusal_text(&error);
            settle(
                &mut state.spaces.overview,
                command_id,
                CommandOutcome::Refused(error),
            )
            .map(|label| format!("{label} · refusée par le daemon : {detail}"))
        }
        BackendUpdate::CommandNotSent { command_id, reason } => settle(
            &mut state.spaces.overview,
            command_id,
            CommandOutcome::NotSent {
                reason: reason.clone(),
            },
        )
        .map(|label| format!("{label} · non émise : {reason}")),
        BackendUpdate::CommandOutcomeUnknown { command_id, reason } => settle(
            &mut state.spaces.overview,
            command_id,
            CommandOutcome::OutcomeUnknown {
                reason: reason.clone(),
            },
        )
        .map(|label| format!("{label} · issue incertaine : {reason}")),
        _ => None,
    };
    if should_refresh_missions && matches!(state.connection, ConnectionBanner::Connected { .. }) {
        let project_id = state.spaces.overview.selected_project;
        let _ = request_query(transport, OperationName::GetStateSnapshot, None, Map::new());
        let _ = request_query(
            transport,
            OperationName::GetOverview,
            project_id,
            Map::new(),
        );
        let _ = request_query(transport, OperationName::ListGoals, project_id, Map::new());
    }
    if let Some(message) = message {
        state.push_notification(&message);
    }
}

fn short_id(id: Uuid) -> String {
    id.simple().to_string().chars().take(8).collect()
}

fn colliding_short_prefixes(ids: impl Iterator<Item = Uuid>) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut collisions = BTreeSet::new();
    for id in ids {
        let prefix = short_id(id);
        if !seen.insert(prefix.clone()) {
            collisions.insert(prefix);
        }
    }
    collisions
}

fn display_short_id(id: Uuid, collisions: &BTreeSet<String>) -> String {
    let hex = id.simple().to_string();
    let prefix: String = hex.chars().take(8).collect();
    if collisions.contains(&prefix) {
        let suffix: String = hex.chars().skip(28).take(4).collect();
        format!("{prefix}..{suffix}")
    } else {
        prefix
    }
}

fn receipt_state(state: ReceiptState) -> &'static str {
    match state {
        ReceiptState::Accepted => "accepted",
        ReceiptState::Completed => "completed",
        ReceiptState::Blocked => "blocked",
        ReceiptState::Rejected => "rejected",
        _ => "d'état inconnu",
    }
}

/// Refus du daemon restitué tel quel : code, raison typée, classe de reprise, message.
fn refusal_text(error: &IpcError) -> String {
    let reason = error.reason_code.map_or_else(
        || String::from("sans raison typée"),
        |code| code.to_string(),
    );
    let revision = error.current_revision.map_or_else(String::new, |revision| {
        format!(" · révision courante {revision}")
    });
    format!(
        "{} ({reason}, retry {}) {}{revision}",
        error.code, error.retry_class, error.message
    )
}

fn project_row(project: &ProjectEntry, id_label: &str) -> String {
    format!(
        "{id_label} {}  {}  rev {}",
        project.name,
        project.state,
        project.revision.as_u64()
    )
}

fn mission_row(
    mission: &MissionEntry,
    id_label: &str,
    followed: Option<&FollowedCommand>,
) -> String {
    let pending = followed
        .filter(|followed| followed.mission_id == mission.mission_id)
        .map_or_else(String::new, |followed| {
            format!("  [{}]", followed.request_marker())
        });
    format!(
        "{id_label} {}  rev {}{pending}",
        mission.state,
        mission.revision.as_u64()
    )
}

fn command_line(followed: Option<&FollowedCommand>, ascii: bool) -> String {
    let sep = if ascii { "|" } else { "·" };
    let Some(followed) = followed else {
        return ascii_fold_opt(
            ascii,
            "Commande : aucune demande de cette TUI pour cette mission",
        );
    };
    let label = ascii_fold_opt(ascii, &followed.outcome.label(followed.action));
    format!(
        "Commande : {} {sep} {label}",
        followed.action.command_type()
    )
}

fn read_line(state: &TuiState) -> String {
    let ov = &state.spaces.overview;
    let ascii = state.capabilities.ascii_only;
    let sep = if ascii { "|" } else { "·" };
    let base = match &state.connection {
        ConnectionBanner::Disconnected { reason } => ascii_fold_opt(
            ascii,
            &format!(
                "[PERIME] Hors connexion ({reason}) : {} projets {sep} {} missions {sep} dernière lecture {}",
                ov.projects.len(),
                ov.missions.len(),
                last_read(ov)
            ),
        ),
        ConnectionBanner::ResyncRequired { reason } => ascii_fold_opt(
            ascii,
            &format!(
                "[RESYNC] Resynchronisation requise ({reason}) : {} projets {sep} {} missions {sep} dernière lecture {}",
                ov.projects.len(),
                ov.missions.len(),
                last_read(ov)
            ),
        ),
        ConnectionBanner::Connecting if matches!(ov.read, OverviewRead::Loaded) => ascii_fold_opt(
            ascii,
            &format!(
                "[PERIME] Reconnexion en cours : {} projets {sep} {} missions {sep} dernière lecture {}",
                ov.projects.len(),
                ov.missions.len(),
                last_read(ov)
            ),
        ),
        _ => match &ov.read {
            OverviewRead::Unread => {
                ascii_fold_opt(ascii, "[ATTENTE] Overview : aucune lecture du daemon")
            }
            OverviewRead::Loaded => ascii_fold_opt(
                ascii,
                &format!(
                    "[OK] À jour : {} projets {sep} {} missions {sep} lecture {}",
                    ov.projects.len(),
                    ov.missions.len(),
                    last_read(ov)
                ),
            ),
            OverviewRead::Failed { detail } => format!(
                "{} : {} {sep} {} : {}",
                ascii_fold_opt(ascii, "[BLOQUE] Lecture en échec"),
                ascii_fold_opt(ascii, detail),
                ascii_fold_opt(ascii, "affichage"),
                ascii_fold_opt(ascii, &last_read(ov))
            ),
        },
    };
    let filter = state.filter_query.trim();
    if filter.is_empty() {
        base
    } else if ascii {
        format!("{base} | filtre \"{filter}\"")
    } else {
        format!("{base} · filtre « {filter} »")
    }
}

fn last_read(ov: &OverviewState) -> String {
    ov.watermark.map_or_else(
        || String::from("sans curseur"),
        |cursor| format!("seq {}", cursor.sequence.as_u64()),
    )
}

fn read_style(state: &TuiState) -> Style {
    match (&state.connection, &state.spaces.overview.read) {
        (ConnectionBanner::Disconnected { .. } | ConnectionBanner::ResyncRequired { .. }, _)
        | (_, OverviewRead::Failed { .. }) => Style::default().add_modifier(Modifier::REVERSED),
        _ => Style::default(),
    }
}

fn hints_line(ascii: bool) -> String {
    ascii_fold_opt(
        ascii,
        "h/l/Tab: panneau · j/k: choisir · r: rafraîchir · e: réviser · c: créer projet · G: créer goal · p: pause · g: Q-20 · i: détail",
    )
}

fn detail_lines(state: &TuiState) -> Vec<Line<'static>> {
    match state.spaces.overview.pane {
        OverviewPane::Projects => project_detail(state),
        OverviewPane::Missions => mission_detail(state),
    }
}

fn project_detail(state: &TuiState) -> Vec<Line<'static>> {
    let ov = &state.spaces.overview;
    let ascii = state.capabilities.ascii_only;
    let sep = if ascii { "|" } else { "·" };
    let Some(project) = selected_project(ov, state.filter_query.as_str()) else {
        return vec![Line::from(String::from("Aucun projet lu"))];
    };
    let count = ov
        .missions
        .iter()
        .filter(|mission| mission.project_id == project.project_id)
        .count();
    let meta = ov.project_details.get(&project.project_id);
    let hydrated = meta.is_some_and(|m| m.hydrated_from_get_project);
    let weight_txt = meta.map_or_else(
        || ascii_fold_opt(ascii, "non lu (GetProject)"),
        |m| {
            if hydrated {
                m.weight.to_string()
            } else {
                format!("{} (snapshot)", m.weight)
            }
        },
    );
    let desc = meta
        .map(|m| m.description.as_str())
        .filter(|d| !d.is_empty())
        .map_or_else(
            || {
                ascii_fold_opt(
                    ascii,
                    if hydrated {
                        "non renseignée"
                    } else {
                        "non lue (GetProject)"
                    },
                )
            },
            str::to_owned,
        );
    let root = meta
        .and_then(|m| m.primary_root_path.as_deref())
        .map_or_else(
            || {
                ascii_fold_opt(
                    ascii,
                    if hydrated {
                        "aucune"
                    } else {
                        "non lue (GetProject)"
                    },
                )
            },
            str::to_owned,
        );
    let hydration_info = if hydrated {
        let m = meta;
        let srcs = m.map_or(0, |d| d.sources.len());
        let repos = m.map_or(0, |d| d.repositories.len());
        ascii_fold_opt(ascii, &format!("sources {srcs} {sep} dépôts {repos}"))
    } else {
        ascii_fold_opt(ascii, "sources/dépôts : non lus (GetProject)")
    };
    vec![
        Line::from(format!("Projet {}", project.project_id.as_uuid())),
        Line::from(format!(
            "Nom : {} {sep} {} : {} {sep} poids {} {sep} {} {}",
            project.name,
            ascii_fold_opt(ascii, "état lu"),
            project.state,
            weight_txt,
            ascii_fold_opt(ascii, "révision"),
            project.revision.as_u64()
        )),
        Line::from(format!("Description : {desc} {sep} Racine : {root}")),
        Line::from(format!(
            "Missions de ce projet : {count} {sep} {hydration_info} {sep} {}",
            ascii_fold_opt(ascii, "[e] Réviser nom/mandat/poids")
        )),
    ]
}

fn mission_detail(state: &TuiState) -> Vec<Line<'static>> {
    let ov = &state.spaces.overview;
    let ascii = state.capabilities.ascii_only;
    let sep = if ascii { "|" } else { "·" };
    let Some(mission) = selected_mission(ov, state.filter_query.as_str()) else {
        return vec![Line::from(String::from("Aucune mission lue"))];
    };
    let followed = ov
        .followed
        .as_ref()
        .filter(|followed| followed.mission_id == mission.mission_id);
    let goal_hint = mission
        .goal_id
        .as_deref()
        .and_then(|gid| {
            state
                .spaces
                .overview_meta
                .goals
                .iter()
                .find(|g| g.goal_id == gid)
                .map(|g| format!("{} (rev {})", g.title, g.revision.as_u64()))
        })
        .unwrap_or_else(|| mission.goal_id.as_deref().unwrap_or("aucun").to_owned());
    let mut lines = vec![
        Line::from(format!("Mission {}", mission.mission_id.as_uuid())),
        Line::from(format!(
            "{} : {} {sep} {} {} {sep} projet {} {sep} goal : {} {sep} {}",
            ascii_fold_opt(ascii, "État lu"),
            mission.state,
            ascii_fold_opt(ascii, "révision"),
            mission.revision.as_u64(),
            short_id(mission.project_id.as_uuid()),
            goal_hint,
            ascii_fold_opt(ascii, "[e] Réviser goal")
        )),
        Line::from(command_line(followed, ascii)),
    ];
    if let Some(followed) = followed {
        lines.push(Line::from(format!(
            "command_id {} {sep} expected_revision {}",
            followed.envelope.command_id,
            followed.envelope.expected_revision.as_u64()
        )));
    }
    lines
}

fn passes_filter(filter: &str, id: &str, extra: &[&str]) -> bool {
    let needle = filter.trim().to_lowercase();
    needle.is_empty()
        || id.to_lowercase().contains(&needle)
        || extra
            .iter()
            .any(|field| field.to_lowercase().contains(&needle))
}

fn visible_projects<'a>(ov: &'a OverviewState, filter: &str) -> Vec<&'a ProjectEntry> {
    ov.projects
        .iter()
        .filter(|project| {
            passes_filter(
                filter,
                &project.project_id.to_string(),
                &[project.name.as_str(), project.state.as_str()],
            )
        })
        .collect()
}

fn visible_missions<'a>(ov: &'a OverviewState, filter: &str) -> Vec<&'a MissionEntry> {
    ov.missions
        .iter()
        .filter(|mission| in_scope(ov, mission))
        .filter(|mission| {
            passes_filter(
                filter,
                &mission.mission_id.to_string(),
                &[mission.state.as_str()],
            )
        })
        .collect()
}

fn selected_project<'a>(ov: &'a OverviewState, filter: &str) -> Option<&'a ProjectEntry> {
    let selected = ov.selected_project?;
    visible_projects(ov, filter)
        .into_iter()
        .find(|project| project.project_id == selected)
}

fn selected_mission<'a>(ov: &'a OverviewState, filter: &str) -> Option<&'a MissionEntry> {
    let selected = ov.selected_mission?;
    visible_missions(ov, filter)
        .into_iter()
        .find(|mission| mission.mission_id == selected)
}

/// Demande une transition de mission pour la mission sélectionnée, à cible visible : l'enveloppe
/// d'origine est construite une seule fois, à la création de l'intention.
fn request(state: &mut TuiState, action: MissionAction, transport: Transport<'_>) -> KeyFlow {
    if !matches!(state.connection, ConnectionBanner::Connected { .. }) {
        state.status_line =
            String::from("Hors connexion : commande non émise, aucune soumission silencieuse");
        return KeyFlow::Handled;
    }
    if let Some(followed) = &state.spaces.overview.followed
        && matches!(followed.outcome, CommandOutcome::AwaitingReceipt)
    {
        state.status_line = format!(
            "{} · mission {}",
            followed.outcome.label(followed.action),
            short_id(followed.mission_id.as_uuid())
        );
        return KeyFlow::Handled;
    }
    let target = selected_mission(&state.spaces.overview, state.filter_query.as_str())
        .map(|mission| (mission.mission_id, mission.project_id, mission.revision));
    let Some((mission_id, project_id, revision)) = target else {
        state.status_line = String::from("Aucune mission sélectionnée : rien à demander");
        return KeyFlow::Handled;
    };
    let Some(lineage) = state.authority_generation else {
        state.status_line =
            String::from("Lignée d'autorité inconnue (Hello non reçu) : commande non émise");
        return KeyFlow::Handled;
    };
    let envelope = mission_transition_envelope(
        action.command_type(),
        mission_id,
        project_id,
        revision,
        lineage,
    );
    let emission = emit(
        transport,
        BackendCommand::SendCommand {
            envelope: envelope.clone(),
        },
    );
    let ov = &mut state.spaces.overview;
    match emission {
        Emission::Sent => {
            ov.followed = Some(FollowedCommand {
                action,
                mission_id,
                envelope,
                outcome: CommandOutcome::AwaitingReceipt,
            });
            state.status_line = format!(
                "{} : mission {} (rév {revision}) · en attente du reçu",
                action.request_label(),
                short_id(mission_id.as_uuid())
            );
        }
        Emission::NoTransport => {
            state.status_line = String::from("Aucun worker I/O relié : commande non émise");
        }
        Emission::QueueClosed => {
            state.status_line = String::from("File I/O saturée ou fermée : commande non émise");
        }
    }
    KeyFlow::Handled
}

/// Offre à l'espace Overview les touches qui lui sont propres, en mode navigation.
pub(super) fn handle_navigation_key(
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
    match key.code {
        KeyCode::Left
        | KeyCode::Right
        | KeyCode::Char('h' | 'l')
        | KeyCode::Tab
        | KeyCode::BackTab => {
            state.spaces.overview.pane = match state.spaces.overview.pane {
                OverviewPane::Projects => OverviewPane::Missions,
                OverviewPane::Missions => OverviewPane::Projects,
            };
            KeyFlow::Handled
        }
        KeyCode::Down | KeyCode::Char('j') => {
            step_overview_selection(state, KeyCode::Down, transport);
            KeyFlow::Handled
        }
        KeyCode::Up | KeyCode::Char('k') => {
            step_overview_selection(state, KeyCode::Up, transport);
            KeyFlow::Handled
        }
        KeyCode::Home | KeyCode::End | KeyCode::PageDown | KeyCode::PageUp => {
            step_overview_selection(state, key.code, transport);
            KeyFlow::Handled
        }
        KeyCode::Char('r') => {
            let project_id = state.spaces.overview.selected_project;
            let sent = request_query(transport, OperationName::GetStateSnapshot, None, Map::new());
            let _ = request_query(
                transport,
                OperationName::GetOverview,
                project_id,
                Map::new(),
            );
            let _ = request_query(transport, OperationName::ListGoals, project_id, Map::new());
            state.status_line = ascii_fold_opt(
                state.capabilities.ascii_only,
                if sent {
                    "Overview : rafraîchissement complet demandé au daemon..."
                } else {
                    "Transport indisponible : rafraîchissement Overview non émis"
                },
            );
            KeyFlow::Handled
        }
        KeyCode::Char('p') => request(state, MissionAction::Pause, transport),
        KeyCode::Char('c') => open_overview_command_drawer(state, OperationName::CreateProject),
        KeyCode::Char('G') => open_overview_command_drawer(state, OperationName::CreateGoal),
        KeyCode::Char('e' | 'E') => open_contextual_revise(state, transport),
        _ => KeyFlow::Unhandled,
    }
}

fn step_overview_selection(state: &mut TuiState, code: KeyCode, transport: Transport<'_>) {
    let filter = state.filter_query.as_str();
    let ov = &mut state.spaces.overview;
    match ov.pane {
        OverviewPane::Projects => {
            let (prev, next_selected) = {
                let ids: Vec<ProjectId> = visible_projects(ov, filter)
                    .into_iter()
                    .map(|p| p.project_id)
                    .collect();
                if ids.is_empty() {
                    return;
                }
                let prev = ov.selected_project;
                let mut next = prev
                    .and_then(|id| ids.iter().position(|x| *x == id))
                    .unwrap_or(0);
                let _ = step_list_navigation(&mut next, ids.len(), code);
                ov.selected_project = ids.get(next).copied();
                reconcile_selections(ov);
                if let Some(pid) = ov.selected_project
                    && matches!(state.connection, ConnectionBanner::Connected { .. })
                    && (prev != Some(pid)
                        || !ov
                            .project_details
                            .get(&pid)
                            .is_some_and(|m| m.hydrated_from_get_project))
                {
                    let _ =
                        request_query(transport, OperationName::GetProject, Some(pid), Map::new());
                }
                (prev, ov.selected_project)
            };
            if prev != next_selected {
                crate::spaces::notify_selected_project_changed(
                    state,
                    prev,
                    next_selected,
                    transport,
                );
            }
        }
        OverviewPane::Missions => {
            let ids: Vec<MissionId> = visible_missions(ov, filter)
                .into_iter()
                .map(|m| m.mission_id)
                .collect();
            if ids.is_empty() {
                return;
            }
            let mut next = ov
                .selected_mission
                .and_then(|id| ids.iter().position(|x| *x == id))
                .unwrap_or(0);
            let _ = step_list_navigation(&mut next, ids.len(), code);
            ov.selected_mission = ids.get(next).copied();
        }
    }
}

fn open_contextual_revise(state: &mut TuiState, transport: Transport<'_>) -> KeyFlow {
    let op = match state.spaces.overview.pane {
        OverviewPane::Projects => OperationName::ReviseProject,
        OverviewPane::Missions => {
            let linked_goal_id =
                selected_mission(&state.spaces.overview, state.filter_query.as_str())
                    .and_then(|m| m.goal_id.as_deref())
                    .map(str::to_owned);
            if let Some(ref gid) = linked_goal_id
                && let Some(pos) = state
                    .spaces
                    .overview_meta
                    .goals
                    .iter()
                    .position(|g| g.goal_id == *gid)
            {
                state.spaces.overview_meta.selected_goal = pos;
                OperationName::ReviseGoal
            } else if !state.spaces.overview_meta.goals.is_empty() {
                OperationName::ReviseGoal
            } else {
                OperationName::ReviseProject
            }
        }
    };
    if op == OperationName::ReviseProject
        && let Some(pid) = state.spaces.overview.selected_project
        && matches!(state.connection, ConnectionBanner::Connected { .. })
    {
        let _ = crate::spaces::theme::request_query(
            transport,
            OperationName::GetProject,
            Some(pid),
            serde_json::Map::new(),
        );
    }
    open_overview_command_drawer(state, op)
}

fn open_overview_command_drawer(state: &mut TuiState, op: OperationName) -> KeyFlow {
    if let Some(drawer) = crate::spaces::command_form::CommandFormState::open_operation(state, op) {
        state.status_line = format!(
            "Formulaire {} — Tab: champ · Entrée: éditer · Ctrl+S: soumettre · Esc: fermer",
            op.as_str()
        );
        state.command_drawer = Some(drawer);
    }
    KeyFlow::Handled
}

/// Lignes courtes d'une liste, avec la sélection marquée.
struct Rows<'a> {
    title: String,
    selected: Option<usize>,
    items: &'a [String],
    focused: bool,
}

fn draw_rows(frame: &mut Frame<'_>, area: Rect, view: Rows<'_>, caps: &TerminalCapabilities) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(caps.ascii_only))
        .border_style(focus_style(view.focused, caps.no_color))
        .title(view.title);
    let inner = block.inner(area);
    let height = usize::from(inner.height);
    let start = view
        .selected
        .map_or(0, |index| index.saturating_sub(height / 2));
    let items: Vec<ListItem<'_>> = if view.items.is_empty() {
        vec![ListItem::new(fit("(aucun)", inner.width, caps))]
    } else {
        view.items
            .iter()
            .enumerate()
            .skip(start)
            .take(height)
            .map(|(index, row)| {
                let selected = Some(index) == view.selected;
                let prefix = if selected { "> " } else { "  " };
                let style = if selected && view.focused {
                    ovpt_accent_style(caps.no_color)
                } else if selected {
                    Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
                } else {
                    Style::default()
                };
                ListItem::new(fit(
                    &sanitize_single_line(&format!("{prefix}{row}")),
                    inner.width,
                    caps,
                ))
                .style(style)
            })
            .collect()
    };
    frame.render_widget(List::new(items).block(block), area);
}

fn draw_projects(frame: &mut Frame<'_>, area: Rect, state: &TuiState, projects: &[&ProjectEntry]) {
    let ov = &state.spaces.overview;
    let collisions = colliding_short_prefixes(projects.iter().map(|p| p.project_id.as_uuid()));
    let selected = projects
        .iter()
        .position(|project| Some(project.project_id) == ov.selected_project);
    let rows: Vec<String> = projects
        .iter()
        .map(|project| {
            let id_lbl = display_short_id(project.project_id.as_uuid(), &collisions);
            project_row(project, &id_lbl)
        })
        .collect();
    let title = if projects.is_empty() {
        format!(" Projets (0/{}) ", ov.projects.len())
    } else {
        let rank = selected.map_or(0, |i| i + 1);
        format!(
            " Projets ({rank}/{}/{}) ",
            projects.len(),
            ov.projects.len()
        )
    };
    draw_rows(
        frame,
        area,
        Rows {
            title,
            selected,
            items: &rows,
            focused: ov.pane == OverviewPane::Projects,
        },
        &state.capabilities,
    );
}

fn draw_missions(frame: &mut Frame<'_>, area: Rect, state: &TuiState, missions: &[&MissionEntry]) {
    let ov = &state.spaces.overview;
    let caps = &state.capabilities;
    let sep = if caps.ascii_only { "|" } else { "·" };
    let collisions = colliding_short_prefixes(missions.iter().map(|m| m.mission_id.as_uuid()));
    let selected = missions
        .iter()
        .position(|mission| Some(mission.mission_id) == ov.selected_mission);
    let rows: Vec<String> = missions
        .iter()
        .map(|mission| {
            let id_lbl = display_short_id(mission.mission_id.as_uuid(), &collisions);
            mission_row(mission, &id_lbl, ov.followed.as_ref())
        })
        .collect();
    let total = ov
        .missions
        .iter()
        .filter(|mission| in_scope(ov, mission))
        .count();
    let scope = selected_project(ov, state.filter_query.as_str()).map_or_else(
        || String::from("tous projets"),
        |project| fit(&project.name, 28, caps),
    );
    let title = if missions.is_empty() {
        format!(" Missions {sep} {scope} (0/{total}) ")
    } else {
        let rank = selected.map_or(0, |i| i + 1);
        format!(
            " Missions {sep} {scope} ({rank}/{}/{total}) ",
            missions.len()
        )
    };
    draw_rows(
        frame,
        area,
        Rows {
            title,
            selected,
            items: &rows,
            focused: ov.pane == OverviewPane::Missions,
        },
        caps,
    );
}

fn draw_lists(frame: &mut Frame<'_>, area: Rect, state: &TuiState, compact: bool) {
    let ov = &state.spaces.overview;
    let filter = state.filter_query.as_str();
    let projects = visible_projects(ov, filter);
    let missions = visible_missions(ov, filter);
    if compact {
        match ov.pane {
            OverviewPane::Projects => draw_projects(frame, area, state, &projects),
            OverviewPane::Missions => draw_missions(frame, area, state, &missions),
        }
        return;
    }
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
        .split(area);
    if let Some(left) = columns.first().copied() {
        draw_projects(frame, left, state, &projects);
    }
    if let Some(right) = columns.get(1).copied() {
        draw_missions(frame, right, state, &missions);
    }
}

fn draw_detail(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let subject = match state.spaces.overview.pane {
        OverviewPane::Projects => "Projet",
        OverviewPane::Missions => "Mission",
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(state.capabilities.ascii_only))
        .border_style(focus_style(false, state.capabilities.no_color))
        .title(format!(" {subject} (i: masquer) "));
    frame.render_widget(
        Paragraph::new(sanitize_lines(
            detail_lines(state),
            state.capabilities.ascii_only,
        ))
        .block(block)
        .wrap(Wrap { trim: true }),
        area,
    );
}

/// Dessine le corps de l'espace Overview : fraîcheur, listes, fiche de la sélection, raccourcis.
pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let compact = area.width < 100 || area.height < 30;
    let detail = if state.inspector_open {
        Constraint::Length(if compact { 8 } else { 10 })
    } else {
        Constraint::Length(0)
    };
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(6),
            detail,
            Constraint::Length(1),
        ])
        .split(area);
    let Some(read_area) = rows.first().copied() else {
        return;
    };
    let Some(lists_area) = rows.get(1).copied() else {
        return;
    };
    let Some(detail_area) = rows.get(2).copied() else {
        return;
    };
    let Some(hints_area) = rows.get(3).copied() else {
        return;
    };

    let caps = &state.capabilities;
    frame.render_widget(
        Paragraph::new(fit(&read_line(state), read_area.width, caps)).style(read_style(state)),
        read_area,
    );
    draw_lists(frame, lists_area, state, compact);
    if state.inspector_open {
        draw_detail(frame, detail_area, state);
    }
    frame.render_widget(
        Paragraph::new(ratatui::text::Span::styled(
            fit(&hints_line(caps.ascii_only), hints_area.width, caps),
            ovpt_muted_style(caps.no_color),
        )),
        hints_area,
    );
}

/// Même contenu que les panneaux, en lecture linéaire.
pub(super) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let ov = &state.spaces.overview;
    let ascii = state.capabilities.ascii_only;
    let filter = state.filter_query.as_str();
    let marker = |selected: bool| if selected { "> " } else { "  " };
    let mut lines = vec![Line::from(read_line(state))];
    let projects = visible_projects(ov, filter);
    let proj_collisions = colliding_short_prefixes(projects.iter().map(|p| p.project_id.as_uuid()));
    lines.push(Line::from(ascii_fold_opt(
        ascii,
        &format!(
            "Projets lus : {} ({} affichés)",
            ov.projects.len(),
            projects.len()
        ),
    )));
    for project in &projects {
        let id_lbl = display_short_id(project.project_id.as_uuid(), &proj_collisions);
        lines.push(Line::from(format!(
            "{}{}",
            marker(Some(project.project_id) == ov.selected_project),
            project_row(project, &id_lbl)
        )));
    }
    let missions = visible_missions(ov, filter);
    let mis_collisions = colliding_short_prefixes(missions.iter().map(|m| m.mission_id.as_uuid()));
    lines.push(Line::from(ascii_fold_opt(
        ascii,
        &format!("Missions affichées : {}", missions.len()),
    )));
    for mission in &missions {
        let id_lbl = display_short_id(mission.mission_id.as_uuid(), &mis_collisions);
        lines.push(Line::from(format!(
            "{}{}",
            marker(Some(mission.mission_id) == ov.selected_mission),
            mission_row(mission, &id_lbl, ov.followed.as_ref())
        )));
    }
    lines.extend(detail_lines(state));
    lines
}
