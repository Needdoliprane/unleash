// SPDX-License-Identifier: Apache-2.0
//! Tests TDD de qualification V1 pour la Piste E (`g0011-v1-qualif` / `crates/unleash-tui`).
//!
//! Couvre chaque constat confirmé sur la TUI (`TUI-001`..`TUI-010`, `UX-CSV-001`,
//! `A05-001`..`A05-009`, `A05-012`..`A05-016`, `A05-018`, `A05-019`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Map, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Notify, mpsc};
use unleash_client::ClientConfig;
use unleash_domain::{
    AuthorityGeneration, DaemonEpoch, DaemonInstanceId, ProjectId, ReceiptId, Revision, SecretRef,
    Sequence, Sha256Digest, StreamId,
};
use unleash_platform::bind_private_unix_listener;
use unleash_protocol::{
    ClientKind, ClientUploadSegment, CommandEnvelope, CommandReceipt, ErrorCode, EventCausation,
    EventCursor, EventEnvelope, HelloRequest, HelloResponse, IpcError, MAX_FRAME_BYTES,
    OperationName, ProtocolVersion, QueryEnvelope, QueryResponse, ReceiptState, RetryClass,
    Sensitivity, SubscribeEventsFrame, SubscribeEventsRequest, from_json_str_strict,
};
use unleash_testkit::local_test_dir;
use unleash_tui::secret_vault::InMemorySecretVault;
use unleash_tui::{
    BackendCommand, BackendUpdate, ConnectionBanner, InputMode, Space, TerminalCapabilities,
    TuiState, apply_backend_update_with_transport, handle_terminal_event, render_once,
    run_live_backend_io_worker,
};
use uuid::Uuid;

const LINEAGE: u128 = 0x0000_0000_0000_4000_8000_0000_0000_0100;
const PROJECT_A: u128 = 0x0de5_eed0_0000_4000_8000_0000_0000_0001;
const PROJECT_B: u128 = 0x0de5_eed0_0000_4000_8000_0000_0000_0002;
const MISSION_A: u128 = 0x0de5_eed0_0000_4000_8000_0000_0000_1001;
const STREAM: u128 = 0x0202_0000_0000_0000_0000_0000_0000_0001;
const ZERO_DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

fn paste(s: &str) -> Event {
    Event::Paste(s.to_owned())
}

fn type_str(state: &mut TuiState, s: &str, transport: Option<&mpsc::Sender<BackendCommand>>) {
    for ch in s.chars() {
        handle_terminal_event(state, key(KeyCode::Char(ch)), transport);
    }
}

fn drain(rx: &mut mpsc::Receiver<BackendCommand>) -> Vec<BackendCommand> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        out.push(cmd);
    }
    out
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

fn cursor(seq: u64) -> EventCursor {
    EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(seq))
}

fn connected_with_snapshot() -> TuiState {
    let mut state = TuiState::new(TerminalCapabilities::default());
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Connected {
            cursor: Some(cursor(10)),
        },
        None,
    );
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Lineage {
            authority_generation: AuthorityGeneration::from_u128(LINEAGE),
        },
        None,
    );
    let snap = json!({
        "daemon": {
            "authority_generation": AuthorityGeneration::from_u128(LINEAGE).to_string(),
            "mode": "ready",
            "revision": 6
        },
        "projects": [
            {
                "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                "name": "devseed-alpha",
                "weight": 5,
                "state": "active",
                "revision": 2,
                "created_at_ms": 1
            },
            {
                "project_id": Uuid::from_u128(PROJECT_B).to_string(),
                "name": "devseed-beta",
                "weight": 3,
                "state": "active",
                "revision": 1,
                "created_at_ms": 2
            }
        ],
        "missions": [
            {
                "mission_id": Uuid::from_u128(MISSION_A).to_string(),
                "goal_id": null,
                "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                "owner_kind": "user",
                "completion_policy": "mechanical",
                "state": "active",
                "revision": 1
            }
        ],
        "terminals": []
    });
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetStateSnapshot,
            project_id: None,
            result: snap,
            watermark: Some(cursor(10)),
        },
        None,
    );
    state
}

fn send_commands(cmds: &[BackendCommand]) -> Vec<&CommandEnvelope> {
    cmds.iter()
        .filter_map(|c| match c {
            BackendCommand::SendCommand { envelope } => Some(envelope),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// TUI-001 (P1) : Conflit CAS Q-20 -> relecture/fusion sans écraser parameters
// ---------------------------------------------------------------------------

#[test]
fn t_tui_001_q20_cas_conflict_must_reload_and_never_overwrite_concurrent_parameters() {
    let mut state = connected_with_snapshot();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(32);
    let transport = Some(&cmd_tx);
    let draft_id = Uuid::from_u128(0xABCD_0001_0000_4000_8000_0000_0000_0001);

    handle_terminal_event(&mut state, key(KeyCode::Char('g')), transport);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupDraft,
            project_id: None,
            result: json!({
                "draft_id": draft_id.to_string(),
                "name": "Rapprocher deux fichiers CSV",
                "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                "template_version_id": "template.reconcile-csv@1",
                "goal": "Objectif CAS numero 3 / retour TUI",
                "completion_criteria": ["Critere A", "Critere B"],
                "sources": ["file:caisse.csv", "file:banque.csv"],
                "parameters": {"seuil": 17, "precision": {"unit": "centime"}},
                "model_policy": "allowed_bounded",
                "provider_profile_ref": "mock-local-seven",
                "budget_micros": 72131,
                "policy_refs": ["policy.synthetic.tui-audit"],
                "content_hash": ZERO_DIGEST,
                "state": "draft",
                "revision": 4
            }),
            watermark: Some(cursor(11)),
        },
        transport,
    );
    let _ = drain(&mut cmd_rx);

    // L'utilisateur modifie uniquement `goal` localement puis tente `w` -> `y` sur révision 4 périmée.
    handle_terminal_event(&mut state, key(KeyCode::Char('e')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Down), transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    handle_terminal_event(&mut state, paste(" / edition concurrente"), transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);

    handle_terminal_event(&mut state, key(KeyCode::Char('w')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let cmds = drain(&mut cmd_rx);
    let first_save = send_commands(&cmds)[0].clone();
    assert_eq!(first_save.expected_revision, Revision::new(4));

    // Le daemon refuse (rev 4 attendue vs rev 5 courante écrite entre-temps par un rival).
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::CommandRefused {
            command_id: first_save.command_id,
            error: IpcError::new(
                ErrorCode::RevisionConflict,
                None,
                String::from("Conflit de révision : attendue 4, courante 5"),
                RetryClass::AfterRefresh,
            )
            .with_current_revision(Revision::new(5))
            .with_command_id(first_save.command_id),
        },
        transport,
    );

    // 1. La TUI doit IMMÉDIATEMENT demander `GetGuidedSetupDraft` même si `current_revision: Some(5)` est présent.
    let post_conflict_cmds = drain(&mut cmd_rx);
    assert!(
        post_conflict_cmds.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetGuidedSetupDraft,
                ..
            }
        )),
        "TUI-001 : RevisionConflict avec current_revision=5 doit recharger GetGuidedSetupDraft : {post_conflict_cmds:?}"
    );

    // 2. Avant l'arrivée du reload rev 5, `w` + `y` ne doivent PAS envoyer de Save aveugle qui écraserait la rev 5 !
    handle_terminal_event(&mut state, key(KeyCode::Char('w')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let blind_cmds = drain(&mut cmd_rx);
    assert!(
        send_commands(&blind_cmds).is_empty(),
        "TUI-001 : avant la relecture/fusion du brouillon serveur rev 5, aucun SaveGuidedSetupDraft ne doit partir"
    );

    // 3. Le serveur répond avec la révision 5 contenant les paramètres concurrents `{ajout: true, seuil: 99}`.
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupDraft,
            project_id: None,
            result: json!({
                "draft_id": draft_id.to_string(),
                "name": "Rapprocher deux fichiers CSV",
                "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                "template_version_id": "template.reconcile-csv@1",
                "goal": "Objectif seconde session",
                "completion_criteria": ["Critere A", "Critere B"],
                "sources": ["file:caisse.csv", "file:banque.csv"],
                "parameters": {"seuil": 99, "ajout": true},
                "model_policy": "allowed_bounded",
                "provider_profile_ref": "mock-local-seven",
                "budget_micros": 72131,
                "policy_refs": ["policy.synthetic.tui-audit"],
                "content_hash": ZERO_DIGEST,
                "state": "draft",
                "revision": 5
            }),
            watermark: Some(cursor(12)),
        },
        transport,
    );

    // 4. Après relecture/fusion, `w` puis `y` réessayent sur rev 5 SANS écraser `parameters` `{ajout:true, seuil:99}` !
    if state.spaces.overview_meta.pending_confirm.is_none() {
        handle_terminal_event(&mut state, key(KeyCode::Char('w')), transport);
    }
    let confirm_line = state
        .spaces
        .overview_meta
        .pending_confirm
        .as_ref()
        .map(unleash_tui::spaces::theme::PendingConfirmation::banner_line)
        .unwrap_or_default();
    assert!(
        confirm_line.contains("goal") || confirm_line.contains("rev 5"),
        "TUI-001 : la confirmation post-fusion doit mentionner explicitement les champs écrasés (goal / rev 5) : {confirm_line}"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let retry_cmds = drain(&mut cmd_rx);
    let retry_save = send_commands(&retry_cmds)
        .into_iter()
        .next()
        .expect("SaveGuidedSetupDraft attendu après relecture/fusion rev 5");
    assert_eq!(retry_save.expected_revision, Revision::new(5));
    if let Some(params) = retry_save.payload.get("parameters") {
        assert_eq!(
            params,
            &json!({"seuil": 99, "ajout": true}),
            "TUI-001 : la ré-enregistrement ne doit JAMAIS remplacer les paramètres concurrents par rev 4"
        );
    }
}

// ---------------------------------------------------------------------------
// TUI-002 (P2) : Détection à froid des brouillons Q-20 sauvegardés
// ---------------------------------------------------------------------------

#[test]
fn t_tui_002_cold_q20_must_not_claim_no_saved_drafts_before_get_overview() {
    let mut state = connected_with_snapshot();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();

    handle_terminal_event(&mut state, key(KeyCode::Char('g')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Tab), transport);

    let cmds = drain(&mut cmd_rx);
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetOverview,
                ..
            } | BackendCommand::ExecuteQuery {
                operation: OperationName::GetOverview,
            }
        )),
        "TUI-002 : entrer dans SavedDrafts à froid doit charger GetOverview automatiquement : {cmds:?}"
    );

    render_once(&mut term, &mut state).unwrap();
    let screen = buffer_text(&term);
    assert!(
        !screen.contains("Aucun brouillon sauvegardé"),
        "TUI-002 : avant réponse GetOverview, l'écran ne doit pas afficher 'Aucun brouillon sauvegardé' :\n{screen}"
    );
}

