// SPDX-License-Identifier: Apache-2.0
//! Tests de régression dédiés Mandat M202 (`185-R2`, `FIAB-586` à `FIAB-600`) pour `unleash-tui`.
//!
//! Chaque test vérifie individuellement un constat `FIAB-xxx` (cas nominal, cas négatif et bords).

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
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::widgets::Block;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use unleash_domain::{AuthorityGeneration, ProjectId, Revision};
use unleash_protocol::dto::{
    CompareReportsQuery, ImportAutomationDataPayload, ListReportsQuery, ListReportsResponse,
    RepairAutomationPayload, ReportSnapshotProjection, SearchEventsResponse,
};
use unleash_protocol::{ErrorCode, IpcError, OperationName as Op, RetryClass};
use unleash_tui::{
    BackendCommand, BackendUpdate, CsvModalAction, CsvRepairModalState, Space,
    TerminalCapabilities, TuiEditor, TuiState, apply_backend_update, handle_terminal_event,
    parse_rfc4180_csv, render_once,
};

type Tx = mpsc::Sender<BackendCommand>;

const REP_A: &str = "11111111-1111-4111-8111-111111111111";
const REP_B: &str = "22222222-2222-4222-8222-222222222222";
const REP_C: &str = "33333333-3333-4333-8333-333333333333";
const REP_D: &str = "44444444-4444-4444-8444-444444444444";

fn base_state() -> TuiState {
    let mut s = TuiState::new(TerminalCapabilities {
        no_color: false,
        ascii_only: false,
        enable_mouse: false,
        linear_reader_mode: false,
    });
    s.active_space = Space::Reports;
    apply_backend_update(&mut s, BackendUpdate::Connected { cursor: None });
    apply_backend_update(
        &mut s,
        BackendUpdate::Lineage {
            authority_generation: AuthorityGeneration::from_u128(42),
        },
    );
    s.spaces.overview.selected_project = Some(ProjectId::from_u128(23));
    s
}

fn send_update(s: &mut TuiState, op: Op, data: Value) {
    let project_id = s.spaces.overview.selected_project;
    apply_backend_update(
        s,
        BackendUpdate::QueryAnswered {
            operation: op,
            project_id,
            result: data,
            watermark: None,
        },
    );
}

fn press(s: &mut TuiState, tx: &Tx, code: KeyCode) {
    handle_terminal_event(
        s,
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
        Some(tx),
    );
}

fn press_ctrl(s: &mut TuiState, tx: &Tx, ch: char) {
    handle_terminal_event(
        s,
        Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)),
        Some(tx),
    );
}

fn trigger_palette(s: &mut TuiState, tx: &Tx, op: Op) {
    press_ctrl(s, tx, 'p');
    for ch in op.as_str().chars() {
        press(s, tx, KeyCode::Char(ch));
    }
    press(s, tx, KeyCode::Enter);
}

fn render_screen(s: &mut TuiState, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).expect("test backend");
    render_once(&mut term, s).expect("render_once");
    let buf = term.backend().buffer();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn reports_fixture(ids: &[&str], next_cursor: Option<&str>) -> Value {
    let items: Vec<Value> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            json!({
                "report_id": id,
                "title": format!("Dossier-{i}"),
                "scope": "automation",
                "status": "complete",
                "verdict": "ok",
                "format": "json",
                "revision": 1,
                "created_at_ms": 2000 - i
            })
        })
        .collect();
    let mut data = json!({ "items": items });
    if let Some(cur) = next_cursor {
        data["next_cursor"] = json!(cur);
    }
    serde_json::from_value::<ListReportsResponse>(data.clone()).expect("valid ListReportsResponse");
    data
}

fn snapshot_fixture(id: &str, row_count: usize) -> Value {
    let rows: Vec<Value> = (1..=row_count)
        .map(|i| {
            json!({
                "key": format!("Facture-{i:02}"),
                "verdict": if i == row_count { "ObservedFailure" } else { "ObservedSuccess" }
            })
        })
        .collect();
    let v = json!({
        "report_id": id,
        "subject_kind": "automation",
        "subject_id": "dossier",
        "scope": "automation",
        "title": "Dossier",
        "status": "complete",
        "schema_version": 1,
        "boundary": "current_transactional_snapshot",
        "as_of_stream_id": REP_C,
        "as_of_sequence": 10,
        "access_policy_revision": 1,
        "format": "json",
        "sections": {},
        "rows": rows,
        "missing_sources": [],
        "content_hash": format!("sha256:{}", "1".repeat(64)),
        "created_by_principal_id": "local",
        "command_receipt_id": REP_C,
        "revision": 1,
        "created_at_ms": 2000
    });
    serde_json::from_value::<ReportSnapshotProjection>(v.clone())
        .expect("valid ReportSnapshotProjection");
    v
}

fn search_event(id: &str, seq: u64, cost: Option<&str>) -> Value {
    let mut payload = json!({ "summary": format!("Dossier-{seq}") });
    if let Some(c) = cost {
        payload["cost_summary"] = json!(c);
    }
    json!({
        "event_id": id,
        "stream_id": REP_C,
        "sequence": seq,
        "event_type": "RunStarted",
        "schema_version": 1,
        "occurred_at": "2026-12-01T10:00:00Z",
        "recorded_at": "2026-12-01T10:00:00Z",
        "project_id": ProjectId::from_u128(23),
        "aggregate_id": id,
        "aggregate_revision": 1,
        "actor_ref": "local",
        "correlation_id": REP_C,
        "causation": { "kind": "external", "id": "source" },
        "command_id": null,
        "payload_hash": format!("sha256:{}", "1".repeat(64)),
        "payload": payload,
        "sensitivity": "project"
    })
}

