// SPDX-License-Identifier: Apache-2.0
//! Témoin client de lecture des runs à version engagée (`T-F005-001`, `AC-F005-001`, `REQ-WF-001`).
//!
//! Le daemon de fixture sert deux runs du même projet sur un socket Unix. Le test vérifie
//! la pagination par curseur puis la version et le digest du run v1 alors que v2 est publiée.
//! Il vérifie aussi le refus typé hors projet et l'absence de résolution de version.

#![allow(clippy::unwrap_used, clippy::panic, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;
use unleash_client::{
    ClientConfig, ClientError, GetRunPayload, RunCoverageStatus, RunPageRequest, RunPurpose,
    UnleashClient,
};
use unleash_domain::{
    AuthorityGeneration, DaemonEpoch, DaemonInstanceId, MissionId, ProjectId, RequestId, Revision,
    RunId, RunState, Sequence, StreamId,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, EventCursor, HelloRequest, HelloResponse, IpcError,
    ListRunsPayload, MAX_FRAME_BYTES, ProtocolVersion, QueryEnvelope, QueryResponse, ReasonCode,
    RetryClass, from_json_str_strict,
};
use unleash_testkit::local_test_dir;

const PROJECT: u128 = 0x010;
const PROJECT_OUTSIDE_MANDATE: u128 = 0x030;
const MISSION: u128 = 0x031;
const RUN_ON_V1: u128 = 0x021;
const RUN_ON_V2: u128 = 0x022;
const STREAM: u128 = 0x006;
const AUTHORITY_GENERATION: u128 = 0x100;
const V1: &str = "demo.reconcile.csv:1";
const V2_PUBLISHED_LATER: &str = "demo.reconcile.csv:2";
const DIGEST_V1: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
const PLAN_DIGEST_V1: &str =
    "sha256:3333333333333333333333333333333333333333333333333333333333333333";
/// Curseur de l'exemple `ipc-list-runs-response.json` du dossier.
const NEXT_PAGE_CURSOR: &str = "fixture-next-page";

fn uuid(value: u128) -> String {
    uuid::Uuid::from_u128(value).to_string()
}

/// Réponse scriptée d'une lecture : un résultat avec le watermark de sa transaction, ou un refus.
#[derive(Clone)]
enum Reply {
    /// Résultat rendu avec le `request_id` de la requête et le watermark de sa transaction.
    Result { watermark: u64, result: Value },
    /// Refus explicite du daemon.
    Refusal(IpcError),
}

#[derive(Default)]
struct Received {
    queries: Vec<QueryEnvelope>,
    commands: Vec<CommandEnvelope>,
}

/// Daemon de fixture : chaque lecture est servie par une réponse scriptée, une seule fois.
struct FixtureDaemon {
    socket_path: PathBuf,
    received: Arc<Mutex<Received>>,
    accept_task: JoinHandle<()>,
    _sandbox: tempfile::TempDir,
}

impl FixtureDaemon {
    fn start(replies: BTreeMap<String, Reply>) -> Self {
        let sandbox = local_test_dir("f005-001").unwrap();
        let rdv = sandbox.path().join("rdv");
        unleash_platform::ensure_private_rendezvous_dir(&rdv).unwrap();
        let socket_path = rdv.join("daemon.sock");
        let std_listener = unleash_platform::bind_private_unix_listener(&socket_path).unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let listener = UnixListener::from_std(std_listener).unwrap();

        let replies = Arc::new(Mutex::new(replies));
        let received = Arc::new(Mutex::new(Received::default()));
        let replies_bg = Arc::clone(&replies);
        let received_bg = Arc::clone(&received);
        let accept_task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let replies = Arc::clone(&replies_bg);
                let received = Arc::clone(&received_bg);
                tokio::spawn(async move {
                    let _ = serve(stream, replies, received).await;
                });
            }
        });

        Self {
            socket_path,
            received,
            accept_task,
            _sandbox: sandbox,
        }
    }

    /// Clé d'une réponse scriptée : type de lecture, projet de l'enveloppe, argument qui
    /// distingue la lecture (`opaque_cursor` de `ListRuns`, `run_id` de `GetRun`).
    fn key(query_type: &str, project: &str, argument: &str) -> String {
        format!("{query_type}|{project}|{argument}")
    }

    fn client_config(&self) -> ClientConfig {
        ClientConfig::new(self.socket_path.clone(), ClientKind::Cli, "0.1.0")
            .with_timeouts(Duration::from_secs(3), Duration::from_secs(3))
    }

    fn queries(&self) -> Vec<QueryEnvelope> {
        self.received.lock().unwrap().queries.clone()
    }

    fn commands(&self) -> Vec<CommandEnvelope> {
        self.received.lock().unwrap().commands.clone()
    }
}

