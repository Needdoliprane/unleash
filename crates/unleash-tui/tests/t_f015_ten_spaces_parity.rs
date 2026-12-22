// SPDX-License-Identifier: Apache-2.0
//! Tests de parité complète des 10 espaces TUI et des 58 groupes `PAR-*` (`F015`,
//! `REQ-CLI-001`, `REQ-CLI-003`, `REQ-CLI-006`, `REQ-CLI-009`, `REQ-CLI-012`, `REQ-CLI-013`,
//! `REQ-CLI-017`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use unleash_domain::{
    AuthorityGeneration, MissionId, ProjectId, ReceiptId, Revision, Sequence, StreamId,
};
use unleash_protocol::{CommandReceipt, EventCursor, OperationKind, OperationName, ReceiptState};
use unleash_tui::spaces::agents::{AgentProjection, ContextManifestProjection, InvocationEntry};
use unleash_tui::spaces::automations::{DryRunSummary, Q20_CATALOG};
use unleash_tui::spaces::conversations::{DecisionEntry, MessageEntry, ThreadSummary};
use unleash_tui::spaces::knowledge::{KnowledgeIndexStatus, KnowledgeItem};
use unleash_tui::spaces::overview_panel::{AlertSummary, OverviewSubView};
use unleash_tui::spaces::parity::{
    EXCLUDED_INTERNAL_OPERATIONS, PARITY_GROUPS, TUI_SPACES, build_palette_entries,
    find_parity_group, operation_to_ipc_name, parity_groups_for_space,
    validate_registry_consistency,
};
use unleash_tui::spaces::reports::{ReportRowResult, ReportSummary};
use unleash_tui::spaces::settings::{
    ConnectorView, GuardHealthProjection, IsolationMode, ProviderProfileView, SecretRefMetadata,
};
use unleash_tui::spaces::studio::{ArtifactKind, StudioEntry, VersionLifecycle};
use unleash_tui::spaces::terminals::{ReconciliationStatus, TerminalProcessEntry};
use unleash_tui::spaces::theme::SpaceLoadState;
use unleash_tui::spaces::workspaces::{IntegrationView, WorktreeCleanliness, WorktreeEntry};
use unleash_tui::{
    BackendCommand, BackendUpdate, InputMode, Space, TerminalCapabilities, TuiState,
    WorkflowsSubView, apply_backend_update, handle_terminal_event, render_once,
};

const LINEAGE: u128 = 0x0000_0000_0000_4000_8000_0000_0000_0100;
const PROJECT: u128 = 0xa73b_59d2_4579_4abc_a6b6_6e17_f1e8_0ea0;
const MISSION: u128 = 0x15f6_5a93_7bdc_4276_bb74_2bf8_830b_5b57;
const STREAM: u128 = 0x0202_0000_0000_0000_0000_0000_0000_0001;

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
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

fn connected_state(caps: TerminalCapabilities) -> TuiState {
    let mut state = TuiState::new(caps);
    state.set_secret_vault(std::sync::Arc::new(
        unleash_tui::secret_vault::InMemorySecretVault::new(),
    ));
    apply_backend_update(&mut state, BackendUpdate::Connected { cursor: None });
    apply_backend_update(
        &mut state,
        BackendUpdate::Lineage {
            authority_generation: AuthorityGeneration::from_u128(LINEAGE),
        },
    );
    state
}

fn populate_ready_ten_spaces(state: &mut TuiState) {
    let cursor = EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(10));
    apply_backend_update(
        state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetStateSnapshot,
            project_id: None,
            result: json!({
                "daemon": { "mode": "ready", "authority_generation": AuthorityGeneration::from_u128(LINEAGE).to_string() },
                "projects": [{
                    "project_id": ProjectId::from_u128(PROJECT),
                    "name": "Alpha",
                    "state": "active",
                    "revision": 2
                }],
                "missions": [{
                    "mission_id": MissionId::from_u128(MISSION),
                    "project_id": ProjectId::from_u128(PROJECT),
                    "goal_id": "goal-1",
                    "state": "active",
                    "revision": 4
                }]
            }),
            watermark: Some(cursor),
        },
    );

    let meta = &mut state.spaces.overview_meta;
    meta.daemon_mode = Some(String::from("ready"));
    meta.active_slots = 2;
    meta.effective_limit = 5;
    meta.capacity_loaded = true;
    meta.pending_tasks = 1;
    meta.pending_approvals = 1;
    meta.alerts = vec![AlertSummary {
        id: String::from("alert-1"),
        severity: String::from("blocking"),
        blocking: true,
        message: String::from("Cible checkout protégée"),
    }];
    meta.load_state = SpaceLoadState::Ready;

    let ws = &mut state.spaces.workspaces;
    ws.worktrees = vec![WorktreeEntry {
        worktree_id: String::from("wt-m5"),
        workspace_id: None,
        workspace_kind: None,
        branch: String::from("task/g0006-m5/tui-spaces"),
        path: String::from(".claude/worktrees/g0006-m5-tui-spaces"),
        dirty: WorktreeCleanliness::Clean,
        head_oid: None,
        ownership: String::from("managed"),
        operations: Vec::new(),
        active_process: false,
        revision: Revision::new(3),
    }];
    ws.diff_lines = vec![String::from("+ fn parity() {}")];
    ws.integration = Some(IntegrationView {
        integration_id: String::from("int-01"),
        status: String::from("blocked_target_checkout"),
        managed_target_branch: Some(String::from("unleash/int/g0006")),
        release_instructions: Some(String::from("git switch --detach")),
    });
    ws.load_state = SpaceLoadState::Ready;

    let ag = &mut state.spaces.agents;
    ag.entries = vec![AgentProjection {
        agent_id: String::from("agent-n1"),
        parent_id: None,
        level: String::from("N+1"),
        name: String::from("Leader-Alpha"),
        role: String::from("leader"),
        logical_state: String::from("active"),
        session_id: Some(String::from("sess-01")),
        invocation_state: String::from("running"),
        model: String::from("claude-haiku-5-5"),
        mission_id: Some(MissionId::from_u128(MISSION)),
        revision: Revision::new(4),
        depth: 0,
        governance: None,
        global_governance: None,
    }];
    ag.invocations = vec![InvocationEntry {
        invocation_id: String::from("inv-01"),
        agent_id: String::from("agent-n1"),
        attempt_ordinal: 1,
        state: String::from("running"),
        detail: String::from("vérification"),
    }];
    ag.context_manifest = Some(ContextManifestProjection {
        authorized_count: 12,
        selected_count: 8,
        transmitted_count: 7,
        unknown_reception_count: 1,
        compaction_count: 0,
        notes: vec![String::from("manifeste vérifié")],
    });
    ag.load_state = SpaceLoadState::Ready;

    let conv = &mut state.spaces.conversations;
    conv.threads = vec![ThreadSummary {
        thread_id: String::from("conv-01"),
        title: String::from("Décision architecture TUI"),
        visibility_scope: String::from("N+1/N+2"),
        mission_id: Some(MissionId::from_u128(MISSION).to_string()),
        revision: Revision::new(2),
    }];
    conv.messages = vec![MessageEntry {
        message_id: String::from("msg-01"),
        author: String::from("user"),
        body: String::from("Valider la parité 58/58"),
        citations: vec![String::from("evidence:EV-F015-001")],
    }];
    conv.decisions = vec![DecisionEntry {
        decision_id: String::from("dec-01"),
        target_kind: String::from("mission"),
        target_id: MissionId::from_u128(MISSION).to_string(),
        verdict: String::from("pending"),
        revision: Revision::new(4),
    }];
    conv.load_state = SpaceLoadState::Ready;

    let auto = &mut state.spaces.automations;
    auto.csv_revision_digest = Some(String::from("sha256:csvrev01"));
    auto.dry_run = Some(DryRunSummary {
        draft_id: String::from("draft-csv"),
        run_id: None,
        step_id: None,
        target: String::from("fixture"),
        verdict: String::from("waiting_evidence"),
        detail: String::from("AUTOMATION_HUMAN_STEP_REQUIRED"),
        revision: Revision::new(1),
    });
    auto.load_state = SpaceLoadState::Ready;

    let studio = &mut state.spaces.studio;
    studio.entries = vec![StudioEntry {
        kind: ArtifactKind::Skill,
        id: String::from("skill.reconcile"),
        version: String::from("1.0.0"),
        version_id: None,
        namespace: String::from("project"),
        lifecycle: VersionLifecycle::Published,
        revision: Revision::new(2),
        contracts_summary: String::from("strict_io"),
        evaluation_summary: String::from("passed"),
        draft_content: String::from("# Skill Reconcile\nmode: deterministic\n"),
        content_digest: None,
    }];
    studio.load_state = SpaceLoadState::Ready;

    let kn = &mut state.spaces.knowledge;
    kn.index_status = KnowledgeIndexStatus {
        status: String::from("ready"),
        coverage: String::from("100%"),
        indexed_items: 42,
    };
    kn.items = vec![KnowledgeItem {
        id: String::from("res-01"),
        kind: String::from("document"),
        title: String::from("Contrat F015"),
        provenance: String::from("repo:local"),
        freshness: String::from("fresh"),
        preview: String::from("Extrait borné"),
    }];
    kn.load_state = SpaceLoadState::Ready;

    let term = &mut state.spaces.terminals;
    term.processes = vec![TerminalProcessEntry {
        terminal_id: String::from("proc-pty-01"),
        process_run_uuid: String::from("proc-pty-01"),
        project_id: Some(ProjectId::from_u128(PROJECT)),
        generation: 1,
        state: String::from("running"),
        last_observed_at_ms: None,
        lease_state: String::from("held"),
        lease_id: Some(String::from("lease-1")),
        fence: 3,
        worktree: String::from(".claude/worktrees/g0006-m5-tui-spaces"),
        revision: Revision::new(1),
        input_seq: 1,
    }];
    term.log_lines = vec![String::from("[stdout] démon prêt")];
    term.record_outcome_unknown(
        "act-unk-1",
        "Push hook externe",
        "coupure réseau",
        Revision::new(1),
    );
    term.load_state = SpaceLoadState::Ready;

    let rep = &mut state.spaces.reports;
    rep.reports = vec![ReportSummary {
        report_id: String::from("rep-01"),
        title: String::from("Rapprochement CSV"),
        status: String::from("partial"),
        verdict: String::from("partial"),
        cost_summary: String::from("est 0.00 / eng 0.00 / conf 0.00"),
        revision: Revision::new(1),
    }];
    rep.rows = vec![ReportRowResult {
        row_index: 1,
        input_key: String::from("ligne-001"),
        verdict: String::from("OK"),
        evidence_ref: String::from("ev-001"),
    }];
    rep.load_state = SpaceLoadState::Ready;

    let cfg = &mut state.spaces.settings;
    cfg.providers = vec![ProviderProfileView {
        profile_id: String::from("ollama-local"),
        profile_version: 1,
        profile_version_ref: String::from("ollama-local:1"),
        provider_kind: String::from("ollama"),
        model: String::from("qwen3"),
        qualification: String::from("validated"),
        dialect: Some(String::from("ollama_chat")),
        model_policy: Some(String::from("allowed_bounded")),
        data_locality: Some(String::from("local_only")),
        placement: Some(String::from("verified_local")),
        health: Some(String::from("ok")),
        latest_probe_outcome: None,
        secret_ref: None,
        revision: Revision::new(1),
    }];
    cfg.connectors = vec![
        ConnectorView {
            account_id: String::from("gdrive-1"),
            provider: String::from("google_drive"),
            auth_mode: String::from("oauth_pkce"),
            flow_state: String::from("connected"),
            scopes: vec![String::from("drive.readonly")],
            changes_summary: String::from("3 fichiers suivis"),
            revision: Revision::new(1),
        },
        ConnectorView {
            account_id: String::from("notion-1"),
            provider: String::from("notion"),
            auth_mode: String::from("internal_token_secret_ref"),
            flow_state: String::from("connected"),
            scopes: vec![String::from("read_content")],
            changes_summary: String::from("pages partagées uniquement"),
            revision: Revision::new(1),
        },
    ];
    cfg.guard_health = GuardHealthProjection {
        status: String::from("unknown"),
        guard_mode: Some(String::from("broker_only")),
        guard_mapping_profile: Some(String::from("none_accepted")),
        capabilities: Vec::new(),
        present_guarantees: vec![String::from("secret_isolation")],
        missing_guarantees: Vec::new(),
        pending_approvals: 1,
    };
    cfg.isolation_mode = Some(IsolationMode::Strict);
    cfg.secret_refs = vec![SecretRefMetadata {
        ref_id: String::from("sec-ref-01"),
        scope: String::from("connector/notion"),
        status: String::from("configured"),
    }];
    cfg.load_state = SpaceLoadState::Ready;
}

