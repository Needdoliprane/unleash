// SPDX-License-Identifier: Apache-2.0
//! Tests TDD des constats d'audit `FUN-002` (cycle complet `ApplyGuidedSetup` :
//! `Create -> Edit -> Validate -> Preview -> Apply` + invalidation locale + recouvrement refus)
//! et `FUN-004` (zéro impasse de navigation : exécution clavier complète des 108 commandes client
//! sur les 58 groupes `PAR-*` + onboarding profil vierge via `UnleashClient` socket IPC).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    clippy::print_stdout
)]

use std::collections::{BTreeMap, BTreeSet};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use futures_core::Stream;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use unleash_client::ClientConfig;
use unleash_domain::{
    AuthorityGeneration, CommandId, DaemonEpoch, DaemonInstanceId, ReceiptId, Revision, Sequence,
    StreamId,
};
use unleash_platform::bind_private_unix_listener;
use unleash_protocol::dto::{
    AcceptStepPayload, ApplyGuidedSetupPayload, AssignDocumentScopePayload, AssignResourcePayload,
    AttachDiscoveryReceiptPayload, BeginSecretImportPayload, BindRolePayload,
    CancelAccountConnectionPayload, CancelRunPayload, ConfigureWatchPayload, ConnectAccountPayload,
    CreateAutomationDraftPayload, CreateGoalPayload, CreateGuidedSetupDraftPayload,
    CreateReportSnapshotPayload, CreateRoleDraftPayload, CreateSkillDraftPayload,
    DeprecateAutomationVersionPayload, DeprecateRoleVersionPayload, DeprecateSkillVersionPayload,
    DisconnectAccountPayload, DraftWorkflowFromIntentPayload, EvaluateAutomationDraftPayload,
    ExportBundlePayload, ExportReportPayload, ImportAutomationDataPayload, LearnAutomationPayload,
    NormalizeWorkflowDraftPayload, PauseRunPayload, PublishAutomationVersionPayload,
    PublishIntegrationPayload, PublishRoleVersionPayload, PublishSkillVersionPayload,
    RebuildIndexPayload, ReconcileActionPayload, RecordDeclassificationDecisionPayload,
    RecordGoalDecisionPayload, RecordMissionDecisionPayload, RefreshResourcePayload,
    RemoveAssignmentPayload, RepairAutomationPayload, RequestAgentReassignmentPayload,
    RequestContextCompactionPayload, RequestCorrectionPayload, RequestDependencyPayload,
    RequestInterruptionPayload, RequestSkillEvaluationPayload, ResolveActionApprovalPayload,
    ResolveActionOutcomePayload, RestoreBackupPayload, ResumeRecoveredInvocationPayload,
    ResumeRunPayload, ResumeSubjectPayload, RetireWorktreePayload, ReviseGoalPayload,
    ReviseMissionPayload, RevokeAutomationVersionPayload, RevokeRoleVersionPayload,
    RevokeSecretReferencePayload, RevokeSkillVersionPayload, RevokeSubjectPayload,
    SaveAutomationDraftPayload, SaveGuidedSetupDraftPayload, SaveRoleDraftPayload,
    SaveSkillDraftPayload, SendHumanMessagePayload, SimulateWorkflowPayload, StopProcessPayload,
    SuspendSubjectPayload, TestConnectorAccountPayload, ValidateAutomationDataPayload,
    ValidateAutomationDraftPayload, ValidateBackupPayload, ValidateGuidedSetupPayload,
    ValidateRolePayload, ValidateSkillPayload,
};
use unleash_protocol::git_integration::PrepareIntegrationPayload;
use unleash_protocol::{
    AssignTaskPayload, ClientKind, CommandEnvelope, CommandReceipt, CreateRunPayload,
    CreateWorkflowDraftPayload, DeclareWorkIntentPayload, DiscoverResourcesPayload, ErrorCode,
    EventCursor, HelloRequest, HelloResponse, IpcError, MAX_FRAME_BYTES, OperationKind,
    OperationName, ProtocolVersion, PublishWorkflowVersionPayload, QueryEnvelope, QueryResponse,
    ReasonCode, ReceiptState, ReconcileProcessPayload, RecordDiscoveryDecisionPayload, RetryClass,
    SaveWorkflowDraftPayload, SetProviderProfilePayload, TestProviderProfilePayload,
    ValidateWorkflowDraftPayload, from_json_str_strict,
};
use unleash_testkit::local_test_dir;
use unleash_tui::spaces::overview_panel::OverviewSubView;
use unleash_tui::spaces::parity::PARITY_GROUPS;
use unleash_tui::{
    BackendCommand, BackendUpdate, InputMode, Space, TerminalCapabilities, TuiState,
    apply_backend_update_with_transport, handle_terminal_event, render_once, run_backend_io_worker,
    run_tui_loop,
};
use uuid::Uuid;

const LINEAGE: u128 = 0x0000_0000_0000_4000_8000_0000_0000_0100;
const PROJECT: u128 = 0xa73b_59d2_4579_4abc_a6b6_6e17_f1e8_0ea0;
const MISSION: u128 = 0x15f6_5a93_7bdc_4276_bb74_2bf8_830b_5b57;
const STREAM: u128 = 0x0202_0000_0000_0000_0000_0000_0000_0001;
const ZERO_DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
const ALT_DIGEST: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";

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

fn completed_receipt(
    command_id: CommandId,
    aggregate_id: Uuid,
    revision: u64,
    seq: u64,
    result_ref: Option<String>,
) -> BackendUpdate {
    BackendUpdate::Receipt {
        receipt: CommandReceipt {
            receipt_id: ReceiptId::from_u128(0x9000 + u128::from(seq)),
            command_id,
            accepted_at: "2026-12-01T12:00:00Z".parse().unwrap(),
            aggregate_id,
            new_revision: Revision::new(revision),
            operation_id: None,
            state: ReceiptState::Completed,
            event_cursor: cursor(seq),
            result_ref,
        },
    }
}

fn connected_empty_state() -> TuiState {
    let mut state = TuiState::new(TerminalCapabilities::default());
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
    state
}

fn connected_populated_state() -> TuiState {
    let mut state = connected_empty_state();
    let snap = json!({
        "daemon": {
            "authority_generation": AuthorityGeneration::from_u128(LINEAGE).to_string(),
            "mode": "ready",
        },
        "projects": [{
            "project_id": Uuid::from_u128(PROJECT).to_string(),
            "name": "Alpha",
            "weight": 5,
            "state": "active",
            "revision": 3,
            "created_at_ms": 1,
        }],
        "missions": [{
            "mission_id": Uuid::from_u128(MISSION).to_string(),
            "goal_id": null,
            "project_id": Uuid::from_u128(PROJECT).to_string(),
            "owner_kind": "user",
            "completion_policy": "mechanical",
            "state": "active",
            "revision": 4,
        }],
        "terminals": [],
    });
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetStateSnapshot,
            result: snap,
            watermark: Some(cursor(10)),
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
        "exactement une mutation SendCommand attendue, trouvé : {sent:?}"
    );
    sent.into_iter().next().unwrap()
}

// ---------------------------------------------------------------------------
// FUN-002 : Cycle complet Guided Setup + payload contract + recovery
// ---------------------------------------------------------------------------

