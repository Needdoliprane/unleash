// SPDX-License-Identifier: Apache-2.0
//! Tests TDD de remédiation UX/Contrat/Accessibilité TUI (`W3E`, `g0009-audit`):
//! - `V1-05` : fenêtre curseur horizontale UTF-8 à `80×24`/`140×40` & bordures ASCII pures.
//! - `V1-06` & `S-01` : guidage français Q-20 (`Étape X/5`) en 80 cols, récupération au premier refus périmé
//!   (y compris sans `current_revision`), reprise/cache de brouillon & préservation des modifications locales.
//! - `V1-02` & `V1-03` : préservation de saisie terminal sur erreur/annulation/refus + suivi de reçu,
//!   et sélection/statut de validation/confirmation explicite de restauration pour sauvegardes.
//! - `V1-07` & `V1-08` : parité des raccourcis `1..0`, saisie littérale dans les formulaires, retour `Esc`,
//!   hiérarchie visuelle OVPT et lisibilité `NO_COLOR`.
//! - `V1-09`, `S-02`, `S-03`, `S-04` : édition contextuelle projet/goal pré-remplie, approbations lisibles
//!   sans recopie de digest + champs `AI-Guard`, connecteurs canoniques (`status`/`consented_scopes`) + nom projet,
//!   et `Activity`/`Runs` reliés à `SearchEvents` + coût (`Coût inconnu`) + conservation de sélection.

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
use ratatui::style::{Color, Modifier};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use unleash_domain::{
    AuthorityGeneration, CommandId, MissionId, ProjectId, ReceiptId, Revision, RunId, RunState,
    Sequence, StreamId,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, IpcError, OperationName, ReasonCode,
    ReceiptState, RetryClass, RunCoverageStatus, RunListEntry, RunPage, RunPageCoverage,
    RunPurpose,
};
use unleash_tui::spaces::command_form::FieldKind;
use unleash_tui::spaces::parity::TUI_SPACES;
use unleash_tui::spaces::settings::SettingsPane;
use unleash_tui::spaces::terminals::TerminalsPane;
use unleash_tui::{
    BackendCommand, BackendUpdate, InputMode, Space, TerminalCapabilities, TuiState,
    WorkflowsSubView, apply_backend_update_with_transport, handle_terminal_event, render_once,
};
use uuid::Uuid;

const LINEAGE: u128 = 0x0000_0000_0000_4000_8000_0000_0000_0100;
const PROJECT_A: u128 = 0xa73b_59d2_4579_4abc_a6b6_6e17_f1e8_0ea0;
const PROJECT_B: u128 = 0xb84c_6ae3_568a_4bcd_b7c7_7f28_02f9_1fb1;
const MISSION_A: u128 = 0x15f6_5a93_7bdc_4276_bb74_2bf8_830b_5b57;
const GOAL_A: u128 = 0x2222_3333_4444_4555_8666_7777_8888_9999;
const STREAM: u128 = 0x0202_0000_0000_0000_0000_0000_0000_0001;
const ZERO_DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
const ALT_DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

fn type_str(state: &mut TuiState, text: &str, transport: Option<&mpsc::Sender<BackendCommand>>) {
    for ch in text.chars() {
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

fn receipt_with_state(
    command_id: CommandId,
    aggregate_id: Uuid,
    revision: u64,
    seq: u64,
    state: ReceiptState,
    result_ref: Option<String>,
) -> BackendUpdate {
    BackendUpdate::Receipt {
        receipt: CommandReceipt {
            receipt_id: ReceiptId::from_u128(0x9000 + u128::from(seq)),
            command_id,
            accepted_at: "2026-12-02T12:00:00Z".parse().unwrap(),
            aggregate_id,
            new_revision: Revision::new(revision),
            operation_id: None,
            state,
            event_cursor: cursor(seq),
            result_ref,
        },
    }
}

fn connected_state(caps: TerminalCapabilities) -> TuiState {
    let mut state = TuiState::new(caps);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Connected { cursor: None },
        None,
    );
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::Lineage {
            authority_generation: AuthorityGeneration::from_u128(LINEAGE),
        },
        None,
    );
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetStateSnapshot,
            project_id: None,
            result: json!({
                "daemon": {
                    "authority_generation": AuthorityGeneration::from_u128(LINEAGE).to_string(),
                    "mode": "ready"
                },
                "projects": [
                    {
                        "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                        "name": "Projet Principal",
                        "state": "active",
                        "revision": 3
                    },
                    {
                        "project_id": Uuid::from_u128(PROJECT_B).to_string(),
                        "name": "Projet Secondaire",
                        "state": "active",
                        "revision": 2
                    }
                ],
                "missions": [
                    {
                        "mission_id": Uuid::from_u128(MISSION_A).to_string(),
                        "goal_id": Uuid::from_u128(GOAL_A).to_string(),
                        "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                        "state": "active",
                        "revision": 4
                    }
                ],
                "terminals": { "items": [], "truncated": false }
            }),
            watermark: Some(cursor(1)),
        },
        None,
    );
    state
}

fn next_sent_command(rx: &mut mpsc::Receiver<BackendCommand>) -> CommandEnvelope {
    let cmds = drain(rx);
    let sent: Vec<CommandEnvelope> = cmds
        .into_iter()
        .filter_map(|c| match c {
            BackendCommand::SendCommand { envelope } => Some(envelope),
            _ => None,
        })
        .collect();
    assert_eq!(
        sent.len(),
        1,
        "exactement une mutation attendue, trouvé : {sent:?}"
    );
    sent.into_iter().next().unwrap()
}

// ---------------------------------------------------------------------------
// V1-05 : Fenêtre horizontale curseur UTF-8 (80×24 & 140×40) & mode ASCII pur
// ---------------------------------------------------------------------------

#[test]
fn v1_05_command_form_long_utf8_path_cursor_window_80x24_and_140x40_color_and_no_color() {
    let long_utf8_path = "/Volumes/équipes/données_2026/archives_très_profondes/département_comptabilité/rapprochement_mensuel_éàç_v2.csv";
    assert!(long_utf8_path.chars().count() > 100);

    for no_color in [false, true] {
        for (width, height) in [(80u16, 24u16), (140u16, 40u16)] {
            let mut state = connected_state(TerminalCapabilities {
                no_color,
                ascii_only: false,
                enable_mouse: false,
                linear_reader_mode: false,
            });
            let (cmd_tx, _cmd_rx) = mpsc::channel::<BackendCommand>(8);
            let transport = Some(&cmd_tx);

            // Ouvrir Q-20 ('g') -> Éditeur ('e') -> champ Sources (index 3) -> saisir un long chemin UTF-8
            handle_terminal_event(&mut state, key(KeyCode::Char('g')), transport);
            handle_terminal_event(&mut state, key(KeyCode::Char('e')), transport);
            for _ in 0..3 {
                handle_terminal_event(&mut state, key(KeyCode::Down), transport);
            }
            handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
            assert!(
                state.command_drawer.as_ref().unwrap().editing_field,
                "le champ Sources doit être en saisie active"
            );

            handle_terminal_event(
                &mut state,
                Event::Paste(long_utf8_path.to_owned()),
                transport,
            );
            type_str(&mut state, "XYZ", transport);

            let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
            render_once(&mut term, &mut state).unwrap();
            let rendered_tail = buffer_text(&term);
            assert!(
                rendered_tail.contains("v2.csvXYZ_"),
                "[{width}x{height} no_color={no_color}] la queue saisie + curseur '_' doivent être visibles :\n{rendered_tail}"
            );
            if width == 80 {
                assert!(
                    rendered_tail.contains('<') || rendered_tail.contains('…'),
                    "un marqueur de débordement gauche doit signaler le scroll horizontal en 80x24 :\n{rendered_tail}"
                );
            }

            // Retour arrière à la fin du chemin long : doit rester visible et supprimer 'Z'
            handle_terminal_event(&mut state, key(KeyCode::Backspace), transport);
            render_once(&mut term, &mut state).unwrap();
            let after_bs = buffer_text(&term);
            assert!(
                after_bs.contains("v2.csvXY_"),
                "[{width}x{height} no_color={no_color}] après Backspace, la queue éditée + curseur doivent rester visibles :\n{after_bs}"
            );
            assert!(
                !after_bs.contains("v2.csvXYZ"),
                "le caractère supprimé ne doit plus apparaître"
            );

            // Déplacement curseur à gauche puis insertion milieu de queue sans panique UTF-8
            handle_terminal_event(&mut state, key(KeyCode::Left), transport);
            handle_terminal_event(&mut state, key(KeyCode::Left), transport);
            type_str(&mut state, "é", transport);
            render_once(&mut term, &mut state).unwrap();
            let after_mid = buffer_text(&term);
            assert!(
                after_mid.contains("v2.csvé") && after_mid.contains("XY"),
                "[{width}x{height}] l'édition multi-octet au curseur doit rester visible :\n{after_mid}"
            );
        }
    }
}

#[test]
fn v1_05_ascii_mode_zero_unicode_box_drawing_preserving_french_business_text() {
    for (width, height) in [(80u16, 24u16), (120u16, 40u16)] {
        let mut state = connected_state(TerminalCapabilities {
            no_color: false,
            ascii_only: true,
            enable_mouse: false,
            linear_reader_mode: false,
        });
        let (cmd_tx, _cmd_rx) = mpsc::channel::<BackendCommand>(16);
        let transport = Some(&cmd_tx);
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();

        // 1. Overview Q-20 + texte métier accentué (nom projet utilisateur conservé en UTF-8 même sous --ascii)
        if let Some(proj) = state.spaces.overview.projects.first_mut() {
            proj.name = String::from("Données métier éàç");
        }
        handle_terminal_event(&mut state, key(KeyCode::Char('g')), transport);
        render_once(&mut term, &mut state).unwrap();
        let q20_screen = buffer_text(&term);

        // 2. Éditeur Q-20 ouvert en superposition
        handle_terminal_event(&mut state, key(KeyCode::Char('e')), transport);
        render_once(&mut term, &mut state).unwrap();
        let drawer_screen = buffer_text(&term);
        handle_terminal_event(&mut state, key(KeyCode::Esc), transport);

        // 3. Skills Studio (avec TuiEditor numéroté)
        handle_terminal_event(&mut state, key(KeyCode::Char('6')), transport);
        render_once(&mut term, &mut state).unwrap();
        let studio_screen = buffer_text(&term);

        // 4. Activity PTY attaché
        apply_backend_update_with_transport(
            &mut state,
            BackendUpdate::QueryAnswered {
                operation: OperationName::ListProcesses,
                project_id: None,
                result: json!({
                    "processes": [{
                        "terminal_id": Uuid::from_u128(0xABCD_0001).to_string(),
                        "process_run_uuid": Uuid::from_u128(0xABCD_0002).to_string(),
                        "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                        "generation": 1,
                        "state": "running",
                        "lease_state": "held",
                        "lease_id": Uuid::from_u128(0xABCD_0003).to_string(),
                        "resource_fence": 2,
                        "next_input_seq": 1,
                        "revision": 1
                    }]
                }),
                watermark: Some(cursor(2)),
            },
            transport,
        );
        handle_terminal_event(&mut state, key(KeyCode::Char('8')), transport);
        handle_terminal_event(&mut state, key(KeyCode::Char('a')), transport);
        state.pty.process_output(b"Pret en francais: Etape ok\r\n");
        render_once(&mut term, &mut state).unwrap();
        let pty_screen = buffer_text(&term);

        for (label, screen) in [
            ("q20", &q20_screen),
            ("drawer", &drawer_screen),
            ("studio", &studio_screen),
            ("pty", &pty_screen),
        ] {
            let bad_box_chars: Vec<char> = screen
                .chars()
                .filter(|c| ('\u{2500}'..='\u{257F}').contains(c))
                .collect();
            assert!(
                bad_box_chars.is_empty(),
                "[{width}x{height} {label}] --ascii ne doit émettre AUCUN dessin de boîte Unicode : {bad_box_chars:?}\n{screen}"
            );
            assert!(
                !screen.contains('·')
                    && !screen.contains('…')
                    && !screen.contains('•')
                    && !screen.contains('–'),
                "[{width}x{height} {label}] séparateur/ellipse/puce Unicode indésirable en --ascii :\n{screen}"
            );
            assert!(
                screen.contains('+') && screen.contains('-') && screen.contains('|'),
                "[{width}x{height} {label}] bordures ASCII (+, -, |) attendues :\n{screen}"
            );
        }
        assert!(
            q20_screen.contains("Etape") && q20_screen.contains("Preparer"),
            "TUI-005/A05-006 : chrome Q-20 STRICTEMENT ASCII sous --ascii :\n{q20_screen}"
        );
        assert!(
            q20_screen.contains("Données métier éàç"),
            "texte métier français accentué conservé en --ascii :\n{q20_screen}"
        );
    }
}