/// `FIAB-586` (plan-01): le raccourci `p` sur `Reports` ouvre le formulaire `RepairAutomation`
/// avec `source_report_id` pré-rempli, `source_automation_version_id` obligatoire et éditable,
/// un UUID de brouillon neuf, `Revision::INITIAL`, et confirmation uniquement après saisie.
#[test]
fn fiab_586_reports_repair_shortcut_opens_form_with_required_source_version_and_initial_rev() {
    let (tx, mut rx) = mpsc::channel(16);
    let mut s = base_state();

    // Sans rapport sélectionné : `p` refuse proprement sans ouvrir de formulaire ni émettre.
    press(&mut s, &tx, KeyCode::Char('p'));
    assert!(s.command_drawer.is_none());
    assert!(s.spaces.reports.pending_confirm.is_none());
    assert!(rx.try_recv().is_err());

    send_update(
        &mut s,
        Op::ListReports,
        reports_fixture(&[REP_A, REP_B], None),
    );

    // Appui sur `p` : ouvre le formulaire RepairAutomation sans confirmation immédiate.
    press(&mut s, &tx, KeyCode::Char('p'));
    assert!(
        s.spaces.reports.pending_confirm.is_none(),
        "FIAB-586: `p` ne doit pas ouvrir directement une confirmation sans saisie de version"
    );
    let drawer = s
        .command_drawer
        .as_ref()
        .expect("FIAB-586: `p` doit ouvrir le tiroir RepairAutomation");
    assert_eq!(drawer.target_operation(), Some(Op::RepairAutomation));
    assert_eq!(drawer.expected_revision, Revision::INITIAL);
    assert_ne!(drawer.aggregate_id.to_string(), REP_A);
    assert!(!drawer.aggregate_id.is_nil());
    assert!(drawer.pending_confirm.is_none());

    let src_ver = drawer
        .fields
        .iter()
        .find(|f| f.key == "source_automation_version_id")
        .expect("champ source_automation_version_id requis");
    assert!(
        src_ver.required,
        "source_automation_version_id doit être obligatoire"
    );
    assert!(
        src_ver.value.trim().is_empty(),
        "version source saisie par l'opérateur"
    );

    let src_rep = drawer
        .fields
        .iter()
        .find(|f| f.key == "source_report_id")
        .expect("champ source_report_id pré-rempli");
    assert_eq!(src_rep.value, REP_A);

    // Cas négatif 1 : `y` direct ou `Ctrl+S` avec version vide n'émet rien et n'ouvre aucune confirmation.
    press(&mut s, &tx, KeyCode::Char('y'));
    assert!(rx.try_recv().is_err());
    press_ctrl(&mut s, &tx, 's');
    assert!(rx.try_recv().is_err());
    assert!(
        s.command_drawer
            .as_ref()
            .and_then(|d| d.validation_error.as_ref())
            .is_some(),
        "soumission sans version source doit être bloquée en validation locale"
    );
    assert!(
        s.command_drawer
            .as_ref()
            .and_then(|d| d.pending_confirm.as_ref())
            .is_none()
    );

    // Cas négatif 2 : annulation par Esc ferme le formulaire sans rien envoyer.
    press(&mut s, &tx, KeyCode::Esc);
    assert!(s.command_drawer.is_none());
    assert!(rx.try_recv().is_err());

    // Cas nominal : `p` -> saisie de `source_automation_version_id` -> `Ctrl+S` -> annulation `n` -> `Ctrl+S` -> `y`.
    press(&mut s, &tx, KeyCode::Char('p'));
    press(&mut s, &tx, KeyCode::Enter);
    for ch in "auto.factures@3".chars() {
        press(&mut s, &tx, KeyCode::Char(ch));
    }
    press(&mut s, &tx, KeyCode::Enter);
    press_ctrl(&mut s, &tx, 's');
    assert!(
        s.command_drawer
            .as_ref()
            .and_then(|d| d.pending_confirm.as_ref())
            .is_some(),
        "confirmation requise après saisie valide"
    );
    assert!(rx.try_recv().is_err());

    // Annulation de confirmation (`n`) : rien n'est émis.
    press(&mut s, &tx, KeyCode::Char('n'));
    assert!(rx.try_recv().is_err());

    // Confirmation effective (`Ctrl+S` puis `y`) : un unique envoi conforme.
    press_ctrl(&mut s, &tx, 's');
    press(&mut s, &tx, KeyCode::Char('y'));
    let BackendCommand::SendCommand { envelope } = rx.try_recv().expect("commande émise") else {
        panic!("expected SendCommand");
    };
    assert_eq!(envelope.command_type, "RepairAutomation");
    assert_eq!(envelope.expected_revision, Revision::INITIAL);
    assert_ne!(envelope.aggregate_id.to_string(), REP_A);
    assert!(!envelope.aggregate_id.is_nil());
    let payload: RepairAutomationPayload = serde_json::from_value(Value::Object(envelope.payload))
        .expect("valid RepairAutomationPayload");
    assert_eq!(
        payload.source_automation_version_id.as_deref(),
        Some("auto.factures@3")
    );
    assert_eq!(payload.source_report_id.as_deref(), Some(REP_A));

    // Envoi unique tant que le reçu est en attente.
    press_ctrl(&mut s, &tx, 's');
    press(&mut s, &tx, KeyCode::Char('y'));
    assert!(
        rx.try_recv().is_err(),
        "aucun doublon tant que le reçu est attendu"
    );
}

/// `FIAB-587` (plan-02): `CompareReports` choisit toujours un rapport pair distinct et bloque
/// avec un message lisible lorsqu'il y a 0 ou 1 rapport disponible (couvre 0, 1, 2 et 3 rapports).
#[test]
fn fiab_587_compare_reports_picks_distinct_peer_and_blocks_under_two_reports() {
    let (tx, mut rx) = mpsc::channel(16);

    // 0 rapport : bloqué sans émission.
    let mut s0 = base_state();
    trigger_palette(&mut s0, &tx, Op::CompareReports);
    assert!(rx.try_recv().is_err(), "0 rapport ne doit rien émettre");

    // 1 rapport : bloqué avec message explicite, aucune auto-comparaison A <> A.
    let mut s1 = base_state();
    send_update(&mut s1, Op::ListReports, reports_fixture(&[REP_A], None));
    trigger_palette(&mut s1, &tx, Op::CompareReports);
    assert!(
        rx.try_recv().is_err(),
        "FIAB-587: 1 seul rapport ne doit jamais émettre A <> A"
    );
    assert!(
        s1.status_line.contains("Deux rapports distincts"),
        "message de blocage attendu, observé: {}",
        s1.status_line
    );

    // 2 rapports [A, B] : sélection 0 -> A <> B ; sélection 1 -> B <> A.
    let mut s2 = base_state();
    send_update(
        &mut s2,
        Op::ListReports,
        reports_fixture(&[REP_A, REP_B], None),
    );
    for (idx, (exp_left, exp_right)) in [(REP_A, REP_B), (REP_B, REP_A)].into_iter().enumerate() {
        if idx == 1 {
            press(&mut s2, &tx, KeyCode::Down);
        }
        assert_eq!(s2.spaces.reports.selected, idx);
        trigger_palette(&mut s2, &tx, Op::CompareReports);
        let BackendCommand::Query {
            operation, payload, ..
        } = rx.try_recv().expect("CompareReports query")
        else {
            panic!("expected Query");
        };
        assert_eq!(operation, Op::CompareReports);
        let q: CompareReportsQuery =
            serde_json::from_value(Value::Object(payload)).expect("valid CompareReportsQuery");
        assert_eq!(q.left_report_id, exp_left);
        assert_eq!(q.right_report_id, exp_right);
        assert_ne!(q.left_report_id, q.right_report_id);
    }

    // 3 rapports [A, B, C] : chaque sélection émet deux identifiants distincts.
    let mut s3 = base_state();
    send_update(
        &mut s3,
        Op::ListReports,
        reports_fixture(&[REP_A, REP_B, REP_C], None),
    );
    for (idx, expected_left) in [REP_A, REP_B, REP_C].into_iter().enumerate() {
        if idx > 0 {
            press(&mut s3, &tx, KeyCode::Down);
        }
        trigger_palette(&mut s3, &tx, Op::CompareReports);
        let BackendCommand::Query { payload, .. } = rx.try_recv().expect("CompareReports 3") else {
            panic!("expected Query");
        };
        let q: CompareReportsQuery =
            serde_json::from_value(Value::Object(payload)).expect("valid CompareReportsQuery");
        assert_eq!(q.left_report_id, expected_left);
        assert_ne!(q.left_report_id, q.right_report_id);
    }
}

