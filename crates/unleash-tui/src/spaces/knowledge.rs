// SPDX-License-Identifier: Apache-2.0
//! Espace `Knowledge` (`PAR-KNOWLEDGE-01..05`) : état de l'index de connaissance, recherche
//! multi-sources, provenance, travaux non intégrés, intention/découverte (`DeclareWorkIntent`,
//! `DiscoverResources`, `RecordDiscoveryDecision`) et affectations `Pin`/`Scope`/`Watch`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use serde_json::{Map, Value, json};
use unleash_domain::{ProjectId, Revision};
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

/// État de fraîcheur de l'index de connaissance (`unknown` si non lu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgeIndexStatus {
    /// Statut (`ready`, `stale`, `rebuilding`, `unavailable`, `unknown`).
    pub status: String,
    /// Couverture annoncée.
    pub coverage: String,
    /// Nombre d'éléments indexés.
    pub indexed_items: usize,
}

impl Default for KnowledgeIndexStatus {
    fn default() -> Self {
        Self {
            status: String::from("unknown"),
            coverage: String::from("inconnue"),
            indexed_items: 0,
        }
    }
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
    /// Décisions `DiscoveryReceipt`.
    pub discovery_receipts: Vec<String>,
    /// Intention active `(intent_id, intent_revision)`.
    pub active_intent: Option<(Uuid, u64)>,
    /// Dernière recherche enregistrée (`query_id`).
    pub last_query_id: Option<Uuid>,
    /// Révision attendue du catalogue de découverte.
    pub catalog_revision: u64,
    /// Demande de confirmation explicite en attente (`DeclareWorkIntent`, `DiscoverResources`, `RecordDiscoveryDecision`).
    pub pending_confirm: Option<PendingConfirmation>,
    /// Dernière commande suivie.
    pub tracked_command: Option<TrackedMutation>,
}

/// Retourne le projet requis pour rechercher et explique son absence dans la TUI.
pub(crate) fn selected_project_for_search(state: &mut TuiState) -> Option<ProjectId> {
    let project = state.spaces.overview.selected_project;
    if project.is_none() {
        state.status_line =
            String::from("Knowledge : sélectionner un projet dans Overview pour rechercher");
    }
    project
}

