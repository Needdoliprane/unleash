// SPDX-License-Identifier: Apache-2.0
//! T-F003-005 / AC-F003-005 / REQ-AGENT-005 — réveil automatique par le vrai binaire `unleashd`.
//!
//! Le daemon est le binaire `unleashd` de la révision, possédé par `OwnedChild` ; son worker
//! d'invocation est le binaire voisin `unleash-agent-worker`. Aucun tour n'est demandé par les
//! témoins : ils ne parlent au daemon que par son socket, et ne lisent le Store qu'entre deux
//! incarnations. Ignorés par défaut : ils exigent le worker empaqueté.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "Témoin e2e isolé et assertions de contrat"
)]

#[allow(
    dead_code,
    reason = "Fixture de run partagée avec les tests du Store et du daemon"
)]
#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod workflow_run;

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_domain::{ActorId, AgentId, AgentLevel, CommandId, MissionId, RequestId, Revision};
use unleash_platform::{
    PlatformError, current_boot_identity, effective_uid, inspect_process_identity,
};
use unleash_protocol::{ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, ReceiptState};
use unleash_store::{StoreConfig, UnleashStore};
use unleash_testkit::{OwnedChild, local_test_dir};
use uuid::Uuid;

const WORKER: AgentId = AgentId::from_u128(0x5980);
const MISSION: MissionId = MissionId::from_u128(0x5981);
const PROFILE: Uuid = Uuid::from_u128(0x5982);
const START_DEADLINE: Duration = Duration::from_secs(10);

async fn blocking<T: Send + 'static>(task: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(task).await.unwrap()
}

/// Limites de la politique à zéro appel que l'observateur interne atteste.
fn zero_call_limits() -> Value {
    json!({
        "max_llm_calls": 0,
        "max_output_tokens": 0,
        "max_cost_microusd": 0,
        "max_duration_seconds": 60
    })
}

fn store_config(data: &Path) -> StoreConfig {
    let mut config = StoreConfig::new(data);
    config.owner_uid = effective_uid();
    current_boot_identity()
        .unwrap()
        .as_str()
        .clone_into(&mut config.boot_identity);
    config
}

fn prepare_space(root: &Path) -> (PathBuf, PathBuf) {
    let data = root.join("data");
    let rendezvous = root.join("rendezvous");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&rendezvous).unwrap();
    std::fs::set_permissions(&rendezvous, std::fs::Permissions::from_mode(0o700)).unwrap();
    (data, rendezvous)
}

/// Prépare la mission et son run dans une base hors daemon ; rend l'enveloppe de création.
fn seed(data: &Path) -> CommandEnvelope {
    let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
    let (fixture, mut create, _caller) = workflow_run::prepare_with_role(
        store_config(data),
        actor,
        AgentLevel::N,
        |_, _, _| {},
        |role| {
            let Some(required) = role.pointer_mut("/scope_policy/worktree_required") else {
                panic!("la fixture doit déclarer une politique de worktree");
            };
            *required = json!(false);
        },
    );
    let definition: String = fixture
        .store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT content_hash FROM workflow_versions WHERE workflow_version_id=?1",
                [workflow_run::PUBLISHED],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    create.payload = serde_json::from_value(json!({
        "mission_id": MISSION,
        "source": {
            "kind":"workflow_version","id":"workflow.merge-only","version":1,"digest":definition
        },
        "purpose":"operational",
        "selection_reason":"first assignment fixture",
    }))
    .unwrap();
    fixture.store.shutdown().unwrap();
    create
}

fn command(
    base: &CommandEnvelope,
    id: u128,
    verb: &str,
    target: Uuid,
    revision: u64,
    payload: Value,
) -> CommandEnvelope {
    CommandEnvelope {
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        command_type: verb.to_owned(),
        aggregate_id: target,
        expected_revision: Revision::new(revision),
        payload: serde_json::from_value(payload).unwrap(),
        ..base.clone()
    }
}