// ---------------------------------------------------------------------------
// TUI-003 (P2) : Édition & restitution des 8 champs CAS dans command_form Q-20
// ---------------------------------------------------------------------------

#[test]
fn t_tui_003_q20_form_must_expose_and_edit_all_8_cas_fields() {
    let mut state = connected_with_snapshot();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let draft_id = Uuid::from_u128(0xABCD_0003);

    handle_terminal_event(&mut state, key(KeyCode::Char('g')), transport);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupDraft,
            project_id: None,
            result: json!({
                "draft_id": draft_id.to_string(),
                "name": "Brouillon CAS",
                "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                "template_version_id": "template.reconcile-csv@1",
                "goal": "Objectif CAS 3",
                "completion_criteria": ["Critere A", "Critere B"],
                "sources": ["file:caisse.csv", "file:banque.csv"],
                "parameters": {"seuil": 17, "precision": {"unit": "centime"}},
                "model_policy": "allowed_bounded",
                "provider_profile_ref": "mock-local-seven",
                "budget_micros": 72131,
                "policy_refs": ["policy.synthetic.tui-audit"],
                "content_hash": ZERO_DIGEST,
                "state": "draft",
                "revision": 3
            }),
            watermark: Some(cursor(11)),
        },
        transport,
    );
    let _ = drain(&mut cmd_rx);

    handle_terminal_event(&mut state, key(KeyCode::Char('e')), transport);
    let drawer = state.command_drawer.as_ref().expect("tiroir ouvert");
    let keys: Vec<&str> = drawer.fields.iter().map(|f| f.key).collect();
    // Compatibilité qualify.py : 0=name, 1=goal, 2=completion_criteria, 3=sources
    assert_eq!(
        &keys[..5],
        &[
            "name",
            "goal",
            "completion_criteria",
            "sources",
            "model_policy"
        ]
    );
    for expected_key in [
        "parameters",
        "provider_profile_ref",
        "budget_micros",
        "policy_refs",
    ] {
        assert!(
            keys.contains(&expected_key),
            "TUI-003 : champ CAS manquant dans open_guided_draft_edit : {expected_key} ({keys:?})"
        );
    }
    let find_val = |k: &str| {
        drawer
            .fields
            .iter()
            .find(|f| f.key == k)
            .unwrap()
            .value
            .clone()
    };
    assert!(find_val("parameters").contains("seuil") && find_val("parameters").contains("17"));
    assert_eq!(find_val("provider_profile_ref"), "mock-local-seven");
    assert_eq!(find_val("budget_micros"), "72131");
    assert_eq!(find_val("policy_refs"), "policy.synthetic.tui-audit");
}

// ---------------------------------------------------------------------------
// TUI-006 (P1) : PTY Detach Ctrl+] / Ctrl+5 / 0x1d sans fuite `"55"` ni contrôle
// ---------------------------------------------------------------------------

#[test]
fn t_tui_006_pty_detach_sequences_never_leak_to_child() {
    for ev in [
        ctrl(']'),
        ctrl('5'),
        Event::Key(KeyEvent::new(KeyCode::Char('\x1d'), KeyModifiers::NONE)),
    ] {
        let mut state = TuiState::with_m0_fixture(TerminalCapabilities::default());
        handle_terminal_event(&mut state, key(KeyCode::Char('a')), None);
        assert_eq!(state.mode, InputMode::PtyAttached);
        let _ = state.pty.drain_pending_input();

        handle_terminal_event(&mut state, ev, None);
        assert_eq!(
            state.mode,
            InputMode::Navigation,
            "TUI-006 : séquence de détachement doit repasser en Mode:NAV"
        );
        let leaked = state.pty.drain_pending_input();
        assert!(
            leaked.is_empty(),
            "TUI-006 : aucun octet (notamment '5'/'\\x1d') ne doit fuir vers le PTY : {leaked:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// TUI-010 (P1) : Secret masqué — jamais de faux `[OK] reçu completed` sans coffre OS
// ---------------------------------------------------------------------------

#[test]
fn t_tui_010_secret_entry_without_vault_must_not_claim_completed_ok() {
    let mut state = connected_with_snapshot();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();

    handle_terminal_event(&mut state, key(KeyCode::Char('0')), transport);
    let _ = drain(&mut cmd_rx);
    handle_terminal_event(&mut state, key(KeyCode::Char('s')), transport);
    assert_eq!(state.mode, InputMode::SecretEntry);
    handle_terminal_event(&mut state, paste("tok_test_value_123456"), transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);

    let cmds = drain(&mut cmd_rx);
    assert!(
        send_commands(&cmds).is_empty(),
        "TUI-010 : sans coffre disponible, BeginSecretImport ne doit même pas être émis : {cmds:?}"
    );
    assert!(
        state.spaces.settings.secret_prompt.is_none()
            && !format!("{:?}", state.spaces.settings).contains("tok_test"),
        "TUI-010 : le tampon secret doit être zéroïsé après refus fail-closed"
    );
    assert!(
        !state.status_line.contains("[OK] reçu completed")
            && (state.status_line.contains("BLOQUE") || state.status_line.contains("coffre")),
        "TUI-010 : refus fail-closed explicite attendu sans faux [OK] : {}",
        state.status_line
    );

    render_once(&mut term, &mut state).unwrap();
    let screen = buffer_text(&term);
    assert!(
        !screen.contains("[OK] reçu completed") && screen.contains("BLOQUE"),
        "TUI-010 : Settings ne doit jamais afficher [OK] reçu completed sur coffre indisponible :\n{screen}"
    );
}

#[test]
fn t_tui_010_locked_vault_failure_clears_completed_status_and_reports_blocked() {
    let vault = Arc::new(InMemorySecretVault::new());
    let mut state = connected_with_snapshot();
    state.set_secret_vault(
        Arc::clone(&vault) as Arc<dyn unleash_tui::secret_vault::SecretVaultBackend>
    );
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();

    handle_terminal_event(&mut state, key(KeyCode::Char('0')), transport);
    let _ = drain(&mut cmd_rx);
    handle_terminal_event(&mut state, key(KeyCode::Char('s')), transport);
    handle_terminal_event(&mut state, paste("tok_locked_canary_99"), transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);

    let cmds = drain(&mut cmd_rx);
    let env = send_commands(&cmds)
        .into_iter()
        .find(|e| e.command_type == "BeginSecretImport")
        .expect("BeginSecretImport attendu avec coffre disponible")
        .clone();

    // Verrouiller le coffre entre BeginSecretImport et la réception du reçu
    vault.set_locked(true);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x9002),
                command_id: env.command_id,
                accepted_at: "2026-12-03T12:00:00Z".parse().unwrap(),
                aggregate_id: env.aggregate_id,
                new_revision: Revision::new(1),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: cursor(51),
                result_ref: Some(format!("secret-import-session:{}", env.aggregate_id)),
            },
        },
        transport,
    );

    render_once(&mut term, &mut state).unwrap();
    let screen = buffer_text(&term);
    assert!(
        !screen.contains("[OK] reçu completed"),
        "TUI-010 : après échec store_secret, Settings ne doit JAMAIS afficher '[OK] reçu completed' :\n{screen}"
    );
    assert!(
        screen.contains("[BLOQUE]"),
        "TUI-010 : l'échec coffre verrouillé doit apparaître en [BLOQUE] dans Settings :\n{screen}"
    );
    assert!(
        !state.status_line.contains("[OK] reçu completed")
            && state.status_line.contains("[BLOQUE]"),
        "TUI-010 : status_line attendue en [BLOQUE] : {}",
        state.status_line
    );
}

// ---------------------------------------------------------------------------
// A05-001 & TUI-008 : Overview déconnecté ne montre pas `[OK] À jour`
// ---------------------------------------------------------------------------

#[test]
fn t_a05_001_tui_008_overview_must_mark_projection_stale_when_disconnected() {
    let mut state = connected_with_snapshot();
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();

    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Disconnected {
            reason: String::from("Socket fermée (arrêt daemon)"),
        },
        None,
    );

    render_once(&mut term, &mut state).unwrap();
    let screen = buffer_text(&term);
    assert!(
        screen.contains("DECONNECTE"),
        "bandeau DECONNECTE attendu :\n{screen}"
    );
    assert!(
        !screen.contains("[OK] À jour"),
        "A05-001/TUI-008 : Overview déconnecté ne doit JAMAIS afficher '[OK] À jour' :\n{screen}"
    );
    assert!(
        screen.contains("PERIME")
            || screen.contains("périmée")
            || screen.contains("Hors connexion"),
        "A05-001/TUI-008 : la projection doit être marquée périmée :\n{screen}"
    );
}

// ---------------------------------------------------------------------------
// A05-002 (P1) : Overview `r` et reçu Accepted de PauseMission déclenchent relecture
// ---------------------------------------------------------------------------

#[test]
fn t_a05_002_overview_r_key_and_accepted_pause_mission_refresh() {
    let mut state = connected_with_snapshot();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(32);
    let transport = Some(&cmd_tx);

    // 1. `r` dans Overview (vue Missions) doit recharger la projection !
    handle_terminal_event(&mut state, key(KeyCode::Char('r')), transport);
    let r_cmds = drain(&mut cmd_rx);
    assert!(
        r_cmds.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetOverview,
                ..
            } | BackendCommand::ExecuteQuery {
                operation: OperationName::GetStateSnapshot,
            } | BackendCommand::Query {
                operation: OperationName::GetStateSnapshot,
                ..
            }
        )),
        "A05-002 : 'r' dans Overview doit relire l'instantané/Overview : {r_cmds:?}"
    );

    // 2. `p` (PauseMission) rendant ReceiptState::Accepted doit relire l'état de la mission / instantané !
    handle_terminal_event(&mut state, key(KeyCode::Char('l')), transport);
    let _ = drain(&mut cmd_rx);
    handle_terminal_event(&mut state, key(KeyCode::Char('p')), transport);
    let pause_cmd = send_commands(&drain(&mut cmd_rx))[0].clone();
    assert_eq!(pause_cmd.command_type, "PauseMission");

    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x9002),
                command_id: pause_cmd.command_id,
                accepted_at: "2026-12-01T12:00:00Z".parse().unwrap(),
                aggregate_id: pause_cmd.aggregate_id,
                new_revision: Revision::new(2),
                operation_id: None,
                state: ReceiptState::Accepted,
                event_cursor: cursor(15),
                result_ref: None,
            },
        },
        transport,
    );

    let after_accepted = drain(&mut cmd_rx);
    assert!(
        !after_accepted.is_empty(),
        "A05-002 : PauseMission reçu Accepted doit déclencher une relecture (GetStateSnapshot/GetOverview/GetMission)"
    );
}

