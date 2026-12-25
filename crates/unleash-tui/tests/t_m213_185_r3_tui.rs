// SPDX-License-Identifier: Apache-2.0
//! Tests de régression dédiés Mandat M213 (`185-R3`, `FIAB-760` à `FIAB-769`) pour `unleash-tui`.
//!
//! Chaque test vérifie individuellement un constat `FIAB-76x` (cas nominal, cas négatif et bords),
//! y compris la composition `FIAB-765 + FIAB-766`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use unleash_domain::{AuthorityGeneration, ProjectId, Sequence, StreamId};
use unleash_protocol::dto::{
    GuidedSetupDraftProjection, ListAgentsResponse, SaveGuidedSetupDraftPayload,
    SearchAutomationsQuery, SearchKnowledgeResponse,
};
use unleash_protocol::{EventCursor, OperationName as Op, RunPage};
use unleash_tui::spaces::overview_panel::OverviewSubView;
use unleash_tui::{
    BackendCommand, BackendUpdate, Space, TerminalCapabilities, TuiState, WorkflowsSubView,
    apply_backend_update, handle_terminal_event, render_once,
};

const ID_A: &str = "11111111-1111-4111-8111-111111111111";
const ID_B: &str = "22222222-2222-4222-8222-222222222222";
const ID_C: &str = "33333333-3333-4333-8333-333333333333";
const ID_D: &str = "44444444-4444-4444-8444-444444444444";
const ID_X: &str = "55555555-5555-4555-8555-555555555555";

struct TuiHarness {
    state: TuiState,
    tx: mpsc::Sender<BackendCommand>,
    rx: mpsc::Receiver<BackendCommand>,
}

impl TuiHarness {
    fn new(space: Space) -> Self {
        let (tx, rx) = mpsc::channel(32);
        let mut state = TuiState::new(TerminalCapabilities::default());
        state.active_space = space;
        state.capabilities.ascii_only = false;
        state.capabilities.linear_reader_mode = true;
        apply_backend_update(&mut state, BackendUpdate::Connected { cursor: None });
        apply_backend_update(
            &mut state,
            BackendUpdate::Lineage {
                authority_generation: AuthorityGeneration::from_u128(42),
            },
        );
        state.spaces.overview.selected_project =
            Some(ID_D.parse::<ProjectId>().expect("valid project uuid"));
        Self { state, tx, rx }
    }

    fn key(&mut self, code: KeyCode) {
        handle_terminal_event(
            &mut self.state,
            Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
            Some(&self.tx),
        );
    }

