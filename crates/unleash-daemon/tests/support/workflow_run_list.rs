// SPDX-License-Identifier: Apache-2.0
//! T-F005-001: discover and open the pinned run through the local socket.

use std::{os::unix::fs::PermissionsExt, path::Path, time::Duration};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use unleash_client::{ClientConfig, ClientError, RunDetail, RunPageRequest, UnleashClient};
use unleash_daemon::DaemonConfig;
use unleash_domain::{
    AgentLevel, AuthorityGeneration, MissionId, ProjectId, RequestId, Revision, RunId, RunState,
    Sha256Digest,
};
use unleash_gui::{GuiAppState, GuiQueryInput};
use unleash_platform::effective_uid;
use unleash_protocol::{
    ClientKind, ErrorCode, EventCursor, OperationName, ReceiptState, RunCoverageStatus,
    RunListEntry, RunPage, RunPurpose, canonicalize_to_vec,
};
use unleash_store::{
    PrepareObjectRequest, PublishObjectReferenceRequest, StoreConfig, UnleashStore,
    WriteCriticality,
};
use unleash_testkit::local_test_dir;
use unleash_tui::{
    BackendUpdate, TerminalCapabilities, TuiState, apply_backend_update, handle_terminal_event,
    render_once, run_backend_io_worker,
};

use super::{MISSION, PUBLISHED, local_store_config, publish_mandate, start, wire_run_fixture};

const PINNED_RUN: RunId = RunId::from_u128(0x5000);
const OTHER_RUN: RunId = RunId::from_u128(0x5001);
const OTHER_PROJECT: ProjectId = ProjectId::from_u128(0x5a01);
const EMPTY_PROJECT: ProjectId = ProjectId::from_u128(0x5a02);
const OTHER_MISSION: MissionId = MissionId::from_u128(0x5a03);
const PUBLISHED_V2: &str = "fixture.prepared-workflow:v2";
const CLIENT_READ_TIMEOUT: Duration = Duration::from_secs(10);

fn publish_v2_and_seed_other_projects(config: StoreConfig, v1: Sha256Digest) {
    let store = UnleashStore::open(config).unwrap();
    let mut v2: Value =
        serde_json::from_slice(&store.read_verified_object_bytes(v1).unwrap()).unwrap();
    v2.as_object_mut()
        .unwrap()
        .insert("version".to_owned(), json!(2));
    let bytes = canonicalize_to_vec(&v2).unwrap();
    let digest = Sha256Digest::from_bytes(&bytes);
    assert_ne!(digest, v1);
    let object = store
        .prepare_object(PrepareObjectRequest {
            object_hash: digest,
            byte_length: u64::try_from(bytes.len()).unwrap(),
            media_type: "application/json".to_owned(),
            owner_kind: "workflow_version".to_owned(),
            owner_id: PUBLISHED_V2.to_owned(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&object, &bytes).unwrap();
    store
        .publish_owned_object_reference(PublishObjectReferenceRequest {
            pin_id: object.pin_id,
            object_hash: object.object_hash,
            object_generation: object.object_generation,
            owner_kind: "workflow_version".to_owned(),
            owner_id: PUBLISHED_V2.to_owned(),
            source_field: "content_hash".to_owned(),
        })
        .unwrap();
    store
        .register_workflow_version(PUBLISHED_V2, "published", digest)
        .unwrap();

    let owner = format!("uid:{}", effective_uid());
    let bundle = Sha256Digest::from_bytes(b"retained run in the other project");
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            for project in [OTHER_PROJECT, EMPTY_PROJECT] {
                tx.execute(
                    "INSERT INTO projects (project_id,name,created_at_ms)
                     VALUES (?1,'workflow list fixture',?2)",
                    rusqlite::params![project.to_string(), now.as_i64()],
                )?;
            }
            tx.execute(
                "INSERT INTO missions (mission_id,project_id,owner_kind,owner_user_id,
                    completion_policy,state,revision)
                 VALUES (?1,?2,'user',?3,'mechanical','active',1)",
                rusqlite::params![OTHER_MISSION.to_string(), OTHER_PROJECT.to_string(), owner],
            )?;
            tx.execute(
                "INSERT INTO workflow_runs (run_id,mission_id,workflow_version_id,
                    selection_reason,effective_bundle_hash,state,revision,started_at_ms)
                 VALUES (?1,?2,?3,'other project fixture',?4,'prepared',1,?5)",
                rusqlite::params![
                    OTHER_RUN.to_string(),
                    OTHER_MISSION.to_string(),
                    PUBLISHED_V2,
                    bundle.to_string(),
                    now.as_i64()
                ],
            )?;
            Ok(())
        })
        .unwrap();
    store.shutdown().unwrap();
}