// ---------------------------------------------------------------------------
// TUI-007 (P2) : Activity ne doit jamais afficher ISSUE INCONNUE + confirmed_success
// ---------------------------------------------------------------------------

#[test]
fn t_tui_007_terminals_never_shows_issue_inconnue_for_confirmed_success() {
    let mut state = connected_with_snapshot();
    let (cmd_tx, _cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let mut term = Terminal::new(TestBackend::new(140, 40)).unwrap();

    handle_terminal_event(&mut state, key(KeyCode::Char('8')), Some(&cmd_tx));
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::InspectRecovery,
            project_id: None,
            result: json!({
                "items": [{
                    "action_id": "act-confirmed-1",
                    "state": "observed_success",
                    "classification": "confirmed_success",
                    "reconcile_strategy": "none",
                    "reason": "TUI-INPUT-OBSERVED",
                    "revision": 1,
                    "allowed_operations": []
                }],
                "blocked_runs": [],
                "frozen_scopes": []
            }),
            watermark: Some(cursor(20)),
        },
        Some(&cmd_tx),
    );

    assert!(
        state.spaces.terminals.uncertain_actions.is_empty(),
        "TUI-007 : un succès confirmé ne doit pas entrer dans uncertain_actions"
    );
    render_once(&mut term, &mut state).unwrap();
    let screen = buffer_text(&term);
    assert!(
        !(screen.contains("ISSUE INCONNUE") && screen.contains("confirmed_success")),
        "TUI-007 : ne jamais afficher ISSUE INCONNUE et confirmed_success simultanément :\n{screen}"
    );
}

// ---------------------------------------------------------------------------
// UX-CSV-001 (P2) : Correction CSV intégrée via Palette & écran CSV
// ---------------------------------------------------------------------------

#[test]
fn t_ux_csv_001_palette_exposes_csv_repair_action() {
    let mut state = connected_with_snapshot();
    handle_terminal_event(&mut state, ctrl('p'), None);
    type_str(&mut state, "Corriger cette valeur", None);
    assert!(
        !state.filtered_palette_commands().is_empty(),
        "UX-CSV-001 : l'action 'Corriger cette valeur (CSV)' doit être disponible dans la palette"
    );
}

// ---------------------------------------------------------------------------
// TUI-005 / A05-006 / A05-018 (P3) : --ascii 0 non-ASCII chrome + TERM=dumb no_color
// ---------------------------------------------------------------------------

#[test]
fn t_tui_005_a05_006_a05_018_ascii_chrome_and_term_dumb_no_color() {
    let caps = TerminalCapabilities {
        no_color: true,
        ascii_only: true,
        enable_mouse: false,
        linear_reader_mode: false,
    };
    let mut state = TuiState::new(caps);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Connected {
            cursor: Some(cursor(1)),
        },
        None,
    );
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();

    for digit in ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'] {
        handle_terminal_event(&mut state, key(KeyCode::Char(digit)), None);
        render_once(&mut term, &mut state).unwrap();
        let txt = buffer_text(&term);
        let non_ascii: Vec<char> = txt.chars().filter(|c| *c as u32 > 0x7F).collect();
        assert!(
            non_ascii.is_empty(),
            "TUI-005/A05-006 : chrome vierge espace '{digit}' en --ascii contient du non-ASCII : {non_ascii:?}\n{txt}"
        );
    }

    // Q-20 tableau de bord sous --ascii
    handle_terminal_event(&mut state, key(KeyCode::Char('1')), None);
    handle_terminal_event(&mut state, key(KeyCode::Char('g')), None);
    render_once(&mut term, &mut state).unwrap();
    let q20 = buffer_text(&term);
    let q20_non_ascii: Vec<char> = q20.chars().filter(|c| *c as u32 > 0x7F).collect();
    assert!(
        q20_non_ascii.is_empty(),
        "TUI-005 : Q-20 vierge en --ascii contient du non-ASCII : {q20_non_ascii:?}\n{q20}"
    );
}

// ---------------------------------------------------------------------------
// TUI-009 (P3) : Retour arrière par graphème (`a + U+0301`)
// ---------------------------------------------------------------------------

#[test]
fn t_tui_009_backspace_deletes_whole_grapheme_cluster() {
    let mut state = connected_with_snapshot();
    handle_terminal_event(&mut state, key(KeyCode::Char('g')), None);
    handle_terminal_event(&mut state, key(KeyCode::Char('e')), None);
    handle_terminal_event(&mut state, key(KeyCode::Down), None);
    handle_terminal_event(&mut state, key(KeyCode::Enter), None);
    handle_terminal_event(&mut state, key(KeyCode::End), None);
    handle_terminal_event(&mut state, paste(" / a\u{0301}"), None);
    handle_terminal_event(&mut state, key(KeyCode::Backspace), None);
    handle_terminal_event(&mut state, key(KeyCode::Enter), None);

    let val = &state.command_drawer.as_ref().unwrap().fields[1].value;
    assert!(
        !val.ends_with(" / a"),
        "TUI-009 : Backspace sur `a + U+0301` ne doit pas laisser un `a` orphelin : {val:?}"
    );
    assert!(
        val.ends_with(" / "),
        "TUI-009 : Backspace doit effacer le graphème entier `a\\u{{0301}}` : {val:?}"
    );

    // Vérifier aussi Palette & Search `/`
    handle_terminal_event(&mut state, key(KeyCode::Esc), None);
    handle_terminal_event(&mut state, ctrl('p'), None);
    handle_terminal_event(&mut state, paste("a\u{0301}"), None);
    handle_terminal_event(&mut state, key(KeyCode::Backspace), None);
    assert!(
        state.palette_query.is_empty(),
        "TUI-009 : palette_query Backspace doit supprimer le graphème entier : {:?}",
        state.palette_query
    );
}

// ---------------------------------------------------------------------------
// A05-003, A05-004, A05-007, A05-008, A05-009, A05-012..016, A05-019
// ---------------------------------------------------------------------------

#[test]
fn t_a05_003_palette_list_projects_sends_unfiltered_query() {
    let mut state = connected_with_snapshot();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);

    handle_terminal_event(&mut state, ctrl('p'), transport);
    type_str(&mut state, "ListProjects", transport);
    let pos = state
        .filtered_palette_commands()
        .iter()
        .position(|c| c.operation == OperationName::ListProjects && c.space == Space::Overview)
        .expect("ListProjects Overview dans palette");
    for _ in 0..pos {
        handle_terminal_event(&mut state, key(KeyCode::Down), transport);
    }
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);

    let cmds = drain(&mut cmd_rx);
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::ListProjects,
                project_id: None,
                ..
            } | BackendCommand::ExecuteQuery {
                operation: OperationName::ListProjects,
            }
        )),
        "A05-003 : ListProjects depuis palette doit partir avec project_id=None : {cmds:?}"
    );
}

#[test]
fn t_a05_004_conversations_editing_shows_live_buffer_and_reopens_at_end() {
    let mut state = connected_with_snapshot();
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();

    handle_terminal_event(&mut state, key(KeyCode::Char('4')), None);
    handle_terminal_event(&mut state, key(KeyCode::Char('e')), None);
    assert_eq!(state.mode, InputMode::Editing);
    type_str(&mut state, "bonjour", None);
    render_once(&mut term, &mut state).unwrap();
    let editing_screen = buffer_text(&term);
    assert!(
        editing_screen.contains("bonjour"),
        "A05-004 : Conversations en Mode:EDITION doit afficher le texte saisi en direct :\n{editing_screen}"
    );

    handle_terminal_event(&mut state, key(KeyCode::Esc), None);
    handle_terminal_event(&mut state, key(KeyCode::Char('e')), None);
    type_str(&mut state, " monde", None);
    handle_terminal_event(&mut state, key(KeyCode::Esc), None);
    assert_eq!(
        state.spaces.conversations.draft_message, "bonjour monde",
        "A05-004 : la ré-entrée en édition dans Conversations doit reprendre le curseur en fin de brouillon"
    );
}

#[test]
fn t_a05_007_settings_list_provider_profiles_defaults_to_all_or_user_scope() {
    let mut state = connected_with_snapshot();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);

    handle_terminal_event(&mut state, key(KeyCode::Char('0')), transport);
    let _ = drain(&mut cmd_rx);
    handle_terminal_event(&mut state, key(KeyCode::Char('r')), transport);
    let cmds = drain(&mut cmd_rx);
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::ListProviderProfiles,
                project_id: None,
                ..
            }
        )),
        "A05-007 : Settings ListProviderProfiles par défaut doit lister aussi la portée utilisateur (project_id: None) : {cmds:?}"
    );
}

#[test]
fn t_a05_008_open_operation_never_prefills_fake_uuids_or_blocks_missing_targets() {
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);

    for op in [
        OperationName::SendHumanMessage,
        OperationName::RestoreBackup,
        OperationName::CreateAgent,
        OperationName::CancelRun,
    ] {
        let mut state = connected_with_snapshot();
        handle_terminal_event(&mut state, ctrl('p'), transport);
        type_str(&mut state, op.as_str(), transport);
        let pos = state
            .filtered_palette_commands()
            .iter()
            .position(|c| c.operation == op)
            .unwrap();
        for _ in 0..pos {
            handle_terminal_event(&mut state, key(KeyCode::Down), transport);
        }
        handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
        let drawer = state.command_drawer.as_ref().expect("drawer ouvert");
        for f in &drawer.fields {
            assert!(
                !f.value.contains("11111111-1111")
                    && !f.value.contains("22222222-2222")
                    && !f.value.contains("33333333-3333")
                    && !f.value.contains("0000000000000000"),
                "A05-008 : {} ne doit préremplir aucun identifiant factice ({}={:?})",
                op.as_str(),
                f.key,
                f.value
            );
        }
        handle_terminal_event(&mut state, ctrl('s'), transport);
        if let Some(d) = state.command_drawer.as_ref()
            && d.pending_confirm.is_some()
        {
            handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
        }
        let drained_cmds = drain(&mut cmd_rx);
        let sent = send_commands(&drained_cmds);
        assert!(
            sent.is_empty(),
            "A05-008 : {} sans cible réelle doit être bloqué localement avant émission : {sent:?}",
            op.as_str()
        );
    }
}

