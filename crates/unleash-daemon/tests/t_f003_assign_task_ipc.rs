// SPDX-License-Identifier: Apache-2.0
//! REQ-AGENT-002 : remise IPC de l'affectation et reçu durable après redémarrage.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "Fixture IPC isolée et assertions de contrat"
)]

#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod workflow_run;
use workflow_run::workflow_task;

use serde_json::{Map, Value, json};
use std::{os::unix::fs::PermissionsExt, path::Path};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{ActorId, AgentLevel, CommandId, RequestId, Revision, RunId, Sha256Digest};
use unleash_platform::{current_boot_identity, effective_uid};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ProtocolVersion, QueryEnvelope, ReasonCode,
    canonicalize_to_vec,
};
use unleash_store::{StoreConfig, UnleashStore};
use unleash_testkit::local_test_dir;
use workflow_task::Fixture;

#[tokio::test]
async fn t_f003_assign_task_queues_once_across_daemon_restart() {
    let data = local_test_dir("f003a-data").unwrap();
    let rendezvous = local_test_dir("f003a-rdv").unwrap();
    std::fs::set_permissions(rendezvous.path(), PermissionsExt::from_mode(0o700)).unwrap();
    let store_config = local_store_config(data.path());
    let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
    let preparation_config = store_config.clone();
    let (mut command, bundle) = tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(preparation_config).unwrap();
        let fixture = Fixture::on_store(store, actor.as_str(), actor.clone(), true);
        let (command, _, preparation) = fixture.prepared_assignment();
        (command, preparation.effective_bundle_hash)
    })
    .await
    .unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(config.clone()).await.unwrap()
    else {
        panic!("Le daemon local doit être prêt");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        daemon.socket_path().to_owned(),
        ClientKind::Cli,
        "0.1.0",
    ))
    .await
    .unwrap();
    let original_epoch = client.hello().daemon_epoch;
    assert_eq!(
        client.hello().authority_generation,
        command.authority_generation
    );
    let accepted = client.send_command(&command).await.unwrap();
    assert_eq!(accepted.new_revision, Revision::new(2));
    drop(client);
    daemon
        .shutdown_graceful("first assignment receipt")
        .await
        .unwrap();
    drop(daemon);

    let DaemonStartOutcome::Started(restarted) = UnleashDaemon::start(config).await.unwrap() else {
        panic!("Le daemon local doit rouvrir les données");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        restarted.socket_path().to_owned(),
        ClientKind::Cli,
        "0.1.0",
    ))
    .await
    .unwrap();
    assert!(client.hello().daemon_epoch.as_u64() > original_epoch.as_u64());
    assert_eq!(
        client.hello().authority_generation,
        command.authority_generation
    );
    command.request_id = RequestId::from_u128(0xA155);
    let replay = client.send_command(&command).await.unwrap();
    assert_eq!(replay, accepted);
    assert_visible_queue(&mut client, &command, &accepted, bundle).await;
    drop(client);
    restarted
        .shutdown_graceful("assignment replay verified")
        .await
        .unwrap();
    drop(restarted);

    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(store_config).unwrap();
        assert_one_queued_assignment(&store, &accepted, bundle);
    })
    .await
    .unwrap();
}

async fn assert_visible_queue(
    client: &mut UnleashClient,
    command: &CommandEnvelope,
    accepted: &CommandReceipt,
    bundle: Sha256Digest,
) {
    let invocation = accepted
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("invocation:")
        .unwrap();
    let observed = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xA156),
            query_type: "GetInvocation".to_owned(),
            project_id: command.project_id,
            payload: Map::from_iter([("invocation_id".to_owned(), json!(invocation))]),
        })
        .await
        .unwrap()
        .result;
    assert_eq!(
        observed.get("invocation_id").and_then(Value::as_str),
        Some(invocation)
    );
    assert_eq!(
        observed.get("state").and_then(Value::as_str),
        Some("queued")
    );
    assert_eq!(observed.get("effective_bundle_hash"), Some(&json!(bundle)));
    assert_eq!(
        observed
            .get("attempts")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
}

fn local_store_config(path: &Path) -> StoreConfig {
    let mut config = StoreConfig::new(path);
    config.owner_uid = effective_uid();
    current_boot_identity()
        .unwrap()
        .as_str()
        .clone_into(&mut config.boot_identity);
    config
}