    fn ctrl(&mut self, ch: char) {
        handle_terminal_event(
            &mut self.state,
            Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)),
            Some(&self.tx),
        );
    }

    fn paste(&mut self, text: &str) {
        handle_terminal_event(
            &mut self.state,
            Event::Paste(text.to_owned()),
            Some(&self.tx),
        );
    }

    fn search(&mut self, query: &str) {
        self.key(KeyCode::Char('/'));
        for ch in query.chars() {
            self.key(KeyCode::Char(ch));
        }
        self.key(KeyCode::Enter);
    }

    fn clear_search(&mut self) {
        let len = self.state.filter_query.chars().count();
        self.key(KeyCode::Char('/'));
        for _ in 0..len {
            self.key(KeyCode::Backspace);
        }
        self.key(KeyCode::Enter);
    }

    fn send(&mut self, operation: Op, result: Value) {
        let project_id = self.state.spaces.overview.selected_project;
        apply_backend_update(
            &mut self.state,
            BackendUpdate::QueryAnswered {
                operation,
                project_id,
                result,
                watermark: None,
            },
        );
    }

    fn screen(&mut self, width: u16, height: u16) -> String {
        let mut terminal =
            Terminal::new(TestBackend::new(width, height)).expect("test backend creation");
        render_once(&mut terminal, &mut self.state).expect("render_once");
        let buf = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn load_guided_draft(
        &mut self,
        budget: Option<u64>,
        criteria: &[&str],
        sources: &[&str],
        revision: u64,
    ) {
        self.state.spaces.overview_meta.sub_view = OverviewSubView::DashboardAndOnboarding;
        let wire_input = json!({
            "draft_id": ID_A,
            "content_hash": format!("sha256:{}", revision.to_string().repeat(64)),
            "created_by_actor": "demo",
            "created_at_ms": 10,
            "saved_at_ms": 123,
            "name": "Transport",
            "goal": "Vérifier le cumul",
            "model_policy": "forbidden",
            "template_version_id": "template.reconcile-csv@1",
            "project_id": ID_D,
            "completion_criteria": criteria,
            "sources": sources,
            "budget_micros": budget,
            "revision": revision,
            "state": "draft"
        });
        let dto: GuidedSetupDraftProjection =
            serde_json::from_value(wire_input).expect("valid GuidedSetupDraftProjection");
        let wire = serde_json::to_value(dto).expect("serialize GuidedSetupDraftProjection");
        self.send(Op::GetGuidedSetupDraft, wire);
    }

    fn edit_guided_field_and_save(
        &mut self,
        field_key: &str,
        clear_chars: usize,
        replacement: &str,
    ) -> Value {
        self.key(KeyCode::Char('e'));
        let idx = self
            .state
            .command_drawer
            .as_ref()
            .expect("guided edit drawer open")
            .fields
            .iter()
            .position(|f| f.key == field_key)
            .expect("target field present");
        for _ in 0..idx {
            self.key(KeyCode::Tab);
        }
        self.key(KeyCode::Enter);
        self.key(KeyCode::End);
        for _ in 0..clear_chars {
            self.key(KeyCode::Backspace);
        }
        for ch in replacement.chars() {
            self.key(KeyCode::Char(ch));
        }
        self.ctrl('s');
        self.key(KeyCode::Char('w'));
        self.key(KeyCode::Char('y'));
        let BackendCommand::SendCommand { envelope } =
            self.rx.try_recv().expect("SaveGuidedSetupDraft emitted")
        else {
            panic!("expected SendCommand");
        };
        assert_eq!(envelope.command_type, "SaveGuidedSetupDraft");
        let payload = Value::Object(envelope.payload);
        serde_json::from_value::<SaveGuidedSetupDraftPayload>(payload.clone())
            .expect("valid SaveGuidedSetupDraftPayload");
        payload
    }

    fn load_knowledge_search(&mut self, names: &[&str], coverage: &str, freshness: &str) {
        let items: Vec<Value> = names
            .iter()
            .map(|name| {
                json!({
                    "entry_id": format!("item-{name}"),
                    "kind": "document",
                    "title": name,
                    "freshness": freshness,
                    "confidence": "inferred",
                    "provenance_ref": format!("source-{name}"),
                    "provenance": {
                        "source_kind": "workspace",
                        "source_ref": name
                    }
                })
            })
            .collect();
        let response = json!({
            "items": items,
            "index_generation_id": "g1",
            "coverage_status": coverage,
            "freshness_status": freshness,
            "limitations": ["source sans index"]
        });
        serde_json::from_value::<SearchKnowledgeResponse>(response.clone())
            .expect("valid SearchKnowledgeResponse");
        self.send(Op::SearchKnowledge, response);
    }

    fn load_agent_hierarchy(&mut self, include_sibling_root: bool) {
        let mut specs: Vec<(&str, &str, Option<&str>, &str)> = vec![
            (ID_A, "n_plus2", None, "active"),
            (ID_B, "n_plus1", Some(ID_A), "eligible"),
            (ID_C, "n", Some(ID_B), "dormant"),
        ];
        if include_sibling_root {
            specs.push((ID_X, "n_plus2", None, "paused"));
        }
        let items: Vec<Value> = specs
            .into_iter()
            .map(|(id, level, parent, state)| {
                json!({
                    "agent_id": id,
                    "level": level,
                    "organization_parent_id": parent,
                    "project_id": ID_D,
                    "state": state,
                    "revision": 1,
                    "governance": {
                        "scope_kind": "project",
                        "scope_id": ID_D,
                        "status": "active",
                        "revision": 0
                    }
                })
            })
            .collect();
        let data = json!({ "items": items });
        serde_json::from_value::<ListAgentsResponse>(data.clone())
            .expect("valid ListAgentsResponse");
        self.send(Op::ListAgents, data);
    }

    fn open_workflow_detail(version: &str) -> Self {
        let mut ui = Self::new(Space::Overview);
        ui.state.capabilities.linear_reader_mode = false;
        ui.key(KeyCode::Char('5'));
        let _ = ui.rx.try_recv().expect("ListProjects command");
        let cursor = EventCursor::new(StreamId::from_u128(6), Sequence::new(1));
        apply_backend_update(
            &mut ui.state,
            BackendUpdate::WorkflowProjects {
                result: Ok((
                    json!([{ "project_id": ID_D, "name": "Recette" }]),
                    Some(cursor),
                )),
            },
        );
        ui.key(KeyCode::Enter);
        let BackendCommand::ListRuns { ticket, .. } = ui.rx.try_recv().expect("ListRuns") else {
            panic!("expected ListRuns");
        };
        let page: RunPage = serde_json::from_value(json!({
            "project_id": ID_D,
            "items": [{
                "run_id": ID_A,
                "mission_id": ID_B,
                "workflow_version_id": version,
                "state": "succeeded",
                "revision": 1,
                "purpose": "operational"
            }],
            "coverage": { "status": "complete" },
            "next_cursor": null
        }))
        .expect("valid RunPage");
        apply_backend_update(
            &mut ui.state,
            BackendUpdate::WorkflowPage {
                ticket,
                result: Ok((page, cursor)),
            },
        );
        ui.key(KeyCode::Enter);
        let BackendCommand::GetRun { ticket, .. } = ui.rx.try_recv().expect("GetRun") else {
            panic!("expected GetRun");
        };
        apply_backend_update(
            &mut ui.state,
            BackendUpdate::WorkflowDetail {
                ticket,
                result: Ok((version.to_owned(), cursor)),
            },
        );
        ui
    }
}

/// `FIAB-760` (plan 01): l'effacement explicite de `budget_micros` émet `null` dans
/// `SaveGuidedSetupDraft`, tandis que `0` et `9007199254740991` sont préservés et qu'un budget
/// absent et non modifié reste omis du payload.
#[test]
fn fiab_760_guided_draft_save_emits_explicit_null_when_budget_cleared_and_omits_when_intact() {
    for raw in ["0", "9007199254740991", ""] {
        let mut ui = TuiHarness::new(Space::Overview);
        ui.load_guided_draft(Some(123), &["Sans écart"], &["montants.csv"], 3);
        let payload = ui.edit_guided_field_and_save("budget_micros", 3, raw);
        let expected = raw.parse::<u64>().ok();
        let draft = ui
            .state
            .spaces
            .overview_meta
            .guided_draft
            .as_ref()
            .expect("draft present");
        assert_eq!(draft.budget_micros, expected);
        assert!(draft.dirty_fields.contains("budget_micros"));
        assert_eq!(
            payload.get("budget_micros"),
            Some(&json!(expected)),
            "FIAB-760: raw={raw:?} doit encoder exactement {expected:?} (null explicite si vidé), payload={payload}"
        );
    }

    // Cas négatif : budget absent et intact lors d'une sauvegarde complète (send_all) -> clé omise.
    let mut intact = TuiHarness::new(Space::Overview);
    intact.load_guided_draft(None, &["Sans écart"], &["montants.csv"], 3);
    intact.key(KeyCode::Char('w'));
    intact.key(KeyCode::Char('y'));
    let BackendCommand::SendCommand { envelope } = intact
        .rx
        .try_recv()
        .expect("SaveGuidedSetupDraft emitted for intact draft")
    else {
        panic!("expected SendCommand");
    };
    assert_eq!(envelope.command_type, "SaveGuidedSetupDraft");
    assert!(
        envelope.payload.get("budget_micros").is_none(),
        "FIAB-760: un budget absent et non modifié doit rester omis, observé {:?}",
        envelope.payload.get("budget_micros")
    );
}