#[test]
fn t_a05_009_palette_wires_previously_unemitted_catalog_queries() {
    let mut state = connected_with_snapshot();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);

    for op in [
        OperationName::GetClientCapabilities,
        OperationName::GetActivitySnapshot,
        OperationName::ListMissions,
        OperationName::SearchConversations,
    ] {
        let _ = drain(&mut cmd_rx);
        handle_terminal_event(&mut state, ctrl('p'), transport);
        type_str(&mut state, op.as_str(), transport);
        let pos = state
            .filtered_palette_commands()
            .iter()
            .position(|c| c.operation == op)
            .unwrap();
        for _ in 0..pos {
            handle_terminal_event(&mut state, key(KeyCode::Down), transport);
        }
        handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
        let cmds = drain(&mut cmd_rx);
        assert!(
            cmds.iter().any(|c| matches!(
                c,
                BackendCommand::Query { operation, .. } if *operation == op
            )),
            "A05-009 : la palette doit émettre {} directement : {cmds:?}",
            op.as_str()
        );
    }
}

#[test]
fn t_a05_012_013_014_015_016_019_remaining_ui_and_state_contracts() {
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);

    // A05-012 : projet non hydraté par GetProject ne doit pas prétendre "Description : non renseignée"
    let mut state = connected_with_snapshot();
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    render_once(&mut term, &mut state).unwrap();
    let screen = buffer_text(&term);
    assert!(
        !screen.contains("Description : non renseignée · Racine : aucune"),
        "A05-012 : avant GetProject, ne pas prétendre 'non renseignée / aucune' :\n{screen}"
    );
    assert!(
        screen.contains("non lu"),
        "A05-012 : avant GetProject, indiquer 'non lu' :\n{screen}"
    );

    // A05-013 : listes vides retournées par le daemon sortent de Loading -> Empty
    handle_terminal_event(&mut state, key(KeyCode::Char('2')), transport);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ListWorkspaces,
            project_id: None,
            result: json!({ "items": [], "next_cursor": null }),
            watermark: Some(cursor(20)),
        },
        transport,
    );
    render_once(&mut term, &mut state).unwrap();
    let wks_screen = buffer_text(&term);
    assert!(
        !wks_screen.contains("Chargement en cours"),
        "A05-013 : Workspaces vide confirmé par le daemon ne doit pas rester sur Loading :\n{wks_screen}"
    );

    // A05-014 : Home / End / PageDown naviguent dans Overview
    handle_terminal_event(&mut state, key(KeyCode::Char('1')), transport);
    handle_terminal_event(&mut state, key(KeyCode::End), transport);
    assert_eq!(
        state.spaces.overview.selected_project,
        Some(ProjectId::from_u128(PROJECT_B)),
        "A05-014 : End dans Overview doit aller au dernier projet"
    );
    handle_terminal_event(&mut state, key(KeyCode::Home), transport);
    assert_eq!(
        state.spaces.overview.selected_project,
        Some(ProjectId::from_u128(PROJECT_A)),
        "A05-014 : Home dans Overview doit revenir au premier projet"
    );

    // A05-015 : identifiants disambigués dans Overview quand préfixe 8 hex identique
    render_once(&mut term, &mut state).unwrap();
    let ov_screen = buffer_text(&term);
    let lines_with_alpha: Vec<&str> = ov_screen
        .lines()
        .filter(|l| l.contains("devseed-alpha") || l.contains("devseed-beta"))
        .collect();
    assert!(
        lines_with_alpha.iter().any(|l| l.contains("0001"))
            && lines_with_alpha.iter().any(|l| l.contains("0002")),
        "A05-015 : deux projets partageant `0de5eed0` doivent être distingués visuellement : {lines_with_alpha:?}"
    );

    // A05-016 : Studio 'e' ne partage pas le tampon de Conversations
    handle_terminal_event(&mut state, key(KeyCode::Char('4')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('e')), transport);
    type_str(&mut state, "BROUILLON_CONV", transport);
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('6')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('e')), transport);
    assert!(
        !state.editor.text().contains("BROUILLON_CONV"),
        "A05-016 : le tampon de Skills Studio ne doit pas exposer le brouillon de Conversations : {:?}",
        state.editor.text()
    );
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);

    // A05-019 : StopDaemon utilise la révision daemon lue depuis GetStateSnapshot / GetDaemonStatus (rev 6)
    let _ = drain(&mut cmd_rx);
    handle_terminal_event(&mut state, ctrl('p'), transport);
    type_str(&mut state, "StopDaemon", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let stop_drawer = state.command_drawer.as_ref().expect("drawer StopDaemon");
    assert_eq!(
        stop_drawer.expected_revision,
        Revision::new(6),
        "A05-019 : StopDaemon doit partir avec daemon_revision lue (6), pas 0"
    );
}

// ---------------------------------------------------------------------------
// Tests d'intégration réels par socket Unix / fichiers CSV / coffre mémoire
// ---------------------------------------------------------------------------

async fn write_ipc_frame(stream: &mut tokio::net::UnixStream, bytes: Vec<u8>) {
    let len = u32::try_from(bytes.len()).unwrap();
    let _ = stream.write_all(&len.to_be_bytes()).await;
    let _ = stream.write_all(&bytes).await;
    let _ = stream.flush().await;
}

async fn read_ipc_frame(stream: &mut tokio::net::UnixStream) -> Option<String> {
    let mut hdr = [0u8; 4];
    stream.read_exact(&mut hdr).await.ok()?;
    let len = usize::try_from(u32::from_be_bytes(hdr)).unwrap();
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await.ok()?;
    String::from_utf8(body).ok()
}

fn mock_hello_response() -> HelloResponse {
    HelloResponse {
        protocol_version: ProtocolVersion,
        authority_generation: AuthorityGeneration::from_u128(LINEAGE),
        daemon_epoch: DaemonEpoch::new(1),
        daemon_instance_id: DaemonInstanceId::from_u128(0xD000_0077),
        stream_id: StreamId::from_u128(STREAM),
        max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).unwrap(),
        suggested_segment_bytes: 32 * 1024,
        idempotency_retention_seconds: 604_800,
        capabilities: vec![String::from("core_v2")],
    }
}

#[tokio::test]
async fn t_live_backend_io_worker_passive_disconnect_reconnect_and_events_batch() {
    let sandbox = local_test_dir("tui-live-reconn").expect("local_test_dir");
    let rdv = sandbox.path().join("rdv");
    unleash_platform::ensure_private_rendezvous_dir(&rdv).expect("rdv");
    let socket_path = rdv.join("daemon.sock");

    let push_event = Arc::new(Notify::new());
    let shutdown_epoch1 = Arc::new(Notify::new());
    let listener1 = tokio::net::UnixListener::from_std({
        let l = bind_private_unix_listener(&socket_path).expect("listener1");
        l.set_nonblocking(true).unwrap();
        l
    })
    .unwrap();

    let push_bg = Arc::clone(&push_event);
    let shut_bg = Arc::clone(&shutdown_epoch1);
    let server1 = tokio::spawn(async move {
        let mut active_conns = Vec::new();
        loop {
            tokio::select! {
                () = shut_bg.notified() => break,
                accepted = listener1.accept() => {
                    let Ok((mut stream, _)) = accepted else { break; };
                    let push = Arc::clone(&push_bg);
                    let shut_c = Arc::clone(&shut_bg);
                    active_conns.push(tokio::spawn(async move {
                        let Some(raw_hello) = read_ipc_frame(&mut stream).await else { return; };
                        let _hello: HelloRequest = from_json_str_strict(&raw_hello).unwrap();
                        write_ipc_frame(&mut stream, serde_json::to_vec(&mock_hello_response()).unwrap()).await;
                        loop {
                            let next = tokio::select! {
                                () = shut_c.notified() => break,
                                msg = read_ipc_frame(&mut stream) => msg,
                            };
                            let Some(txt) = next else { break; };
                            if from_json_str_strict::<SubscribeEventsRequest>(&txt).is_ok() {
                                tokio::select! {
                                    () = shut_c.notified() => break,
                                    () = push.notified() => {}
                                }
                                let ev = EventEnvelope {
                                    event_id: Uuid::from_u128(0xE001),
                                    stream_id: StreamId::from_u128(STREAM),
                                    sequence: Sequence::new(15),
                                    event_type: String::from("MissionPaused"),
                                    schema_version: 1,
                                    occurred_at: "2026-12-03T12:00:00Z".parse().unwrap(),
                                    recorded_at: "2026-12-03T12:00:00Z".parse().unwrap(),
                                    project_id: Some(ProjectId::from_u128(PROJECT_A)),
                                    aggregate_id: Uuid::from_u128(MISSION_A),
                                    aggregate_revision: Revision::new(2),
                                    actor_ref: String::from("daemon"),
                                    correlation_id: Uuid::from_u128(0xC001),
                                    causation: EventCausation::from_command_receipt(ReceiptId::from_u128(0x9100)),
                                    command_id: None,
                                    payload_hash: Sha256Digest::from_raw_bytes([0u8; 32]),
                                    payload: Map::new(),
                                    sensitivity: Sensitivity::Project,
                                };
                                let frame = SubscribeEventsFrame::Events {
                                    events: vec![ev],
                                    cursor: cursor(15),
                                };
                                write_ipc_frame(&mut stream, serde_json::to_vec(&frame).unwrap()).await;
                                // Maintenir le flux ouvert jusqu'à arrêt simulé du daemon
                                shut_c.notified().await;
                                break;
                            } else if let Ok(q) = from_json_str_strict::<QueryEnvelope>(&txt) {
                                let resp = QueryResponse {
                                    request_id: q.request_id,
                                    result: json!({
                                        "daemon": { "mode": "ready" },
                                        "projects": [],
                                        "missions": [],
                                        "terminals": []
                                    }),
                                    watermark: Some(cursor(14)),
                                };
                                write_ipc_frame(&mut stream, serde_json::to_vec(&resp).unwrap()).await;
                            }
                        }
                    }));
                }
            }
        }
        drop(listener1);
        for h in active_conns {
            let _ = h.await;
        }
    });

    let cfg = ClientConfig::new(socket_path.clone(), ClientKind::Tui, "0.1.0")
        .with_timeouts(Duration::from_secs(2), Duration::from_secs(2));
    let (cmd_tx, cmd_rx) = mpsc::channel::<BackendCommand>(32);
    let (upd_tx, mut upd_rx) = mpsc::channel::<BackendUpdate>(64);
    let worker = tokio::spawn(run_live_backend_io_worker(Some(cfg), cmd_rx, upd_tx));

    let mut state = TuiState::new(TerminalCapabilities::default());
    // 1. Connexion initiale automatique
    let u1 = tokio::time::timeout(Duration::from_secs(3), upd_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(u1, BackendUpdate::Connected { .. }));
    apply_backend_update_with_transport(&mut state, u1, Some(&cmd_tx));
    let u2 = tokio::time::timeout(Duration::from_secs(3), upd_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(u2, BackendUpdate::Lineage { .. }));
    apply_backend_update_with_transport(&mut state, u2, Some(&cmd_tx));
    assert!(matches!(
        state.connection,
        ConnectionBanner::Connected { .. }
    ));

    // 2. Pousser un événement live SubscribeEvents -> EventsBatch -> Query GetOverview & GetStateSnapshot
    tokio::time::sleep(Duration::from_millis(60)).await;
    push_event.notify_waiters();
    let batch = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match upd_rx.recv().await {
                Some(upd @ BackendUpdate::EventsBatch { .. }) => break upd,
                Some(other) => {
                    apply_backend_update_with_transport(&mut state, other, Some(&cmd_tx));
                }
                None => panic!("canal fermé prématurément"),
            }
        }
    })
    .await
    .expect("EventsBatch attendu");
    assert!(matches!(
        &batch,
        BackendUpdate::EventsBatch { count: 1, event_types, .. }
            if event_types == &vec![String::from("MissionPaused")]
    ));
    let (probe_tx, mut probe_rx) = mpsc::channel::<BackendCommand>(16);
    apply_backend_update_with_transport(&mut state, batch, Some(&probe_tx));
    let triggered: Vec<BackendCommand> = std::iter::from_fn(|| probe_rx.try_recv().ok()).collect();
    assert!(
        triggered.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetOverview,
                ..
            }
        )),
        "A05-002 : EventsBatch doit rafraîchir GetOverview en mode Query : {triggered:?}"
    );
    assert!(
        triggered.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetStateSnapshot,
                ..
            }
        )),
        "A05-002 : EventsBatch doit rafraîchir GetStateSnapshot en mode Query (non dédupliqué) : {triggered:?}"
    );

    // 3. Arrêt passif du daemon -> détection automatique Disconnected SANS presser 'r' (A05-001/TUI-008)
    shutdown_epoch1.notify_waiters();
    let _ = server1.await;
    let _ = std::fs::remove_file(&socket_path);
    let disc = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match upd_rx.recv().await {
                Some(upd @ BackendUpdate::Disconnected { .. }) => break upd,
                Some(_) => {}
                None => panic!("canal fermé"),
            }
        }
    })
    .await
    .expect("A05-001/TUI-008 : perte daemon détectée passivement");
    apply_backend_update_with_transport(&mut state, disc, Some(&cmd_tx));
    assert!(
        matches!(state.connection, ConnectionBanner::Disconnected { .. }),
        "A05-001/TUI-008 : la TUI doit basculer immédiatement en Disconnected"
    );

    // 4. Redémarrage du daemon sur le même socket -> reconnexion automatique (A05-001)
    let listener2 = tokio::net::UnixListener::from_std({
        let l = bind_private_unix_listener(&socket_path).expect("listener2");
        l.set_nonblocking(true).unwrap();
        l
    })
    .unwrap();
    let shutdown_epoch2 = Arc::new(Notify::new());
    let restart_shutdown_bg = Arc::clone(&shutdown_epoch2);
    let server2 = tokio::spawn(async move {
        let Ok((mut stream, _)) = listener2.accept().await else {
            return;
        };
        let Some(raw_hello) = read_ipc_frame(&mut stream).await else {
            return;
        };
        let _hello: HelloRequest = from_json_str_strict(&raw_hello).unwrap();
        write_ipc_frame(
            &mut stream,
            serde_json::to_vec(&mock_hello_response()).unwrap(),
        )
        .await;
        restart_shutdown_bg.notified().await;
    });

    let reconn = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match upd_rx.recv().await {
                Some(upd @ BackendUpdate::Connected { .. }) => break upd,
                Some(_) => {}
                None => panic!("canal fermé"),
            }
        }
    })
    .await
    .expect("A05-001 : reconnexion automatique après redémarrage daemon");
    apply_backend_update_with_transport(&mut state, reconn, Some(&cmd_tx));
    assert!(matches!(
        state.connection,
        ConnectionBanner::Connected { .. }
    ));

    drop(cmd_tx);
    shutdown_epoch2.notify_waiters();
    let _ = server2.await;
    let _ = worker.await;
}

