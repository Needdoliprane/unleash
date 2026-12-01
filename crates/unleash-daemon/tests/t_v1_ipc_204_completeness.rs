// SPDX-License-Identifier: Apache-2.0
// REQ-API-001 / REQ-CORE-004
//! Gate d'exhaustivité IPC v2 : vérifie sur un vrai `UnleashDaemon` et de vrais `UnleashClient`
//! connectés via socket Unix que les 204 opérations du catalogue `.claude/catalog/operations.json`
//! (`Hello`, `SubscribeEvents`, 91 requêtes, 111 commandes) sont réellement routées et actives
//! (`0` erreur `unsupported_operation_error`).

use std::collections::{BTreeSet, HashSet};
use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};
use unleash_client::{ClientConfig, ClientError, EventStreamReader, UnleashClient};
use unleash_daemon::auth::{required_command_capability, required_query_capability};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, Capability, DaemonConfig, DaemonStartOutcome,
    PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{ActorId, CommandId, ProjectId, RequestId, Revision, Sequence};
use unleash_platform::PeerCredentials;
use unleash_protocol::dto::GetClientCapabilitiesResponse;
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, HelloRequest, IpcError, ProtocolVersion, QueryEnvelope,
    ReasonCode, SubscribeEventsFrame, SubscribeEventsRequest, from_json_str_strict,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

const HARNESS_SERVICE_PRINCIPAL: &str = "harness:trusted-observer";
const UNSUPPORTED_MARKERS: [&str; 4] = [
    "Commande non supportée dans ce jalon",
    "Type de requête non supporté",
    "Type de requête inconnu ou non supporté",
    "Type de commande inconnu ou non supporté",
];

type GateResult<T> = Result<T, Box<dyn Error>>;

struct CompletenessAuthVerifier;

impl AuthVerifierPort for CompletenessAuthVerifier {
    fn authenticate_peer(
        &self,
        peer: PeerCredentials,
        hello: &HelloRequest,
    ) -> Result<AuthenticatedSession, IpcError> {
        if hello.client_kind == ClientKind::Worker
            && hello.capabilities.iter().any(|c| c == "harness:service")
        {
            let mut caps = HashSet::new();
            caps.insert(Capability::QueryDaemonDiagnostic);
            caps.insert(Capability::WorkerReport);
            let actor_id = ActorId::new(HARNESS_SERVICE_PRINCIPAL).map_err(|err| {
                IpcError::new(
                    ErrorCode::AuthenticationFailed,
                    None,
                    err.to_string(),
                    unleash_protocol::RetryClass::Never,
                )
            })?;
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: ClientKind::Worker,
                actor_ref: String::from(HARNESS_SERVICE_PRINCIPAL),
                actor_id,
                capabilities: caps,
                allowed_projects: None,
            });
        }
        PeerUidAuthVerifier.authenticate_peer(peer, hello)
    }
}

struct CatalogOps {
    all_names: BTreeSet<String>,
    queries: Vec<String>,
    commands: Vec<String>,
}

fn load_catalog_operations() -> GateResult<CatalogOps> {
    let catalog_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.claude/catalog/operations.json");
    let raw = std::fs::read_to_string(&catalog_path)?;
    let parsed: Value = serde_json::from_str(&raw)?;
    let ops = parsed
        .get("operations")
        .and_then(Value::as_array)
        .ok_or("tableau 'operations' absent dans operations.json")?;
    assert_eq!(
        ops.len(),
        204,
        "Le catalogue .claude/catalog/operations.json doit contenir exactement 204 opérations"
    );

    let mut all_names = BTreeSet::new();
    let mut handshakes = Vec::new();
    let mut streams = Vec::new();
    let mut queries = Vec::new();
    let mut commands = Vec::new();

    for entry in ops {
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .ok_or("champ 'name' manquant dans operations.json")?;
        let kind = entry
            .get("kind")
            .and_then(Value::as_str)
            .ok_or("champ 'kind' manquant dans operations.json")?;
        assert!(
            all_names.insert(name.to_owned()),
            "Opération dupliquée dans operations.json : {name}"
        );
        match kind {
            "handshake" => handshakes.push(name.to_owned()),
            "stream" => streams.push(name.to_owned()),
            "query" => queries.push(name.to_owned()),
            "command" => commands.push(name.to_owned()),
            other => return Err(format!("Kind inconnu dans operations.json : {other}").into()),
        }
    }

    assert_eq!(handshakes, vec![String::from("Hello")]);
    assert_eq!(streams, vec![String::from("SubscribeEvents")]);
    assert_eq!(queries.len(), 91, "Attendu exactement 91 queries");
    assert_eq!(commands.len(), 111, "Attendu exactement 111 commands");
    assert_eq!(all_names.len(), 204);

    Ok(CatalogOps {
        all_names,
        queries,
        commands,
    })
}