/// `FIAB-588` (plan-03): changer ou retirer le rapport sélectionné vide `rows` et `evidence_notes`
/// et ignore toute réponse tardive `GetReportSnapshot` d'un autre `report_id`.
#[test]
fn fiab_588_reports_selection_change_clears_stale_detail_and_ignores_late_snapshot() {
    let (tx, mut rx) = mpsc::channel(16);
    let mut s = base_state();
    send_update(
        &mut s,
        Op::ListReports,
        reports_fixture(&[REP_A, REP_B], None),
    );

    trigger_palette(&mut s, &tx, Op::GetReportSnapshot);
    let BackendCommand::Query {
        operation, payload, ..
    } = rx.try_recv().expect("GetReportSnapshot query")
    else {
        panic!("expected Query");
    };
    assert_eq!(operation, Op::GetReportSnapshot);
    assert_eq!(payload["report_id"], REP_A);

    send_update(&mut s, Op::GetReportSnapshot, snapshot_fixture(REP_A, 1));
    send_update(
        &mut s,
        Op::ReadEvidence,
        json!({ "report_id": REP_A, "summary": "Preuve A uniquement" }),
    );
    press(&mut s, &tx, KeyCode::Esc); // fermer inspecteur éventuel
    assert_eq!(s.spaces.reports.rows.len(), 1);
    assert_eq!(s.spaces.reports.evidence_notes.len(), 1);

    // Sélection de B : les détails de A doivent disparaître immédiatement.
    press(&mut s, &tx, KeyCode::Down);
    assert_eq!(s.spaces.reports.selected, 1);
    assert!(
        s.spaces.reports.rows.is_empty(),
        "rows de A doivent être vidées"
    );
    assert!(
        s.spaces.reports.evidence_notes.is_empty(),
        "evidence_notes de A doivent être vidées"
    );
    let view = render_screen(&mut s, 180, 25);
    assert!(view.contains(REP_B));
    assert!(
        !view.contains("Facture-01"),
        "FIAB-588: le résultat de A ne doit pas rester affiché sur B:\n{view}"
    );
    assert!(!view.contains("Preuve A uniquement"));

    // Réponse tardive GetReportSnapshot pour A alors que B est sélectionné -> ignorée !
    send_update(&mut s, Op::GetReportSnapshot, snapshot_fixture(REP_A, 2));
    assert!(
        s.spaces.reports.rows.is_empty(),
        "réponse tardive de A doit être écartée"
    );

    // Réponse valide pour B -> acceptée.
    send_update(&mut s, Op::GetReportSnapshot, snapshot_fixture(REP_B, 2));
    assert_eq!(s.spaces.reports.rows.len(), 2);

    // Disparition de B dans un nouveau ListReports (seul C reste) -> détails de B vidés.
    send_update(&mut s, Op::ListReports, reports_fixture(&[REP_C], None));
    assert_eq!(s.spaces.reports.selected, 0);
    assert!(
        s.spaces.reports.rows.is_empty(),
        "disparition du rapport sélectionné doit vider ses rows"
    );

    // Changement de projet (réponse pour un autre projet) : snapshot étranger ignoré.
    send_update(&mut s, Op::GetReportSnapshot, snapshot_fixture(REP_C, 1));
    assert_eq!(s.spaces.reports.rows.len(), 1);
    apply_backend_update(
        &mut s,
        BackendUpdate::QueryAnswered {
            operation: Op::GetReportSnapshot,
            project_id: Some(ProjectId::from_u128(999)),
            result: snapshot_fixture(REP_C, 5),
            watermark: None,
        },
    );
    assert_eq!(
        s.spaces.reports.rows.len(),
        1,
        "snapshot d'un autre projet ne doit pas écraser le projet courant"
    );
}

/// `FIAB-589` (plan-04): une coupure de page de journal juste avant `\n` ne doit pas insérer de
/// ligne vide fantôme, tout en préservant les vraies lignes vides (`LF LF`) et `CRLF`.
#[test]
fn fiab_589_log_page_split_before_newline_avoids_phantom_blank_and_keeps_real_blanks() {
    let full = "alpha\nbeta\ngamma\n";
    for cut in [3usize, 5, 6] {
        let mut s = base_state();
        s.active_space = Space::Activity;
        let prefix = "a".repeat(65_535 - cut) + "\n";
        let padded = prefix + full;
        let tail = &padded[65_536 - cut..];
        for (raw_start, raw_end) in [(0, cut), (cut, tail.len())] {
            let start = if raw_start == 0 { 0 } else { 65_536 };
            let end = raw_end + 65_536 - cut;
            let frame = json!({
                "terminal_id": REP_A,
                "process_run_uuid": REP_B,
                "text": &padded[start..end],
                "log": {
                    "segments": [{ "start_offset": start, "end_offset": end }],
                    "oldest_available_offset": 0
                }
            });
            send_update(&mut s, Op::ReadTerminalLog, frame);
        }
        let observed = &s.spaces.terminals.log_lines[1..];
        let expected: Vec<&str> = tail.lines().collect();
        assert_eq!(
            observed,
            expected.as_slice(),
            "FIAB-589: coupure cut={cut} ne doit pas altérer les lignes"
        );
    }

    // Vraie ligne vide (LF LF) préservée quelle que soit la position de coupure.
    let with_blank = "alpha\n\nbeta\n";
    let expected_blank: Vec<&str> = with_blank.lines().collect();
    assert_eq!(expected_blank, vec!["alpha", "", "beta"]);
    for split in 1..with_blank.len() {
        let mut s = base_state();
        s.active_space = Space::Activity;
        for (start, end) in [(0, split), (split, with_blank.len())] {
            send_update(
                &mut s,
                Op::ReadTerminalLog,
                json!({
                    "terminal_id": REP_A,
                    "process_run_uuid": REP_B,
                    "text": &with_blank[start..end],
                    "log": {
                        "segments": [{ "start_offset": start, "end_offset": end }],
                        "oldest_available_offset": 0
                    }
                }),
            );
        }
        assert_eq!(
            s.spaces.terminals.log_lines, expected_blank,
            "LF LF doit préserver la vraie ligne vide pour split={split}"
        );
    }

    // CRLF y compris coupure entre \r et \n.
    let crlf = "alpha\r\nbeta\r\n";
    for split in 1..crlf.len() {
        let mut s = base_state();
        s.active_space = Space::Activity;
        for (start, end) in [(0, split), (split, crlf.len())] {
            send_update(
                &mut s,
                Op::ReadTerminalLog,
                json!({
                    "terminal_id": REP_A,
                    "process_run_uuid": REP_B,
                    "text": &crlf[start..end],
                    "log": {
                        "segments": [{ "start_offset": start, "end_offset": end }],
                        "oldest_available_offset": 0
                    }
                }),
            );
        }
        assert_eq!(
            s.spaces.terminals.log_lines,
            vec!["alpha", "beta"],
            "CRLF split={split} ne doit pas créer de ligne fantôme"
        );
    }
}

/// `FIAB-590` (plan-05): l'éditeur fait défiler horizontalement les lignes CJK larges par graphèmes
/// entiers en gardant le curseur et le suffixe visibles sur 80 colonnes et au redimensionnement.
#[test]
fn fiab_590_editor_horizontal_scroll_keeps_wide_cjk_cursor_and_suffix_visible() {
    let mut ed = TuiEditor::new(&format!("{}FIN", "東".repeat(40)));
    ed.move_to_end();
    let expected_cursor = ed.cursor();

    for width in [120u16, 80, 32, 120] {
        let area = Rect::new(0, 0, width, 4);
        let mut buf = Buffer::empty(area);
        ed.render_into(area, &mut buf, Block::default(), true);
        let visible: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
        let cursor_col = (0..width).find(|x| buf[(*x, 0)].modifier.contains(Modifier::REVERSED));
        assert!(
            visible.contains("FIN"),
            "FIAB-590: suffixe FIN doit être visible sur width={width}, ligne=`{visible}`"
        );
        assert!(
            cursor_col.is_some(),
            "FIAB-590: le curseur doit rester visible sur width={width}, ligne=`{visible}`"
        );
        assert_eq!(
            ed.cursor(),
            expected_cursor,
            "le défilement horizontal ne doit pas modifier la position logique du curseur"
        );
    }

    // Curseur positionné sur un graphème large `東` (2 cellules) à la fin de la partie CJK.
    for _ in 0..4 {
        ed.move_left();
    }
    let area = Rect::new(0, 0, 80, 4);
    let mut buf = Buffer::empty(area);
    ed.render_into(area, &mut buf, Block::default(), true);
    let cursor_col = (0..80).find(|x| buf[(*x, 0)].modifier.contains(Modifier::REVERSED));
    assert!(
        cursor_col.is_some(),
        "curseur sur graphème CJK large visible"
    );
}