#[tokio::test]
async fn t_ux_csv_001_local_csv_repair_modal_fixes_cell_preserves_disk_and_uploads() {
    let dir = local_test_dir("tui-csv-repair").expect("local_test_dir");
    let csv_path = dir.path().join("left.csv");
    let original_disk_csv = "sku,quantite,devise\nitem-1,-5,EUR\n";
    std::fs::write(&csv_path, original_disk_csv).expect("écrire left.csv");

    let mut state = connected_with_snapshot();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);

    // 1. Palette -> Corriger cette valeur (CSV)
    handle_terminal_event(&mut state, ctrl('p'), transport);
    type_str(&mut state, "Corriger cette valeur", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    assert_eq!(state.mode, InputMode::CsvRepair);

    // 2. Charger le CSV par chemin -> doit détecter -5 sur `quantite`
    handle_terminal_event(
        &mut state,
        paste(&csv_path.display().to_string()),
        transport,
    );
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let modal = state.csv_repair_modal.as_ref().expect("modale CSV active");
    assert_eq!(modal.issues.len(), 1, "UX-CSV-001 : anomalie -5 détectée");
    assert_eq!(modal.cursor_row, 0);
    assert_eq!(modal.cursor_col, 1);

    // 3. Corriger la cellule en mémoire `-5` -> `5` sans toucher le fichier disque
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    handle_terminal_event(&mut state, key(KeyCode::Backspace), transport);
    handle_terminal_event(&mut state, key(KeyCode::Backspace), transport);
    type_str(&mut state, "5", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    assert!(
        state.csv_repair_modal.as_ref().unwrap().issues.is_empty(),
        "UX-CSV-001 : anomalie résolue localement"
    );
    assert_eq!(
        std::fs::read_to_string(&csv_path).unwrap(),
        original_disk_csv,
        "UX-CSV-001 : le fichier source sur disque ne doit JAMAIS être modifié"
    );

    // 4. Ctrl+S -> émet UploadAndSendCommand contenant ImportAutomationData + octets RFC 4180 corrigés
    handle_terminal_event(&mut state, ctrl('s'), transport);
    assert_eq!(state.mode, InputMode::Navigation);
    let cmds = drain(&mut cmd_rx);
    let (envelope, payload_bytes) = cmds
        .into_iter()
        .find_map(|c| match c {
            BackendCommand::UploadAndSendCommand {
                envelope,
                payload_bytes,
            } => Some((envelope, payload_bytes)),
            _ => None,
        })
        .expect("UploadAndSendCommand attendu après correction CSV");
    assert_eq!(envelope.command_type, "ImportAutomationData");
    assert!(
        envelope.payload.contains_key("correction_provenance_ref"),
        "UX-CSV-001 : correction_provenance_ref requis dans ImportAutomationData : {:?}",
        envelope.payload
    );
    assert_eq!(
        String::from_utf8(payload_bytes.clone()).unwrap(),
        "sku,quantite,devise\nitem-1,5,EUR\n"
    );

    // 5. Roundtrip complet ClientUploadSegment + CommandEnvelope via run_live_backend_io_worker
    let rdv = dir.path().join("rdv");
    unleash_platform::ensure_private_rendezvous_dir(&rdv).unwrap();
    let sock = rdv.join("d.sock");
    let listener = tokio::net::UnixListener::from_std({
        let l = bind_private_unix_listener(&sock).unwrap();
        l.set_nonblocking(true).unwrap();
        l
    })
    .unwrap();
    let uploaded_bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let uploaded_bg = Arc::clone(&uploaded_bytes);
    let server = tokio::spawn(async move {
        let mut accepted = 0u8;
        while accepted < 2 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            accepted += 1;
            let up = Arc::clone(&uploaded_bg);
            tokio::spawn(async move {
                let Some(h) = read_ipc_frame(&mut stream).await else {
                    return;
                };
                let _hello: HelloRequest = from_json_str_strict(&h).unwrap();
                write_ipc_frame(
                    &mut stream,
                    serde_json::to_vec(&mock_hello_response()).unwrap(),
                )
                .await;
                while let Some(raw) = read_ipc_frame(&mut stream).await {
                    if let Ok(seg) = from_json_str_strict::<ClientUploadSegment>(&raw) {
                        let chunk = seg.decode_and_validate().expect("segment valide");
                        up.lock().unwrap().extend_from_slice(&chunk);
                    } else if let Ok(cmd) = from_json_str_strict::<CommandEnvelope>(&raw) {
                        let rcpt = CommandReceipt {
                            receipt_id: ReceiptId::from_u128(0x9999),
                            command_id: cmd.command_id,
                            accepted_at: "2026-12-03T12:00:00Z".parse().unwrap(),
                            aggregate_id: cmd.aggregate_id,
                            new_revision: Revision::new(1),
                            operation_id: None,
                            state: ReceiptState::Completed,
                            event_cursor: cursor(55),
                            result_ref: None,
                        };
                        write_ipc_frame(&mut stream, serde_json::to_vec(&rcpt).unwrap()).await;
                        break;
                    } else if let Ok(q) = from_json_str_strict::<QueryEnvelope>(&raw) {
                        let resp = QueryResponse {
                            request_id: q.request_id,
                            result: json!({"daemon": {"mode": "ready"}, "projects": [], "missions": [], "terminals": []}),
                            watermark: Some(cursor(54)),
                        };
                        write_ipc_frame(&mut stream, serde_json::to_vec(&resp).unwrap()).await;
                    } else if from_json_str_strict::<SubscribeEventsRequest>(&raw).is_ok() {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        break;
                    }
                }
            });
        }
    });

    let cfg = ClientConfig::new(sock, ClientKind::Tui, "0.1.0");
    let (w_cmd_tx, w_cmd_rx) = mpsc::channel(8);
    let (w_upd_tx, mut w_upd_rx) = mpsc::channel(16);
    let w_handle = tokio::spawn(run_live_backend_io_worker(Some(cfg), w_cmd_rx, w_upd_tx));
    w_cmd_tx
        .send(BackendCommand::UploadAndSendCommand {
            envelope,
            payload_bytes,
        })
        .await
        .unwrap();
    let rcpt = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(BackendUpdate::Receipt { receipt }) = w_upd_rx.recv().await {
                break receipt;
            }
        }
    })
    .await
    .expect("Reçu attendu après upload CSV segmenté");
    assert_eq!(rcpt.state, ReceiptState::Completed);
    assert_eq!(
        String::from_utf8(uploaded_bytes.lock().unwrap().clone()).unwrap(),
        "sku,quantite,devise\nitem-1,5,EUR\n"
    );
    drop(w_cmd_tx);
    let _ = w_handle.await;
    let _ = server.await;
}