#[test]
fn fun002_guided_setup_full_lifecycle_edit_invalidation_validation_preview_apply() {
    let mut state = connected_empty_state();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(32);
    let transport = Some(&cmd_tx);

    // 0. Réponse réelle ListGuidedTemplatesResponse (champ `items`, `label`, `mode`, `prerequisites`)
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ListGuidedTemplates,
            result: json!({
                "items": [
                    {
                        "template_id": "template.reconcile-csv",
                        "version": 1,
                        "digest": ZERO_DIGEST,
                        "label": "Rapprocher deux CSV (daemon)",
                        "description": "Replay deterministe sans appel modele",
                        "mode": "forbidden",
                        "status": "ready",
                        "scope_kind": "global",
                        "prerequisites": [],
                        "required_sources": ["left.csv", "right.csv"],
                        "target_ref": { "kind": "workflow", "id": "demo.reconcile.csv" },
                        "recommended": true
                    },
                    {
                        "template_id": "template.dev-merge-only",
                        "version": 1,
                        "digest": ALT_DIGEST,
                        "label": "Developper puis integrer",
                        "description": "Supervision bornee sur depot",
                        "mode": "dev_workflow",
                        "status": "needs_prerequisites",
                        "scope_kind": "global",
                        "prerequisites": ["registered_repository"],
                        "required_sources": [],
                        "target_ref": { "kind": "workflow", "id": "workflow.merge-only" },
                        "recommended": false
                    }
                ],
                "next_cursor": null
            }),
            watermark: Some(cursor(11)),
        },
        transport,
    );
    assert_eq!(
        state.spaces.overview_meta.templates[0].title,
        "Rapprocher deux CSV (daemon)"
    );

    // Entrer dans DashboardAndOnboarding ('g')
    handle_terminal_event(&mut state, key(KeyCode::Char('g')), transport);
    assert_eq!(
        state.spaces.overview_meta.sub_view,
        OverviewSubView::DashboardAndOnboarding
    );

    // Refus local avant création/validation/aperçu ('a' ne doit RIEN émettre et guider l'utilisateur)
    handle_terminal_event(&mut state, key(KeyCode::Char('a')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "ApplyGuidedSetup sans validation/aperçu doit être refusé localement"
    );
    assert!(
        state
            .status_line
            .contains("Valider puis prévisualiser avant d'appliquer"),
        "guidage attendu dans status_line : {}",
        state.status_line
    );

    // 1. CreateGuidedSetupDraft ('n' -> 'y')
    handle_terminal_event(&mut state, key(KeyCode::Char('n')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "confirmation requise avant création"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);

    let create_env = next_sent_command(&mut cmd_rx);
    assert_eq!(create_env.command_type, "CreateGuidedSetupDraft");
    assert!(!create_env.aggregate_id.is_nil(), "draft_id non nul requis");
    assert_eq!(create_env.expected_revision, Revision::INITIAL);
    let create_payload: CreateGuidedSetupDraftPayload =
        serde_json::from_value(Value::Object(create_env.payload.clone()))
            .expect("CreateGuidedSetupDraftPayload conforme");
    assert_eq!(create_payload.template_id, "template.reconcile-csv");
    assert!(
        create_payload
            .goal
            .as_deref()
            .is_some_and(|g| !g.trim().is_empty()),
        "goal non vide requis pour validation"
    );
    assert!(
        !create_payload.completion_criteria.is_empty(),
        "completion_criteria non vide requis"
    );
    let draft_id = create_env.aggregate_id;

    // Reçu CreateGuidedSetupDraft (rev 1) -> demande GetGuidedSetupDraft
    apply_backend_update_with_transport(
        &mut state,
        completed_receipt(create_env.command_id, draft_id, 1, 12, None),
        transport,
    );
    let after_create = drain(&mut cmd_rx);
    assert!(
        after_create.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetGuidedSetupDraft,
                ..
            }
        )),
        "GetGuidedSetupDraft doit suivre CreateGuidedSetupDraft : {after_create:?}"
    );
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupDraft,
            result: json!({
                "draft_id": draft_id.to_string(),
                "name": "Rapprochement CSV",
                "project_id": null,
                "template_version_id": "template.reconcile-csv@1",
                "content_hash": ZERO_DIGEST,
                "state": "draft",
                "revision": 1,
                "validation_receipt_id": null,
                "preview_hash": null,
                "applied_receipt_id": null,
                "created_by_actor": "tui",
                "created_at_ms": 1,
                "saved_at_ms": 1
            }),
            watermark: Some(cursor(13)),
        },
        transport,
    );

    // 2. ValidateGuidedSetup ('t' -> 'y')
    handle_terminal_event(&mut state, key(KeyCode::Char('t')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let val_env = next_sent_command(&mut cmd_rx);
    assert_eq!(val_env.command_type, "ValidateGuidedSetup");
    assert_eq!(val_env.aggregate_id, draft_id);
    assert_eq!(val_env.expected_revision, Revision::new(1));
    serde_json::from_value::<ValidateGuidedSetupPayload>(Value::Object(val_env.payload.clone()))
        .expect("ValidateGuidedSetupPayload conforme");

    let val1 = Uuid::from_u128(0xAAAA_0001);
    apply_backend_update_with_transport(
        &mut state,
        completed_receipt(
            val_env.command_id,
            draft_id,
            1,
            14,
            Some(format!("guided-validation:{val1}")),
        ),
        transport,
    );
    let after_val = drain(&mut cmd_rx);
    assert!(after_val.iter().any(|c| matches!(
        c,
        BackendCommand::Query {
            operation: OperationName::GetGuidedSetupValidation,
            ..
        }
    )));
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupValidation,
            result: json!({
                "validation_id": val1.to_string(),
                "draft_id": draft_id.to_string(),
                "draft_revision": 1,
                "content_hash": ZERO_DIGEST,
                "template_version_id": "template.reconcile-csv@1",
                "catalogue_digest": ZERO_DIGEST,
                "status": "valid",
                "diagnostics": [],
                "missing_prerequisites": [],
                "preview_digest": ZERO_DIGEST,
                "command_receipt_id": ReceiptId::from_u128(0x900E),
                "validated_at_ms": 10
            }),
            watermark: Some(cursor(15)),
        },
        transport,
    );

    // Même après validation, 'a' AVANT GetSetupPreview doit encore refuser localement !
    handle_terminal_event(&mut state, key(KeyCode::Char('a')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "ApplyGuidedSetup sans GetSetupPreview explicite doit être refusé localement"
    );
    assert!(
        state
            .status_line
            .contains("Valider puis prévisualiser avant d'appliquer")
    );

    // 3. Preview (`'p'` -> `GetSetupPreview`)
    handle_terminal_event(&mut state, key(KeyCode::Char('p')), transport);
    let preview_cmds = drain(&mut cmd_rx);
    assert!(
        preview_cmds.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::GetSetupPreview,
                ..
            }
        )),
        "'p' doit émettre GetSetupPreview : {preview_cmds:?}"
    );
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetSetupPreview,
            result: json!({
                "draft_id": draft_id.to_string(),
                "template_id": "template.reconcile-csv",
                "preview_digest": ZERO_DIGEST,
                "source_mode": "replay",
                "steps": ["Créer mission locale", "Préparer plan CSV"],
                "owner_ref": "user:local",
                "agents_required": false,
                "selected_sources": ["a.csv", "b.csv"],
                "locality": null,
                "estimated_budget_micros": null,
                "potential_effects": [],
                "covered_permissions": ["local_read"],
                "missing_permissions": [],
                "input_refs": [],
                "unknown_or_stale_items": []
            }),
            watermark: Some(cursor(16)),
        },
        transport,
    );

    // 4. Édition du brouillon (`'e'`) DOIT invalider validation_id et preview_digest !
    handle_terminal_event(&mut state, key(KeyCode::Char('e')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Down), transport); // focus `goal`
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport); // éditer `goal`
    handle_terminal_event(
        &mut state,
        Event::Paste(String::from(" avec audit")),
        transport,
    );
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport); // valider champ
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport); // fermer éditeur

    // 'a' après édition doit REFUSER car validation_id et preview_digest ont été invalidés !
    handle_terminal_event(&mut state, key(KeyCode::Char('a')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "une édition doit invalider validation/preview et bloquer ApplyGuidedSetup"
    );
    assert!(
        state
            .status_line
            .contains("Valider puis prévisualiser avant d'appliquer"),
        "statut après édition invalidante : {}",
        state.status_line
    );

    // 5. SaveGuidedSetupDraft ('w' -> 'y')
    handle_terminal_event(&mut state, key(KeyCode::Char('w')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let save_env = next_sent_command(&mut cmd_rx);
    assert_eq!(save_env.command_type, "SaveGuidedSetupDraft");
    assert_eq!(save_env.aggregate_id, draft_id);
    assert_eq!(save_env.expected_revision, Revision::new(1));
    let save_payload: SaveGuidedSetupDraftPayload =
        serde_json::from_value(Value::Object(save_env.payload.clone()))
            .expect("SaveGuidedSetupDraftPayload conforme");
    assert!(
        save_payload
            .goal
            .as_deref()
            .is_some_and(|g| g.contains("avec audit"))
    );

    apply_backend_update_with_transport(
        &mut state,
        completed_receipt(save_env.command_id, draft_id, 2, 17, None),
        transport,
    );
    let _ = drain(&mut cmd_rx);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupDraft,
            result: json!({
                "draft_id": draft_id.to_string(),
                "name": "Rapprochement CSV",
                "project_id": null,
                "template_version_id": "template.reconcile-csv@1",
                "content_hash": ALT_DIGEST,
                "state": "draft",
                "revision": 2,
                "validation_receipt_id": null,
                "preview_hash": null,
                "applied_receipt_id": null,
                "created_by_actor": "tui",
                "created_at_ms": 1,
                "saved_at_ms": 2
            }),
            watermark: Some(cursor(18)),
        },
        transport,
    );

    // 6. Re-validate ('t' -> 'y') + Re-preview ('p')
    handle_terminal_event(&mut state, key(KeyCode::Char('t')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let val_env2 = next_sent_command(&mut cmd_rx);
    assert_eq!(val_env2.expected_revision, Revision::new(2));
    let val2 = Uuid::from_u128(0xAAAA_0002);
    apply_backend_update_with_transport(
        &mut state,
        completed_receipt(
            val_env2.command_id,
            draft_id,
            2,
            19,
            Some(format!("guided-validation:{val2}")),
        ),
        transport,
    );
    let _ = drain(&mut cmd_rx);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetGuidedSetupValidation,
            result: json!({
                "validation_id": val2.to_string(),
                "draft_id": draft_id.to_string(),
                "draft_revision": 2,
                "content_hash": ALT_DIGEST,
                "template_version_id": "template.reconcile-csv@1",
                "catalogue_digest": ZERO_DIGEST,
                "status": "valid",
                "diagnostics": [],
                "missing_prerequisites": [],
                "preview_digest": ALT_DIGEST,
                "command_receipt_id": ReceiptId::from_u128(0x9013),
                "validated_at_ms": 20
            }),
            watermark: Some(cursor(20)),
        },
        transport,
    );

    handle_terminal_event(&mut state, key(KeyCode::Char('p')), transport);
    let _ = drain(&mut cmd_rx);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetSetupPreview,
            result: json!({
                "draft_id": draft_id.to_string(),
                "template_id": "template.reconcile-csv",
                "preview_digest": ALT_DIGEST,
                "source_mode": "replay",
                "steps": ["Créer mission finale", "Plan CSV v2"],
                "owner_ref": "user:local",
                "agents_required": false,
                "selected_sources": ["a.csv"],
                "locality": null,
                "estimated_budget_micros": null,
                "potential_effects": [],
                "covered_permissions": ["local_read"],
                "missing_permissions": [],
                "input_refs": [],
                "unknown_or_stale_items": []
            }),
            watermark: Some(cursor(21)),
        },
        transport,
    );

    // Vérifier rendu 120x40, 80x24 et mode linéaire
    let mut term120 = Terminal::new(TestBackend::new(120, 40)).unwrap();
    render_once(&mut term120, &mut state).unwrap();
    let s120 = buffer_text(&term120);
    assert!(
        s120.contains("Créer mission finale")
            || s120.contains("Plan CSV v2")
            || s120.contains("replay"),
        "résumé preview visible en 120x40 :\n{s120}"
    );
    let mut term80 = Terminal::new(TestBackend::new(80, 24)).unwrap();
    state.capabilities.no_color = true;
    state.capabilities.ascii_only = true;
    render_once(&mut term80, &mut state).unwrap();
    state.capabilities.linear_reader_mode = true;
    render_once(&mut term120, &mut state).unwrap();
    assert!(buffer_text(&term120).contains("Créer mission finale"));
    state.capabilities = TerminalCapabilities::default();

    // 7. ApplyGuidedSetup ('a' -> 'y') avec validation_id, preview_digest, draft_id & expected_revision!
    handle_terminal_event(&mut state, key(KeyCode::Char('a')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "confirmation requise avant Apply"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);

    let apply_env = next_sent_command(&mut cmd_rx);
    assert_eq!(apply_env.command_type, "ApplyGuidedSetup");
    assert_eq!(apply_env.aggregate_id, draft_id);
    assert_eq!(apply_env.expected_revision, Revision::new(2));
    assert!(apply_env.payload.contains_key("validation_id"));
    assert!(apply_env.payload.contains_key("preview_digest"));
    let apply_payload: ApplyGuidedSetupPayload =
        serde_json::from_value(Value::Object(apply_env.payload.clone()))
            .expect("ApplyGuidedSetupPayload conforme");
    assert_eq!(
        apply_payload.draft_id.as_deref(),
        Some(draft_id.to_string().as_str())
    );
    assert_eq!(
        apply_payload.validation_id.as_deref(),
        Some(val2.to_string().as_str())
    );
    assert_eq!(
        apply_payload
            .preview_digest
            .map(|d| d.as_prefixed_str())
            .as_deref(),
        Some(ALT_DIGEST)
    );
    assert_eq!(
        apply_payload.template_id.as_deref(),
        Some("template.reconcile-csv")
    );
    assert_eq!(apply_payload.model_policy.as_deref(), Some("forbidden"));
}