/// `T-F015-001` / `AC-F015-001` / `REQ-CLI-001` : vérification exhaustive 58/58 des groupes `PAR-*`
/// et des 200 opérations exposées depuis `.claude/catalog/operations.json`.
#[test]
fn t_f015_001_all_58_par_groups_and_200_operations_covered_from_catalog() {
    validate_registry_consistency().expect("registre PAR cohérent");
    assert_eq!(TUI_SPACES.len(), 10);
    assert_eq!(PARITY_GROUPS.len(), 58);

    let catalog_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.claude/catalog/operations.json");
    let raw = std::fs::read_to_string(&catalog_path)
        .unwrap_or_else(|e| panic!("lecture {}: {e}", catalog_path.display()));
    let json: Value = serde_json::from_str(&raw).expect("JSON operations.json valide");
    let ops = json
        .get("operations")
        .and_then(Value::as_array)
        .expect("tableau operations");
    assert_eq!(ops.len(), 204, "204 opérations dans operations.json");

    let mut expected_groups: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    let mut excluded_in_catalog = BTreeSet::new();
    for op in ops {
        let name = op["name"].as_str().unwrap().to_owned();
        let kind = op["kind"].as_str().unwrap().to_owned();
        let par_ids = op["parity_group_ids"].as_array().unwrap();
        if par_ids.is_empty() {
            excluded_in_catalog.insert(name);
        } else {
            for par in par_ids {
                let gid = par.as_str().unwrap().to_owned();
                expected_groups
                    .entry(gid)
                    .or_default()
                    .insert((name.clone(), kind.clone()));
            }
        }
    }

    assert_eq!(
        expected_groups.len(),
        58,
        "58 groupes PAR dans le catalogue"
    );
    assert_eq!(excluded_in_catalog.len(), 4);
    for excl in EXCLUDED_INTERNAL_OPERATIONS {
        assert!(excluded_in_catalog.contains(excl.as_str()));
        assert!(!excl.is_exposed_to_gui());
    }

    for (gid, expected_ops) in &expected_groups {
        let reg_group = find_parity_group(gid)
            .unwrap_or_else(|| panic!("groupe PAR manquant dans spaces::parity : {gid}"));
        assert!(!reg_group.palette_label.is_empty());
        let reg_ops: BTreeSet<(String, String)> = reg_group
            .operations
            .iter()
            .map(|po| {
                let kind_str = match po.kind {
                    OperationKind::Command => "command",
                    OperationKind::Query => "query",
                    OperationKind::Stream => "stream",
                    OperationKind::Handshake => "handshake",
                    _ => "unknown",
                };
                assert_eq!(po.ipc_name, operation_to_ipc_name(po.operation));
                assert!(po.ipc_name.starts_with("op_"));
                (po.operation.as_str().to_owned(), kind_str.to_owned())
            })
            .collect();
        assert_eq!(
            &reg_ops, expected_ops,
            "opérations divergentes pour le groupe {gid}"
        );
    }

    // Zéro espace orphelin
    for space in Space::ALL {
        let count = parity_groups_for_space(space).count();
        assert!(count >= 5, "espace {space:?} sous-couvert ({count} PAR)");
    }

    // Palette complète : contient les 58 PAR-* + les 200 opérations exposées + entrée "runs" en tête
    let palette = build_palette_entries(false);
    for gid in expected_groups.keys() {
        assert!(
            palette
                .iter()
                .any(|entry| entry.par_group == Some(gid.as_str())),
            "groupe {gid} absent de la palette"
        );
    }
    let palette_ops: BTreeSet<&str> = palette.iter().map(|e| e.operation.as_str()).collect();
    for expected in expected_groups.values().flatten() {
        assert!(
            palette_ops.contains(expected.0.as_str()),
            "opération exposée {} absente de la palette",
            expected.0
        );
    }
}

/// `T-F015-009` / `AC-F015-009` / `REQ-CLI-009` : rendu `TestBackend` (`80x24` et `120x40`)
/// des 10 espaces dans les états `ready`, `empty`, `error`, `disconnected` et `resync_required`.
#[test]
fn t_f015_009_all_10_spaces_render_80x24_and_120x40_across_states() {
    for (width, height) in [(120, 40), (80, 24)] {
        // 1. État Ready complet
        let mut ready = connected_state(TerminalCapabilities::default());
        populate_ready_ten_spaces(&mut ready);
        let mut term = Terminal::new(TestBackend::new(width, height)).expect("TestBackend");
        for space in Space::ALL {
            ready.active_space = space;
            render_once(&mut term, &mut ready).expect("rendu ready sans panique");
            let text = buffer_text(&term);
            assert!(text.contains("OVPT Unleash"), "{space:?} {width}x{height}");
            if width >= 100 {
                assert!(
                    text.contains("1:Overview") && text.contains("0:Settings"),
                    "barre d'onglets 120x40 sans troncature : {text}"
                );
            } else {
                assert!(
                    text.contains("1:Ovw") && text.contains("0:Set"),
                    "barre d'onglets 80x24 sans troncature : {text}"
                );
            }
            let expected_marker = match space {
                Space::Overview => "Alpha",
                Space::Workspaces => "wt-m5",
                Space::Agents => "Leader-Alpha",
                Space::Conversations => "Décision architecture TUI",
                Space::Workflows => "Workflows",
                Space::Skills => "skill.reconcile",
                Space::Knowledge => "Contrat F015",
                Space::Activity => "proc-pty-01",
                Space::Reports => "rep-01",
                Space::Settings => "ollama-local",
            };
            assert!(
                text.contains(expected_marker),
                "{space:?} {width}x{height} doit contenir `{expected_marker}` dans :\n{text}"
            );
        }
        // Sous-vues Overview Dashboard & Workflows Automations
        ready.active_space = Space::Overview;
        ready.spaces.overview_meta.sub_view = OverviewSubView::DashboardAndOnboarding;
        render_once(&mut term, &mut ready).expect("rendu Overview Dashboard");
        assert!(buffer_text(&term).contains("template.reconcile-csv"));

        ready.active_space = Space::Workflows;
        ready.spaces.workflows_view = WorkflowsSubView::Automations;
        render_once(&mut term, &mut ready).expect("rendu Automations Q-20");
        assert!(buffer_text(&term).contains("template.reconcile-csv"));

        // 2. État Empty / initial
        let mut empty = connected_state(TerminalCapabilities::default());
        for space in Space::ALL {
            empty.active_space = space;
            render_once(&mut term, &mut empty).expect("rendu empty sans panique");
        }

        // 3. État Error (QueryRefused)
        let mut errored = connected_state(TerminalCapabilities::default());
        for op in [
            OperationName::GetDaemonStatus,
            OperationName::ListWorktrees,
            OperationName::ListAgents,
            OperationName::ListConversations,
            OperationName::SearchAutomations,
            OperationName::SearchSkills,
            OperationName::SearchKnowledge,
            OperationName::ListProcesses,
            OperationName::ListReports,
            OperationName::ReadGuardHealth,
        ] {
            apply_backend_update(
                &mut errored,
                BackendUpdate::QueryRefused {
                    operation: op,
                    error: unleash_protocol::IpcError::new(
                        unleash_protocol::ErrorCode::InternalFailure,
                        None,
                        format!("échec lecture {}", op.as_str()),
                        unleash_protocol::RetryClass::AfterRefresh,
                    ),
                },
            );
        }
        errored.spaces.overview_meta.sub_view = OverviewSubView::DashboardAndOnboarding;
        errored.spaces.workflows_view = WorkflowsSubView::Automations;
        for space in Space::ALL {
            errored.active_space = space;
            render_once(&mut term, &mut errored).expect("rendu error sans panique");
            let screen = buffer_text(&term);
            assert!(
                screen.contains("[BLOQUE]") || screen.contains("Erreur"),
                "{space:?} {width}x{height} doit afficher l'état Error"
            );
        }

        // 4. État Disconnected + ResyncRequired
        let mut broken = TuiState::new(TerminalCapabilities {
            no_color: true,
            ascii_only: true,
            enable_mouse: false,
            linear_reader_mode: false,
        });
        apply_backend_update(
            &mut broken,
            BackendUpdate::Disconnected {
                reason: String::from("socket coupé"),
            },
        );
        for space in Space::ALL {
            broken.active_space = space;
            render_once(&mut term, &mut broken).expect("rendu disconnected sans panique");
            let screen = buffer_text(&term);
            assert!(
                screen.contains("DECONNECTE"),
                "{space:?} doit afficher DECONNECTE"
            );
        }

        let mut resync = connected_state(TerminalCapabilities::default());
        for idx in 0..=unleash_tui::MAX_NOTIFICATION_QUEUE {
            resync.push_notification(&format!("notif-{idx}"));
        }
        for space in Space::ALL {
            resync.active_space = space;
            render_once(&mut term, &mut resync).expect("rendu resync sans panique");
            let screen = buffer_text(&term);
            assert!(
                screen.contains("RESYNC"),
                "{space:?} {width}x{height} doit afficher RESYNC"
            );
        }
    }
}

