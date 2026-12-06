// SPDX-License-Identifier: Apache-2.0
//! Parité TUI de l'espace Overview (`T-F015-001`, `AC-F015-001`, `REQ-CLI-001`,
//! `PAR-OVERVIEW-04`) sur un transport en mémoire : les commandes sont observées sur le canal du
//! worker I/O, les réponses du daemon sont injectées dans l'état avant rendu.
//!
//! Les identifiants, la lignée d'autorité et la révision sont ceux de
//! `.claude/examples/ipc-command.json` (commande `PauseMission` du dossier).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    clippy::print_stdout
)]

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use tokio::sync::mpsc;
use unleash_domain::{
    AuthorityGeneration, MissionId, ProjectId, ReceiptId, Revision, RunId, RunState, Sequence,
    StreamId,
};
use unleash_protocol::{
    CommandReceipt, EventCursor, OperationName, ProtocolVersion, ReceiptState, RunCoverageStatus,
    RunListEntry, RunPage, RunPageCoverage, RunPurpose,
};
use unleash_tui::{
    BackendCommand, BackendUpdate, CommandOutcome, Space, TerminalCapabilities, TuiState,
    apply_backend_update, apply_backend_update_with_transport, handle_terminal_event, render_once,
};
use uuid::Uuid;

const LINEAGE: u128 = 0x0000_0000_0000_4000_8000_0000_0000_0100;
const PROJECT: u128 = 0xa73b_59d2_4579_4abc_a6b6_6e17_f1e8_0ea0;
const MISSION: u128 = 0x15f6_5a93_7bdc_4276_bb74_2bf8_830b_5b57;
const STREAM: u128 = 0x0202_0000_0000_0000_0000_0000_0000_0001;

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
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

fn drain(rx: &mut mpsc::Receiver<BackendCommand>) -> Vec<BackendCommand> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        out.push(cmd);
    }
    out
}

fn mission(state: &str, revision: u64) -> serde_json::Value {
    json!({
        "mission_id": Uuid::from_u128(MISSION).to_string(),
        "goal_id": null,
        "project_id": Uuid::from_u128(PROJECT).to_string(),
        "owner_kind": "user",
        "completion_policy": "all",
        "state": state,
        "revision": revision,
    })
}

/// Réponse de lecture telle que `GetStateSnapshot` la rend (`crates/unleash-daemon/src/ipc.rs`).
fn snapshot_with(missions: &serde_json::Value, sequence: u64) -> BackendUpdate {
    BackendUpdate::QueryAnswered {
        operation: OperationName::GetStateSnapshot,
        project_id: None,
        result: json!({
            "daemon": {
                "authority_generation": AuthorityGeneration::from_u128(LINEAGE).to_string(),
            },
            "projects": [{
                "project_id": Uuid::from_u128(PROJECT).to_string(),
                "name": "Alpha",
                "weight": 5,
                "state": "active",
                "revision": 2,
                "created_at_ms": 0,
            }],
            "missions": missions,
            "terminals": [],
        }),
        watermark: Some(EventCursor::new(
            StreamId::from_u128(STREAM),
            Sequence::new(sequence),
        )),
    }
}

fn capabilities() -> TerminalCapabilities {
    TerminalCapabilities {
        no_color: false,
        ascii_only: false,
        enable_mouse: false,
        linear_reader_mode: false,
    }
}

/// TUI réelle (hors charge M0), connectée, dont l'Overview affiche une mission en révision 4.
fn connected_overview() -> TuiState {
    let mut state = TuiState::new(capabilities());
    apply_backend_update(&mut state, BackendUpdate::Connected { cursor: None });
    apply_backend_update(
        &mut state,
        BackendUpdate::Lineage {
            authority_generation: AuthorityGeneration::from_u128(LINEAGE),
        },
    );
    apply_backend_update(
        &mut state,
        snapshot_with(&json!([mission("active", 4)]), 42),
    );
    state
}