#[test]
fn t_tui_010_in_memory_vault_persists_secret_and_emits_set_secret_reference() {
    let vault = Arc::new(InMemorySecretVault::new());
    let mut state = connected_with_snapshot();
    state.set_secret_vault(
        Arc::clone(&vault) as Arc<dyn unleash_tui::secret_vault::SecretVaultBackend>
    );
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let secret_value = "ntn_live_secret_token_éàç";

    handle_terminal_event(&mut state, key(KeyCode::Char('0')), transport);
    let _ = drain(&mut cmd_rx);
    handle_terminal_event(&mut state, key(KeyCode::Char('s')), transport);
    assert_eq!(state.mode, InputMode::SecretEntry);
    handle_terminal_event(&mut state, paste(secret_value), transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);

    let cmds1 = drain(&mut cmd_rx);
    let begin_env = send_commands(&cmds1)
        .into_iter()
        .find(|e| e.command_type == "BeginSecretImport")
        .expect("BeginSecretImport attendu")
        .clone();

    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x9001),
                command_id: begin_env.command_id,
                accepted_at: "2026-12-03T12:00:00Z".parse().unwrap(),
                aggregate_id: begin_env.aggregate_id,
                new_revision: Revision::new(1),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: cursor(60),
                result_ref: Some(format!("secret-import-session:{}", begin_env.aggregate_id)),
            },
        },
        transport,
    );

    let cmds2 = drain(&mut cmd_rx);
    let set_env = send_commands(&cmds2)
        .into_iter()
        .find(|e| e.command_type == "SetSecretReference")
        .expect(
            "TUI-010 : SetSecretReference doit être émis automatiquement après stockage coffre",
        );
    let opaque_ref = set_env
        .payload
        .get("opaque_secret_ref")
        .and_then(|v| v.as_str())
        .expect("opaque_secret_ref présent");
    let parsed_ref = SecretRef::new(opaque_ref.to_owned()).expect("SecretRef valide");
    assert!(
        vault.contains_secret_matching(&parsed_ref, secret_value.as_bytes()),
        "TUI-010 : le secret exact UTF-8 doit être persisté dans le coffre"
    );
    assert!(
        !state.status_line.contains(secret_value)
            && !format!("{:?}", state.spaces.settings).contains(secret_value),
        "TUI-010 : aucune fuite du secret en clair dans status_line ni Debug"
    );
}

#[test]
fn t_a05_005_and_018_ctrl_z_request_and_term_dumb_capabilities() {
    let dumb = TerminalCapabilities::from_env_vars(None, Some("dumb"));
    assert!(
        dumb.no_color && dumb.ascii_only,
        "A05-018 : TERM=dumb => no_color & ascii_only"
    );

    let mut state = connected_with_snapshot();
    handle_terminal_event(&mut state, ctrl('z'), None);
    assert!(
        state.suspend_requested,
        "A05-005 : Ctrl+Z en navigation demande suspension"
    );
    state.suspend_requested = false;
    handle_terminal_event(&mut state, ctrl('c'), None);
    assert!(
        state.should_quit,
        "A05-005 : Ctrl+C demande arrêt propre avec restauration TTY"
    );
}

#[test]
fn t_ux_csv_001_parser_profile_bounds_tracking_and_data_revision_projection() {
    use unleash_protocol::dto::ImportAutomationDataPayload;
    use unleash_tui::spaces::csv_repair::{CsvModalAction, CsvRepairModalState};

    let pid = ProjectId::from_u128(PROJECT_A);

    // 1. Profil rfc4180 + max_rows >= 1 même sans ligne de données
    let mut empty_modal =
        CsvRepairModalState::from_csv_str(Some(pid), "vide.csv", "sku,quantite\n", None).unwrap();
    let CsvModalAction::SubmitUpload {
        envelope: empty_env,
        ..
    } = empty_modal.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
    else {
        panic!("SubmitUpload attendu sur CSV sans anomalie");
    };
    let parsed_empty: ImportAutomationDataPayload =
        serde_json::from_value(serde_json::Value::Object(empty_env.payload.clone()))
            .expect("ImportAutomationDataPayload valide");
    assert_eq!(parsed_empty.parser_profile.as_deref(), Some("rfc4180"));
    assert_eq!(parsed_empty.max_rows, Some(1));

    // 2. Séparateur ';' -> parser_profile csv_semicolon
    let mut semi_modal =
        CsvRepairModalState::from_csv_str(Some(pid), "semi.csv", "sku;quantite\nitem-1;4\n", None)
            .unwrap();
    let CsvModalAction::SubmitUpload {
        envelope: semi_env,
        payload_bytes: semi_bytes,
        ..
    } = semi_modal.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
    else {
        panic!("SubmitUpload attendu pour CSV point-virgule");
    };
    let parsed_semi: ImportAutomationDataPayload =
        serde_json::from_value(serde_json::Value::Object(semi_env.payload))
            .expect("ImportAutomationDataPayload semicolon valide");
    assert_eq!(parsed_semi.parser_profile.as_deref(), Some("csv_semicolon"));
    assert_eq!(
        String::from_utf8(semi_bytes).unwrap(),
        "sku;quantite\nitem-1;4\n"
    );

    // 3. Bornes locales daemon (> 64 colonnes, > 10_000 lignes, > 64 KiB cellule)
    let too_many_cols = (0..65)
        .map(|i| format!("c{i}"))
        .collect::<Vec<_>>()
        .join(",");
    assert!(
        CsvRepairModalState::from_csv_str(
            Some(pid),
            "wide.csv",
            &format!("{too_many_cols}\n"),
            None
        )
        .is_err()
    );
    let mut too_many_rows = String::from("sku\n");
    for i in 0..10_001 {
        let _ = std::fmt::Write::write_fmt(&mut too_many_rows, format_args!("r{i}\n"));
    }
    assert!(
        CsvRepairModalState::from_csv_str(Some(pid), "tall.csv", &too_many_rows, None).is_err()
    );
    let huge_cell = format!("sku,note\n1,{}\n", "x".repeat(65 * 1024));
    assert!(CsvRepairModalState::from_csv_str(Some(pid), "cell.csv", &huge_cell, None).is_err());

    // 4. Projection GetAutomationDataRevision (content_hash + data_revision_id) et TrackedMutation
    let mut state = connected_with_snapshot();
    let (read_tx, mut read_rx) = mpsc::channel::<BackendCommand>(4);
    state.filter_query = "dr-daemon-42".into();
    state.mode = InputMode::Palette;
    state.palette_query = "GetAutomationDataRevision".into();
    state.palette_selected = 0;
    handle_terminal_event(&mut state, key(KeyCode::Enter), Some(&read_tx));
    let BackendCommand::ReadCsvRevision {
        project_id,
        reference,
        ticket,
    } = read_rx.try_recv().unwrap()
    else {
        panic!("Expected correlated CSV read");
    };
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::CsvRevisionRead {
            project_id,
            reference,
            ticket,
            result: Ok((
                json!({
                    "data_revision_id": "dr-daemon-42",
                    "source_binding_id": "sb-1",
                    "parent_data_revision_id": null,
                    "correction_provenance_ref": null,
                    "schema_hash": ZERO_DIGEST,
                    "parser_profile_hash": ZERO_DIGEST,
                    "content_hash": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "row_count": 12,
                    "validation_receipt_id": null,
                    "validation_report_id": null,
                    "created_at_ms": 100
                }),
                Some(cursor(70)),
            )),
        },
        None,
    );
    assert_eq!(
        state.spaces.automations.csv_revision_id.as_deref(),
        Some("dr-daemon-42")
    );
    assert_eq!(
        state.spaces.automations.csv_revision_digest.as_deref(),
        Some("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(8);
    state.csv_repair_modal = Some(
        CsvRepairModalState::from_csv_str(
            Some(pid),
            "ok.csv",
            "sku,quantite\na,2\n",
            state.spaces.automations.csv_revision_id.clone(),
        )
        .unwrap(),
    );
    state.mode = InputMode::CsvRepair;
    handle_terminal_event(&mut state, ctrl('s'), Some(&cmd_tx));
    let sent = drain(&mut cmd_rx);
    assert_eq!(sent.len(), 1);
    assert!(
        state.spaces.automations.tracked_command.is_some(),
        "UX-CSV-001 : UploadAndSendCommand CSV doit enregistrer un TrackedMutation dans Automations"
    );
    let tracked_id = state
        .spaces
        .automations
        .tracked_command
        .as_ref()
        .unwrap()
        .envelope
        .command_id;
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::CommandRefused {
            command_id: tracked_id,
            error: IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                String::from("refus import CSV test"),
                RetryClass::Never,
            )
            .with_command_id(tracked_id),
        },
        Some(&cmd_tx),
    );
    assert!(
        state.status_line.contains("refus import CSV test"),
        "le refus daemon sur l'import CSV doit être affiché à l'utilisateur : {}",
        state.status_line
    );
}