/// `T-F015-013` / `REQ-CLI-013` / `REQ-CLI-006` : mode linéaire accessible sur les 10 espaces,
/// navigation 100 % clavier et palette filtrable sur les 58 groupes `PAR-*`.
#[test]
fn t_f015_013_linear_accessible_mode_and_keyboard_navigation_across_10_spaces() {
    let mut state = connected_state(TerminalCapabilities {
        no_color: true,
        ascii_only: true,
        enable_mouse: false,
        linear_reader_mode: true,
    });
    populate_ready_ten_spaces(&mut state);
    let mut term = Terminal::new(TestBackend::new(80, 24)).expect("TestBackend 80x24");

    // Parcours clavier 1..0 des 10 espaces en mode linéaire (--ascii puis standard)
    for (idx, expected_space) in Space::ALL.iter().enumerate() {
        let digit = char::from_digit(u32::try_from((idx + 1) % 10).unwrap(), 10).unwrap();
        handle_terminal_event(&mut state, key(KeyCode::Char(digit)), None);
        assert_eq!(state.active_space, *expected_space);
        render_once(&mut term, &mut state).expect("rendu linéaire");
        let text = buffer_text(&term);
        assert!(text.contains("Mode lecture lineaire"));
        // TUI-005 : en --ascii, le chrome UI des 10 espaces doit être 100 % ASCII ;
        // les seules données métier accentuées connues de la fixture restent intactes.
        let mut chrome_only = text.clone();
        for fixture_business in [
            "Cible checkout protégée",
            "vérification",
            "manifeste vérifié",
            "Décision architecture TUI",
            "Valider la parité 58/58",
            "[stdout] démon prêt",
            "coupure réseau",
            "pages partagées uniquement",
            "Extrait borné",
        ] {
            chrome_only = chrome_only.replace(fixture_business, "");
        }
        let non_ascii_chrome: Vec<char> = chrome_only.chars().filter(|c| !c.is_ascii()).collect();
        assert!(
            non_ascii_chrome.is_empty(),
            "TUI-005 {expected_space:?} chrome non-ASCII détecté : {non_ascii_chrome:?}\n{text}"
        );
        assert!(text.contains(&format!("Espace: {}", expected_space.label())));
    }
    state.capabilities.ascii_only = false;
    render_once(&mut term, &mut state).expect("rendu linéaire standard");
    assert!(buffer_text(&term).contains("Mode lecture linéaire"));
    state.capabilities.ascii_only = true;

    // Palette filtrée par PAR-AUTOMATION-03 -> ouvre Workflows/Automations
    handle_terminal_event(&mut state, ctrl('p'), None);
    assert_eq!(state.mode, InputMode::Palette);
    for ch in "PAR-AUTOMATION-03".chars() {
        handle_terminal_event(&mut state, key(KeyCode::Char(ch)), None);
    }
    handle_terminal_event(&mut state, key(KeyCode::Enter), None);
    assert_eq!(state.mode, InputMode::Navigation);
    assert_eq!(state.active_space, Space::Workflows);
    assert_eq!(state.spaces.workflows_view, WorkflowsSubView::Automations);
    assert_eq!(Q20_CATALOG.len(), 6);

    // Éditeur inline dans Skills Studio ('6' puis 'e' -> saisie -> Esc préserve brouillon)
    handle_terminal_event(&mut state, key(KeyCode::Char('6')), None);
    assert_eq!(state.active_space, Space::Skills);
    handle_terminal_event(&mut state, key(KeyCode::Char('e')), None);
    assert_eq!(state.mode, InputMode::Editing);
    handle_terminal_event(
        &mut state,
        Event::Paste(String::from("# Nouveau contrat\n")),
        None,
    );
    handle_terminal_event(&mut state, key(KeyCode::Esc), None);
    assert_eq!(state.mode, InputMode::Navigation);
    assert!(
        state.spaces.studio.entries[0]
            .draft_content
            .contains("# Nouveau contrat")
    );
}

/// `T-F015-003` / `AC-F015-003` / `REQ-CLI-003` : `OutcomeUnknown` dans `Terminals` ne déclenche
/// jamais de retry automatique ; seule une réconciliation explicite émet une fois `ReconcileAction`.
#[test]
fn t_f015_003_terminals_outcome_unknown_never_auto_retries_and_reconciles_explicitly() {
    let mut state = connected_state(TerminalCapabilities::default());
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(8);
    let transport = Some(&cmd_tx);
    let _ = drain(&mut cmd_rx);

    let unknown_cmd = unleash_domain::CommandId::from_u128(0xDEAD_0001);
    apply_backend_update(
        &mut state,
        BackendUpdate::CommandOutcomeUnknown {
            command_id: unknown_cmd,
            reason: String::from("timeout transport"),
        },
    );
    assert_eq!(state.spaces.terminals.uncertain_actions.len(), 1);
    assert_eq!(
        state.spaces.terminals.uncertain_actions[0].status,
        ReconciliationStatus::OutcomeUnknown
    );

    // Déconnexion puis reconnexion : ZÉRO retry automatique de la commande incertaine
    apply_backend_update(
        &mut state,
        BackendUpdate::Disconnected {
            reason: String::from("perte"),
        },
    );
    apply_backend_update(&mut state, BackendUpdate::Connected { cursor: None });
    apply_backend_update(
        &mut state,
        BackendUpdate::Lineage {
            authority_generation: AuthorityGeneration::from_u128(LINEAGE),
        },
    );
    assert!(drain(&mut cmd_rx).is_empty());

    // Aller dans Activity/Terminals ('8') : CommandOutcomeUnknown trace un reçu IPC perdu,
    // jamais une action domaine réconciliable par ReconcileAction / ResolveActionOutcome.
    assert_eq!(
        state.spaces.terminals.uncertain_actions[0].kind,
        unleash_tui::spaces::terminals::UncertainEntryKind::CommandReceipt(unknown_cmd)
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('8')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('o')), transport);
    assert!(
        state.spaces.terminals.pending_confirm.is_none() && drain(&mut cmd_rx).is_empty(),
        "ResolveActionOutcome doit être refusé sur une entrée CommandReceipt"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('c')), transport);
    let receipt_queries = drain(&mut cmd_rx);
    assert!(
        matches!(
            receipt_queries.as_slice(),
            [BackendCommand::Query { operation: OperationName::GetCommandReceipt, payload, .. }]
            if payload.get("command_id").and_then(Value::as_str) == Some(unknown_cmd.to_string().as_str())
        ),
        "'c' sur CommandOutcomeUnknown doit inspecter GetCommandReceipt sans émettre ReconcileAction : {receipt_queries:?}"
    );
    assert_eq!(
        state.spaces.terminals.uncertain_actions[0].status,
        ReconciliationStatus::ReconcilingAwaitingReceipt
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('c')), transport);
    assert!(drain(&mut cmd_rx).is_empty());

    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetCommandReceipt,
            project_id: None,
            result: json!({
                "receipt": {
                    "receipt_id": ReceiptId::from_u128(0x7000).to_string(),
                    "command_id": unknown_cmd.to_string(),
                    "accepted_at": "2026-12-01T00:00:00Z",
                    "aggregate_id": uuid::Uuid::from_u128(0x0001).to_string(),
                    "new_revision": 2,
                    "operation_id": null,
                    "state": "completed",
                    "event_cursor": {
                        "stream_id": StreamId::from_u128(STREAM).to_string(),
                        "sequence": 98
                    },
                    "result_ref": null
                },
                "authority_generation": AuthorityGeneration::from_u128(LINEAGE).to_string(),
                "lineage_status": "current",
                "provenance_ref": null
            }),
            watermark: None,
        },
    );
    assert_eq!(
        state.spaces.terminals.uncertain_actions[0].status,
        ReconciliationStatus::Resolved(String::from("completed"))
    );

    // Une vraie action courtier (`InspectRecovery`) ouvre confirmation et émet une fois `ReconcileAction`.
    let broker_act = uuid::Uuid::from_u128(0xDEAD_1001);
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::InspectRecovery,
            project_id: None,
            result: json!({
                "items": [{
                    "action_id": broker_act.to_string(),
                    "state": "outcome_unknown",
                    "classification": "unknown",
                    "reconcile_strategy": "attest",
                    "reason": "timeout dispatch courtier",
                    "revision": 1
                }]
            }),
            watermark: None,
        },
    );
    assert_eq!(state.spaces.terminals.uncertain_actions.len(), 2);
    state.spaces.terminals.selected_uncertain = 1;
    assert_eq!(
        state.spaces.terminals.uncertain_actions[1].kind,
        unleash_tui::spaces::terminals::UncertainEntryKind::BrokerAction
    );

    handle_terminal_event(&mut state, key(KeyCode::Char('c')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "une mutation exige confirmation explicite avant émission"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('n')), transport);
    assert!(drain(&mut cmd_rx).is_empty(), "n doit annuler sans envoi");

    handle_terminal_event(&mut state, key(KeyCode::Char('c')), transport);
    assert!(drain(&mut cmd_rx).is_empty());
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let emitted = drain(&mut cmd_rx);
    assert_eq!(emitted.len(), 1, "exactement un ReconcileAction émis");
    let BackendCommand::SendCommand { envelope } = &emitted[0] else {
        panic!("commande attendue");
    };
    assert_eq!(envelope.command_type, "ReconcileAction");
    assert_eq!(
        envelope.payload.get("action_id").and_then(Value::as_str),
        Some(broker_act.to_string().as_str())
    );
    assert_eq!(
        state.spaces.terminals.uncertain_actions[1].status,
        ReconciliationStatus::ReconcilingAwaitingReceipt
    );

    // Un second 'c' avant le reçu est bloqué
    handle_terminal_event(&mut state, key(KeyCode::Char('c')), transport);
    assert!(drain(&mut cmd_rx).is_empty());

    // Reçu Accepted distinct de Completed
    let receipt_accepted = CommandReceipt {
        receipt_id: ReceiptId::from_u128(0x7001),
        command_id: envelope.command_id,
        accepted_at: "2026-12-01T00:00:00Z".parse().unwrap(),
        aggregate_id: envelope.aggregate_id,
        new_revision: Revision::new(2),
        operation_id: None,
        state: ReceiptState::Accepted,
        event_cursor: EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(99)),
        result_ref: None,
    };
    apply_backend_update(
        &mut state,
        BackendUpdate::Receipt {
            receipt: receipt_accepted,
        },
    );
    assert_eq!(
        state.spaces.terminals.uncertain_actions[1].status,
        ReconciliationStatus::ReconcilingAwaitingReceipt,
        "Accepted n'est pas résolu tant que Completed/observation n'est pas reçu"
    );
    let status_text = state
        .spaces
        .terminals
        .tracked_command
        .as_ref()
        .unwrap()
        .status_line();
    assert!(status_text.contains("accepted"));
    assert!(!status_text.contains("completed"));
}