/// `FIAB-591` (P1, plan-07): l'éditeur CSV préserve un enregistrement mono-colonne vide cité (`""`)
/// sans perte silencieuse ni décalage, avec ou sans LF final et en CRLF.
#[test]
fn fiab_591_csv_editor_preserves_single_column_empty_quoted_row_without_loss() {
    let pid = ProjectId::from_u128(23);
    let source = "nom\r\nAlice\r\n\"\"\r\nZoé\r\n";
    let mut modal =
        CsvRepairModalState::from_csv_str(Some(pid), "dossier.csv", source, None).expect("parse");
    assert_eq!(
        modal.rows,
        vec![
            vec![String::from("Alice")],
            vec![String::new()],
            vec![String::from("Zoé")],
        ],
        "FIAB-591: la ligne vide citée ne doit jamais être supprimée"
    );

    let CsvModalAction::SubmitUpload {
        payload_bytes,
        envelope,
        ..
    } = modal.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE))
    else {
        panic!("SubmitUpload attendu");
    };
    let parsed_payload: ImportAutomationDataPayload =
        serde_json::from_value(Value::Object(envelope.payload)).expect("valid payload");
    assert_eq!(parsed_payload.max_rows, Some(3));

    let rt_text = std::str::from_utf8(&payload_bytes).expect("utf8");
    let (rt_headers, rt_rows) = parse_rfc4180_csv(rt_text).expect("roundtrip parse");
    assert_eq!(rt_headers, vec!["nom"]);
    assert_eq!(rt_rows, modal.rows);

    // Cas bord sans LF final (`""` en fin de fichier) et en-tête seul avec LF final.
    let no_eof_lf =
        CsvRepairModalState::from_csv_str(Some(pid), "no-lf.csv", "nom\nAlice\n\"\"", None)
            .expect("parse without trailing LF");
    assert_eq!(
        no_eof_lf.rows,
        vec![vec![String::from("Alice")], vec![String::new()]]
    );
    let header_only = CsvRepairModalState::from_csv_str(Some(pid), "empty.csv", "nom\n", None)
        .expect("header only");
    assert!(
        header_only.rows.is_empty(),
        "LF final après en-tête ne doit pas créer de ligne fantôme"
    );
}

/// `FIAB-592` (plan-08): la détection du séparateur CSV ignore les virgules dans les en-têtes cités
/// (y compris guillemets doublés et retours à la ligne cités) pour détecter `;` (`csv_semicolon`).
#[test]
fn fiab_592_csv_separator_detection_ignores_commas_inside_quoted_headers() {
    let pid = ProjectId::from_u128(23);
    for (raw, expected_headers, expected_profile) in [
        (
            "nom;secteur\nAlice;FR\n",
            vec!["nom", "secteur"],
            "csv_semicolon",
        ),
        (
            "\"nom, prénom\";secteur\nAlice;FR\n",
            vec!["nom, prénom", "secteur"],
            "csv_semicolon",
        ),
        (
            "\"nom \"\"complet, exact\"\"\";secteur\nAlice;FR\n",
            vec!["nom \"complet, exact\"", "secteur"],
            "csv_semicolon",
        ),
        (
            "\"nom,\nprénom\";secteur\nAlice;FR\n",
            vec!["nom,\nprénom", "secteur"],
            "csv_semicolon",
        ),
        (
            "\"nom; prénom\",secteur\nAlice,FR\n",
            vec!["nom; prénom", "secteur"],
            "rfc4180",
        ),
    ] {
        let modal = CsvRepairModalState::from_csv_str(Some(pid), "dossier.csv", raw, None)
            .unwrap_or_else(|e| panic!("FIAB-592: échec ouverture pour {raw:?}: {e}"));
        assert_eq!(modal.headers, expected_headers, "raw={raw:?}");
        assert_eq!(modal.parser_profile_name(), expected_profile, "raw={raw:?}");
    }

    // Profil explicite en cas ambigu (`a,b;c` avec séparateur ';' imposé).
    let explicit = CsvRepairModalState::from_csv_str_with_separator(
        Some(pid),
        "ambigu.csv",
        "a,b;c\n1,2;3\n",
        ';',
        None,
    )
    .expect("séparateur explicite accepté");
    assert_eq!(explicit.headers, vec!["a,b", "c"]);
    assert_eq!(explicit.parser_profile_name(), "csv_semicolon");
}

/// `FIAB-593` (plan-09): l'inférence numérique CSV compare des mots entiers (`count`, `item_count`)
/// au lieu de sous-chaînes (`country`, `account`, `country_code`, `account_id`).
#[test]
fn fiab_593_csv_numeric_inference_matches_whole_words_not_substrings() {
    let pid = ProjectId::from_u128(23);
    for raw in [
        "pays,compte\nFrance,Paris\n",
        "country,account\nFrance,Paris\n",
        "country_code,account_id\nFR,AC-3\n",
        "discount_label\nPROMO\n",
    ] {
        let mut modal = CsvRepairModalState::from_csv_str(Some(pid), "clients.csv", raw, None)
            .expect("parse valid text CSV");
        assert!(
            modal.issues.is_empty(),
            "FIAB-593: aucune anomalie numérique attendue pour {raw:?}, observé {:?}",
            modal.issues
        );
        let action = modal.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        assert!(
            matches!(action, CsvModalAction::SubmitUpload { .. }),
            "FIAB-593: soumission attendue pour {raw:?}, observé {action:?}"
        );
    }

    // Cas positif : `count` et `item_count` restent bien numériques non négatifs.
    for (raw, label) in [
        ("count\n-1\n", "count"),
        ("item_count\nabc\n", "item_count"),
    ] {
        let mut bad =
            CsvRepairModalState::from_csv_str(Some(pid), "counts.csv", raw, None).expect("parse");
        assert!(
            !bad.issues.is_empty(),
            "colonne entière {label} doit rester contrôlée comme numérique"
        );
        assert!(matches!(
            bad.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE)),
            CsvModalAction::Stay(Some(_))
        ));
    }
}