fn assert_one_queued_assignment(
    store: &UnleashStore,
    accepted: &CommandReceipt,
    bundle: Sha256Digest,
) {
    store
        .read_snapshot(|conn, _| {
            let queue: (i64, String, String, String) = conn.query_row(
                "SELECT count(*),MIN(invocation_id),MIN(effective_bundle_hash),MIN(state)
             FROM invocations",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
            assert_eq!(queue.0, 1);
            assert_eq!(
                accepted.result_ref.as_deref(),
                Some(format!("invocation:{}", queue.1).as_str())
            );
            assert_eq!(queue.2, bundle.to_string());
            assert_eq!(queue.3, "queued");
            let durable: (i64, i64, i64) = conn.query_row(
                "SELECT
                (SELECT count(*) FROM command_receipts WHERE command_type='AssignTask'),
                (SELECT count(*) FROM events WHERE causation_receipt_id=?1
                    AND event_type IN ('TaskAssigned','InvocationQueued')),
                (SELECT count(*) FROM tasks WHERE state='queued' AND revision=2)",
                [accepted.receipt_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(durable, (1, 2, 1));
            Ok(())
        })
        .unwrap();
}

struct IpcWorkflowSeed {
    base_envelope: CommandEnvelope,
    mission_id: unleash_domain::MissionId,
    scope_hash: Sha256Digest,
    def_v1: Sha256Digest,
    def_v2: Sha256Digest,
}

fn seed_two_workflow_versions(store_config: StoreConfig, actor: ActorId) -> IpcWorkflowSeed {
    let mut workflow_v1 = Value::Null;
    let (fixture, create, _caller) =
        workflow_run::prepare(store_config, actor, AgentLevel::N, |wf, scope, project| {
            *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                "scope_id": project.to_string(),
                "scope_revision": 1
            });
            workflow_v1 = wf.clone();
        });
    let def_v1: Sha256Digest = fixture
        .store
        .read_snapshot(|db, _| {
            let hash: String = db.query_row(
                "SELECT content_hash FROM workflow_versions WHERE workflow_version_id = ?1",
                [workflow_run::PUBLISHED],
                |row| row.get(0),
            )?;
            Ok(hash.parse().unwrap())
        })
        .unwrap();
    let mut workflow_v2 = workflow_v1;
    workflow_v2
        .as_object_mut()
        .unwrap()
        .insert("version".to_owned(), json!(2));
    *workflow_v2
        .pointer_mut("/budget/max_step_activations")
        .unwrap() = json!(25);
    let bytes_v2 = canonicalize_to_vec(&workflow_v2).unwrap();
    let def_v2 = Sha256Digest::from_bytes(&bytes_v2);
    fixture.retain_object(
        &bytes_v2,
        "workflow_version",
        "fixture.prepared-workflow:v2",
        "content_hash",
    );
    fixture
        .store
        .register_workflow_version("fixture.prepared-workflow:v2", "published", def_v2)
        .unwrap();
    let scope_hash: Sha256Digest =
        serde_json::from_value(create.payload.get("scope_manifest_hash").unwrap().clone()).unwrap();
    let mission_id = fixture.mission;
    fixture.store.shutdown().unwrap();
    IpcWorkflowSeed {
        base_envelope: create,
        mission_id,
        scope_hash,
        def_v1,
        def_v2,
    }
}

fn build_create_run_cmd(
    seed: &IpcWorkflowSeed,
    cmd_num: u128,
    run_id: RunId,
    (version, digest): (u32, Sha256Digest),
    predecessor: Option<RunId>,
) -> CommandEnvelope {
    CommandEnvelope {
        request_id: RequestId::from_u128(cmd_num),
        command_id: CommandId::from_u128(cmd_num),
        command_type: "CreateRun".to_owned(),
        aggregate_id: run_id.as_uuid(),
        expected_revision: Revision::INITIAL,
        payload: serde_json::from_value(json!({
            "mission_id": seed.mission_id,
            "source": {
                "kind": "workflow_version",
                "id": "workflow.merge-only",
                "version": version,
                "digest": digest,
            },
            "purpose": "operational",
            "predecessor_run_id": predecessor,
            "selection_reason": "IPC F003-008 migration boundary test",
            "scope_ref": seed.scope_hash,
        }))
        .unwrap(),
        ..seed.base_envelope.clone()
    }
}

async fn query_run_ipc(
    client: &mut UnleashClient,
    project_id: Option<unleash_domain::ProjectId>,
    req_num: u128,
    run_id: RunId,
) -> Value {
    client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(req_num),
            query_type: "GetRun".to_owned(),
            project_id,
            payload: Map::from_iter([("run_id".to_owned(), json!(run_id))]),
        })
        .await
        .unwrap()
        .result
}

fn assert_remote_reason(err: ClientError, expected: ReasonCode) {
    assert!(
        matches!(err, ClientError::Remote(remote) if remote.reason_code == Some(expected)),
        "expected remote reason {expected:?}"
    );
}