fn assert_routed_ipc_error(op_kind: &str, op_name: &str, err: &IpcError) {
    for forbidden in UNSUPPORTED_MARKERS {
        assert!(
            !err.message.contains(forbidden),
            "{op_kind} '{op_name}' a retourné une erreur de non-support ({forbidden}): {err:?}"
        );
    }
    assert!(
        !(err.code == ErrorCode::CapabilityDenied
            && err.reason_code == Some(ReasonCode::OperationNotAuthorized)),
        "{op_kind} '{op_name}' ne doit pas échouer sur OperationNotAuthorized avec la session dédiée: {err:?}"
    );
    assert_ne!(
        err.code,
        ErrorCode::ScopeDenied,
        "{op_kind} '{op_name}' ne doit pas échouer sur ScopeDenied sans restriction projet: {err:?}"
    );
}

fn build_command_envelope(
    client: &UnleashClient,
    seq: u128,
    command_type: &str,
    probe_project: ProjectId,
) -> CommandEnvelope {
    // `RequestBackup` lance un job d'arrière-plan s'il reçoit un payload vide sans `project_id` :
    // lui passer `probe_project` valide le routage vers `validate_request_backup_command`
    // sans démarrer de sauvegarde asynchrone pendant la sonde.
    // `StopDaemon` avec `aggregate_id != authority_generation` valide le routage vers
    // `prepare_stop_daemon` sans arrêter le daemon en cours de boucle.
    let project_id = (command_type == "RequestBackup").then_some(probe_project);
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x2040_0000 + seq),
        command_id: CommandId::from_u128(0x2040_0000 + seq),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id,
        aggregate_id: Uuid::from_u128(0x2040_0000 + seq),
        expected_revision: Revision::INITIAL,
        command_type: command_type.to_owned(),
        payload: Map::new(),
    }
}

async fn verify_queries_routed(
    admin: &mut UnleashClient,
    probe: &mut UnleashClient,
    queries: &[String],
) -> GateResult<usize> {
    let mut routed = 0usize;
    for (idx, query_name) in queries.iter().enumerate() {
        assert!(
            required_query_capability(query_name).is_some(),
            "Requête absente de auth::required_query_capability : {query_name}"
        );
        let req_id = RequestId::from_u128(0x1040_0000 + u128::try_from(idx)?);
        let env = QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: req_id,
            project_id: None,
            query_type: query_name.clone(),
            payload: Map::new(),
        };
        match admin.query(&env).await {
            Ok(resp) => {
                assert_eq!(resp.request_id, req_id);
            }
            Err(ClientError::Remote(ipc_err)) => {
                assert_routed_ipc_error("query", query_name, &ipc_err);
            }
            Err(other) => {
                return Err(format!(
                    "Erreur transport/protocole inattendue sur query '{query_name}': {other}"
                )
                .into());
            }
        }
        routed += 1;
    }

    let probe_diag = probe
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x1090_0001),
            project_id: None,
            query_type: String::from("GetDaemonStatus"),
            payload: Map::new(),
        })
        .await?;
    assert_eq!(probe_diag.request_id, RequestId::from_u128(0x1090_0001));

    let probe_private = probe
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x1090_0002),
            project_id: None,
            query_type: String::from("GetOverview"),
            payload: Map::new(),
        })
        .await;
    match probe_private {
        Err(ClientError::Remote(err)) => assert_eq!(err.code, ErrorCode::CapabilityDenied),
        other => {
            return Err(format!(
                "La session Probe devait être refusée sur GetOverview, obtenu : {other:?}"
            )
            .into());
        }
    }

    Ok(routed)
}