/// `REQ-CLI-001` / `REQ-CLI-004` : une lecture par connexion peuple l'Overview sans action clavier.
#[test]
fn t_f015_001_loads_overview_once_per_connection() {
    let mut state = TuiState::new(capabilities());
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).expect("terminal 120x40");
    let lineage = AuthorityGeneration::from_u128(LINEAGE);
    assert!(state.spaces.overview.missions.is_empty());

    for (revision, sequence) in [(4, 42), (5, 43)] {
        if revision == 5 {
            apply_backend_update_with_transport(
                &mut state,
                BackendUpdate::Disconnected {
                    reason: "coupure de la fixture".to_owned(),
                },
                transport,
            );
            assert!(drain(&mut cmd_rx).is_empty(), "aucun envoi hors connexion");
        }

        apply_backend_update_with_transport(
            &mut state,
            BackendUpdate::Connected { cursor: None },
            transport,
        );
        assert_eq!(state.authority_generation, None);
        apply_backend_update_with_transport(
            &mut state,
            BackendUpdate::Lineage {
                authority_generation: lineage,
            },
            transport,
        );
        assert_eq!(state.authority_generation, Some(lineage));
        let emitted = drain(&mut cmd_rx);
        assert!(
            matches!(
                emitted.as_slice(),
                [BackendCommand::ExecuteQuery {
                    operation: OperationName::GetStateSnapshot,
                }]
            ),
            "la connexion doit demander exactement une lecture GetStateSnapshot : {emitted:?}"
        );

        apply_backend_update_with_transport(
            &mut state,
            snapshot_with(&json!([mission("active", revision)]), sequence),
            transport,
        );
        assert_eq!(
            state.spaces.overview.watermark,
            Some(EventCursor::new(
                StreamId::from_u128(STREAM),
                Sequence::new(sequence),
            ))
        );
        render_once(&mut term, &mut state).expect("rendu de l'Overview lu");
        let screen = buffer_text(&term);
        let row = screen
            .lines()
            .find(|line| line.contains("15f65a93"))
            .expect("mission affichée après la lecture");
        assert!(
            row.contains("active") && row.contains(&format!("rev {revision}")),
            "état et révision lus : {row}"
        );
        let extra = drain(&mut cmd_rx);
        assert!(extra.is_empty(), "aucun envoi après la lecture : {extra:?}");
    }
}

/// `T-F015-001` / `AC-F015-001` / `REQ-CLI-001` / `PAR-OVERVIEW-04` : la touche de pause sur une
/// mission émet exactement une commande `PauseMission` portant la révision affichée.
#[test]
fn t_f015_001_pause_key_emits_one_pause_mission_carrying_the_displayed_revision() {
    let mut state = connected_overview();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let mut term = Terminal::new(TestBackend::new(120, 40)).expect("terminal 120x40");
    render_once(&mut term, &mut state).expect("rendu 120x40");
    let screen = buffer_text(&term);
    let row = screen
        .lines()
        .find(|line| line.contains("15f65a93"))
        .expect("mission affichée dans l'Overview");
    assert!(row.contains("active"), "état lu affiché : {row}");
    assert!(row.contains("rev 4"), "révision affichée : {row}");

    handle_terminal_event(&mut state, key(KeyCode::Char('p')), Some(&cmd_tx));

    let emitted = drain(&mut cmd_rx);
    assert_eq!(emitted.len(), 1, "exactement une commande : {emitted:?}");
    let BackendCommand::SendCommand { envelope } = &emitted[0] else {
        panic!("une mutation, pas une lecture : {:?}", emitted[0]);
    };
    assert_eq!(envelope.command_type, "PauseMission");
    assert_eq!(envelope.aggregate_id, Uuid::from_u128(MISSION));
    assert_eq!(envelope.expected_revision, Revision::new(4));
    assert_eq!(
        envelope.authority_generation,
        AuthorityGeneration::from_u128(LINEAGE)
    );
    assert_eq!(envelope.project_id, Some(ProjectId::from_u128(PROJECT)));
    assert_eq!(envelope.protocol_version, ProtocolVersion);
    assert!(envelope.payload.is_empty());
    assert!(envelope.actor_ref.is_none());
    assert!(!envelope.command_id.as_uuid().is_nil());
    assert!(!envelope.request_id.as_uuid().is_nil());
}