/// `T-F015-012` / `AC-F015-012` / `REQ-CLI-012` : le flux `BeginSecretImport` dans `Settings`
/// masque la saisie et ne stocke, n'affiche, ne journalise ni n'émet jamais d'octet secret.
#[test]
fn t_f015_012_settings_secret_import_never_stores_displays_or_emits_secret_bytes() {
    let mut state = connected_state(TerminalCapabilities::default());
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(8);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).expect("TestBackend");

    handle_terminal_event(&mut state, key(KeyCode::Char('0')), transport);
    assert_eq!(state.active_space, Space::Settings);

    handle_terminal_event(&mut state, key(KeyCode::Char('s')), transport);
    assert_eq!(state.mode, InputMode::SecretEntry);

    let canary_typed = "sk-CANARY-SECRET-001";
    let canary_paste = "PASTE-CANARY-XYZ";
    for ch in canary_typed.chars() {
        handle_terminal_event(&mut state, key(KeyCode::Char(ch)), transport);
    }
    handle_terminal_event(&mut state, Event::Paste(canary_paste.to_owned()), transport);

    render_once(&mut term, &mut state).expect("rendu saisie masquée");
    let screen = buffer_text(&term);
    assert!(screen.contains("[SAISIE MASQUEE]"));
    assert!(screen.contains("****"));

    let debug_dump = format!("{state:?}");
    for leak in [canary_typed, canary_paste, "CANARY"] {
        assert!(!screen.contains(leak), "fuite écran : {leak}");
        assert!(!debug_dump.contains(leak), "fuite état Debug : {leak}");
        assert!(
            !state.status_line.contains(leak),
            "fuite status_line : {leak}"
        );
        assert!(
            state.notification_queue.iter().all(|n| !n.contains(leak)),
            "fuite notification : {leak}"
        );
    }

    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    assert_eq!(state.mode, InputMode::Navigation);
    let emitted = drain(&mut cmd_rx);
    assert_eq!(emitted.len(), 1);
    let BackendCommand::SendCommand { envelope } = &emitted[0] else {
        panic!("BeginSecretImport attendu");
    };
    assert_eq!(envelope.command_type, "BeginSecretImport");
    let payload_str = serde_json::to_string(&envelope.payload).unwrap();
    assert!(!payload_str.contains("CANARY"));
    assert!(payload_str.contains("namespace"));
    assert!(payload_str.contains("purpose"));
}