/// `FIAB-594` (plan-10): l'éditeur CSV détecte les en-têtes dupliqués au chargement (y compris cités)
/// et refuse la soumission avec diagnostic explicite du nom en doublon.
#[test]
fn fiab_594_csv_editor_rejects_duplicate_headers_on_load_and_submission() {
    let pid = ProjectId::from_u128(23);

    for raw in ["nom,nom\nAlice,Durand\n", "\"nom\",nom\nAlice,Durand\n"] {
        let err = CsvRepairModalState::from_csv_str(Some(pid), "dup.csv", raw, None)
            .expect_err(&format!("FIAB-594: doublon attendu refusé pour {raw:?}"));
        assert!(
            err.to_ascii_lowercase().contains("dupliqu") && err.contains("nom"),
            "diagnostic explicite du doublon attendu, observé: {err}"
        );
    }

    // Casse distincte et faux doublons restent acceptés (aligné sur le moteur).
    for valid_raw in ["Nom,nom\nAlice,Durand\n", "nom,nom_2\nAlice,Durand\n"] {
        let modal = CsvRepairModalState::from_csv_str(Some(pid), "ok.csv", valid_raw, None)
            .unwrap_or_else(|e| panic!("CSV distinct {valid_raw:?} doit être accepté: {e}"));
        assert_eq!(modal.headers.len(), 2);
    }

    // Si des en-têtes sont rendus dupliqués en mémoire avant soumission, l'envoi est aussi bloqué.
    let mut mutated =
        CsvRepairModalState::from_csv_str(Some(pid), "mut.csv", "nom,prenom\nAlice,Durand\n", None)
            .expect("parse");
    mutated.headers[1] = String::from("nom");
    let action = mutated.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
    assert!(
        !matches!(action, CsvModalAction::SubmitUpload { .. }),
        "soumission doit refuser un en-tête dupliqué"
    );
}

#[test]
fn report_linear_follows_the_selected_row_and_keeps_its_report() {
    let (tx, _rx) = mpsc::channel(8);
    let mut s = base_state();
    s.capabilities.linear_reader_mode = true;
    send_update(
        &mut s,
        Op::ListReports,
        reports_fixture(&[REP_A, REP_B], None),
    );
    send_update(&mut s, Op::GetReportSnapshot, snapshot_fixture(REP_A, 45));
    press(&mut s, &tx, KeyCode::Tab);
    press(&mut s, &tx, KeyCode::End);
    assert_eq!(s.spaces.reports.selected_row, 44);
    assert_eq!(s.spaces.reports.selected, 0);
    for (width, height) in [(80, 24), (120, 40)] {
        let view = render_screen(&mut s, width, height);
        assert!(
            view.contains("> #45 Facture-45 -> [ObservedFailure]"),
            "sélection en dehors de la lecture linéaire\n{view}"
        );
        assert!(view.contains(REP_A));
        assert!(!view.contains("> #1 Facture-01"));
        println!("Fin de lecture {width}×{height}\n{view}");
    }
    press(&mut s, &tx, KeyCode::Home);
    assert!(render_screen(&mut s, 80, 24).contains("> #1 Facture-01"));
    press(&mut s, &tx, KeyCode::PageDown);
    let selected = s.spaces.reports.selected_row + 1;
    assert!(render_screen(&mut s, 80, 24).contains(&format!("> #{selected} ")));
}

#[test]
fn report_linear_keeps_catalog_selection_and_cost_visible_after_a_long_list() {
    let (tx, _rx) = mpsc::channel(8);
    let mut s = base_state();
    s.capabilities.linear_reader_mode = true;
    let reports: Vec<_> = (1..=35)
        .map(|i| format!("00000000-0000-4000-8000-{i:012}"))
        .collect();
    let mut page = reports_fixture(
        &reports.iter().map(String::as_str).collect::<Vec<_>>(),
        None,
    );
    page["items"][34]["cost_summary"] = json!("219 µUSD settled");
    send_update(&mut s, Op::ListReports, page);
    press(&mut s, &tx, KeyCode::End);
    let view = render_screen(&mut s, 80, 24);
    assert_eq!(s.spaces.reports.selected, 34);
    assert!(
        view.contains(&format!("> {}", reports[34])),
        "dernière sélection absente\n{view}"
    );
    send_update(
        &mut s,
        Op::GetReportSnapshot,
        snapshot_fixture(&reports[34], 45),
    );
    press(&mut s, &tx, KeyCode::Tab);
    press(&mut s, &tx, KeyCode::Tab);
    let detail = render_screen(&mut s, 80, 24);
    assert!(
        detail.contains("219 µUSD settled"),
        "coût de la sélection absent\n{detail}"
    );
    assert!(detail.contains(&reports[34]));
    press(&mut s, &tx, KeyCode::Tab);
    press(&mut s, &tx, KeyCode::Home);
    assert!(render_screen(&mut s, 80, 24).contains(&format!("> {}", reports[0])));
}

/// `FIAB-595` (plan-11): le panneau `RowsAndAssertions` de `Reports` possède sa propre navigation
/// et fenêtre permettant d'atteindre les lignes au-delà de la 20e (`Up`/`Down`/`j`/`k`/`Page`/`End`).
#[test]
fn fiab_595_reports_rows_pane_scrolls_independently_past_row_20() {
    let (tx, _rx) = mpsc::channel(16);
    let mut s = base_state();
    send_update(
        &mut s,
        Op::ListReports,
        reports_fixture(&[REP_A, REP_B], None),
    );
    send_update(&mut s, Op::GetReportSnapshot, snapshot_fixture(REP_A, 25));

    // Basculer sur RowsAndAssertions (`Tab`) et naviguer jusqu'à la dernière ligne (`End`).
    press(&mut s, &tx, KeyCode::Tab);
    press(&mut s, &tx, KeyCode::End);
    assert_eq!(
        s.spaces.reports.selected, 0,
        "naviguer dans RowsAndAssertions ne doit pas déplacer la sélection catalogue"
    );

    // Vérifier en grand terminal (180x48) ET petit terminal (80x24) où la fenêtre est < 25 lignes.
    let wide = render_screen(&mut s, 180, 48);
    assert!(wide.contains("Facture-20"), "wide doit montrer Facture-20");
    assert!(
        wide.contains("Facture-25") && wide.contains("ObservedFailure"),
        "FIAB-595: la ligne 25 en échec doit être visible en 180x48:\n{wide}"
    );
    let narrow = render_screen(&mut s, 80, 24);
    assert!(
        narrow.contains("Facture-25") && narrow.contains("ObservedFailure"),
        "FIAB-595: la ligne 25 en échec doit être visible en 80x24:\n{narrow}"
    );

    // Retour au début (`Home`) puis avancée par `PageDown` et `j`/`k`.
    press(&mut s, &tx, KeyCode::Home);
    let top_narrow = render_screen(&mut s, 80, 24);
    assert!(top_narrow.contains("Facture-01"));
    press(&mut s, &tx, KeyCode::PageDown);
    press(&mut s, &tx, KeyCode::PageDown);
    press(&mut s, &tx, KeyCode::Char('j'));
    press(&mut s, &tx, KeyCode::Char('k'));
    press(&mut s, &tx, KeyCode::End);
    let end_narrow = render_screen(&mut s, 80, 24);
    assert!(end_narrow.contains("Facture-25"));
}