async fn list(
    client: &mut UnleashClient,
    project: ProjectId,
    cursor: Option<&str>,
    request_id: u128,
) -> Result<(RunPage, EventCursor), ClientError> {
    let request = cursor
        .map_or_else(RunPageRequest::first, RunPageRequest::after)
        .with_page_size(1);
    client
        .list_runs(RequestId::from_u128(request_id), project, &request)
        .await
}

// T-F005-001 / AC-F005-001 / REQ-WF-001 / PAR-WORKFLOWS-05
#[tokio::test]
async fn t_f005_001_discovers_project_runs_and_opens_the_pinned_version() {
    let ((data, rendezvous, store_config), (mut create, v1, seeded_run, seeded_mission)) =
        tokio::task::spawn_blocking(|| {
            let data = local_test_dir("f005-list-runs-data").unwrap();
            let rendezvous = local_test_dir("f005-list-runs-rdv").unwrap();
            std::fs::set_permissions(rendezvous.path(), PermissionsExt::from_mode(0o700)).unwrap();
            let store_config = local_store_config(data.path());
            let (fixture, command, digest) =
                wire_run_fixture(store_config.clone(), AgentLevel::N, |_| {});
            let existing = (command, digest, fixture.run, fixture.mission);
            fixture.store.shutdown().unwrap();
            ((data, rendezvous, store_config), existing)
        })
        .await
        .unwrap();
    let project = create.project_id.unwrap();
    create.aggregate_id = PINNED_RUN.as_uuid();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let (daemon, mut client) = start(config.clone()).await;
    publish_mandate(&mut client, &mut create).await;
    let receipt = client.send_command(&create).await.unwrap();
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(
        receipt.result_ref,
        Some(format!("workflow-run:{PINNED_RUN}"))
    );
    let before = client
        .get_run(RequestId::from_u128(0x5a04), project, PINNED_RUN)
        .await
        .unwrap();
    assert_eq!(before.result.get("definition_hash"), Some(&json!(v1)));
    drop(client);
    daemon.shutdown_graceful("v1 run prepared").await.unwrap();
    drop(daemon);
    tokio::task::spawn_blocking(move || publish_v2_and_seed_other_projects(store_config, v1))
        .await
        .unwrap();

    let (daemon, mut client) = start(config).await;
    let after =
        check_pages_and_open_selected_run(&mut client, project, seeded_run, seeded_mission).await;
    assert_eq!(after.result.get("definition_hash"), Some(&json!(v1)));
    assert_eq!(after.result, before.result);

    let socket = daemon.socket_path();
    let selected = read_pinned_run_from_gui(socket, project, &after).await;
    read_pinned_run_from_tui(
        socket,
        project,
        &selected,
        after.watermark,
        client.hello().authority_generation,
    )
    .await;

    drop(client);
    daemon.shutdown_graceful("run list verified").await.unwrap();
}