// ---------------------------------------------------------------------------
// V1-06 & S-01 : Q-20 guidage français 80x24, premier refus périmé, reprise brouillon
// ---------------------------------------------------------------------------

#[test]
fn v1_06_s01_q20_french_steps_80x24_first_refusal_recovery_and_draft_resume() {
    let mut state = connected_state(TerminalCapabilities::default());
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(32);
    let transport = Some(&cmd_tx);
    let mut term80 = Terminal::new(TestBackend::new(80, 24)).unwrap();

    // 1. Ouvrir Q-20 en 80x24 : étape claire en français, verbes utilisateurs, raccourcis exacts
    handle_terminal_event(&mut state, key(KeyCode::Char('g')), transport);
    render_once(&mut term80, &mut state).unwrap();
    let step1_screen = buffer_text(&term80);
    assert!(
        step1_screen.contains("Étape 1/5"),
        "étape Q-20 claire attendue en 80x24 :\n{step1_screen}"
    );
    assert!(
        step1_screen.contains("Préparer une automatisation"),
        "libellé utilisateur attendu :\n{step1_screen}"
    );
    assert!(
        step1_screen.contains("Rapprocher deux fichiers CSV"),
        "titre français recommandé attendu :\n{step1_screen}"
    );

    // Créer -> Enregistrer -> Valider -> Prévisualiser -> Appliquer
    handle_terminal_event(&mut state, key(KeyCode::Char('n')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let create_env = next_sent_command(&mut cmd_rx);
    let draft_id = create_env.aggregate_id;

    apply_backend_update_with_transport(
        &mut state,
        receipt_with_state(
            create_env.command_id,
            draft_id,
            1,
            10,
            ReceiptState::Completed,
            None,
        ),
        transport,
    );
    let _ = drain(&mut cmd_rx);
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
                "content_hash": ZERO_DIGEST,
                "state": "draft",
                "revision": 1
            }),
            watermark: Some(cursor(11)),
        },
        transport,
    );

    // Éditer sources & critères pour vérifier la persistance à la reprise
    handle_terminal_event(&mut state, key(KeyCode::Char('e')), transport);
    for _ in 0..2 {
        handle_terminal_event(&mut state, key(KeyCode::Down), transport);
    }
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    type_str(&mut state, ", journal vérifié", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    handle_terminal_event(&mut state, key(KeyCode::Down), transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    type_str(&mut state, "export_a.csv, export_b.csv", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);

    // Enregistrer ('w' -> 'y')
    handle_terminal_event(&mut state, key(KeyCode::Char('w')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let save_env = next_sent_command(&mut cmd_rx);
    apply_backend_update_with_transport(
        &mut state,
        receipt_with_state(
            save_env.command_id,
            draft_id,
            2,
            12,
            ReceiptState::Completed,
            None,
        ),
        transport,
    );
    let _ = drain(&mut cmd_rx);

    // Valider ('t' -> 'y')
    handle_terminal_event(&mut state, key(KeyCode::Char('t')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let val_env = next_sent_command(&mut cmd_rx);
    let val_id = Uuid::from_u128(0xABCD_1001);
    apply_backend_update_with_transport(
        &mut state,
        receipt_with_state(
            val_env.command_id,
            draft_id,
            2,
            13,
            ReceiptState::Completed,
            Some(format!("guided-validation:{val_id}")),
        ),
        transport,
    );
    let _ = drain(&mut cmd_rx);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupValidation,
            project_id: None,
            result: json!({
                "validation_id": val_id.to_string(),
                "draft_id": draft_id.to_string(),
                "draft_revision": 2,
                "content_hash": ALT_DIGEST,
                "template_version_id": "template.reconcile-csv@1",
                "status": "valid",
                "diagnostics": [],
                "missing_prerequisites": []
            }),
            watermark: Some(cursor(14)),
        },
        transport,
    );

    // Prévisualiser ('p') -> Etape 5/5 prête : affiche "Le run restera à démarrer"
    handle_terminal_event(&mut state, key(KeyCode::Char('p')), transport);
    let _ = drain(&mut cmd_rx);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetSetupPreview,
            project_id: None,
            result: json!({
                "draft_id": draft_id.to_string(),
                "template_id": "template.reconcile-csv",
                "preview_digest": ALT_DIGEST,
                "source_mode": "replay",
                "steps": ["Créer plan", "Préparer replay"],
                "owner_ref": "user:local",
                "agents_required": false,
                "selected_sources": ["export_a.csv", "export_b.csv"],
                "missing_permissions": [],
                "unknown_or_stale_items": []
            }),
            watermark: Some(cursor(15)),
        },
        transport,
    );
    render_once(&mut term80, &mut state).unwrap();
    let ready_screen = buffer_text(&term80);
    assert!(
        ready_screen.contains("Étape 5/5")
            && ready_screen.contains("Appliquer la préparation")
            && ready_screen.contains("Le run restera à démarrer"),
        "écran 80x24 étape 5/5 prêt doit afficher l'action et le rappel sans lancement auto :\n{ready_screen}"
    );

    // PREMIER refus périmé sur ApplyGuidedSetup SANS `current_revision` fourni par le daemon !
    handle_terminal_event(&mut state, key(KeyCode::Char('a')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let apply_env = next_sent_command(&mut cmd_rx);
    assert_eq!(apply_env.command_type, "ApplyGuidedSetup");

    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::CommandRefused {
            command_id: apply_env.command_id,
            error: IpcError::new(
                ErrorCode::RevisionConflict,
                Some(ReasonCode::ValidationMissing),
                String::from("aperçu périmé après révision concurrente"),
                RetryClass::AfterRefresh,
            )
            .with_command_id(apply_env.command_id),
        },
        transport,
    );
    let post_refusal_cmds = drain(&mut cmd_rx);
    assert!(
        post_refusal_cmds.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetGuidedSetupDraft,
                ..
            }
        )),
        "le premier refus périmé sans current_revision doit resynchroniser GetGuidedSetupDraft : {post_refusal_cmds:?}"
    );
    let draft_after_first = state.spaces.overview_meta.guided_draft.as_ref().unwrap();
    assert!(
        draft_after_first.ready_for_apply().is_none()
            && draft_after_first.validation_id.is_none()
            && draft_after_first.preview_digest.is_none()
            && draft_after_first.preview.is_none(),
        "le premier refus périmé doit immédiatement réinitialiser validation et aperçu"
    );
    assert!(
        state.status_line.contains("Revalider")
            && state.status_line.contains("Recalculer l'aperçu"),
        "le premier refus périmé doit guider vers Revalider / Recalculer l'aperçu : {}",
        state.status_line
    );

    // S-01 : Sauvegarde GetOverview liste plusieurs brouillons ; fermeture/réouverture + sélection + préservation dirty
    let saved_b_id = Uuid::from_u128(0xFEED_0002);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetOverview,
            project_id: None,
            result: json!({
                "mode": "ready",
                "effective_isolation_mode": "strict",
                "projects_count": 2,
                "active_goals_count": 1,
                "active_missions_count": 1,
                "active_runs_count": 0,
                "active_slots": 0,
                "configured_limit": 5,
                "hard_max_limit": 50,
                "tasks": [],
                "alerts": [],
                "guided_setup_drafts": [
                    {
                        "draft_id": draft_id.to_string(),
                        "name": "Rapprocher deux fichiers CSV",
                        "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                        "template_version_id": "template.reconcile-csv@1",
                        "state": "draft",
                        "revision": 3,
                        "saved_at_ms": 100
                    },
                    {
                        "draft_id": saved_b_id.to_string(),
                        "name": "Brouillon sauvegardé B",
                        "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                        "template_version_id": "template.supervised-report@1",
                        "state": "draft",
                        "revision": 5,
                        "saved_at_ms": 200
                    }
                ]
            }),
            watermark: Some(cursor(16)),
        },
        transport,
    );

    // Fermer Q-20 (Esc), changer d'espace ('3') puis revenir ('1' -> 'g') : brouillon courant conservé
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('3')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('1')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('g')), transport);
    let reopened = state.spaces.overview_meta.guided_draft.as_ref().unwrap();
    assert_eq!(reopened.draft_id, Some(draft_id));
    assert_eq!(reopened.sources, vec!["export_a.csv", "export_b.csv"]);

    // Basculer vers la liste des brouillons sauvegardés (Tab) -> choisir le 2e ('j') -> Entrée pour reprendre
    handle_terminal_event(&mut state, key(KeyCode::Tab), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('j')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let resume_cmds = drain(&mut cmd_rx);
    assert!(
        resume_cmds.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetGuidedSetupDraft,
                payload,
                ..
            } if payload.get("draft_id").and_then(Value::as_str) == Some(&saved_b_id.to_string())
        )),
        "reprendre un brouillon sauvegardé doit interroger GetGuidedSetupDraft : {resume_cmds:?}"
    );
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupDraft,
            project_id: None,
            result: json!({
                "draft_id": saved_b_id.to_string(),
                "name": "Brouillon sauvegardé B",
                "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                "template_version_id": "template.supervised-report@1",
                "content_hash": ALT_DIGEST,
                "state": "draft",
                "revision": 5
            }),
            watermark: Some(cursor(17)),
        },
        transport,
    );
    let resumed_b = state.spaces.overview_meta.guided_draft.as_ref().unwrap();
    assert_eq!(resumed_b.draft_id, Some(saved_b_id));
    assert_eq!(resumed_b.name, "Brouillon sauvegardé B");
    assert_eq!(resumed_b.template_id, "template.supervised-report");
    assert_eq!(resumed_b.expected_revision, Revision::new(5));

    // Revenir au premier brouillon sauvegardé (`draft_id`) : cache session restaure nom, template, sources, critères & révision
    handle_terminal_event(&mut state, key(KeyCode::Char('k')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let _ = drain(&mut cmd_rx);
    let restored_a = state.spaces.overview_meta.guided_draft.as_ref().unwrap();
    assert_eq!(restored_a.draft_id, Some(draft_id));
    assert_eq!(restored_a.sources, vec!["export_a.csv", "export_b.csv"]);
    assert!(
        restored_a
            .completion_criteria
            .iter()
            .any(|c| c.contains("journal vérifié")),
        "les critères sauvegardés doivent être restaurés : {:?}",
        restored_a.completion_criteria
    );

    // Édition locale non enregistrée (dirty = true) : un rechargement serveur ne l'écrase pas silencieusement
    handle_terminal_event(&mut state, key(KeyCode::Char('e')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    type_str(&mut state, " [édition locale]", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);
    assert!(
        state
            .spaces
            .overview_meta
            .guided_draft
            .as_ref()
            .unwrap()
            .dirty
    );

    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupDraft,
            project_id: None,
            result: json!({
                "draft_id": draft_id.to_string(),
                "name": "Nom serveur concurrent",
                "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                "template_version_id": "template.reconcile-csv@1",
                "content_hash": ZERO_DIGEST,
                "state": "draft",
                "revision": 4
            }),
            watermark: Some(cursor(18)),
        },
        transport,
    );
    let preserved = state.spaces.overview_meta.guided_draft.as_ref().unwrap();
    assert!(
        preserved.dirty && preserved.name.contains("[édition locale]"),
        "l'édition locale dirty ne doit pas être écrasée par un refresh : {preserved:?}"
    );
    render_once(&mut term80, &mut state).unwrap();
    let reload_prompt_screen = buffer_text(&term80);
    assert!(
        reload_prompt_screen.contains("Recharger"),
        "une option explicite de rechargement doit être proposée en cas d'édition locale : {reload_prompt_screen}"
    );

    // Cold-resume Q-20 (B1) : instance fraîche sans cache, validation_receipt_id déclenche GetGuidedSetupValidation
    let mut cold = connected_state(TerminalCapabilities::default());
    let _ = drain(&mut cmd_rx);
    let cold_id = Uuid::from_u128(0xFEED_C01D);
    let cold_val_id = Uuid::from_u128(0xABCD_C01D);
    apply_backend_update_with_transport(
        &mut cold,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetOverview,
            project_id: None,
            result: json!({
                "mode": "ready",
                "active_slots": 0,
                "configured_limit": 5,
                "tasks": [],
                "alerts": [],
                "guided_setup_drafts": [{
                    "draft_id": cold_id.to_string(),
                    "name": "Brouillon froid validé",
                    "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                    "template_version_id": "template.reconcile-csv@1",
                    "state": "draft",
                    "revision": 4,
                    "saved_at_ms": 300
                }]
            }),
            watermark: Some(cursor(19)),
        },
        transport,
    );
    handle_terminal_event(&mut cold, key(KeyCode::Char('g')), transport);
    handle_terminal_event(&mut cold, key(KeyCode::Tab), transport);
    handle_terminal_event(&mut cold, key(KeyCode::Enter), transport);
    let _ = drain(&mut cmd_rx);

    apply_backend_update_with_transport(
        &mut cold,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupDraft,
            project_id: None,
            result: json!({
                "draft_id": cold_id.to_string(),
                "name": "Brouillon froid validé",
                "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                "template_version_id": "template.reconcile-csv@1",
                "content_hash": ALT_DIGEST,
                "state": "draft",
                "revision": 4,
                "validation_receipt_id": ReceiptId::from_u128(0x8888_1111).to_string(),
                "preview_hash": null,
                "goal": "Objectif int15 sauvegardé",
                "sources": ["cold_a.csv", "cold_b.csv"],
                "completion_criteria": ["Preuve froide ok"]
            }),
            watermark: Some(cursor(20)),
        },
        transport,
    );
    let cold_after_draft = drain(&mut cmd_rx);
    assert!(
        cold_after_draft.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetGuidedSetupValidation,
                payload,
                ..
            } if payload.get("draft_id").and_then(Value::as_str) == Some(&cold_id.to_string())
                && payload.get("draft_revision").and_then(Value::as_u64) == Some(4)
        )),
        "cold resume avec validation_receipt_id doit interroger GetGuidedSetupValidation : {cold_after_draft:?}"
    );
    // Ne JAMAIS confondre validation_receipt_id et validation_id
    assert!(
        cold.spaces
            .overview_meta
            .guided_draft
            .as_ref()
            .unwrap()
            .validation_id
            .is_none()
    );
    apply_backend_update_with_transport(
        &mut cold,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupValidation,
            project_id: None,
            result: json!({
                "validation_id": cold_val_id.to_string(),
                "draft_id": cold_id.to_string(),
                "draft_revision": 4,
                "content_hash": ALT_DIGEST,
                "template_version_id": "template.reconcile-csv@1",
                "status": "valid",
                "diagnostics": [],
                "missing_prerequisites": []
            }),
            watermark: Some(cursor(21)),
        },
        transport,
    );
    let cold_draft = cold.spaces.overview_meta.guided_draft.as_ref().unwrap();
    assert_eq!(
        cold_draft.validation_id.as_deref(),
        Some(cold_val_id.to_string().as_str())
    );
    assert_eq!(cold_draft.goal, "Objectif int15 sauvegardé");
    assert_eq!(cold_draft.sources, vec!["cold_a.csv", "cold_b.csv"]);
    render_once(&mut term80, &mut cold).unwrap();
    let cold_step4 = buffer_text(&term80);
    assert!(
        cold_step4.contains("Étape 4/5"),
        "cold resume validé sans preview doit atteindre Étape 4/5 :\n{cold_step4}"
    );

    // Explicit 'p' -> Étape 5/5, puis explicit 't' (`ValidateGuidedSetup`) efface `server_preview_hash` et ne déclenche JAMAIS `GetSetupPreview` automatiquement
    handle_terminal_event(&mut cold, key(KeyCode::Char('p')), transport);
    let _ = drain(&mut cmd_rx);
    apply_backend_update_with_transport(
        &mut cold,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetSetupPreview,
            project_id: None,
            result: json!({
                "draft_id": cold_id.to_string(),
                "template_id": "template.reconcile-csv",
                "preview_digest": ALT_DIGEST,
                "source_mode": "replay",
                "steps": ["Créer plan", "Préparer replay"],
                "owner_ref": "user:local",
                "agents_required": false,
                "selected_sources": ["cold_a.csv", "cold_b.csv"],
                "missing_permissions": [],
                "unknown_or_stale_items": []
            }),
            watermark: Some(cursor(22)),
        },
        transport,
    );
    assert_eq!(
        cold.spaces
            .overview_meta
            .guided_draft
            .as_ref()
            .and_then(|d| d.server_preview_hash.as_deref()),
        Some(ALT_DIGEST)
    );
    handle_terminal_event(&mut cold, key(KeyCode::Char('t')), transport);
    handle_terminal_event(&mut cold, key(KeyCode::Char('y')), transport);
    let reval_env = next_sent_command(&mut cmd_rx);
    assert_eq!(reval_env.command_type, "ValidateGuidedSetup");
    let reval_id = Uuid::from_u128(0xABCD_C01E);
    apply_backend_update_with_transport(
        &mut cold,
        receipt_with_state(
            reval_env.command_id,
            cold_id,
            4,
            23,
            ReceiptState::Completed,
            Some(format!("guided-validation:{reval_id}")),
        ),
        transport,
    );
    let after_reval_receipt = drain(&mut cmd_rx);
    assert!(
        after_reval_receipt.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetGuidedSetupValidation,
                ..
            }
        )),
        "ValidateGuidedSetup complété doit relire GetGuidedSetupValidation : {after_reval_receipt:?}"
    );
    assert!(
        cold.spaces
            .overview_meta
            .guided_draft
            .as_ref()
            .unwrap()
            .server_preview_hash
            .is_none(),
        "ValidateGuidedSetup complété doit effacer server_preview_hash"
    );
    apply_backend_update_with_transport(
        &mut cold,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupValidation,
            project_id: None,
            result: json!({
                "validation_id": reval_id.to_string(),
                "draft_id": cold_id.to_string(),
                "draft_revision": 4,
                "content_hash": ALT_DIGEST,
                "template_version_id": "template.reconcile-csv@1",
                "status": "valid",
                "diagnostics": [],
                "missing_prerequisites": []
            }),
            watermark: Some(cursor(24)),
        },
        transport,
    );
    let cmds_after_reval_query = drain(&mut cmd_rx);
    assert!(
        !cmds_after_reval_query.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetSetupPreview,
                ..
            }
        )),
        "un ValidateGuidedSetup explicite ('t') ne doit JAMAIS auto-émettre GetSetupPreview : {cmds_after_reval_query:?}"
    );
    assert!(
        cold.spaces
            .overview_meta
            .guided_draft
            .as_ref()
            .unwrap()
            .preview
            .is_none()
    );

    // Cold-resume Q-20 avec `validation_receipt_id` ET `preview_hash` -> GetGuidedSetupValidation -> auto-GetSetupPreview -> Étape 5/5
    let mut cold_prev = connected_state(TerminalCapabilities::default());
    let _ = drain(&mut cmd_rx);
    let cold_prev_id = Uuid::from_u128(0xFEED_C02D);
    let cold_prev_val_id = Uuid::from_u128(0xABCD_C02D);
    apply_backend_update_with_transport(
        &mut cold_prev,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetOverview,
            project_id: None,
            result: json!({
                "mode": "ready",
                "active_slots": 0,
                "configured_limit": 5,
                "tasks": [],
                "alerts": [],
                "guided_setup_drafts": [{
                    "draft_id": cold_prev_id.to_string(),
                    "name": "Brouillon froid prévisualisé",
                    "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                    "template_version_id": "template.reconcile-csv@1",
                    "state": "draft",
                    "revision": 6,
                    "saved_at_ms": 400
                }]
            }),
            watermark: Some(cursor(25)),
        },
        transport,
    );
    handle_terminal_event(&mut cold_prev, key(KeyCode::Char('g')), transport);
    handle_terminal_event(&mut cold_prev, key(KeyCode::Tab), transport);
    handle_terminal_event(&mut cold_prev, key(KeyCode::Enter), transport);
    let _ = drain(&mut cmd_rx);
    apply_backend_update_with_transport(
        &mut cold_prev,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupDraft,
            project_id: None,
            result: json!({
                "draft_id": cold_prev_id.to_string(),
                "name": "Brouillon froid prévisualisé",
                "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                "template_version_id": "template.reconcile-csv@1",
                "content_hash": ALT_DIGEST,
                "state": "draft",
                "revision": 6,
                "validation_receipt_id": ReceiptId::from_u128(0x8888_2222).to_string(),
                "preview_hash": ALT_DIGEST,
                "goal": "Objectif prévisualisé froid",
                "sources": ["cold_prev_a.csv", "cold_prev_b.csv"],
                "completion_criteria": ["Aperçu restauré"]
            }),
            watermark: Some(cursor(26)),
        },
        transport,
    );
    let cold_prev_after_draft = drain(&mut cmd_rx);
    assert!(
        cold_prev_after_draft.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetGuidedSetupValidation,
                payload,
                ..
            } if payload.get("draft_id").and_then(Value::as_str) == Some(&cold_prev_id.to_string())
                && payload.get("draft_revision").and_then(Value::as_u64) == Some(6)
        )),
        "cold resume avec preview_hash doit d'abord interroger GetGuidedSetupValidation : {cold_prev_after_draft:?}"
    );
    apply_backend_update_with_transport(
        &mut cold_prev,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupValidation,
            project_id: None,
            result: json!({
                "validation_id": cold_prev_val_id.to_string(),
                "draft_id": cold_prev_id.to_string(),
                "draft_revision": 6,
                "content_hash": ALT_DIGEST,
                "template_version_id": "template.reconcile-csv@1",
                "status": "valid",
                "diagnostics": [],
                "missing_prerequisites": []
            }),
            watermark: Some(cursor(27)),
        },
        transport,
    );
    let cold_prev_after_val = drain(&mut cmd_rx);
    assert!(
        cold_prev_after_val.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetSetupPreview,
                payload,
                ..
            } if payload.get("draft_id").and_then(Value::as_str) == Some(&cold_prev_id.to_string())
                && payload.get("draft_revision").and_then(Value::as_u64) == Some(6)
        )),
        "cold resume validé avec preview_hash serveur doit auto-interroger GetSetupPreview : {cold_prev_after_val:?}"
    );
    apply_backend_update_with_transport(
        &mut cold_prev,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetSetupPreview,
            project_id: None,
            result: json!({
                "draft_id": cold_prev_id.to_string(),
                "template_id": "template.reconcile-csv",
                "preview_digest": ALT_DIGEST,
                "source_mode": "replay",
                "steps": ["Créer plan", "Préparer replay"],
                "owner_ref": "user:local",
                "agents_required": false,
                "selected_sources": ["cold_prev_a.csv", "cold_prev_b.csv"],
                "missing_permissions": [],
                "unknown_or_stale_items": []
            }),
            watermark: Some(cursor(28)),
        },
        transport,
    );
    render_once(&mut term80, &mut cold_prev).unwrap();
    let cold_step5 = buffer_text(&term80);
    assert!(
        cold_step5.contains("Étape 5/5") && cold_step5.contains("Appliquer la préparation"),
        "cold resume validé avec preview_hash doit atteindre Étape 5/5 :\n{cold_step5}"
    );

    // StaleFence sur ValidateGuidedSetup invalide aussi la vérification précédente
    handle_terminal_event(&mut cold, key(KeyCode::Char('t')), transport);
    handle_terminal_event(&mut cold, key(KeyCode::Char('y')), transport);
    let stale_val_env = next_sent_command(&mut cmd_rx);
    apply_backend_update_with_transport(
        &mut cold,
        BackendUpdate::CommandRefused {
            command_id: stale_val_env.command_id,
            error: IpcError::new(
                ErrorCode::StaleFence,
                Some(ReasonCode::StaleEpoch),
                String::from("fence brouillon périmée"),
                RetryClass::AfterRefresh,
            )
            .with_command_id(stale_val_env.command_id),
        },
        transport,
    );
    assert!(
        cold.spaces
            .overview_meta
            .guided_draft
            .as_ref()
            .unwrap()
            .validation_id
            .is_none()
    );
}