impl KnowledgeState {
    /// Gère les touches propres à `Knowledge`.
    pub(crate) fn handle_key(
        state: &mut TuiState,
        key: KeyEvent,
        transport: Transport<'_>,
    ) -> KeyFlow {
        if !matches!(
            step_confirmation(
                &mut state.spaces.knowledge.pending_confirm,
                key,
                &state.connection,
                state.authority_generation,
                &mut state.spaces.knowledge.tracked_command,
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
        let kn = &mut state.spaces.knowledge;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                kn.pane = kn.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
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
            KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
                let _ = step_list_navigation(&mut kn.selected, kn.items.len(), key.code);
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                let Some(project_id) = selected_project_for_search(state) else {
                    let _ =
                        request_query(transport, OperationName::ListAssignments, None, Map::new());
                    return KeyFlow::Handled;
                };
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
                    Some(project_id),
                    payload,
                );
                let _ = request_query(
                    transport,
                    OperationName::ListAssignments,
                    Some(project_id),
                    Map::new(),
                );
                if sent {
                    state.spaces.knowledge.load_state = SpaceLoadState::Loading;
                    state.status_line =
                        String::from("Knowledge : recherche index et provenance...");
                } else {
                    state.status_line =
                        String::from("Transport indisponible : recherche Knowledge non émise");
                }
                KeyFlow::Handled
            }
            KeyCode::Char('w') => {
                queue_declare_work_intent(state);
                KeyFlow::Handled
            }
            KeyCode::Char('s') => {
                queue_discover_resources(state);
                KeyFlow::Handled
            }
            KeyCode::Char('d') => {
                queue_discovery_decision(state);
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
            if let BackendUpdate::Receipt { receipt } = update {
                if tracked.operation == OperationName::DeclareWorkIntent.as_str() {
                    self.active_intent =
                        Some((receipt.aggregate_id, receipt.new_revision.as_u64().max(1)));
                } else if tracked.operation == OperationName::DiscoverResources.as_str() {
                    self.last_query_id = Some(receipt.aggregate_id);
                }
            }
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
                self.project_search_knowledge(result);
                None
            }
            OperationName::ListAssignments => {
                if let Some(arr) = result
                    .get("assignments")
                    .or_else(|| result.get("items"))
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.assignments = arr
                        .iter()
                        .filter_map(|v| v.get("summary").and_then(Value::as_str))
                        .map(sanitize_single_line)
                        .collect();
                    self.load_state = self.compute_load_state();
                }
                None
            }
            OperationName::GetDiscoveryReceipt => {
                if let Some(summary) = result.get("decision").and_then(Value::as_str) {
                    self.discovery_receipts.push(sanitize_single_line(summary));
                    self.load_state = self.compute_load_state();
                }
                if let Some(rev) = result
                    .get("expected_catalog_revision")
                    .and_then(Value::as_u64)
                {
                    self.catalog_revision = rev;
                }
                None
            }
            _ => None,
        }
    }

    fn compute_load_state(&self) -> SpaceLoadState {
        if self.items.is_empty()
            && self.assignments.is_empty()
            && self.discovery_receipts.is_empty()
        {
            SpaceLoadState::Empty
        } else {
            SpaceLoadState::Ready
        }
    }

    fn project_search_knowledge(&mut self, result: &Value) {
        if result.get("coverage_status").is_some() || result.get("freshness_status").is_some() {
            self.index_status = KnowledgeIndexStatus {
                status: result
                    .get("freshness_status")
                    .and_then(Value::as_str)
                    .map_or_else(|| String::from("unknown"), sanitize_single_line),
                coverage: result
                    .get("coverage_status")
                    .and_then(Value::as_str)
                    .map_or_else(|| String::from("inconnue"), sanitize_single_line),
                indexed_items: result
                    .get("items")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len),
            };
        } else if let Some(idx) = result.get("index") {
            self.index_status = KnowledgeIndexStatus {
                status: idx
                    .get("status")
                    .and_then(Value::as_str)
                    .map_or_else(|| String::from("unknown"), sanitize_single_line),
                coverage: idx
                    .get("coverage")
                    .and_then(Value::as_str)
                    .map_or_else(|| String::from("inconnue"), sanitize_single_line),
                indexed_items: usize::try_from(
                    idx.get("count").and_then(Value::as_u64).unwrap_or(0),
                )
                .unwrap_or(usize::MAX),
            };
        }
        if let Some(rev) = result.get("catalog_revision").and_then(Value::as_u64) {
            self.catalog_revision = rev;
        }
        if let Some(arr) = result
            .get("items")
            .and_then(Value::as_array)
            .or_else(|| result.as_array())
        {
            let previous_id = self.items.get(self.selected).map(|k| k.id.clone());
            self.items = arr
                .iter()
                .enumerate()
                .map(|(i, item)| KnowledgeItem {
                    id: item
                        .get("entry_id")
                        .or_else(|| item.get("resource_id"))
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
                        .get("provenance_ref")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            item.pointer("/provenance/source_ref")
                                .and_then(Value::as_str)
                        })
                        .or_else(|| item.get("provenance").and_then(Value::as_str))
                        .map_or_else(|| String::from("inconnue"), sanitize_single_line),
                    freshness: item
                        .get("freshness")
                        .and_then(Value::as_str)
                        .map_or_else(|| String::from("unknown"), sanitize_single_line),
                    preview: item
                        .get("preview")
                        .and_then(Value::as_str)
                        .map_or_else(String::new, sanitize_single_line),
                })
                .collect();
            restore_selection_by_id(
                &self.items,
                previous_id.as_deref(),
                &mut self.selected,
                |k| k.id.as_str(),
            );
            self.load_state = self.compute_load_state();
        }
    }
}