impl Drop for FixtureDaemon {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

async fn read_frame(stream: &mut UnixStream) -> std::io::Result<Option<String>> {
    let mut header = [0u8; 4];
    match stream.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(header) as usize;
    assert!(len <= MAX_FRAME_BYTES);
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    Ok(Some(String::from_utf8(body).unwrap()))
}

async fn write_json<T: Serialize>(stream: &mut UnixStream, value: &T) -> std::io::Result<()> {
    let body = serde_json::to_vec(value).unwrap();
    let len = u32::try_from(body.len()).unwrap();
    stream.write_all(&len.to_be_bytes()).await?;
    stream.write_all(&body).await?;
    stream.flush().await
}

fn decode<T: serde::de::DeserializeOwned>(frame: &str) -> std::io::Result<T> {
    from_json_str_strict(frame).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

async fn serve(
    mut stream: UnixStream,
    replies: Arc<Mutex<BTreeMap<String, Reply>>>,
    received: Arc<Mutex<Received>>,
) -> std::io::Result<()> {
    let Some(hello) = read_frame(&mut stream).await? else {
        return Ok(());
    };
    let _request: HelloRequest = decode(&hello)?;
    let hello = HelloResponse {
        protocol_version: ProtocolVersion,
        authority_generation: AuthorityGeneration::from_u128(AUTHORITY_GENERATION),
        daemon_epoch: DaemonEpoch::new(1),
        daemon_instance_id: DaemonInstanceId::from_u128(0xD000_0001),
        stream_id: StreamId::from_u128(STREAM),
        max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).unwrap(),
        suggested_segment_bytes: 32 * 1024,
        idempotency_retention_seconds: 604_800,
        capabilities: vec![String::from("core_v2"), String::from("events")],
    };
    write_json(&mut stream, &hello).await?;

    while let Some(frame) = read_frame(&mut stream).await? {
        if let Ok(command) = decode::<CommandEnvelope>(&frame) {
            received.lock().unwrap().commands.push(command);
            let refusal = IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "Aucune commande n'est attendue par cette fixture de lecture",
                RetryClass::Never,
            );
            write_json(&mut stream, &refusal).await?;
            continue;
        }

        let query: QueryEnvelope = decode(&frame)?;
        let project = query
            .project_id
            .map_or_else(|| String::from("none"), |id| id.to_string());
        let argument = ["opaque_cursor", "run_id"]
            .into_iter()
            .find_map(|field| query.payload.get(field).and_then(Value::as_str))
            .unwrap_or("-");
        let key = FixtureDaemon::key(&query.query_type, &project, argument);
        let reply = replies.lock().unwrap().remove(&key).unwrap_or_else(|| {
            Reply::Refusal(IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "Lecture non scriptée par cette fixture",
                RetryClass::Never,
            ))
        });
        received.lock().unwrap().queries.push(query.clone());

        let response = match reply {
            Reply::Refusal(refusal) => return write_json(&mut stream, &refusal).await,
            Reply::Result { watermark, result } => QueryResponse {
                request_id: query.request_id,
                watermark: Some(EventCursor::new(
                    StreamId::from_u128(STREAM),
                    Sequence::new(watermark),
                )),
                result,
            },
        };
        write_json(&mut stream, &response).await?;
    }
    Ok(())
}

fn refusal(code: ErrorCode, reason: ReasonCode, message: &str, retry_class: RetryClass) -> Reply {
    Reply::Refusal(IpcError::new(code, Some(reason), message, retry_class))
}

/// Entrée de page d'un run, dans la forme du contrat wire `ListRuns`.
fn entry(run: u128, version: &str, state: &str, revision: u64) -> Value {
    json!({
        "run_id": uuid(run),
        "mission_id": uuid(MISSION),
        "workflow_version_id": version,
        "state": state,
        "revision": revision,
        "purpose": "operational"
    })
}