/// `FIAB-761` (P1, plan 02): modifier uniquement le budget d'un brouillon guidé ne découpe ni
/// `completion_criteria` ni `sources` contenant des virgules (ex. « Plafond 12,50 € »,
/// « Achats, 2026.csv »), tout en continuant à parser ces listes lorsqu'elles sont éditées.
#[test]
fn fiab_761_guided_draft_budget_edit_preserves_untouched_criteria_and_sources_with_commas() {
    let mut ui = TuiHarness::new(Space::Overview);
    ui.load_guided_draft(Some(123), &["Plafond 12,50 €"], &["Achats, 2026.csv"], 3);
    let payload = ui.edit_guided_field_and_save("budget_micros", 3, "12500000");
    let draft = ui
        .state
        .spaces
        .overview_meta
        .guided_draft
        .as_ref()
        .expect("draft present");

    assert_eq!(draft.budget_micros, Some(12_500_000));
    assert_eq!(
        draft.completion_criteria,
        vec![String::from("Plafond 12,50 €")],
        "FIAB-761: le critère monétaire intact ne doit pas être découpé"
    );
    assert_eq!(
        draft.sources,
        vec![String::from("Achats, 2026.csv")],
        "FIAB-761: la source intacte avec virgule ne doit pas être découpée"
    );
    assert!(!draft.dirty_fields.contains("completion_criteria"));
    assert!(!draft.dirty_fields.contains("sources"));
    assert_eq!(payload["budget_micros"], 12_500_000);
    assert!(
        payload.get("completion_criteria").is_none() && payload.get("sources").is_none(),
        "FIAB-761: une édition du seul budget ne doit pas réécrire les listes intactes: {payload}"
    );

    // Cas positif complémentaire : une édition volontaire de completion_criteria est bien prise en compte.
    let mut edited = TuiHarness::new(Space::Overview);
    edited.load_guided_draft(Some(123), &["Init"], &["Achats, 2026.csv"], 3);
    let payload2 = edited.edit_guided_field_and_save("completion_criteria", 4, "CritA, CritB");
    assert_eq!(
        payload2.get("completion_criteria"),
        Some(&json!(["CritA", "CritB"]))
    );
    assert!(
        payload2.get("sources").is_none(),
        "sources intactes doivent rester préservées même quand completion_criteria est édité"
    );
}

/// `FIAB-762` (plan 03): un réordonnancement des résultats `SearchKnowledge` conserve la sélection
/// sur le même `entry_id` (et garde le repli `resource_id` pour les projections de ressources).
#[test]
fn fiab_762_knowledge_selection_follows_entry_id_across_result_reordering() {
    let mut ui = TuiHarness::new(Space::Knowledge);
    ui.load_knowledge_search(&["Paris", "Lyon"], "partial", "stale");
    ui.key(KeyCode::Down);
    assert_eq!(ui.state.spaces.knowledge.selected, 1);
    assert_eq!(ui.state.spaces.knowledge.items[1].id, "item-Lyon");

    // Inversion de l'ordre : Lyon passe en tête, la sélection doit le suivre.
    ui.load_knowledge_search(&["Lyon", "Paris"], "partial", "stale");
    let kn = &ui.state.spaces.knowledge;
    let selected = &kn.items[kn.selected];
    assert_eq!(kn.selected, 0);
    assert_eq!(
        selected.title, "Lyon",
        "FIAB-762: l'entrée choisie doit rester sélectionnée après réordonnancement"
    );
    assert_eq!(selected.id, "item-Lyon");

    // Repli resource_id conservé pour les autres projections sans entry_id.
    ui.send(
        Op::SearchKnowledge,
        json!({
            "items": [
                { "resource_id": "res-alpha", "title": "Alpha", "kind": "doc" },
                { "resource_id": "res-beta", "title": "Beta", "kind": "doc" }
            ]
        }),
    );
    ui.key(KeyCode::Down);
    assert_eq!(
        ui.state.spaces.knowledge.items[ui.state.spaces.knowledge.selected].id,
        "res-beta"
    );
    ui.send(
        Op::SearchKnowledge,
        json!({
            "items": [
                { "resource_id": "res-beta", "title": "Beta", "kind": "doc" },
                { "resource_id": "res-alpha", "title": "Alpha", "kind": "doc" }
            ]
        }),
    );
    assert_eq!(ui.state.spaces.knowledge.selected, 0);
    assert_eq!(ui.state.spaces.knowledge.items[0].id, "res-beta");

    // Cas bord : disparition de l'entrée sélectionnée -> recalage sûr sans panique.
    ui.send(
        Op::SearchKnowledge,
        json!({ "items": [{ "entry_id": "item-Marseille", "title": "Marseille" }] }),
    );
    assert_eq!(ui.state.spaces.knowledge.selected, 0);
    assert_eq!(ui.state.spaces.knowledge.items[0].id, "item-Marseille");
}

/// `FIAB-763` (plan 04): la TUI restitue `provenance_ref`, sinon `provenance.source_ref`, sinon
/// la chaîne `provenance`, et n'affiche `inconnue` qu'en absence réelle de provenance.
#[test]
fn fiab_763_knowledge_renders_explicit_provenance_ref_and_nested_source_ref() {
    let mut ui = TuiHarness::new(Space::Knowledge);
    ui.load_knowledge_search(&["Lyon", "Paris"], "partial", "stale");
    let view = ui.screen(120, 32);
    assert!(view.contains("Lyon") && view.contains("Paris"));
    assert!(
        view.contains("source-Lyon") && view.contains("source-Paris"),
        "FIAB-763: provenance_ref explicites attendues dans le rendu:\n{view}"
    );
    assert!(
        !view.contains("Provenance : inconnue"),
        "FIAB-763: une provenance explicite ne doit pas afficher 'inconnue':\n{view}"
    );

    // Repli sur provenance.source_ref puis provenance texte puis "inconnue" si vraiment absent.
    ui.send(
        Op::SearchKnowledge,
        json!({
            "items": [
                {
                    "entry_id": "item-nested",
                    "title": "NestedDoc",
                    "provenance": { "source_kind": "workspace", "source_ref": "docs/spec.md" }
                },
                {
                    "entry_id": "item-plain",
                    "title": "PlainDoc",
                    "provenance": "git://repo/README.md"
                },
                {
                    "entry_id": "item-missing",
                    "title": "NoProvDoc"
                }
            ]
        }),
    );
    assert_eq!(
        ui.state.spaces.knowledge.items[0].provenance,
        "docs/spec.md"
    );
    assert_eq!(
        ui.state.spaces.knowledge.items[1].provenance,
        "git://repo/README.md"
    );
    assert_eq!(ui.state.spaces.knowledge.items[2].provenance, "inconnue");
}