/// `E1` + `M3` + `S1` + `S4` : vrais payloads `SettingsRecord`, `PolicySummary`, `ReadGuardHealth`
/// (`null` et `unknown`), `ProviderProfilePage`, zéro fabrication `"healthy"`/`"openai"`/`"standard"`,
/// et filtrage modificateurs + plafond masque `BeginSecretImport`.
#[test]
fn t_f015_settings_real_daemon_payloads_and_secret_controls() {
    let mut state = connected_state(TerminalCapabilities::default());
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).expect("TestBackend 120x40");

    // Avant lecture ReadPolicySummary, aucune isolation "standard" optimiste ne doit apparaître.
    handle_terminal_event(&mut state, key(KeyCode::Char('0')), transport);
    render_once(&mut term, &mut state).expect("render settings initial");
    let initial = buffer_text(&term);
    assert!(
        !initial.contains("healthy"),
        "AI-Guard non lu ne doit jamais afficher healthy : {initial}"
    );
    assert!(
        initial.contains("non lu"),
        "isolation/guard non lus doivent afficher non lu : {initial}"
    );

    // Déclencher 'r' dans Settings -> vérifier les vraies requêtes IPC
    handle_terminal_event(&mut state, key(KeyCode::Char('r')), transport);
    let queries = drain(&mut cmd_rx);
    let read_settings_q = queries
        .iter()
        .find_map(|c| match c {
            BackendCommand::Query {
                operation: OperationName::ReadSettings,
                project_id,
                payload,
            } => Some((project_id, payload)),
            _ => None,
        })
        .expect("ReadSettings doit être émis");
    assert_eq!(
        read_settings_q.1.get("scope_kind").and_then(Value::as_str),
        Some("user")
    );
    assert_eq!(
        read_settings_q.1.get("scope_id").and_then(Value::as_str),
        Some("default")
    );
    assert!(read_settings_q.0.is_none());

    let guard_q = queries
        .iter()
        .find_map(|c| match c {
            BackendCommand::Query {
                operation: OperationName::ReadGuardHealth,
                project_id,
                payload,
            } => Some((project_id, payload)),
            _ => None,
        })
        .expect("ReadGuardHealth doit être émis");
    assert!(
        guard_q.0.is_none(),
        "ReadGuardHealth doit envoyer project_id: None (ipc.rs:1169)"
    );
    assert!(guard_q.1.is_empty());

    assert!(
        queries.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::ReadPolicySummary,
                ..
            }
        )),
        "ReadPolicySummary doit être interrogé dans Settings"
    );

    // 1. ReadGuardHealth = null -> "non configuré", JAMAIS "healthy"
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ReadGuardHealth,
            project_id: None,
            result: Value::Null,
            watermark: None,
        },
    );
    render_once(&mut term, &mut state).expect("render guard null");
    let screen_null = buffer_text(&term);
    assert!(
        screen_null.contains("non configuré"),
        "ReadGuardHealth null doit afficher non configuré : {screen_null}"
    );
    assert!(
        !screen_null.contains("healthy"),
        "ReadGuardHealth null ne doit jamais afficher healthy"
    );

    // 2. ReadGuardHealth avec health_status="unknown"
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ReadGuardHealth,
            project_id: None,
            result: json!({
                "guard_mode": "broker_only",
                "guard_mapping_profile": "none_accepted",
                "health_status": "unknown",
                "negotiated_version": null,
                "capabilities": ["policy_check"],
                "last_health_check_ms": null
            }),
            watermark: None,
        },
    );
    render_once(&mut term, &mut state).expect("render guard unknown");
    let screen_unk = buffer_text(&term);
    assert!(screen_unk.contains("unknown"));
    assert!(screen_unk.contains("broker_only"));
    assert!(!screen_unk.contains("healthy"));

    // 3. SettingsRecord réel (retention_policy = objet JSON) + PolicySummary (effective_isolation_mode = "strict")
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ReadSettings,
            project_id: None,
            result: json!({
                "scope_kind": "user",
                "scope_id": "default",
                "revision": 3,
                "execution_pool": {
                    "max_active_executions": 5,
                    "control_reserve_mode": "soft",
                    "control_reserved_units": 1,
                    "control_burst_limit": 2,
                    "checkpoint_escalation_s": 30,
                    "project_weight": 5
                },
                "retention_policy": {
                    "policy_version": "unleash.retention.custom.v2",
                    "command_receipts_min_days": 90,
                    "events_min_days": 90,
                    "model_payloads_days": 30,
                    "tool_terminal_logs_days": 14
                },
                "pending_retention": null,
                "analyzer_paths": [],
                "model_selection_bindings": [],
                "model_policy_versions": [],
                "extra_typed": {},
                "updated_at_ms": 1000,
                "updated_by_actor": "local:user"
            }),
            watermark: None,
        },
    );
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ReadPolicySummary,
            project_id: None,
            result: json!({
                "global_policy": null,
                "project_policy": null,
                "effective_isolation_mode": "strict",
                "guard_config": null,
                "active_suspensions_count": 0,
                "active_revocations_count": 0,
                "provider_probe_mandates": []
            }),
            watermark: None,
        },
    );
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ListProviderProfiles,
            project_id: None,
            result: json!({
                "profiles": [{
                    "profile_id": "00000000-0000-4000-8000-000000000901",
                    "profile_version": 2,
                    "profile_version_ref": "prof:2",
                    "provider_kind": "lmstudio",
                    "model": "qwen3-32b",
                    "data_locality": "local_only",
                    "qualification": "untested"
                }],
                "next_after_profile_id": null
            }),
            watermark: None,
        },
    );
    render_once(&mut term, &mut state).expect("render settings real");
    let real_screen = buffer_text(&term);
    assert!(real_screen.contains("unleash.retention.custom.v2"));
    assert!(real_screen.contains("strict"));
    assert!(real_screen.contains("lmstudio"));
    assert!(real_screen.contains("qwen3-32b"));
    assert!(
        !real_screen.contains("openai"),
        "ne doit pas fabriquer openai sur un profil lmstudio : {real_screen}"
    );
    assert!(
        !real_screen.contains("healthy"),
        "aucun healthy fabriqué : {real_screen}"
    );

    // 3b. R1 + R2 + m1 + m2 : TestProviderProfile, SetProviderProfile (lmstudio / llama_cpp / openai) & SetSettings
    let selected = state.spaces.settings.providers[state.spaces.settings.selected_provider].clone();
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetProviderProfile,
            project_id: None,
            result: json!({"profile_id":selected.profile_id,"profile_version":selected.profile_version,"configuration_receipt_id":"00000000-0000-0000-0000-000000007711","data_locality":selected.data_locality}),
            watermark: None,
        },
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('v')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let test_cmds = drain(&mut cmd_rx);
    assert_eq!(test_cmds.len(), 1);
    let BackendCommand::SendCommand {
        envelope: test_prof_env,
    } = &test_cmds[0]
    else {
        panic!("TestProviderProfile attendu");
    };
    serde_json::from_value::<unleash_protocol::TestProviderProfilePayload>(Value::Object(
        test_prof_env.payload.clone(),
    ))
    .expect("TestProviderProfilePayload local doit désérialiser sans erreur");

    // Reçu Completion pour débloquer tracked_command avant SetProviderProfile ('u')
    apply_backend_update(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x7101),
                command_id: test_prof_env.command_id,
                accepted_at: "2026-12-01T00:00:00Z".parse().unwrap(),
                aggregate_id: test_prof_env.aggregate_id,
                new_revision: Revision::new(1),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(201)),
                result_ref: None,
            },
        },
    );

    // Profils llama_cpp (local) & openai (distant avec secret_ref)
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ListProviderProfiles,
            project_id: None,
            result: json!({
                "profiles": [
                    {
                        "profile_id": "00000000-0000-4000-8000-000000000902",
                        "profile_version": 1,
                        "profile_version_ref": "prof:1",
                        "provider_kind": "llama_cpp",
                        "data_locality": "local_only",
                        "model": "qwen3-coder",
                        "qualification": "untested"
                    },
                    {
                        "profile_id": "00000000-0000-4000-8000-000000000903",
                        "profile_version": 1,
                        "profile_version_ref": "prof:1",
                        "provider_kind": "openai",
                        "data_locality": "approved_remote",
                        "model": "gpt-6-luna",
                        "secret_ref": "secret-openai-dev",
                        "qualification": "untested"
                    }
                ],
                "next_after_profile_id": null
            }),
            watermark: None,
        },
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('u')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let llama_cmds = drain(&mut cmd_rx);
    let BackendCommand::SendCommand {
        envelope: llama_env,
    } = &llama_cmds[0]
    else {
        panic!("SetProviderProfile llama_cpp attendu");
    };
    let parsed_llama = serde_json::from_value::<unleash_protocol::SetProviderProfilePayload>(
        Value::Object(llama_env.payload.clone()),
    )
    .expect("SetProviderProfilePayload llama_cpp doit désérialiser");
    assert_eq!(
        parsed_llama.dialect().kind,
        unleash_protocol::ProviderDialectKind::OpenaiChatCompletions
    );

    apply_backend_update(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x7102),
                command_id: llama_env.command_id,
                accepted_at: "2026-12-01T00:00:01Z".parse().unwrap(),
                aggregate_id: llama_env.aggregate_id,
                new_revision: Revision::new(1),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(202)),
                result_ref: None,
            },
        },
    );

    // Sélectionner le profil openai (index 1) -> 'v' (approved_remote) & 'u' (user_declared + secret_ref)
    handle_terminal_event(&mut state, key(KeyCode::Down), transport);
    let selected = state.spaces.settings.providers[state.spaces.settings.selected_provider].clone();
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetProviderProfile,
            project_id: None,
            result: json!({"profile_id":selected.profile_id,"profile_version":selected.profile_version,"configuration_receipt_id":"00000000-0000-0000-0000-000000007711","data_locality":selected.data_locality}),
            watermark: None,
        },
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('v')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let openai_test_cmds = drain(&mut cmd_rx);
    let BackendCommand::SendCommand {
        envelope: openai_test_env,
    } = &openai_test_cmds[0]
    else {
        panic!("TestProviderProfile openai attendu");
    };
    assert_eq!(
        openai_test_env
            .payload
            .get("locality")
            .and_then(Value::as_str),
        Some("approved_remote")
    );
    serde_json::from_value::<unleash_protocol::TestProviderProfilePayload>(Value::Object(
        openai_test_env.payload.clone(),
    ))
    .expect("TestProviderProfilePayload openai doit désérialiser");

    apply_backend_update(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x7103),
                command_id: openai_test_env.command_id,
                accepted_at: "2026-12-01T00:00:02Z".parse().unwrap(),
                aggregate_id: openai_test_env.aggregate_id,
                new_revision: Revision::new(1),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(203)),
                result_ref: None,
            },
        },
    );

    handle_terminal_event(&mut state, key(KeyCode::Char('u')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let openai_set_cmds = drain(&mut cmd_rx);
    let BackendCommand::SendCommand {
        envelope: openai_set_env,
    } = &openai_set_cmds[0]
    else {
        panic!("SetProviderProfile openai attendu");
    };
    let parsed_openai = serde_json::from_value::<unleash_protocol::SetProviderProfilePayload>(
        Value::Object(openai_set_env.payload.clone()),
    )
    .expect("SetProviderProfilePayload openai doit désérialiser");
    assert_eq!(
        parsed_openai.dialect().kind,
        unleash_protocol::ProviderDialectKind::OpenaiResponses
    );

    apply_backend_update(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x7104),
                command_id: openai_set_env.command_id,
                accepted_at: "2026-12-01T00:00:03Z".parse().unwrap(),
                aggregate_id: openai_set_env.aggregate_id,
                new_revision: Revision::new(1),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(204)),
                result_ref: None,
            },
        },
    );

    // R1 : SetSettings ('w' -> 'y') contient confirm_retention_shortening: false + 6 champs ExecutionPoolSettings
    handle_terminal_event(&mut state, key(KeyCode::Char('w')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let settings_cmds = drain(&mut cmd_rx);
    let BackendCommand::SendCommand {
        envelope: settings_env,
    } = &settings_cmds[0]
    else {
        panic!("SetSettings attendu");
    };
    let patch_obj = settings_env
        .payload
        .get("patch")
        .expect("patch présent dans SetSettings");
    assert_eq!(
        patch_obj
            .get("confirm_retention_shortening")
            .and_then(Value::as_bool),
        Some(false)
    );
    let pool_obj = patch_obj
        .get("execution_pool")
        .and_then(Value::as_object)
        .expect("execution_pool présent dans SetSettings.patch");
    for required_key in [
        "max_active_executions",
        "control_reserve_mode",
        "control_reserved_units",
        "control_burst_limit",
        "checkpoint_escalation_s",
        "project_weight",
    ] {
        assert!(
            pool_obj.contains_key(required_key),
            "champ manquant dans SetSettings execution_pool : {required_key}"
        );
    }
    assert_eq!(
        pool_obj
            .get("checkpoint_escalation_s")
            .and_then(Value::as_u64),
        Some(30)
    );
    assert_eq!(
        pool_obj.get("project_weight").and_then(Value::as_u64),
        Some(5)
    );

    // N1 : Aide clavier '?' préserve les 7 lignes distinctes
    handle_terminal_event(&mut state, key(KeyCode::Char('?')), transport);
    render_once(&mut term, &mut state).expect("render help overlay");
    let help_screen = buffer_text(&term);
    assert!(
        help_screen
            .lines()
            .any(|l| l.contains("1..0 : changer d'espace")),
        "ligne 1 d'aide absente : {help_screen}"
    );
    assert!(
        help_screen
            .lines()
            .any(|l| l.contains("q : quitter sans arreter le daemon")),
        "ligne 7 d'aide absente : {help_screen}"
    );
    assert!(
        !help_screen
            .lines()
            .any(|l| l.contains("1..0 : changer") && l.contains("q : quitter")),
        "l'aide ne doit pas écraser les 7 lignes sur une seule ligne"
    );
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);

    // 4. SecretEntry en 80x24 : ouvre inspector_open, ignore Ctrl+X / Alt+X, plafonne le masque <= 64
    state.inspector_open = false;
    let mut term80 = Terminal::new(TestBackend::new(80, 24)).expect("TestBackend 80x24");
    handle_terminal_event(&mut state, key(KeyCode::Char('s')), transport);
    assert!(
        state.inspector_open,
        "'s' doit ouvrir l'inspecteur en 80x24"
    );
    handle_terminal_event(
        &mut state,
        Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
        transport,
    );
    handle_terminal_event(
        &mut state,
        Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT)),
        transport,
    );
    assert_eq!(
        state
            .spaces
            .settings
            .secret_prompt
            .as_ref()
            .unwrap()
            .masked_len,
        0,
        "Ctrl/Alt ne doivent pas compter comme caractères de secret"
    );
    for _ in 0..90 {
        handle_terminal_event(&mut state, key(KeyCode::Char('a')), transport);
    }
    render_once(&mut term80, &mut state).expect("render 80x24 secret entry");
    let s80 = buffer_text(&term80);
    assert!(s80.contains("[SAISIE MASQUEE]"));
    assert!(!s80.contains(&"*".repeat(65)), "masque plafonné à 64");
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);
}