async fn assert_successor_adopted_after_restart(
    daemon_config: DaemonConfig,
    seed: &IpcWorkflowSeed,
    initial_run: RunId,
    successor_run: RunId,
) {
    let DaemonStartOutcome::Started(restarted) = UnleashDaemon::start(daemon_config).await.unwrap()
    else {
        panic!("Le daemon local doit redémarrer");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        restarted.socket_path().to_owned(),
        ClientKind::Cli,
        "0.1.0",
    ))
    .await
    .unwrap();
    client
        .send_command(&build_create_run_cmd(
            seed,
            0x8805,
            successor_run,
            (2, seed.def_v2),
            Some(initial_run),
        ))
        .await
        .unwrap();
    let adopted = query_run_ipc(
        &mut client,
        seed.base_envelope.project_id,
        0x8806,
        successor_run,
    )
    .await;
    assert_eq!(
        adopted.get("workflow_version_id").and_then(Value::as_str),
        Some("fixture.prepared-workflow:v2")
    );
    let duplicate = client
        .send_command(&build_create_run_cmd(
            seed,
            0x8807,
            RunId::from_u128(0x5903),
            (2, seed.def_v2),
            Some(initial_run),
        ))
        .await
        .unwrap_err();
    assert_remote_reason(duplicate, ReasonCode::SuccessorExists);
    drop(client);
    restarted
        .shutdown_graceful("finish IPC F003-008 migration boundary")
        .await
        .unwrap();
}

async fn mark_run_succeeded(store_config: StoreConfig, run_id: RunId) {
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(store_config).unwrap();
        store
            .execute_in_writer_tx(unleash_store::WriteCriticality::Normal, move |tx, now| {
                tx.execute(
                    "UPDATE workflow_runs SET state = 'succeeded', ended_at_ms = ?1
                      WHERE run_id = ?2",
                    rusqlite::params![now.as_i64(), run_id.to_string()],
                )?;
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
    })
    .await
    .unwrap();
}

// T-F003-008 / AC-F003-008 / REQ-AGENT-008 — Via IPC, un run actif reste sur v1 malgré la
// publication de v2 et un successeur v2 n'est accepté qu'après transition terminale du prédécesseur.
#[tokio::test]
async fn t_f003_008_ipc_run_keeps_v1_after_v2_publication_and_adopts_v2_on_quiescent_successor() {
    let data = local_test_dir("f003-008-ipc-data").unwrap();
    let rendezvous = local_test_dir("f003-008-ipc-rdv").unwrap();
    std::fs::set_permissions(rendezvous.path(), PermissionsExt::from_mode(0o700)).unwrap();
    let store_config = local_store_config(data.path());
    let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
    let seed = tokio::task::spawn_blocking({
        let cfg = store_config.clone();
        move || seed_two_workflow_versions(cfg, actor)
    })
    .await
    .unwrap();

    let daemon_config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(daemon) =
        UnleashDaemon::start(daemon_config.clone()).await.unwrap()
    else {
        panic!("Le daemon local doit démarrer");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        daemon.socket_path().to_owned(),
        ClientKind::Cli,
        "0.1.0",
    ))
    .await
    .unwrap();

    let initial_run = workflow_run::RUN;
    client
        .send_command(&build_create_run_cmd(
            &seed,
            0x8801,
            initial_run,
            (1, seed.def_v1),
            None,
        ))
        .await
        .unwrap();
    let start_cmd = CommandEnvelope {
        request_id: RequestId::from_u128(0x8802),
        command_id: CommandId::from_u128(0x8802),
        command_type: "StartRun".to_owned(),
        aggregate_id: initial_run.as_uuid(),
        expected_revision: Revision::new(1),
        payload: Map::new(),
        ..seed.base_envelope.clone()
    };
    client.send_command(&start_cmd).await.unwrap();

    let successor_run = RunId::from_u128(0x5902);
    let err = client
        .send_command(&build_create_run_cmd(
            &seed,
            0x8803,
            successor_run,
            (2, seed.def_v2),
            Some(initial_run),
        ))
        .await
        .unwrap_err();
    assert_remote_reason(err, ReasonCode::PredecessorNotTerminal);
    let active = query_run_ipc(
        &mut client,
        seed.base_envelope.project_id,
        0x8804,
        initial_run,
    )
    .await;
    assert_eq!(
        active.get("workflow_version_id").and_then(Value::as_str),
        Some(workflow_run::PUBLISHED)
    );
    assert_eq!(active.get("state").and_then(Value::as_str), Some("running"));
    drop(client);
    daemon
        .shutdown_graceful("transition run v1 to terminal")
        .await
        .unwrap();
    drop(daemon);

    mark_run_succeeded(store_config, initial_run).await;
    assert_successor_adopted_after_restart(daemon_config, &seed, initial_run, successor_run).await;
}