async fn prepare_task(client: &mut UnleashClient, create: &mut CommandEnvelope) {
    let mandate = client
        .send_command(&command(
            create,
            0x5984,
            "AssignMission",
            MISSION.as_uuid(),
            0,
            json!({"completion_policy":"mechanical","scopes":{"implementation":{"kind":"project","revision":1}}}),
        ))
        .await
        .unwrap();
    let scope = mandate.result_ref.unwrap();
    create.payload.insert(
        "scope_ref".to_owned(),
        json!(scope.strip_prefix("mission-scope:").unwrap()),
    );
    client.send_command(create).await.unwrap();
    client
        .send_command(&command(
            create,
            0x5985,
            "StartRun",
            workflow_run::RUN.as_uuid(),
            1,
            json!({}),
        ))
        .await
        .unwrap();
}

async fn configure_profile(client: &mut UnleashClient, create: &CommandEnvelope) {
    client
        .send_command(&command(
            create,
            PROFILE.as_u128() + 0x10,
            "SetProviderProfile",
            PROFILE,
            0,
            json!({
                "provider_kind":"lmstudio","dialect":{"kind":"openai_chat_completions","version":1},
                "endpoint":"http://127.0.0.1:9/v1","model":"workflow-fixture-local-1","locality":"local_only",
                "server_management":"user_managed","auth":{"kind":"none"},"pricing":{"kind":"none_local"},
                "limits":{"max_inflight":1,"connect_timeout_ms":2000,"queue_timeout_ms":1000,
                    "load_timeout_ms":180_000,"first_token_timeout_ms":60000,"generation_timeout_ms":300_000},
                "declared_capabilities":["text"]
            }),
        ))
        .await
        .unwrap();
}

async fn configured_profile_reference(
    client: &mut UnleashClient,
    create: &CommandEnvelope,
) -> Value {
    let result = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x59a5),
            query_type: "GetProviderProfile".to_owned(),
            project_id: create.project_id,
            payload: serde_json::from_value(json!({"profile_id":PROFILE,"profile_version":1}))
                .unwrap(),
        })
        .await
        .unwrap()
        .result;
    assert_eq!(result.get("profile_id"), Some(&json!(PROFILE)));
    let digest = result.get("configuration_digest").cloned().unwrap();
    json!({"profile_id":PROFILE,"profile_version":1,"digest":digest})
}

/// Publie, par le socket, la politique à zéro appel que l'observateur interne atteste.
async fn publish_zero_call_policy(client: &mut UnleashClient, create: &CommandEnvelope) {
    let project = create.project_id.unwrap();
    let profile = configured_profile_reference(client, create).await;
    let scope = json!({"kind":"project","owner_id":project});
    let patch = json!({
        "model_selection_binding":{
            "operation":"upsert",
            "configuration_scope":scope,
            "skill_ref":{"skill_id":"skill.fixture","skill_version":1,"skill_scope":scope},
            "preferred_profile_ref":profile
        },
        "model_policy_version":{
            "operation":"publish",
            "policy_id":"policy.fixture",
            "allowed_profiles":[profile],
            "allowed_capabilities":["text"],
            "fallback_profiles":[],
            "limits":zero_call_limits()
        }
    });
    let publication = client
        .send_command(&command(
            create,
            0x5aa0,
            "SetSettings",
            project.as_uuid(),
            0,
            json!({"scope_kind":"project","scope_id":project,"patch":patch}),
        ))
        .await
        .unwrap();
    assert_eq!(publication.state, ReceiptState::Accepted);
}

async fn assign_task(client: &mut UnleashClient, create: &CommandEnvelope, task: Uuid) -> String {
    client
        .send_command(&command(
            create,
            0x5987,
            "CreateAgent",
            WORKER.as_uuid(),
            0,
            json!({"mission_id":MISSION,"mission_revision":1,"task_id":task,"task_revision":1}),
        ))
        .await
        .unwrap();
    publish_zero_call_policy(client, create).await;
    let receipt = client
        .send_command(&command(
            create,
            0x5988,
            "AssignTask",
            task,
            1,
            json!({"agent_id":WORKER}),
        ))
        .await
        .unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    receipt.result_ref.unwrap()
}