/// `FIAB-764` (plan 05): `SearchKnowledge` projette `coverage_status` et `freshness_status` à la
/// racine et affiche le nombre de résultats sur cette page sans inventer la taille totale.
#[test]
fn fiab_764_knowledge_displays_top_level_coverage_freshness_and_page_result_count() {
    let mut ui = TuiHarness::new(Space::Knowledge);
    ui.load_knowledge_search(&["Lyon", "Paris"], "partial", "stale");
    let view = ui.screen(120, 32);
    assert!(
        view.contains("Index : stale")
            && view.contains("2 résultats sur cette page")
            && view.contains("couverture partial")
            && !view.contains("0 entrées"),
        "FIAB-764: statut/couverture/compteur de page attendus dans le rendu:\n{view}"
    );

    // Mode ASCII : libellé plié proprement.
    ui.state.capabilities.ascii_only = true;
    let ascii_view = ui.screen(120, 32);
    assert!(
        ascii_view.contains("2 resultats sur cette page")
            && ascii_view.contains("couverture partial"),
        "FIAB-764 ASCII:\n{ascii_view}"
    );

    // Page vide avec couverture complète : affiche 0 résultats sur cette page et freshness exacte.
    ui.state.capabilities.ascii_only = false;
    ui.load_knowledge_search(&[], "complete", "fresh");
    let empty_view = ui.screen(120, 32);
    assert!(
        empty_view.contains("Index : fresh (0 résultats sur cette page, couverture complete)"),
        "FIAB-764 page vide:\n{empty_view}"
    );

    // Repli hérité avec sous-objet `index` : préservé lorsque les champs racine sont absents.
    ui.send(
        Op::SearchKnowledge,
        json!({
            "index": { "status": "ready", "coverage": "full", "count": 99 },
            "items": [{ "resource_id": "r1", "title": "Legacy" }]
        }),
    );
    let legacy_view = ui.screen(120, 32);
    assert!(
        legacy_view.contains("Index : ready (1 résultats sur cette page, couverture full)"),
        "FIAB-764 repli index:\n{legacy_view}"
    );
}

/// `FIAB-765` (plan 06): le filtrage des agents recale immédiatement `selected_agent` sur la liste
/// réellement projetée (saisie clavier, collage et suppression) afin que `g` ouvre le résultat.
#[test]
fn fiab_765_agents_filter_clamps_selection_on_type_paste_and_backspace() {
    let mut ui = TuiHarness::new(Space::Agents);
    ui.load_agent_hierarchy(false);
    ui.key(KeyCode::End);
    assert_eq!(ui.state.spaces.agents.selected_agent, 2);

    // Saisie clavier : /active -> 1 seul résultat (ID_A), `g` doit émettre GetAgent(ID_A).
    ui.search("active");
    ui.key(KeyCode::Char('g'));
    let cmd = ui.rx.try_recv().ok();
    assert!(
        matches!(
            cmd,
            Some(BackendCommand::Query {
                operation: Op::GetAgent,
                ref payload,
                ..
            }) if payload.get("agent_id") == Some(&json!(ID_A))
        ),
        "FIAB-765: `g` après /active doit demander GetAgent({ID_A}), observé {cmd:?} (statut: {})",
        ui.state.status_line
    );

    // Collage contrôlé : retour en fin de liste puis collage de "active".
    ui.clear_search();
    ui.key(KeyCode::End);
    assert_eq!(ui.state.spaces.agents.selected_agent, 2);
    ui.key(KeyCode::Char('/'));
    ui.paste("active");
    ui.key(KeyCode::Enter);
    ui.key(KeyCode::Char('g'));
    let pasted_cmd = ui.rx.try_recv().ok();
    assert!(
        matches!(
            pasted_cmd,
            Some(BackendCommand::Query {
                operation: Op::GetAgent,
                ref payload,
                ..
            }) if payload.get("agent_id") == Some(&json!(ID_A))
        ),
        "FIAB-765: `g` après collage de filtre doit cibler {ID_A}, observé {pasted_cmd:?}"
    );

    // Cas négatif (0 résultat) puis récupération par Backspace.
    ui.clear_search();
    ui.search("introuvable");
    ui.key(KeyCode::Char('g'));
    assert!(
        ui.rx.try_recv().is_err(),
        "aucune requête ne doit être émise sans agent visible"
    );
    ui.clear_search();
    ui.key(KeyCode::Char('g'));
    assert!(
        matches!(
            ui.rx.try_recv().ok(),
            Some(BackendCommand::Query {
                operation: Op::GetAgent,
                ref payload,
                ..
            }) if payload.get("agent_id") == Some(&json!(ID_A))
        ),
        "après effacement du filtre, la sélection recalée reste exploitable"
    );
}