/// `FIAB-596` (plan-12): un rapport `status=complete` sans verdict affiche `complete · verdict inconnu`
/// au lieu de `partial`, et un rapport `partial` avec verdict `ok` affiche distinctement les deux.
#[test]
fn fiab_596_reports_complete_without_verdict_displays_complete_verdict_inconnu() {
    let mut s = base_state();
    let mut data = reports_fixture(&[REP_A, REP_B, REP_C], None);
    // A: complete sans verdict ; B: partial sans verdict ; C: partial avec verdict ok
    data["items"][0].as_object_mut().unwrap().remove("verdict");
    data["items"][0]["status"] = json!("complete");
    data["items"][0]["format"] = json!("markdown");

    data["items"][1].as_object_mut().unwrap().remove("verdict");
    data["items"][1]["status"] = json!("partial");
    data["items"][1]["format"] = json!("markdown");

    data["items"][2]["status"] = json!("partial");
    data["items"][2]["verdict"] = json!("ok");
    serde_json::from_value::<ListReportsResponse>(data.clone()).expect("valid DTO");

    send_update(&mut s, Op::ListReports, data);
    s.capabilities.linear_reader_mode = true;
    let view = render_screen(&mut s, 140, 40);

    assert!(
        view.lines().any(|l| l.contains(REP_A)
            && l.contains("complete · verdict inconnu")
            && !l.contains("partial")),
        "FIAB-596: A doit afficher `complete · verdict inconnu` sans `partial`:\n{view}"
    );
    assert!(
        view.lines()
            .any(|l| l.contains(REP_B) && l.contains("partial · verdict inconnu")),
        "B doit afficher `partial · verdict inconnu`:\n{view}"
    );
    assert!(
        view.lines()
            .any(|l| l.contains(REP_C) && l.contains("partial · ok")),
        "C doit afficher distinctement complétude `partial` et verdict `ok`:\n{view}"
    );

    // Mode `--ascii` : séparateur ASCII `|`, aucune fuite `·`.
    s.capabilities.ascii_only = true;
    let ascii_view = render_screen(&mut s, 140, 40);
    assert!(
        ascii_view
            .lines()
            .any(|l| l.contains(REP_A) && l.contains("complete | verdict inconnu"))
    );
}

#[test]
fn report_snapshot_replaces_catalog_completeness_for_the_same_report() {
    let (tx, _) = mpsc::channel(8);
    let mut state = base_state();
    state.capabilities.linear_reader_mode = true;
    send_update(
        &mut state,
        Op::ListReports,
        reports_fixture(&[REP_A, REP_B], None),
    );
    let mut partial = snapshot_fixture(REP_A, 0);
    partial["status"] = json!("partial");
    partial["missing_sources"] = json!(["source:1 (purged)", "source:2 (unavailable)"]);
    let dto: ReportSnapshotProjection = serde_json::from_value(partial.clone()).unwrap();
    send_update(
        &mut state,
        Op::GetReportSnapshot,
        serde_json::to_value(dto).unwrap(),
    );
    let screen = render_screen(&mut state, 150, 40);
    assert!(
        screen
            .lines()
            .any(|line| line.contains(REP_A) && line.contains("partial")),
        "snapshot status missing: {screen}"
    );
    assert!(screen.contains("Sources manquantes : 2"), "{screen}");
    press(&mut state, &tx, KeyCode::Char('j'));
    send_update(&mut state, Op::GetReportSnapshot, partial);
    let next = render_screen(&mut state, 150, 40);
    assert!(!next.contains("Sources manquantes"), "{next}");
    assert!(
        next.lines()
            .any(|line| line.contains(REP_B) && line.contains("complete"))
    );
    press(&mut state, &tx, KeyCode::Char('k'));
    send_update(
        &mut state,
        Op::GetReportSnapshot,
        snapshot_fixture(REP_A, 1),
    );
    let again = render_screen(&mut state, 150, 40);
    assert!(
        again
            .lines()
            .any(|line| line.contains(REP_A) && line.contains("complete"))
    );
    assert!(!again.contains("Sources manquantes"));
}

#[test]
fn report_catalog_change_invalidates_the_previously_loaded_rows() {
    let mut state = base_state();
    state.capabilities.linear_reader_mode = true;
    let mut catalog = reports_fixture(&[REP_A], None);
    send_update(&mut state, Op::ListReports, catalog.clone());
    send_update(
        &mut state,
        Op::GetReportSnapshot,
        snapshot_fixture(REP_A, 1),
    );
    let before = render_screen(&mut state, 150, 40);
    assert!(before.contains("Facture-01"));
    send_update(&mut state, Op::ListReports, catalog.clone());
    assert!(render_screen(&mut state, 150, 40).contains("Facture-01"));
    catalog["items"][0]["status"] = json!("partial");
    let dto: ListReportsResponse = serde_json::from_value(catalog).unwrap();
    send_update(
        &mut state,
        Op::ListReports,
        serde_json::to_value(dto).unwrap(),
    );
    let partial = render_screen(&mut state, 150, 40);
    assert!(partial.contains("partial · ok"), "{partial}");
    assert!(!partial.contains("Facture-01"), "stale snapshot: {partial}");
    let mut detail = snapshot_fixture(REP_A, 1);
    detail["status"] = json!("partial");
    detail["missing_sources"] = json!(["source:1 (purged)"]);
    let dto: ReportSnapshotProjection = serde_json::from_value(detail).unwrap();
    send_update(
        &mut state,
        Op::GetReportSnapshot,
        serde_json::to_value(dto).unwrap(),
    );
    let loaded = render_screen(&mut state, 150, 40);
    assert!(loaded.contains("Facture-01"));
    assert!(loaded.contains("Sources manquantes : 1"), "{loaded}");
}

/// `FIAB-597` (plan-13): `Activity` réinitialise `cost_summary` et `last_observation` lorsqu'une
/// nouvelle réponse `SearchEvents` remplace les résultats précédents (avec ou sans coût, ou vide).
#[test]
fn fiab_597_activity_resets_cost_summary_and_last_observation_on_new_search() {
    let mut s = base_state();
    s.active_space = Space::Activity;
    s.capabilities.linear_reader_mode = true;

    let first = json!({ "items": [search_event(REP_A, 7, Some("17 EUR"))] });
    serde_json::from_value::<SearchEventsResponse>(first.clone())
        .expect("valid SearchEventsResponse");
    send_update(&mut s, Op::SearchEvents, first);
    assert_eq!(s.spaces.terminals.cost_summary.as_deref(), Some("17 EUR"));
    assert!(s.spaces.terminals.last_observation.is_some());

    // Deuxième recherche sans coût : l'ancien coût "17 EUR" ne doit pas survivre.
    let second = json!({ "items": [search_event(REP_B, 8, None)] });
    serde_json::from_value::<SearchEventsResponse>(second.clone())
        .expect("valid SearchEventsResponse");
    send_update(&mut s, Op::SearchEvents, second);
    assert_eq!(
        s.spaces.terminals.cost_summary, None,
        "FIAB-597: le coût précédent ne doit pas survivre à une nouvelle recherche sans coût"
    );
    assert!(
        s.spaces
            .terminals
            .last_observation
            .as_deref()
            .is_some_and(|obs| obs.contains("Dossier-8"))
    );
    let view_second = render_screen(&mut s, 120, 40);
    assert!(!view_second.contains("17 EUR"));

    // Troisième recherche vide : coût ET dernière observation doivent être remis à None.
    let empty = json!({ "items": [] });
    serde_json::from_value::<SearchEventsResponse>(empty.clone())
        .expect("valid SearchEventsResponse");
    send_update(&mut s, Op::SearchEvents, empty);
    assert!(s.spaces.terminals.timeline_events.is_empty());
    assert_eq!(s.spaces.terminals.cost_summary, None);
    assert_eq!(
        s.spaces.terminals.last_observation, None,
        "FIAB-597: une recherche vide doit réinitialiser last_observation"
    );
}