fn queue_declare_work_intent(state: &mut TuiState) {
    let Some(project_id) = state.spaces.overview.selected_project else {
        state.status_line = String::from("DeclareWorkIntent requiert un projet sélectionné");
        return;
    };
    let intent_id = crate::backend::fresh_uuid();
    let objective = if state.filter_query.trim().is_empty() {
        String::from("Vérifier les ressources existantes avant création")
    } else {
        sanitize_single_line(state.filter_query.trim())
    };
    let mut payload = Map::new();
    payload.insert(
        String::from("category"),
        Value::String(String::from("technical_resource")),
    );
    payload.insert(String::from("objective"), Value::String(objective.clone()));
    payload.insert(
        String::from("mission_id"),
        state
            .spaces
            .overview
            .selected_mission
            .map_or(Value::Null, |m| Value::String(m.to_string())),
    );
    payload.insert(String::from("constraints"), Value::Array(Vec::new()));
    payload.insert(String::from("deadline_at"), Value::Null);

    let confirm = PendingConfirmation::new(
        OperationName::DeclareWorkIntent,
        format!("intent {intent_id}"),
        format!("Déclarer une intention pré-création : {objective}"),
        Some(project_id),
        intent_id,
        Revision::INITIAL,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.knowledge.pending_confirm = Some(confirm);
}

fn queue_discover_resources(state: &mut TuiState) {
    let Some(project_id) = state.spaces.overview.selected_project else {
        state.status_line = String::from("DiscoverResources requiert un projet sélectionné");
        return;
    };
    let Some((intent_id, intent_revision)) = state.spaces.knowledge.active_intent else {
        state.status_line =
            String::from("DiscoverResources requiert d'abord DeclareWorkIntent ('w')");
        return;
    };
    let query_text = if state.filter_query.trim().is_empty() {
        String::from("*")
    } else {
        sanitize_single_line(state.filter_query.trim())
    };
    let query_id = crate::backend::fresh_uuid();
    let mut payload = Map::new();
    payload.insert(
        String::from("intent_id"),
        Value::String(intent_id.to_string()),
    );
    payload.insert(
        String::from("intent_revision"),
        Value::from(intent_revision),
    );
    payload.insert(
        String::from("resource_kinds"),
        json!(["technical_resource", "function"]),
    );
    payload.insert(String::from("query"), Value::String(query_text.clone()));
    payload.insert(
        String::from("scope"),
        json!({
            "project_id": project_id,
            "repo_ids": [],
            "source_binding_ids": [],
            "registry_scopes": ["project", "global"]
        }),
    );
    payload.insert(String::from("consumer_context_ref"), Value::Null);
    payload.insert(String::from("include_unmerged"), Value::Bool(false));
    payload.insert(
        String::from("required_freshness"),
        Value::String(String::from("current_or_explicitly_partial")),
    );
    payload.insert(String::from("limit"), Value::from(20u64));
    payload.insert(String::from("opaque_cursor"), Value::Null);

    let confirm = PendingConfirmation::new(
        OperationName::DiscoverResources,
        format!("query {query_id} ({query_text})"),
        "Exécuter une recherche Discovery durable rattachée à l'intention active",
        Some(project_id),
        query_id,
        Revision::INITIAL,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.knowledge.pending_confirm = Some(confirm);
}

fn queue_discovery_decision(state: &mut TuiState) {
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let Some((intent_id, intent_revision)) = state.spaces.knowledge.active_intent else {
        state.status_line = String::from(
            "RecordDiscoveryDecision requiert DeclareWorkIntent ('w') puis DiscoverResources ('s')",
        );
        return;
    };
    let Some(query_id) = state.spaces.knowledge.last_query_id else {
        state.status_line = String::from(
            "RecordDiscoveryDecision requiert un query_id issu de DiscoverResources ('s')",
        );
        return;
    };
    let receipt_id = crate::backend::fresh_uuid();
    let justification = state
        .spaces
        .knowledge
        .items
        .get(state.spaces.knowledge.selected)
        .map_or_else(
            || String::from("Décision pré-création confirmée après inspection"),
            |it| format!("Validation décision sur {}", it.id),
        );

    let mut payload = Map::new();
    payload.insert(
        String::from("intent_id"),
        Value::String(intent_id.to_string()),
    );
    payload.insert(
        String::from("intent_revision"),
        Value::from(intent_revision),
    );
    payload.insert(String::from("query_ids"), json!([query_id]));
    payload.insert(
        String::from("purpose"),
        Value::String(String::from("pre_creation")),
    );
    payload.insert(
        String::from("decision"),
        Value::String(String::from("create")),
    );
    payload.insert(String::from("strategy"), Value::String(String::from("new")));
    payload.insert(String::from("candidate_ids"), Value::Array(Vec::new()));
    payload.insert(String::from("justification"), Value::String(justification));
    payload.insert(String::from("target_resource_id"), Value::Null);
    payload.insert(String::from("target_version_ref"), Value::Null);
    payload.insert(String::from("supersedes_receipt_id"), Value::Null);
    payload.insert(String::from("creation_use_id"), Value::Null);
    payload.insert(
        String::from("expected_catalog_revision"),
        Value::from(state.spaces.knowledge.catalog_revision),
    );

    let confirm = PendingConfirmation::new(
        OperationName::RecordDiscoveryDecision,
        format!("receipt {receipt_id}"),
        "Enregistrer le reçu durable pre_creation/create/new dans le catalogue",
        project_id,
        receipt_id,
        Revision::INITIAL,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.knowledge.pending_confirm = Some(confirm);
}

/// Dessine l'espace `Knowledge` (`120x40` multi-panneaux, `80x24` compact).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let Some((hdr, body, hints)) = split_space_frame(area) else {
        return;
    };
    let kn = &state.spaces.knowledge;
    let caps = &state.capabilities;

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
    let preview = preview_lines(kn, caps.ascii_only);
    let scopes = scope_lines(kn, caps.ascii_only);

    if area.width >= 100 {
        draw_wide(frame, body, state, &item_rows, preview, scopes);
    } else {
        draw_narrow(frame, body, state, &item_rows, preview, scopes);
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l/Tab: panneau · j/k: sélection · r: SearchKnowledge · w: WorkIntent · s: Discover · d: Decision",
        caps,
    );
}

fn draw_wide(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    item_rows: &[String],
    preview: Vec<Line<'static>>,
    scopes: Vec<Line<'static>>,
) {
    let kn = &state.spaces.knowledge;
    let caps = &state.capabilities;
    let (left, center, right) =
        split_wide_columns(body, state.inspector_open, (36, 34, 30), (50, 50));
    if let Some(area) = left {
        draw_selectable_list(
            frame,
            area,
            &SelectableList {
                title: " Résultats & Symboles ",
                rows: item_rows,
                selected: kn.selected,
                focused: kn.pane == KnowledgePane::SearchAndIndex,
                empty_label: "Aucune ressource dans le périmètre autorisé (r: SearchKnowledge)",
            },
            caps,
        );
    }
    if let Some(area) = center {
        draw_text_panel(
            frame,
            area,
            " Preview & Provenance ",
            preview,
            kn.pane == KnowledgePane::PreviewAndProvenance,
            caps,
        );
    }
    if let Some(area) = right {
        draw_text_panel(
            frame,
            area,
            " Scopes & DiscoveryReceipt ",
            scopes,
            kn.pane == KnowledgePane::ScopesAndDiscovery,
            caps,
        );
    }
}

fn draw_narrow(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    item_rows: &[String],
    preview: Vec<Line<'static>>,
    scopes: Vec<Line<'static>>,
) {
    let kn = &state.spaces.knowledge;
    let caps = &state.capabilities;
    match kn.pane {
        KnowledgePane::SearchAndIndex => draw_selectable_list(
            frame,
            body,
            &SelectableList {
                title: " Résultats & Symboles ",
                rows: item_rows,
                selected: kn.selected,
                focused: true,
                empty_label: "Aucune ressource dans le périmètre autorisé (r: SearchKnowledge)",
            },
            caps,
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

fn preview_lines(kn: &KnowledgeState, ascii: bool) -> Vec<Line<'static>> {
    let idx_status = if kn.index_status.status.is_empty() {
        "unknown"
    } else {
        &kn.index_status.status
    };
    let entries_lbl = ascii_fold_opt(ascii, "résultats sur cette page");
    let mut lines = vec![Line::from(format!(
        "Index : {idx_status} ({} {entries_lbl}, couverture {})",
        kn.items.len(),
        if kn.index_status.coverage.is_empty() {
            "inconnue"
        } else {
            &kn.index_status.coverage
        }
    ))];
    if let Some(item) = kn.items.get(kn.selected) {
        let fresh_lbl = ascii_fold_opt(ascii, "Fraîcheur");
        lines.push(Line::from(format!("ID : {} ({})", item.id, item.kind)));
        lines.push(Line::from(format!("Provenance : {}", item.provenance)));
        lines.push(Line::from(format!("{fresh_lbl} : {}", item.freshness)));
        lines.push(Line::from(if item.preview.is_empty() {
            ascii_fold_opt(ascii, "Aperçu : (ouvrir/exporter la source selon droits)")
        } else {
            item.preview.clone()
        }));
    } else {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Aucune ressource sélectionnée",
        )));
    }
    lines
}