/// `FIAB-766` (plan 07) + composition `FIAB-765 + FIAB-766`: replier la racine masque tous ses
/// descendants transitifs (enfant et petit-enfant), préserve la recherche explicite et le dépliage,
/// borne la remontée en présence de cycle et recalcule la sélection au retour du filtre.
#[test]
fn fiab_766_agents_collapse_hides_transitive_descendants_and_composes_with_filter() {
    let mut ui = TuiHarness::new(Space::Agents);
    ui.load_agent_hierarchy(false);
    let initial = ui.screen(120, 28);
    assert!(initial.contains("3 visibles"), "état initial:\n{initial}");

    // Repli de la racine ID_A : enfant ID_B et petit-enfant ID_C doivent disparaître.
    ui.key(KeyCode::Enter);
    let collapsed = ui.screen(120, 28);
    assert!(
        collapsed.contains("1 visibles") || collapsed.contains("1 visible)"),
        "FIAB-766: après repli de la racine, aucun petit-enfant orphelin ne doit rester visible:\n{collapsed}"
    );

    // Composition FIAB-765 + FIAB-766 (1) : recherche explicite dans une branche repliée trouve ID_C.
    ui.search("dormant");
    ui.key(KeyCode::Char('g'));
    assert!(
        matches!(
            ui.rx.try_recv().ok(),
            Some(BackendCommand::Query {
                operation: Op::GetAgent,
                ref payload,
                ..
            }) if payload.get("agent_id") == Some(&json!(ID_C))
        ),
        "FIAB-765+766: la recherche explicite doit retrouver le petit-enfant même racine repliée"
    );

    // Composition FIAB-765 + FIAB-766 (2) : effacer la recherche remet le repli transitif et recale.
    ui.clear_search();
    let after_clear = ui.screen(120, 28);
    assert!(
        after_clear.contains("1 visibles") || after_clear.contains("1 visible)"),
        "FIAB-765+766: l'effacement du filtre doit restaurer le repli transitif:\n{after_clear}"
    );
    ui.key(KeyCode::Char('g'));
    assert!(
        matches!(
            ui.rx.try_recv().ok(),
            Some(BackendCommand::Query {
                operation: Op::GetAgent,
                ref payload,
                ..
            }) if payload.get("agent_id") == Some(&json!(ID_A))
        ),
        "FIAB-765+766: après effacement du filtre, la sélection recalée vise la racine {ID_A}"
    );

    // Dépliage : les 3 agents réapparaissent.
    ui.key(KeyCode::Enter);
    assert!(ui.screen(120, 28).contains("3 visibles"));

    // Composition FIAB-765 + FIAB-766 (3) : avec une racine sœur ID_X, sélection à l'indice 2 sous
    // filtre puis effacement du filtre alors que ID_A est repliée -> clamp sur [ID_A, ID_X] => ID_X.
    let mut comp = TuiHarness::new(Space::Agents);
    comp.load_agent_hierarchy(true);
    comp.key(KeyCode::Enter); // replie ID_A -> visibles sans filtre = [ID_A, ID_X] (len 2)
    comp.search("n"); // matche ID_A (n_plus2), ID_B (n_plus1), ID_C (n), ID_X (n_plus2)
    comp.key(KeyCode::End); // selected_agent = 3
    assert!(comp.state.spaces.agents.selected_agent >= 2);
    comp.clear_search(); // visibles retombent à 2 ([ID_A, ID_X]) -> selected_agent clampé à 1 (ID_X)
    assert_eq!(comp.state.spaces.agents.selected_agent, 1);
    comp.key(KeyCode::Char('g'));
    assert!(
        matches!(
            comp.rx.try_recv().ok(),
            Some(BackendCommand::Query {
                operation: Op::GetAgent,
                ref payload,
                ..
            }) if payload.get("agent_id") == Some(&json!(ID_X))
        ),
        "FIAB-765+766: sélection hors bornes après retour sur arbre replié doit être clampée sur {ID_X}"
    );

    // Cas bord : cycle parent-enfant borné sans boucle infinie.
    let mut cyclic = TuiHarness::new(Space::Agents);
    cyclic.send(
        Op::ListAgents,
        json!({
            "items": [
                { "agent_id": ID_A, "level": "n_plus2", "organization_parent_id": ID_B, "state": "active" },
                { "agent_id": ID_B, "level": "n_plus1", "organization_parent_id": ID_A, "state": "eligible" }
            ]
        }),
    );
    cyclic.key(KeyCode::Enter);
    let _ = cyclic.screen(120, 28);
}

/// `FIAB-767` (plan 08): la touche `r` dans la sous-vue `Automations` transmet le champ `query`
/// élagué lorsque `filter_query` est non vide, l'omet sinon, et conserve `ListGuidedTemplates`.
#[test]
fn fiab_767_automations_manual_refresh_forwards_trimmed_filter_query() {
    let mut ui = TuiHarness::new(Space::Workflows);
    ui.state.spaces.workflows_view = WorkflowsSubView::Automations;

    // Cas nominal : /montants + Entrée + r -> SearchAutomations { query: Some("montants") }.
    ui.search("montants");
    ui.key(KeyCode::Char('r'));
    let BackendCommand::Query {
        operation, payload, ..
    } = ui.rx.try_recv().expect("SearchAutomations query")
    else {
        panic!("expected Query");
    };
    assert_eq!(operation, Op::SearchAutomations);
    let decoded: SearchAutomationsQuery =
        serde_json::from_value(Value::Object(payload)).expect("valid SearchAutomationsQuery");
    assert_eq!(
        decoded.query.as_deref(),
        Some("montants"),
        "FIAB-767: le texte saisi doit être transmis dans SearchAutomations.query"
    );
    let second = ui.rx.try_recv().expect("ListGuidedTemplates query");
    assert!(matches!(
        second,
        BackendCommand::Query {
            operation: Op::ListGuidedTemplates,
            ..
        }
    ));

    // Cas bord : espaces autour du terme -> trim avant envoi.
    ui.clear_search();
    ui.search("  factures  ");
    ui.key(KeyCode::Char('r'));
    let BackendCommand::Query {
        operation, payload, ..
    } = ui.rx.try_recv().expect("trimmed SearchAutomations query")
    else {
        panic!("expected Query");
    };
    assert_eq!(operation, Op::SearchAutomations);
    let decoded_trimmed: SearchAutomationsQuery =
        serde_json::from_value(Value::Object(payload)).expect("valid trimmed query");
    assert_eq!(decoded_trimmed.query.as_deref(), Some("factures"));
    let _ = ui.rx.try_recv();

    // Cas négatif : filtre vide ou uniquement espaces -> catalogue complet sans champ `query`.
    ui.clear_search();
    ui.search("   ");
    ui.key(KeyCode::Char('r'));
    let BackendCommand::Query {
        operation, payload, ..
    } = ui.rx.try_recv().expect("full catalog SearchAutomations")
    else {
        panic!("expected Query");
    };
    assert_eq!(operation, Op::SearchAutomations);
    assert!(
        payload.get("query").is_none(),
        "un filtre vide/blanc ne doit pas émettre `query`: {payload:?}"
    );
    let _ = ui.rx.try_recv();
}