async fn verify_commands_routed(
    admin: &mut UnleashClient,
    worker: &mut UnleashClient,
    service: &mut UnleashClient,
    commands: &[String],
) -> GateResult<usize> {
    let probe_project = ProjectId::from_u128(0x2040_CAFE);
    let mut routed = 0usize;

    for (idx, cmd_name) in commands.iter().enumerate() {
        let cap = required_command_capability(cmd_name).ok_or_else(|| {
            format!("Commande absente de auth::required_command_capability : {cmd_name}")
        })?;
        let seq = u128::try_from(idx + 1)?;
        let client = match (cap, cmd_name.as_str()) {
            (Capability::WorkerReport, "RecordClaim") => &mut *worker,
            (Capability::WorkerReport, _) => &mut *service,
            _ => &mut *admin,
        };
        let env = build_command_envelope(client, seq, cmd_name, probe_project);
        match client.send_command(&env).await {
            Ok(receipt) => {
                assert_eq!(receipt.command_id, env.command_id);
            }
            Err(ClientError::Remote(ipc_err)) => {
                assert_routed_ipc_error("command", cmd_name, &ipc_err);
            }
            Err(other) => {
                return Err(format!(
                    "Erreur transport/protocole inattendue sur command '{cmd_name}': {other}"
                )
                .into());
            }
        }
        if cap == Capability::WorkerReport && cmd_name != "RecordClaim" {
            let worker_env = build_command_envelope(worker, 1_000 + seq, cmd_name, probe_project);
            match worker.send_command(&worker_env).await {
                Ok(receipt) => assert_eq!(receipt.command_id, worker_env.command_id),
                Err(ClientError::Remote(ipc_err)) => {
                    assert_routed_ipc_error("command(worker)", cmd_name, &ipc_err);
                }
                Err(other) => {
                    return Err(format!(
                        "Erreur transport inattendue sur '{cmd_name}' côté worker: {other}"
                    )
                    .into());
                }
            }
        }
        routed += 1;
    }

    // Garde d'isolation : admin refusé sur le canal worker, worker refusé sur les commandes admin.
    for worker_only in ["RecordClaim", "RecordObservation", "RecordJudgment"] {
        let env = build_command_envelope(admin, 9_000, worker_only, probe_project);
        match admin.send_command(&env).await {
            Err(ClientError::Remote(err)) => assert_eq!(err.code, ErrorCode::CapabilityDenied),
            other => {
                return Err(format!(
                    "Admin devait être refusé sur '{worker_only}', obtenu : {other:?}"
                )
                .into());
            }
        }
    }
    for admin_only in ["CreateProject", "StopDaemon"] {
        let env = build_command_envelope(worker, 9_100, admin_only, probe_project);
        match worker.send_command(&env).await {
            Err(ClientError::Remote(err)) => assert_eq!(err.code, ErrorCode::CapabilityDenied),
            other => {
                return Err(format!(
                    "Worker devait être refusé sur '{admin_only}', obtenu : {other:?}"
                )
                .into());
            }
        }
    }

    Ok(routed)
}