/// `E3` + `B3` : `Workspaces` envoie `{ repo_id }` sur `ListWorktrees`, décode `WorktreeItem`,
/// n'affiche JAMAIS `[propre]` sur `"dirty"` ou `"unknown"`, et exige confirmation sur `PrepareIntegration`/`RetireWorktree`.
#[test]
fn t_f015_workspaces_real_worktrees_never_propre_on_dirty_or_unknown() {
    let mut state = connected_state(TerminalCapabilities::default());
    state.spaces.overview.selected_project = Some(ProjectId::from_u128(PROJECT));
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).expect("TestBackend 120x40");

    // Renseigner le dépôt du projet via GetProject
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetProject,
            project_id: None,
            result: json!({
                "project_id": ProjectId::from_u128(PROJECT),
                "name": "Alpha",
                "revision": 2,
                "repositories": [{
                    "repo_id": "repo-main",
                    "local_path": "/tmp/alpha",
                    "default_branch": "main"
                }]
            }),
            watermark: None,
        },
    );

    handle_terminal_event(&mut state, key(KeyCode::Char('2')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('r')), transport);
    let queries = drain(&mut cmd_rx);
    let lw_payload = queries
        .iter()
        .find_map(|c| match c {
            BackendCommand::Query {
                operation: OperationName::ListWorktrees,
                payload,
                ..
            } => Some(payload),
            _ => None,
        })
        .expect("ListWorktrees doit être émis quand repo_id est connu");
    assert_eq!(
        lw_payload.get("repo_id").and_then(Value::as_str),
        Some("repo-main"),
        "ListWorktrees doit porter repo_id et jamais {{}}"
    );
    serde_json::from_value::<unleash_protocol::ListWorktreesPayload>(Value::Object(
        lw_payload.clone(),
    ))
    .expect("ListWorktreesPayload valide");

    // Injecter la vraie forme ListWorktreesResult (WorktreeItem avec dirty="dirty" et "unknown")
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ListWorktrees,
            project_id: None,
            result: json!({
                "project_id": ProjectId::from_u128(PROJECT),
                "repo_id": "repo-main",
                "object_format": "sha1",
                "git_profile_digest": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
                "observed_at": "2026-12-01T00:00:00Z",
                "items": [
                    {
                        "path": "/tmp/alpha/wt-dirty",
                        "head_oid": { "format": "sha1", "hex": "0123456789abcdef0123456789abcdef01234567" },
                        "branch_ref": "refs/heads/feat-dirty",
                        "dirty": "dirty",
                        "operations": [],
                        "operations_complete": true,
                        "operation_branches": [],
                        "operation_branches_complete": true,
                        "ownership": "managed"
                    },
                    {
                        "path": "/tmp/alpha/wt-unknown",
                        "head_oid": { "format": "sha1", "hex": "fedcba9876543210fedcba9876543210fedcba98" },
                        "branch_ref": "refs/heads/feat-unk",
                        "dirty": "unknown",
                        "operations": ["rebase"],
                        "operations_complete": false,
                        "operation_branches": [],
                        "operation_branches_complete": false,
                        "ownership": "external"
                    }
                ],
                "coverage": { "status": "incomplete" },
                "next_cursor": null
            }),
            watermark: None,
        },
    );
    render_once(&mut term, &mut state).expect("render worktrees");
    let screen = buffer_text(&term);
    assert!(
        !screen.contains("[propre]"),
        "dirty=\"dirty\" et \"unknown\" ne doivent JAMAIS afficher [propre] : {screen}"
    );
    assert!(screen.contains("[dirty]"));
    assert!(screen.contains("inconnu"));

    // RetireWorktree ('x') exige confirmation explicite y/Enter, annulable par Esc/n
    handle_terminal_event(&mut state, key(KeyCode::Char('x')), transport);
    assert!(drain(&mut cmd_rx).is_empty());
    handle_terminal_event(&mut state, key(KeyCode::Char('n')), transport);
    assert!(drain(&mut cmd_rx).is_empty());

    // PrepareIntegration ('m' -> 'y') désérialise strictement dans PrepareIntegrationPayload
    state.spaces.overview.selected_mission = Some(MissionId::from_u128(MISSION));
    handle_terminal_event(&mut state, key(KeyCode::Char('m')), transport);
    assert!(drain(&mut cmd_rx).is_empty());
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let prep_cmds = drain(&mut cmd_rx);
    assert_eq!(prep_cmds.len(), 1);
    let BackendCommand::SendCommand { envelope: prep_env } = &prep_cmds[0] else {
        panic!("PrepareIntegration attendu");
    };
    assert_eq!(prep_env.command_type, "PrepareIntegration");
    serde_json::from_value::<unleash_protocol::git_integration::PrepareIntegrationPayload>(
        Value::Object(prep_env.payload.clone()),
    )
    .expect("PrepareIntegrationPayload valide");
}