/// `FIAB-768` (plan 10): dans le détail de run Workflows, les en-têtes trop larges (mission,
/// version, dernière observation) sont bornés à la largeur du panneau afin que la dernière durée
/// reste visible après `Fin` même à `80x24` et en mode ASCII.
#[test]
fn fiab_768_workflow_run_detail_fits_wide_headers_so_last_duration_visible_at_80_cols() {
    let long_version = "exemple.calculs-rapprochement-detaille-version-longue@1";
    let mut ui = TuiHarness::open_workflow_detail(long_version);
    let steps: Vec<Value> = (0..27)
        .map(|i| {
            json!({
                "step_id": format!("stage-{i}"),
                "definition_node_id": "montant",
                "state": "succeeded",
                "duration_ms": if i == 26 { 87_654_321 } else { i }
            })
        })
        .collect();
    ui.send(
        Op::GetRun,
        json!({
            "run_id": ID_A,
            "state": "succeeded",
            "mission_id": ID_B,
            "last_observation": "Observation très longue dépassant largement quatre-vingts colonnes afin de vérifier qu'aucun repli implicite ne masque la dernière durée",
            "steps": steps
        }),
    );

    ui.key(KeyCode::End);
    for (width, ascii) in [(150, false), (80, false), (80, true)] {
        ui.state.capabilities.ascii_only = ascii;
        let view = ui.screen(width, 24);
        assert!(
            view.contains("87654321 ms"),
            "FIAB-768: la dernière durée doit rester visible à {width}x24 (ascii={ascii}):\n{view}"
        );
    }

    // Cas bord complémentaire : une dernière observation très longue via SearchEvents est aussi
    // bornée à la largeur du panneau afin de ne pas pousser la dernière ligne hors de l'écran.
    ui.send(
        Op::SearchEvents,
        json!({
            "items": [{
                "aggregate_id": ID_A,
                "sequence": 99,
                "event_type": "ObservationRecorded",
                "payload": {
                    "summary": "Observation très longue dépassant largement quatre-vingts colonnes afin de vérifier qu'aucun repli implicite ne masque la dernière ligne"
                }
            }]
        }),
    );
    ui.key(KeyCode::End);
    for ascii in [false, true] {
        ui.state.capabilities.ascii_only = ascii;
        let view = ui.screen(80, 24);
        assert!(
            view.contains("#99 ObservationRecorded"),
            "FIAB-768: avec une dernière observation longue, la dernière ligne doit rester visible à 80x24 (ascii={ascii}):\n{view}"
        );
    }
}

#[test]
fn workflow_run_keeps_step_coordinates_visible_at_standard_widths() {
    use unleash_protocol::workflow_step::WorkflowStepProjection;

    let step: WorkflowStepProjection = serde_json::from_value(json!({
        "step_id": ID_C, "definition_node_id": "consolidation-des-montants",
        "iteration_id": ID_X, "iteration_vector": [4, 17], "step_attempt": 3,
        "state": "failed", "revision": 29, "duration_ms": 0, "failure_code": "SOURCE_UNAVAILABLE"
    }))
    .unwrap();
    let mut ui = TuiHarness::open_workflow_detail("rapprochement@1");
    ui.send(
        Op::GetRun,
        json!({
            "run_id": ID_A, "mission_id": ID_B, "state": "failed",
            "steps_coverage": {"status":"complete"}, "steps": [step]
        }),
    );
    for (width, height) in [(160, 40), (120, 40), (80, 24)] {
        for key in [KeyCode::Home, KeyCode::End] {
            ui.key(key);
            let screen = ui.screen(width, height);
            for item in [
                ID_C,
                "consolidation-des-montants",
                "tentative 3",
                "rév 29",
                "[4,17]",
                "Durée observée 0 ms",
                "SOURCE_UNAVAILABLE",
            ] {
                assert!(
                    screen.contains(item),
                    "missing {item} at {width}x{height}: {screen}"
                );
            }
        }
    }
}

#[test]
fn workflow_run_keeps_the_outcome_of_a_replay_action_readable() {
    let mut ui = TuiHarness::open_workflow_detail("rapprochement@1");
    ui.send(Op::GetRun, json!({
        "run_id": ID_A, "mission_id": ID_B, "state": "blocked",
        "replay_actions": [{
            "action_id": ID_C, "step_id":ID_X, "replay_worker_id": ID_D,
            "definition_node_id":"consolidation-des-montants",
            "action_type":"demo.data.observe", "state":"outcome_unknown", "fence": 3, "revision": 7
        }]
    }));
    for width in [120, 80] {
        ui.key(KeyCode::End);
        let screen = ui.screen(width, 24);
        assert!(screen.contains(ID_C) && screen.contains("consolidation-des-montants"));
        assert!(
            screen.contains("outcome_unknown"),
            "missing action outcome: {screen}"
        );
        assert!(!screen.contains("Durée observée"));
    }
}

fn workflow_cells(view: &str) -> String {
    view.lines()
        .filter_map(|line| {
            line.strip_prefix('│')
                .and_then(|row| row.strip_suffix('│'))
                .map(str::trim)
        })
        .collect()
}