async fn verify_hello_stream_and_capabilities(
    admin_cfg: &ClientConfig,
    admin: &mut UnleashClient,
    worker: &UnleashClient,
    service: &UnleashClient,
    probe: &UnleashClient,
    expected_ops: &BTreeSet<String>,
) -> GateResult<()> {
    // 1. Hello handshake sur toutes les sessions
    assert_eq!(admin.hello().protocol_version, ProtocolVersion);
    assert_eq!(admin.hello().protocol_version.as_str(), "unleash.ipc.v2");
    assert!(admin.hello().max_frame_bytes > 0);
    assert!(admin.hello().suggested_segment_bytes > 0);
    assert_eq!(
        worker.hello().authority_generation,
        admin.hello().authority_generation
    );
    assert_eq!(
        service.hello().authority_generation,
        admin.hello().authority_generation
    );
    assert_eq!(
        probe.hello().authority_generation,
        admin.hello().authority_generation
    );

    // 2. SubscribeEvents flux réel
    let mut stream_reader = EventStreamReader::subscribe(
        admin_cfg,
        &SubscribeEventsRequest {
            stream_id: admin.hello().stream_id,
            after_sequence: Sequence::new(0),
            project_id: None,
            aggregate_id: None,
            batch_limit: 16,
        },
    )
    .await?;
    let first_frame = tokio::time::timeout(Duration::from_secs(5), stream_reader.next_frame())
        .await??
        .ok_or("Le flux SubscribeEvents s'est fermé avant la trame initiale")?;
    assert!(
        matches!(first_frame, SubscribeEventsFrame::Events { .. }),
        "Attendu une trame Events initiale sur SubscribeEvents, obtenu : {first_frame:?}"
    );
    drop(stream_reader);

    // 3. GetClientCapabilities renvoie exactement les 204 opérations du catalogue R7
    let caps_resp = admin
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x1000_0001),
            project_id: None,
            query_type: String::from("GetClientCapabilities"),
            payload: Map::new(),
        })
        .await?;
    let caps_json = serde_json::to_string(&caps_resp.result)?;
    let caps: GetClientCapabilitiesResponse = from_json_str_strict(&caps_json)?;
    assert_eq!(caps.protocol_version, "unleash.ipc.v2");
    assert_eq!(caps.catalog_revision, "R7");
    assert_eq!(caps.supported_operations.len(), 204);
    let advertised: BTreeSet<String> = caps
        .supported_operations
        .iter()
        .map(|op| op.as_str().to_owned())
        .collect();
    assert_eq!(
        &advertised, expected_ops,
        "GetClientCapabilities doit exposer exactement les 204 opérations de operations.json"
    );

    Ok(())
}

#[tokio::test]
async fn t_v1_ipc_204_completeness_gate_over_real_unix_socket() -> GateResult<()> {
    let catalog = load_catalog_operations()?;

    let data_dir = local_test_dir("ipc204-dat")?;
    let rdv_dir = local_test_dir("ipc204-rdv")?;
    std::fs::set_permissions(rdv_dir.path(), PermissionsExt::from_mode(0o700))?;

    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data_dir.path().to_path_buf()),
        rendezvous_dir: Some(rdv_dir.path().to_path_buf()),
        auth_verifier: Arc::new(CompletenessAuthVerifier),
        ..DaemonConfig::default()
    })
    .await?
    else {
        return Err("Le daemon doit démarrer en mode Started".into());
    };
    let socket_path = handle.socket_path().to_path_buf();

    let admin_cfg = ClientConfig::new(socket_path.clone(), ClientKind::Cli, "ipc-204-gate");
    let mut admin = UnleashClient::connect(admin_cfg.clone()).await?;
    let mut worker = UnleashClient::connect(ClientConfig::new(
        socket_path.clone(),
        ClientKind::Worker,
        "ipc-204-gate",
    ))
    .await?;
    let mut service = UnleashClient::connect(
        ClientConfig::new(socket_path.clone(), ClientKind::Worker, "ipc-204-gate")
            .with_capabilities(vec![String::from("harness:service")]),
    )
    .await?;
    let mut probe = UnleashClient::connect(ClientConfig::new(
        socket_path,
        ClientKind::Probe,
        "ipc-204-gate",
    ))
    .await?;

    verify_hello_stream_and_capabilities(
        &admin_cfg,
        &mut admin,
        &worker,
        &service,
        &probe,
        &catalog.all_names,
    )
    .await?;

    // 4. Exhaustivité des 91 queries et 111 commands sur le vrai socket Unix
    let routed_queries = verify_queries_routed(&mut admin, &mut probe, &catalog.queries).await?;
    let routed_commands =
        verify_commands_routed(&mut admin, &mut worker, &mut service, &catalog.commands).await?;

    assert_eq!(routed_queries, 91);
    assert_eq!(routed_commands, 111);
    assert_eq!(1 + 1 + routed_queries + routed_commands, 204);

    drop(probe);
    drop(service);
    drop(worker);
    drop(admin);
    handle
        .shutdown_graceful("ipc 204 completeness done")
        .await?;
    Ok(())
}