/// `T-F015-001` / `AC-F015-003` / `REQ-CLI-003` / `PAR-OVERVIEW-04` : avant le reçu, un second
/// appui n'émet rien (une intention, un seul effet possible) et la demande reste affichée comme
/// une demande, l'état lu restant celui de la dernière lecture.
#[test]
fn t_f015_001_second_press_emits_nothing_before_the_receipt() {
    let mut state = connected_overview();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);

    handle_terminal_event(&mut state, key(KeyCode::Char('p')), transport);
    assert_eq!(drain(&mut cmd_rx).len(), 1, "premier appui : une commande");

    let mut term = Terminal::new(TestBackend::new(120, 40)).expect("terminal 120x40");
    render_once(&mut term, &mut state).expect("rendu 120x40");
    let screen = buffer_text(&term);
    assert!(
        screen.contains("pause demandée"),
        "demande affichée : {screen}"
    );
    let row = screen
        .lines()
        .find(|line| line.contains("15f65a93"))
        .expect("ligne de la mission");
    assert!(
        row.contains("active") && row.contains("rev 4"),
        "état lu inchangé tant qu'il n'est pas relu : {row}"
    );

    handle_terminal_event(&mut state, key(KeyCode::Char('p')), transport);

    let again = drain(&mut cmd_rx);
    assert!(
        again.is_empty(),
        "aucune seconde commande avant le reçu : {again:?}"
    );
    assert!(
        state.status_line.contains("reçu"),
        "raison du blocage affichée : {}",
        state.status_line
    );
}