/// Détail `GetRun` d'un run, dans la forme que le daemon rend (coordonnées durables et plan).
fn run_detail(run: u128, version: &str, digest: &str, state: &str, revision: i64) -> Value {
    json!({
        "run_id": uuid(run),
        "project_id": uuid(PROJECT),
        "mission_id": uuid(MISSION),
        "workflow_version_id": version,
        "definition_hash": digest,
        "effective_bundle_hash": PLAN_DIGEST_V1,
        "state": state,
        "revision": revision,
        "purpose": "operational",
        "plan": null
    })
}

/// Décode le payload d'une requête `ListRuns` reçue avec le DTO fermé du contrat.
fn page_request(query: &QueryEnvelope) -> ListRunsPayload {
    serde_json::from_value(Value::Object(query.payload.clone())).unwrap()
}

// T-F005-001 / AC-F005-001 / REQ-WF-001
#[tokio::test]
async fn t_f005_001_client_lists_and_opens_the_pinned_run() {
    let mut replies = BTreeMap::new();
    replies.insert(
        FixtureDaemon::key("ListRuns", &uuid(PROJECT), "-"),
        Reply::Result {
            watermark: 42,
            result: json!({
                "project_id": uuid(PROJECT),
                "items": [entry(RUN_ON_V1, V1, "prepared", 1)],
                "next_cursor": NEXT_PAGE_CURSOR,
                "coverage": { "status": "complete" }
            }),
        },
    );
    replies.insert(
        FixtureDaemon::key("ListRuns", &uuid(PROJECT), NEXT_PAGE_CURSOR),
        Reply::Result {
            watermark: 43,
            result: json!({
                "project_id": uuid(PROJECT),
                "items": [entry(RUN_ON_V2, V2_PUBLISHED_LATER, "running", 3)],
                "next_cursor": null,
                "coverage": { "status": "complete" }
            }),
        },
    );
    replies.insert(
        FixtureDaemon::key("GetRun", &uuid(PROJECT), &uuid(RUN_ON_V1)),
        Reply::Result {
            watermark: 44,
            result: run_detail(RUN_ON_V1, V1, DIGEST_V1, "prepared", 1),
        },
    );
    replies.insert(
        FixtureDaemon::key("ListRuns", &uuid(PROJECT_OUTSIDE_MANDATE), "-"),
        refusal(
            ErrorCode::ScopeDenied,
            ReasonCode::AccessDenied,
            "Portée hors mandat",
            RetryClass::Never,
        ),
    );
    let daemon = FixtureDaemon::start(replies);
    let mut client = UnleashClient::connect(daemon.client_config())
        .await
        .unwrap();
    let project = ProjectId::from_u128(PROJECT);
    let stream = StreamId::from_u128(STREAM);

    // Première page, `page_size=1` : un seul run, version engagée v1, curseur de suite.
    let (page, watermark) = client
        .list_runs(
            RequestId::from_u128(1),
            project,
            &RunPageRequest::first().with_page_size(1),
        )
        .await
        .unwrap();
    assert_eq!(page.project_id, project);
    assert_eq!(page.items.len(), 1, "page_size=1");
    let [first] = page.items.as_slice() else {
        panic!("la première page porte exactement un run");
    };
    assert_eq!(first.run_id, RunId::from_u128(RUN_ON_V1));
    assert_eq!(first.mission_id, MissionId::from_u128(MISSION));
    assert_eq!(
        first.workflow_version_id, V1,
        "version engagée, pas la dernière publiée"
    );
    assert_eq!(first.state, RunState::Prepared);
    assert_eq!(first.revision, Revision::new(1));
    assert_eq!(first.purpose, RunPurpose::Operational);
    assert_eq!(page.next_cursor.as_deref(), Some(NEXT_PAGE_CURSOR));
    assert_eq!(page.coverage.status, RunCoverageStatus::Complete);
    assert_eq!(
        watermark,
        EventCursor::new(stream, Sequence::new(42)),
        "watermark de la transaction qui lit la page"
    );

    // Page suivante, reprise par le curseur rendu : second run d'identité croissante, puis la
    // fin de liste.
    let (last, last_watermark) = client
        .list_runs(
            RequestId::from_u128(2),
            project,
            &RunPageRequest::after(NEXT_PAGE_CURSOR).with_page_size(1),
        )
        .await
        .unwrap();
    assert!(
        first.run_id < RunId::from_u128(RUN_ON_V2),
        "ordre croissant des identités"
    );
    let [second] = last.items.as_slice() else {
        panic!("la seconde page porte exactement un run");
    };
    assert_eq!(second.run_id, RunId::from_u128(RUN_ON_V2));
    assert_eq!(second.workflow_version_id, V2_PUBLISHED_LATER);
    assert_eq!(
        last.next_cursor, None,
        "aucune autre entrée autorisée ne suit"
    );
    assert_eq!(last_watermark, EventCursor::new(stream, Sequence::new(43)));

    // Détail du run v1 : identité, version et digest engagés, tels que le daemon les rend.
    let detail = client
        .get_run(
            RequestId::from_u128(3),
            project,
            RunId::from_u128(RUN_ON_V1),
        )
        .await
        .unwrap();
    assert_eq!(detail.run_id(), Some(first.run_id));
    assert_eq!(detail.workflow_version_id(), Some(V1));
    assert_eq!(detail.definition_hash(), Some(DIGEST_V1));
    assert_eq!(detail.state(), Some("prepared"));
    assert_eq!(detail.revision(), Some(1));
    assert_eq!(
        detail.watermark,
        EventCursor::new(stream, Sequence::new(44))
    );
    assert_eq!(
        detail.result,
        run_detail(RUN_ON_V1, V1, DIGEST_V1, "prepared", 1)
    );

    // Projet hors mandat : le refus du daemon est restitué avec son code, sans être converti.
    let denied = client
        .list_runs(
            RequestId::from_u128(4),
            ProjectId::from_u128(PROJECT_OUTSIDE_MANDATE),
            &RunPageRequest::first(),
        )
        .await
        .unwrap_err();
    let ClientError::Remote(error) = denied else {
        panic!("un refus du daemon reste une erreur distante : {denied:?}");
    };
    assert_eq!(error.code, ErrorCode::ScopeDenied);
    assert_eq!(error.reason_code, Some(ReasonCode::AccessDenied));
    assert_eq!(error.retry_class, RetryClass::Never);

    // Taille de page hors des bornes du contrat fermé : refusée avant toute émission.
    for page_size in [0u16, 101] {
        let before = daemon.queries().len();
        let error = client
            .list_runs(
                RequestId::from_u128(5),
                project,
                &RunPageRequest::first().with_page_size(page_size),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, ClientError::Protocol(_)),
            "page_size={page_size} : {error:?}"
        );
        assert_eq!(
            daemon.queries().len(),
            before,
            "aucune requête émise pour {page_size}"
        );
    }

    // Requêtes reçues : exactement les lectures attendues, dans le projet de l'enveloppe, et
    // aucune mutation, aucune résolution de version.
    let queries = daemon.queries();
    assert_eq!(queries.len(), 4);
    let [list_a, list_b, get, outside] = queries.as_slice() else {
        panic!("quatre lectures attendues");
    };
    assert_eq!(list_a.query_type, "ListRuns");
    assert_eq!(list_a.project_id, Some(project));
    assert_eq!(page_request(list_a).page_size(), 1);
    assert_eq!(page_request(list_a).opaque_cursor(), None);
    assert_eq!(list_b.query_type, "ListRuns");
    assert_eq!(list_b.project_id, Some(project));
    assert_eq!(page_request(list_b).page_size(), 1);
    assert_eq!(page_request(list_b).opaque_cursor(), Some(NEXT_PAGE_CURSOR));
    assert_eq!(get.query_type, "GetRun");
    assert_eq!(get.project_id, Some(project));
    assert_eq!(
        serde_json::from_value::<GetRunPayload>(Value::Object(get.payload.clone())).unwrap(),
        GetRunPayload {
            run_id: RunId::from_u128(RUN_ON_V1)
        }
    );
    assert_eq!(
        outside.project_id,
        Some(ProjectId::from_u128(PROJECT_OUTSIDE_MANDATE))
    );
    assert!(daemon.commands().is_empty(), "une lecture ne mute rien");
}