/// `FIAB-598` (plan-14): le décodage paginé des journaux conserve les octets UTF-8 incomplets
/// (1..=3 octets) entre pages contiguës sans `U+FFFD`, et réinitialise proprement sur rupture/octets invalides.
#[test]
fn fiab_598_paged_log_decodes_split_utf8_across_contiguous_chunks_without_corruption() {
    let tail = "Été 東京 🦀\n".as_bytes();
    // Tous les points de coupure possibles dans la ligne multi-octets (2, 3 et 4 octets).
    for cut in 1..tail.len() {
        let mut s = base_state();
        s.active_space = Space::Activity;
        let mut data = vec![b'a'; 65_535 - cut];
        data.push(b'\n');
        data.extend_from_slice(tail);
        for (start, end) in [(0usize, 65_536usize), (65_536usize, data.len())] {
            let chunk = &data[start..end];
            let frame = json!({
                "terminal_id": REP_A,
                "process_run_uuid": REP_B,
                "text": String::from_utf8_lossy(chunk),
                "log": {
                    "segments": [{
                        "start_offset": start,
                        "end_offset": end,
                        "bytes": chunk
                    }],
                    "oldest_available_offset": 0
                }
            });
            send_update(&mut s, Op::ReadTerminalLog, frame);
        }
        let lines = &s.spaces.terminals.log_lines[1..];
        assert_eq!(
            lines,
            &["Été 東京 🦀"],
            "FIAB-598: coupure cut={cut} ne doit produire aucun U+FFFD"
        );
    }

    // Rupture d'offset (gap) : un octet incomplet avant le gap ne doit pas corrompre la page après gap.
    let mut s_gap = base_state();
    s_gap.active_space = Space::Activity;
    let p1: &[u8] = b"debut \xE6";
    let p2: &[u8] = "apres\n".as_bytes();
    send_update(
        &mut s_gap,
        Op::ReadTerminalLog,
        json!({
            "terminal_id": REP_A,
            "process_run_uuid": REP_B,
            "text": String::from_utf8_lossy(p1),
            "log": {
                "segments": [{ "start_offset": 0, "end_offset": p1.len(), "bytes": p1 }],
                "oldest_available_offset": 0
            }
        }),
    );
    send_update(
        &mut s_gap,
        Op::ReadTerminalLog,
        json!({
            "terminal_id": REP_A,
            "process_run_uuid": REP_B,
            "text": String::from_utf8_lossy(p2),
            "log": {
                "segments": [{ "start_offset": 500, "end_offset": 500 + p2.len(), "bytes": p2 }],
                "oldest_available_offset": 500
            }
        }),
    );
    assert_eq!(
        s_gap.spaces.terminals.log_lines.last().map(String::as_str),
        Some("apres"),
        "sur rupture d'offset, le tampon UTF-8 incomplet doit être réinitialisé"
    );

    // Changement de process_run_uuid sur le même terminal : réinitialise le tampon UTF-8 en cours.
    let mut s_run = base_state();
    s_run.active_space = Space::Activity;
    send_update(
        &mut s_run,
        Op::ReadTerminalLog,
        json!({
            "terminal_id": REP_A,
            "process_run_uuid": REP_B,
            "text": String::from_utf8_lossy(b"ancien \xE6"),
            "log": {
                "segments": [{ "start_offset": 0, "end_offset": 8, "bytes": b"ancien \xE6" }],
                "oldest_available_offset": 0
            }
        }),
    );
    send_update(
        &mut s_run,
        Op::ReadTerminalLog,
        json!({
            "terminal_id": REP_A,
            "process_run_uuid": REP_D,
            "text": "nouveau\n",
            "log": {
                "segments": [{ "start_offset": 0, "end_offset": 8, "bytes": b"nouveau\n" }],
                "oldest_available_offset": 0
            }
        }),
    );
    assert_eq!(s_run.spaces.terminals.log_lines, vec!["nouveau"]);

    // Octet UTF-8 réellement invalide (0xFF) : remplacé proprement sans panique ni blocage.
    let mut s_inv = base_state();
    s_inv.active_space = Space::Activity;
    let inv: &[u8] = b"ok\xFFfin\n";
    send_update(
        &mut s_inv,
        Op::ReadTerminalLog,
        json!({
            "terminal_id": REP_A,
            "process_run_uuid": REP_B,
            "text": String::from_utf8_lossy(inv),
            "log": {
                "segments": [{ "start_offset": 0, "end_offset": inv.len(), "bytes": inv }],
                "oldest_available_offset": 0
            }
        }),
    );
    assert_eq!(s_inv.spaces.terminals.log_lines, vec!["ok\u{FFFD}fin"]);
}

/// `FIAB-599` (plan-15): `log_total` reflète le nombre de lignes affichables en mémoire plutôt
/// que le numéro de séquence de segment durable (`durable_log_seq`), avec libellé explicite.
#[test]
fn fiab_599_log_line_total_reflects_in_memory_lines_not_segment_seq() {
    let mut s = base_state();
    s.active_space = Space::Activity;
    s.capabilities.linear_reader_mode = true;

    let text = "abcdefghij\n";
    let segments: Vec<Value> = text
        .bytes()
        .enumerate()
        .map(|(i, b)| {
            json!({
                "start_offset": i,
                "end_offset": i + 1,
                "bytes": [b],
                "segment_seq": i + 1
            })
        })
        .collect();
    send_update(
        &mut s,
        Op::ReadTerminalLog,
        json!({
            "terminal_id": REP_A,
            "process_run_uuid": REP_B,
            "text": text,
            "durable_log_seq": segments.len(),
            "log": { "segments": segments, "oldest_available_offset": 0 }
        }),
    );
    assert_eq!(
        s.spaces.terminals.log_total, 1,
        "FIAB-599: 11 segments d'1 octet pour 1 ligne doivent donner log_total=1"
    );
    assert_eq!(s.spaces.terminals.log_byte_offset, 11);

    let linear = render_screen(&mut s, 120, 40);
    assert!(
        linear.contains("lignes en mémoire 1, 11 o"),
        "libellé explicite attendu en mode linéaire:\n{linear}"
    );
    s.capabilities.ascii_only = true;
    let linear_ascii = render_screen(&mut s, 120, 40);
    assert!(
        linear_ascii.contains("lignes en memoire 1, 11 o"),
        "libellé ASCII attendu en mode linéaire --ascii:\n{linear_ascii}"
    );
    s.capabilities.ascii_only = false;
    s.capabilities.linear_reader_mode = false;
    let wide = render_screen(&mut s, 180, 40);
    assert!(
        wide.contains("lignes en mémoire 1, 11 o"),
        "libellé explicite attendu en vue large:\n{wide}"
    );
}