/// `REQ-CLI-001` / `REQ-CLI-003` / `REQ-WF-001` : le suivi de pause survit à une lecture Workflows.
#[test]
fn t_f015_001_overview_pause_survives_workflows_navigation() {
    const VERSION: &str = "demo.overview:1";

    let mut state = connected_overview();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).expect("terminal 120x40");
    let project = ProjectId::from_u128(PROJECT);
    let run_id = RunId::from_u128(0x600);
    let cursor = EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(43));

    handle_terminal_event(&mut state, key(KeyCode::Char('p')), transport);
    let command = cmd_rx.try_recv().expect("demande de pause");
    let BackendCommand::SendCommand { envelope } = command else {
        panic!("commande inattendue : {command:?}");
    };
    assert_eq!(envelope.command_type, "PauseMission");
    assert_eq!(envelope.project_id, Some(project));
    assert_eq!(envelope.aggregate_id, Uuid::from_u128(MISSION));
    assert_eq!(envelope.expected_revision, Revision::new(4));
    let pending = state
        .spaces
        .overview
        .followed
        .clone()
        .expect("pause suivie");
    assert_eq!(pending.envelope, envelope);
    assert_eq!(pending.outcome, CommandOutcome::AwaitingReceipt);

    handle_terminal_event(&mut state, key(KeyCode::Char('5')), transport);
    assert_eq!(state.active_space, Space::Workflows);
    assert!(matches!(
        cmd_rx.try_recv().expect("lecture des projets"),
        BackendCommand::ExecuteQuery {
            operation: OperationName::ListProjects,
        }
    ));
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::WorkflowProjects {
            result: Ok((
                json!([{"project_id": project, "name": "Alpha", "state": "active", "revision": 2}]),
                Some(cursor),
            )),
        },
        transport,
    );
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let command = cmd_rx.try_recv().expect("lecture de la première page");
    let BackendCommand::ListRuns {
        project_id,
        cursor: page_cursor,
        ticket,
    } = command
    else {
        panic!("commande inattendue : {command:?}");
    };
    assert_eq!(project_id, project);
    assert_eq!(page_cursor, None);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::WorkflowPage {
            ticket,
            result: Ok((
                RunPage {
                    project_id: project,
                    items: vec![RunListEntry {
                        run_id,
                        mission_id: MissionId::from_u128(MISSION),
                        workflow_version_id: VERSION.to_owned(),
                        state: RunState::Succeeded,
                        revision: Revision::new(1),
                        purpose: RunPurpose::Operational,
                    }],
                    next_cursor: None,
                    coverage: RunPageCoverage {
                        status: RunCoverageStatus::Complete,
                    },
                },
                cursor,
            )),
        },
        transport,
    );
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let command = cmd_rx.try_recv().expect("lecture du détail du run");
    let BackendCommand::GetRun {
        project_id,
        run_id: opened_run,
        ticket,
    } = command
    else {
        panic!("commande inattendue : {command:?}");
    };
    assert_eq!(project_id, project);
    assert_eq!(opened_run, run_id);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::WorkflowDetail {
            ticket,
            result: Ok((VERSION.to_owned(), cursor)),
        },
        transport,
    );
    render_once(&mut term, &mut state).expect("rendu du détail du run");
    let screen = buffer_text(&term);
    assert!(screen.contains(&format!("Run : {run_id}")));
    assert!(screen.contains(&format!("Version engagée : {VERSION}")));

    handle_terminal_event(&mut state, key(KeyCode::Char('1')), transport);
    assert_eq!(state.active_space, Space::Overview);
    assert_eq!(state.spaces.overview.followed.as_ref(), Some(&pending));
    render_once(&mut term, &mut state).expect("rendu de la pause en attente");
    let waiting_screen = buffer_text(&term);
    assert!(waiting_screen.contains("pause demandée · en attente du reçu"));
    let waiting_row = waiting_screen
        .lines()
        .find(|line| line.contains("15f65a93"))
        .expect("ligne de mission après le retour");
    assert!(waiting_row.contains("active") && waiting_row.contains("rev 4"));
    handle_terminal_event(&mut state, key(KeyCode::Char('p')), transport);
    assert_eq!(state.spaces.overview.followed.as_ref(), Some(&pending));

    // Le reçu arrive pendant que Workflows est actif.
    handle_terminal_event(&mut state, key(KeyCode::Char('5')), transport);
    assert_eq!(state.active_space, Space::Workflows);
    let receipt = CommandReceipt {
        receipt_id: ReceiptId::from_u128(0x601),
        command_id: envelope.command_id,
        accepted_at: "2026-11-28T12:00:00Z".parse().expect("date du reçu"),
        aggregate_id: envelope.aggregate_id,
        new_revision: Revision::new(5),
        operation_id: None,
        state: ReceiptState::Accepted,
        event_cursor: cursor,
        result_ref: None,
    };
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Receipt {
            receipt: receipt.clone(),
        },
        transport,
    );
    let mut receipted = pending;
    receipted.outcome = CommandOutcome::Receipted(receipt);
    assert_eq!(state.spaces.overview.followed.as_ref(), Some(&receipted));

    handle_terminal_event(&mut state, key(KeyCode::Char('1')), transport);
    assert_eq!(state.active_space, Space::Overview);
    assert_eq!(state.spaces.overview.followed.as_ref(), Some(&receipted));
    render_once(&mut term, &mut state).expect("rendu du reçu après retour");
    let screen = buffer_text(&term);
    assert!(screen.contains("pause demandée · reçu accepted"));
    let row = screen
        .lines()
        .find(|line| line.contains("15f65a93"))
        .expect("ligne de mission après réception");
    assert!(row.contains("active") && row.contains("rev 4"));
    let remaining = drain(&mut cmd_rx);
    assert!(
        remaining
            .iter()
            .all(|command| !matches!(command, BackendCommand::SendCommand { .. })),
        "aucune seconde émission de pause : {remaining:?}"
    );
}