#[test]
fn t_tui_005_ascii_preserves_utf8_business_punctuation_while_folding_chrome() {
    let biz = "Synthèse — flux • détail… · UTF-8";
    let mut state = connected_with_snapshot();
    state.capabilities.ascii_only = true;
    state.spaces.overview.projects[0].name = String::from(biz);
    state.spaces.workspaces.diff_lines = vec![format!("+ // {biz}")];
    state.spaces.workspaces.worktrees = vec![unleash_tui::spaces::workspaces::WorktreeEntry {
        worktree_id: String::from("wt-utf8"),
        workspace_id: None,
        workspace_kind: None,
        branch: String::from("task/utf8"),
        path: String::from(".claude/worktrees/utf8"),
        dirty: unleash_tui::spaces::workspaces::WorktreeCleanliness::Clean,
        head_oid: None,
        ownership: String::from("managed"),
        operations: Vec::new(),
        active_process: false,
        revision: Revision::new(1),
    }];
    state.spaces.workspaces.pane = unleash_tui::spaces::workspaces::WorkspacesPane::Diff;
    state.spaces.conversations.messages = vec![unleash_tui::spaces::conversations::MessageEntry {
        message_id: String::from("m1"),
        author: String::from("agent"),
        body: String::from(biz),
        citations: Vec::new(),
    }];
    state.spaces.conversations.pane =
        unleash_tui::spaces::conversations::ConversationsPane::Messages;
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();

    // 1. Overview : nom projet avec `—`, `…`, `•`, `·` intact, status_line footer 100 % ASCII
    state.status_line = String::from("État prêt — confirmation requise… · step");
    render_once(&mut term, &mut state).unwrap();
    let ov_screen = buffer_text(&term);
    assert!(
        ov_screen.contains(biz),
        "TUI-005 : le nom métier UTF-8 avec — … • · doit rester intact sous --ascii :\n{ov_screen}"
    );
    assert!(
        ov_screen.contains("Etat pret - confirmation requise... | step"),
        "TUI-005 : status_line du footer doit être repliée en ASCII pur :\n{ov_screen}"
    );

    // 2. Workspaces Diff + Integrations : diff avec `—`, `…`, `•`, `·` intact + confirmation 100 % ASCII
    handle_terminal_event(&mut state, key(KeyCode::Char('2')), None);
    state.inspector_open = true;
    handle_terminal_event(&mut state, key(KeyCode::Char('x')), None);
    render_once(&mut term, &mut state).unwrap();
    let ws_screen = buffer_text(&term);
    assert!(
        ws_screen.contains(biz),
        "TUI-005 : le diff Git contenant — … • · doit rester intact :\n{ws_screen}"
    );
    assert!(
        ws_screen.contains("Retirer le worktree gere")
            && !ws_screen.contains("Retirer le worktree géré"),
        "TUI-005 : PendingConfirmation dans integration_lines/footer doit être ASCII pur :\n{ws_screen}"
    );

    // 3. Conversations message UTF-8 intact en mode linéaire + formulaire CommandForm ASCII
    handle_terminal_event(&mut state, key(KeyCode::Char('n')), None);
    handle_terminal_event(&mut state, key(KeyCode::Char('4')), None);
    state.capabilities.linear_reader_mode = true;
    render_once(&mut term, &mut state).unwrap();
    let conv_lin = buffer_text(&term);
    assert!(
        conv_lin.contains(biz),
        "TUI-005 : le message métier — … • · doit rester intact en lecture linéaire :\n{conv_lin}"
    );

    // Ouvrir CreateProject en mode linéaire : chrome formulaire ASCII, valeur saisie UTF-8 intacte
    handle_terminal_event(&mut state, ctrl('p'), None);
    type_str(&mut state, "CreateProject", None);
    handle_terminal_event(&mut state, key(KeyCode::Enter), None);
    handle_terminal_event(&mut state, key(KeyCode::Enter), None);
    handle_terminal_event(&mut state, paste("Nom — spécial • test…"), None);
    handle_terminal_event(&mut state, key(KeyCode::Enter), None);
    handle_terminal_event(&mut state, key(KeyCode::Down), None);
    render_once(&mut term, &mut state).unwrap();
    let form_lin = buffer_text(&term);
    assert!(
        form_lin.contains("Nom — spécial • test…"),
        "TUI-005 : la valeur utilisateur du formulaire avec — … • doit rester intacte :\n{form_lin}"
    );
    assert!(
        !form_lin.contains("Créer") && !form_lin.contains("Libellé"),
        "TUI-005 : le chrome du formulaire linéaire doit être ASCII pur :\n{form_lin}"
    );
}

#[test]
fn t_tui_003_palette_save_guided_draft_preserves_all_9_fields_and_syncs_state() {
    let mut state = connected_with_snapshot();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let draft_id = Uuid::from_u128(0xFEED_7777);

    let mut params = Map::new();
    params.insert(String::from("threshold"), json!(42));
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupDraft,
            project_id: None,
            result: json!({
                "draft_id": draft_id.to_string(),
                "template_id": "template.reconcile-csv",
                "name": "Nom initial CAS",
                "goal": "Objectif initial CAS",
                "completion_criteria": ["crit1", "crit2"],
                "sources": ["src_a.csv", "src_b.csv"],
                "model_policy": "allowed_bounded",
                "parameters": params,
                "provider_profile_ref": "prof-1",
                "budget_micros": 50000,
                "policy_refs": ["pol-1", "pol-2"],
                "revision": 3
            }),
            watermark: Some(cursor(71)),
        },
        transport,
    );

    // Ouvrir SaveGuidedSetupDraft directement depuis la Palette (Ctrl+P)
    handle_terminal_event(&mut state, ctrl('p'), transport);
    type_str(&mut state, "SaveGuidedSetupDraft", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let drawer = state
        .command_drawer
        .as_ref()
        .expect("Tiroir SaveGuidedSetupDraft attendu");
    for expected_key in [
        "draft_id",
        "name",
        "goal",
        "completion_criteria",
        "sources",
        "model_policy",
        "parameters",
        "provider_profile_ref",
        "budget_micros",
        "policy_refs",
    ] {
        assert!(
            drawer.fields.iter().any(|f| f.key == expected_key),
            "TUI-003 : le formulaire Palette SaveGuidedSetupDraft doit exposer {expected_key}"
        );
    }

    // Modifier `name` (champ 1) sans perdre les 8 autres champs, puis soumettre (Ctrl+S)
    handle_terminal_event(&mut state, key(KeyCode::Down), transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    for _ in 0..20 {
        handle_terminal_event(&mut state, key(KeyCode::Backspace), transport);
    }
    type_str(&mut state, "Nom Palette Maj", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    handle_terminal_event(&mut state, ctrl('s'), transport);

    let cmds = drain(&mut cmd_rx);
    let save_env = send_commands(&cmds)
        .into_iter()
        .find(|e| e.command_type == "SaveGuidedSetupDraft")
        .expect("SaveGuidedSetupDraft attendu")
        .clone();
    assert_eq!(
        save_env.payload.get("name"),
        Some(&json!("Nom Palette Maj"))
    );
    assert_eq!(
        save_env.payload.get("completion_criteria"),
        Some(&json!(["crit1", "crit2"]))
    );
    assert_eq!(
        save_env.payload.get("sources"),
        Some(&json!(["src_a.csv", "src_b.csv"]))
    );
    assert_eq!(
        save_env.payload.get("parameters"),
        Some(&json!({"threshold": 42}))
    );
    assert_eq!(
        save_env.payload.get("provider_profile_ref"),
        Some(&json!("prof-1"))
    );
    assert_eq!(save_env.payload.get("budget_micros"), Some(&json!(50000)));
    assert_eq!(
        save_env.payload.get("policy_refs"),
        Some(&json!(["pol-1", "pol-2"]))
    );

    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x9003),
                command_id: save_env.command_id,
                accepted_at: "2026-12-03T12:00:00Z".parse().unwrap(),
                aggregate_id: draft_id,
                new_revision: Revision::new(4),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: cursor(72),
                result_ref: None,
            },
        },
        transport,
    );
    let synced = state.spaces.overview_meta.guided_draft.as_ref().unwrap();
    assert_eq!(synced.name, "Nom Palette Maj");
    assert_eq!(synced.completion_criteria, vec!["crit1", "crit2"]);
    assert_eq!(synced.sources, vec!["src_a.csv", "src_b.csv"]);
    assert_eq!(synced.budget_micros, Some(50000));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_live_backend_io_worker_cancel_safe_reader_and_transient_subscription_retry() {
    let dir = local_test_dir("g0011-e-sub-retry").expect("local_test_dir");
    let rdv = dir.path().join("rdv");
    unleash_platform::ensure_private_rendezvous_dir(&rdv).expect("rdv");
    let socket_path = rdv.join("daemon.sock");
    let listener = tokio::net::UnixListener::from_std({
        let l = bind_private_unix_listener(&socket_path).expect("listener");
        l.set_nonblocking(true).unwrap();
        l
    })
    .unwrap();

    let sub_attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sub_attempts_srv = Arc::clone(&sub_attempts);
    let shutdown = Arc::new(Notify::new());
    let shutdown_srv = Arc::clone(&shutdown);

    let server = tokio::spawn(async move {
        loop {
            tokio::select! {
                () = shutdown_srv.notified() => break,
                accepted = listener.accept() => {
                    let Ok((mut stream, _)) = accepted else {
                        break;
                    };
                    let attempts = Arc::clone(&sub_attempts_srv);
                    let shut = Arc::clone(&shutdown_srv);
                    tokio::spawn(async move {
                        let Some(raw_hello) = read_ipc_frame(&mut stream).await else {
                            return;
                        };
                        let _hello: HelloRequest = from_json_str_strict(&raw_hello).unwrap();
                        write_ipc_frame(&mut stream, serde_json::to_vec(&mock_hello_response()).unwrap()).await;

                        while let Some(raw) = read_ipc_frame(&mut stream).await {
                            if let Ok(q) = from_json_str_strict::<QueryEnvelope>(&raw) {
                                let resp = QueryResponse {
                                    request_id: q.request_id,
                                    result: json!({"status": "ok", "projects": [], "missions": []}),
                                    watermark: Some(cursor(80)),
                                };
                                write_ipc_frame(&mut stream, serde_json::to_vec(&resp).unwrap()).await;
                            } else if from_json_str_strict::<SubscribeEventsRequest>(&raw).is_ok() {
                                let attempt = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                                if attempt == 1 {
                                    // Échec transitoire sur la 1ère ouverture de souscription
                                    let err = IpcError::new(
                                        ErrorCode::InvalidArgument,
                                        None,
                                        String::from("subscribe transitoire"),
                                        RetryClass::AfterBackoff,
                                    );
                                    write_ipc_frame(&mut stream, serde_json::to_vec(&err).unwrap()).await;
                                    break;
                                }
                                // Sur la 2e ouverture, scinder la 1ère trame (4 octets de taille d'abord,
                                // puis pause 700ms pendant que Query & heartbeat tournent) pour prouver
                                // l'absence de corruption à mi-trame via la tâche dédiée cancel-safe.
                                for (idx, seq) in [81u64, 82u64].into_iter().enumerate() {
                                    let frame = SubscribeEventsFrame::Events {
                                        events: vec![EventEnvelope {
                                            event_id: Uuid::from_u128(0xCAFE_0000 + u128::from(seq)),
                                            stream_id: StreamId::from_u128(STREAM),
                                            sequence: Sequence::new(seq),
                                            event_type: String::from("MissionResumed"),
                                            schema_version: 1,
                                            occurred_at: "2026-12-03T12:00:00Z".parse().unwrap(),
                                            recorded_at: "2026-12-03T12:00:00Z".parse().unwrap(),
                                            project_id: None,
                                            aggregate_id: Uuid::from_u128(MISSION_A),
                                            aggregate_revision: Revision::new(2),
                                            actor_ref: String::from("daemon"),
                                            correlation_id: Uuid::from_u128(0xC001),
                                            causation: EventCausation::from_command_receipt(ReceiptId::from_u128(0x9100)),
                                            command_id: None,
                                            payload_hash: Sha256Digest::from_raw_bytes([0u8; 32]),
                                            sensitivity: Sensitivity::Public,
                                            payload: Map::new(),
                                        }],
                                        cursor: cursor(seq),
                                    };
                                    let bytes = serde_json::to_vec(&frame).unwrap();
                                    if idx == 0 {
                                        let len = u32::try_from(bytes.len()).unwrap();
                                        let _ = stream.write_all(&len.to_be_bytes()).await;
                                        let _ = stream.flush().await;
                                        tokio::time::sleep(Duration::from_millis(700)).await;
                                        let _ = stream.write_all(&bytes).await;
                                        let _ = stream.flush().await;
                                    } else {
                                        write_ipc_frame(&mut stream, bytes).await;
                                    }
                                }
                                shut.notified().await;
                                break;
                            }
                        }
                    });
                }
            }
        }
    });

    let cfg = ClientConfig::new(socket_path, ClientKind::Tui, "0.1.0");
    let (cmd_tx, cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let (upd_tx, mut upd_rx) = mpsc::channel::<BackendUpdate>(64);
    let worker = tokio::spawn(run_live_backend_io_worker(Some(cfg), cmd_rx, upd_tx));

    // Attendre Connected, puis envoyer plusieurs Query pendant le backoff & l'attente de trame
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(BackendUpdate::Connected { .. }) = upd_rx.recv().await {
                break;
            }
        }
    })
    .await
    .expect("Connected attendu");

    for _ in 0..3 {
        let _ = cmd_tx
            .send(BackendCommand::Query {
                operation: OperationName::GetOverview,
                project_id: None,
                payload: Map::new(),
            })
            .await;
    }

    let mut received_batches = 0usize;
    let mut disconnected_count = 0usize;
    tokio::time::timeout(Duration::from_secs(4), async {
        while received_batches < 2 {
            match upd_rx.recv().await {
                Some(BackendUpdate::EventsBatch { event_types, .. }) => {
                    assert_eq!(event_types, vec![String::from("MissionResumed")]);
                    received_batches += 1;
                }
                Some(BackendUpdate::Disconnected { .. }) => disconnected_count += 1,
                Some(_) => {}
                None => panic!("canal fermé prématurément"),
            }
        }
    })
    .await
    .expect("A05-001/002 : la réouverture auto après échec transitoire doit livrer les 2 lots sans corruption de cadrage");
    assert_eq!(
        disconnected_count, 0,
        "A05-001 : un échec transitoire de SubscribeEvents ne doit pas déconnecter le transport principal"
    );
    assert!(
        sub_attempts.load(std::sync::atomic::Ordering::SeqCst) >= 2,
        "au moins 2 tentatives SubscribeEvents attendues après échec transitoire"
    );

    shutdown.notify_waiters();
    drop(cmd_tx);
    let _ = worker.await;
    let _ = server.await;
}