#[test]
fn workflow_run_pairs_long_nodes_with_their_own_action_and_output() {
    for size in [60_usize, 80, 128] {
        let prefix = "n".repeat(size - 1);
        let pending = format!("{prefix}p");
        let done = format!("{prefix}d");
        let mut ui = TuiHarness::open_workflow_detail("rapprochement@1");
        ui.send(
            Op::GetRun,
            json!({
                "run_id":ID_A,"mission_id":ID_B,"state":"blocked",
                "replay_actions":[
                  {"action_id":ID_C,"step_id":ID_X,"replay_worker_id":ID_D,
                   "definition_node_id":pending,"action_type":"demo.data.observe",
                   "state":"outcome_unknown","revision":2,"fence":1,"outputs":{"mutation_count":0}},
                  {"action_id":ID_D,"step_id":ID_B,"replay_worker_id":ID_X,
                   "definition_node_id":done,"action_type":"demo.data.observe",
                   "state":"observed_success","revision":2,"fence":1,"outputs":{"mutation_count":0}}
                ]
            }),
        );
        for width in [80, 120, 160] {
            let view = ui.screen(width, 24);
            let text = workflow_cells(&view);
            let before = text.split_once(ID_C).expect("première action visible").1;
            let (unknown, success) = before.split_once(ID_D).expect("seconde action visible");
            assert!(
                unknown.contains("outcome_unknown"),
                "état incertain perdu, nœud de {size} à {width} colonnes\n{view}"
            );
            assert!(unknown.contains(&pending) && !unknown.contains(&done));
            assert!(!unknown.contains("Mutations observées"));
            assert!(success.contains(&done) && !success.contains(&pending));
            assert!(success.contains("observed_success"));
            assert_eq!(success.matches("Mutations observées : 0").count(), 1);
            assert_eq!(text.matches("Mutations observées").count(), 1);
            if size == 128 && width == 80 {
                println!("Actions, 80×24\n{view}");
            }
        }
    }
}

#[test]
fn workflow_run_keeps_long_step_coordinates_and_result_in_the_same_block() {
    use unleash_protocol::workflow_step::WorkflowStepProjection;
    for size in [60_usize, 80, 128] {
        let name = format!("{}z", "n".repeat(size - 1));
        let step: WorkflowStepProjection = serde_json::from_value(json!({
            "step_id":ID_C,"definition_node_id":name,"step_attempt":12,
            "iteration_id":ID_D,"iteration_vector":[4,17,999999],"revision":913,
            "state":"failed","duration_ms":0,"failure_code":"SOURCE_UNAVAILABLE"
        }))
        .unwrap();
        let mut ui = TuiHarness::open_workflow_detail("rapprochement@1");
        ui.send(
            Op::GetRun,
            json!({"run_id":ID_A,"mission_id":ID_B,"state":"failed",
           "steps_coverage":{"status":"complete"},"steps":[step]}),
        );
        for width in [80, 120] {
            let view = ui.screen(width, 24);
            let text = workflow_cells(&view);
            for expected in [
                ID_C,
                name.as_str(),
                "failed",
                "tentative 12",
                "rév 913",
                "[4,17,999999]",
                "Durée observée 0 ms",
                "SOURCE_UNAVAILABLE",
            ] {
                assert!(
                    text.contains(expected),
                    "lecture incomplète {expected} à {width} colonnes\n{view}"
                );
            }
            if size == 128 && width == 80 {
                println!("Étape, 80×24\n{view}");
            }
        }
    }
}

/// `FIAB-769` (plan 12): une lecture complète `GetGuidedSetupDraft` omettant `budget_micros`
/// réinitialise le plafond local à `None` au lieu de conserver l'ancien plafond, sans écraser
/// des modifications locales non sauvegardées (`dirty`).
#[test]
fn fiab_769_guided_draft_full_read_clears_removed_budget_when_key_omitted() {
    let mut ui = TuiHarness::new(Space::Overview);
    for (rev, amount) in [
        (1u64, Some(12_500_000u64)),
        (2, Some(0)),
        (3, Some(34_000_000)),
        (4, None),
    ] {
        ui.load_guided_draft(amount, &["OK"], &["prix.csv"], rev);
        let got = ui
            .state
            .spaces
            .overview_meta
            .guided_draft
            .as_ref()
            .expect("draft projected");
        assert_eq!(got.expected_revision.as_u64(), rev);
        assert_eq!(
            got.budget_micros, amount,
            "FIAB-769: rev {rev} doit projeter budget_micros={amount:?}, observé {:?}",
            got.budget_micros
        );
    }

    // Réponse avec null explicite réinitialise également à None.
    ui.load_guided_draft(Some(500), &["OK"], &["prix.csv"], 5);
    ui.send(
        Op::GetGuidedSetupDraft,
        json!({
            "draft_id": ID_A,
            "name": "Transport",
            "goal": "Vérifier le cumul",
            "model_policy": "forbidden",
            "template_version_id": "template.reconcile-csv@1",
            "project_id": ID_D,
            "completion_criteria": ["OK"],
            "sources": ["prix.csv"],
            "budget_micros": null,
            "revision": 6,
            "state": "draft"
        }),
    );
    assert_eq!(
        ui.state
            .spaces
            .overview_meta
            .guided_draft
            .as_ref()
            .expect("draft rev 6")
            .budget_micros,
        None
    );

    // Cas négatif : si le brouillon local est dirty, une lecture serveur sans budget est placée
    // dans `server_draft_conflict` (avec `budget_micros = None`) sans écraser l'édition locale.
    ui.load_guided_draft(Some(999), &["OK"], &["prix.csv"], 7);
    ui.state
        .spaces
        .overview_meta
        .guided_draft
        .as_mut()
        .expect("draft rev 7")
        .mark_edited_cas(
            "Transport",
            "Objectif local",
            vec![String::from("OK")],
            vec![String::from("prix.csv")],
            None,
            "forbidden",
            None,
            Some(777),
            Vec::new(),
        );
    ui.load_guided_draft(None, &["OK"], &["prix.csv"], 8);
    let local = ui
        .state
        .spaces
        .overview_meta
        .guided_draft
        .as_ref()
        .expect("local dirty draft preserved");
    assert_eq!(local.budget_micros, Some(777));
    let conflict = ui
        .state
        .spaces
        .overview_meta
        .server_draft_conflict
        .as_ref()
        .expect("server conflict snapshot captured");
    assert_eq!(
        conflict.budget_micros, None,
        "FIAB-769: le cliché serveur en conflit doit refléter le budget retiré"
    );
}