// ---------------------------------------------------------------------------
// V1-02 & V1-03 : Terminal input preservation & backup selection/confirmation
// ---------------------------------------------------------------------------

#[test]
fn v2_71_terminal_discovery_preserves_the_list_and_refreshes_expired_control() {
    let mut state = connected_state(TerminalCapabilities::default());
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let project = ProjectId::from_u128(PROJECT_A);
    let terminal_id = Uuid::from_u128(0x5671_0001);
    let run_id = Uuid::from_u128(0x5671_0002);
    let lease_id = Uuid::from_u128(0x5671_0003);
    let historical_id = Uuid::from_u128(0x5671_0004);
    let history = json!({"terminal_id":historical_id, "state":"exited"});
    let observed = json!({
        "terminal_id":terminal_id, "process_run_uuid":run_id, "project_id":project,
        "state":"live", "lease_id":lease_id, "resource_fence":4, "next_input_seq":7,
        "control_revision":3, "last_observed_at_ms":1_709_210_096_789_i64
    });
    let answer = |state: &mut TuiState, operation, result, sequence| {
        apply_backend_update_with_transport(
            state,
            BackendUpdate::QueryAnswered {
                operation,
                project_id: None,
                result,
                watermark: Some(cursor(sequence)),
            },
            transport,
        );
    };
    answer(
        &mut state,
        OperationName::ListProcesses,
        json!({"items":[history, observed]}),
        20,
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('8')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Down), transport);
    let baseline = state.spaces.terminals.processes.clone();
    assert_eq!(state.spaces.terminals.selected_process, 1);
    handle_terminal_event(&mut state, key(KeyCode::Char('b')), transport);
    assert!(state.status_line.contains("ReleaseTerminal"));
    handle_terminal_event(&mut state, key(KeyCode::Char('n')), transport);
    assert!(drain(&mut cmd_rx).is_empty());

    handle_terminal_event(&mut state, ctrl('p'), transport);
    type_str(&mut state, "DiscoverTerminals", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    assert!(matches!(
        drain(&mut cmd_rx).as_slice(),
        [BackendCommand::Query {operation: OperationName::DiscoverTerminals, project_id, payload}]
        if *project_id == Some(project) && payload.is_empty()
    ));
    answer(
        &mut state,
        OperationName::DiscoverTerminals,
        json!({"items":[{
            "terminal_id":terminal_id, "process_run_uuid":run_id,
            "state":"ready", "resource_fence":4, "input_seq":6, "next_input_seq":7,
            "control_revision":3
        }]}),
        21,
    );
    assert!(matches!(
        state.query_inspector.as_ref(),
        Some((OperationName::DiscoverTerminals, _))
    ));
    assert_eq!(state.spaces.terminals.processes, baseline);
    assert_eq!(state.spaces.terminals.selected_process, 1);
    assert!(matches!(
        drain(&mut cmd_rx).as_slice(),
        [BackendCommand::Query {operation: OperationName::ListProcesses, project_id, payload}]
        if *project_id == Some(project) && payload.is_empty()
    ));

    answer(
        &mut state,
        OperationName::ListProcesses,
        json!({"items":[{
            "terminal_id":terminal_id, "process_run_uuid":run_id, "project_id":project,
            "state":"live", "resource_fence":4, "next_input_seq":7,
            "control_revision":3, "last_observed_at_ms":1_709_210_096_789_i64
        }, history]}),
        22,
    );
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);
    assert_eq!(state.spaces.terminals.selected_process, 0);
    let selected = &state.spaces.terminals.processes[0];
    assert_eq!(selected.terminal_id, terminal_id.to_string());
    assert_eq!(selected.process_run_uuid, run_id.to_string());
    assert_eq!(selected.input_seq, 7);
    assert_eq!(selected.fence, 4);
    assert_eq!(selected.last_observed_at_ms, Some(1_709_210_096_789));
    assert_eq!(selected.lease_id, None);
    assert_eq!(
        state.spaces.terminals.processes[1].terminal_id,
        historical_id.to_string()
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('b')), transport);
    assert!(state.status_line.contains("AcquireTerminal"));
    let confirmation = state.spaces.terminals.pending_confirm.as_ref().unwrap();
    assert_eq!(confirmation.payload["terminal_id"], json!(terminal_id));
    assert_eq!(confirmation.payload["process_run_uuid"], json!(run_id));
    handle_terminal_event(&mut state, key(KeyCode::Char('n')), transport);
    assert!(drain(&mut cmd_rx).is_empty());
}