/// `B1` + `B2` + `E2` + `E5` + `S1` : `InspectRecovery` (`items`), `ReadTerminalLog` (`text` ANSI),
/// sortie de deadlock sur `OutcomeUnknown` depuis `TerminalsState.tracked_command` avec préservation
/// de `expected_revision`, et visibilité `TimelineAndCheckpoints` + `PtyPanel` en `120x40`.
#[test]
fn t_f015_terminals_real_contracts_no_deadlock_and_ansi_sanitized() {
    let mut state = connected_state(TerminalCapabilities::default());
    state.spaces.overview.selected_project = Some(ProjectId::from_u128(PROJECT));
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).expect("TestBackend 120x40");

    let terminal_uuid = uuid::Uuid::from_u128(0x1111_2222_3333_4444_8000_0000_0000_0001);
    let run_uuid = uuid::Uuid::from_u128(0x1111_2222_3333_4444_8000_0000_0000_0002);
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetStateSnapshot,
            project_id: None,
            result: json!({
                "daemon": { "mode": "ready" },
                "projects": [{
                    "project_id": ProjectId::from_u128(PROJECT),
                    "name": "Alpha",
                    "state": "active",
                    "revision": 2
                }],
                "missions": [],
                "terminals": {
                    "items": [{
                        "terminal_id": terminal_uuid.to_string(),
                        "process_run_uuid": run_uuid.to_string(),
                        "project_id": ProjectId::from_u128(PROJECT),
                        "control_revision": 7,
                        "terminal_state": "ready",
                        "process_state": "live",
                        "lease_state": "none",
                        "control_state": null
                    }],
                    "truncated": false
                }
            }),
            watermark: None,
        },
    );
    assert_eq!(state.spaces.terminals.processes.len(), 1);
    assert_eq!(
        state.spaces.terminals.processes[0].revision,
        Revision::new(7)
    );

    // Basculer sur Activity ('8') et déclencher 'b' (AcquireTerminal) -> confirmer 'y'
    handle_terminal_event(&mut state, key(KeyCode::Char('8')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('b')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "confirmation requise pour AcquireTerminal"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let cmds = drain(&mut cmd_rx);
    assert_eq!(cmds.len(), 1);
    let BackendCommand::SendCommand { envelope: acq_env } = &cmds[0] else {
        panic!("AcquireTerminal attendu");
    };
    assert_eq!(acq_env.command_type, "AcquireTerminal");
    assert_eq!(acq_env.expected_revision, Revision::new(7));
    assert_eq!(
        acq_env.payload.get("terminal_id").and_then(Value::as_str),
        Some(terminal_uuid.to_string().as_str())
    );
    assert_eq!(
        acq_env.payload.get("control_mode").and_then(Value::as_str),
        Some("exclusive")
    );

    // Simuler CommandOutcomeUnknown sur cette commande suivie -> DOIT apparaître dans uncertain_actions
    // en conservant expected_revision == 7, SANS deadlock pour ReconcileAction !
    apply_backend_update(
        &mut state,
        BackendUpdate::CommandOutcomeUnknown {
            command_id: acq_env.command_id,
            reason: String::from("EOF socket pendant AcquireTerminal"),
        },
    );
    assert!(
        !state.spaces.terminals.uncertain_actions.is_empty(),
        "tracked_command OutcomeUnknown doit enregistrer une entrée dans uncertain_actions"
    );
    assert_eq!(
        state.spaces.terminals.uncertain_actions[0].revision,
        Revision::new(7),
        "expected_revision d'origine doit être préservée"
    );

    // Une commande non-réconciliation ('b') reste bloquée (zéro auto-retry), et 'c' inspecte
    // le reçu perdu via GetCommandReceipt (sans émettre ReconcileAction avec un command_id) !
    handle_terminal_event(&mut state, key(KeyCode::Char('b')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "aucun retry non-réconciliation autorisé sous OutcomeUnknown"
    );

    handle_terminal_event(&mut state, key(KeyCode::Char('c')), transport);
    let receipt_cmds = drain(&mut cmd_rx);
    assert!(
        matches!(
            receipt_cmds.as_slice(),
            [BackendCommand::Query { operation: OperationName::GetCommandReceipt, payload, .. }]
            if payload.get("command_id").and_then(Value::as_str) == Some(acq_env.command_id.to_string().as_str())
        ),
        "GetCommandReceipt attendu sur CommandOutcomeUnknown : {receipt_cmds:?}"
    );
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetCommandReceipt,
            project_id: None,
            result: json!({
                "command_id": acq_env.command_id.to_string(),
                "state": "completed"
            }),
            watermark: None,
        },
    );

    // ReadTerminalLog réel avec ANSI/OSC52/CSI/CR injectés dans `text`
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::ReadTerminalLog,
            project_id: None,
            result: json!({
                "terminal_id": terminal_uuid.to_string(),
                "process_run_uuid": run_uuid.to_string(),
                "pid": 4321,
                "text": "sortie ok\n\x1b]52;c;ZXZpbA==\x07\x1b[2J\rFAKE_PROMPT\n",
                "durable_log_seq": 2,
                "log": {}
            }),
            watermark: None,
        },
    );
    render_once(&mut term, &mut state).expect("render terminals");
    let rendered = buffer_text(&term);
    assert!(
        !rendered.contains('\x1b'),
        "ANSI échappé interdit dans le rendu"
    );
    assert!(!rendered.contains('\x07'), "BEL interdit dans le rendu");
    assert!(rendered.contains("sortie ok"));
    assert!(rendered.contains("FAKE_PROMPT"));
    assert!(
        rendered.contains("Timeline") || rendered.contains("Checkpoints"),
        "TimelineAndCheckpoints doit être accessible en 120x40 : {rendered}"
    );

    // InspectRecovery réel avec `items: Vec<RecoveryItem>`
    let act_uuid = uuid::Uuid::from_u128(0x9999_0000_0000_4000_8000_0000_0000_0001);
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::InspectRecovery,
            project_id: None,
            result: json!({
                "daemon_mode": "degraded",
                "storage_corrupt": false,
                "blocked_runs": [],
                "frozen_scopes": [],
                "items": [{
                    "action_id": act_uuid.to_string(),
                    "state": "outcome_unknown",
                    "classification": "unknown",
                    "reconcile_strategy": "attest",
                    "reason": "crash pendant dispatch",
                    "revision": 4
                }]
            }),
            watermark: None,
        },
    );
    assert!(
        state
            .spaces
            .terminals
            .uncertain_actions
            .iter()
            .any(|a| a.action_id == act_uuid.to_string() && a.revision == Revision::new(4))
    );

    // Sélectionner l'action courtier issue d'InspectRecovery : 'c' -> 'y' DOIT émettre ReconcileAction sans deadlock !
    state.spaces.terminals.selected_uncertain = state
        .spaces
        .terminals
        .uncertain_actions
        .iter()
        .position(|a| a.action_id == act_uuid.to_string())
        .unwrap();
    handle_terminal_event(&mut state, key(KeyCode::Char('c')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let rec_cmds = drain(&mut cmd_rx);
    assert_eq!(
        rec_cmds.len(),
        1,
        "ReconcileAction ne doit PAS être deadlocké sur une action courtier d'InspectRecovery"
    );
    let BackendCommand::SendCommand { envelope: rec_env } = &rec_cmds[0] else {
        panic!("ReconcileAction attendu");
    };
    assert_eq!(rec_env.command_type, "ReconcileAction");
    assert_eq!(rec_env.expected_revision, Revision::new(4));
}

/// `E4` + `E6` + `B1` + `S2` + `S3` + `S5` + `M1` + `M2` :
/// `PauseMission` sans `agent_id`, `Conversations` multiline + clear sur `Completed`,
/// `Knowledge` status `unknown` + `RecordDiscoveryDecision`, `Palette` intelligente,
/// `Tab` cycle les panneaux internes, `--ascii` sans `·`/`…`, et `linear_lines` dédupliquées.
#[test]
fn t_f015_agents_knowledge_conversations_palette_ascii_and_linear_remediation() {
    let mut state = connected_state(TerminalCapabilities {
        no_color: true,
        ascii_only: true,
        enable_mouse: false,
        linear_reader_mode: false,
    });
    populate_ready_ten_spaces(&mut state);
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(16);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).expect("TestBackend 120x40");

    // 1. Agents : PauseMission ne contient PAS agent_id et exige confirmation
    handle_terminal_event(&mut state, key(KeyCode::Char('3')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('p')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "confirmation requise dans Agents"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let ag_cmds = drain(&mut cmd_rx);
    assert_eq!(ag_cmds.len(), 1);
    let BackendCommand::SendCommand {
        envelope: pause_env,
    } = &ag_cmds[0]
    else {
        panic!("PauseMission attendu");
    };
    assert_eq!(pause_env.command_type, "PauseMission");
    assert!(
        !pause_env.payload.contains_key("agent_id"),
        "MissionTransitionPayload (deny_unknown_fields) refuse agent_id : {:?}",
        pause_env.payload
    );

    // Tab cycle le panneau interne de Agents hors fixture
    let before_pane = state.spaces.agents.pane;
    handle_terminal_event(&mut state, key(KeyCode::Tab), transport);
    assert_ne!(
        state.spaces.agents.pane, before_pane,
        "Tab doit cycler les panneaux internes en mode normal"
    );

    // 2. Conversations : brouillon multiligne assaini au rendu, vidé uniquement sur Completed de SendHumanMessage
    handle_terminal_event(&mut state, key(KeyCode::Char('4')), transport);
    state.spaces.conversations.draft_message =
        String::from("ligne 1\nligne 2 \x1b[31mROUGE\x1b[0m");
    render_once(&mut term, &mut state).expect("render conversations draft");
    let conv_buf = buffer_text(&term);
    assert!(!conv_buf.contains('\x1b'));
    assert!(conv_buf.contains("ligne 1"));
    assert!(conv_buf.contains("ligne 2 ROUGE"));

    handle_terminal_event(&mut state, key(KeyCode::Char('s')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "SendHumanMessage exige confirmation"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let msg_cmds = drain(&mut cmd_rx);
    assert_eq!(msg_cmds.len(), 1);
    let BackendCommand::SendCommand { envelope: msg_env } = &msg_cmds[0] else {
        panic!("SendHumanMessage attendu");
    };
    assert_eq!(msg_env.command_type, "SendHumanMessage");

    // Reçu Accepted ne vide pas le brouillon ; seul Completed vide le brouillon
    apply_backend_update(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x8001),
                command_id: msg_env.command_id,
                accepted_at: "2026-12-01T00:00:00Z".parse().unwrap(),
                aggregate_id: msg_env.aggregate_id,
                new_revision: Revision::new(3),
                operation_id: None,
                state: ReceiptState::Accepted,
                event_cursor: EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(101)),
                result_ref: None,
            },
        },
    );
    assert!(!state.spaces.conversations.draft_message.is_empty());

    apply_backend_update(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x8002),
                command_id: msg_env.command_id,
                accepted_at: "2026-12-01T00:00:01Z".parse().unwrap(),
                aggregate_id: msg_env.aggregate_id,
                new_revision: Revision::new(4),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(102)),
                result_ref: None,
            },
        },
    );
    assert!(
        state.spaces.conversations.draft_message.is_empty(),
        "draft_message doit être vidé après Completed de SendHumanMessage"
    );

    // 3. Knowledge : index.status absent -> "unknown" (JAMAIS "ready")
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::SearchKnowledge,
            project_id: None,
            result: json!({
                "index": { "count": 0 },
                "items": []
            }),
            watermark: None,
        },
    );
    assert_eq!(state.spaces.knowledge.index_status.status, "unknown");

    // 4. --ascii : zéro '·' ni '…' dans le rendu normal
    for space in Space::ALL {
        state.active_space = space;
        render_once(&mut term, &mut state).expect("render ascii");
        let txt = buffer_text(&term);
        assert!(
            !txt.contains('·') && !txt.contains('…'),
            "--ascii ne doit pas contenir '·' ou '…' sur {space:?} :\n{txt}"
        );
    }

    // 5. Mode linéaire : pas de doublon "Espace:" et contenu enrichi (logs, diff, Q-20)
    state.capabilities.linear_reader_mode = true;
    let mut term_lin = Terminal::new(TestBackend::new(120, 60)).expect("TestBackend lin");
    for (space, expected_fragment) in [
        (Space::Overview, "template.reconcile-csv"),
        (Space::Workspaces, "+ fn parity()"),
        (Space::Activity, "[stdout] démon prêt"),
    ] {
        state.active_space = space;
        render_once(&mut term_lin, &mut state).expect("render linear");
        let txt = buffer_text(&term_lin);
        let espace_headers = txt
            .lines()
            .filter(|l| l.trim_start().starts_with("Espace"))
            .count();
        assert_eq!(
            espace_headers, 1,
            "{space:?} ne doit pas dupliquer la ligne Espace: dans :\n{txt}"
        );
        assert!(
            txt.contains(expected_fragment),
            "{space:?} en mode linéaire doit inclure `{expected_fragment}`"
        );
    }

    // 6. Palette globale : InspectRecovery envoie project_id: None ; ListWorktrees sans repo_id n'envoie pas {}
    handle_terminal_event(&mut state, ctrl('p'), transport);
    for c in "InspectRecovery".chars() {
        handle_terminal_event(&mut state, key(KeyCode::Char(c)), transport);
    }
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let pal_cmds = drain(&mut cmd_rx);
    assert!(pal_cmds.iter().any(|c| matches!(
        c,
        BackendCommand::Query {
            operation: OperationName::InspectRecovery,
            project_id: None,
            payload,
        } if payload.is_empty()
    )));

    handle_terminal_event(&mut state, ctrl('p'), transport);
    for c in "ListWorktrees".chars() {
        handle_terminal_event(&mut state, key(KeyCode::Char(c)), transport);
    }
    handle_terminal_event(&mut state, key(KeyCode::Enter), transport);
    let lw_pal = drain(&mut cmd_rx);
    assert!(
        !lw_pal.iter().any(|c| matches!(
            c,
            BackendCommand::Query {
                operation: OperationName::ListWorktrees,
                payload,
                ..
            } if payload.is_empty()
        )),
        "palette ne doit jamais envoyer ListWorktrees avec payload {{}}"
    );
}