/// Identité de la tâche activée, lue dans la base entre deux incarnations du daemon.
fn read_task(data: &Path) -> Uuid {
    let store = UnleashStore::open(store_config(data)).unwrap();
    let task: String = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT task_id FROM tasks WHERE run_id=?1",
                [workflow_run::RUN.to_string()],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    store.shutdown().unwrap();
    task.parse().unwrap()
}

/// Lance le vrai `unleashd` depuis `executable`, sans attendre sa ligne `--ready-json`.
fn spawn_daemon(executable: &Path, data: &Path, rendezvous: &Path) -> OwnedChild {
    OwnedChild::new(
        Command::new(executable)
            .arg("--data-root")
            .arg(data)
            .arg("--rendezvous-dir")
            .arg(rendezvous)
            .arg("--foreground")
            .arg("--ready-json")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

/// Lance le vrai `unleashd` depuis `executable` et attend sa ligne `--ready-json`.
async fn start_daemon(
    executable: PathBuf,
    data: &Path,
    rendezvous: &Path,
) -> (OwnedChild, PathBuf) {
    let mut child = blocking({
        let (executable, data, rendezvous) =
            (executable, data.to_path_buf(), rendezvous.to_path_buf());
        move || spawn_daemon(&executable, &data, &rendezvous)
    })
    .await;
    // Attente bornée : sans ligne `ready` à l'échéance, le témoin échoue et `OwnedChild` tue le démon.
    let stdout = child.stdout.take().unwrap();
    let line = tokio::time::timeout(START_DEADLINE, blocking(move || read_ready_line(stdout)))
        .await
        .unwrap_or_else(|_| panic!("unleashd n'a pas émis sa ligne ready dans le délai"));
    let ready: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ready.get("status").and_then(Value::as_str), Some("ready"));
    let socket = ready.get("socket_path").and_then(Value::as_str).unwrap();
    (child, PathBuf::from(socket))
}

fn read_ready_line(stdout: std::process::ChildStdout) -> String {
    let mut line = String::new();
    let read = BufReader::new(stdout).read_line(&mut line).unwrap();
    assert!(read > 0, "unleashd s'est terminé sans ligne ready");
    line
}

async fn connect(socket: &Path) -> UnleashClient {
    UnleashClient::connect(ClientConfig::new(
        socket.to_path_buf(),
        ClientKind::Cli,
        "0.1.0",
    ))
    .await
    .unwrap()
}

async fn invocation_of(
    client: &mut UnleashClient,
    create: &CommandEnvelope,
    reference: &str,
) -> Value {
    let invocation = reference.strip_prefix("invocation:").unwrap();
    client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x5990),
            query_type: "GetInvocation".to_owned(),
            project_id: create.project_id,
            payload: serde_json::from_value(json!({"invocation_id":invocation})).unwrap(),
        })
        .await
        .unwrap()
        .result
}