async fn check_pages_and_open_selected_run(
    client: &mut UnleashClient,
    project: ProjectId,
    seeded_run: RunId,
    seeded_mission: MissionId,
) -> RunDetail {
    let (first, first_mark) = list(client, project, None, 0x5a05)
        .await
        .unwrap_or_else(|error| panic!("ListRuns must return its first page: {error}"));
    assert_eq!(first.project_id, project);
    assert_eq!(first.coverage.status, RunCoverageStatus::Complete);
    assert_eq!(
        first.items,
        [RunListEntry {
            run_id: PINNED_RUN,
            mission_id: MISSION,
            workflow_version_id: PUBLISHED.to_owned(),
            state: RunState::Prepared,
            revision: Revision::new(1),
            purpose: RunPurpose::Operational,
        }]
    );
    let cursor = first.next_cursor.as_deref().unwrap();
    assert!(!cursor.is_empty());

    let (second, second_mark) = list(client, project, Some(cursor), 0x5a06).await.unwrap();
    assert_eq!(first_mark.stream_id, second_mark.stream_id);
    assert!(first_mark.sequence <= second_mark.sequence);
    assert_eq!(second.project_id, project);
    assert!(second.next_cursor.is_none());
    assert_eq!(second.coverage.status, RunCoverageStatus::Complete);
    assert_eq!(second.items.len(), 1);
    let retained = second.items.first().unwrap();
    assert_eq!(retained.run_id, seeded_run);
    assert_eq!(retained.mission_id, seeded_mission);

    let (other, _) = list(client, OTHER_PROJECT, None, 0x5a07).await.unwrap();
    assert_eq!(other.items.len(), 1);
    let retained = other.items.first().unwrap();
    assert_eq!(retained.run_id, OTHER_RUN);
    assert_eq!(retained.workflow_version_id, PUBLISHED_V2);
    assert!(other.next_cursor.is_none());
    let wrong_project = list(client, OTHER_PROJECT, Some(cursor), 0x5a08)
        .await
        .unwrap_err();
    assert!(matches!(wrong_project, ClientError::Remote(error)
        if error.code == ErrorCode::InvalidArgument));

    let (empty, empty_mark) = list(client, EMPTY_PROJECT, None, 0x5a09).await.unwrap();
    assert_eq!(empty.project_id, EMPTY_PROJECT);
    assert!(empty.items.is_empty());
    assert!(empty.next_cursor.is_none());
    assert_eq!(empty.coverage.status, RunCoverageStatus::Complete);
    assert_eq!(empty_mark.stream_id, first_mark.stream_id);

    let selected = first.items.first().unwrap();
    let detail = client
        .get_run(RequestId::from_u128(0x5a0a), project, selected.run_id)
        .await
        .unwrap();
    let summary = serde_json::to_value(selected).unwrap();
    for field in [
        "run_id",
        "mission_id",
        "workflow_version_id",
        "state",
        "revision",
        "purpose",
    ] {
        assert_eq!(detail.result.get(field), summary.get(field), "{field}");
    }
    detail
}

async fn read_pinned_run_from_gui(
    socket: &Path,
    project: ProjectId,
    expected: &RunDetail,
) -> RunListEntry {
    let config = ClientConfig::new(socket.to_owned(), ClientKind::Gui, "0.1.0")
        .with_timeouts(CLIENT_READ_TIMEOUT, CLIENT_READ_TIMEOUT);
    let gui = GuiAppState::new(Some(config));
    let watermark = Some(expected.watermark);
    let listed = gui
        .execute_query(
            OperationName::ListRuns,
            GuiQueryInput {
                project_id: Some(project),
                payload: Map::from_iter([(String::from("page_size"), json!(1))]),
            },
        )
        .await
        .unwrap();
    assert_eq!(listed.watermark, watermark, "GUI ListRuns");
    let page: RunPage = serde_json::from_value(listed.result).unwrap();
    assert_eq!(page.project_id, project);
    let [selected] = page.items.as_slice() else {
        panic!("GUI ListRuns must return one row: {:?}", page.items);
    };
    assert_eq!(selected.run_id, PINNED_RUN);
    assert_eq!(selected.workflow_version_id, PUBLISHED);

    let detail = gui
        .execute_query(
            OperationName::GetRun,
            GuiQueryInput {
                project_id: Some(project),
                payload: Map::from_iter([(String::from("run_id"), json!(selected.run_id))]),
            },
        )
        .await
        .unwrap();
    assert_eq!(detail.watermark, watermark, "GUI GetRun");
    assert_eq!(detail.result, expected.result);
    selected.clone()
}

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