#[test]
fn fun002_guided_setup_daemon_refusal_recovery_and_overview_capacity() {
    let mut state = connected_empty_state();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(32);
    let transport = Some(&cmd_tx);

    // GetOverview avec champs top-level (forme réelle du daemon)
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetOverview,
            result: json!({
                "mode": "ready",
                "effective_isolation_mode": "standard",
                "projects_count": 1,
                "active_goals_count": 2,
                "active_missions_count": 1,
                "active_runs_count": 0,
                "active_slots": 2,
                "configured_limit": 8,
                "hard_max_limit": 50,
                "tasks": [{"task_id": "t1", "title": "Init", "state": "ready", "mission_id": null}],
                "alerts": [],
                "guided_setup_drafts": [],
                "next_cursor": null
            }),
            watermark: Some(cursor(5)),
        },
        transport,
    );
    assert!(state.spaces.overview_meta.capacity_loaded);
    assert_eq!(state.spaces.overview_meta.active_slots, 2);
    assert_eq!(state.spaces.overview_meta.effective_limit, 8);
    assert_eq!(state.spaces.overview_meta.pending_tasks, 1);

    // Mettre en place un draft validé et prévisualisé puis simuler refus ValidationMissing & RevisionConflict
    handle_terminal_event(&mut state, key(KeyCode::Char('g')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('n')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let c_env = next_sent_command(&mut cmd_rx);
    let draft_id = c_env.aggregate_id;
    apply_backend_update_with_transport(
        &mut state,
        completed_receipt(c_env.command_id, draft_id, 1, 6, None),
        transport,
    );
    let _ = drain(&mut cmd_rx);

    handle_terminal_event(&mut state, key(KeyCode::Char('t')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let v_env = next_sent_command(&mut cmd_rx);
    let val_id = Uuid::from_u128(0xBEEF_0001);
    apply_backend_update_with_transport(
        &mut state,
        completed_receipt(
            v_env.command_id,
            draft_id,
            1,
            7,
            Some(format!("guided-validation:{val_id}")),
        ),
        transport,
    );
    let _ = drain(&mut cmd_rx);

    handle_terminal_event(&mut state, key(KeyCode::Char('p')), transport);
    let _ = drain(&mut cmd_rx);
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetSetupPreview,
            result: json!({
                "draft_id": draft_id.to_string(),
                "template_id": "template.reconcile-csv",
                "preview_digest": ZERO_DIGEST,
                "source_mode": "replay",
                "steps": ["Step 1"],
                "owner_ref": "user:local",
                "agents_required": false,
                "selected_sources": [],
                "locality": null,
                "estimated_budget_micros": null,
                "potential_effects": [],
                "covered_permissions": [],
                "missing_permissions": [],
                "input_refs": [],
                "unknown_or_stale_items": []
            }),
            watermark: Some(cursor(8)),
        },
        transport,
    );

    handle_terminal_event(&mut state, key(KeyCode::Char('a')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let apply_env = next_sent_command(&mut cmd_rx);

    // Simuler refus daemon ValidationMissing + RevisionConflict
    apply_backend_update_with_transport(
        &mut state,
        BackendUpdate::CommandRefused {
            command_id: apply_env.command_id,
            error: IpcError::new(
                ErrorCode::RevisionConflict,
                Some(ReasonCode::ValidationMissing),
                String::from("aperçu périmé : validation_id expiré"),
                RetryClass::AfterRefresh,
            )
            .with_current_revision(Revision::new(4))
            .with_command_id(apply_env.command_id),
        },
        transport,
    );
    // Après refus stale, un appui 'a' immédiat doit bloquer localement et orienter vers 't' + 'p'
    let _ = drain(&mut cmd_rx);
    handle_terminal_event(&mut state, key(KeyCode::Char('a')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "après refus stale, ré-application directe bloquée jusqu'à re-validation + re-preview"
    );
    assert!(
        state
            .status_line
            .contains("Valider puis prévisualiser avant d'appliquer"),
        "indication de reprise attendue : {}",
        state.status_line
    );
    // La révision resynchronisée (4) doit être reprise par la re-validation suivante ('t' -> 'y')
    handle_terminal_event(&mut state, key(KeyCode::Char('t')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let retry_val = next_sent_command(&mut cmd_rx);
    assert_eq!(retry_val.expected_revision, Revision::new(4));
}

// ---------------------------------------------------------------------------
// FUN-004 : Exécution clavier de TOUTES les 108 commandes client / 58 PAR-*
// ---------------------------------------------------------------------------

fn parse_valid_command_payload(op: OperationName, env: &CommandEnvelope) {
    let val = Value::Object(env.payload.clone());
    match op {
        OperationName::AcceptStep => {
            serde_json::from_value::<AcceptStepPayload>(val).unwrap();
        }
        OperationName::ApplyGuidedSetup => {
            serde_json::from_value::<ApplyGuidedSetupPayload>(val).unwrap();
        }
        OperationName::AssignDocumentScope => {
            serde_json::from_value::<AssignDocumentScopePayload>(val).unwrap();
        }
        OperationName::AssignResource => {
            serde_json::from_value::<AssignResourcePayload>(val).unwrap();
        }
        OperationName::AssignTask => {
            serde_json::from_value::<AssignTaskPayload>(val).unwrap();
        }
        OperationName::AttachDiscoveryReceipt => {
            serde_json::from_value::<AttachDiscoveryReceiptPayload>(val).unwrap();
        }
        OperationName::BeginSecretImport => {
            serde_json::from_value::<BeginSecretImportPayload>(val).unwrap();
            assert!(
                !env.aggregate_id.is_nil(),
                "BeginSecretImport requiert aggregate_id non nul"
            );
            assert_eq!(env.expected_revision, Revision::INITIAL);
        }
        OperationName::BindRole => {
            serde_json::from_value::<BindRolePayload>(val).unwrap();
        }
        OperationName::CancelAccountConnection => {
            serde_json::from_value::<CancelAccountConnectionPayload>(val).unwrap();
        }
        OperationName::CancelRun => {
            serde_json::from_value::<CancelRunPayload>(val).unwrap();
        }
        OperationName::ConfigureWatch => {
            serde_json::from_value::<ConfigureWatchPayload>(val).unwrap();
        }
        OperationName::ConnectAccount => {
            serde_json::from_value::<ConnectAccountPayload>(val).unwrap();
        }
        OperationName::CreateAutomationDraft => {
            serde_json::from_value::<CreateAutomationDraftPayload>(val).unwrap();
        }
        OperationName::CreateGoal => {
            serde_json::from_value::<CreateGoalPayload>(val).unwrap();
        }
        OperationName::CreateGuidedSetupDraft => {
            serde_json::from_value::<CreateGuidedSetupDraftPayload>(val).unwrap();
        }
        OperationName::CreateReportSnapshot => {
            serde_json::from_value::<CreateReportSnapshotPayload>(val).unwrap();
        }
        OperationName::CreateRoleDraft => {
            serde_json::from_value::<CreateRoleDraftPayload>(val).unwrap();
        }
        OperationName::CreateRun => {
            serde_json::from_value::<CreateRunPayload>(val).unwrap();
        }
        OperationName::CreateSkillDraft => {
            serde_json::from_value::<CreateSkillDraftPayload>(val).unwrap();
        }
        OperationName::CreateWorkflowDraft => {
            serde_json::from_value::<CreateWorkflowDraftPayload>(val).unwrap();
        }
        OperationName::DeclareWorkIntent => {
            serde_json::from_value::<DeclareWorkIntentPayload>(val).unwrap();
        }
        OperationName::DeprecateAutomationVersion => {
            serde_json::from_value::<DeprecateAutomationVersionPayload>(val).unwrap();
        }
        OperationName::DeprecateRoleVersion => {
            serde_json::from_value::<DeprecateRoleVersionPayload>(val).unwrap();
        }
        OperationName::DeprecateSkillVersion => {
            serde_json::from_value::<DeprecateSkillVersionPayload>(val).unwrap();
        }
        OperationName::DisconnectAccount => {
            serde_json::from_value::<DisconnectAccountPayload>(val).unwrap();
        }
        OperationName::DiscoverResources => {
            serde_json::from_value::<DiscoverResourcesPayload>(val).unwrap();
        }
        OperationName::DraftWorkflowFromIntent => {
            serde_json::from_value::<DraftWorkflowFromIntentPayload>(val).unwrap();
        }
        OperationName::EvaluateAutomationDraft => {
            serde_json::from_value::<EvaluateAutomationDraftPayload>(val).unwrap();
        }
        OperationName::ExportBundle => {
            serde_json::from_value::<ExportBundlePayload>(val).unwrap();
        }
        OperationName::ExportReport => {
            serde_json::from_value::<ExportReportPayload>(val).unwrap();
        }
        OperationName::ImportAutomationData => {
            serde_json::from_value::<ImportAutomationDataPayload>(val).unwrap();
        }
        OperationName::LearnAutomation => {
            serde_json::from_value::<LearnAutomationPayload>(val).unwrap();
        }
        OperationName::NormalizeWorkflowDraft => {
            serde_json::from_value::<NormalizeWorkflowDraftPayload>(val).unwrap();
        }
        OperationName::PauseRun => {
            serde_json::from_value::<PauseRunPayload>(val).unwrap();
        }
        OperationName::PrepareIntegration => {
            serde_json::from_value::<PrepareIntegrationPayload>(val).unwrap();
        }
        OperationName::PublishAutomationVersion => {
            serde_json::from_value::<PublishAutomationVersionPayload>(val).unwrap();
        }
        OperationName::PublishIntegration => {
            serde_json::from_value::<PublishIntegrationPayload>(val).unwrap();
        }
        OperationName::PublishRoleVersion => {
            serde_json::from_value::<PublishRoleVersionPayload>(val).unwrap();
        }
        OperationName::PublishSkillVersion => {
            serde_json::from_value::<PublishSkillVersionPayload>(val).unwrap();
        }
        OperationName::PublishWorkflowVersion => {
            serde_json::from_value::<PublishWorkflowVersionPayload>(val).unwrap();
        }
        OperationName::RebuildIndex => {
            serde_json::from_value::<RebuildIndexPayload>(val).unwrap();
        }
        OperationName::ReconcileAction => {
            serde_json::from_value::<ReconcileActionPayload>(val).unwrap();
        }
        OperationName::ReconcileProcess => {
            let p: ReconcileProcessPayload = serde_json::from_value(val).unwrap();
            p.validate().unwrap();
        }
        OperationName::RecordDeclassificationDecision => {
            serde_json::from_value::<RecordDeclassificationDecisionPayload>(val).unwrap();
        }
        OperationName::RecordDiscoveryDecision => {
            serde_json::from_value::<RecordDiscoveryDecisionPayload>(val).unwrap();
        }
        OperationName::RecordGoalDecision => {
            serde_json::from_value::<RecordGoalDecisionPayload>(val).unwrap();
        }
        OperationName::RecordMissionDecision => {
            serde_json::from_value::<RecordMissionDecisionPayload>(val).unwrap();
        }
        OperationName::RefreshResource => {
            serde_json::from_value::<RefreshResourcePayload>(val).unwrap();
        }
        OperationName::RemoveAssignment => {
            serde_json::from_value::<RemoveAssignmentPayload>(val).unwrap();
        }
        OperationName::RepairAutomation => {
            serde_json::from_value::<RepairAutomationPayload>(val).unwrap();
        }
        OperationName::RequestAgentReassignment => {
            serde_json::from_value::<RequestAgentReassignmentPayload>(val).unwrap();
        }
        OperationName::RequestContextCompaction => {
            serde_json::from_value::<RequestContextCompactionPayload>(val).unwrap();
        }
        OperationName::RequestCorrection => {
            serde_json::from_value::<RequestCorrectionPayload>(val).unwrap();
        }
        OperationName::RequestDependency => {
            serde_json::from_value::<RequestDependencyPayload>(val).unwrap();
        }
        OperationName::RequestInterruption => {
            serde_json::from_value::<RequestInterruptionPayload>(val).unwrap();
        }
        OperationName::RequestSkillEvaluation => {
            serde_json::from_value::<RequestSkillEvaluationPayload>(val).unwrap();
        }
        OperationName::ResolveActionApproval => {
            serde_json::from_value::<ResolveActionApprovalPayload>(val).unwrap();
        }
        OperationName::ResolveActionOutcome => {
            serde_json::from_value::<ResolveActionOutcomePayload>(val).unwrap();
        }
        OperationName::RestoreBackup => {
            serde_json::from_value::<RestoreBackupPayload>(val).unwrap();
        }
        OperationName::ResumeRecoveredInvocation => {
            serde_json::from_value::<ResumeRecoveredInvocationPayload>(val).unwrap();
        }
        OperationName::ResumeRun => {
            serde_json::from_value::<ResumeRunPayload>(val).unwrap();
        }
        OperationName::ResumeSubject => {
            serde_json::from_value::<ResumeSubjectPayload>(val).unwrap();
        }
        OperationName::RetireWorktree => {
            serde_json::from_value::<RetireWorktreePayload>(val).unwrap();
        }
        OperationName::ReviseGoal => {
            serde_json::from_value::<ReviseGoalPayload>(val).unwrap();
        }
        OperationName::ReviseMission => {
            serde_json::from_value::<ReviseMissionPayload>(val).unwrap();
        }
        OperationName::RevokeAutomationVersion => {
            serde_json::from_value::<RevokeAutomationVersionPayload>(val).unwrap();
        }
        OperationName::RevokeRoleVersion => {
            serde_json::from_value::<RevokeRoleVersionPayload>(val).unwrap();
        }
        OperationName::RevokeSecretReference => {
            serde_json::from_value::<RevokeSecretReferencePayload>(val).unwrap();
        }
        OperationName::RevokeSkillVersion => {
            serde_json::from_value::<RevokeSkillVersionPayload>(val).unwrap();
        }
        OperationName::RevokeSubject => {
            serde_json::from_value::<RevokeSubjectPayload>(val).unwrap();
        }
        OperationName::SaveAutomationDraft => {
            serde_json::from_value::<SaveAutomationDraftPayload>(val).unwrap();
        }
        OperationName::SaveGuidedSetupDraft => {
            serde_json::from_value::<SaveGuidedSetupDraftPayload>(val).unwrap();
        }
        OperationName::SaveRoleDraft => {
            serde_json::from_value::<SaveRoleDraftPayload>(val).unwrap();
        }
        OperationName::SaveSkillDraft => {
            serde_json::from_value::<SaveSkillDraftPayload>(val).unwrap();
        }
        OperationName::SaveWorkflowDraft => {
            serde_json::from_value::<SaveWorkflowDraftPayload>(val).unwrap();
        }
        OperationName::SendHumanMessage => {
            serde_json::from_value::<SendHumanMessagePayload>(val).unwrap();
        }
        OperationName::SetProviderProfile => {
            serde_json::from_value::<SetProviderProfilePayload>(val).unwrap();
        }
        OperationName::SetSecretReference => {
            serde_json::from_value::<unleash_protocol::dto::SetSecretReferencePayload>(val)
                .unwrap();
        }
        OperationName::SimulateWorkflow => {
            serde_json::from_value::<SimulateWorkflowPayload>(val).unwrap();
        }
        OperationName::StopProcess => {
            serde_json::from_value::<StopProcessPayload>(val).unwrap();
        }
        OperationName::SuspendSubject => {
            serde_json::from_value::<SuspendSubjectPayload>(val).unwrap();
        }
        OperationName::TestConnectorAccount => {
            serde_json::from_value::<TestConnectorAccountPayload>(val).unwrap();
        }
        OperationName::TestProviderProfile => {
            serde_json::from_value::<TestProviderProfilePayload>(val).unwrap();
        }
        OperationName::ValidateAutomationData => {
            serde_json::from_value::<ValidateAutomationDataPayload>(val).unwrap();
        }
        OperationName::ValidateAutomationDraft => {
            serde_json::from_value::<ValidateAutomationDraftPayload>(val).unwrap();
        }
        OperationName::ValidateBackup => {
            serde_json::from_value::<ValidateBackupPayload>(val).unwrap();
        }
        OperationName::ValidateGuidedSetup => {
            serde_json::from_value::<ValidateGuidedSetupPayload>(val).unwrap();
        }
        OperationName::ValidateRole => {
            serde_json::from_value::<ValidateRolePayload>(val).unwrap();
        }
        OperationName::ValidateSkill => {
            serde_json::from_value::<ValidateSkillPayload>(val).unwrap();
        }
        OperationName::ValidateWorkflowDraft => {
            serde_json::from_value::<ValidateWorkflowDraftPayload>(val).unwrap();
        }
        // 18 commandes daemon sans DTO crate dédiée (formes fermées vérifiées dans core_admin/missions_conv/security_recovery/terminal_service)
        OperationName::CreateProject => {
            assert!(!env.aggregate_id.is_nil());
            assert_eq!(env.expected_revision, Revision::INITIAL);
            assert!(
                env.payload
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
            );
            assert!(
                env.payload
                    .get("weight")
                    .and_then(Value::as_i64)
                    .is_some_and(|w| (1..=10).contains(&w))
            );
        }
        OperationName::ReviseProject => {
            assert!(env.project_id.is_some());
            assert_eq!(env.project_id.unwrap().as_uuid(), env.aggregate_id);
            for k in [
                "name",
                "description",
                "weight",
                "primary_root_path",
                "sources",
                "repositories",
                "settings_json",
            ] {
                assert!(env.payload.contains_key(k), "ReviseProject manque {k}");
            }
            assert!(
                env.payload["settings_json"]
                    .as_object()
                    .is_some_and(Map::is_empty)
            );
        }
        OperationName::AssignMission => {
            assert!(env.project_id.is_some());
            assert!(!env.aggregate_id.is_nil());
        }
        OperationName::PauseMission
        | OperationName::ResumeMission
        | OperationName::CancelMission => {
            assert!(!env.aggregate_id.is_nil());
        }
        OperationName::CreateAgent => {
            assert!(env.project_id.is_some());
            assert!(!env.aggregate_id.is_nil());
            for k in ["mission_id", "mission_revision", "task_id", "task_revision"] {
                assert!(env.payload.contains_key(k), "CreateAgent manque {k}");
            }
        }
        OperationName::StartRun => {
            assert!(env.project_id.is_some());
            assert!(!env.aggregate_id.is_nil());
            assert!(env.payload.is_empty(), "StartRun impose payload vide");
        }
        OperationName::StopDaemon => {
            assert!(env.project_id.is_none());
            assert_eq!(env.aggregate_id, Uuid::from_u128(LINEAGE));
        }
        OperationName::RequestBackup => {
            assert!(env.project_id.is_none());
            assert!(!env.aggregate_id.is_nil());
            assert_eq!(env.expected_revision, Revision::INITIAL);
            assert!(env.payload.is_empty(), "RequestBackup impose payload vide");
        }
        OperationName::PurgeHistory => {
            assert!(env.project_id.is_none());
            assert!(!env.aggregate_id.is_nil());
            assert_eq!(env.expected_revision, Revision::INITIAL);
            assert_eq!(
                env.payload.get("scope_kind").and_then(Value::as_str),
                Some("user")
            );
            assert_eq!(
                env.payload.get("scope_id").and_then(Value::as_str),
                Some("default")
            );
            assert!(
                env.payload
                    .get("reason")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
            );
        }
        OperationName::SetPolicy => {
            assert!(env.payload.contains_key("scope_kind"));
            assert!(env.payload.contains_key("scope_id"));
            assert!(env.payload.contains_key("isolation_mode"));
            assert!(env.payload.contains_key("policy_version"));
            assert!(env.payload.contains_key("reason"));
        }
        OperationName::ConfigureGuard => {
            assert!(env.project_id.is_none());
            assert_eq!(env.aggregate_id, Uuid::from_u128(LINEAGE));
            let cfg = env
                .payload
                .get("config")
                .and_then(Value::as_object)
                .expect("config");
            assert_eq!(
                cfg.get("config_id").and_then(Value::as_str),
                Some("default")
            );
            assert_eq!(
                cfg.get("guard_mode").and_then(Value::as_str),
                Some("broker_only")
            );
            assert_eq!(
                cfg.get("guard_mapping_profile").and_then(Value::as_str),
                Some("none_accepted")
            );
        }
        OperationName::SetSettings => {
            assert!(env.payload.contains_key("scope_kind"));
            assert!(env.payload.contains_key("scope_id"));
            assert!(
                env.payload
                    .get("patch")
                    .and_then(Value::as_object)
                    .is_some()
            );
        }
        OperationName::AcquireTerminal => {
            assert!(env.project_id.is_some());
            assert!(!env.aggregate_id.is_nil());
            assert!(
                env.payload.contains_key("terminal_id") || env.payload.contains_key("program"),
                "AcquireTerminal requiert mode registered ou new_allocation : {:?}",
                env.payload
            );
        }
        OperationName::SendTerminalInput => {
            assert!(env.project_id.is_some());
            for k in [
                "terminal_id",
                "process_run_uuid",
                "lease_id",
                "fence",
                "input_seq",
                "payload_bytes",
            ] {
                assert!(env.payload.contains_key(k), "SendTerminalInput manque {k}");
            }
            assert!(!env.payload["payload_bytes"].as_array().unwrap().is_empty());
        }
        OperationName::ReleaseTerminal => {
            assert!(env.project_id.is_some());
            for k in ["terminal_id", "process_run_uuid", "lease_id", "fence"] {
                assert!(env.payload.contains_key(k), "ReleaseTerminal manque {k}");
            }
        }
        OperationName::ResizeTerminal => {
            assert!(env.project_id.is_some());
            for k in [
                "terminal_id",
                "process_run_uuid",
                "lease_id",
                "fence",
                "rows",
                "cols",
            ] {
                assert!(env.payload.contains_key(k), "ResizeTerminal manque {k}");
            }
        }
        other => panic!("Commande client inattendue sans validateur : {other:?}"),
    }
}

#[test]
fn fun004_all_108_client_commands_across_58_par_groups_are_executable_with_error_and_refresh_flow()
{
    let par_ops: BTreeSet<OperationName> = PARITY_GROUPS
        .iter()
        .flat_map(|g| g.operations.iter().map(|po| po.operation))
        .collect();
    let client_cmds: Vec<OperationName> = OperationName::all_operations()
        .iter()
        .copied()
        .filter(|op| op.kind() == OperationKind::Command && op.is_exposed_to_gui())
        .collect();
    assert_eq!(
        client_cmds.len(),
        108,
        "exactement 108 commandes client attendues"
    );
    for op in &client_cmds {
        assert!(
            par_ops.contains(op),
            "{} doit appartenir aux 58 groupes PAR-*",
            op.as_str()
        );
    }

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(64);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();

    for (idx, op) in client_cmds.iter().enumerate() {
        let mut state = connected_populated_state();
        let _ = drain(&mut cmd_rx);

        // 1. Ouvrir palette (`Ctrl+P`), filtrer par le nom exact de commande, appuyer sur Entrée
        handle_terminal_event(&mut state, ctrl('p'), transport);
        assert_eq!(state.mode, InputMode::Palette);
        type_str(&mut state, op.as_str(), transport);

        let matched_pos = state
            .filtered_palette_commands()
            .iter()
            .position(|c| c.operation == *op)
            .unwrap_or_else(|| panic!("{} absent de la palette filtrée", op.as_str()));
        for _ in 0..matched_pos {
            handle_terminal_event(&mut state, key(KeyCode::Down), transport);
        }
        handle_terminal_event(&mut state, key(KeyCode::Enter), transport);

        // 2. Exécuter par clavier selon le mode ouvert
        if *op == OperationName::BeginSecretImport {
            assert_eq!(state.mode, InputMode::SecretEntry);
            handle_terminal_event(&mut state, key(KeyCode::Char('s')), transport);
            handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
            let env = next_sent_command(&mut cmd_rx);
            assert_eq!(env.command_type, op.as_str());
            parse_valid_command_payload(*op, &env);
            continue;
        }

        // Aucune navigation pure sans tiroir : le formulaire d'exécution doit être rendu
        assert!(
            state.command_drawer.is_some(),
            "{} doit ouvrir un tiroir d'exécution clavier",
            op.as_str()
        );
        render_once(&mut term, &mut state).unwrap();
        let rendered = buffer_text(&term);
        assert!(
            rendered.contains(op.as_str()),
            "{} doit ouvrir un formulaire d'exécution visible à l'écran :\n{rendered}",
            op.as_str()
        );

        // Vérifier validation inline sur CreateProject avant soumission
        if *op == OperationName::CreateProject {
            handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
            for _ in 0..32 {
                handle_terminal_event(&mut state, key(KeyCode::Backspace), transport);
            }
            handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
            handle_terminal_event(&mut state, ctrl('s'), transport);
            assert!(
                !drain(&mut cmd_rx)
                    .iter()
                    .any(|c| matches!(c, BackendCommand::SendCommand { .. })),
                "CreateProject sans nom doit être bloqué en validation locale"
            );
            handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
            handle_terminal_event(
                &mut state,
                Event::Paste(String::from("Projet Audit")),
                transport,
            );
            handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
        } else {
            handle_terminal_event(&mut state, key(KeyCode::Tab), transport);
            handle_terminal_event(&mut state, key(KeyCode::BackTab), transport);
        }

        // Soumission via Ctrl+S (et confirmation explicite si le formulaire en ouvre une)
        handle_terminal_event(&mut state, ctrl('s'), transport);
        if state
            .command_drawer
            .as_ref()
            .is_some_and(|drawer| drawer.pending_confirm.is_some())
        {
            assert!(
                !drain(&mut cmd_rx)
                    .iter()
                    .any(|c| matches!(c, BackendCommand::SendCommand { .. })),
                "{} : aucune mutation ne doit partir avant confirmation 'y'",
                op.as_str()
            );
            render_once(&mut term, &mut state).unwrap();
            let confirm_screen = buffer_text(&term);
            assert!(confirm_screen.contains("Confirmation"));
            handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
        }

        let env = next_sent_command(&mut cmd_rx);
        assert_eq!(env.command_type, op.as_str());
        parse_valid_command_payload(*op, &env);

        // 3. Simuler un refus structuré du daemon : le formulaire garde ses saisies et expose l'erreur
        apply_backend_update_with_transport(
            &mut state,
            BackendUpdate::CommandRefused {
                command_id: env.command_id,
                error: IpcError::new(
                    ErrorCode::InvalidArgument,
                    Some(ReasonCode::ContractRejected),
                    format!("rejet contrôlé {}", op.as_str()),
                    RetryClass::Never,
                )
                .with_command_id(env.command_id),
            },
            transport,
        );
        assert!(
            state.command_drawer.is_some(),
            "{} : le tiroir reste ouvert avec les valeurs saisies après refus",
            op.as_str()
        );
        render_once(&mut term, &mut state).unwrap();
        let err_screen = buffer_text(&term);
        assert!(
            err_screen.contains("rejet contrôlé") || state.status_line.contains("rejet contrôlé"),
            "{} : l'erreur structurée doit être visible après CommandRefused",
            op.as_str()
        );

        // 4. Re-soumettre et simuler Receipt::Completed -> déclenche une lecture de rafraîchissement
        handle_terminal_event(&mut state, ctrl('s'), transport);
        if state
            .command_drawer
            .as_ref()
            .is_some_and(|drawer| drawer.pending_confirm.is_some())
        {
            handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
        }
        let env2 = next_sent_command(&mut cmd_rx);
        assert_ne!(
            env2.command_id, env.command_id,
            "nouveau command_id après édition/rejeu"
        );
        apply_backend_update_with_transport(
            &mut state,
            completed_receipt(
                env2.command_id,
                env2.aggregate_id,
                env2.expected_revision.as_u64() + 1,
                100 + u64::try_from(idx).unwrap(),
                None,
            ),
            transport,
        );
        let refreshes = drain(&mut cmd_rx);
        assert!(
            refreshes
                .iter()
                .any(|c| matches!(c, BackendCommand::Query { .. })),
            "{} : un reçu Completed doit déclencher le rafraîchissement des projections : {refreshes:?}",
            op.as_str()
        );
    }
}

#[test]
fn fun004_drawer_preserves_space_digits_when_not_dirty_and_direct_overview_shortcuts() {
    let mut state = connected_empty_state();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);

    // 1. Compatibilité T-F015-013 : ouvrir ImportAutomationData par palette puis taper '6' change d'espace
    handle_terminal_event(&mut state, ctrl('p'), transport);
    type_str(&mut state, "PAR-AUTOMATION-03", transport);
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    assert!(state.command_drawer.is_some());
    handle_terminal_event(&mut state, key(KeyCode::Char('6')), transport);
    assert_eq!(state.active_space, Space::Skills);
    assert!(
        state.command_drawer.is_none(),
        "un tiroir non modifié cède aux raccourcis globaux d'espace 1..0"
    );

    // 2. Raccourcis directs Overview ('c' -> CreateProject, 'G' -> CreateGoal)
    handle_terminal_event(&mut state, key(KeyCode::Char('1')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('c')), transport);
    assert_eq!(
        state
            .command_drawer
            .as_ref()
            .and_then(unleash_tui::spaces::command_form::CommandFormState::target_operation),
        Some(OperationName::CreateProject)
    );
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);
    assert!(state.command_drawer.is_none());

    handle_terminal_event(&mut state, key(KeyCode::Char('G')), transport);
    assert_eq!(
        state
            .command_drawer
            .as_ref()
            .and_then(unleash_tui::spaces::command_form::CommandFormState::target_operation),
        Some(OperationName::CreateGoal)
    );
    assert!(drain(&mut cmd_rx).is_empty());
}

struct LiveOnboardingDaemonState {
    projects: Vec<Value>,
    goals: Vec<Value>,
    drafts: BTreeMap<String, (String, Value, u64)>, // draft_id -> (goal, doc, revision)
    validations: BTreeMap<String, (String, u64, String)>, // validation_id -> (draft_id, rev, digest)
    previews: BTreeMap<String, (u64, String)>,            // draft_id -> (rev, digest)
    commands_seen: Vec<CommandEnvelope>,
    queries_seen: Vec<String>,
    notify: Arc<tokio::sync::Notify>,
    seq: u64,
}

impl LiveOnboardingDaemonState {
    fn new() -> Self {
        Self {
            projects: Vec::new(),
            goals: Vec::new(),
            drafts: BTreeMap::new(),
            validations: BTreeMap::new(),
            previews: BTreeMap::new(),
            commands_seen: Vec::new(),
            queries_seen: Vec::new(),
            notify: Arc::new(tokio::sync::Notify::new()),
            seq: 1,
        }
    }

    fn next_cursor(&mut self) -> EventCursor {
        self.seq += 1;
        EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(self.seq))
    }
}

struct ChannelEventStream {
    rx: mpsc::UnboundedReceiver<std::io::Result<Event>>,
}

impl Stream for ChannelEventStream {
    type Item = std::io::Result<Event>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

async fn write_frame(stream: &mut tokio::net::UnixStream, bytes: Vec<u8>) {
    let len = u32::try_from(bytes.len()).unwrap();
    stream.write_all(&len.to_be_bytes()).await.unwrap();
    stream.write_all(&bytes).await.unwrap();
    stream.flush().await.unwrap();
}

async fn run_live_onboarding_conn(
    mut stream: tokio::net::UnixStream,
    shared: Arc<Mutex<LiveOnboardingDaemonState>>,
) -> std::io::Result<()> {
    let mut hdr = [0u8; 4];
    if stream.read_exact(&mut hdr).await.is_err() {
        return Ok(());
    }
    let len = usize::try_from(u32::from_be_bytes(hdr)).unwrap();
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    let _hello: HelloRequest = from_json_str_strict(&String::from_utf8(body).unwrap()).unwrap();

    let hello_resp = HelloResponse {
        protocol_version: ProtocolVersion,
        authority_generation: AuthorityGeneration::from_u128(LINEAGE),
        daemon_epoch: DaemonEpoch::new(1),
        daemon_instance_id: DaemonInstanceId::from_u128(0xD000_0099),
        stream_id: StreamId::from_u128(STREAM),
        max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).unwrap(),
        suggested_segment_bytes: 32 * 1024,
        idempotency_retention_seconds: 604_800,
        capabilities: vec![String::from("core_v2")],
    };
    write_frame(&mut stream, serde_json::to_vec(&hello_resp).unwrap()).await;

    loop {
        let mut h = [0u8; 4];
        if stream.read_exact(&mut h).await.is_err() {
            break;
        }
        let n = usize::try_from(u32::from_be_bytes(h)).unwrap();
        let mut b = vec![0u8; n];
        stream.read_exact(&mut b).await?;
        let text = String::from_utf8(b).unwrap();
        if let Ok(q) = from_json_str_strict::<QueryEnvelope>(&text) {
            let (resp_val, cur) = {
                let mut st = shared.lock().unwrap();
                st.queries_seen.push(q.query_type.clone());
                let cur = st.next_cursor();
                let val = match q.query_type.as_str() {
                    "GetStateSnapshot" => json!({
                        "daemon": {
                            "authority_generation": AuthorityGeneration::from_u128(LINEAGE).to_string(),
                            "mode": "ready",
                        },
                        "projects": st.projects,
                        "missions": [],
                        "terminals": [],
                    }),
                    "GetOverview" => json!({
                        "mode": "ready",
                        "effective_isolation_mode": "standard",
                        "projects_count": st.projects.len(),
                        "active_goals_count": st.goals.len(),
                        "active_missions_count": 0,
                        "active_runs_count": 0,
                        "active_slots": 0,
                        "configured_limit": 5,
                        "hard_max_limit": 50,
                        "tasks": [],
                        "alerts": [],
                        "guided_setup_drafts": [],
                        "next_cursor": null,
                    }),
                    "ListProjects" => Value::Array(st.projects.clone()),
                    "ListGoals" => json!({ "items": st.goals, "next_cursor": null }),
                    "ListGuidedTemplates" => json!({
                        "items": [{
                            "template_id": "template.reconcile-csv",
                            "version": 1,
                            "digest": ZERO_DIGEST,
                            "label": "Rapprocher deux CSV",
                            "description": "Replay sans modele",
                            "mode": "forbidden",
                            "status": "ready",
                            "scope_kind": "global",
                            "prerequisites": [],
                            "required_sources": ["left.csv", "right.csv"],
                            "target_ref": { "kind": "workflow", "id": "demo.reconcile.csv" },
                            "recommended": true
                        }],
                        "next_cursor": null
                    }),
                    "GetGuidedSetupDraft" => {
                        let did = q
                            .payload
                            .get("draft_id")
                            .and_then(Value::as_str)
                            .unwrap()
                            .to_owned();
                        let (name, _doc, rev) = st.drafts.get(&did).cloned().unwrap();
                        json!({
                            "draft_id": did,
                            "name": name,
                            "project_id": st.projects.first().and_then(|p| p.get("project_id")).cloned(),
                            "template_version_id": "template.reconcile-csv@1",
                            "content_hash": ALT_DIGEST,
                            "state": "draft",
                            "revision": rev,
                            "validation_receipt_id": null,
                            "preview_hash": null,
                            "applied_receipt_id": null,
                            "created_by_actor": "tui",
                            "created_at_ms": 1,
                            "saved_at_ms": 2
                        })
                    }
                    "GetGuidedSetupValidation" => {
                        let did = q
                            .payload
                            .get("draft_id")
                            .and_then(Value::as_str)
                            .unwrap()
                            .to_owned();
                        let (vid, (_, rev, digest)) = st
                            .validations
                            .iter()
                            .rfind(|(_, (d, _, _))| *d == did)
                            .unwrap();
                        json!({
                            "validation_id": vid,
                            "draft_id": did,
                            "draft_revision": rev,
                            "content_hash": ALT_DIGEST,
                            "template_version_id": "template.reconcile-csv@1",
                            "catalogue_digest": ZERO_DIGEST,
                            "status": "valid",
                            "diagnostics": [],
                            "missing_prerequisites": [],
                            "preview_digest": digest,
                            "command_receipt_id": ReceiptId::from_u128(0x7001),
                            "validated_at_ms": 10
                        })
                    }
                    "GetSetupPreview" => {
                        let did = q
                            .payload
                            .get("draft_id")
                            .and_then(Value::as_str)
                            .unwrap()
                            .to_owned();
                        let (_, _, rev) = st.drafts.get(&did).cloned().unwrap();
                        let digest = ALT_DIGEST.to_owned();
                        st.previews.insert(did.clone(), (rev, digest.clone()));
                        json!({
                            "draft_id": did,
                            "template_id": "template.reconcile-csv",
                            "preview_digest": digest,
                            "source_mode": "replay",
                            "steps": ["Créer goal", "Préparer plan CSV"],
                            "owner_ref": "user:local",
                            "agents_required": false,
                            "selected_sources": ["left.csv", "right.csv"],
                            "locality": null,
                            "estimated_budget_micros": null,
                            "potential_effects": [],
                            "covered_permissions": ["local_read"],
                            "missing_permissions": [],
                            "input_refs": [],
                            "unknown_or_stale_items": []
                        })
                    }
                    _ => json!({ "items": [], "next_cursor": null }),
                };
                (val, cur)
            };
            let qresp = QueryResponse {
                request_id: q.request_id,
                watermark: Some(cur),
                result: resp_val,
            };
            write_frame(&mut stream, serde_json::to_vec(&qresp).unwrap()).await;
            shared.lock().unwrap().notify.notify_waiters();
            continue;
        }

        let cmd: CommandEnvelope = from_json_str_strict(&text).unwrap();
        let (resp_bytes, notify) = {
            let mut st = shared.lock().unwrap();
            st.commands_seen.push(cmd.clone());
            let cur = st.next_cursor();
            let outcome: Result<CommandReceipt, IpcError> = match cmd.command_type.as_str() {
                "CreateProject" => {
                    let name = cmd
                        .payload
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Projet")
                        .to_owned();
                    st.projects.push(json!({
                        "project_id": cmd.aggregate_id.to_string(),
                        "name": name,
                        "weight": 5,
                        "state": "active",
                        "revision": 1,
                        "created_at_ms": 1,
                    }));
                    Ok(CommandReceipt {
                        receipt_id: ReceiptId::from_u128(0xB000 + u128::from(st.seq)),
                        command_id: cmd.command_id,
                        accepted_at: "2026-12-01T12:00:00Z".parse().unwrap(),
                        aggregate_id: cmd.aggregate_id,
                        new_revision: Revision::new(1),
                        operation_id: None,
                        state: ReceiptState::Completed,
                        event_cursor: cur,
                        result_ref: Some(format!("project:{}", cmd.aggregate_id)),
                    })
                }
                "CreateGoal" => {
                    let p: CreateGoalPayload =
                        serde_json::from_value(Value::Object(cmd.payload.clone())).unwrap();
                    let pid = cmd.project_id.expect("project_id requis");
                    st.goals.push(json!({
                        "goal_id": cmd.aggregate_id.to_string(),
                        "project_id": pid.to_string(),
                        "title": p.title,
                        "owner_kind": "user",
                        "owner_ref": "user:local",
                        "owner_epoch": 0,
                        "completion_policy": p.completion_policy,
                        "state": "active",
                        "definition_ref": p.definition_ref,
                        "revision": 1,
                        "created_at_ms": 1
                    }));
                    Ok(CommandReceipt {
                        receipt_id: ReceiptId::from_u128(0xB000 + u128::from(st.seq)),
                        command_id: cmd.command_id,
                        accepted_at: "2026-12-01T12:00:00Z".parse().unwrap(),
                        aggregate_id: cmd.aggregate_id,
                        new_revision: Revision::new(1),
                        operation_id: None,
                        state: ReceiptState::Completed,
                        event_cursor: cur,
                        result_ref: Some(format!("goal:{}", cmd.aggregate_id)),
                    })
                }
                "CreateGuidedSetupDraft" => {
                    let p: CreateGuidedSetupDraftPayload =
                        serde_json::from_value(Value::Object(cmd.payload.clone())).unwrap();
                    let did = cmd.aggregate_id.to_string();
                    st.drafts.insert(
                        did,
                        (
                            p.name.unwrap_or(p.template_id),
                            Value::Object(cmd.payload.clone()),
                            1,
                        ),
                    );
                    Ok(CommandReceipt {
                        receipt_id: ReceiptId::from_u128(0xB000 + u128::from(st.seq)),
                        command_id: cmd.command_id,
                        accepted_at: "2026-12-01T12:00:00Z".parse().unwrap(),
                        aggregate_id: cmd.aggregate_id,
                        new_revision: Revision::new(1),
                        operation_id: None,
                        state: ReceiptState::Completed,
                        event_cursor: cur,
                        result_ref: Some(format!("guided-draft:{}", cmd.aggregate_id)),
                    })
                }
                "SaveGuidedSetupDraft" => {
                    let p: SaveGuidedSetupDraftPayload =
                        serde_json::from_value(Value::Object(cmd.payload.clone())).unwrap();
                    let did = cmd.aggregate_id.to_string();
                    let next_rev = st.drafts.get(&did).map_or(2, |(_, _, r)| r + 1);
                    st.drafts.insert(
                        did,
                        (
                            p.name.unwrap_or_else(|| String::from("Brouillon CSV")),
                            Value::Object(cmd.payload.clone()),
                            next_rev,
                        ),
                    );
                    Ok(CommandReceipt {
                        receipt_id: ReceiptId::from_u128(0xB000 + u128::from(st.seq)),
                        command_id: cmd.command_id,
                        accepted_at: "2026-12-01T12:00:00Z".parse().unwrap(),
                        aggregate_id: cmd.aggregate_id,
                        new_revision: Revision::new(next_rev),
                        operation_id: None,
                        state: ReceiptState::Completed,
                        event_cursor: cur,
                        result_ref: None,
                    })
                }
                "ValidateGuidedSetup" => {
                    let _p: ValidateGuidedSetupPayload =
                        serde_json::from_value(Value::Object(cmd.payload.clone())).unwrap();
                    let did = cmd.aggregate_id.to_string();
                    let rev = st.drafts.get(&did).map_or(1, |(_, _, r)| *r);
                    let vid = Uuid::from_u128(0xCCCC_0000 + u128::from(st.seq)).to_string();
                    st.validations
                        .insert(vid.clone(), (did, rev, ALT_DIGEST.to_owned()));
                    Ok(CommandReceipt {
                        receipt_id: ReceiptId::from_u128(0xB000 + u128::from(st.seq)),
                        command_id: cmd.command_id,
                        accepted_at: "2026-12-01T12:00:00Z".parse().unwrap(),
                        aggregate_id: cmd.aggregate_id,
                        new_revision: Revision::new(rev),
                        operation_id: None,
                        state: ReceiptState::Completed,
                        event_cursor: cur,
                        result_ref: Some(format!("guided-validation:{vid}")),
                    })
                }
                "ApplyGuidedSetup" => {
                    let p: ApplyGuidedSetupPayload =
                        serde_json::from_value(Value::Object(cmd.payload.clone())).unwrap();
                    let did = cmd.aggregate_id.to_string();
                    let rev = st.drafts.get(&did).map_or(0, |(_, _, r)| *r);
                    let val_ok = p.validation_id.as_deref().is_some_and(|vid| {
                        st.validations
                            .get(vid)
                            .is_some_and(|(d, r, _)| *d == did && *r == rev)
                    });
                    let prev_ok = p.preview_digest.as_ref().is_some_and(|d| {
                        st.previews
                            .get(&did)
                            .is_some_and(|(r, pd)| *r == rev && *pd == d.as_prefixed_str())
                    });
                    if val_ok && prev_ok && cmd.expected_revision.as_u64() == rev {
                        Ok(CommandReceipt {
                            receipt_id: ReceiptId::from_u128(0xB000 + u128::from(st.seq)),
                            command_id: cmd.command_id,
                            accepted_at: "2026-12-01T12:00:00Z".parse().unwrap(),
                            aggregate_id: cmd.aggregate_id,
                            new_revision: Revision::new(rev),
                            operation_id: None,
                            state: ReceiptState::Completed,
                            event_cursor: cur,
                            result_ref: Some(format!("guided-application:{did}")),
                        })
                    } else {
                        Err(IpcError::new(
                            ErrorCode::InvalidArgument,
                            Some(ReasonCode::ValidationMissing),
                            String::from("validation_id ou preview_digest absent ou périmé"),
                            RetryClass::Never,
                        )
                        .with_current_revision(Revision::new(rev))
                        .with_command_id(cmd.command_id))
                    }
                }
                other => Err(IpcError::new(
                    ErrorCode::InvalidArgument,
                    None,
                    format!("commande inattendue {other}"),
                    RetryClass::Never,
                )
                .with_command_id(cmd.command_id)),
            };
            let bytes = match outcome {
                Ok(receipt) => serde_json::to_vec(&receipt).unwrap(),
                Err(err) => serde_json::to_vec(&err).unwrap(),
            };
            (bytes, Arc::clone(&st.notify))
        };
        write_frame(&mut stream, resp_bytes).await;
        notify.notify_waiters();
    }
    Ok(())
}

#[tokio::test]
async fn fun004_empty_profile_onboarding_socket_roundtrip_via_unleash_client() {
    let sandbox = local_test_dir("tui-fun004-live").expect("local_test_dir");
    let rdv = sandbox.path().join("rdv");
    unleash_platform::ensure_private_rendezvous_dir(&rdv).expect("rdv");
    let socket_path = rdv.join("daemon.sock");
    let std_listener = bind_private_unix_listener(&socket_path).expect("listener");
    std_listener.set_nonblocking(true).expect("nonblocking");
    let listener = tokio::net::UnixListener::from_std(std_listener).expect("UnixListener");

    let shared = Arc::new(Mutex::new(LiveOnboardingDaemonState::new()));
    let shared_bg = Arc::clone(&shared);
    let accept_task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let st = Arc::clone(&shared_bg);
            tokio::spawn(async move {
                let _ = run_live_onboarding_conn(stream, st).await;
            });
        }
    });

    let cfg = ClientConfig::new(socket_path, ClientKind::Tui, "0.1.0")
        .with_timeouts(Duration::from_secs(3), Duration::from_secs(3));
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    let mut state = TuiState::new(TerminalCapabilities::default());
    let (cmd_tx, cmd_rx) = mpsc::channel::<BackendCommand>(64);
    let (upd_tx, upd_rx) = mpsc::channel::<BackendUpdate>(unleash_tui::MAX_NOTIFICATION_QUEUE);
    let worker = tokio::spawn(run_backend_io_worker(Some(cfg), cmd_rx, upd_tx));

    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let loop_fut = run_tui_loop(
        &mut terminal,
        &mut state,
        ChannelEventStream { rx: ev_rx },
        Some(&cmd_tx),
        Some(upd_rx),
    );

    let shared_driver = Arc::clone(&shared);
    let driver = async move {
        let notify = { Arc::clone(&shared_driver.lock().unwrap().notify) };
        let wait_until = |pred: Box<dyn Fn(&LiveOnboardingDaemonState) -> bool + Send>| {
            let shared_ref = Arc::clone(&shared_driver);
            let n = Arc::clone(&notify);
            async move {
                loop {
                    let notified = n.notified();
                    if pred(&shared_ref.lock().unwrap()) {
                        for _ in 0..16 {
                            tokio::task::yield_now().await;
                        }
                        return;
                    }
                    notified.await;
                }
            }
        };

        // Attendre que la connexion + GetStateSnapshot initial aient répondu
        wait_until(Box::new(|s| {
            s.queries_seen.iter().any(|q| q == "GetStateSnapshot")
        }))
        .await;

        // 1. Profil vierge : créer un projet via clavier ('c' -> saisir nom -> Ctrl+S)
        let _ = ev_tx.send(Ok(key(KeyCode::Char('c'))));
        let _ = ev_tx.send(Ok(key(KeyCode::Enter)));
        for _ in 0..24 {
            let _ = ev_tx.send(Ok(key(KeyCode::Backspace)));
        }
        let _ = ev_tx.send(Ok(Event::Paste(String::from("Projet V1 Socket"))));
        let _ = ev_tx.send(Ok(key(KeyCode::Enter)));
        let _ = ev_tx.send(Ok(ctrl('s')));
        wait_until(Box::new(|s| {
            !s.projects.is_empty()
                && s.queries_seen
                    .iter()
                    .filter(|q| *q == "GetStateSnapshot")
                    .count()
                    >= 2
        }))
        .await;

        // 2. Créer un goal via clavier ('G' -> Ctrl+S)
        let _ = ev_tx.send(Ok(key(KeyCode::Char('G'))));
        let _ = ev_tx.send(Ok(ctrl('s')));
        wait_until(Box::new(|s| {
            !s.goals.is_empty() && s.queries_seen.iter().any(|q| q == "ListGoals")
        }))
        .await;

        // 3. Cycle complet Guided Setup via clavier ('g' -> 'r' -> 'n'/'y' -> 'e' -> 'w'/'y' -> 't'/'y' -> 'p' -> 'a'/'y')
        let _ = ev_tx.send(Ok(key(KeyCode::Char('g'))));
        let _ = ev_tx.send(Ok(key(KeyCode::Char('r'))));
        wait_until(Box::new(|s| {
            s.queries_seen.iter().any(|q| q == "ListGuidedTemplates")
        }))
        .await;

        let _ = ev_tx.send(Ok(key(KeyCode::Char('n'))));
        let _ = ev_tx.send(Ok(key(KeyCode::Char('y'))));
        wait_until(Box::new(|s| {
            !s.drafts.is_empty() && s.queries_seen.iter().any(|q| q == "GetGuidedSetupDraft")
        }))
        .await;

        // Éditer goal localement
        let _ = ev_tx.send(Ok(key(KeyCode::Char('e'))));
        let _ = ev_tx.send(Ok(key(KeyCode::Down)));
        let _ = ev_tx.send(Ok(key(KeyCode::Enter)));
        let _ = ev_tx.send(Ok(Event::Paste(String::from(" (socket)"))));
        let _ = ev_tx.send(Ok(key(KeyCode::Enter)));
        let _ = ev_tx.send(Ok(key(KeyCode::Esc)));

        // Sauvegarder révision 2, valider, prévisualiser, appliquer
        let _ = ev_tx.send(Ok(key(KeyCode::Char('w'))));
        let _ = ev_tx.send(Ok(key(KeyCode::Char('y'))));
        wait_until(Box::new(|s| {
            s.drafts.values().any(|(_, _, rev)| *rev >= 2)
                && s.queries_seen
                    .iter()
                    .filter(|q| *q == "GetGuidedSetupDraft")
                    .count()
                    >= 2
        }))
        .await;

        let _ = ev_tx.send(Ok(key(KeyCode::Char('t'))));
        let _ = ev_tx.send(Ok(key(KeyCode::Char('y'))));
        wait_until(Box::new(|s| {
            !s.validations.is_empty()
                && s.queries_seen
                    .iter()
                    .any(|q| q == "GetGuidedSetupValidation")
        }))
        .await;

        let _ = ev_tx.send(Ok(key(KeyCode::Char('p'))));
        wait_until(Box::new(|s| {
            !s.previews.is_empty() && s.queries_seen.iter().any(|q| q == "GetSetupPreview")
        }))
        .await;

        let _ = ev_tx.send(Ok(key(KeyCode::Char('a'))));
        let _ = ev_tx.send(Ok(key(KeyCode::Char('y'))));
        wait_until(Box::new(|s| {
            s.commands_seen
                .iter()
                .any(|c| c.command_type == "ApplyGuidedSetup")
                && s.queries_seen.iter().filter(|q| *q == "ListGoals").count() >= 2
        }))
        .await;

        let _ = ev_tx.send(Ok(key(KeyCode::Char('q'))));
    };

    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(loop_fut, driver)
    })
    .await
    .expect("onboarding live complet dans le délai")
    .0
    .expect("run_tui_loop terminé sans erreur");

    drop(cmd_tx);
    let _ = worker.await;
    accept_task.abort();

    let st = shared.lock().unwrap();
    let seen_types: Vec<&str> = st
        .commands_seen
        .iter()
        .map(|c| c.command_type.as_str())
        .collect();
    assert_eq!(
        seen_types,
        vec![
            "CreateProject",
            "CreateGoal",
            "CreateGuidedSetupDraft",
            "SaveGuidedSetupDraft",
            "ValidateGuidedSetup",
            "ApplyGuidedSetup",
        ]
    );
    let apply_cmd = st.commands_seen.last().unwrap();
    assert!(apply_cmd.payload.contains_key("validation_id"));
    assert!(apply_cmd.payload.contains_key("preview_digest"));
    assert_eq!(apply_cmd.expected_revision, Revision::new(2));
    assert_eq!(state.spaces.overview.projects.len(), 1);
    assert_eq!(state.spaces.overview.projects[0].name, "Projet V1 Socket");
    assert_eq!(state.spaces.overview_meta.goals.len(), 1);
}