/// Attend que le daemon ait démarré la première tentative, sans rien lui demander d'autre.
async fn wait_running(
    client: &mut UnleashClient,
    create: &CommandEnvelope,
    reference: &str,
) -> Value {
    let deadline = Instant::now() + START_DEADLINE;
    loop {
        let observed = invocation_of(client, create, reference).await;
        if observed.get("state").and_then(Value::as_str) == Some("running") {
            return observed;
        }
        assert!(
            Instant::now() < deadline,
            "le daemon n'a pas démarré la tentative : {observed}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Arrêt propre par le socket ; `tick` distingue les arrêts successifs d'une même base.
async fn stop_daemon(daemon: &mut OwnedChild, socket: &Path, tick: u128) {
    let mut client = connect(socket).await;
    let authority = client.hello().authority_generation;
    let status = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x5991),
            query_type: "GetDaemonStatus".to_owned(),
            project_id: None,
            payload: Map::new(),
        })
        .await
        .unwrap();
    let revision = Revision::new(
        status
            .result
            .get("revision")
            .and_then(Value::as_u64)
            .unwrap(),
    );
    // Hors de la plage des commandes de la fixture (le profil porte 0x5992).
    let id = 0x59b0 + tick;
    let receipt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(id),
            command_id: CommandId::from_u128(id),
            authority_generation: authority,
            actor_ref: None,
            project_id: None,
            aggregate_id: authority.as_uuid(),
            expected_revision: revision,
            command_type: "StopDaemon".to_owned(),
            payload: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(receipt.state, ReceiptState::Accepted);
    // Arrêt borné : sans sortie à l'échéance, le témoin échoue et `OwnedChild` tue le démon.
    let deadline = Instant::now() + START_DEADLINE;
    loop {
        if let Some(status) = daemon.try_wait().unwrap() {
            assert!(
                status.success(),
                "unleashd s'est arrêté en échec : {status}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "unleashd ne s'est pas arrêté dans le délai"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Processus enfants de `parent` dont le nom commence par celui du worker empaqueté.
fn worker_children(parent: u32) -> Vec<u32> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return found;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((head, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let is_worker = head
            .rsplit_once('(')
            .is_some_and(|(_, comm)| comm.starts_with("unleash-agent"));
        let is_child = rest.split_whitespace().nth(1) == Some(parent.to_string().as_str());
        if is_worker && is_child {
            found.push(pid);
        }
    }
    found
}

/// Après l'arrêt : une seule tentative, un seul démarrage, worker récolté, place conservée.
fn assert_started_once(data: &Path, reference: &str) {
    let store = UnleashStore::open(store_config(data)).unwrap();
    let invocation = reference.strip_prefix("invocation:").unwrap();
    let read = store.read_snapshot(|db, _| {
        Ok(db.query_row(
            "SELECT i.state,
                    (SELECT count(*) FROM invocation_attempts WHERE invocation_id=?1),
                    (SELECT count(*) FROM events WHERE aggregate_id=?1 AND event_type='InvocationStarted'),
                    (SELECT json_extract(payload_json,'$.process_identity.pid') FROM events
                     WHERE aggregate_id=?1 AND event_type='InvocationStarted'),
                    (SELECT c.state FROM execution_reservation_owners o
                     JOIN capacity_reservations c ON c.reservation_id=o.reservation_id
                     WHERE o.invocation_id=?1)
             FROM invocations i WHERE i.invocation_id=?1",
            [invocation],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )?)
    });
    store.shutdown().unwrap();
    let (state, attempts, starts, pid, reservation) = read.unwrap();
    assert_eq!(
        (state.as_str(), attempts, starts, reservation.as_str()),
        ("reconciling", 1, 1, "held")
    );
    let pid = u32::try_from(pid).unwrap();
    // Le daemon récolte son worker avant de s'arrêter : son processus n'existe plus.
    assert!(
        matches!(
            inspect_process_identity(pid),
            Err(PlatformError::ProcessNotFound {
                pid: observed
            }) if observed == pid
        ),
        "le worker du daemon arrêté est encore un processus vivant"
    );
}

/// Mandat, run et profil par le socket d'une première incarnation, puis la tâche activée.
async fn prepare_assignment(data: &Path, rendezvous: &Path) -> (CommandEnvelope, Uuid) {
    let mut create = blocking({
        let data = data.to_path_buf();
        move || seed(&data)
    })
    .await;
    let (mut daemon, socket) = start_daemon(
        PathBuf::from(env!("CARGO_BIN_EXE_unleashd")),
        data,
        rendezvous,
    )
    .await;
    let mut client = connect(&socket).await;
    prepare_task(&mut client, &mut create).await;
    configure_profile(&mut client, &create).await;
    stop_daemon(&mut daemon, &socket, 0).await;
    let task = blocking({
        let data = data.to_path_buf();
        move || read_task(&data)
    })
    .await;
    (create, task)
}

async fn assert_started(data: &Path, reference: String) {
    let data = data.to_path_buf();
    blocking(move || assert_started_once(&data, &reference)).await;
}

// T-F003-005 / AC-F003-005 / REQ-AGENT-005 — Par le vrai `unleashd`, `AssignTask` suffit : le daemon
// observe, admet et démarre le worker, sans tour demandé de l'extérieur.
#[tokio::test]
#[ignore = "requires the real unleashd binary and its sibling unleash-agent-worker"]
async fn t_f003_005_unleashd_assign_task_wakes_the_worker_without_an_external_turn() {
    let space = local_test_dir("f003-wakeup-unleashd").unwrap();
    let (data, rendezvous) = prepare_space(space.path());
    let real = PathBuf::from(env!("CARGO_BIN_EXE_unleashd"));
    let (create, task) = prepare_assignment(&data, &rendezvous).await;
    let (mut daemon, socket) = start_daemon(real, &data, &rendezvous).await;
    let daemon_pid = daemon.id();
    let mut client = connect(&socket).await;
    let reference = assign_task(&mut client, &create, task).await;

    // Rien d'autre n'est envoyé au daemon : la tentative démarre seule.
    let observed = wait_running(&mut client, &create, &reference).await;
    assert_eq!(
        observed
            .get("attempts")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    if cfg!(target_os = "linux") {
        assert_eq!(
            worker_children(daemon_pid).len(),
            1,
            "un seul worker enfant du daemon"
        );
    }
    stop_daemon(&mut daemon, &socket, 1).await;
    assert_started(&data, reference).await;
}

// T-F003-005 / AC-F003-005 / REQ-AGENT-005 — Par le vrai `unleashd`, une affectation en attente
// dans une installation sans worker reste en file ; l'installation complète la reprend à son seul
// passage en `ready`, sans commande.
#[tokio::test]
#[ignore = "requires the real unleashd binary and its sibling unleash-agent-worker"]
async fn t_f003_005_unleashd_ready_resumes_the_pending_assignment_without_a_command() {
    let space = local_test_dir("f003-wakeup-unleashd-restart").unwrap();
    let (data, rendezvous) = prepare_space(space.path());
    let real = PathBuf::from(env!("CARGO_BIN_EXE_unleashd"));
    let (create, task) = prepare_assignment(&data, &rendezvous).await;

    // Installation sans le worker empaqueté : l'affectation est attestée mais reste en file.
    let bare = space.path().join("bare");
    std::fs::create_dir_all(&bare).unwrap();
    let bare_binary = bare.join("unleashd");
    std::fs::copy(&real, &bare_binary).unwrap();
    let (mut daemon, socket) = start_daemon(bare_binary, &data, &rendezvous).await;
    let mut client = connect(&socket).await;
    let reference = assign_task(&mut client, &create, task).await;
    // Silence volontaire : il établit que « rien ne démarre » dans l'installation sans worker.
    // Deux secondes couvrent largement le démarrage observé (sous la seconde) d'un worker réel
    // dans l'installation complète. La garde est structurelle (aucune admission sans worker
    // lançable) ; le faux vert possible est une admission lente au-delà de deux secondes, que
    // la lecture finale (`queued`, aucune tentative) après arrêt du démon ne masquerait pas.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let pending = invocation_of(&mut client, &create, &reference).await;
    assert_eq!(pending.get("state"), Some(&json!("queued")));
    assert_eq!(pending.get("attempts"), Some(&json!([])));
    stop_daemon(&mut daemon, &socket, 1).await;

    // Installation complète : aucune commande n'accompagne le redémarrage.
    let (mut daemon, socket) = start_daemon(real, &data, &rendezvous).await;
    let mut client = connect(&socket).await;
    wait_running(&mut client, &create, &reference).await;
    stop_daemon(&mut daemon, &socket, 2).await;
    assert_started(&data, reference).await;
}