#[test]
fn v2_71_terminal_snapshot_does_not_replace_the_observed_process_list() {
    let mut state = connected_state(TerminalCapabilities::default());
    let terminal_id = Uuid::from_u128(0x5671_0001);
    let run_id = Uuid::from_u128(0x5671_0002);
    let project = ProjectId::from_u128(PROJECT_A);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ListProcesses,
            project_id: None,
            result: json!({"items":[{
                "terminal_id":terminal_id, "process_run_uuid":run_id, "state":"live",
                "project_id":project, "resource_fence":4, "next_input_seq":7,
                "control_revision":3, "last_observed_at_ms":1_709_210_096_789_i64
            }]}),
            watermark: Some(cursor(20)),
        },
        None,
    );
    let listed = state.spaces.terminals.processes.clone();
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetStateSnapshot,
            project_id: None,
            result: json!({"terminals":{"items":[{
                "terminal_id":terminal_id, "process_run_uuid":run_id, "project_id":project,
                "terminal_state":"ready", "process_state":"live", "lease_state":"held",
                "control_revision":3, "control_state":null
            }], "truncated":false}}),
            watermark: Some(cursor(21)),
        },
        None,
    );
    assert_eq!(state.spaces.terminals.processes, listed);
}

#[test]
fn v1_02_terminal_input_preserved_on_lease_error_and_refusal_with_receipt_feedback() {
    let mut state = connected_state(TerminalCapabilities::default());
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let term_id = Uuid::from_u128(0x5555_0001);
    let proc_run = Uuid::from_u128(0x5555_0002);
    let lease_id = Uuid::from_u128(0x5555_0003);

    // 1. Processus sans lease d'abord : ne jamais détruire l'entrée saisie si lease manquant
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ListProcesses,
            project_id: None,
            result: json!({
                "processes": [{
                    "terminal_id": term_id.to_string(),
                    "process_run_uuid": proc_run.to_string(),
                    "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                    "generation": 2,
                    "state": "running",
                    "lease_state": "none",
                    "lease_id": null,
                    "resource_fence": 4,
                    "next_input_seq": 7,
                    "revision": 3
                }]
            }),
            watermark: Some(cursor(20)),
        },
        transport,
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('8')), transport);
    state.pty.attach(lease_id.to_string(), 4);
    assert!(state.pty.queue_input(b"echo preserve_me\n"));
    state.pty.detach();

    // Tenter 'w' sans lease détenu : ne doit pas perdre l'entrée (après lease, 'w' -> 'y' doit toujours l'émettre)
    handle_terminal_event(&mut state, key(KeyCode::Char('w')), transport);
    assert!(drain(&mut cmd_rx).is_empty());

    // 2. Fournir le lease via DiscoverTerminals (`resource_fence`, `input_seq` confirmée = 6, `next_input_seq` = 7)
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::DiscoverTerminals,
            project_id: None,
            result: json!({
                "items": [{
                    "terminal_id": term_id.to_string(),
                    "process_run_uuid": proc_run.to_string(),
                    "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                    "generation": 2,
                    "state": "running",
                    "lease_state": "held",
                    "lease_id": lease_id.to_string(),
                    "resource_fence": 4,
                    "input_seq": 6,
                    "next_input_seq": 7,
                    "revision": 3
                }]
            }),
            watermark: Some(cursor(21)),
        },
        transport,
    );
    assert_eq!(state.spaces.terminals.processes[0].fence, 4);
    assert_eq!(state.spaces.terminals.processes[0].input_seq, 7);

    handle_terminal_event(&mut state, key(KeyCode::Char('w')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('n')), transport);

    handle_terminal_event(&mut state, key(KeyCode::Char('w')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let send_env = next_sent_command(&mut cmd_rx);
    assert_eq!(send_env.command_type, "SendTerminalInput");
    assert_eq!(
        send_env.payload.get("input_seq").and_then(Value::as_u64),
        Some(7),
        "input_seq doit refléter le séquenceur courant du processus"
    );
    for req_key in [
        "terminal_id",
        "process_run_uuid",
        "lease_id",
        "fence",
        "input_seq",
        "payload_bytes",
    ] {
        assert!(send_env.payload.contains_key(req_key), "manque {req_key}");
    }
    let bytes_arr: Vec<u8> = send_env.payload["payload_bytes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| u8::try_from(v.as_u64().unwrap()).unwrap())
        .collect();
    assert_eq!(bytes_arr, b"echo preserve_me\n");

    // Refus daemon (lease expiré / fence périmée) : saisie restaurée + refus explicite affiché
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::CommandRefused {
            command_id: send_env.command_id,
            error: IpcError::new(
                ErrorCode::StaleFence,
                Some(ReasonCode::StaleEpoch),
                String::from("lease expiré sur ce terminal"),
                RetryClass::AfterRefresh,
            )
            .with_command_id(send_env.command_id),
        },
        transport,
    );
    assert!(
        state.status_line.contains("lease expiré") || state.status_line.contains("[BLOQUE]"),
        "le retour de refus doit être affiché : {}",
        state.status_line
    );

    // 3. Après refus, input_seq NE doit PAS avoir avancé : ré-émettre 'w' -> 'y' renvoie EXACTEMENT input_seq=7
    handle_terminal_event(&mut state, key(KeyCode::Char('w')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let resend_env = next_sent_command(&mut cmd_rx);
    assert_eq!(
        resend_env.payload.get("input_seq").and_then(Value::as_u64),
        Some(7),
        "après refus, la réémission doit conserver input_seq=7 sans saut prématuré"
    );
    let resend_bytes: Vec<u8> = resend_env.payload["payload_bytes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| u8::try_from(v.as_u64().unwrap()).unwrap())
        .collect();
    assert_eq!(resend_bytes, b"echo preserve_me\n");

    apply_backend_update_with_transport(
        &mut state,
        receipt_with_state(
            resend_env.command_id,
            term_id,
            4,
            22,
            ReceiptState::Completed,
            None,
        ),
        transport,
    );
    assert!(
        state.status_line.contains("[OK]") || state.status_line.contains("completed"),
        "retour explicite du reçu attendu : {}",
        state.status_line
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('w')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "une fois le reçu Completed obtenu, aucune saisie obsolète ne doit rester en attente"
    );

    // 4. Formulaire SendTerminalInput via palette : respecte `input_seq` (avancé à 8 après Completed) et préserve la saisie
    handle_terminal_event(&mut state, ctrl('p'), transport);
    type_str(&mut state, "SendTerminalInput", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let seq_field = state
        .command_drawer
        .as_ref()
        .unwrap()
        .fields
        .iter()
        .find(|f| f.key == "input_seq")
        .expect("le formulaire SendTerminalInput doit exposer input_seq");
    assert_eq!(seq_field.value, "8");
}

#[test]
fn v1_03_backup_selection_validation_status_and_restore_impact_confirmation() {
    let mut state = connected_state(TerminalCapabilities::default());
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();

    let backup_1 = Uuid::from_u128(0xBAC1_0001);
    let backup_2 = Uuid::from_u128(0xBAC2_0002);

    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetBackupManifest,
            project_id: None,
            result: json!({
                "backup_id": backup_1.to_string(),
                "lineage_status": "current",
                "state": "completed",
                "action_state": "validated",
                "manifest_digest": ZERO_DIGEST,
                "manifest": {
                    "backup_id": backup_1.to_string(),
                    "state": "complete",
                    "coverage": "db_and_objects"
                }
            }),
            watermark: Some(cursor(30)),
        },
        transport,
    );
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetBackupManifest,
            project_id: None,
            result: json!({
                "backup_id": backup_2.to_string(),
                "lineage_status": "historical",
                "state": "completed",
                "action_state": "pending_validation",
                "manifest_digest": ALT_DIGEST,
                "manifest": {
                    "backup_id": backup_2.to_string(),
                    "state": "complete",
                    "coverage": "db_and_objects"
                }
            }),
            watermark: Some(cursor(31)),
        },
        transport,
    );

    handle_terminal_event(&mut state, key(KeyCode::Char('8')), transport);
    // Sélectionner la deuxième sauvegarde connue ('B' cycle les sauvegardes)
    handle_terminal_event(&mut state, key(KeyCode::Char('B')), transport);
    render_once(&mut term, &mut state).unwrap();
    let screen = buffer_text(&term);
    assert!(
        screen.contains("Sauvegarde sélectionnée")
            && screen.contains(&backup_2.to_string())
            && screen.contains("non validée"),
        "la sauvegarde sélectionnée et son statut de validation doivent apparaître :\n{screen}"
    );

    // Fermer et rouvrir RestoreBackup via palette : retrouve la sauvegarde sélectionnée (`backup_2`) et impact clair
    handle_terminal_event(&mut state, ctrl('p'), transport);
    type_str(&mut state, "RestoreBackup", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let drawer = state.command_drawer.as_ref().unwrap();
    assert_eq!(drawer.expected_revision, Revision::INITIAL);
    let b_field = drawer.fields.iter().find(|f| f.key == "backup_id").unwrap();
    assert_eq!(b_field.value, backup_2.to_string());
    assert!(
        drawer.summary.contains("Sauvegarde sélectionnée") || drawer.summary.contains("validation"),
        "résumé RestoreBackup doit nommer la sauvegarde et son statut : {}",
        drawer.summary
    );

    // Vérifier qu'avant confirmation, la modale nomme sauvegarde, validation et impact exact
    handle_terminal_event(&mut state, ctrl('s'), transport);
    render_once(&mut term, &mut state).unwrap();
    let confirm_screen = buffer_text(&term);
    assert!(
        confirm_screen.contains(&backup_2.to_string())
            && confirm_screen.contains("maintenance exclusive")
            && confirm_screen.contains("nouvelle lignée"),
        "la confirmation de restauration doit nommer la sauvegarde exacte et son impact :\n{confirm_screen}"
    );
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);

    // ValidateBackup Completed met à jour le statut de validation de backup_2
    handle_terminal_event(&mut state, ctrl('p'), transport);
    type_str(&mut state, "ValidateBackup", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    handle_terminal_event(&mut state, ctrl('s'), transport);
    let val_env = next_sent_command(&mut cmd_rx);
    assert_eq!(val_env.aggregate_id, backup_2);
    assert_eq!(val_env.expected_revision, Revision::INITIAL);
    assert!(
        !val_env.payload.contains_key("manifest_path"),
        "ValidateBackup sans manifest.path ne doit pas inventer backup/manifest.json : {:?}",
        val_env.payload
    );
    apply_backend_update_with_transport(
        &mut state,
        receipt_with_state(
            val_env.command_id,
            backup_2,
            1,
            32,
            ReceiptState::Completed,
            Some(format!("backup-validated:{backup_2}")),
        ),
        transport,
    );
    render_once(&mut term, &mut state).unwrap();
    let post_val_screen = buffer_text(&term);
    assert!(
        post_val_screen.contains(&backup_2.to_string()) && post_val_screen.contains("valide"),
        "après ValidateBackup Completed, la sauvegarde sélectionnée doit afficher valide :\n{post_val_screen}"
    );
}

// ---------------------------------------------------------------------------
// V1-07 & V1-08 : Raccourcis 1..0, saisie littérale, Esc, thème OVPT & NO_COLOR
// ---------------------------------------------------------------------------

#[test]
fn v1_07_v1_08_shortcuts_parity_literal_typing_esc_focus_ovpt_theme_and_no_color() {
    let mut state = connected_state(TerminalCapabilities::default());
    let (cmd_tx, _cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);

    // 1. Parité stricte 1..0 sur TUI_SPACES
    for desc in TUI_SPACES {
        let ch = desc.shortcut.chars().next().unwrap();
        handle_terminal_event(&mut state, key(KeyCode::Char(ch)), transport);
        assert_eq!(state.active_space, desc.space);
    }

    // 2. Saisie littérale '0'..'9', 'q', '?', '/' dans CommandFormState jamais détournée
    handle_terminal_event(&mut state, key(KeyCode::Char('1')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('c')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    type_str(&mut state, "0123456789q?/", transport);
    assert!(!state.should_quit);
    assert_eq!(state.active_space, Space::Overview);
    assert_eq!(state.mode, InputMode::Navigation);
    let val = &state.command_drawer.as_ref().unwrap().fields[0].value;
    assert!(
        val.ends_with("0123456789q?/"),
        "saisie littérale détournée : {val}"
    );

    // Esc sort du champ, second Esc ferme le tiroir
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);
    assert!(!state.command_drawer.as_ref().unwrap().editing_field);
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);
    assert!(state.command_drawer.is_none());

    // 3. Thème OVPT en couleur (badge jaune/noir, pas cyan sur l'identité OVPT) + NO_COLOR
    let mut color_term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    render_once(&mut color_term, &mut state).unwrap();
    let buf = color_term.backend().buffer();
    let mut found_ovpt_accent = false;
    for x in 0..20 {
        let cell = &buf[(x, 0)];
        if cell.bg == Color::Yellow && cell.fg == Color::Black {
            found_ovpt_accent = true;
            break;
        }
    }
    assert!(
        found_ovpt_accent,
        "le badge OVPT Unleash doit porter l'accent OVPT (Jaune/Noir) et non Cyan"
    );

    state.capabilities.no_color = true;
    let mut no_color_term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    render_once(&mut no_color_term, &mut state).unwrap();
    let nc_buf = no_color_term.backend().buffer();
    let mut has_selection_marker = false;
    let mut has_semantic_modifier = false;
    for y in 0..nc_buf.area.height {
        let row: String = (0..nc_buf.area.width)
            .map(|x| nc_buf[(x, y)].symbol())
            .collect();
        if row.contains("> ") {
            has_selection_marker = true;
        }
        for x in 0..nc_buf.area.width {
            let modf = nc_buf[(x, y)].modifier;
            if modf.contains(Modifier::BOLD) || modf.contains(Modifier::REVERSED) {
                has_semantic_modifier = true;
            }
        }
    }
    let nc_text = buffer_text(&no_color_term);
    assert!(
        has_selection_marker && has_semantic_modifier && nc_text.contains("[OK]"),
        "NO_COLOR doit conserver '>', BOLD/REVERSED et badges textuels :\n{nc_text}"
    );
}

// ---------------------------------------------------------------------------
// V1-09, S-02, S-03, S-04 : Édition projet/goal, approbations/Guard, connecteurs, Activity/Runs
// ---------------------------------------------------------------------------

#[test]
fn v1_09_s02_s03_s04_project_goal_edit_approvals_guard_connectors_and_activity_events() {
    let mut state = connected_state(TerminalCapabilities::default());
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(32);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();

    // Charger ListGoals (avec definition_ref)
    let goal_id = Uuid::from_u128(GOAL_A);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ListGoals,
            project_id: None,
            result: json!({
                "items": [{
                    "goal_id": goal_id.to_string(),
                    "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                    "title": "Objectif V1 initial",
                    "definition_ref": "goal.v1.custom",
                    "state": "active",
                    "completion_policy": "human",
                    "revision": 6
                }]
            }),
            watermark: Some(cursor(40)),
        },
        transport,
    );

    // V1-09a : Réviser le projet sélectionné depuis Overview Projets ('e') -> émet GetProject, hydrate champs & préserve sources/repos/settings_json
    let _ = drain(&mut cmd_rx);
    handle_terminal_event(&mut state, key(KeyCode::Char('e')), transport);
    let get_proj_cmds = drain(&mut cmd_rx);
    assert!(
        get_proj_cmds.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetProject,
                project_id: Some(pid),
                ..
            } if *pid == ProjectId::from_u128(PROJECT_A)
        )),
        "ouvrir ReviseProject doit interroger GetProject : {get_proj_cmds:?}"
    );
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetProject,
            project_id: None,
            result: json!({
                "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                "name": "Projet Principal",
                "description": "Description actuelle projet",
                "weight": 7,
                "primary_root_path": "/srv/workspace/principal",
                "sources": [{
                    "kind": "directory",
                    "path_or_uri": "/srv/workspace/principal/docs",
                    "label": "Docs",
                    "read_only": true
                }],
                "repositories": [{
                    "repo_id": "repo-principal",
                    "root_path": "/srv/workspace/principal",
                    "default_branch": "main"
                }],
                "settings_json": {},
                "state": "active",
                "revision": 3
            }),
            watermark: Some(cursor(41)),
        },
        transport,
    );
    let proj_drawer = state
        .command_drawer
        .as_ref()
        .expect("formulaire ReviseProject ouvert");
    assert_eq!(
        proj_drawer.target_operation(),
        Some(OperationName::ReviseProject)
    );
    assert_eq!(proj_drawer.expected_revision, Revision::new(3));
    assert_eq!(
        proj_drawer
            .fields
            .iter()
            .find(|f| f.key == "name")
            .unwrap()
            .value,
        "Projet Principal"
    );
    assert_eq!(
        proj_drawer
            .fields
            .iter()
            .find(|f| f.key == "description")
            .unwrap()
            .value,
        "Description actuelle projet"
    );
    assert_eq!(
        proj_drawer
            .fields
            .iter()
            .find(|f| f.key == "weight")
            .unwrap()
            .value,
        "7"
    );
    assert_eq!(
        proj_drawer
            .fields
            .iter()
            .find(|f| f.key == "primary_root_path")
            .unwrap()
            .value,
        "/srv/workspace/principal"
    );

    // Éditer le nom -> soumettre -> vérifier préservation sources/repositories & conflit sans révision puis refresh GetProject
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    type_str(&mut state, " Modifié", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    handle_terminal_event(&mut state, ctrl('s'), transport);
    let rev_proj_env = next_sent_command(&mut cmd_rx);
    assert_eq!(
        rev_proj_env.payload["sources"][0]["path_or_uri"].as_str(),
        Some("/srv/workspace/principal/docs"),
        "ReviseProject doit préserver sources : {:?}",
        rev_proj_env.payload
    );
    assert_eq!(
        rev_proj_env.payload["repositories"][0]["repo_id"].as_str(),
        Some("repo-principal"),
        "ReviseProject doit préserver repositories : {:?}",
        rev_proj_env.payload
    );
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::CommandRefused {
            command_id: rev_proj_env.command_id,
            error: IpcError::new(
                ErrorCode::RevisionConflict,
                Some(ReasonCode::AppliedDraftConflict),
                String::from("projet modifié entre-temps"),
                RetryClass::AfterRefresh,
            )
            .with_command_id(rev_proj_env.command_id),
        },
        transport,
    );
    let conflict_refresh_cmds = drain(&mut cmd_rx);
    assert!(
        conflict_refresh_cmds.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetProject,
                ..
            }
        )),
        "conflit sans current_revision doit demander GetProject : {conflict_refresh_cmds:?}"
    );
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetProject,
            project_id: None,
            result: json!({
                "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                "name": "Nom Concurrent Serveur",
                "description": "Description rafraîchie",
                "weight": 8,
                "primary_root_path": "/srv/workspace/principal",
                "sources": [{
                    "kind": "directory",
                    "path_or_uri": "/srv/workspace/principal/docs",
                    "label": "Docs",
                    "read_only": true
                }],
                "repositories": [{
                    "repo_id": "repo-principal",
                    "root_path": "/srv/workspace/principal",
                    "default_branch": "main"
                }],
                "settings_json": {},
                "state": "active",
                "revision": 4
            }),
            watermark: Some(cursor(42)),
        },
        transport,
    );
    let after_conflict = state
        .command_drawer
        .as_ref()
        .expect("tiroir reste ouvert après conflit");
    assert_eq!(after_conflict.expected_revision, Revision::new(4));
    assert_eq!(after_conflict.fields[0].value, "Projet Principal Modifié");
    assert_eq!(after_conflict.fields[1].value, "Description rafraîchie");
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);

    // V1-09b : Basculer panneau Missions ('l') -> 'e' ouvre ReviseGoal pré-rempli avec goal_id, goal.project_id, definition_ref, completion_policy, rev 6
    handle_terminal_event(&mut state, key(KeyCode::Char('l')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('e')), transport);
    let goal_drawer = state
        .command_drawer
        .as_ref()
        .expect("formulaire ReviseGoal ouvert");
    assert_eq!(
        goal_drawer.target_operation(),
        Some(OperationName::ReviseGoal)
    );
    assert_eq!(
        goal_drawer.project_id,
        Some(ProjectId::from_u128(PROJECT_A))
    );
    assert_eq!(goal_drawer.expected_revision, Revision::new(6));
    assert_eq!(
        goal_drawer
            .fields
            .iter()
            .find(|f| f.key == "goal_id")
            .unwrap()
            .value,
        goal_id.to_string()
    );
    assert_eq!(
        goal_drawer
            .fields
            .iter()
            .find(|f| f.key == "definition_ref")
            .unwrap()
            .value,
        "goal.v1.custom"
    );
    assert_eq!(
        goal_drawer
            .fields
            .iter()
            .find(|f| f.key == "completion_policy")
            .unwrap()
            .value,
        "human"
    );
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);

    // S-02 : Approbations lisibles, sélection avec uncertain_actions présent, purge des résolues, & ConfigureGuard
    let action_id = Uuid::from_u128(0xAA01_0001);
    let action_id_2 = Uuid::from_u128(0xAA01_0002);
    let uncertain_id = Uuid::from_u128(0xAA01_00FF);
    let action_digest = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::InspectRecovery,
            project_id: None,
            result: json!({
                "daemon_mode": "ready",
                "storage_corrupt": false,
                "blocked_runs": [],
                "frozen_scopes": [],
                "items": [
                    {
                        "action_id": uncertain_id.to_string(),
                        "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                        "state": "outcome_unknown",
                        "classification": "unknown",
                        "reconcile_strategy": "manual",
                        "reason": "timeout externe",
                        "revision": 2
                    },
                    {
                        "action_id": action_id.to_string(),
                        "run_id": Uuid::from_u128(0xCC01_0001).to_string(),
                        "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                        "scope_key": "github:push:main",
                        "state": "approval_required",
                        "classification": "approval_pending",
                        "reconcile_strategy": "human_approval",
                        "approval_scope": "external_git_push",
                        "payload_hash": action_digest,
                        "last_receipt_hash": "sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
                        "reason": "Validation humaine requise avant push",
                        "allowed_operations": ["ResolveActionApproval"],
                        "revision": 9
                    },
                    {
                        "action_id": action_id_2.to_string(),
                        "run_id": Uuid::from_u128(0xCC01_0002).to_string(),
                        "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                        "scope_key": "slack:post:release",
                        "state": "approval_required",
                        "classification": "approval_pending",
                        "reconcile_strategy": "human_approval",
                        "approval_scope": "external_message",
                        "payload_hash": action_digest,
                        "reason": "Confirmation envoi message",
                        "allowed_operations": ["ResolveActionApproval"],
                        "revision": 3
                    }
                ]
            }),
            watermark: Some(cursor(43)),
        },
        transport,
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('8')), transport);
    state.spaces.terminals.pane = TerminalsPane::ReconciliationAndBackups;
    // Même avec `uncertain_actions` non vide, `Down` traverse jusqu'aux approbations puis sélectionne la 2e !
    handle_terminal_event(&mut state, key(KeyCode::Down), transport);
    handle_terminal_event(&mut state, key(KeyCode::Down), transport);
    assert_eq!(state.spaces.terminals.selected_approval, 1);
    handle_terminal_event(&mut state, key(KeyCode::Char('{')), transport);
    assert_eq!(state.spaces.terminals.selected_approval, 0);

    // Une relecture InspectRecovery qui n'inclut plus `action_id_2` la purge de `approvals`
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::InspectRecovery,
            project_id: None,
            result: json!({
                "daemon_mode": "ready",
                "storage_corrupt": false,
                "blocked_runs": [],
                "frozen_scopes": [],
                "items": [{
                    "action_id": action_id.to_string(),
                    "run_id": Uuid::from_u128(0xCC01_0001).to_string(),
                    "project_id": Uuid::from_u128(PROJECT_A).to_string(),
                    "scope_key": "github:push:main",
                    "state": "approval_required",
                    "classification": "approval_pending",
                    "reconcile_strategy": "human_approval",
                    "approval_scope": "external_git_push",
                    "payload_hash": action_digest,
                    "last_receipt_hash": "sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
                    "reason": "Validation humaine requise avant push",
                    "allowed_operations": ["ResolveActionApproval"],
                    "revision": 9
                }]
            }),
            watermark: Some(cursor(44)),
        },
        transport,
    );
    assert_eq!(state.spaces.terminals.approvals.len(), 1);
    render_once(&mut term, &mut state).unwrap();
    let act_screen = buffer_text(&term);
    assert!(
        act_screen.contains("github:push:main")
            && act_screen.contains("external_git_push")
            && act_screen.contains("Validation humaine requise"),
        "l'approbation doit afficher cible/portée/raison de façon lisible :\n{act_screen}"
    );
    // Ouvrir ResolveActionApproval contextuellement ('A') sans saisir l'UUID ni le SHA-256 à la main
    handle_terminal_event(&mut state, key(KeyCode::Char('A')), transport);
    let app_drawer = state
        .command_drawer
        .as_ref()
        .expect("formulaire ResolveActionApproval ouvert");
    assert_eq!(
        app_drawer.target_operation(),
        Some(OperationName::ResolveActionApproval)
    );
    assert_eq!(app_drawer.expected_revision, Revision::new(9));
    assert_eq!(
        app_drawer
            .fields
            .iter()
            .find(|f| f.key == "action_id")
            .unwrap()
            .value,
        action_id.to_string()
    );
    assert_eq!(
        app_drawer
            .fields
            .iter()
            .find(|f| f.key == "payload_digest")
            .unwrap()
            .value,
        action_digest
    );
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);

    // S-02b : ConfigureGuard exclut `unix_socket`, ne pré-remplit jamais `unverified`, et fournit `policy.local.fallback.v1` pour `guard_optional`
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ReadGuardHealth,
            project_id: None,
            result: json!({
                "guard_mode": "guard_optional",
                "guard_mapping_profile": "unverified",
                "health_status": "unknown",
                "negotiated_version": null,
                "capabilities": [],
                "last_health_check_ms": null
            }),
            watermark: Some(cursor(45)),
        },
        transport,
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('0')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('G')), transport);
    let guard_drawer = state
        .command_drawer
        .as_ref()
        .expect("formulaire ConfigureGuard ouvert");
    assert_eq!(
        guard_drawer.target_operation(),
        Some(OperationName::ConfigureGuard)
    );
    for expected_key in [
        "guard_mode",
        "transport",
        "endpoint",
        "secret_ref_id",
        "fallback_policy_ref",
        "guard_mapping_profile",
        "reason",
    ] {
        assert!(
            guard_drawer.fields.iter().any(|f| f.key == expected_key),
            "ConfigureGuard doit exposer {expected_key}"
        );
    }
    let transport_field = guard_drawer
        .fields
        .iter()
        .find(|f| f.key == "transport")
        .unwrap();
    assert_eq!(
        transport_field.kind,
        FieldKind::Enum(&["none", "https_tls", "https_mtls"])
    );
    let mapping_val = &guard_drawer
        .fields
        .iter()
        .find(|f| f.key == "guard_mapping_profile")
        .unwrap()
        .value;
    assert_ne!(mapping_val, "unverified");
    assert_eq!(mapping_val, "unleash.guard_mapping.approval_v1");
    assert_eq!(
        guard_drawer
            .fields
            .iter()
            .find(|f| f.key == "fallback_policy_ref")
            .unwrap()
            .value,
        "policy.local.fallback.v1"
    );
    assert_eq!(
        guard_drawer
            .fields
            .iter()
            .find(|f| f.key == "transport")
            .unwrap()
            .value,
        "https_tls"
    );

    // 1) Soumission en `guard_optional` : fallback_policy_ref présent, transport != none, mapping approval_v1
    handle_terminal_event(&mut state, ctrl('s'), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let guard_opt_env = next_sent_command(&mut cmd_rx);
    assert_eq!(guard_opt_env.command_type, "ConfigureGuard");
    let guard_opt_cfg = guard_opt_env.payload["config"].as_object().unwrap();
    assert_eq!(guard_opt_cfg["guard_mode"], json!("guard_optional"));
    assert_eq!(guard_opt_cfg["transport"], json!("https_tls"));
    assert_eq!(
        guard_opt_cfg["fallback_policy_ref"],
        json!("policy.local.fallback.v1")
    );
    assert_eq!(
        guard_opt_cfg["guard_mapping_profile"],
        json!("unleash.guard_mapping.approval_v1")
    );
    apply_backend_update_with_transport(
        &mut state,
        receipt_with_state(
            guard_opt_env.command_id,
            guard_opt_env.aggregate_id,
            1,
            46,
            ReceiptState::Completed,
            None,
        ),
        transport,
    );
    let _ = drain(&mut cmd_rx);

    // 2) Passage `guard_optional -> guard_required` : fallback_policy_ref vidé à `""` et `null` sur le fil
    handle_terminal_event(&mut state, key(KeyCode::Char('G')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char(' ')), transport);
    let guard_req_drawer = state.command_drawer.as_ref().unwrap();
    assert_eq!(
        guard_req_drawer
            .fields
            .iter()
            .find(|f| f.key == "guard_mode")
            .unwrap()
            .value,
        "guard_required"
    );
    assert_eq!(
        guard_req_drawer
            .fields
            .iter()
            .find(|f| f.key == "fallback_policy_ref")
            .unwrap()
            .value,
        ""
    );
    handle_terminal_event(&mut state, ctrl('s'), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let guard_req_env = next_sent_command(&mut cmd_rx);
    assert_eq!(guard_req_env.command_type, "ConfigureGuard");
    let guard_req_cfg = guard_req_env.payload["config"].as_object().unwrap();
    assert_eq!(guard_req_cfg["guard_mode"], json!("guard_required"));
    assert_eq!(guard_req_cfg["transport"], json!("https_tls"));
    assert_eq!(guard_req_cfg["fallback_policy_ref"], Value::Null);
    assert_eq!(
        guard_req_cfg["guard_mapping_profile"],
        json!("unleash.guard_mapping.approval_v1")
    );
    apply_backend_update_with_transport(
        &mut state,
        receipt_with_state(
            guard_req_env.command_id,
            guard_req_env.aggregate_id,
            1,
            47,
            ReceiptState::Completed,
            None,
        ),
        transport,
    );
    let _ = drain(&mut cmd_rx);

    // 3) Cycle `guard_optional -> guard_required -> broker_only` : tous les champs externes à `null` + `none` + `none_accepted`
    handle_terminal_event(&mut state, key(KeyCode::Char('G')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char(' ')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char(' ')), transport);
    let guard_broker_drawer = state.command_drawer.as_ref().unwrap();
    assert_eq!(
        guard_broker_drawer
            .fields
            .iter()
            .find(|f| f.key == "guard_mode")
            .unwrap()
            .value,
        "broker_only"
    );
    assert_eq!(
        guard_broker_drawer
            .fields
            .iter()
            .find(|f| f.key == "transport")
            .unwrap()
            .value,
        "none"
    );
    assert_eq!(
        guard_broker_drawer
            .fields
            .iter()
            .find(|f| f.key == "guard_mapping_profile")
            .unwrap()
            .value,
        "none_accepted"
    );
    handle_terminal_event(&mut state, ctrl('s'), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let guard_broker_env = next_sent_command(&mut cmd_rx);
    assert_eq!(guard_broker_env.command_type, "ConfigureGuard");
    let guard_broker_cfg = guard_broker_env.payload["config"].as_object().unwrap();
    assert_eq!(guard_broker_cfg["guard_mode"], json!("broker_only"));
    assert_eq!(guard_broker_cfg["transport"], json!("none"));
    assert_eq!(guard_broker_cfg["endpoint"], Value::Null);
    assert_eq!(guard_broker_cfg["secret_ref_id"], Value::Null);
    assert_eq!(guard_broker_cfg["fallback_policy_ref"], Value::Null);
    assert_eq!(
        guard_broker_cfg["guard_mapping_profile"],
        json!("none_accepted")
    );
    apply_backend_update_with_transport(
        &mut state,
        receipt_with_state(
            guard_broker_env.command_id,
            guard_broker_env.aggregate_id,
            1,
            48,
            ReceiptState::Completed,
            None,
        ),
        transport,
    );

    // S-03 : Connecteurs champs canoniques (`status`, `consented_scopes`, `ovpt_official`) + ListConnectorAccounts `project_id: None` + oauth_pkce vs secret_ref
    let _ = drain(&mut cmd_rx);
    handle_terminal_event(&mut state, key(KeyCode::Char('r')), transport);
    let refresh_settings_cmds = drain(&mut cmd_rx);
    assert!(
        refresh_settings_cmds.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::ListConnectorAccounts,
                project_id: None,
                ..
            }
        )),
        "ListConnectorAccounts doit toujours passer project_id: None : {refresh_settings_cmds:?}"
    );
    let acc_id = Uuid::from_u128(0xDD01_0001);
    let disc_id = Uuid::from_u128(0xDD01_0002);
    let notion_id = Uuid::from_u128(0xDD01_0003);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ListConnectorAccounts,
            project_id: None,
            result: json!({
                "accounts": [
                    {
                        "account_id": acc_id.to_string(),
                        "provider": "google_drive",
                        "status": "active",
                        "consented_scopes": ["drive.readonly", "drive.metadata"],
                        "client_profile": "ovpt_official",
                        "revision": 2
                    },
                    {
                        "account_id": disc_id.to_string(),
                        "provider": "google_drive",
                        "status": "auth_required",
                        "consented_scopes": ["drive.readonly"],
                        "client_profile": "ovpt_official",
                        "revision": 1
                    },
                    {
                        "account_id": notion_id.to_string(),
                        "provider": "notion",
                        "status": "disconnected",
                        "consented_scopes": [],
                        "client_profile": "internal_token",
                        "secret_ref_id": "sec-notion-01",
                        "revision": 1
                    }
                ]
            }),
            watermark: Some(cursor(46)),
        },
        transport,
    );
    state.spaces.settings.pane = SettingsPane::ConnectorsOAuth;
    render_once(&mut term, &mut state).unwrap();
    let settings_screen = buffer_text(&term);
    assert!(
        settings_screen.contains("drive.readonly")
            && settings_screen.contains("Nom Concurrent Serveur")
            && settings_screen.contains(&Uuid::from_u128(PROJECT_A).to_string()),
        "Settings doit afficher consented_scopes et le nom + ID du projet :\n{settings_screen}"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('o')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let conn_env = next_sent_command(&mut cmd_rx);
    assert_eq!(
        conn_env.command_type, "TestConnectorAccount",
        "status=\"active\" doit déclencher TestConnectorAccount et non ConnectAccount"
    );
    assert_eq!(
        conn_env
            .payload
            .get("connector_account_id")
            .and_then(Value::as_str),
        Some(acc_id.to_string().as_str())
    );
    assert_eq!(
        conn_env.payload.get("auth_mode").and_then(Value::as_str),
        Some("oauth_pkce")
    );
    apply_backend_update_with_transport(
        &mut state,
        receipt_with_state(
            conn_env.command_id,
            conn_env.aggregate_id,
            2,
            47,
            ReceiptState::Completed,
            None,
        ),
        transport,
    );
    let _ = drain(&mut cmd_rx);

    // 2e connecteur (`google_drive`, `auth_required`) -> ConnectAccount OAuth PKCE (`pkce: true`, `client_profile: ovpt_official`)
    handle_terminal_event(&mut state, key(KeyCode::Down), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('o')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let pkce_env = next_sent_command(&mut cmd_rx);
    assert_eq!(pkce_env.command_type, "ConnectAccount");
    assert_eq!(
        pkce_env.payload.get("pkce").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        pkce_env
            .payload
            .get("client_profile")
            .and_then(Value::as_str),
        Some("ovpt_official")
    );
    assert!(pkce_env.payload.get("secret_ref_id").is_none());
    apply_backend_update_with_transport(
        &mut state,
        receipt_with_state(
            pkce_env.command_id,
            pkce_env.aggregate_id,
            1,
            48,
            ReceiptState::Completed,
            None,
        ),
        transport,
    );
    let _ = drain(&mut cmd_rx);

    // 3e connecteur (`notion`) -> ConnectAccount secret_ref (`client_profile: internal_token`, `secret_ref_id`, sans `pkce: true`)
    handle_terminal_event(&mut state, key(KeyCode::Down), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('o')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let notion_env = next_sent_command(&mut cmd_rx);
    assert_eq!(notion_env.command_type, "ConnectAccount");
    assert_eq!(
        notion_env.payload.get("auth_mode").and_then(Value::as_str),
        Some("secret_ref")
    );
    assert_eq!(
        notion_env
            .payload
            .get("client_profile")
            .and_then(Value::as_str),
        Some("internal_token")
    );
    assert_eq!(
        notion_env
            .payload
            .get("secret_ref_id")
            .and_then(Value::as_str),
        Some("sec-notion-01")
    );
    assert!(notion_env.payload.get("pkce").is_none());
    apply_backend_update_with_transport(
        &mut state,
        receipt_with_state(
            notion_env.command_id,
            notion_env.aggregate_id,
            1,
            49,
            ReceiptState::Completed,
            None,
        ),
        transport,
    );
    let _ = drain(&mut cmd_rx);

    // ConnectAccount via Ctrl+P alors qu'un compte OAuth actif existant (revision=2) est sélectionné -> agg frais + ExpectedRevision(0)
    handle_terminal_event(&mut state, key(KeyCode::Up), transport);
    handle_terminal_event(&mut state, key(KeyCode::Up), transport);
    assert_eq!(state.spaces.settings.selected_connector, 0);
    handle_terminal_event(&mut state, ctrl('p'), transport);
    type_str(&mut state, "ConnectAccount", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let pkce_palette_drawer = state
        .command_drawer
        .as_ref()
        .expect("formulaire ConnectAccount ouvert via palette");
    assert_eq!(
        pkce_palette_drawer.target_operation(),
        Some(OperationName::ConnectAccount)
    );
    handle_terminal_event(&mut state, ctrl('s'), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let palette_pkce_env = next_sent_command(&mut cmd_rx);
    assert_eq!(palette_pkce_env.command_type, "ConnectAccount");
    assert_ne!(palette_pkce_env.aggregate_id, acc_id);
    assert!(!palette_pkce_env.aggregate_id.is_nil());
    assert_eq!(palette_pkce_env.expected_revision, Revision::INITIAL);
    assert_eq!(
        palette_pkce_env
            .payload
            .get("auth_mode")
            .and_then(Value::as_str),
        Some("oauth_pkce")
    );
    assert_eq!(
        palette_pkce_env
            .payload
            .get("pkce")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        palette_pkce_env
            .payload
            .get("client_profile")
            .and_then(Value::as_str),
        Some("ovpt_official")
    );
    assert!(palette_pkce_env.payload.get("secret_ref_id").is_none());
    apply_backend_update_with_transport(
        &mut state,
        receipt_with_state(
            palette_pkce_env.command_id,
            palette_pkce_env.aggregate_id,
            1,
            50,
            ReceiptState::Completed,
            None,
        ),
        transport,
    );
    let _ = drain(&mut cmd_rx);

    // S-04a : Conservation sélection Activity/Processes lors du refresh
    let term_1 = Uuid::from_u128(0xEE01_0001);
    let term_2 = Uuid::from_u128(0xEE01_0002);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ListProcesses,
            project_id: None,
            result: json!({
                "processes": [
                    { "terminal_id": term_1.to_string(), "process_run_uuid": term_1.to_string(), "state": "running", "revision": 1 },
                    { "terminal_id": term_2.to_string(), "process_run_uuid": term_2.to_string(), "state": "running", "revision": 2 }
                ]
            }),
            watermark: Some(cursor(43)),
        },
        transport,
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('8')), transport);
    state.spaces.terminals.pane = TerminalsPane::ProcessesAndPty;
    handle_terminal_event(&mut state, key(KeyCode::Down), transport);
    assert_eq!(state.spaces.terminals.selected_process, 1);

    // Refresh avec permutation de l'ordre : la sélection reste sur `term_2`
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ListProcesses,
            project_id: None,
            result: json!({
                "processes": [
                    { "terminal_id": term_2.to_string(), "process_run_uuid": term_2.to_string(), "state": "running", "revision": 3 },
                    { "terminal_id": term_1.to_string(), "process_run_uuid": term_1.to_string(), "state": "stopped", "revision": 2 }
                ]
            }),
            watermark: Some(cursor(44)),
        },
        transport,
    );
    assert_eq!(
        state.spaces.terminals.processes[state.spaces.terminals.selected_process].terminal_id,
        term_2.to_string(),
        "la sélection du terminal doit être conservée par identifiant après relecture"
    );

    // S-04b : Workflows / Runs relié à SearchEvents + `état · mission · version · dernière observation` + `Coût inconnu`
    let run_id = RunId::from_u128(0xFF01_0001);
    let mission_id = MissionId::from_u128(MISSION_A);
    handle_terminal_event(&mut state, key(KeyCode::Char('5')), transport);
    assert_eq!(state.spaces.workflows_view, WorkflowsSubView::Runs);
    let _ = drain(&mut cmd_rx);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::WorkflowProjects {
            result: Ok((
                json!([{"project_id": ProjectId::from_u128(PROJECT_A), "name": "Projet Principal"}]),
                Some(cursor(45)),
            )),
        },
        transport,
    );
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let page_ticket = match drain(&mut cmd_rx).into_iter().next().unwrap() {
        BackendCommand::ListRuns { ticket, .. } => ticket,
        other => panic!("ListRuns attendu : {other:?}"),
    };
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::WorkflowPage {
            ticket: page_ticket,
            result: Ok((
                RunPage {
                    project_id: ProjectId::from_u128(PROJECT_A),
                    items: vec![RunListEntry {
                        run_id,
                        mission_id,
                        workflow_version_id: String::from("demo.reconcile.csv:2"),
                        state: RunState::Succeeded,
                        revision: Revision::new(4),
                        purpose: RunPurpose::Operational,
                    }],
                    next_cursor: None,
                    coverage: RunPageCoverage {
                        status: RunCoverageStatus::Complete,
                    },
                },
                cursor(46),
            )),
        },
        transport,
    );
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let detail_ticket = match drain(&mut cmd_rx).into_iter().next().unwrap() {
        BackendCommand::GetRun { ticket, .. } => ticket,
        other => panic!("GetRun attendu : {other:?}"),
    };
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetRun,
            project_id: None,
            result: json!({
                "run_id": run_id.to_string(),
                "project_id": ProjectId::from_u128(PROJECT_A).to_string(),
                "mission_id": mission_id.to_string(),
                "workflow_version_id": "demo.reconcile.csv:2",
                "definition_hash": ZERO_DIGEST,
                "effective_bundle_hash": ALT_DIGEST,
                "state": "succeeded",
                "revision": 4,
                "purpose": "operational",
                "plan": null
            }),
            watermark: Some(cursor(47)),
        },
        transport,
    );
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::WorkflowDetail {
            ticket: detail_ticket,
            result: Ok((String::from("demo.reconcile.csv:2"), cursor(47))),
        },
        transport,
    );
    let after_detail_cmds = drain(&mut cmd_rx);
    assert!(
        after_detail_cmds.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::SearchEvents,
                payload,
                ..
            } if payload.get("aggregate_id").and_then(Value::as_str) == Some(&run_id.to_string())
        )),
        "ouvrir un run doit interroger SearchEvents pour ce run : {after_detail_cmds:?}"
    );
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::SearchEvents,
            project_id: None,
            result: json!({
                "items": [
                    {
                        "event_id": Uuid::from_u128(0x1111_2222_0001).to_string(),
                        "stream_id": StreamId::from_u128(STREAM).to_string(),
                        "sequence": 48,
                        "event_type": "StepObservedSucceeded",
                        "schema_version": 1,
                        "occurred_at": "2026-12-02T12:00:05Z",
                        "recorded_at": "2026-12-02T12:00:05Z",
                        "project_id": ProjectId::from_u128(PROJECT_A).to_string(),
                        "aggregate_id": run_id.to_string(),
                        "aggregate_revision": 4,
                        "actor_ref": "harness",
                        "correlation_id": Uuid::from_u128(0x1111_2222_0002).to_string(),
                        "causation": { "kind": "command", "command_id": CommandId::from_u128(0x1111_2222_0003).to_string() },
                        "command_id": null,
                        "payload_hash": ZERO_DIGEST,
                        "payload": { "summary": "Validation CSV terminée" },
                        "sensitivity": "public"
                    },
                    {
                        "event_id": Uuid::from_u128(0x1111_2222_0004).to_string(),
                        "stream_id": StreamId::from_u128(STREAM).to_string(),
                        "sequence": 47,
                        "event_type": "StepStartedLegacy",
                        "schema_version": 1,
                        "occurred_at": "2026-12-02T12:00:01Z",
                        "recorded_at": "2026-12-02T12:00:01Z",
                        "project_id": ProjectId::from_u128(PROJECT_A).to_string(),
                        "aggregate_id": run_id.to_string(),
                        "aggregate_revision": 4,
                        "actor_ref": "harness",
                        "correlation_id": Uuid::from_u128(0x1111_2222_0002).to_string(),
                        "causation": { "kind": "command", "command_id": CommandId::from_u128(0x1111_2222_0003).to_string() },
                        "command_id": null,
                        "payload_hash": ZERO_DIGEST,
                        "payload": { "summary": "Étape ancienne" },
                        "sensitivity": "public"
                    }
                ],
                "next_cursor": null
            }),
            watermark: Some(cursor(48)),
        },
        transport,
    );
    render_once(&mut term, &mut state).unwrap();
    let wf_screen = buffer_text(&term);
    assert!(
        wf_screen.contains("succeeded")
            && wf_screen.contains(&mission_id.to_string())
            && wf_screen.contains("demo.reconcile.csv:2")
            && wf_screen.contains("StepObservedSucceeded")
            && wf_screen.contains("Coût inconnu"),
        "le détail run doit afficher état/mission/version/dernière observation (seq 48 DESC) et Coût inconnu (jamais 0) :\n{wf_screen}"
    );
    assert!(
        wf_screen.contains("Dernière observation : StepObservedSucceeded"),
        "SearchEvents DESC doit retenir seq 48 et non .last() (seq 47) :\n{wf_screen}"
    );
    assert_eq!(
        state.spaces.terminals.last_observation.as_deref(),
        Some("StepObservedSucceeded (Validation CSV terminée)"),
        "TerminalsState SearchEvents DESC doit aussi retenir seq 48 comme dernière observation"
    );
}
