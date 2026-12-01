// SPDX-License-Identifier: Apache-2.0
//! Espace `Knowledge` (`PAR-KNOWLEDGE-01..05`) : état de l'index de connaissance, recherche
//! multi-sources, provenance, travaux non intégrés, reçus `DiscoveryReceipt` (`reuse`/`create`)
//! et affectations `Pin`/`Scope`/`Watch` avec prévisualisation bornée.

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
use crate::state::TuiState;

/// Panneau actif dans `Knowledge`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KnowledgePane {
    /// Index, recherche et résultats typés.
    #[default]
    SearchAndIndex,
    /// Aperçu structuré et provenance.
    PreviewAndProvenance,
    /// Scopes, `Pin`/`Watch` et `DiscoveryReceipt`.
    ScopesAndDiscovery,
}

impl KnowledgePane {
    const fn next(self) -> Self {
        match self {
            Self::SearchAndIndex => Self::PreviewAndProvenance,
            Self::PreviewAndProvenance => Self::ScopesAndDiscovery,
            Self::ScopesAndDiscovery => Self::SearchAndIndex,
        }
    }

    const fn prev(self) -> Self {
        match self {
            Self::SearchAndIndex => Self::ScopesAndDiscovery,
            Self::PreviewAndProvenance => Self::SearchAndIndex,
            Self::ScopesAndDiscovery => Self::PreviewAndProvenance,
        }
    }
}

/// État de fraîcheur de l'index de connaissance.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KnowledgeIndexStatus {
    /// Statut (`ready`, `stale`, `rebuilding`, `unavailable`).
    pub status: String,
    /// Couverture annoncée.
    pub coverage: String,
    /// Nombre d'éléments indexés.
    pub indexed_items: usize,
}

/// Résultat ou ressource de connaissance projeté.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgeItem {
    /// Identifiant de ressource/symbole.
    pub id: String,
    /// Nature (`symbol`, `component`, `test`, `document`, `branch`).
    pub kind: String,
    /// Titre ou chemin assaini.
    pub title: String,
    /// Provenance (dépôt, connecteur, branche).
    pub provenance: String,
    /// Fraîcheur (`fresh`, `stale`, `unintegrated`, `inaccessible`).
    pub freshness: String,
    /// Extrait / aperçu textuel borné.
    pub preview: String,
}

/// État complet de l'espace `Knowledge`.
#[derive(Debug, Default)]
pub struct KnowledgeState {
    /// État de projection.
    pub load_state: SpaceLoadState,
    /// Panneau focalisé.
    pub pane: KnowledgePane,
    /// Santé et couverture de l'index.
    pub index_status: KnowledgeIndexStatus,
    /// Résultats de recherche / ressources parcourues.
    pub items: Vec<KnowledgeItem>,
    /// Sélection dans `items`.
    pub selected: usize,
    /// Affectations `Pin`/`Scope`/`Watch` actives.
    pub assignments: Vec<String>,
    /// Décisions `DiscoveryReceipt` (`reuse`/`create`).
    pub discovery_receipts: Vec<String>,
    /// Dernière commande suivie (`DeclareWorkIntent`, `RecordDiscoveryDecision`, `RefreshResource`).
    pub tracked_command: Option<TrackedMutation>,
}