/// `E4` + `E6` + `M5` + `S1` : confirmations explicites et contrats exacts sur `OverviewMeta`
/// (`dead_letter_count`, `ApplyGuidedSetup`), `Automations` (`EvaluateAutomationDraft`,
/// `AcceptStep`, `Create`/`ValidateWorkflowDraft`), `Knowledge` (`DeclareWorkIntent`,
/// `DiscoverResources`, `RecordDiscoveryDecision`), `Reports`, `Studio`, `Settings` (`SetPolicy`,
/// `ConfigureGuard`, `SetSettings`, `ConnectAccount`) et rendu `PtyPanel` sous `PtyAttached`.
#[test]
fn t_f015_confirmations_dead_letters_discovery_workflow_draft_and_pty_panel() {
    let mut state = connected_state(TerminalCapabilities::default());
    populate_ready_ten_spaces(&mut state);
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<BackendCommand>(32);
    let transport = Some(&cmd_tx);
    let mut term = Terminal::new(TestBackend::new(120, 40)).expect("TestBackend 120x40");

    // 1. dead_letter_count dans OverviewMeta depuis GetDaemonStatus
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetDaemonStatus,
            project_id: None,
            result: json!({
                "mode": "degraded",
                "dead_letter_count": 3
            }),
            watermark: None,
        },
    );
    assert_eq!(state.spaces.overview_meta.dead_letter_count, 3);
    render_once(&mut term, &mut state).expect("render overview meta strip");
    assert!(buffer_text(&term).contains("Dead-letters : 3"));

    // Overview Dashboard -> 'a' exige confirmation
    handle_terminal_event(&mut state, key(KeyCode::Char('g')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('a')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "ApplyGuidedSetup exige confirmation"
    );
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);
    assert!(drain(&mut cmd_rx).is_empty());

    // 2. Automations & Workflow Drafts (CreateWorkflowDraft -> Save -> Validate -> Publish)
    handle_terminal_event(&mut state, key(KeyCode::Char('5')), transport);
    let _ = drain(&mut cmd_rx);
    handle_terminal_event(&mut state, key(KeyCode::Char('v')), transport);
    assert_eq!(state.spaces.workflows_view, WorkflowsSubView::Automations);
    handle_terminal_event(&mut state, key(KeyCode::Char('d')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "EvaluateAutomationDraft exige confirmation"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('n')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('n')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let wf_cmds = drain(&mut cmd_rx);
    assert_eq!(wf_cmds.len(), 1);
    let BackendCommand::SendCommand {
        envelope: draft_env,
    } = &wf_cmds[0]
    else {
        panic!("CreateWorkflowDraft attendu");
    };
    assert_eq!(draft_env.command_type, "CreateWorkflowDraft");
    serde_json::from_value::<unleash_protocol::CreateWorkflowDraftPayload>(Value::Object(
        draft_env.payload.clone(),
    ))
    .expect("CreateWorkflowDraftPayload valide");
    apply_backend_update(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x9101),
                command_id: draft_env.command_id,
                accepted_at: "2026-12-01T00:00:00Z".parse().unwrap(),
                aggregate_id: draft_env.aggregate_id,
                new_revision: Revision::new(1),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(107)),
                result_ref: None,
            },
        },
    );

    handle_terminal_event(&mut state, key(KeyCode::Char('w')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let save_draft_cmds = drain(&mut cmd_rx);
    let BackendCommand::SendCommand {
        envelope: save_draft_env,
    } = &save_draft_cmds[0]
    else {
        panic!("SaveWorkflowDraft attendu");
    };
    assert_eq!(save_draft_env.command_type, "SaveWorkflowDraft");
    serde_json::from_value::<unleash_protocol::SaveWorkflowDraftPayload>(Value::Object(
        save_draft_env.payload.clone(),
    ))
    .expect("SaveWorkflowDraftPayload valide");
    apply_backend_update(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x9102),
                command_id: save_draft_env.command_id,
                accepted_at: "2026-12-01T00:00:01Z".parse().unwrap(),
                aggregate_id: save_draft_env.aggregate_id,
                new_revision: Revision::new(2),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(108)),
                result_ref: None,
            },
        },
    );

    handle_terminal_event(&mut state, key(KeyCode::Char('b')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let val_draft_cmds = drain(&mut cmd_rx);
    let BackendCommand::SendCommand {
        envelope: val_draft_env,
    } = &val_draft_cmds[0]
    else {
        panic!("ValidateWorkflowDraft attendu");
    };
    assert_eq!(val_draft_env.command_type, "ValidateWorkflowDraft");
    serde_json::from_value::<unleash_protocol::ValidateWorkflowDraftPayload>(Value::Object(
        val_draft_env.payload.clone(),
    ))
    .expect("ValidateWorkflowDraftPayload valide");
    apply_backend_update(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x9103),
                command_id: val_draft_env.command_id,
                accepted_at: "2026-12-01T00:00:02Z".parse().unwrap(),
                aggregate_id: val_draft_env.aggregate_id,
                new_revision: Revision::new(2),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(109)),
                result_ref: None,
            },
        },
    );
    apply_backend_update(
        &mut state,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetWorkflowValidation,
            project_id: None,
            result: json!({
                "validation_report_id": "00000000-0000-4000-8000-000000000777",
                "normalized_digest": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
                "status": "valid"
            }),
            watermark: None,
        },
    );

    handle_terminal_event(&mut state, key(KeyCode::Char('p')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let pub_wf_cmds = drain(&mut cmd_rx);
    let BackendCommand::SendCommand {
        envelope: pub_wf_env,
    } = &pub_wf_cmds[0]
    else {
        panic!("PublishWorkflowVersion attendu");
    };
    assert_eq!(pub_wf_env.command_type, "PublishWorkflowVersion");
    serde_json::from_value::<unleash_protocol::PublishWorkflowVersionPayload>(Value::Object(
        pub_wf_env.payload.clone(),
    ))
    .expect("PublishWorkflowVersionPayload valide");

    // 3. Knowledge : DeclareWorkIntent -> DiscoverResources -> RecordDiscoveryDecision
    handle_terminal_event(&mut state, key(KeyCode::Char('7')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('w')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "DeclareWorkIntent exige confirmation"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let intent_cmds = drain(&mut cmd_rx);
    let BackendCommand::SendCommand {
        envelope: intent_env,
    } = &intent_cmds[0]
    else {
        panic!("DeclareWorkIntent attendu");
    };
    assert_eq!(intent_env.command_type, "DeclareWorkIntent");
    serde_json::from_value::<unleash_protocol::DeclareWorkIntentPayload>(Value::Object(
        intent_env.payload.clone(),
    ))
    .expect("DeclareWorkIntentPayload valide");
    apply_backend_update(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x9001),
                command_id: intent_env.command_id,
                accepted_at: "2026-12-01T00:00:00Z".parse().unwrap(),
                aggregate_id: intent_env.aggregate_id,
                new_revision: Revision::new(1),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(110)),
                result_ref: None,
            },
        },
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('s')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let discover_cmds = drain(&mut cmd_rx);
    let BackendCommand::SendCommand {
        envelope: discover_env,
    } = &discover_cmds[0]
    else {
        panic!("DiscoverResources attendu");
    };
    assert_eq!(discover_env.command_type, "DiscoverResources");
    serde_json::from_value::<unleash_protocol::DiscoverResourcesPayload>(Value::Object(
        discover_env.payload.clone(),
    ))
    .expect("DiscoverResourcesPayload valide");
    apply_backend_update(
        &mut state,
        BackendUpdate::Receipt {
            receipt: CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x9002),
                command_id: discover_env.command_id,
                accepted_at: "2026-12-01T00:00:01Z".parse().unwrap(),
                aggregate_id: discover_env.aggregate_id,
                new_revision: Revision::new(1),
                operation_id: None,
                state: ReceiptState::Completed,
                event_cursor: EventCursor::new(StreamId::from_u128(STREAM), Sequence::new(111)),
                result_ref: None,
            },
        },
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('d')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "RecordDiscoveryDecision exige confirmation"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let rec_dec = drain(&mut cmd_rx);
    let BackendCommand::SendCommand {
        envelope: decision_env,
    } = &rec_dec[0]
    else {
        panic!("RecordDiscoveryDecision attendu");
    };
    assert_eq!(decision_env.command_type, "RecordDiscoveryDecision");
    serde_json::from_value::<unleash_protocol::RecordDiscoveryDecisionPayload>(Value::Object(
        decision_env.payload.clone(),
    ))
    .expect("RecordDiscoveryDecisionPayload valide");
    assert_eq!(
        decision_env.payload.get("purpose").and_then(Value::as_str),
        Some("pre_creation")
    );
    assert_eq!(
        decision_env.payload.get("decision").and_then(Value::as_str),
        Some("create")
    );
    assert_eq!(
        decision_env.payload.get("strategy").and_then(Value::as_str),
        Some("new")
    );
    assert!(decision_env.payload.contains_key("query_ids"));
    assert!(
        decision_env
            .payload
            .contains_key("expected_catalog_revision")
    );

    // 4. Reports, Studio & Settings confirmations
    handle_terminal_event(&mut state, key(KeyCode::Char('9')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('x')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "ExportReport exige confirmation"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('n')), transport);

    handle_terminal_event(&mut state, key(KeyCode::Char('6')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('p')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "PublishSkillVersion exige confirmation"
    );
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);

    handle_terminal_event(&mut state, key(KeyCode::Char('0')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('o')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "TestConnectorAccount/ConnectAccount exige confirmation"
    );
    handle_terminal_event(&mut state, key(KeyCode::Esc), transport);

    handle_terminal_event(&mut state, key(KeyCode::Char('m')), transport);
    assert!(
        drain(&mut cmd_rx).is_empty(),
        "SetPolicy exige confirmation"
    );
    handle_terminal_event(&mut state, key(KeyCode::Char('y')), transport);
    let pol_cmds = drain(&mut cmd_rx);
    assert_eq!(pol_cmds.len(), 1);
    let BackendCommand::SendCommand { envelope: pol_env } = &pol_cmds[0] else {
        panic!("SetPolicy attendu");
    };
    assert_eq!(pol_env.command_type, "SetPolicy");
    assert_eq!(pol_env.aggregate_id, uuid::Uuid::from_u128(LINEAGE));
    assert!(pol_env.project_id.is_none());

    // 5. Terminals PtyPanel rendu sous InputMode::PtyAttached
    handle_terminal_event(&mut state, key(KeyCode::Char('8')), transport);
    handle_terminal_event(&mut state, key(KeyCode::Char('a')), transport);
    assert_eq!(state.mode, InputMode::PtyAttached);
    state.pty.process_output(b"[PTY-LIVE] prompt> ");
    render_once(&mut term, &mut state).expect("render pty attached");
    assert!(buffer_text(&term).contains("[PTY-LIVE]"));
    handle_terminal_event(&mut state, ctrl(']'), transport);
    assert_eq!(state.mode, InputMode::Navigation);
}