fn scope_lines(kn: &KnowledgeState, ascii: bool) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(format!(
        "Affectations Pin/Scope/Watch : {}",
        kn.assignments.len()
    ))];
    for a in kn.assignments.iter().take(4) {
        lines.push(Line::from(format!("  - {a}")));
    }
    lines.push(Line::from(format!(
        "DiscoveryReceipts : {} (cat rev {})",
        kn.discovery_receipts.len(),
        kn.catalog_revision
    )));
    if let Some((intent_id, rev)) = kn.active_intent {
        lines.push(Line::from(format!("Intention : {intent_id} (rev {rev})")));
    }
    if let Some(qid) = kn.last_query_id {
        lines.push(Line::from(format!("Recherche : {qid}")));
    }
    if let Some(confirm) = &kn.pending_confirm {
        lines.push(Line::from(confirm.banner_line_for(ascii)));
    }
    if let Some(tracked) = &kn.tracked_command {
        lines.push(Line::from(tracked.status_line_for(ascii)));
    }
    lines
}

/// Lignes de `Knowledge` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let kn = &state.spaces.knowledge;
    let ascii = state.capabilities.ascii_only;
    let etat_lbl = ascii_fold_opt(ascii, "État Knowledge");
    let mut lines = vec![Line::from(format!(
        "{etat_lbl} : {}",
        kn.load_state.summary_for(ascii)
    ))];
    for (idx, it) in kn.items.iter().enumerate() {
        let mark = if idx == kn.selected { "> " } else { "  " };
        lines.push(Line::from(format!(
            "{mark}[{}|{}] {} ({})",
            it.kind, it.freshness, it.title, it.provenance
        )));
    }
    lines.extend(preview_lines(kn, ascii));
    lines.extend(scope_lines(kn, ascii));
    lines
}