impl KnowledgeState {
    /// Gère les touches propres à `Knowledge`.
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
        let kn = &mut state.spaces.knowledge;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') => {
                kn.pane = kn.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') => {
                kn.pane = kn.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                move_index(&mut kn.selected, kn.items.len(), true);
                KeyFlow::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                move_index(&mut kn.selected, kn.items.len(), false);
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                let project_id = state.spaces.overview.selected_project;
                let mut payload = Map::new();
                if !state.filter_query.trim().is_empty() {
                    payload.insert(
                        String::from("query"),
                        Value::String(state.filter_query.trim().to_owned()),
                    );
                }
                let sent = request_query(
                    transport,
                    OperationName::SearchKnowledge,
                    project_id,
                    payload,
                );
                let _ = request_query(
                    transport,
                    OperationName::ListAssignments,
                    project_id,
                    Map::new(),
                );
                if sent {
                    state.spaces.knowledge.load_state = SpaceLoadState::Loading;
                    state.status_line = String::from("Knowledge : recherche index et provenance…");
                } else {
                    state.status_line =
                        String::from("Transport indisponible : recherche Knowledge non émise");
                }
                KeyFlow::Handled
            }
            KeyCode::Char('d') => {
                record_reuse_decision(state, transport);
                KeyFlow::Handled
            }
            _ => KeyFlow::Unhandled,
        }
    }

    /// Projette les réponses backend dans `KnowledgeState`.
    pub(crate) fn apply_update(&mut self, update: &BackendUpdate) -> Option<String> {
        if let Some(tracked) = self.tracked_command.as_mut()
            && tracked.apply_backend_update(update)
        {
            return Some(tracked.status_line());
        }
        match update {
            BackendUpdate::Connected { .. } => {
                if matches!(self.load_state, SpaceLoadState::Disconnected(_)) {
                    self.load_state = if self.items.is_empty() {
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
                    OperationName::SearchKnowledge
                        | OperationName::BrowseResources
                        | OperationName::SearchResources
                        | OperationName::ListAssignments
                        | OperationName::GetDiscoveryReceipt
                ) =>
            {
                let msg = format_ipc_error(error);
                self.load_state = SpaceLoadState::Error(msg.clone());
                Some(format!("Knowledge ({}) : {msg}", operation.as_str()))
            }
            _ => None,
        }
    }

    fn project_query(&mut self, operation: OperationName, result: &Value) -> Option<String> {
        match operation {
            OperationName::SearchKnowledge
            | OperationName::BrowseResources
            | OperationName::SearchResources => {
                if let Some(idx) = result.get("index") {
                    self.index_status = KnowledgeIndexStatus {
                        status: idx
                            .get("status")
                            .and_then(Value::as_str)
                            .map_or_else(|| String::from("ready"), sanitize_single_line),
                        coverage: idx
                            .get("coverage")
                            .and_then(Value::as_str)
                            .map_or_else(|| String::from("complète"), sanitize_single_line),
                        indexed_items: usize::try_from(
                            idx.get("count").and_then(Value::as_u64).unwrap_or(0),
                        )
                        .unwrap_or(usize::MAX),
                    };
                }
                if let Some(arr) = result
                    .get("items")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.items = arr
                        .iter()
                        .enumerate()
                        .map(|(i, item)| KnowledgeItem {
                            id: item
                                .get("resource_id")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("res-{i}"), sanitize_single_line),
                            kind: item
                                .get("kind")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("document"), sanitize_single_line),
                            title: item
                                .get("title")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("Ressource #{i}"), sanitize_single_line),
                            provenance: item
                                .get("provenance")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("locale"), sanitize_single_line),
                            freshness: item
                                .get("freshness")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("fresh"), sanitize_single_line),
                            preview: item
                                .get("preview")
                                .and_then(Value::as_str)
                                .map_or_else(String::new, sanitize_single_line),
                        })
                        .collect();
                    self.selected = 0;
                    self.load_state = if self.items.is_empty() {
                        SpaceLoadState::Empty
                    } else {
                        SpaceLoadState::Ready
                    };
                }
                None
            }
            OperationName::ListAssignments => {
                if let Some(arr) = result
                    .get("assignments")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.assignments = arr
                        .iter()
                        .filter_map(|v| v.get("summary").and_then(Value::as_str))
                        .map(sanitize_single_line)
                        .collect();
                }
                None
            }
            OperationName::GetDiscoveryReceipt => {
                if let Some(summary) = result.get("decision").and_then(Value::as_str) {
                    self.discovery_receipts.push(sanitize_single_line(summary));
                }
                None
            }
            _ => None,
        }
    }
}

fn record_reuse_decision(state: &mut TuiState, transport: Transport<'_>) {
    let Some(item) = state
        .spaces
        .knowledge
        .items
        .get(state.spaces.knowledge.selected)
        .cloned()
    else {
        state.status_line = String::from("Aucune ressource sélectionnée pour DiscoveryReceipt");
        return;
    };
    let mut payload = Map::new();
    payload.insert(String::from("target_id"), Value::String(item.id.clone()));
    payload.insert(
        String::from("decision"),
        Value::String(String::from("reuse")),
    );
    payload.insert(
        String::from("strategy"),
        Value::String(String::from("use_existing")),
    );
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = item
        .id
        .parse::<Uuid>()
        .unwrap_or_else(|_| project_id.map_or_else(Uuid::nil, ProjectId::as_uuid));
    match dispatch_tracked_command(
        &state.connection,
        state.authority_generation,
        state.spaces.knowledge.tracked_command.as_ref(),
        transport,
        OperationName::RecordDiscoveryDecision,
        item.id,
        project_id,
        aggregate_id,
        Revision::INITIAL,
        payload,
    ) {
        DispatchAttempt::Sent(tracked) => {
            state.status_line = tracked.status_line();
            state.spaces.knowledge.tracked_command = Some(tracked);
        }
        DispatchAttempt::Blocked(reason) => state.status_line = reason,
    }
}