async fn next_tui_update(updates: &mut mpsc::Receiver<BackendUpdate>, read: &str) -> BackendUpdate {
    match tokio::time::timeout(CLIENT_READ_TIMEOUT, updates.recv()).await {
        Ok(Some(update)) => update,
        Ok(None) => panic!("TUI worker closed while awaiting {read}"),
        Err(error) => panic!("TUI worker timed out while awaiting {read}: {error}"),
    }
}

async fn read_pinned_run_from_tui(
    socket: &Path,
    project: ProjectId,
    expected: &RunListEntry,
    watermark: EventCursor,
    expected_generation: AuthorityGeneration,
) {
    let config = ClientConfig::new(socket.to_owned(), ClientKind::Tui, "0.1.0")
        .with_timeouts(CLIENT_READ_TIMEOUT, CLIENT_READ_TIMEOUT);
    let mut state = TuiState::new(TerminalCapabilities::default());
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let (commands, command_rx) = mpsc::channel(4);
    let (update_tx, mut updates) = mpsc::channel(4);
    let worker = tokio::spawn(run_backend_io_worker(Some(config), command_rx, update_tx));

    let update = next_tui_update(&mut updates, "Hello").await;
    assert!(
        matches!(update, BackendUpdate::Connected { .. }),
        "{update:?}"
    );
    apply_backend_update(&mut state, update);

    let update = next_tui_update(&mut updates, "Lineage").await;
    let BackendUpdate::Lineage {
        authority_generation,
    } = &update
    else {
        panic!("TUI Hello must announce its authority generation: {update:?}");
    };
    assert_eq!(*authority_generation, expected_generation, "TUI Lineage");
    apply_backend_update(&mut state, update);
    handle_terminal_event(&mut state, key(KeyCode::Char('5')), Some(&commands));

    let update = next_tui_update(&mut updates, "ListProjects").await;
    let BackendUpdate::WorkflowProjects {
        result: Ok((projects, Some(mark))),
    } = &update
    else {
        panic!("TUI ListProjects must return projects and a watermark: {update:?}");
    };
    assert_eq!(*mark, watermark, "TUI ListProjects");
    let project_id = json!(project);
    let row = projects
        .as_array()
        .unwrap()
        .iter()
        .position(|entry| entry.get("project_id") == Some(&project_id))
        .unwrap();
    apply_backend_update(&mut state, update);
    for _ in 0..row {
        handle_terminal_event(&mut state, key(KeyCode::Down), Some(&commands));
    }
    handle_terminal_event(&mut state, key(KeyCode::Enter), Some(&commands));

    let update = next_tui_update(&mut updates, "ListRuns").await;
    let BackendUpdate::WorkflowPage {
        result: Ok((page, mark)),
        ..
    } = &update
    else {
        panic!("TUI ListRuns must return the selected project's page: {update:?}");
    };
    assert_eq!(*mark, watermark, "TUI ListRuns");
    assert_eq!(page.project_id, project);
    assert_eq!(page.items.first(), Some(expected));
    apply_backend_update(&mut state, update);
    handle_terminal_event(&mut state, key(KeyCode::Enter), Some(&commands));

    let update = loop {
        let candidate = next_tui_update(&mut updates, "GetRun").await;
        if matches!(candidate, BackendUpdate::QueryAnswered { .. }) {
            apply_backend_update(&mut state, candidate);
            continue;
        }
        break candidate;
    };
    let BackendUpdate::WorkflowDetail {
        result: Ok((version, mark)),
        ..
    } = &update
    else {
        panic!("TUI GetRun must return the engaged version: {update:?}");
    };
    assert_eq!(*mark, watermark, "TUI GetRun");
    assert_eq!(version, &expected.workflow_version_id);
    apply_backend_update(&mut state, update);
    render_once(&mut terminal, &mut state).unwrap();

    let buffer = terminal.backend().buffer();
    let mut screen = String::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            screen.push_str(buffer[(x, y)].symbol());
        }
        screen.push('\n');
    }
    let run = format!("Run : {}", expected.run_id);
    let version = format!("Version engagée : {}", expected.workflow_version_id);
    assert!(screen.contains(&run), "TUI detail must show {run}");
    assert!(screen.contains(&version), "TUI detail must show {version}");

    drop(commands);
    worker.await.unwrap();
}