/// `FIAB-600` (plan-16): le catalogue `Reports` mémorise `next_cursor` (scopé projet/filtre),
/// signale la suite, n'émet qu'une seule requête `ListReports` paginée (`n` ou `End`+`PageDown`),
/// déduplique par `report_id`, préserve la sélection et gère refus et retour arrière.
#[test]
fn fiab_600_reports_catalog_tracks_next_cursor_loads_once_dedups_and_handles_refusal() {
    let (tx, mut rx) = mpsc::channel(16);
    let mut s = base_state();

    // Chargement page 1 avec next_cursor="2".
    press(&mut s, &tx, KeyCode::Char('r'));
    let BackendCommand::Query {
        operation, payload, ..
    } = rx.try_recv().expect("page 1 ListReports")
    else {
        panic!("expected Query");
    };
    assert_eq!(operation, Op::ListReports);
    assert!(payload.get("opaque_cursor").is_none());

    send_update(
        &mut s,
        Op::ListReports,
        reports_fixture(&[REP_A, REP_B], Some("2")),
    );

    // Le titre signale qu'une suite existe (`+`) au lieu d'un faux `1/2`.
    let view_p1 = render_screen(&mut s, 160, 40);
    assert!(
        view_p1.contains("Rapports (1/2+"),
        "FIAB-600: une suite disponible doit être indiquée dans le titre:\n{view_p1}"
    );

    // Fin + PageDown + n -> UNE SEULE requête ListReports avec opaque_cursor="2".
    press(&mut s, &tx, KeyCode::End);
    assert_eq!(s.spaces.reports.selected, 1);
    press(&mut s, &tx, KeyCode::PageDown);
    press(&mut s, &tx, KeyCode::Char('n'));

    let mut page2_queries = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let BackendCommand::Query {
            operation: Op::ListReports,
            payload,
            ..
        } = cmd
        {
            let parsed: ListReportsQuery =
                serde_json::from_value(Value::Object(payload)).expect("valid ListReportsQuery");
            page2_queries.push(parsed);
        }
    }
    assert_eq!(
        page2_queries.len(),
        1,
        "FIAB-600: une seule requête suivante doit être émise, observé {page2_queries:?}"
    );
    assert_eq!(page2_queries[0].opaque_cursor.as_deref(), Some("2"));

    // Refus de la page 2 : les rapports chargés, la sélection et le curseur restent intacts.
    apply_backend_update(
        &mut s,
        BackendUpdate::QueryRefused {
            operation: Op::ListReports,
            error: IpcError::new(
                ErrorCode::ResourceBusy,
                None,
                "temporairement indisponible",
                RetryClass::AfterRefresh,
            ),
        },
    );
    assert_eq!(s.spaces.reports.reports.len(), 2);
    assert_eq!(s.spaces.reports.selected, 1);

    // Réessai via `n` après refus : ré-émet avec opaque_cursor="2".
    press(&mut s, &tx, KeyCode::Char('n'));
    let BackendCommand::Query {
        operation, payload, ..
    } = rx.try_recv().expect("retry page 2 ListReports")
    else {
        panic!("expected Query");
    };
    assert_eq!(operation, Op::ListReports);
    assert_eq!(payload.get("opaque_cursor"), Some(&json!("2")));

    // Réponse page 2 contenant un doublon de REP_B + nouveau REP_C + REP_D sans curseur suivant.
    send_update(
        &mut s,
        Op::ListReports,
        reports_fixture(&[REP_B, REP_C, REP_D], None),
    );
    let ids: Vec<&str> = s
        .spaces
        .reports
        .reports
        .iter()
        .map(|r| r.report_id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec![REP_A, REP_B, REP_C, REP_D],
        "déduplication par report_id requise lors de l'ajout de page"
    );
    assert_eq!(
        s.spaces.reports.selected, 1,
        "la sélection sur REP_B doit être préservée après chargement de la page suivante"
    );

    // Plus de curseur : `n` n'émet plus aucune requête, et retour arrière `Home` fonctionne.
    press(&mut s, &tx, KeyCode::Char('n'));
    assert!(
        rx.try_recv().is_err(),
        "sans next_cursor, `n` ne doit rien émettre"
    );
    press(&mut s, &tx, KeyCode::Home);
    assert_eq!(s.spaces.reports.selected, 0);
}

fn report_comparison_visible(linear: bool, second: bool, entries: Value, partial: bool) -> String {
    use unleash_protocol::dto::CompareReportsResponse;
    let (tx, mut rx) = mpsc::channel(8);
    let mut s = base_state();
    s.capabilities.linear_reader_mode = linear;
    send_update(
        &mut s,
        Op::ListReports,
        reports_fixture(&[REP_A, REP_B], None),
    );
    if second {
        press(&mut s, &tx, KeyCode::Down);
    }
    trigger_palette(&mut s, &tx, Op::CompareReports);
    let BackendCommand::Query {
        operation: Op::CompareReports,
        payload,
        ..
    } = rx.try_recv().expect("comparaison demandée")
    else {
        panic!("lecture de comparaison attendue")
    };
    let q: CompareReportsQuery = serde_json::from_value(Value::Object(payload)).unwrap();
    let (left, right) = if second {
        (REP_B, REP_A)
    } else {
        (REP_A, REP_B)
    };
    assert_eq!(
        (q.left_report_id.as_str(), q.right_report_id.as_str()),
        (left, right)
    );
    let mut value = json!({"left_report_id":left,"right_report_id":right,"entries":entries,
        "missing_sections":[],"truncated":partial});
    if partial {
        value["next_cursor"] = json!("offset:1");
        value["missing_sections"] = json!(["report:recette (absent)"]);
    }
    let dto: CompareReportsResponse = serde_json::from_value(value).unwrap();
    send_update(
        &mut s,
        Op::CompareReports,
        serde_json::to_value(dto).unwrap(),
    );
    let screen = render_screen(&mut s, 80, 24);
    press(&mut s, &tx, KeyCode::Esc);
    assert!(s.query_inspector.is_none());
    assert_eq!(s.spaces.reports.selected, usize::from(second));
    assert!(rx.try_recv().is_err());
    screen
}

#[test]
fn report_comparison_keeps_both_references_and_the_states_of_all_six_sections() {
    for linear in [false, true] {
        let screen = report_comparison_visible(
            linear,
            false,
            json!([
                {"key":"costs","summary":"costs (modified)"},
                {"key":"deliverables","summary":"deliverables (added)"},
                {"key":"discovery","summary":"discovery (removed)"},
                {"key":"evidence","summary":"evidence (unavailable)"},
                {"key":"outcome","summary":"outcome (unchanged)"},
                {"key":"uncertainties","summary":"uncertainties (modified)"}
            ]),
            false,
        );
        for expected in [
            REP_A,
            REP_B,
            "costs : modifiée",
            "deliverables : ajoutée",
            "discovery : retirée",
            "evidence : indisponible",
            "outcome : inchangée",
            "uncertainties : modifiée",
        ] {
            assert!(
                screen.contains(expected),
                "section de comparaison manquante {expected} en mode linéaire {linear}\n{screen}"
            );
        }
        assert!(!screen.contains("Comparaison partielle"));
        println!("Comparaison 80×24, linéaire={linear}\n{screen}");
    }
}

#[test]
fn report_comparison_maps_a_partial_page_to_the_selected_order() {
    let screen = report_comparison_visible(
        false,
        true,
        json!([{"key":"costs","summary":"costs (removed)"}]),
        true,
    );
    assert!(
        screen.contains(&format!("Rapport ouvert : {REP_B}")),
        "{screen}"
    );
    assert!(screen.contains(&format!("Second rapport : {REP_A}")));
    assert!(screen.contains("costs : retirée"));
    assert!(screen.contains("Comparaison partielle"));
    assert!(screen.contains("Sources indisponibles : 1"));
    assert!(screen.contains("report:recette (absent)"));
}

#[test]
fn report_comparison_distinguishes_an_empty_page_from_unchanged_sections() {
    let screen = report_comparison_visible(false, false, json!([]), false);
    assert!(screen.contains("Aucune section sur cette page"), "{screen}");
    assert!(!screen.contains("inchangée"));
}