/// Dessine l'espace `Knowledge` (`120x40` multi-panneaux, `80x24` compact).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let kn = &state.spaces.knowledge;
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
        "Knowledge",
        "Index Connaissance, Provenance & Discovery",
        &kn.load_state,
        caps,
    );

    let item_rows: Vec<String> = kn
        .items
        .iter()
        .map(|it| {
            format!(
                "[{}|{}] {} ({})",
                it.kind, it.freshness, it.title, it.provenance
            )
        })
        .collect();
    let preview = preview_lines(kn);
    let scopes = scope_lines(kn);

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
                vec![Constraint::Percentage(50), Constraint::Percentage(50)]
            })
            .split(body);
        if let Some(left) = cols.first().copied() {
            draw_selectable_list(
                frame,
                left,
                " Résultats & Symboles ",
                &item_rows,
                kn.selected,
                kn.pane == KnowledgePane::SearchAndIndex,
                caps,
                "Aucune ressource dans le périmètre autorisé (r: SearchKnowledge)",
            );
        }
        if let Some(center) = cols.get(1).copied() {
            draw_text_panel(
                frame,
                center,
                " Preview & Provenance ",
                preview,
                kn.pane == KnowledgePane::PreviewAndProvenance,
                caps,
            );
        }
        if state.inspector_open
            && let Some(right) = cols.get(2).copied()
        {
            draw_text_panel(
                frame,
                right,
                " Scopes & DiscoveryReceipt ",
                scopes,
                kn.pane == KnowledgePane::ScopesAndDiscovery,
                caps,
            );
        }
    } else {
        match kn.pane {
            KnowledgePane::SearchAndIndex => draw_selectable_list(
                frame,
                body,
                " Résultats & Symboles ",
                &item_rows,
                kn.selected,
                true,
                caps,
                "Aucune ressource dans le périmètre autorisé (r: SearchKnowledge)",
            ),
            KnowledgePane::PreviewAndProvenance => {
                draw_text_panel(frame, body, " Preview & Provenance ", preview, true, caps);
            }
            KnowledgePane::ScopesAndDiscovery => {
                draw_text_panel(
                    frame,
                    body,
                    " Scopes & DiscoveryReceipt ",
                    scopes,
                    true,
                    caps,
                );
            }
        }
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l: panneau · j/k: sélection · r: SearchKnowledge · d: DiscoveryReceipt reuse · i: détail",
        caps,
    );
}

fn preview_lines(kn: &KnowledgeState) -> Vec<Line<'static>> {
    let idx_status = if kn.index_status.status.is_empty() {
        "non lu"
    } else {
        &kn.index_status.status
    };
    let mut lines = vec![Line::from(format!(
        "Index : {idx_status} ({} entrées, couverture {})",
        kn.index_status.indexed_items,
        if kn.index_status.coverage.is_empty() {
            "inconnue"
        } else {
            &kn.index_status.coverage
        }
    ))];
    if let Some(item) = kn.items.get(kn.selected) {
        lines.push(Line::from(format!("ID : {} ({})", item.id, item.kind)));
        lines.push(Line::from(format!("Provenance : {}", item.provenance)));
        lines.push(Line::from(format!("Fraîcheur : {}", item.freshness)));
        lines.push(Line::from(if item.preview.is_empty() {
            String::from("Aperçu : (ouvrir/exporter la source selon droits)")
        } else {
            item.preview.clone()
        }));
    } else {
        lines.push(Line::from("Aucune ressource sélectionnée"));
    }
    lines
}

fn scope_lines(kn: &KnowledgeState) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(format!(
        "Affectations Pin/Scope/Watch : {}",
        kn.assignments.len()
    ))];
    for a in kn.assignments.iter().take(4) {
        lines.push(Line::from(format!("  - {a}")));
    }
    lines.push(Line::from(format!(
        "DiscoveryReceipts : {}",
        kn.discovery_receipts.len()
    )));
    if let Some(tracked) = &kn.tracked_command {
        lines.push(Line::from(tracked.status_line()));
    }
    lines
}

/// Lignes de `Knowledge` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let kn = &state.spaces.knowledge;
    let mut lines = vec![
        Line::from("Espace : Knowledge"),
        Line::from(format!("État Knowledge : {}", kn.load_state.summary())),
    ];
    for (idx, it) in kn.items.iter().enumerate() {
        let mark = if idx == kn.selected { "> " } else { "  " };
        lines.push(Line::from(format!(
            "{mark}[{}|{}] {} ({})",
            it.kind, it.freshness, it.title, it.provenance
        )));
    }
    lines.extend(preview_lines(kn));
    lines.extend(scope_lines(kn));
    lines
}