#[test]
fn t_tui_010_empty_secret_and_blocked_dispatch_clear_completed_tracker() {
    let vault = Arc::new(InMemorySecretVault::new());
    let mut state = connected_with_snapshot();
    state.set_secret_vault(
        Arc::clone(&vault) as Arc<dyn unleash_tui::secret_vault::SecretVaultBackend>
    );
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();

    // 1. Effectuer un import réussi jusqu'à SetSecretReference `[OK] reçu completed`.
    handle_terminal_event(&mut state, key(KeyCode::Char('0')), transport);
    let _ = drain(&mut cmd_rx);
    handle_terminal_event(&mut state, key(KeyCode::Char('s')), transport);
    handle_terminal_event(&mut state, paste("tok_first_ok"), transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let cmds1 = drain(&mut cmd_rx);
    let begin_env = send_commands(&cmds1)
        .into_iter()
        .find(|e| e.command_type == "BeginSecretImport")
        .expect("BeginSecretImport attendu")
        .clone();
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x9010),
                command_id: begin_env.command_id,
                accepted_at: "2026-12-03T12:00:00Z".parse().unwrap(),
                aggregate_id: begin_env.aggregate_id,
                new_revision: Revision::new(1),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: cursor(90),
                result_ref: Some(format!("secret-import-session:{}", begin_env.aggregate_id)),
            },
        },
        transport,
    );
    let cmds2 = drain(&mut cmd_rx);
    let set_env = send_commands(&cmds2)
        .into_iter()
        .find(|e| e.command_type == "SetSecretReference")
        .expect("SetSecretReference attendu")
        .clone();
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x9011),
                command_id: set_env.command_id,
                accepted_at: "2026-12-03T12:00:01Z".parse().unwrap(),
                aggregate_id: set_env.aggregate_id,
                new_revision: Revision::new(1),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: cursor(91),
                result_ref: None,
            },
        },
        transport,
    );
    assert!(
        state
            .spaces
            .settings
            .tracked_command
            .as_ref()
            .is_some_and(|t| t.status_line().contains("[OK] reçu completed")),
        "précondition : SetSecretReference terminé"
    );
    let completed_tracker = state.spaces.settings.tracked_command.clone();

    // 2. Rejet local sur tampon vide : l'ancien `[OK] reçu completed` doit disparaître
    //    et `last_secret_error` doit s'afficher dans Settings.
    handle_terminal_event(&mut state, key(KeyCode::Char('s')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    render_once(&mut term, &mut state).unwrap();
    let empty_screen = buffer_text(&term);
    assert!(
        state.spaces.settings.tracked_command.is_none(),
        "tampon vide doit effacer l'ancien tracked_command"
    );
    assert!(
        !empty_screen.contains("[OK] reçu completed") && empty_screen.contains("[BLOQUE]"),
        "tampon vide : Settings ne doit pas conserver [OK] reçu completed et doit afficher [BLOQUE] :\n{empty_screen}"
    );

    // 3. Rejet sur DispatchAttempt::Blocked (hors ligne après saisie) : même garantie.
    state.spaces.settings.tracked_command = completed_tracker;
    handle_terminal_event(&mut state, key(KeyCode::Char('s')), transport);
    handle_terminal_event(&mut state, paste("tok_offline_99"), transport);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Disconnected {
            reason: String::from("daemon absent"),
        },
        transport,
    );
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    render_once(&mut term, &mut state).unwrap();
    let blocked_screen = buffer_text(&term);
    assert!(
        state.spaces.settings.tracked_command.is_none(),
        "DispatchAttempt::Blocked doit effacer l'ancien tracked_command"
    );
    assert!(
        !blocked_screen.contains("[OK] reçu completed") && blocked_screen.contains("[BLOQUE]"),
        "DispatchAttempt::Blocked : Settings ne doit pas conserver [OK] reçu completed et doit afficher [BLOQUE] :\n{blocked_screen}"
    );
}

#[tokio::test]
async fn bug_p1_10_live_worker_bootstraps_snapshot_and_resync_emits_snapshot() {
    let dir = local_test_dir("tui-bug-p1-10").expect("local_test_dir");
    let rdv = dir.path().join("rdv");
    unleash_platform::ensure_private_rendezvous_dir(&rdv).unwrap();
    let socket_path = rdv.join("daemon.sock");
    let listener = tokio::net::UnixListener::from_std({
        let l = bind_private_unix_listener(&socket_path).expect("listener");
        l.set_nonblocking(true).unwrap();
        l
    })
    .unwrap();

    let observed_after_seqs = Arc::new(Mutex::new(Vec::<u64>::new()));
    let observed_bg = Arc::clone(&observed_after_seqs);
    let snap_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let snap_bg = Arc::clone(&snap_calls);
    let sub_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sub_bg = Arc::clone(&sub_calls);
    let shutdown = Arc::new(Notify::new());
    let shut_bg = Arc::clone(&shutdown);

    let server = tokio::spawn(async move {
        let mut conns = Vec::new();
        loop {
            tokio::select! {
                () = shut_bg.notified() => break,
                accepted = listener.accept() => {
                    let Ok((mut stream, _)) = accepted else { break; };
                    let obs = Arc::clone(&observed_bg);
                    let snaps = Arc::clone(&snap_bg);
                    let subs = Arc::clone(&sub_bg);
                    let shut_c = Arc::clone(&shut_bg);
                    conns.push(tokio::spawn(async move {
                        let Some(raw_hello) = read_ipc_frame(&mut stream).await else { return; };
                        let _hello: HelloRequest = from_json_str_strict(&raw_hello).unwrap();
                        write_ipc_frame(&mut stream, serde_json::to_vec(&mock_hello_response()).unwrap()).await;
                        while let Some(raw) = read_ipc_frame(&mut stream).await {
                            if let Ok(q) = from_json_str_strict::<QueryEnvelope>(&raw) {
                                let idx = snaps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                let seq = if idx == 0 { 40 } else { 50 };
                                let tag = if idx == 0 { "init-snap" } else { "resync-snap" };
                                let resp = QueryResponse {
                                    request_id: q.request_id,
                                    result: json!({
                                        "daemon": {"mode": "ready"},
                                        "projects": [{"project_id": Uuid::from_u128(PROJECT_A).to_string(), "name": tag, "state": "active", "revision": 1}],
                                        "missions": [],
                                        "terminals": []
                                    }),
                                    watermark: Some(cursor(seq)),
                                };
                                write_ipc_frame(&mut stream, serde_json::to_vec(&resp).unwrap()).await;
                            } else if let Ok(sub) = from_json_str_strict::<SubscribeEventsRequest>(&raw) {
                                obs.lock().unwrap().push(sub.after_sequence.as_u64());
                                let sub_idx = subs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                if sub_idx == 0 {
                                    let frame = SubscribeEventsFrame::ResyncRequired {
                                        stream_id: StreamId::from_u128(STREAM),
                                        current_watermark: cursor(45),
                                        reason: String::from("cursor pruned"),
                                    };
                                    write_ipc_frame(&mut stream, serde_json::to_vec(&frame).unwrap()).await;
                                    break;
                                }
                                shut_c.notified().await;
                                break;
                            }
                        }
                    }));
                }
            }
        }
        for c in conns {
            let _ = c.await;
        }
    });

    let cfg = ClientConfig::new(socket_path, ClientKind::Tui, "0.1.0");
    let (cmd_tx, cmd_rx) = mpsc::channel::<BackendCommand>(8);
    let (upd_tx, mut upd_rx) = mpsc::channel::<BackendUpdate>(32);
    let worker = tokio::spawn(run_live_backend_io_worker(Some(cfg), cmd_rx, upd_tx));

    let mut snap_tags = Vec::new();
    tokio::time::timeout(Duration::from_secs(4), async {
        while snap_tags.len() < 2 {
            if let Some(BackendUpdate::QueryAnswered {
                operation: OperationName::GetStateSnapshot,
                result,
                ..
            }) = upd_rx.recv().await
                && let Some(name) = result["projects"][0]["name"].as_str()
            {
                snap_tags.push(name.to_owned());
            }
        }
    })
    .await
    .expect("snapshots initial et resync attendus");
    assert_eq!(snap_tags, vec!["init-snap", "resync-snap"]);

    // Attendre que la seconde souscription soit bien reçue avec after_sequence == 50
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if observed_after_seqs.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("seconde souscription attendue");
    assert_eq!(*observed_after_seqs.lock().unwrap(), vec![40, 50]);

    shutdown.notify_waiters();
    drop(cmd_tx);
    let _ = worker.await;
    let _ = server.await;
}