fn observed_csv_screen(summary: Value, width: u16) -> String {
    let mut ui = TuiHarness::open_workflow_detail("rapprochement@1");
    ui.send(
        Op::GetRun,
        json!({
            "run_id": ID_A, "mission_id": ID_B, "state": "succeeded",
            "replay_actions": [{
                "action_id": ID_C, "step_id": ID_X, "replay_worker_id": ID_D,
                "definition_node_id": "compare", "action_type": "demo.data.reconcile",
                "state": "observed_success", "revision": 2, "fence": 1,
                "outputs": {
                    "report_complete": true, "all_matched": false, "mutation_count": 0,
                    "summary": summary
                }
            }]
        }),
    );
    ui.screen(width, 48)
}

fn csv_summary() -> Value {
    // ReconciliationSummary serializes exact signed i128 totals as decimal strings.
    json!({
        "amount_totals": [
            {
                "column": "net",
                "delta_minor": "-7",
                "left_total_minor": "9007199254740993",
                "right_total_minor": "9007199254741000"
            },
            {
                "column": "taxe",
                "delta_minor": "0",
                "left_total_minor": "-22",
                "right_total_minor": "-22"
            }
        ],
        "duplicate_count": 0,
        "left_row_count": 4,
        "matched_count": 2,
        "mismatch_count": 1,
        "missing_left_count": 0,
        "missing_right_count": 1,
        "right_row_count": 3
    })
}

#[test]
fn workflow_run_csv_renders_flat_reconciliation_counts() {
    for width in [120, 80] {
        let view = observed_csv_screen(csv_summary(), width);
        for expected in [
            "Lignes à gauche : 4",
            "Lignes à droite : 3",
            "Lignes concordantes : 2",
            "Absentes à gauche : 0",
            "Absentes à droite : 1",
            "Écarts de colonnes ou de montants : 1",
            "Groupes de clés en doublon : 0",
        ] {
            assert!(
                view.contains(expected),
                "compteur absent {expected} à {width} colonnes\n{view}"
            );
        }
    }
}

#[test]
fn workflow_run_csv_preserves_exact_minor_units_per_column() {
    let view = observed_csv_screen(csv_summary(), 80);
    for expected in [
        "net · Total à gauche : 9007199254740993",
        "net · Total à droite : 9007199254741000",
        "net · Écart observé : -7",
        "taxe · Total à gauche : -22",
        "taxe · Total à droite : -22",
        "taxe · Écart observé : 0",
    ] {
        assert!(view.contains(expected), "total absent {expected}\n{view}");
    }
    assert!(!view.contains("montants exacts : ["));
}

#[test]
fn workflow_run_csv_keeps_prior_maps_without_inventing_missing_counts() {
    let view = observed_csv_screen(
        json!({
            "counts":{"matched":7}, "amount_totals":{"left":"-9007199254740993"}
        }),
        80,
    );
    assert!(view.contains("décomptes · matched : 7"));
    assert!(view.contains("montants exacts · left : -9007199254740993"));
    assert!(!view.contains("Lignes à gauche"));
}

#[test]
fn workflow_run_csv_keeps_exact_values_below_long_column_names() {
    for size in 45_usize..=128 {
        let prefix = "q".repeat(size - 1);
        let first = format!("{prefix}a");
        let second = format!("{prefix}b");
        let mut summary = csv_summary();
        summary["amount_totals"][0]["column"] = json!(first);
        summary["amount_totals"][1]["column"] = json!(second);
        for width in [80, 120] {
            let view = observed_csv_screen(summary.clone(), width);
            assert!(
                view.contains("9007199254740993"),
                "montant gauche perdu pour {size} caractères à {width} colonnes\n{view}"
            );
            let text: String = view
                .lines()
                .filter_map(|line| {
                    line.strip_prefix('│')
                        .and_then(|row| row.strip_suffix('│'))
                        .map(str::trim)
                })
                .collect();
            let after_first = text.split_once(&first).expect("premier nom entier").1;
            let (left, right) = after_first.split_once(&second).expect("second nom entier");
            assert!(left.contains("Total à gauche : 9007199254740993"));
            assert!(left.contains("Total à droite : 9007199254741000"));
            assert!(left.contains("Écart observé : -7"));
            assert!(right.contains("Total à gauche : -22"));
            assert!(right.contains("Total à droite : -22"));
            assert!(right.contains("Écart observé : 0"));
            assert!(!right.contains("9007199254740993"));
            assert!(!left.contains("Écart observé : 0"));
            if size == 128 && width == 80 {
                println!("Colonnes distinctes, 80×48\n{view}");
            }
        }
    }
}

#[test]
fn workflow_run_csv_keeps_signed_totals_after_scrolling_to_the_last_column() {
    let name = "e\u{301}".repeat(128);
    let mut ui = TuiHarness::open_workflow_detail("rapprochement@1");
    let mut summary = csv_summary();
    summary["amount_totals"][0] = json!({
        "column":"taxe","left_total_minor":"-22",
        "right_total_minor":"-22","delta_minor":"0"
    });
    summary["amount_totals"][1] = json!({
        "column":name,"left_total_minor":"9007199254740993",
        "right_total_minor":"9007199254741000","delta_minor":"-7"
    });
    ui.send(Op::GetRun,json!({
        "run_id":ID_A,"mission_id":ID_B,"state":"succeeded",
        "replay_actions":[{
           "action_id":ID_C,"action_type":"demo.data.reconcile","definition_node_id":"compare",
           "step_id":ID_X,"replay_worker_id":ID_D,"revision":2,"fence":1,"state":"observed_success",
           "outputs":{"report_complete":true,"all_matched":false,"mutation_count":0,"summary":summary}
        }]
    }));
    for width in [80, 120] {
        ui.key(KeyCode::Home);
        let beginning = ui.screen(width, 24);
        assert!(beginning.contains("Lignes à gauche : 4"));
        ui.key(KeyCode::End);
        let end = ui.screen(width, 24);
        assert!(
            end.contains("Total à gauche : 9007199254740993"),
            "fin du rapport tronquée\n{end}"
        );
        assert_eq!(end.matches("9007199254740993").count(), 1);
        assert!(end.contains("Total à droite : 9007199254741000"));
        assert!(end.contains("Écart observé : -7"));
        if width == 80 {
            println!("Fin du rapport, 80×24\n{end}");
        }
        ui.key(KeyCode::Home);
        assert_eq!(beginning, ui.screen(width, 24));
    }
}
