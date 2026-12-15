// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration IPC sur vrai socket Unix pour les 55 opérations Wave 3B-D :
//! - 39 opérations `skills_reports` (rôles/skills, évaluations, bindings, claims/observations/judgments,
//!   connaissance/découverte/index, rapports/exports rédigés, publication Git)
//! - 16 opérations `connectors` (comptes, connexions, ressources, snapshots, affectations, veilles,
//!   révocation et cascade `access_revoked`).

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing,
    clippy::similar_names,
    reason = "Suite de tests d'intégration IPC exerçant 55 opérations réelles sur socket Unix"
)]

#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod workflow_run;

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use secrecy::SecretString;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::Command;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_connectors::{EndpointSecurityPolicy, HttpTimeouts, McpAccountProbeConfig};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, Capability, ConnectorOAuthClientConfig,
    ConnectorRuntimeConfig, DaemonConfig, DaemonHandle, DaemonStartOutcome,
    NotionConnectorEndpointConfig, PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActionId, ActorId, AgentLevel, CommandId, DiscoveryReceiptId, EvidenceId, ProjectId,
    RegistryVersionId, RequestId, Revision, RunId, SecretRef, Sha256Digest,
};
use unleash_platform::{KeyringPort, LocalSecureKeyring, PeerCredentials, effective_uid};
use unleash_protocol::dto::{
    AccountConnectionProjection, AccountConnectionState, BrowseResourcesResponse,
    CompareReportsResponse, ConnectorAccountProjection, ConnectorAccountState,
    ConnectorProviderKind, ConnectorResourceProjection, EvaluationReportProjection,
    GetIntegrationResponse, ListConnectorAccountsResponse, ListReportsResponse,
    ListVersionUsagesResponse, PreviewResourceResponse, ReadEvidenceResponse,
    RegistryDraftProjection, RegistrySearchResponse, RegistryVersionProjection,
    ReportSnapshotProjection, RoleBindingProjection, SearchKnowledgeResponse,
    SearchResourcesResponse, VersionDiffResponse,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, GitObjectId, HelloRequest, IpcError,
    ProtocolVersion, QueryEnvelope, ReasonCode, ReceiptState, canonicalize_to_vec,
};
use unleash_store::{
    PrepareObjectRequest, PublishObjectReferenceRequest, StoreConfig, UnleashStore,
    WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;
use workflow_run::RUN;

const HARNESS_SERVICE_PRINCIPAL: &str = "harness:trusted-observer";

/// Vérificateur IPC de test :
/// - `"scope:a"` : client humain restreint à `allowed_project` (`allowed_projects = Some({allowed_project})`).
/// - `"harness:service"` + `ClientKind::Worker` : principal `harness:trusted-observer` (enregistré `'service'` en base).
/// - défaut : `PeerUidAuthVerifier`.
struct TestAuthVerifier {
    allowed_project: ProjectId,
}

impl AuthVerifierPort for TestAuthVerifier {
    fn authenticate_peer(
        &self,
        peer: PeerCredentials,
        hello: &HelloRequest,
    ) -> Result<AuthenticatedSession, IpcError> {
        if hello.capabilities.iter().any(|c| c == "scope:a") {
            let mut caps = HashSet::new();
            caps.insert(Capability::QueryState);
            caps.insert(Capability::ManageProjects);
            caps.insert(Capability::ManageMissions);
            let mut allowed = HashSet::new();
            allowed.insert(self.allowed_project);
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: hello.client_kind,
                actor_ref: format!("scoped:uid:{}", peer.uid),
                actor_id: ActorId::new(format!("scoped:uid:{}", peer.uid)).unwrap(),
                capabilities: caps,
                allowed_projects: Some(allowed),
            });
        }
        if hello.capabilities.iter().any(|c| c == "scope:other") {
            let mut caps = HashSet::new();
            caps.insert(Capability::QueryState);
            caps.insert(Capability::ManageProjects);
            caps.insert(Capability::ManageMissions);
            let mut allowed = HashSet::new();
            allowed.insert(ProjectId::from_u128(0xBAD1));
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: hello.client_kind,
                actor_ref: format!("scoped-other:uid:{}", peer.uid),
                actor_id: ActorId::new(format!("scoped-other:uid:{}", peer.uid)).unwrap(),
                capabilities: caps,
                allowed_projects: Some(allowed),
            });
        }
        if hello.client_kind == ClientKind::Worker
            && hello.capabilities.iter().any(|c| c == "harness:service")
        {
            let mut caps = HashSet::new();
            caps.insert(Capability::QueryDaemonDiagnostic);
            caps.insert(Capability::WorkerReport);
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: ClientKind::Worker,
                actor_ref: String::from(HARNESS_SERVICE_PRINCIPAL),
                actor_id: ActorId::new(HARNESS_SERVICE_PRINCIPAL).unwrap(),
                capabilities: caps,
                allowed_projects: None,
            });
        }
        if let Some(agent_cap) = hello
            .capabilities
            .iter()
            .find(|c| c.starts_with("worker:agent:"))
            && hello.client_kind == ClientKind::Worker
        {
            let mut caps = HashSet::new();
            caps.insert(Capability::WorkerReport);
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: ClientKind::Worker,
                actor_ref: agent_cap.clone(),
                actor_id: ActorId::new(agent_cap).unwrap(),
                capabilities: caps,
                allowed_projects: None,
            });
        }
        PeerUidAuthVerifier.authenticate_peer(peer, hello)
    }
}

struct TestConnectorHttpDouble {
    base_url: String,
    task: tokio::task::JoinHandle<()>,
}

impl TestConnectorHttpDouble {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base_url = format!("http://127.0.0.1:{port}");
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0_u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let target = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let path = target.split('?').next().unwrap_or(target);
                    let (status, body) = match path {
                        "/notion/v1/users/me" => (
                            "200 OK",
                            json!({
                                "object": "user",
                                "id": "bot-3bd-notion",
                                "type": "bot",
                                "bot": { "workspace_id": "ws-1", "workspace_name": "WS 3BD" },
                                "scopes": ["read_content"]
                            }),
                        ),
                        "/mcp/probe" => (
                            "200 OK",
                            json!({
                                "issuer": "https://mcp.example.local",
                                "subject_type": "service",
                                "subject_id": "mcp-d7-svc",
                                "tenant_or_workspace_id": "ws-d7",
                                "scopes": ["read:metadata", "read:content"]
                            }),
                        ),
                        _ => ("404 Not Found", json!({"error": "not_found"})),
                    };
                    let payload = serde_json::to_vec(&body).unwrap();
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.write_all(&payload).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { base_url, task }
    }

    fn google_test_client(&self) -> ConnectorOAuthClientConfig {
        ConnectorOAuthClientConfig {
            client_id: "test-3bd-google-client".to_owned(),
            public_client_credential: None,
            authorization_endpoint: format!("{}/google/oauth2/v2/auth", self.base_url),
            token_endpoint: format!("{}/google/token", self.base_url),
            jwks_endpoint: Some(format!("{}/jwks", self.base_url)),
            static_jwks: None,
            userinfo_endpoint: Some(format!("{}/google/userinfo", self.base_url)),
            api_base_url: format!("{}/drive/v3", self.base_url),
            expected_issuer: None,
            security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
            timeouts: HttpTimeouts::default(),
        }
    }
}

impl Drop for TestConnectorHttpDouble {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct TestBench {
    data: TempDir,
    _rdv: TempDir,
    config: DaemonConfig,
}

impl TestBench {
    fn new(prefix: &str, allowed_project: ProjectId) -> Self {
        let data = local_test_dir(&format!("{prefix}-dat")).unwrap();
        let rdv = local_test_dir(&format!("{prefix}-rdv")).unwrap();
        std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let config = DaemonConfig {
            data_root: Some(data.path().to_path_buf()),
            rendezvous_dir: Some(rdv.path().to_path_buf()),
            auth_verifier: Arc::new(TestAuthVerifier { allowed_project }),
            ..DaemonConfig::default()
        };
        Self {
            data,
            _rdv: rdv,
            config,
        }
    }

    fn store_config(&self) -> StoreConfig {
        let mut cfg = StoreConfig::new(self.data.path());
        cfg.owner_uid = effective_uid();
        cfg
    }

    async fn start(&self) -> DaemonHandle {
        let DaemonStartOutcome::Started(handle) =
            UnleashDaemon::start(self.config.clone()).await.unwrap()
        else {
            panic!("daemon attendu démarré");
        };
        handle
    }

    async fn connect(&self, handle: &DaemonHandle, kind: ClientKind) -> UnleashClient {
        UnleashClient::connect(ClientConfig::new(
            handle.socket_path().to_path_buf(),
            kind,
            "t_v1_ipc_3b_d",
        ))
        .await
        .unwrap()
    }

    async fn connect_caps(
        &self,
        handle: &DaemonHandle,
        kind: ClientKind,
        caps: Vec<&str>,
    ) -> UnleashClient {
        UnleashClient::connect(
            ClientConfig::new(handle.socket_path().to_path_buf(), kind, "t_v1_ipc_3b_d")
                .with_capabilities(caps.into_iter().map(str::to_owned).collect()),
        )
        .await
        .unwrap()
    }
}

fn cmd_env(
    client: &UnleashClient,
    id: u128,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id,
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload: serde_json::from_value(payload).unwrap(),
    }
}

fn query_env(
    id: u128,
    project_id: Option<ProjectId>,
    query_type: &str,
    payload: Value,
) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        project_id,
        query_type: query_type.to_owned(),
        payload: serde_json::from_value(payload).unwrap(),
    }
}

fn assert_ipc_error(res: Result<CommandReceipt, ClientError>, expected: ErrorCode) -> IpcError {
    match res.unwrap_err() {
        ClientError::Remote(err) => {
            assert_eq!(err.code, expected, "code IPC inattendu : {err:?}");
            err
        }
        other => panic!("attendu ClientError::Remote({expected:?}), reçu {other:?}"),
    }
}

fn assert_query_ipc_error(
    res: Result<unleash_protocol::QueryResponse, ClientError>,
    expected: ErrorCode,
) -> IpcError {
    match res.unwrap_err() {
        ClientError::Remote(err) => {
            assert_eq!(err.code, expected, "code IPC requête inattendu : {err:?}");
            err
        }
        other => panic!("attendu ClientError::Remote({expected:?}), reçu {other:?}"),
    }
}

fn stage_cas_object(
    store: &UnleashStore,
    bytes: &[u8],
    media_type: &str,
    owner_kind: &str,
    owner_id: &str,
) -> Sha256Digest {
    let hash = Sha256Digest::from_bytes(bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: u64::try_from(bytes.len()).unwrap(),
            media_type: media_type.to_owned(),
            owner_kind: owner_kind.to_owned(),
            owner_id: owner_id.to_owned(),
        })
        .unwrap();
    if !handle.already_live && handle.is_physical_writer {
        store.write_prepared_object_bytes(&handle, bytes).unwrap();
    }
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id,
            object_hash: hash,
            object_generation: handle.object_generation,
            owner_kind: owner_kind.to_owned(),
            owner_id: owner_id.to_owned(),
            source_field: String::from("test_fixture"),
        })
        .unwrap();
    hash
}

fn seed_discovery_receipt(
    store: &UnleashStore,
    disc_id: DiscoveryReceiptId,
    project_id: ProjectId,
    auth_gen: unleash_domain::AuthorityGeneration,
) {
    let query_id = Uuid::new_v4();
    let intent_id = Uuid::new_v4();
    let i_rcpt_id = Uuid::new_v4();
    let rcpt_id = Uuid::new_v4();
    let q_rcpt_id = Uuid::new_v4();
    let i_cmd_id = Uuid::new_v4();
    let d_cmd_id = Uuid::new_v4();
    let q_cmd_id = Uuid::new_v4();
    let bytes = canonicalize_to_vec(&json!({
        "schema_version": "unleash.discovery.v1",
        "receipt_id": disc_id,
        "decision": "proceed",
        "freshness": "valid",
        "validation_basis": {"scope_ref": project_id}
    }))
    .unwrap();
    let content_hash = stage_cas_object(
        store,
        &bytes,
        "application/json",
        "discovery_receipt",
        &disc_id.to_string(),
    );
    let _ = store.register_principal("uid:fixture", "user", "uid:fixture");
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let actor = format!("uid:{}", effective_uid());
            let _ = tx.execute(
                "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                 VALUES(?1, 'user', ?1, 'active', ?2)",
                rusqlite::params![actor, now.as_i64()],
            );
            for (rid, cid) in [
                (i_rcpt_id, i_cmd_id),
                (q_rcpt_id, q_cmd_id),
                (rcpt_id, d_cmd_id),
            ] {
                tx.execute(
                    "INSERT INTO command_receipts(
                        actor_id, command_id, authority_generation, receipt_id, request_id,
                        command_type, command_digest, aggregate_id, state, response_state,
                        response_json, response_retained_until_ms, committed_at_ms
                     ) VALUES(?1, ?2, ?3, ?4, ?2, 'RecordDiscoveryDecision', ?5, ?2, 'completed', 'full', '{}', ?6, ?7)",
                    rusqlite::params![
                        actor,
                        cid.to_string(),
                        auth_gen.to_string(),
                        rid.to_string(),
                        content_hash.as_prefixed_str(),
                        now.as_i64() + 86_400_000,
                        now.as_i64(),
                    ],
                )?;
            }
            tx.execute(
                "INSERT INTO work_intents(
                    intent_id, project_id, mission_id, category, objective,
                    constraints_json, owner_principal_id, authority_generation,
                    command_receipt_id, revision, created_at_ms
                 ) VALUES(?1, ?2, NULL, 'technical_resource', 'discovery', '[]', ?3, ?4, ?5, 1, ?6)",
                rusqlite::params![
                    intent_id.to_string(),
                    project_id.to_string(),
                    actor,
                    auth_gen.to_string(),
                    i_rcpt_id.to_string(),
                    now.as_i64(),
                ],
            )?;
            tx.execute(
                "INSERT INTO discovery_queries(
                    query_id, project_id, project_revision, intent_id, intent_revision,
                    mission_id, mission_revision, command_id, owner_principal_id,
                    authority_generation, command_receipt_id, request_json, page_json,
                    coverage_ref, catalog_revision, observed_at_ms
                 ) VALUES(?1, ?2, 1, ?3, 1, NULL, NULL, ?4, ?5, ?6, ?7, '{}', '{}', 'local', 1, ?8)",
                rusqlite::params![
                    query_id.to_string(),
                    project_id.to_string(),
                    intent_id.to_string(),
                    q_cmd_id.to_string(),
                    actor,
                    auth_gen.to_string(),
                    q_rcpt_id.to_string(),
                    now.as_i64(),
                ],
            )?;
            tx.execute(
                "INSERT INTO discovery_query_access_observations(query_id, actor_suspensions_json)
                 VALUES(?1, '[]')",
                [query_id.to_string()],
            )?;
            tx.execute(
                "INSERT INTO discovery_receipts(discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
                 VALUES(?1, ?2, 'proceed', ?3, ?4)",
                rusqlite::params![
                    disc_id.to_string(),
                    auth_gen.to_string(),
                    content_hash.as_prefixed_str(),
                    now.as_i64(),
                ],
            )?;
            tx.execute(
                "INSERT INTO discovery_receipt_details(
                    discovery_receipt_id, decision_id, command_receipt_id, project_id,
                    query_id, owner_principal_id, object_generation, valid_until_ms
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)",
                rusqlite::params![
                    disc_id.to_string(),
                    Uuid::new_v4().to_string(),
                    rcpt_id.to_string(),
                    project_id.to_string(),
                    query_id.to_string(),
                    actor,
                    now.as_i64() + 86_400_000,
                ],
            )?;
            Ok(())
        })
        .unwrap();
}

// ============================================================================
// TEST 1 : Studio Rôles & Skills + Évaluations + Diff + Usages (22 opérations)
// ============================================================================

#[tokio::test]
async fn t_3b_d_01_studio_roles_skills_evals_diff_usages_and_replay() {
    let proj_a = ProjectId::from_u128(0xA001);
    let proj_b = ProjectId::from_u128(0xB002);
    let bench = TestBench::new("w3bd-studio", proj_a);
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    let scoped_a = bench
        .connect_caps(&handle, ClientKind::Cli, vec!["scope:a"])
        .await;

    // Création projets A & B
    for (idx, (pid, name)) in [(proj_a, "Proj A"), (proj_b, "Proj B")]
        .into_iter()
        .enumerate()
    {
        let env = cmd_env(
            &cli,
            0x100 + u128::try_from(idx).unwrap(),
            Some(pid),
            pid.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({"name": name, "weight": 1}),
        );
        assert_eq!(
            cli.send_command(&env).await.unwrap().state,
            ReceiptState::Completed
        );
    }

    let disc_id = DiscoveryReceiptId::from_u128(0xD001);
    let auth_gen = cli.hello().authority_generation;
    drop(scoped_a);
    drop(cli);
    handle
        .shutdown_graceful("amorçage discovery studio")
        .await
        .unwrap();
    {
        let cfg = bench.store_config();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            seed_discovery_receipt(&store, disc_id, proj_a, auth_gen);
            let disc_b = DiscoveryReceiptId::from_u128(0xD002);
            seed_discovery_receipt(&store, disc_b, proj_b, auth_gen);
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    let mut scoped_a = bench
        .connect_caps(&handle, ClientKind::Cli, vec!["scope:a"])
        .await;

    // Rejet champ inconnu sur DTO fermé
    let bad_draft = cmd_env(
        &cli,
        0x110,
        Some(proj_a),
        Uuid::from_u128(0x1101),
        Revision::INITIAL,
        "CreateSkillDraft",
        json!({"skill_id": "skill.a", "content": "init", "rogue_field": 123}),
    );
    let err = assert_ipc_error(
        cli.send_command(&bad_draft).await,
        ErrorCode::InvalidArgument,
    );
    assert!(!err.message.contains("123"));

    // --- Cycle complet Skill v1 & v2 ---
    let skill_draft_id = Uuid::from_u128(0x1110);
    let create_skill = cmd_env(
        &cli,
        0x111,
        Some(proj_a),
        skill_draft_id,
        Revision::INITIAL,
        "CreateSkillDraft",
        json!({
            "skill_id": "skill.reconcile",
            "scope_kind": "project",
            "content": "Étape 1 : analyser",
            "contract_ref": "contract.v1",
            "discovery_receipt_id": disc_id
        }),
    );
    let r_cs = cli.send_command(&create_skill).await.unwrap();
    assert_eq!(r_cs.state, ReceiptState::Completed);

    // SaveSkillDraft
    let save_skill = cmd_env(
        &cli,
        0x112,
        Some(proj_a),
        skill_draft_id,
        r_cs.new_revision,
        "SaveSkillDraft",
        json!({
            "skill_id": "skill.reconcile",
            "content": "Étape 1 : analyser puis vérifier",
            "reason": "ajout étape vérification"
        }),
    );
    let r_ss = cli.send_command(&save_skill).await.unwrap();
    assert_eq!(r_ss.new_revision, Revision::new(2));

    // GetSkillDraft (scope ok sur proj_a, refusé sur scoped_a si demandé sur autre contexte)
    let gd_skill_q = query_env(
        0x113,
        Some(proj_a),
        "GetSkillDraft",
        json!({"draft_id": skill_draft_id.to_string()}),
    );
    let skill_draft_proj: RegistryDraftProjection =
        serde_json::from_value(scoped_a.query(&gd_skill_q).await.unwrap().result).unwrap();
    assert_eq!(skill_draft_proj.entry_id, "skill.reconcile");
    assert_eq!(skill_draft_proj.revision, 2);

    // ValidateSkill + replay idempotent
    let val_skill = cmd_env(
        &cli,
        0x114,
        Some(proj_a),
        skill_draft_id,
        r_ss.new_revision,
        "ValidateSkill",
        json!({"draft_id": skill_draft_id.to_string()}),
    );
    let r_vs = cli.send_command(&val_skill).await.unwrap();
    let mut val_skill_replay = val_skill.clone();
    val_skill_replay.request_id = RequestId::from_u128(0x1141);
    assert_eq!(cli.send_command(&val_skill_replay).await.unwrap(), r_vs);

    // GetEvaluationReport
    let eval_id = r_vs
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap()
        .to_owned();
    let eval_proj: EvaluationReportProjection = serde_json::from_value(
        cli.query(&query_env(
            0x115,
            Some(proj_a),
            "GetEvaluationReport",
            json!({"evaluation_report_id": eval_id}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(eval_proj.result, "passed");

    // RequestSkillEvaluation sur brouillon
    let req_eval = cmd_env(
        &cli,
        0x116,
        Some(proj_a),
        skill_draft_id,
        r_ss.new_revision,
        "RequestSkillEvaluation",
        json!({
            "draft_id": skill_draft_id.to_string(),
            "content_digest": skill_draft_proj.content_hash,
            "corpus_ref": "corpus:smoke-v1",
            "seed": 42,
            "mode": "replay"
        }),
    );
    let r_ev = cli.send_command(&req_eval).await.unwrap();
    assert_eq!(r_ev.state, ReceiptState::Completed);

    // PublishSkillVersion v1 + replay idempotent + conflit divergent
    let pub_skill_v1 = cmd_env(
        &cli,
        0x117,
        Some(proj_a),
        skill_draft_id,
        r_ss.new_revision,
        "PublishSkillVersion",
        json!({
            "draft_id": skill_draft_id.to_string(),
            "evaluation_report_id": eval_id,
            "discovery_receipt_id": disc_id,
            "reason": "publication skill v1"
        }),
    );
    let r_ps1 = cli.send_command(&pub_skill_v1).await.unwrap();
    let mut pub_skill_replay = pub_skill_v1.clone();
    pub_skill_replay.request_id = RequestId::from_u128(0x1171);
    assert_eq!(cli.send_command(&pub_skill_replay).await.unwrap(), r_ps1);

    let mut pub_skill_conflict = pub_skill_v1.clone();
    pub_skill_conflict
        .payload
        .insert(String::from("reason"), json!("tampered"));
    assert_ipc_error(
        cli.send_command(&pub_skill_conflict).await,
        ErrorCode::IdempotencyConflict,
    );

    let skill_v1_uuid = RegistryVersionId::from_uuid(r_ps1.aggregate_id);
    let skill_v1_str = r_ps1
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("registry-version:")
        .unwrap()
        .to_owned();

    // GetSkillVersion par UUID et par (skill_id, version)
    let sv1: RegistryVersionProjection = serde_json::from_value(
        cli.query(&query_env(
            0x118,
            Some(proj_a),
            "GetSkillVersion",
            json!({"registry_version_id": skill_v1_uuid}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(sv1.version, 1);

    // Sauvegarde + validation + publication Skill v2 pour tester GetVersionDiff
    let save_skill_2 = cmd_env(
        &cli,
        0x119,
        Some(proj_a),
        skill_draft_id,
        r_ss.new_revision,
        "SaveSkillDraft",
        json!({"content": "Étape 1 & 2 : v2 enrichie"}),
    );
    let r_ss2 = cli.send_command(&save_skill_2).await.unwrap();
    let val_skill_2 = cmd_env(
        &cli,
        0x11A,
        Some(proj_a),
        skill_draft_id,
        r_ss2.new_revision,
        "ValidateSkill",
        json!({"draft_id": skill_draft_id.to_string()}),
    );
    let r_vs2 = cli.send_command(&val_skill_2).await.unwrap();
    let pub_skill_v2 = cmd_env(
        &cli,
        0x11B,
        Some(proj_a),
        skill_draft_id,
        r_ss2.new_revision,
        "PublishSkillVersion",
        json!({
            "draft_id": skill_draft_id.to_string(),
            "evaluation_report_id": r_vs2.result_ref.as_deref().unwrap().strip_prefix("evaluation-report:").unwrap(),
            "discovery_receipt_id": disc_id
        }),
    );
    let r_ps2 = cli.send_command(&pub_skill_v2).await.unwrap();
    let skill_v2_str = r_ps2
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("registry-version:")
        .unwrap()
        .to_owned();

    // DeprecateSkillVersion v1 + RevokeSkillVersion v2
    let dep_skill = cmd_env(
        &cli,
        0x11C,
        Some(proj_a),
        skill_v1_uuid.as_uuid(),
        Revision::new(1),
        "DeprecateSkillVersion",
        json!({"registry_version_id": skill_v1_uuid, "reason": "remplacé par v2"}),
    );
    assert_eq!(
        cli.send_command(&dep_skill).await.unwrap().state,
        ReceiptState::Completed
    );

    let skill_v2_uuid = RegistryVersionId::from_uuid(r_ps2.aggregate_id);
    let rev_skill = cmd_env(
        &cli,
        0x11D,
        Some(proj_a),
        skill_v2_uuid.as_uuid(),
        Revision::new(1),
        "RevokeSkillVersion",
        json!({"artifact_id": "skill.reconcile", "version": "2", "reason": "test révocation"}),
    );
    assert_eq!(
        cli.send_command(&rev_skill).await.unwrap().state,
        ReceiptState::Completed
    );

    // SearchSkills
    let search_sk: RegistrySearchResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x11E,
                Some(proj_a),
                "SearchSkills",
                json!({"query": "reconcile"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert!(search_sk.items.len() >= 2);
    // BUG-M58-05 : SearchSkills doit exposer la révision réelle de l'agrégat `registry_version`
    // (2 après DeprecateSkillVersion sur v1), jamais `version` (1), afin qu'un client puisse
    // enchaîner `DeprecateSkillVersion` -> `RevokeSkillVersion` sans RevisionConflict.
    let v1_item = search_sk
        .items
        .iter()
        .find(|item| item.id == "skill.reconcile" && item.version == 1)
        .expect("skill.reconcile v1 absent de SearchSkills");
    assert_eq!(v1_item.status, "deprecated");
    assert_eq!(
        v1_item.revision, 2,
        "SearchSkills doit retourner la révision courante 2 après dépréciation de v1"
    );

    // --- Cycle complet Rôle (avec dépendance sur skill v1 dépréciée) ---
    let role_draft_id = Uuid::from_u128(0x1210);
    let create_role = cmd_env(
        &cli,
        0x121,
        Some(proj_a),
        role_draft_id,
        Revision::INITIAL,
        "CreateRoleDraft",
        json!({
            "role_id": "role.reviewer",
            "scope_kind": "project",
            "skills": [skill_v1_str],
            "content": "Rôle de revue initial",
            "discovery_receipt_id": disc_id
        }),
    );
    let r_cr = cli.send_command(&create_role).await.unwrap();

    let mut role_document: Value =
        serde_json::from_str(include_str!("../../../.claude/examples/role.json")).unwrap();
    role_document["role_id"] = json!("role.reviewer");
    role_document["scope"] = json!({"kind": "project", "owner_id": proj_a});
    let save_role = cmd_env(
        &cli,
        0x122,
        Some(proj_a),
        role_draft_id,
        r_cr.new_revision,
        "SaveRoleDraft",
        json!({"role_id": "role.reviewer", "content": role_document.to_string()}),
    );
    let r_sr = cli.send_command(&save_role).await.unwrap();

    let gd_role: RegistryDraftProjection = serde_json::from_value(
        cli.query(&query_env(
            0x123,
            Some(proj_a),
            "GetRoleDraft",
            json!({"draft_id": role_draft_id.to_string()}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(gd_role.entry_id, "role.reviewer");

    // ScopeDenied sur brouillon de proj_a demandé sous proj_b / ou inversement
    assert_query_ipc_error(
        scoped_a
            .query(&query_env(
                0x1231,
                Some(proj_b),
                "GetRoleDraft",
                json!({"draft_id": role_draft_id.to_string()}),
            ))
            .await,
        ErrorCode::ScopeDenied,
    );

    let val_role = cmd_env(
        &cli,
        0x124,
        Some(proj_a),
        role_draft_id,
        r_sr.new_revision,
        "ValidateRole",
        json!({"draft_id": role_draft_id.to_string()}),
    );
    let r_vr = cli.send_command(&val_role).await.unwrap();

    let pub_role = cmd_env(
        &cli,
        0x125,
        Some(proj_a),
        role_draft_id,
        r_sr.new_revision,
        "PublishRoleVersion",
        json!({
            "draft_id": role_draft_id.to_string(),
            "evaluation_report_id": r_vr.result_ref.as_deref().unwrap().strip_prefix("evaluation-report:").unwrap(),
            "discovery_receipt_id": disc_id
        }),
    );
    let r_pr = cli.send_command(&pub_role).await.unwrap();
    let role_uuid = RegistryVersionId::from_uuid(r_pr.aggregate_id);
    let role_str = r_pr
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("registry-version:")
        .unwrap()
        .to_owned();

    let gv_role = scoped_a
        .query(&query_env(
            0x126,
            Some(proj_a),
            "GetRoleVersion",
            json!({"registry_version_id": role_uuid}),
        ))
        .await
        .unwrap()
        .result;
    assert_eq!(
        gv_role.get("model_policy"),
        role_document.get("model_policy")
    );
    assert!(
        gv_role.get("instructions_markdown").is_none(),
        "read the pinned policy without exporting the role"
    );
    assert_query_ipc_error(
        scoped_a
            .query(&query_env(
                0x1261,
                Some(proj_b),
                "GetRoleVersion",
                json!({"registry_version_id": role_uuid}),
            ))
            .await,
        ErrorCode::ScopeDenied,
    );
    let gv_role: RegistryVersionProjection = serde_json::from_value(gv_role).unwrap();
    assert_eq!(gv_role.version_id, role_uuid);

    // SearchRoles + DeprecateRoleVersion + RevokeRoleVersion
    let search_rl: RegistrySearchResponse = serde_json::from_value(
        cli.query(&query_env(
            0x127,
            Some(proj_a),
            "SearchRoles",
            json!({"query": "reviewer"}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert!(!search_rl.items.is_empty());

    let dep_role = cmd_env(
        &cli,
        0x128,
        Some(proj_a),
        role_uuid.as_uuid(),
        Revision::new(1),
        "DeprecateRoleVersion",
        json!({"registry_version_id": role_uuid, "reason": "dépréciation test"}),
    );
    assert_eq!(
        cli.send_command(&dep_role).await.unwrap().state,
        ReceiptState::Completed
    );

    let rev_role = cmd_env(
        &cli,
        0x129,
        Some(proj_a),
        role_uuid.as_uuid(),
        Revision::new(2),
        "RevokeRoleVersion",
        json!({"registry_version_id": role_uuid, "reason": "révocation test"}),
    );
    assert_eq!(
        cli.send_command(&rev_role).await.unwrap().state,
        ReceiptState::Completed
    );

    // GetVersionDiff : rejet alias `:latest`, accepte deux refs exactes
    assert_query_ipc_error(
        cli.query(&query_env(
            0x130,
            Some(proj_a),
            "GetVersionDiff",
            json!({"kind": "skill", "left_ref": skill_v1_str, "right_ref": "skill.reconcile@latest"}),
        ))
        .await,
        ErrorCode::InvalidArgument,
    );
    let diff: VersionDiffResponse = serde_json::from_value(
        cli.query(&query_env(
            0x131,
            Some(proj_a),
            "GetVersionDiff",
            json!({"kind": "skill", "left_ref": skill_v1_str, "right_ref": skill_v2_str}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert!(!diff.entries.is_empty());
    assert!(!diff.lines.is_empty());

    // ListVersionUsages (rôle non utilisé -> 0 items au départ ; avec mission_assignment en base -> 1 item)
    drop(scoped_a);
    drop(cli);
    handle
        .shutdown_graceful("amorçage usage role")
        .await
        .unwrap();
    {
        let cfg = bench.store_config();
        let role_ref = role_str.clone();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            let owner = format!("uid:{}", effective_uid());
            let _ = store.register_principal(&owner, "user", &owner);
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _now| {
                    let m_id = Uuid::from_u128(0x1320).to_string();
                    let a_id = Uuid::from_u128(0x1321).to_string();
                    tx.execute(
                        "INSERT INTO agents(agent_id, level, organization_parent_id, created_by_agent_id, project_id, state, revision)
                         VALUES(?1, 'N', NULL, NULL, ?2, 'active', 1)",
                        rusqlite::params![a_id, proj_a.to_string()],
                    )?;
                    tx.execute(
                        "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id, completion_policy, leader_agent_id, state, revision)
                         VALUES(?1, NULL, ?2, 'user', ?3, 'human', ?4, 'active', 1)",
                        rusqlite::params![m_id, proj_a.to_string(), owner, a_id],
                    )?;
                    tx.execute(
                        "INSERT INTO mission_assignments(assignment_id, mission_id, agent_id, role_version_id, scope_id, scope_revision, assignment_epoch, state, revision)
                         VALUES('assign-1', ?1, ?2, ?3, 'default', 1, 1, 'active', 1)",
                        rusqlite::params![m_id, a_id, role_ref],
                    )?;
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    let mut scoped_a = bench
        .connect_caps(&handle, ClientKind::Cli, vec!["scope:a"])
        .await;
    let usages: ListVersionUsagesResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x132,
                Some(proj_a),
                "ListVersionUsages",
                json!({"kind": "role", "version_id": role_uuid.to_string()}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(usages.items.len(), 1);
    assert_eq!(usages.items[0].consumer_kind, "mission");

    // Contrôle négatif ScopeDenied pour scoped_a sur role appartenant à proj_b
    let role_b_draft = Uuid::from_u128(0xB210);
    let create_role_b = cmd_env(
        &cli,
        0x133,
        Some(proj_b),
        role_b_draft,
        Revision::INITIAL,
        "CreateRoleDraft",
        json!({"role_id": "role.b", "scope_kind": "project", "content": "contenu B"}),
    );
    cli.send_command(&create_role_b).await.unwrap();
    assert_ipc_error(
        scoped_a
            .send_command(&cmd_env(
                &scoped_a,
                0x134,
                Some(proj_b),
                role_b_draft,
                Revision::new(1),
                "ValidateRole",
                json!({"draft_id": role_b_draft.to_string()}),
            ))
            .await,
        ErrorCode::ScopeDenied,
    );

    drop(scoped_a);
    drop(cli);
    handle
        .shutdown_graceful("test studio 3B-D terminé")
        .await
        .unwrap();
}

// ============================================================================
// TEST 2 : BindRole / GetBinding + Canal Worker & Anti-Usurpation (6 opérations)
// ============================================================================

#[tokio::test]
async fn t_3b_d_02_late_binding_and_worker_claim_observation_judgment() {
    let data = local_test_dir("w3bd-worker-dat").unwrap();
    let rdv = local_test_dir("w3bd-worker-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

    let mut cfg = StoreConfig::new(data.path());
    cfg.owner_uid = effective_uid();

    let inv_action_ok = ActionId::from_u128(0x2020_0001);
    let inv_action_failed = ActionId::from_u128(0x2020_0002);
    let other_run = RunId::from_u128(0x9999);
    let inv_id = Uuid::from_u128(0x2020_0010);
    let attempt_id = Uuid::from_u128(0x2020_0011);

    // Amorçage complet d'un run avec slot late 'future' + rôle v2 compatible (hors runtime Tokio)
    let proj_a = tokio::task::spawn_blocking(move || {
        let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
        let (fixture, create_run_cmd, caller) = workflow_run::prepare(
            cfg,
            actor.clone(),
            AgentLevel::N,
            |wf, scope, project| {
                *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                    "scope_id": project.to_string(),
                    "scope_revision": 1
                });
                *wf.pointer_mut("/budget/max_step_activations").unwrap() = json!(20);
                *wf.pointer_mut("/bindings/future/capability_ceiling")
                    .unwrap() = json!(["fs.read"]);
                let mut develop = wf.get("body").unwrap().clone();
                develop
                    .as_object_mut()
                    .unwrap()
                    .insert("binding".to_owned(), json!("developer"));
                let mut review = develop.clone();
                review
                    .as_object_mut()
                    .unwrap()
                    .insert("id".to_owned(), json!("review"));
                review
                    .as_object_mut()
                    .unwrap()
                    .insert("binding".to_owned(), json!("future"));
                wf.as_object_mut().unwrap().insert(
                    "body".to_owned(),
                    json!({"kind": "sequence", "id": "main", "steps": [develop, review]}),
                );
            },
        );
        let proj_a = create_run_cmd.project_id.unwrap();
        let rule = json!({
            "id": "output-shape", "validator": "json_schema", "phase": "completion",
            "severity": "required", "on_unknown": "block", "parameters": {"target": "output"}
        });
        let skill_v2 = json!({
            "schema_version": "unleash.skill.v1",
            "skill_id": "skill.fixture",
            "version": 2,
            "scope": {"kind": "project", "owner_id": proj_a},
            "name": "Skill v2",
            "description": "Skill tardive",
            "instructions": "Return JSON.",
            "input_schema": {"type": "object"},
            "output_schema": {"type": "object"},
            "requested_capabilities": ["fs.read"],
            "tools": [],
            "resources": [],
            "acl": {"read_scopes": ["project"], "requested_grants": []},
            "evaluation_policy": {"required_checks": ["schema"], "judge_policy": "none"},
            "contract": {"contract_id": "contract.fixture", "version": 1, "rules": [rule]},
            "provenance": {
                "author": format!("uid:{}", effective_uid()),
                "source_uri": null,
                "license": "Apache-2.0",
                "discovery_receipt_id": "skill-v2-disc",
                "derived_from": []
            }
        });
        workflow_run::publish_scoped_fixture_version(
            &fixture,
            &actor.to_string(),
            "skill",
            ("project", &proj_a.to_string()),
            "skill.fixture",
            ("skill-v2", 2),
            &skill_v2,
        );
        let mut role_v2 = workflow_run::workflow_task::fixture_role(
            "role.fixture",
            "role-v2-disc",
            "N",
            proj_a,
            &actor.to_string(),
        );
        let skill_ref = json!({
            "id": "skill.fixture",
            "version": 2,
            "scope": {"kind": "project", "owner_id": proj_a}
        });
        role_v2
            .as_object_mut()
            .unwrap()
            .insert("version".to_owned(), json!(2));
        role_v2
            .as_object_mut()
            .unwrap()
            .insert("entry_skill".to_owned(), skill_ref.clone());
        role_v2
            .as_object_mut()
            .unwrap()
            .insert("skills".to_owned(), json!([skill_ref]));
        role_v2
            .as_object_mut()
            .unwrap()
            .insert("requested_capabilities".to_owned(), json!(["fs.read"]));
        workflow_run::publish_scoped_fixture_version(
            &fixture,
            &actor.to_string(),
            "role",
            ("project", &proj_a.to_string()),
            "role.fixture",
            ("role-v2", 2),
            &role_v2,
        );

        let prepared = fixture
            .store
            .create_prepared_workflow_run(create_run_cmd, caller.clone())
            .unwrap();
        let mut start_cmd = fixture.envelope(
            23,
            RUN.as_uuid(),
            prepared.receipt().new_revision,
            "StartRun",
        );
        start_cmd.payload = Map::new();
        let _ = fixture
            .store
            .start_prepared_workflow_run(start_cmd, caller)
            .unwrap();

        // Seed principal service de harness + action d'invocation
        fixture
            .store
            .register_principal(
                HARNESS_SERVICE_PRINCIPAL,
                "service",
                HARNESS_SERVICE_PRINCIPAL,
            )
            .unwrap();

        let manifest_id = format!("manifest-{}", Uuid::from_u128(0x2020_0022));
        let cas_obj_hash = stage_cas_object(
            &fixture.store,
            b"{}",
            "application/json",
            "effective_bundle",
            "bundle-seed",
        );

        fixture
            .store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let (auth_gen, stream_id): (String, String) = tx.query_row(
                    "SELECT authority_generation, stream_id FROM daemon_state WHERE singleton = 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let agent_id = Uuid::from_u128(0x2020_0020).to_string();
                let sess_id = Uuid::from_u128(0x2020_0021).to_string();
                let bundle_hash: String = tx.query_row(
                    "SELECT effective_bundle_hash FROM workflow_runs WHERE run_id = ?1",
                    [RUN.to_string()],
                    |r| r.get(0),
                )?;
                let ev_id: String = tx.query_row(
                    "SELECT event_id FROM events WHERE stream_id = ?1 LIMIT 1",
                    [&stream_id],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "INSERT INTO agents(agent_id, level, organization_parent_id, created_by_agent_id, project_id, state, revision)
                     VALUES(?1, 'N', NULL, NULL, ?2, 'active', 1)",
                    rusqlite::params![agent_id, proj_a.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO sessions(session_id, agent_id, head_manifest_id, revision, state, created_at_ms)
                     VALUES(?1, ?2, ?3, 1, 'open', ?4)",
                    rusqlite::params![sess_id, agent_id, manifest_id, now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO context_manifests(
                        manifest_id, session_id, parent_manifest_id, base_session_revision,
                        content_hash, schema_version, created_at_ms
                     ) VALUES(?1, ?2, NULL, 0, ?3, 1, ?4)",
                    rusqlite::params![
                        manifest_id,
                        sess_id,
                        cas_obj_hash.as_prefixed_str(),
                        now.as_i64(),
                    ],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO effective_bundles(
                        bundle_hash, schema_version, role_version_id, workflow_version_id,
                        requested_model_profile_version_id, allowed_model_policy_hash,
                        initial_context_manifest_id, scope_id, scope_revision, content_object_hash
                     ) VALUES(?1, 1, 'role-v1', NULL, 'profile-v1', ?2, ?3, ?4, 1, ?2)",
                    rusqlite::params![
                        bundle_hash,
                        cas_obj_hash.as_prefixed_str(),
                        manifest_id,
                        proj_a.to_string(),
                    ],
                )?;
                tx.execute(
                    "INSERT INTO invocations(
                        invocation_id, agent_id, session_id, parent_invocation_id, trigger_event_id,
                        task_id, run_id, step_id, effective_bundle_hash, context_manifest_id,
                        state, wait_reason, admission_class, revision, created_at_ms
                     ) VALUES(?1, ?2, ?3, NULL, ?4, NULL, ?5, NULL, ?6, ?7, 'running', NULL, 'work', 1, ?8)",
                    rusqlite::params![
                        inv_id.to_string(),
                        agent_id,
                        sess_id,
                        ev_id,
                        RUN.to_string(),
                        bundle_hash,
                        manifest_id,
                        now.as_i64(),
                    ],
                )?;
                tx.execute(
                    "INSERT INTO invocation_attempts(
                        attempt_id, invocation_id, ordinal, authority_generation, daemon_epoch,
                        fence, process_id, state, started_at_ms
                     ) VALUES(?1, ?2, 1, ?3, 1, 1, NULL, 'running', ?4)",
                    rusqlite::params![attempt_id.to_string(), inv_id.to_string(), auth_gen, now.as_i64()],
                )?;
                for (aid, state) in [
                    (inv_action_ok, "observed_success"),
                    (inv_action_failed, "observed_failure"),
                ] {
                    tx.execute(
                        "INSERT INTO actions(
                            action_id, origin_kind, control_principal_id, run_id, step_id,
                            invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
                            authorization_ref, policy_revision, resource_lease_id, authority_generation,
                            daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
                            revision, created_at_ms, project_id, updated_at_ms
                         ) VALUES(
                            ?1, 'invocation', NULL, ?2, NULL,
                            ?3, ?4, NULL, 'RunTests', 'sha256:0000000000000000000000000000000000000000000000000000000000000000',
                            NULL, 0, NULL, ?5,
                            1, 1, ?6, 'observe_then_decide', NULL,
                            1, ?7, ?8, ?7
                         )",
                        rusqlite::params![
                            aid.to_string(),
                            RUN.to_string(),
                            inv_id.to_string(),
                            attempt_id.to_string(),
                            auth_gen,
                            state,
                            now.as_i64(),
                            proj_a.to_string(),
                        ],
                    )?;
                }
                let proc_id = String::from("proc-worker-1");
                tx.execute(
                    "INSERT INTO processes(
                        process_id, action_id, process_run_uuid, authority_generation, host_id,
                        pid, pgid, boot_identity, start_identity, identity_backend, owner_uid,
                        cwd_ref, worktree_id, state, last_observed_at_ms
                     ) VALUES(
                        ?1, ?2, ?3, ?4, 'local',
                        ?5, ?5, NULL, NULL, 'procfs', ?6,
                        '/tmp', NULL, 'live', ?7
                     )",
                    rusqlite::params![
                        proc_id,
                        inv_action_ok.to_string(),
                        Uuid::from_u128(0x2020_0030).to_string(),
                        auth_gen,
                        i64::from(std::process::id()),
                        i64::from(effective_uid()),
                        now.as_i64(),
                    ],
                )?;
                tx.execute(
                    "UPDATE invocation_attempts SET process_id = ?1 WHERE attempt_id = ?2",
                    rusqlite::params![proc_id, attempt_id.to_string()],
                )?;
                Ok(())
            })
            .unwrap();

        // Fermer le store d'amorçage avant démarrage du daemon (un seul writer SQLite à la fois !)
        fixture.store.shutdown().unwrap();
        proj_a
    })
    .await
    .unwrap();

    let daemon_cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        auth_verifier: Arc::new(TestAuthVerifier {
            allowed_project: proj_a,
        }),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(daemon_cfg).await.unwrap()
    else {
        panic!("daemon attendu démarré");
    };

    let sock = handle.socket_path().to_path_buf();
    let mut cli = UnleashClient::connect(ClientConfig::new(sock.clone(), ClientKind::Cli, "test"))
        .await
        .unwrap();
    let mut tui = UnleashClient::connect(ClientConfig::new(sock.clone(), ClientKind::Tui, "test"))
        .await
        .unwrap();
    let mut gui = UnleashClient::connect(ClientConfig::new(sock.clone(), ClientKind::Gui, "test"))
        .await
        .unwrap();
    let mut worker =
        UnleashClient::connect(ClientConfig::new(sock.clone(), ClientKind::Worker, "test"))
            .await
            .unwrap();
    let mut harness = UnleashClient::connect(
        ClientConfig::new(sock.clone(), ClientKind::Worker, "test")
            .with_capabilities(vec![String::from("harness:service")]),
    )
    .await
    .unwrap();
    let forbidden_proj = ProjectId::from_u128(0xBAD1);
    let mut scoped_other = UnleashClient::connect(
        ClientConfig::new(sock.clone(), ClientKind::Cli, "test")
            .with_capabilities(vec![String::from("scope:a")]),
    )
    .await
    .unwrap();
    let mut scoped_forbidden = UnleashClient::connect(
        ClientConfig::new(sock, ClientKind::Cli, "test")
            .with_capabilities(vec![String::from("scope:other")]),
    )
    .await
    .unwrap();

    // 1. BindRole + replay idempotent + GetBinding
    let bind = cmd_env(
        &cli,
        0x201,
        Some(proj_a),
        RUN.as_uuid(),
        Revision::new(2),
        "BindRole",
        json!({
            "run_id": RUN.to_string(),
            "slot_id": "future",
            "role_ref": {
                "id": "role.fixture",
                "version": 2,
                "scope": {"kind": "project", "owner_id": proj_a.to_string()}
            }
        }),
    );
    let r_bind = cli.send_command(&bind).await.unwrap();
    assert_eq!(r_bind.state, ReceiptState::Completed);
    let mut bind_replay = bind.clone();
    bind_replay.request_id = RequestId::from_u128(0x2011);
    assert_eq!(cli.send_command(&bind_replay).await.unwrap(), r_bind);

    let binding: RoleBindingProjection = serde_json::from_value(
        cli.query(&query_env(
            0x202,
            Some(proj_a),
            "GetBinding",
            json!({"run_id": RUN, "slot_id": "future"}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(binding.slot_id, "future");
    assert_eq!(binding.state, "bound");

    // ScopeDenied sur GetBinding pour autre projet
    assert_query_ipc_error(
        scoped_other
            .query(&query_env(
                0x2021,
                Some(forbidden_proj),
                "GetBinding",
                json!({"run_id": RUN, "slot_id": "future"}),
            ))
            .await,
        ErrorCode::ScopeDenied,
    );

    // 2. Séparation stricte Claims / Observations / Judgments : tests négatifs anti-usurpation
    let snap_id = String::from("snap-git-tree-01");
    let snap_sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let bad_snap_sha = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let exp_sha = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    let valid_claim_payload = json!({
        "schema_version": "unleash.contract-claim.v1",
        "subject": {
            "subject_id": "cand-1",
            "subject_revision": 1,
            "scope_id": proj_a.to_string(),
            "scope_revision": 1,
            "snapshot_ref": {"kind": "git_tree", "id": snap_id, "sha256": snap_sha}
        },
        "statement": "Tests unitaires passés avec code 0",
        "proposition": {
            "kind": "observable",
            "predicate_ref": {"id": "process.exit_code", "version": 1},
            "expectation_ref": {"id": "workspace-tests", "version": 1, "sha256": exp_sha},
            "execution_binding_id": "exec-1",
            "asserted_value": 0
        },
        "observation_ids": [],
        "run_id": RUN,
        "action_id": inv_action_ok
    });

    // Clients humains (Cli/Tui/Gui) strictement refusés sur RecordClaim / RecordObservation / RecordJudgment
    for (idx, client_ref) in [&mut cli, &mut tui, &mut gui].into_iter().enumerate() {
        let env = cmd_env(
            client_ref,
            0x2100 + u128::try_from(idx).unwrap(),
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "RecordClaim",
            valid_claim_payload.clone(),
        );
        assert_ipc_error(
            client_ref.send_command(&env).await,
            ErrorCode::CapabilityDenied,
        );

        let obs_env = cmd_env(
            client_ref,
            0x2200 + u128::try_from(idx).unwrap(),
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "RecordObservation",
            json!({
                "adapter_id": "cargo-test",
                "adapter_provenance": "harness.v1",
                "action_id": inv_action_ok,
                "run_id": RUN,
                "snapshot_ref": snap_id,
                "schema_version": 1,
                "content_hash": format!("sha256:{exp_sha}"),
                "observed_at_ms": 1_700_000_000_000_i64,
                "summary": "forge attempt"
            }),
        );
        assert_ipc_error(
            client_ref.send_command(&obs_env).await,
            ErrorCode::CapabilityDenied,
        );

        let j_env = cmd_env(
            client_ref,
            0x2300 + u128::try_from(idx).unwrap(),
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "RecordJudgment",
            json!({
                "contract_ref": {"kind": "contract", "id": "contract.fixture", "version": "1"},
                "subject": valid_claim_payload["subject"],
                "verdict": "satisfied",
                "observation_ids": [],
                "claim_ids": [],
                "reason": "forged human judgment",
                "authority_ref": HARNESS_SERVICE_PRINCIPAL,
                "run_id": RUN
            }),
        );
        assert_ipc_error(
            client_ref.send_command(&j_env).await,
            ErrorCode::CapabilityDenied,
        );
    }

    // Un worker applicatif ('agent') ne peut PAS émettre RecordObservation ou RecordJudgment
    let obs_bytes = canonicalize_to_vec(&json!({"exit_code": 0, "ok": true})).unwrap();
    let obs_hash = Sha256Digest::from_bytes(&obs_bytes);
    let obs_payload_json: Map<String, Value> = serde_json::from_slice(&obs_bytes).unwrap();
    assert_ipc_error(
        worker
            .send_command(&cmd_env(
                &worker,
                0x2401,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "RecordObservation",
                json!({
                    "adapter_id": "cargo-test",
                    "adapter_provenance": "harness.v1",
                    "action_id": inv_action_ok,
                    "run_id": RUN,
                    "snapshot_ref": snap_id,
                    "schema_version": 1,
                    "content_hash": obs_hash,
                    "observed_at_ms": 1_700_000_000_000_i64,
                    "summary": "worker trying to emit observation",
                    "payload": obs_payload_json
                }),
            ))
            .await,
        ErrorCode::CapabilityDenied,
    );

    // Worker falsifiant run_id / sans invocation correspondante refusé avec CapabilityDenied
    let mut forged_run_claim = valid_claim_payload.clone();
    forged_run_claim["run_id"] = json!(other_run);
    assert_ipc_error(
        worker
            .send_command(&cmd_env(
                &worker,
                0x2402,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "RecordClaim",
                forged_run_claim,
            ))
            .await,
        ErrorCode::CapabilityDenied,
    );

    // Tentative post-récupération ('reconciling'/'suspect') refusée tant que le worker n'est pas actif
    assert_ipc_error(
        worker
            .send_command(&cmd_env(
                &worker,
                0x2403,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "RecordClaim",
                valid_claim_payload.clone(),
            ))
            .await,
        ErrorCode::CapabilityDenied,
    );

    // Enregistrer la tentative active et le processus worker vivant pour l'époque courante du daemon
    {
        let db_path = data.path().join("unleash-authority.db");
        let auth_now = handle.authority_generation().to_string();
        let epoch_now = i64::try_from(handle.daemon_epoch().as_u64()).unwrap();
        let inv_str = inv_id.to_string();
        let att_str = attempt_id.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.busy_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            let tx = conn.unchecked_transaction().unwrap();
            tx.execute(
                "UPDATE invocations SET state = 'running' WHERE invocation_id = ?1",
                [&inv_str],
            )
            .unwrap();
            tx.execute(
                "UPDATE invocation_attempts
                    SET state = 'running', authority_generation = ?1, daemon_epoch = ?2
                  WHERE attempt_id = ?3",
                rusqlite::params![auth_now, epoch_now, att_str],
            )
            .unwrap();
            tx.execute(
                "UPDATE processes
                    SET state = 'live', authority_generation = ?1
                  WHERE process_id = 'proc-worker-1'",
                [&auth_now],
            )
            .unwrap();
            tx.commit().unwrap();
        })
        .await
        .unwrap();
    }

    // 3. RecordClaim valide depuis Worker authentifié + replay idempotent
    let claim_cmd = cmd_env(
        &worker,
        0x2501,
        Some(proj_a),
        Uuid::from_u128(0x2501),
        Revision::INITIAL,
        "RecordClaim",
        valid_claim_payload.clone(),
    );
    let r_claim = worker.send_command(&claim_cmd).await.unwrap();
    let claim_ev_id: EvidenceId = r_claim
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evidence:")
        .unwrap()
        .parse()
        .unwrap();
    let mut claim_replay = claim_cmd.clone();
    claim_replay.request_id = RequestId::from_u128(0x2502);
    assert_eq!(worker.send_command(&claim_replay).await.unwrap(), r_claim);

    // Worker agent refusé sur RecordJudgment
    assert_ipc_error(
        worker
            .send_command(&cmd_env(
                &worker,
                0x2503,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "RecordJudgment",
                json!({
                    "contract_ref": {"kind": "contract", "id": "contract.fixture", "version": "1"},
                    "subject": valid_claim_payload["subject"],
                    "verdict": "satisfied",
                    "observation_ids": [],
                    "claim_ids": [claim_ev_id],
                    "reason": "self-approval attempt",
                    "authority_ref": HARNESS_SERVICE_PRINCIPAL,
                    "run_id": RUN
                }),
            ))
            .await,
        ErrorCode::CapabilityDenied,
    );

    // 4. RecordObservation depuis harness service authentifié
    let obs_cmd = cmd_env(
        &harness,
        0x2601,
        Some(proj_a),
        Uuid::from_u128(0x2601),
        Revision::INITIAL,
        "RecordObservation",
        json!({
            "adapter_id": "cargo-test",
            "adapter_provenance": "harness.v1",
            "action_id": inv_action_ok,
            "run_id": RUN,
            "snapshot_ref": snap_id,
            "schema_version": 1,
            "content_hash": obs_hash,
            "observed_at_ms": 1_700_000_001_000_i64,
            "summary": "tests workspace exécutés (code 0)",
            "payload": obs_payload_json
        }),
    );
    let r_obs = harness.send_command(&obs_cmd).await.unwrap();
    let obs_ev_id: EvidenceId = r_obs
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evidence:")
        .unwrap()
        .parse()
        .unwrap();

    // 5. Rejets anti-promotion & anti-falsification sur RecordJudgment
    // 5a) Passer un claim_id dans observation_ids -> refusé
    let fake_obs_judgment = cmd_env(
        &harness,
        0x2701,
        Some(proj_a),
        Uuid::new_v4(),
        Revision::INITIAL,
        "RecordJudgment",
        json!({
            "contract_ref": {"kind": "contract", "id": "contract.fixture", "version": "1"},
            "subject": valid_claim_payload["subject"],
            "verdict": "satisfied",
            "observation_ids": [claim_ev_id],
            "claim_ids": [claim_ev_id],
            "reason": "claim promu en observation",
            "authority_ref": HARNESS_SERVICE_PRINCIPAL,
            "run_id": RUN
        }),
    );
    assert!(harness.send_command(&fake_obs_judgment).await.is_err());

    // 5b) sha256 divergent entre claim et jugement -> refusé
    let mut bad_sha_subj = valid_claim_payload["subject"].clone();
    bad_sha_subj["snapshot_ref"]["sha256"] = json!(bad_snap_sha);
    let mismatch_judgment = cmd_env(
        &harness,
        0x2702,
        Some(proj_a),
        Uuid::new_v4(),
        Revision::INITIAL,
        "RecordJudgment",
        json!({
            "contract_ref": {"kind": "contract", "id": "contract.fixture", "version": "1"},
            "subject": bad_sha_subj,
            "verdict": "satisfied",
            "observation_ids": [obs_ev_id],
            "claim_ids": [claim_ev_id],
            "reason": "sha mismatch",
            "authority_ref": HARNESS_SERVICE_PRINCIPAL,
            "run_id": RUN
        }),
    );
    assert!(harness.send_command(&mismatch_judgment).await.is_err());

    // 5c) authority_ref usurpé -> CapabilityDenied
    let spoof_auth_judgment = cmd_env(
        &harness,
        0x2703,
        Some(proj_a),
        Uuid::new_v4(),
        Revision::INITIAL,
        "RecordJudgment",
        json!({
            "contract_ref": {"kind": "contract", "id": "contract.fixture", "version": "1"},
            "subject": valid_claim_payload["subject"],
            "verdict": "unknown",
            "observation_ids": [obs_ev_id],
            "claim_ids": [claim_ev_id],
            "reason": "spoofed authority",
            "authority_ref": "system:someone-else",
            "run_id": RUN
        }),
    );
    assert_ipc_error(
        harness.send_command(&spoof_auth_judgment).await,
        ErrorCode::CapabilityDenied,
    );

    // 5d) RecordJudgment valide `satisfied`
    let good_judgment = cmd_env(
        &harness,
        0x2704,
        Some(proj_a),
        Uuid::from_u128(0x2704),
        Revision::INITIAL,
        "RecordJudgment",
        json!({
            "contract_ref": {"kind": "contract", "id": "contract.fixture", "version": "1"},
            "subject": valid_claim_payload["subject"],
            "verdict": "satisfied",
            "observation_ids": [obs_ev_id],
            "claim_ids": [claim_ev_id],
            "reason": "claim corroboré par observation de service sur le snapshot exact",
            "authority_ref": HARNESS_SERVICE_PRINCIPAL,
            "run_id": RUN
        }),
    );
    let r_judg = harness.send_command(&good_judgment).await.unwrap();
    let judg_ev_id: EvidenceId = r_judg
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evidence:")
        .unwrap()
        .parse()
        .unwrap();

    // 6. ReadEvidence sur claim, observation et judgment (avec séparation stricte de `kind` et tranche bornée)
    for (idx, (eid, expected_kind)) in [
        (claim_ev_id, "claim"),
        (obs_ev_id, "observation"),
        (judg_ev_id, "judgment"),
    ]
    .into_iter()
    .enumerate()
    {
        let ev: ReadEvidenceResponse = serde_json::from_value(
            cli.query(&query_env(
                0x2800 + u128::try_from(idx).unwrap(),
                Some(proj_a),
                "ReadEvidence",
                json!({"evidence_id": eid, "offset": 0, "max_bytes": 128}),
            ))
            .await
            .unwrap()
            .result,
        )
        .unwrap();
        assert_eq!(ev.kind, expected_kind);
        assert!(ev.content.is_some());
    }
    assert_query_ipc_error(
        scoped_other
            .query(&query_env(
                0x2810,
                Some(forbidden_proj),
                "ReadEvidence",
                json!({"evidence_id": claim_ev_id}),
            ))
            .await,
        ErrorCode::ScopeDenied,
    );
    assert_query_ipc_error(
        scoped_forbidden
            .query(&query_env(
                0x2811,
                None,
                "ReadEvidence",
                json!({"evidence_id": claim_ev_id}),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );
    assert_query_ipc_error(
        scoped_forbidden
            .query(&query_env(
                0x2812,
                None,
                "GetBinding",
                json!({"run_id": RUN, "slot_id": "future"}),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );

    // 7. M1 Durcissement Worker & RecordJudgment tous verdicts + tous claims/observations
    let sock_m1 = handle.socket_path().to_path_buf();
    let mut worker_bad_agent = UnleashClient::connect(
        ClientConfig::new(sock_m1, ClientKind::Worker, "spoof").with_capabilities(vec![format!(
            "worker:agent:{}",
            Uuid::from_u128(0xDEAD_0001)
        )]),
    )
    .await
    .unwrap();
    assert_ipc_error(
        worker_bad_agent
            .send_command(&cmd_env(
                &worker_bad_agent,
                0x2901,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "RecordClaim",
                valid_claim_payload.clone(),
            ))
            .await,
        ErrorCode::CapabilityDenied,
    );

    let err_contract = assert_ipc_error(
        harness
            .send_command(&cmd_env(
                &harness,
                0x2902,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "RecordJudgment",
                json!({
                    "contract_ref": {"kind": "contract", "id": "contract.unknown", "version": "1"},
                    "subject": valid_claim_payload["subject"],
                    "verdict": "violated",
                    "observation_ids": [obs_ev_id],
                    "claim_ids": [claim_ev_id],
                    "reason": "must still validate contract_ref on violated",
                    "authority_ref": HARNESS_SERVICE_PRINCIPAL,
                    "run_id": RUN
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(err_contract.reason_code, Some(ReasonCode::ContractRejected));

    let err_claim_missing = assert_ipc_error(
        harness
            .send_command(&cmd_env(
                &harness,
                0x2903,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "RecordJudgment",
                json!({
                    "contract_ref": {"kind": "contract", "id": "contract.fixture", "version": "1"},
                    "subject": valid_claim_payload["subject"],
                    "verdict": "unknown",
                    "observation_ids": [obs_ev_id],
                    "claim_ids": [claim_ev_id, Uuid::new_v4()],
                    "reason": "must check ALL claim_ids not just first",
                    "authority_ref": HARNESS_SERVICE_PRINCIPAL,
                    "run_id": RUN
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(
        err_claim_missing.reason_code,
        Some(ReasonCode::EvidenceUnavailable)
    );

    let err_obs_missing = assert_ipc_error(
        harness
            .send_command(&cmd_env(
                &harness,
                0x2904,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "RecordJudgment",
                json!({
                    "contract_ref": {"kind": "contract", "id": "contract.fixture", "version": "1"},
                    "subject": valid_claim_payload["subject"],
                    "verdict": "violated",
                    "observation_ids": [obs_ev_id, Uuid::new_v4()],
                    "claim_ids": [claim_ev_id],
                    "reason": "must validate ALL observation_ids on non-satisfied",
                    "authority_ref": HARNESS_SERVICE_PRINCIPAL,
                    "run_id": RUN
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(
        err_obs_missing.reason_code,
        Some(ReasonCode::EvidenceUnavailable)
    );

    drop(worker_bad_agent);
    drop(scoped_forbidden);
    drop(scoped_other);
    drop(harness);
    drop(worker);
    drop(gui);
    drop(tui);
    drop(cli);
    handle
        .shutdown_graceful("pause propagation StorageCorrupt M1")
        .await
        .unwrap();

    // Injecter un claim CAS non-JSON et vérifier que RecordJudgment propage `StorageCorrupt` (sans masquer via `if let Ok`)
    let corrupt_claim_id = EvidenceId::from_u128(0x2999_0001);
    {
        let mut sc = StoreConfig::new(data.path());
        sc.owner_uid = effective_uid();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(sc).unwrap();
            let raw_hash = stage_cas_object(
                &store,
                b"not-valid-json{{{",
                "application/json",
                "evidence",
                &corrupt_claim_id.to_string(),
            );
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    tx.execute(
                        "INSERT INTO evidence(
                            evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                            producer_id, observed_at_ms, schema_version, supersedes_id, availability
                         ) VALUES(?1, 'claim', ?2, ?3, ?4, ?5, ?6, ?7, 1, NULL, 'available')",
                        rusqlite::params![
                            corrupt_claim_id.to_string(),
                            inv_action_ok.to_string(),
                            RUN.to_string(),
                            snap_id,
                            raw_hash.as_prefixed_str(),
                            format!("worker:uid:{}", effective_uid()),
                            now.as_i64(),
                        ],
                    )?;
                    // Fermer aussi la tentative d'invocation pour prouver le refus sur tentative terminée
                    tx.execute(
                        "UPDATE invocation_attempts SET state = 'ended' WHERE attempt_id = ?1",
                        [attempt_id.to_string()],
                    )?;
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        auth_verifier: Arc::new(TestAuthVerifier {
            allowed_project: proj_a,
        }),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon attendu redémarré");
    };
    let sock2 = handle.socket_path().to_path_buf();
    let mut harness2 = UnleashClient::connect(
        ClientConfig::new(sock2.clone(), ClientKind::Worker, "test")
            .with_capabilities(vec![String::from("harness:service")]),
    )
    .await
    .unwrap();
    let mut worker2 = UnleashClient::connect(ClientConfig::new(sock2, ClientKind::Worker, "test"))
        .await
        .unwrap();

    let corrupt_err = assert_ipc_error(
        harness2
            .send_command(&cmd_env(
                &harness2,
                0x2905,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "RecordJudgment",
                json!({
                    "contract_ref": {"kind": "contract", "id": "contract.fixture", "version": "1"},
                    "subject": valid_claim_payload["subject"],
                    "verdict": "unknown",
                    "observation_ids": [obs_ev_id],
                    "claim_ids": [corrupt_claim_id],
                    "reason": "must propagate StorageCorrupt",
                    "authority_ref": HARNESS_SERVICE_PRINCIPAL,
                    "run_id": RUN
                }),
            ))
            .await,
        ErrorCode::InternalFailure,
    );
    assert_eq!(corrupt_err.reason_code, Some(ReasonCode::StorageCorrupt));

    assert_ipc_error(
        worker2
            .send_command(&cmd_env(
                &worker2,
                0x2906,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "RecordClaim",
                valid_claim_payload,
            ))
            .await,
        ErrorCode::CapabilityDenied,
    );

    drop(worker2);
    drop(harness2);
    handle
        .shutdown_graceful("test worker 3B-D terminé")
        .await
        .unwrap();
}

// ============================================================================
// TEST 3 : Connaissance + Rapports & Exports rédigés + PublishIntegration (11 ops)
// ============================================================================

#[tokio::test]
async fn t_3b_d_03_knowledge_reports_redaction_and_git_integration() {
    let proj_a = ProjectId::from_u128(0xCA01);
    let proj_b = ProjectId::from_u128(0xCB02);
    let bench = TestBench::new("w3bd-krp", proj_a);
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    let scoped_a = bench
        .connect_caps(&handle, ClientKind::Cli, vec!["scope:a"])
        .await;

    for (idx, (pid, name)) in [(proj_a, "KRP A"), (proj_b, "KRP B")]
        .into_iter()
        .enumerate()
    {
        let env = cmd_env(
            &cli,
            0x300 + u128::try_from(idx).unwrap(),
            Some(pid),
            pid.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({"name": name, "weight": 1}),
        );
        cli.send_command(&env).await.unwrap();
    }

    // Dépôt Git temporaire réel pour tester PublishIntegration (CAS réussi + outcome_unknown/bloqué)
    let repo_dir = local_test_dir("w3bd-git-repo").unwrap();
    let (old_oid_hex, new_oid_hex, diverge_oid_hex) = setup_git_repo(repo_dir.path()).await;

    let disc_id = DiscoveryReceiptId::from_u128(0xD301);
    let cand_ok_uuid = Uuid::from_u128(0x3100_0001);
    let cand_fail_uuid = Uuid::from_u128(0x3100_0002);
    let cand_b_uuid = Uuid::from_u128(0x3100_0003);
    let cand_unk_uuid = Uuid::from_u128(0x3100_0004);

    let auth_gen = cli.hello().authority_generation;
    drop(scoped_a);
    drop(cli);
    handle.shutdown_graceful("amorçage krp/git").await.unwrap();
    {
        let cfg = bench.store_config();
        let repo_root_str = repo_dir.path().to_string_lossy().into_owned();
        let old_hex = old_oid_hex.clone();
        let new_hex = new_oid_hex.clone();
        let div_hex = diverge_oid_hex.clone();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            seed_discovery_receipt(&store, disc_id, proj_a, auth_gen);
            let owner = format!("uid:{}", effective_uid());
            let _ = store.register_principal(&owner, "user", &owner);

            // Ajout d'un événement contenant un secret pour vérifier la rédaction sur ExportReport
            let secret_event_bytes = canonicalize_to_vec(&json!({
                "report_secret_test": true,
                "api_token": "sk-super-secret-value-123",
                "password": "hunter2-do-not-leak"
            }))
            .unwrap();
            let _ = stage_cas_object(
                &store,
                &secret_event_bytes,
                "application/json",
                "project",
                &proj_a.to_string(),
            );

            let old_obj = json!({"format": "sha1", "hex": old_hex});
            let new_obj = json!({"format": "sha1", "hex": new_hex});
            let div_obj = json!({"format": "sha1", "hex": div_hex});
            let prof_digest = Sha256Digest::from_bytes(b"git-profile").as_prefixed_str();

            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    // Action avec secret dans un résultat CAS et action `observed_failure` dans le rapport
                    let sec_act = Uuid::from_u128(0x3100_0055).to_string();
                    tx.execute(
                        "INSERT INTO actions(
                            action_id, origin_kind, control_principal_id, run_id, step_id,
                            invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
                            authorization_ref, policy_revision, resource_lease_id, authority_generation,
                            daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
                            revision, created_at_ms, project_id, subject_kind, subject_id, updated_at_ms
                         ) VALUES(
                            ?1, 'control_plane', ?2, NULL, NULL,
                            NULL, NULL, NULL, 'TestAction', ?3,
                            NULL, 0, NULL, ?4,
                            1, 1, 'observed_success', 'read_only_retryable', NULL,
                            1, ?5, ?6, 'project', ?6, ?5
                         )",
                        rusqlite::params![
                            sec_act,
                            owner,
                            prof_digest,
                            auth_gen.to_string(),
                            now.as_i64(),
                            proj_a.to_string(),
                        ],
                    )?;

                    // Candidats d'intégration :
                    // - cand_ok : integration branch refs/heads/integration_ok (old_oid -> new_oid)
                    // - cand_fail : diverged old_oid (div_obj -> new_obj)
                    // - cand_b : appartient à proj_b (pour ScopeDenied)
                    // - cand_unk : integration_unk bloquée par lockfile Git -> outcome_unknown
                    for (cid, pid, ref_name, old_j, new_j) in [
                        (
                            cand_ok_uuid,
                            proj_a,
                            "refs/heads/integration_ok",
                            &old_obj,
                            &new_obj,
                        ),
                        (
                            cand_fail_uuid,
                            proj_a,
                            "refs/heads/integration_ok",
                            &div_obj,
                            &new_obj,
                        ),
                        (
                            cand_b_uuid,
                            proj_b,
                            "refs/heads/integration_b",
                            &old_obj,
                            &new_obj,
                        ),
                        (
                            cand_unk_uuid,
                            proj_a,
                            "refs/heads/integration_unk",
                            &old_obj,
                            &new_obj,
                        ),
                    ] {
                        tx.execute(
                            "INSERT INTO integration_candidates(
                                candidate_id, project_id, project_revision, revision, repo_id,
                                repository_root_path, target_ref, git_profile_digest, old_oid_json,
                                source_oid_json, new_oid_json
                             ) VALUES(?1, ?2, 1, 0, 'repo-main', ?3, ?4, ?5, ?6, ?7, ?8)",
                            rusqlite::params![
                                cid.to_string(),
                                pid.to_string(),
                                repo_root_str,
                                ref_name,
                                prof_digest,
                                old_j.to_string(),
                                old_j.to_string(),
                                new_j.to_string(),
                            ],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    let mut scoped_a = bench
        .connect_caps(&handle, ClientKind::Cli, vec!["scope:a"])
        .await;

    // 1. AttachDiscoveryReceipt + replay
    let attach = cmd_env(
        &cli,
        0x311,
        Some(proj_a),
        Uuid::from_u128(0x3110),
        Revision::INITIAL,
        "AttachDiscoveryReceipt",
        json!({
            "discovery_receipt_id": disc_id,
            "use_kind": "authorization",
            "target_kind": "skill",
            "target_id": "skill.k9"
        }),
    );
    let r_att = cli.send_command(&attach).await.unwrap();
    assert_eq!(r_att.state, ReceiptState::Completed);

    // 2. RebuildIndex + SearchKnowledge
    let rebuild = cmd_env(
        &cli,
        0x312,
        Some(proj_a),
        Uuid::from_u128(0x3120),
        Revision::INITIAL,
        "RebuildIndex",
        json!({"scope": "project", "reason": "initial index build"}),
    );
    let r_reb = cli.send_command(&rebuild).await.unwrap();
    assert_eq!(r_reb.state, ReceiptState::Completed);

    let search_k: SearchKnowledgeResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x313,
                Some(proj_a),
                "SearchKnowledge",
                json!({"freshness": "fresh"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert!(search_k.index_generation_id.is_some());
    assert_query_ipc_error(
        scoped_a
            .query(&query_env(
                0x3131,
                Some(proj_b),
                "SearchKnowledge",
                json!({}),
            ))
            .await,
        ErrorCode::ScopeDenied,
    );

    // 3. CreateRoleDraft + ValidateRole + PublishRoleVersion (avec secret dans metadata pour tester ExportBundle)
    let bundle_role_draft = Uuid::from_u128(0x3140);
    let r_cd = cli
        .send_command(&cmd_env(
            &cli,
            0x314,
            Some(proj_a),
            bundle_role_draft,
            Revision::INITIAL,
            "CreateRoleDraft",
            json!({
                "role_id": "role.exported",
                "scope_kind": "project",
                "content": serde_json::to_string(&json!({
                    "title": "Role with redacted secret",
                    "instructions_markdown": "Instructions",
                    "contract": {},
                    "permissions": [],
                    "dependencies": [],
                    "metadata": {
                        "api_key": "sk-secret-bundle-key-999",
                        "discovery_receipt_id": disc_id.to_string()
                    }
                })).unwrap()
            }),
        ))
        .await
        .unwrap();
    let r_vd = cli
        .send_command(&cmd_env(
            &cli,
            0x315,
            Some(proj_a),
            bundle_role_draft,
            r_cd.new_revision,
            "ValidateRole",
            json!({"draft_id": bundle_role_draft.to_string()}),
        ))
        .await
        .unwrap();
    let r_pd = cli
        .send_command(&cmd_env(
            &cli,
            0x316,
            Some(proj_a),
            bundle_role_draft,
            r_cd.new_revision,
            "PublishRoleVersion",
            json!({
                "draft_id": bundle_role_draft.to_string(),
                "evaluation_report_id": r_vd.result_ref.as_deref().unwrap().strip_prefix("evaluation-report:").unwrap(),
                "discovery_receipt_id": disc_id
            }),
        ))
        .await
        .unwrap();
    let pub_role_ver_str = r_pd
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("registry-version:")
        .unwrap()
        .to_owned();

    // 4. CreateReportSnapshot (rejet include_model_summary=true, puis création 2 rapports)
    assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x320,
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({"subject": {"kind": "project", "id": proj_a}, "include_model_summary": true}),
        ))
        .await,
        ErrorCode::CapabilityDenied,
    );

    let r_rep1 = cli
        .send_command(&cmd_env(
            &cli,
            0x321,
            Some(proj_a),
            Uuid::from_u128(0x3210),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({
                "subject": {"kind": "project", "id": proj_a},
                "boundary": "current_transactional_snapshot",
                "format": "json",
                "sections": ["outcome", "deliverables", "evidence"]
            }),
        ))
        .await
        .unwrap();
    let rep1_id = r_rep1
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();

    // Un évènement secret enregistré entre rep1 et rep2
    let r_rep2 = cli
        .send_command(&cmd_env(
            &cli,
            0x322,
            Some(proj_a),
            Uuid::from_u128(0x3220),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({
                "subject": {"kind": "project", "id": proj_a},
                "format": "json",
                "sections": ["outcome", "deliverables", "evidence", "uncertainties"]
            }),
        ))
        .await
        .unwrap();
    let rep2_id = r_rep2
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();

    // GetReportSnapshot, ListReports, CompareReports (+ ScopeDenied)
    let rep1_proj: ReportSnapshotProjection = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x323,
                Some(proj_a),
                "GetReportSnapshot",
                json!({"report_id": rep1_id}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(rep1_proj.report_id, rep1_id);

    let list_rep: ListReportsResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(0x324, Some(proj_a), "ListReports", json!({})))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(list_rep.items.len(), 2);

    let cmp: CompareReportsResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x325,
                Some(proj_a),
                "CompareReports",
                json!({"left_report_id": rep1_id, "right_report_id": rep2_id}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert!(!cmp.entries.is_empty());

    // Rapport sur proj_b -> refusé à scoped_a
    let r_rep_b = cli
        .send_command(&cmd_env(
            &cli,
            0x326,
            Some(proj_b),
            Uuid::from_u128(0x3260),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({"subject": {"kind": "project", "id": proj_b}}),
        ))
        .await
        .unwrap();
    let rep_b_id = r_rep_b
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();
    assert_query_ipc_error(
        scoped_a
            .query(&query_env(
                0x3261,
                None,
                "GetReportSnapshot",
                json!({"report_id": rep_b_id}),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );

    // 5. ExportReport & ExportBundle + vérification ZÉRO fuite de secrets
    let r_exp_rep = cli
        .send_command(&cmd_env(
            &cli,
            0x330,
            Some(proj_a),
            Uuid::from_u128(0x3300),
            Revision::INITIAL,
            "ExportReport",
            json!({"report_id": rep1_id, "format": "markdown", "include_evidence_refs": true}),
        ))
        .await
        .unwrap();
    assert_eq!(r_exp_rep.state, ReceiptState::Completed);

    let r_exp_bundle = cli
        .send_command(&cmd_env(
            &cli,
            0x331,
            Some(proj_a),
            Uuid::from_u128(0x3310),
            Revision::INITIAL,
            "ExportBundle",
            json!({
                "target_ref": {"kind": "role", "id": pub_role_ver_str},
                "format": "json",
                "include_dependencies": true
            }),
        ))
        .await
        .unwrap();
    let exp_bundle_hash: Sha256Digest = r_exp_bundle
        .result_ref
        .as_deref()
        .unwrap()
        .split(':')
        .skip(2)
        .collect::<Vec<_>>()
        .join(":")
        .parse()
        .unwrap();

    drop(scoped_a);
    drop(cli);
    handle
        .shutdown_graceful("pause lecture CAS export")
        .await
        .unwrap();

    {
        let cfg = bench.store_config();
        let text = tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            let bytes = store.read_verified_object_bytes(exp_bundle_hash).unwrap();
            let text = String::from_utf8(bytes).unwrap();
            store.shutdown().unwrap();
            text
        })
        .await
        .unwrap();
        assert!(
            !text.contains("sk-secret-bundle-key-999"),
            "le secret brut ne doit JAMAIS figurer dans l'export CAS : {text}"
        );
        assert!(
            text.contains("[REDACTED]"),
            "la clé sensible doit être expurgée avec [REDACTED] : {text}"
        );
    }

    // Redémarrage pour tester PublishIntegration & GetIntegration sur le dépôt Git réel
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    let mut scoped_a = bench
        .connect_caps(&handle, ClientKind::Cli, vec!["scope:a"])
        .await;

    // 6a. GetIntegration avant publication (`prepared`)
    let gi_before: GetIntegrationResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x340,
                Some(proj_a),
                "GetIntegration",
                json!({"candidate_id": cand_ok_uuid.to_string()}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(gi_before.state, "prepared");

    // 6b. StaleFence si mauvais lease_id/lease_epoch fourni
    assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x341,
            Some(proj_a),
            cand_ok_uuid,
            Revision::INITIAL,
            "PublishIntegration",
            json!({
                "target_ref": "refs/heads/integration_ok",
                "candidate_id": cand_ok_uuid.to_string(),
                "lease_id": Uuid::new_v4().to_string(),
                "lease_epoch": 99
            }),
        ))
        .await,
        ErrorCode::StaleFence,
    );

    // 6c. ScopeDenied hors projet
    assert_ipc_error(
        scoped_a
            .send_command(&cmd_env(
                &scoped_a,
                0x342,
                Some(proj_b),
                cand_b_uuid,
                Revision::INITIAL,
                "PublishIntegration",
                json!({"target_ref": "refs/heads/integration_b", "candidate_id": cand_b_uuid.to_string()}),
            ))
            .await,
        ErrorCode::ScopeDenied,
    );

    // 6d. PublishIntegration réel CAS Git (`old_oid -> new_oid`) + replay idempotent
    let pub_ok = cmd_env(
        &cli,
        0x343,
        Some(proj_a),
        cand_ok_uuid,
        Revision::INITIAL,
        "PublishIntegration",
        json!({
            "target_ref": "refs/heads/integration_ok",
            "candidate_id": cand_ok_uuid.to_string(),
            "candidate_revision": 0,
            "repo_id": "repo-main"
        }),
    );
    let r_pub = cli.send_command(&pub_ok).await.unwrap();
    assert_eq!(r_pub.state, ReceiptState::Completed);

    let mut pub_ok_replay = pub_ok.clone();
    pub_ok_replay.request_id = RequestId::from_u128(0x3431);
    assert_eq!(cli.send_command(&pub_ok_replay).await.unwrap(), r_pub);

    let gi_after: GetIntegrationResponse = serde_json::from_value(
        cli.query(&query_env(
            0x344,
            Some(proj_a),
            "GetIntegration",
            json!({"candidate_id": cand_ok_uuid.to_string()}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(gi_after.state, "published");
    assert_eq!(gi_after.publications.len(), 1);
    let ref_oid = read_git_ref_oid(repo_dir.path(), "refs/heads/integration_ok").await;
    assert_eq!(ref_oid, new_oid_hex);

    // 6e. Cible déplacée (`TargetMoved`) -> échec propre (pas de promotion en Published)
    let pub_moved = cmd_env(
        &cli,
        0x345,
        Some(proj_a),
        cand_fail_uuid,
        Revision::INITIAL,
        "PublishIntegration",
        json!({"target_ref": "refs/heads/integration_ok", "candidate_id": cand_fail_uuid.to_string()}),
    );
    let err_moved = assert_ipc_error(
        cli.send_command(&pub_moved).await,
        ErrorCode::RevisionConflict,
    );
    assert_eq!(err_moved.reason_code, Some(ReasonCode::TargetMoved));
    let gi_failed: GetIntegrationResponse = serde_json::from_value(
        cli.query(&query_env(
            0x346,
            Some(proj_a),
            "GetIntegration",
            json!({"candidate_id": cand_fail_uuid.to_string()}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(gi_failed.state, "failed");

    // 6f. Issue inconnue Git (`GitOutcomeUnknown` via verrou ref `.lock`) :
    // persistée en `outcome_unknown`, jamais promue en succès ni retentée aveuglément.
    let unk_lock = repo_dir.path().join(".git/refs/heads/integration_unk.lock");
    std::fs::write(&unk_lock, b"external-lock\n").unwrap();
    let pub_unk = cmd_env(
        &cli,
        0x347,
        Some(proj_a),
        cand_unk_uuid,
        Revision::INITIAL,
        "PublishIntegration",
        json!({"target_ref": "refs/heads/integration_unk", "candidate_id": cand_unk_uuid.to_string()}),
    );
    let err_unk = assert_ipc_error(cli.send_command(&pub_unk).await, ErrorCode::OutcomeUnknown);
    assert_eq!(err_unk.reason_code, Some(ReasonCode::GitOutcomeUnknown));
    let _ = std::fs::remove_file(&unk_lock);

    let gi_unk: GetIntegrationResponse = serde_json::from_value(
        cli.query(&query_env(
            0x348,
            Some(proj_a),
            "GetIntegration",
            json!({"candidate_id": cand_unk_uuid.to_string()}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(gi_unk.state, "outcome_unknown");

    // Toute nouvelle tentative PublishIntegration sur cand_unk reste bloquée (`OutcomeUnknown`).
    assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x349,
            Some(proj_a),
            cand_unk_uuid,
            Revision::INITIAL,
            "PublishIntegration",
            json!({"target_ref": "refs/heads/integration_unk", "candidate_id": cand_unk_uuid.to_string()}),
        ))
        .await,
        ErrorCode::OutcomeUnknown,
    );

    drop(scoped_a);
    drop(cli);
    handle
        .shutdown_graceful("test krp/git 3B-D terminé")
        .await
        .unwrap();
}

// ============================================================================
// TEST 4 : Connecteurs F013 — cycle complet & cascade DisconnectAccount (16 ops)
// ============================================================================

#[tokio::test]
async fn t_3b_d_04_connectors_full_lifecycle_revocation_and_scope() {
    let proj_a = ProjectId::from_u128(0xFA01);
    let proj_b = ProjectId::from_u128(0xFB02);
    let double = TestConnectorHttpDouble::start().await;
    let keyring = Arc::new(LocalSecureKeyring::new());
    let sec_ref_id = String::from("sec-notion-01");
    keyring
        .store(
            &SecretRef::new(&sec_ref_id).unwrap(),
            SecretString::new("secret_3bd_notion_token".into()),
        )
        .unwrap();
    let mut bench = TestBench::new("w3bd-conn", proj_a);
    bench.config.provider_keyring = keyring;
    bench.config.connector_runtime = Arc::new(ConnectorRuntimeConfig {
        official_google: Some(double.google_test_client()),
        notion: NotionConnectorEndpointConfig {
            api_base_url: format!("{}/notion/v1", double.base_url),
            notion_version: "2022-06-28".to_owned(),
            security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
            timeouts: HttpTimeouts::default(),
        },
        ..ConnectorRuntimeConfig::default()
    });
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    let scoped_a = bench
        .connect_caps(&handle, ClientKind::Cli, vec!["scope:a"])
        .await;

    for (idx, (pid, name)) in [(proj_a, "Conn A"), (proj_b, "Conn B")]
        .into_iter()
        .enumerate()
    {
        let env = cmd_env(
            &cli,
            0x400 + u128::try_from(idx).unwrap(),
            Some(pid),
            pid.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({"name": name, "weight": 1}),
        );
        cli.send_command(&env).await.unwrap();
    }

    // Seed secret actif & ressource locale capturée dans le store
    let res_a_id = String::from("res-doc-a");
    let res_b_id = String::from("res-doc-b");
    let snap_a_id = String::from("snap-doc-a-0");
    let snap_b_id = String::from("snap-doc-b-0");

    drop(scoped_a);
    drop(cli);
    handle
        .shutdown_graceful("amorçage connecteurs")
        .await
        .unwrap();

    let acc_agg = Uuid::from_u128(0x4200_0001);
    let acc_id = acc_agg.to_string();
    let (obj_hash_a, obj_hash_b, len_a, len_b) = {
        let cfg = bench.store_config();
        let sa = snap_a_id.clone();
        let sb = snap_b_id.clone();
        let sec = sec_ref_id.clone();
        let acc_target = acc_id.clone();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            let bytes_a = b"# Spec A\nArchitecture sans secret\n";
            let bytes_b = b"# Spec B\nHors scope A\n";
            let obj_hash_a =
                stage_cas_object(&store, bytes_a, "text/markdown", "connector_snapshot", &sa);
            let obj_hash_b =
                stage_cas_object(&store, bytes_b, "text/markdown", "connector_snapshot", &sb);
            let len_a = i64::try_from(bytes_a.len()).unwrap();
            let len_b = i64::try_from(bytes_b.len()).unwrap();
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    tx.execute(
                        "INSERT INTO secret_references(
                            secret_ref_id, opaque_secret_ref, namespace, purpose, secret_kind,
                            target_kind, target_id, scope_kind, scope_id, backend_kind,
                            status, revision, created_at_ms, updated_at_ms
                         ) VALUES(?1, ?1, 'connectors', 'connector_auth', 'api_token', 'connector', ?2, 'user', 'default', 'local_keyring', 'active', 1, ?3, ?3)",
                        rusqlite::params![sec, acc_target, now.as_i64()],
                    )?;
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
            (obj_hash_a, obj_hash_b, len_a, len_b)
        })
        .await
        .unwrap()
    };

    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    let mut scoped_a = bench
        .connect_caps(&handle, ClientKind::Cli, vec!["scope:a"])
        .await;

    // 1. ConnectAccount PKCE ouvert -> GetAccountConnection -> CancelAccountConnection
    let pkce_agg = Uuid::from_u128(0x4100_0001);
    let conn_pkce = cmd_env(
        &cli,
        0x410,
        None,
        pkce_agg,
        Revision::INITIAL,
        "ConnectAccount",
        json!({
            "provider": "google_drive",
            "client_profile": "ovpt_official",
            "requested_scopes": ["drive.readonly"],
            "pkce": true
        }),
    );
    let r_pkce = cli.send_command(&conn_pkce).await.unwrap();
    let conn_pkce_id = format!("conn-{pkce_agg}");
    assert_eq!(r_pkce.state, ReceiptState::Completed);

    let conn_proj: AccountConnectionProjection = serde_json::from_value(
        cli.query(&query_env(
            0x411,
            None,
            "GetAccountConnection",
            json!({"connection_id": conn_pkce_id}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(conn_proj.state).unwrap(),
        serde_json::to_value(AccountConnectionState::UserActionRequired).unwrap()
    );
    let consent_url = conn_proj.consent_url.as_deref().unwrap();
    assert!(consent_url.starts_with(&format!("{}/google/oauth2/v2/auth", double.base_url)));
    assert!(consent_url.contains("client_id=test-3bd-google-client"));
    assert!(consent_url.contains("code_challenge="));
    assert!(consent_url.contains("code_challenge_method=S256"));
    assert!(consent_url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A"));
    assert!(!consent_url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A0%2F"));
    let redirect_encoded = consent_url
        .split("redirect_uri=http%3A%2F%2F127.0.0.1%3A")
        .nth(1)
        .unwrap();
    let bound_port: u16 = redirect_encoded
        .split("%2F")
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(bound_port > 0);
    assert!(consent_url.contains("state="));
    assert!(!consent_url.contains("code_verifier"));

    // ScopeDenied pour scoped_a sur GetAccountConnection
    assert_query_ipc_error(
        scoped_a
            .query(&query_env(
                0x4111,
                None,
                "GetAccountConnection",
                json!({"connection_id": conn_pkce_id}),
            ))
            .await,
        ErrorCode::ScopeDenied,
    );

    let cancel_pkce = cmd_env(
        &cli,
        0x412,
        None,
        pkce_agg,
        Revision::new(1),
        "CancelAccountConnection",
        json!({"connection_id": conn_pkce_id, "reason": "user_cancelled"}),
    );
    assert_eq!(
        cli.send_command(&cancel_pkce).await.unwrap().state,
        ReceiptState::Completed
    );
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", bound_port))
            .await
            .is_err(),
        "CancelAccountConnection doit fermer le port loopback"
    );

    // 2. ConnectAccount via secret_ref actif -> compte immédiatement `active` + replay idempotent
    let acc_agg = Uuid::from_u128(0x4200_0001);
    let acc_id = acc_agg.to_string();
    let conn_secret = cmd_env(
        &cli,
        0x420,
        None,
        acc_agg,
        Revision::INITIAL,
        "ConnectAccount",
        json!({
            "provider": "notion",
            "auth_mode": "secret_ref",
            "secret_ref_id": sec_ref_id,
            "requested_scopes": ["read_content"]
        }),
    );
    let r_acc = cli.send_command(&conn_secret).await.unwrap();
    assert_eq!(r_acc.state, ReceiptState::Completed);
    let mut conn_secret_replay = conn_secret.clone();
    conn_secret_replay.request_id = RequestId::from_u128(0x4201);
    assert_eq!(cli.send_command(&conn_secret_replay).await.unwrap(), r_acc);

    // Rejet champ inconnu sur DTO fermé
    assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x4202,
            None,
            Uuid::new_v4(),
            Revision::INITIAL,
            "ConnectAccount",
            json!({"provider": "notion", "access_token": "raw-token-forbidden"}),
        ))
        .await,
        ErrorCode::InvalidArgument,
    );

    // 3. ListConnectorAccounts & GetConnectorAccount
    let list_acc: ListConnectorAccountsResponse = serde_json::from_value(
        cli.query(&query_env(0x421, None, "ListConnectorAccounts", json!({})))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(list_acc.items.len(), 1);
    assert_eq!(list_acc.items[0].account_id, acc_id);

    let acc_proj: ConnectorAccountProjection = serde_json::from_value(
        cli.query(&query_env(
            0x422,
            None,
            "GetConnectorAccount",
            json!({"connector_account_id": acc_id}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(acc_proj.status, ConnectorAccountState::Active);
    assert_eq!(acc_proj.provider, ConnectorProviderKind::Notion);

    // 4. TestConnectorAccount (`active` car secret actif lié)
    let test_acc = cmd_env(
        &cli,
        0x423,
        None,
        acc_agg,
        Revision::new(1),
        "TestConnectorAccount",
        json!({"connector_account_id": acc_id, "provider": "notion", "bounded_check": true, "max_items": 5}),
    );
    let r_test = cli.send_command(&test_acc).await.unwrap();
    assert_eq!(r_test.state, ReceiptState::Completed);

    // Matérialisation de deux ressources + snapshots (res_a affectée à proj_a, res_b à proj_b)
    drop(scoped_a);
    drop(cli);
    handle.shutdown_graceful("seed resources").await.unwrap();
    {
        let cfg = bench.store_config();
        let acc_ref = acc_id.clone();
        let ra = res_a_id.clone();
        let rb = res_b_id.clone();
        let sa = snap_a_id.clone();
        let sb = snap_b_id.clone();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    for (rid, sid, title, hash, len) in [
                        (&ra, &sa, "Spec Architecture A", obj_hash_a, len_a),
                        (&rb, &sb, "Spec Confidentielle B", obj_hash_b, len_b),
                    ] {
                        tx.execute(
                            "INSERT INTO connector_resources(
                                resource_id, connector_account_id, provider_kind, resource_kind,
                                provider_object_id, container_id, title, mime_type, parent_refs_json,
                                capabilities_json, access_state, permissions_observed_at_ms, updated_at_ms
                             ) VALUES(?1, ?2, 'notion', 'page', ?3, 'ws-1', ?4, 'text/markdown', '[]', '[\"preview\"]', 'accessible', ?5, ?5)",
                            rusqlite::params![rid, acc_ref, format!("ext-{rid}"), title, now.as_i64()],
                        )?;
                        tx.execute(
                            "INSERT INTO connector_resource_snapshots(
                                snapshot_id, resource_id, connector_account_id, auth_generation,
                                revision_ref, content_hash, extraction_version, capture_consistency,
                                byte_count, observed_at_ms
                             ) VALUES(?1, ?2, ?3, 1, 'rev-0', ?4, 'md.v1', 'immutable_version_coherent', ?5, ?6)",
                            rusqlite::params![sid, rid, acc_ref, hash.as_prefixed_str(), len, now.as_i64()],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    let mut scoped_a = bench
        .connect_caps(&handle, ClientKind::Cli, vec!["scope:a"])
        .await;

    // 5. AssignResource (res_a -> proj_a, res_b -> proj_b) & AssignDocumentScope -> proj_a
    let assign_a_id = Uuid::from_u128(0x4300_0001);
    cli.send_command(&cmd_env(
        &cli,
        0x430,
        Some(proj_a),
        assign_a_id,
        Revision::INITIAL,
        "AssignResource",
        json!({
            "connector_account_id": acc_id,
            "resource_id": res_a_id,
            "owner_type": "project",
            "owner_id": proj_a,
            "access_mode": "read_only",
            "revision_policy": "latest_at_activation"
        }),
    ))
    .await
    .unwrap();

    let assign_b_id = Uuid::from_u128(0x4300_0002);
    cli.send_command(&cmd_env(
        &cli,
        0x431,
        Some(proj_b),
        assign_b_id,
        Revision::INITIAL,
        "AssignResource",
        json!({
            "connector_account_id": acc_id,
            "resource_id": res_b_id,
            "owner_type": "project",
            "owner_id": proj_b,
            "access_mode": "read_only",
            "revision_policy": "latest_at_activation"
        }),
    ))
    .await
    .unwrap();

    let scope_assign_id = Uuid::from_u128(0x4300_0003);
    cli.send_command(&cmd_env(
        &cli,
        0x432,
        Some(proj_a),
        scope_assign_id,
        Revision::INITIAL,
        "AssignDocumentScope",
        json!({
            "connector_account_id": acc_id,
            "root": "/Specs",
            "access_mode": "read_only"
        }),
    ))
    .await
    .unwrap();

    // RemoveAssignment sur l'affectation scope pour qu'elle ne reste plus qu'assign_a sur proj_a
    cli.send_command(&cmd_env(
        &cli,
        0x433,
        Some(proj_a),
        scope_assign_id,
        Revision::new(1),
        "RemoveAssignment",
        json!({"assignment_id": scope_assign_id.to_string(), "reason": "nettoyage test"}),
    ))
    .await
    .unwrap();

    // ScopeDenied si scoped_a essaie d'affecter res_b sur proj_b
    assert_ipc_error(
        scoped_a
            .send_command(&cmd_env(
                &scoped_a,
                0x434,
                Some(proj_b),
                Uuid::new_v4(),
                Revision::INITIAL,
                "AssignResource",
                json!({
                    "connector_account_id": acc_id,
                    "resource_id": res_b_id,
                    "owner_type": "project",
                    "owner_id": proj_b,
                    "access_mode": "read_only",
                    "revision_policy": "latest_at_activation"
                }),
            ))
            .await,
        ErrorCode::ScopeDenied,
    );

    // 6. BrowseResources, SearchResources, GetResource, PreviewResource (+ confinement proj_a)
    let browsed: BrowseResourcesResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x440,
                Some(proj_a),
                "BrowseResources",
                json!({"connector_account_id": acc_id}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(browsed.items.len(), 1);
    assert_eq!(browsed.items[0].resource_id, res_a_id);

    let searched: SearchResourcesResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x441,
                Some(proj_a),
                "SearchResources",
                json!({"query": "Spec"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(searched.items.len(), 1);
    assert_eq!(searched.items[0].resource_id, res_a_id);

    let got_res: ConnectorResourceProjection = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x442,
                Some(proj_a),
                "GetResource",
                json!({"resource_id": res_a_id}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(got_res.resource_id, res_a_id);

    // res_b appartient uniquement à proj_b -> refusé à scoped_a sans fuite d'oracle
    assert_query_ipc_error(
        scoped_a
            .query(&query_env(
                0x4421,
                Some(proj_a),
                "GetResource",
                json!({"resource_id": res_b_id}),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );

    let preview: PreviewResourceResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x443,
                Some(proj_a),
                "PreviewResource",
                json!({"resource_id": res_a_id, "max_bytes": 12}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert!(preview.truncated);
    assert_eq!(preview.preview_text.as_deref(), Some("# Spec A\nArc"));

    // 7. RefreshResource & ConfigureWatch (+ replay)
    let r_ref = cli
        .send_command(&cmd_env(
            &cli,
            0x450,
            Some(proj_a),
            acc_agg,
            Revision::INITIAL,
            "RefreshResource",
            json!({"connector_account_id": acc_id, "resource_id": res_a_id, "mode": "snapshot_refresh"}),
        ))
        .await
        .unwrap();
    assert_eq!(r_ref.state, ReceiptState::Completed);

    let watch_id = Uuid::from_u128(0x4510_0001);
    let r_watch = cli
        .send_command(&cmd_env(
            &cli,
            0x451,
            None,
            watch_id,
            Revision::INITIAL,
            "ConfigureWatch",
            json!({
                "connector_account_id": acc_id,
                "scope": {"container_id": "ws-1"},
                "poll_interval_s": 60,
                "state": "active"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_watch.state, ReceiptState::Completed);

    // 8. DisconnectAccount (`local_and_remote`) -> révocation en cascade + blocage lectures futures
    // Révision du compte = 2 après TestConnectorAccount
    let disc = cmd_env(
        &cli,
        0x460,
        None,
        acc_agg,
        Revision::new(2),
        "DisconnectAccount",
        json!({
            "connector_account_id": acc_id,
            "revocation": "local_and_remote",
            "reason": "fin de mandat"
        }),
    );
    let r_disc = cli.send_command(&disc).await.unwrap();
    assert_eq!(r_disc.state, ReceiptState::Completed);

    let mut disc_replay = disc.clone();
    disc_replay.request_id = RequestId::from_u128(0x4601);
    assert_eq!(cli.send_command(&disc_replay).await.unwrap(), r_disc);

    // Compte déconnecté interdit en BrowseResources / GetResource / RefreshResource
    assert_query_ipc_error(
        cli.query(&query_env(
            0x461,
            None,
            "BrowseResources",
            json!({"connector_account_id": acc_id}),
        ))
        .await,
        ErrorCode::CapabilityDenied,
    );
    assert_query_ipc_error(
        cli.query(&query_env(
            0x462,
            None,
            "GetResource",
            json!({"resource_id": res_a_id}),
        ))
        .await,
        ErrorCode::CapabilityDenied,
    );
    assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x463,
            None,
            acc_agg,
            Revision::INITIAL,
            "RefreshResource",
            json!({"connector_account_id": acc_id, "resource_id": res_a_id}),
        ))
        .await,
        ErrorCode::CapabilityDenied,
    );

    drop(scoped_a);
    drop(cli);
    handle
        .shutdown_graceful("vérification cascade SQLite")
        .await
        .unwrap();

    // Vérification durable de la cascade dans SQLite
    let cfg = bench.store_config();
    let (assign_state, watch_state, sec_status, sec_remote): (String, String, String, String) =
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            let res = store
                .read_snapshot(move |conn, _| {
                    let a_st: String = conn.query_row(
                        "SELECT state FROM connector_assignments WHERE assignment_id = ?1",
                        [assign_a_id.to_string()],
                        |r| r.get(0),
                    )?;
                    let w_st: String = conn.query_row(
                        "SELECT state FROM connector_watches WHERE watch_id = ?1",
                        [watch_id.to_string()],
                        |r| r.get(0),
                    )?;
                    let (s_st, s_rem): (String, String) = conn.query_row(
                        "SELECT status, remote_revocation_state FROM secret_references WHERE secret_ref_id = ?1",
                        [sec_ref_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    Ok((a_st, w_st, s_st, s_rem))
                })
                .unwrap();
            store.shutdown().unwrap();
            res
        })
        .await
        .unwrap();
    assert_eq!(assign_state, "access_revoked");
    assert_eq!(watch_state, "paused");
    assert_eq!(sec_status, "revoked_local");
    assert_eq!(sec_remote, "pending");

    let cfg = bench.store_config();
    let replay_leak: i64 = tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(cfg).unwrap();
        let cnt: i64 = store
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM object_references WHERE owner_kind = 'ipc_wire_replay'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        store.shutdown().unwrap();
        cnt
    })
    .await
    .unwrap();
    assert_eq!(replay_leak, 0, "aucun hack ipc_wire_replay ne doit exister");
}

// ============================================================================
// TEST 5 : Durcissements revue (E4, B1, B3, B4, M1, E1, M4, S2 non-oracle)
// ============================================================================

#[tokio::test]
async fn t_3b_d_05_review_guards_scopes_exports_and_redaction() {
    let proj_a = ProjectId::from_u128(0x50A1);
    let proj_b = ProjectId::from_u128(0x50B2);
    let bench = TestBench::new("w3bd-rev5", proj_a);
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;

    for (idx, pid) in [proj_a, proj_b].into_iter().enumerate() {
        let env = cmd_env(
            &cli,
            0x5000 + u128::try_from(idx).unwrap(),
            Some(pid),
            pid.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({"name": format!("RevProj-{idx}"), "weight": 1}),
        );
        cli.send_command(&env).await.unwrap();
    }

    let auth_gen = cli.hello().authority_generation;
    let disc_a = DiscoveryReceiptId::from_u128(0x50D1);
    let disc_b = DiscoveryReceiptId::from_u128(0x50D2);
    drop(cli);
    handle.shutdown_graceful("seed rev5").await.unwrap();

    {
        let cfg = bench.store_config();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            seed_discovery_receipt(&store, disc_a, proj_a, auth_gen);
            seed_discovery_receipt(&store, disc_b, proj_b, auth_gen);
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    let mut scoped_a = bench
        .connect_caps(&handle, ClientKind::Cli, vec!["scope:a"])
        .await;

    // 1. E4 : StaleAuthorityGeneration DOIT primer sur aggregate_id nul et champs invalides
    let mut stale_nil_cmd = cmd_env(
        &cli,
        0x5101,
        Some(proj_a),
        Uuid::nil(),
        Revision::INITIAL,
        "CreateRoleDraft",
        json!({}),
    );
    stale_nil_cmd.authority_generation =
        unleash_domain::AuthorityGeneration::from_u128(0xDEAD_BEEF);
    let e1 = assert_ipc_error(
        cli.send_command(&stale_nil_cmd).await,
        ErrorCode::StaleFence,
    );
    assert_eq!(e1.reason_code, Some(ReasonCode::StaleAuthorityGeneration));

    let mut stale_conn_cmd = cmd_env(
        &cli,
        0x5102,
        None,
        Uuid::nil(),
        Revision::INITIAL,
        "ConnectAccount",
        json!({}),
    );
    stale_conn_cmd.authority_generation =
        unleash_domain::AuthorityGeneration::from_u128(0xDEAD_BEEF);
    let e2 = assert_ipc_error(
        cli.send_command(&stale_conn_cmd).await,
        ErrorCode::StaleFence,
    );
    assert_eq!(e2.reason_code, Some(ReasonCode::StaleAuthorityGeneration));

    let mut stale_watch_cmd = cmd_env(
        &cli,
        0x5103,
        None,
        Uuid::new_v4(),
        Revision::INITIAL,
        "ConfigureWatch",
        json!({"connector_account_id": "", "scope": {}, "poll_interval_s": 1}),
    );
    stale_watch_cmd.authority_generation =
        unleash_domain::AuthorityGeneration::from_u128(0xDEAD_BEEF);
    let e3 = assert_ipc_error(
        cli.send_command(&stale_watch_cmd).await,
        ErrorCode::StaleFence,
    );
    assert_eq!(e3.reason_code, Some(ReasonCode::StaleAuthorityGeneration));

    // 2. B4 : Aucun écho de chaîne client non bornée dans les erreurs
    let sentinel = "DO_NOT_ECHO_CLIENT_SENTINEL_999";
    let echo_err = assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x5104,
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "ExportBundle",
            json!({
                "target_ref": {"kind": sentinel, "id": sentinel},
                "format": "json"
            }),
        ))
        .await,
        ErrorCode::InvalidArgument,
    );
    assert!(!echo_err.message.contains(sentinel));

    let q_echo_err = assert_query_ipc_error(
        cli.query(&query_env(
            0x5105,
            Some(proj_a),
            "GetIntegration",
            json!({"candidate_id": sentinel}),
        ))
        .await,
        ErrorCode::NotFoundOrHidden,
    );
    assert!(!q_echo_err.message.contains(sentinel));

    // 3. E4 Strict expected_revision sur PublishRoleVersion & DeprecateRoleVersion
    let skill_dep_draft = Uuid::from_u128(0x5201);
    cli.send_command(&cmd_env(
        &cli,
        0x5201,
        Some(proj_a),
        skill_dep_draft,
        Revision::INITIAL,
        "CreateSkillDraft",
        json!({
            "skill_id": "skill.dep",
            "scope_kind": "project",
            "content": serde_json::to_string(&json!({
                "title": "Dep Skill",
                "instructions_markdown": "Instructions dep",
                "contract": {},
                "permissions": [],
                "dependencies": [],
                "metadata": {"token": "Bearer secret-dep-token-1234"}
            })).unwrap()
        }),
    ))
    .await
    .unwrap();
    let val_dep = cli
        .send_command(&cmd_env(
            &cli,
            0x5202,
            Some(proj_a),
            skill_dep_draft,
            Revision::new(1),
            "ValidateSkill",
            json!({"draft_id": skill_dep_draft.to_string()}),
        ))
        .await
        .unwrap();
    let eval_dep = val_dep
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap()
        .to_owned();
    let pub_skill_res = cli
        .send_command(&cmd_env(
            &cli,
            0x5203,
            Some(proj_a),
            skill_dep_draft,
            val_dep.new_revision,
            "PublishSkillVersion",
            json!({
                "draft_id": skill_dep_draft.to_string(),
                "evaluation_report_id": eval_dep,
                "discovery_receipt_id": disc_a,
                "reason": "dep pub"
            }),
        ))
        .await
        .unwrap();
    let skill_dep_ver = pub_skill_res
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("registry-version:")
        .unwrap()
        .to_owned();

    let role_draft_id = Uuid::from_u128(0x5210);
    cli.send_command(&cmd_env(
        &cli,
        0x5210,
        Some(proj_a),
        role_draft_id,
        Revision::INITIAL,
        "CreateRoleDraft",
        json!({
            "role_id": "role.bundle.parent",
            "scope_kind": "project",
            "skills": [skill_dep_ver],
            "content": serde_json::to_string(&json!({
                "title": "Parent Role",
                "instructions_markdown": "Parent instructions\n-----BEGIN RSA PRIVATE KEY-----\nABC\n-----END RSA PRIVATE KEY-----",
                "contract": {},
                "permissions": [],
                "dependencies": [skill_dep_ver],
                "metadata": {"private_key": "Bearer sk-pem-test"}
            })).unwrap()
        }),
    ))
    .await
    .unwrap();
    let val_role = cli
        .send_command(&cmd_env(
            &cli,
            0x5211,
            Some(proj_a),
            role_draft_id,
            Revision::new(1),
            "ValidateRole",
            json!({"draft_id": role_draft_id.to_string()}),
        ))
        .await
        .unwrap();
    let eval_role = val_role
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap()
        .to_owned();

    // expected_revision obsolète (0 au lieu de 1) -> RevisionConflict
    assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x5212,
            Some(proj_a),
            role_draft_id,
            Revision::INITIAL,
            "PublishRoleVersion",
            json!({
                "draft_id": role_draft_id.to_string(),
                "evaluation_report_id": eval_role,
                "discovery_receipt_id": disc_a,
                "reason": "stale rev"
            }),
        ))
        .await,
        ErrorCode::RevisionConflict,
    );

    let r_pub_role = cli
        .send_command(&cmd_env(
            &cli,
            0x5213,
            Some(proj_a),
            role_draft_id,
            val_role.new_revision,
            "PublishRoleVersion",
            json!({
                "draft_id": role_draft_id.to_string(),
                "evaluation_report_id": eval_role,
                "discovery_receipt_id": disc_a,
                "reason": "good publish"
            }),
        ))
        .await
        .unwrap();
    let role_ver_str = r_pub_role
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("registry-version:")
        .unwrap()
        .to_owned();
    let role_ver_proj: RegistryVersionProjection = serde_json::from_value(
        cli.query(&query_env(
            0x5214,
            Some(proj_a),
            "GetRoleVersion",
            json!({"registry_version_id": r_pub_role.aggregate_id}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();

    // 4. Brouillon & version en proj_b : non-oracle `NotFoundOrHidden` pour scoped_a
    let draft_b = Uuid::from_u128(0x5220);
    cli.send_command(&cmd_env(
        &cli,
        0x5220,
        Some(proj_b),
        draft_b,
        Revision::INITIAL,
        "CreateRoleDraft",
        json!({"role_id": "role.b.secret", "scope_kind": "project", "content": "B"}),
    ))
    .await
    .unwrap();
    let val_b = cli
        .send_command(&cmd_env(
            &cli,
            0x5221,
            Some(proj_b),
            draft_b,
            Revision::new(1),
            "ValidateRole",
            json!({"draft_id": draft_b.to_string()}),
        ))
        .await
        .unwrap();
    let eval_b = val_b
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap()
        .to_owned();

    assert_query_ipc_error(
        scoped_a
            .query(&query_env(
                0x5222,
                None,
                "GetRoleDraft",
                json!({"draft_id": draft_b.to_string()}),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );
    assert_query_ipc_error(
        scoped_a
            .query(&query_env(
                0x5223,
                None,
                "GetEvaluationReport",
                json!({"evaluation_report_id": eval_b}),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );

    // 5. E1 ExportBundle : version/digest/scope_kind/include_dependencies + formats markdown & html + rédaction
    let ver_mismatch = assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x5301,
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "ExportBundle",
            json!({
                "target_ref": {
                    "kind": "role",
                    "id": role_ver_str,
                    "version": "99",
                    "digest": role_ver_proj.content_hash
                },
                "format": "json"
            }),
        ))
        .await,
        ErrorCode::RevisionConflict,
    );
    assert_eq!(
        ver_mismatch.reason_code,
        Some(ReasonCode::PublicationConflict)
    );

    let r_bnd_md = cli
        .send_command(&cmd_env(
            &cli,
            0x5302,
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "ExportBundle",
            json!({
                "target_ref": {
                    "kind": "role",
                    "id": role_ver_str,
                    "version": "1",
                    "digest": role_ver_proj.content_hash
                },
                "format": "markdown",
                "scope_kind": "project",
                "include_dependencies": true
            }),
        ))
        .await
        .unwrap();
    let md_hash: Sha256Digest = r_bnd_md
        .result_ref
        .as_deref()
        .unwrap()
        .split(':')
        .skip(2)
        .collect::<Vec<_>>()
        .join(":")
        .parse()
        .unwrap();

    let r_bnd_no_deps = cli
        .send_command(&cmd_env(
            &cli,
            0x5303,
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "ExportBundle",
            json!({
                "target_ref": {"kind": "role", "id": role_ver_str},
                "format": "html",
                "include_dependencies": false
            }),
        ))
        .await
        .unwrap();
    let html_hash: Sha256Digest = r_bnd_no_deps
        .result_ref
        .as_deref()
        .unwrap()
        .split(':')
        .skip(2)
        .collect::<Vec<_>>()
        .join(":")
        .parse()
        .unwrap();

    // 6. ExportReport : include_evidence_refs=false vs true + ListReports pagination post-ACL
    let rep_a1 = cli
        .send_command(&cmd_env(
            &cli,
            0x5310,
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({"subject": {"kind": "project", "id": proj_a}, "format": "json"}),
        ))
        .await
        .unwrap()
        .result_ref
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();
    let rep_b = cli
        .send_command(&cmd_env(
            &cli,
            0x5311,
            Some(proj_b),
            Uuid::new_v4(),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({"subject": {"kind": "project", "id": proj_b}, "format": "json"}),
        ))
        .await
        .unwrap()
        .result_ref
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();
    let rep_a2 = cli
        .send_command(&cmd_env(
            &cli,
            0x5312,
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({"subject": {"kind": "project", "id": proj_a}, "format": "json"}),
        ))
        .await
        .unwrap()
        .result_ref
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();

    // Non-oracle ExportReport cross-project
    assert_ipc_error(
        scoped_a
            .send_command(&cmd_env(
                &scoped_a,
                0x5313,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "ExportReport",
                json!({"report_id": rep_b, "format": "json"}),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );

    let r_exp_no_refs = cli
        .send_command(&cmd_env(
            &cli,
            0x5314,
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "ExportReport",
            json!({"report_id": rep_a1, "format": "json", "include_evidence_refs": false}),
        ))
        .await
        .unwrap();
    let exp_no_refs_hash: Sha256Digest = r_exp_no_refs
        .result_ref
        .as_deref()
        .unwrap()
        .split(':')
        .skip(2)
        .collect::<Vec<_>>()
        .join(":")
        .parse()
        .unwrap();

    // Pagination post-ACL ListReports (proj_b au milieu ignoré)
    let page1: ListReportsResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x5315,
                None,
                "ListReports",
                json!({"page_size": 1}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(page1.items.len(), 1);
    assert!(page1.next_cursor.is_some());
    let page2: ListReportsResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x5316,
                None,
                "ListReports",
                json!({"page_size": 1, "opaque_cursor": page1.next_cursor}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(page2.items.len(), 1);
    assert!(page2.next_cursor.is_none());
    let returned_ids: HashSet<String> = [
        page1.items[0].report_id.clone(),
        page2.items[0].report_id.clone(),
    ]
    .into_iter()
    .collect();
    assert_eq!(returned_ids, HashSet::from([rep_a1, rep_a2]));

    drop(scoped_a);
    drop(cli);
    handle
        .shutdown_graceful("verify exports rev5")
        .await
        .unwrap();

    let cfg = bench.store_config();
    let (md_text, html_text, exp_no_refs_text) = tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(cfg).unwrap();
        let md_text =
            String::from_utf8(store.read_verified_object_bytes(md_hash).unwrap()).unwrap();
        let html_text =
            String::from_utf8(store.read_verified_object_bytes(html_hash).unwrap()).unwrap();
        let exp_no_refs_text =
            String::from_utf8(store.read_verified_object_bytes(exp_no_refs_hash).unwrap()).unwrap();
        store.shutdown().unwrap();
        (md_text, html_text, exp_no_refs_text)
    })
    .await
    .unwrap();

    // Vérifier rédaction + formats ExportBundle et include_evidence_refs=false
    assert!(!md_text.contains("secret-dep-token-1234"));
    assert!(!md_text.contains("BEGIN RSA PRIVATE KEY"));
    assert!(md_text.contains("[REDACTED]"));
    assert!(md_text.contains("REDACTED_PRIVATE_KEY"));
    assert!(
        md_text.contains("Dep Skill"),
        "dépendance transitive résolue requise dans bundle"
    );
    let md_env: Value = serde_json::from_str(&md_text).unwrap();
    assert_eq!(md_env["dependencies"].as_array().unwrap().len(), 1);
    assert!(
        md_env["bundle_content"]
            .as_str()
            .unwrap()
            .contains("```json")
    );

    let html_env: Value = serde_json::from_str(&html_text).unwrap();
    assert_eq!(
        html_env["dependencies"].as_array().unwrap().len(),
        0,
        "include_dependencies=false doit exclure les deps résolues"
    );
    assert!(
        html_env["bundle_content"]
            .as_str()
            .unwrap()
            .contains("<!doctype html>")
    );
    assert!(
        !html_text.contains("Dep Skill"),
        "include_dependencies=false ne doit pas Embarquer le document de dep"
    );

    let exp_doc: Value = serde_json::from_str(&exp_no_refs_text).unwrap();
    assert_eq!(exp_doc["include_evidence_refs"], false);
    assert_eq!(exp_doc["evidence_refs"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn t_3b_d_06_connector_pkce_scopes_pagination_and_freezes() {
    let proj_a = ProjectId::from_u128(0x60A1);
    let proj_b = ProjectId::from_u128(0x60B2);
    let acc_mcp_uuid = Uuid::from_u128(0x6100_0001);
    let acc_mcp_id = acc_mcp_uuid.to_string();
    let sec_mcp = String::from("sec-mcp-01");
    let sec_wrong = String::from("sec-wrong-target");
    let watch_id = Uuid::from_u128(0x6200_0001);

    let double = TestConnectorHttpDouble::start().await;
    let keyring = Arc::new(LocalSecureKeyring::new());
    keyring
        .store(
            &SecretRef::new(&sec_mcp).unwrap(),
            SecretString::new("secret_3bd_mcp_06".into()),
        )
        .unwrap();
    let mut bench = TestBench::new("w3bd-conn6", proj_a);
    bench.config.provider_keyring = keyring;
    bench.config.connector_runtime = Arc::new(ConnectorRuntimeConfig {
        mcp_probe: Some(McpAccountProbeConfig {
            probe_url: format!("{}/mcp/probe", double.base_url),
            security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
            timeouts: HttpTimeouts::default(),
        }),
        ..ConnectorRuntimeConfig::default()
    });
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;

    for (idx, pid) in [proj_a, proj_b].into_iter().enumerate() {
        cli.send_command(&cmd_env(
            &cli,
            0x6000 + u128::try_from(idx).unwrap(),
            Some(pid),
            pid.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({"name": format!("ConnProj-{idx}"), "weight": 1}),
        ))
        .await
        .unwrap();
    }

    drop(cli);
    handle.shutdown_graceful("seed conn6").await.unwrap();

    // Seed secrets + ressources /ws-1 (markdown) et /ws-2 (plain) + 1 connexion ouverte sur acc_mcp
    {
        let cfg = bench.store_config();
        let acc_ref = acc_mcp_id.clone();
        let sec_m = sec_mcp.clone();
        let sec_w = sec_wrong.clone();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            let h1 = stage_cas_object(&store, b"# WS1 Spec", "text/markdown", "snap", "s1");
            let h2 = stage_cas_object(&store, b"WS2 Note", "text/plain", "snap", "s2");
            let h3 = stage_cas_object(&store, b"# WS1 Spec 2", "text/markdown", "snap", "s3");
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    tx.execute(
                        "INSERT INTO secret_references(
                            secret_ref_id, opaque_secret_ref, namespace, purpose, secret_kind,
                            target_kind, target_id, scope_kind, scope_id, backend_kind,
                            status, revision, created_at_ms, updated_at_ms
                         ) VALUES(?1, ?1, 'connectors', 'connector_auth', 'api_token', 'connector', ?2, 'user', 'default', 'local_keyring', 'active', 1, ?3, ?3)",
                        rusqlite::params![sec_m, acc_ref, now.as_i64()],
                    )?;
                    tx.execute(
                        "INSERT INTO secret_references(
                            secret_ref_id, opaque_secret_ref, namespace, purpose, secret_kind,
                            target_kind, target_id, scope_kind, scope_id, backend_kind,
                            status, revision, created_at_ms, updated_at_ms
                         ) VALUES(?1, ?1, 'connectors', 'connector_auth', 'api_token', 'connector', 'other-account', 'user', 'default', 'local_keyring', 'active', 1, ?2, ?2)",
                        rusqlite::params![sec_w, now.as_i64()],
                    )?;
                    Ok(())
                })
                .unwrap();

            // Après ConnectAccount on insère les ressources ; on retourne store clean
            let _ = (h1, h2, h3);
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;

    // 1. Secret bound to wrong target_id -> CapabilityDenied (aucun secret orphelin)
    assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x6101,
            None,
            acc_mcp_uuid,
            Revision::INITIAL,
            "ConnectAccount",
            json!({
                "provider": "mcp",
                "auth_mode": "secret_ref",
                "secret_ref_id": sec_wrong
            }),
        ))
        .await,
        ErrorCode::CapabilityDenied,
    );

    // 2. ConnectAccount MCP valide + expected_revision strict sur ConfigureWatch
    cli.send_command(&cmd_env(
        &cli,
        0x6102,
        None,
        acc_mcp_uuid,
        Revision::INITIAL,
        "ConnectAccount",
        json!({
            "provider": "mcp",
            "auth_mode": "secret_ref",
            "secret_ref_id": sec_mcp
        }),
    ))
    .await
    .unwrap();

    assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x6103,
            None,
            watch_id,
            Revision::new(1),
            "ConfigureWatch",
            json!({
                "connector_account_id": acc_mcp_id,
                "scope": {"container_id": "ws-1"},
                "poll_interval_s": 60
            }),
        ))
        .await,
        ErrorCode::RevisionConflict,
    );
    cli.send_command(&cmd_env(
        &cli,
        0x6104,
        None,
        watch_id,
        Revision::INITIAL,
        "ConfigureWatch",
        json!({
            "connector_account_id": acc_mcp_id,
            "scope": {"container_id": "ws-1"},
            "poll_interval_s": 60
        }),
    ))
    .await
    .unwrap();

    drop(cli);
    handle.shutdown_graceful("seed res conn6").await.unwrap();

    {
        let cfg = bench.store_config();
        let acc_ref = acc_mcp_id.clone();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            let h1 = stage_cas_object(&store, b"# WS1 Spec 1", "text/markdown", "snap", "s1");
            let h2 = stage_cas_object(&store, b"WS2 Note", "text/markdown", "snap", "s2");
            let h3 = stage_cas_object(&store, b"# WS1 Spec 2", "text/markdown", "snap", "s3");
            let h4 = stage_cas_object(&store, b"WS1 Text", "text/plain", "snap", "s4");
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    for (rid, sid, cont, title, mime, hash) in [
                        ("r-ws1-a", "s-ws1-a", "ws-1", "DocA", "text/markdown", h1),
                        ("r-ws2-b", "s-ws2-b", "ws-2", "DocB", "text/markdown", h2),
                        ("r-ws1-c", "s-ws1-c", "ws-1", "DocC", "text/markdown", h3),
                        ("r-ws1-d", "s-ws1-d", "ws-1", "DocD", "text/plain", h4),
                    ] {
                        tx.execute(
                            "INSERT INTO connector_resources(
                                resource_id, connector_account_id, provider_kind, resource_kind,
                                provider_object_id, container_id, title, mime_type, parent_refs_json,
                                capabilities_json, access_state, permissions_observed_at_ms, updated_at_ms
                             ) VALUES(?1, ?2, 'mcp', 'page', ?3, ?4, ?5, ?6, '[]', '[\"preview\"]', 'accessible', ?7, ?7)",
                            rusqlite::params![rid, acc_ref, format!("ext-{rid}"), cont, title, mime, now.as_i64()],
                        )?;
                        tx.execute(
                            "INSERT INTO connector_resource_snapshots(
                                snapshot_id, resource_id, connector_account_id, auth_generation,
                                revision_ref, content_hash, extraction_version, capture_consistency,
                                byte_count, observed_at_ms
                             ) VALUES(?1, ?2, ?3, 1, 'r1', ?4, 'md.v1', 'immutable_version_coherent', 10, ?5)",
                            rusqlite::params![sid, rid, acc_ref, hash.as_prefixed_str(), now.as_i64()],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    let mut scoped_a = bench
        .connect_caps(&handle, ClientKind::Cli, vec!["scope:a"])
        .await;

    // 3. AssignDocumentScope avec root="/ws-1" et filters={"mime_types": ["text/markdown"]}
    // -> ne doit matcher QUE r-ws1-a et r-ws1-c (exclut r-ws2-b hors root ET r-ws1-d mauvais mime_type !)
    let scope_id = Uuid::from_u128(0x6300_0001);
    cli.send_command(&cmd_env(
        &cli,
        0x6301,
        Some(proj_a),
        scope_id,
        Revision::INITIAL,
        "AssignDocumentScope",
        json!({
            "connector_account_id": acc_mcp_id,
            "root": "/ws-1",
            "filters": {"mime_types": ["text/markdown"]},
            "access_mode": "read_only"
        }),
    ))
    .await
    .unwrap();

    // AssignResource sur r-ws2-b -> proj_b (pour tester pagination post-ACL sans trou)
    cli.send_command(&cmd_env(
        &cli,
        0x6302,
        Some(proj_b),
        Uuid::from_u128(0x6300_0002),
        Revision::INITIAL,
        "AssignResource",
        json!({
            "connector_account_id": acc_mcp_id,
            "resource_id": "r-ws2-b",
            "owner_type": "project",
            "owner_id": proj_b,
            "access_mode": "read_only",
            "revision_policy": "latest_at_activation"
        }),
    ))
    .await
    .unwrap();

    // Pagination post-ACL page_size=1 sur BrowseResources : r-ws1-a puis r-ws1-c uniquement
    let br_p1: BrowseResourcesResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x6310,
                Some(proj_a),
                "BrowseResources",
                json!({"connector_account_id": acc_mcp_id, "page_size": 1}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(br_p1.items.len(), 1);
    assert_eq!(br_p1.items[0].resource_id, "r-ws1-a");
    assert!(br_p1.next_cursor.is_some());

    let br_p2: BrowseResourcesResponse = serde_json::from_value(
        scoped_a
            .query(&query_env(
                0x6311,
                Some(proj_a),
                "BrowseResources",
                json!({
                    "connector_account_id": acc_mcp_id,
                    "page_size": 1,
                    "opaque_cursor": br_p1.next_cursor
                }),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(br_p2.items.len(), 1);
    assert_eq!(br_p2.items[0].resource_id, "r-ws1-c");
    assert!(br_p2.next_cursor.is_none());

    // GetResource sur r-ws2-b et r-ws1-d refusé sans oracle (NotFoundOrHidden) à scoped_a
    for (qidx, hidden_rid) in ["r-ws2-b", "r-ws1-d"].into_iter().enumerate() {
        assert_query_ipc_error(
            scoped_a
                .query(&query_env(
                    0x6320 + u128::try_from(qidx).unwrap(),
                    Some(proj_a),
                    "GetResource",
                    json!({"resource_id": hidden_rid}),
                ))
                .await,
            ErrorCode::NotFoundOrHidden,
        );
    }

    // 4. DisconnectAccount Mcp avec local_and_remote -> remote_revocation_state = 'unsupported'
    cli.send_command(&cmd_env(
        &cli,
        0x6401,
        None,
        acc_mcp_uuid,
        Revision::new(1),
        "DisconnectAccount",
        json!({
            "connector_account_id": acc_mcp_id,
            "revocation": "local_and_remote"
        }),
    ))
    .await
    .unwrap();

    // 5. recovery_scope_freezes sur proj_a -> commandes refusées avec ResourceBusy/RecoveryInProgress
    drop(scoped_a);
    drop(cli);
    handle.shutdown_graceful("freeze test").await.unwrap();

    {
        let cfg = bench.store_config();
        let sec_m = sec_mcp.clone();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            let cap_hash = stage_cas_object(&store, b"{}", "application/json", "restore", "r1");
            let sec_remote: String = store
                .read_snapshot(|conn, _| {
                    Ok(conn.query_row(
                        "SELECT remote_revocation_state FROM secret_references WHERE secret_ref_id = ?1",
                        [&sec_m],
                        |r| r.get(0),
                    )?)
                })
                .unwrap();
            assert_eq!(sec_remote, "unsupported", "Mcp doit marquer remote_revocation_state='unsupported'");

            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let restore_id = Uuid::from_u128(0x6500_0001).to_string();
                    tx.execute(
                        "INSERT INTO restore_imports(
                            restore_id, command_receipt_id, backup_id,
                            source_authority_generation, target_authority_generation,
                            capsule_object_hash, coverage, state, frozen_scopes_json, revision
                         ) VALUES(?1, 'rcpt-rst-1', 'bkp-1', 'gen-old', 'gen-new', ?2, 'partial', 'activated', ?3, 1)",
                        rusqlite::params![
                            restore_id,
                            cap_hash.as_prefixed_str(),
                            json!([proj_a.to_string()]).to_string(),
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO recovery_scope_freezes(
                            scope_id, restore_id, reason, global_freeze, state, created_at_ms
                         ) VALUES(?1, ?2, 'test_freeze', 0, 'frozen', ?3)",
                        rusqlite::params![proj_a.to_string(), restore_id, now.as_i64()],
                    )?;
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    let freeze_err = assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x6502,
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "CreateRoleDraft",
            json!({"role_id": "role.frozen", "scope_kind": "project", "content": "x"}),
        ))
        .await,
        ErrorCode::ResourceBusy,
    );
    assert_eq!(freeze_err.reason_code, Some(ReasonCode::RecoveryInProgress));

    drop(cli);
    handle.shutdown_graceful("conn6 done").await.unwrap();
}

// ============================================================================
// Helpers Git locaux pour t_3b_d_03
// ============================================================================

async fn git_exec(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Unleash Test")
        .env("GIT_AUTHOR_EMAIL", "test@unleash.invalid")
        .env("GIT_COMMITTER_NAME", "Unleash Test")
        .env("GIT_COMMITTER_EMAIL", "test@unleash.invalid")
        .stdin(Stdio::null())
        .args(args)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

async fn setup_git_repo(repo: &Path) -> (String, String, String) {
    git_exec(repo, &["init", "-q", "-b", "main"]).await;
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git_exec(repo, &["add", "README.md"]).await;
    git_exec(repo, &["commit", "-q", "-m", "base"]).await;
    let old_oid = git_exec(repo, &["rev-parse", "HEAD"]).await;

    git_exec(repo, &["branch", "integration_ok", &old_oid]).await;
    git_exec(repo, &["branch", "integration_unk", &old_oid]).await;

    std::fs::write(repo.join("README.md"), "feature commit\n").unwrap();
    git_exec(repo, &["add", "README.md"]).await;
    git_exec(repo, &["commit", "-q", "-m", "feature"]).await;
    let new_oid = git_exec(repo, &["rev-parse", "HEAD"]).await;

    std::fs::write(repo.join("README.md"), "diverged commit\n").unwrap();
    git_exec(repo, &["add", "README.md"]).await;
    git_exec(repo, &["commit", "-q", "-m", "diverged"]).await;
    let diverge_oid = git_exec(repo, &["rev-parse", "HEAD"]).await;

    // Rester sur `main` pour que `refs/heads/integration_ok` ne soit pas checkout
    git_exec(repo, &["checkout", "-q", "main"]).await;
    (old_oid, new_oid, diverge_oid)
}

async fn read_git_ref_oid(repo: &Path, target_ref: &str) -> String {
    git_exec(repo, &["show-ref", "--verify", "--hash", target_ref]).await
}

fn seed_custom_discovery_receipt(
    store: &UnleashStore,
    disc_id: DiscoveryReceiptId,
    project_id: ProjectId,
    auth_gen: unleash_domain::AuthorityGeneration,
    decision: &str,
    cas_doc: &Value,
    valid_until_offset_ms: i64,
) {
    let query_id = Uuid::new_v4();
    let intent_id = Uuid::new_v4();
    let i_rcpt_id = Uuid::new_v4();
    let rcpt_id = Uuid::new_v4();
    let q_rcpt_id = Uuid::new_v4();
    let i_cmd_id = Uuid::new_v4();
    let d_cmd_id = Uuid::new_v4();
    let q_cmd_id = Uuid::new_v4();
    let bytes = canonicalize_to_vec(cas_doc).unwrap();
    let content_hash = stage_cas_object(
        store,
        &bytes,
        "application/json",
        "discovery_receipt",
        &disc_id.to_string(),
    );
    let decision_owned = decision.to_owned();
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let actor = format!("uid:{}", effective_uid());
            let _ = tx.execute(
                "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                 VALUES(?1, 'user', ?1, 'active', ?2)",
                rusqlite::params![actor, now.as_i64()],
            );
            for (rid, cid) in [
                (i_rcpt_id, i_cmd_id),
                (q_rcpt_id, q_cmd_id),
                (rcpt_id, d_cmd_id),
            ] {
                tx.execute(
                    "INSERT INTO command_receipts(
                        actor_id, command_id, authority_generation, receipt_id, request_id,
                        command_type, command_digest, aggregate_id, state, response_state,
                        response_json, response_retained_until_ms, committed_at_ms
                     ) VALUES(?1, ?2, ?3, ?4, ?2, 'RecordDiscoveryDecision', ?5, ?2, 'completed', 'full', '{}', ?6, ?7)",
                    rusqlite::params![
                        actor,
                        cid.to_string(),
                        auth_gen.to_string(),
                        rid.to_string(),
                        content_hash.as_prefixed_str(),
                        now.as_i64() + 86_400_000,
                        now.as_i64(),
                    ],
                )?;
            }
            tx.execute(
                "INSERT INTO work_intents(
                    intent_id, project_id, mission_id, category, objective,
                    constraints_json, owner_principal_id, authority_generation,
                    command_receipt_id, revision, created_at_ms
                 ) VALUES(?1, ?2, NULL, 'technical_resource', 'discovery', '[]', ?3, ?4, ?5, 1, ?6)",
                rusqlite::params![
                    intent_id.to_string(),
                    project_id.to_string(),
                    actor,
                    auth_gen.to_string(),
                    i_rcpt_id.to_string(),
                    now.as_i64(),
                ],
            )?;
            tx.execute(
                "INSERT INTO discovery_queries(
                    query_id, project_id, project_revision, intent_id, intent_revision,
                    mission_id, mission_revision, command_id, owner_principal_id,
                    authority_generation, command_receipt_id, request_json, page_json,
                    coverage_ref, catalog_revision, observed_at_ms
                 ) VALUES(?1, ?2, 1, ?3, 1, NULL, NULL, ?4, ?5, ?6, ?7, '{}', '{}', 'local', 1, ?8)",
                rusqlite::params![
                    query_id.to_string(),
                    project_id.to_string(),
                    intent_id.to_string(),
                    q_cmd_id.to_string(),
                    actor,
                    auth_gen.to_string(),
                    q_rcpt_id.to_string(),
                    now.as_i64(),
                ],
            )?;
            tx.execute(
                "INSERT INTO discovery_query_access_observations(query_id, actor_suspensions_json)
                 VALUES(?1, '[]')",
                [query_id.to_string()],
            )?;
            tx.execute(
                "INSERT INTO discovery_receipts(discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
                 VALUES(?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    disc_id.to_string(),
                    auth_gen.to_string(),
                    decision_owned,
                    content_hash.as_prefixed_str(),
                    now.as_i64(),
                ],
            )?;
            tx.execute(
                "INSERT INTO discovery_receipt_details(
                    discovery_receipt_id, decision_id, command_receipt_id, project_id,
                    query_id, owner_principal_id, object_generation, valid_until_ms
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)",
                rusqlite::params![
                    disc_id.to_string(),
                    Uuid::new_v4().to_string(),
                    rcpt_id.to_string(),
                    project_id.to_string(),
                    query_id.to_string(),
                    actor,
                    now.as_i64() + valid_until_offset_ms,
                ],
            )?;
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn t_3b_d_07_delta_fixes_regression_coverage() {
    let data = local_test_dir("w3bd-delta7-dat").unwrap();
    let rdv = local_test_dir("w3bd-delta7-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

    let proj_b = ProjectId::from_u128(0x70B2);
    let mission_b = Uuid::from_u128(0x70B2_0001);
    let disc_wrong_role = DiscoveryReceiptId::from_u128(0xD701);
    let disc_block = DiscoveryReceiptId::from_u128(0xD702);
    let disc_expired = DiscoveryReceiptId::from_u128(0xD703);
    let disc_other_proj = DiscoveryReceiptId::from_u128(0xD704);
    let disc_reuse_ok = DiscoveryReceiptId::from_u128(0xD705);
    let acc_uuid = Uuid::from_u128(0x7100_0001);
    let acc_id = acc_uuid.to_string();
    let sec_id = String::from("sec-delta7-mcp");
    let res_a_id = String::from("res-delta7-a");
    let cand_rec_uuid = Uuid::from_u128(0x7200_0001);
    let obs_a_id = EvidenceId::from_u128(0x7300_0001);
    let claim_a_id = EvidenceId::from_u128(0x7300_0002);
    let claim_b_id = EvidenceId::from_u128(0x7300_0003);
    let act_a_id = ActionId::from_u128(0x7300_0010);
    let act_b_id = ActionId::from_u128(0x7300_0011);

    let repo_dir = local_test_dir("w3bd-git-d7").unwrap();
    let (old_oid, new_oid, _div) = setup_git_repo(repo_dir.path()).await;
    let git_repo_path = repo_dir.path().to_path_buf();

    let mut cfg = StoreConfig::new(data.path());
    cfg.owner_uid = effective_uid();

    let acc_seed = acc_id.clone();
    let sec_seed = sec_id.clone();
    let res_seed = res_a_id.clone();
    let old_oid_seed = old_oid.clone();
    let new_oid_seed = new_oid.clone();
    let (proj_a, snap_sha_hex) = tokio::task::spawn_blocking(move || {
        let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
        let actor_str = actor.to_string();
        let (fixture, create_run_cmd, caller) = workflow_run::prepare(
            cfg,
            actor.clone(),
            AgentLevel::N,
            |wf, scope, project| {
                *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                    "scope_id": project.to_string(),
                    "scope_revision": 1
                });
                *wf.pointer_mut("/budget/max_step_activations").unwrap() = json!(20);
                *wf.pointer_mut("/bindings/future/capability_ceiling")
                    .unwrap() = json!(["fs.read"]);
                let reuse_slot = wf.pointer("/bindings/future").unwrap().clone();
                wf.pointer_mut("/bindings")
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert(String::from("future_reuse"), reuse_slot);
                let mut develop = wf.get("body").unwrap().clone();
                develop
                    .as_object_mut()
                    .unwrap()
                    .insert("binding".to_owned(), json!("developer"));
                let mut review = develop.clone();
                review
                    .as_object_mut()
                    .unwrap()
                    .insert("id".to_owned(), json!("review"));
                review
                    .as_object_mut()
                    .unwrap()
                    .insert("binding".to_owned(), json!("future"));
                let mut review_reuse = develop.clone();
                review_reuse
                    .as_object_mut()
                    .unwrap()
                    .insert("id".to_owned(), json!("review_reuse"));
                review_reuse
                    .as_object_mut()
                    .unwrap()
                    .insert("binding".to_owned(), json!("future_reuse"));
                wf.as_object_mut().unwrap().insert(
                    "body".to_owned(),
                    json!({
                        "kind": "sequence",
                        "id": "main",
                        "steps": [develop, review, review_reuse]
                    }),
                );
            },
        );
        let proj_a = create_run_cmd.project_id.unwrap();
        let rule = json!({
            "id": "output-shape", "validator": "json_schema", "phase": "completion",
            "severity": "required", "on_unknown": "block", "parameters": {"target": "output"}
        });
        let skill_v2 = json!({
            "schema_version": "unleash.skill.v1",
            "skill_id": "skill.fixture",
            "version": 2,
            "scope": {"kind": "project", "owner_id": proj_a},
            "name": "Skill v2",
            "description": "Skill tardive",
            "instructions": "Return JSON.",
            "input_schema": {"type": "object"},
            "output_schema": {"type": "object"},
            "requested_capabilities": ["fs.read"],
            "tools": [],
            "resources": [],
            "acl": {"read_scopes": ["project"], "requested_grants": []},
            "evaluation_policy": {"required_checks": ["schema"], "judge_policy": "none"},
            "contract": {"contract_id": "contract.fixture", "version": 1, "rules": [rule]},
            "provenance": {
                "author": format!("uid:{}", effective_uid()),
                "source_uri": null,
                "license": "Apache-2.0",
                "discovery_receipt_id": "skill-v2-disc",
                "derived_from": []
            }
        });
        workflow_run::publish_scoped_fixture_version(
            &fixture,
            &actor.to_string(),
            "skill",
            ("project", &proj_a.to_string()),
            "skill.fixture",
            ("skill-v2", 2),
            &skill_v2,
        );
        let mut role_v2 = workflow_run::workflow_task::fixture_role(
            "role.fixture",
            "role-v2-disc",
            "N",
            proj_a,
            &actor.to_string(),
        );
        let skill_ref = json!({
            "id": "skill.fixture",
            "version": 2,
            "scope": {"kind": "project", "owner_id": proj_a}
        });
        role_v2
            .as_object_mut()
            .unwrap()
            .insert("version".to_owned(), json!(2));
        role_v2
            .as_object_mut()
            .unwrap()
            .insert("entry_skill".to_owned(), skill_ref.clone());
        role_v2
            .as_object_mut()
            .unwrap()
            .insert("skills".to_owned(), json!([skill_ref]));
        role_v2
            .as_object_mut()
            .unwrap()
            .insert("requested_capabilities".to_owned(), json!(["fs.read"]));
        workflow_run::publish_scoped_fixture_version(
            &fixture,
            &actor.to_string(),
            "role",
            ("project", &proj_a.to_string()),
            "role.fixture",
            ("role-v2", 2),
            &role_v2,
        );
        let prepared = fixture
            .store
            .create_prepared_workflow_run(create_run_cmd, caller.clone())
            .unwrap();
        let mut start_cmd = fixture.envelope(
            23,
            RUN.as_uuid(),
            prepared.receipt().new_revision,
            "StartRun",
        );
        start_cmd.payload = Map::new();
        let _ = fixture
            .store
            .start_prepared_workflow_run(start_cmd, caller)
            .unwrap();

        let auth_gen = fixture
            .store
            .read_snapshot(|conn, _| {
                let s: String = conn.query_row(
                    "SELECT authority_generation FROM daemon_state WHERE singleton = 1",
                    [],
                    |r| r.get(0),
                )?;
                Ok(s.parse::<unleash_domain::AuthorityGeneration>().unwrap())
            })
            .unwrap();

        seed_custom_discovery_receipt(
            &fixture.store,
            disc_wrong_role,
            proj_a,
            auth_gen,
            "reuse",
            &json!({
                "schema_version": "unleash.discovery.v1",
                "receipt_id": disc_wrong_role,
                "decision": "reuse",
                "freshness": "valid",
                "target_resource_id": "role.other",
                "validation_basis": {"scope_ref": proj_a}
            }),
            86_400_000,
        );
        seed_custom_discovery_receipt(
            &fixture.store,
            disc_block,
            proj_a,
            auth_gen,
            "block",
            &json!({
                "schema_version": "unleash.discovery.v1",
                "receipt_id": disc_block,
                "decision": "block",
                "freshness": "valid",
                "validation_basis": {"scope_ref": proj_a}
            }),
            86_400_000,
        );
        seed_custom_discovery_receipt(
            &fixture.store,
            disc_expired,
            proj_a,
            auth_gen,
            "proceed",
            &json!({
                "schema_version": "unleash.discovery.v1",
                "receipt_id": disc_expired,
                "decision": "proceed",
                "freshness": "valid",
                "validation_basis": {"scope_ref": proj_a}
            }),
            -60_000,
        );
        seed_custom_discovery_receipt(
            &fixture.store,
            disc_reuse_ok,
            proj_a,
            auth_gen,
            "reuse",
            &json!({
                "schema_version": "unleash.discovery.v1",
                "receipt_id": disc_reuse_ok,
                "decision": "reuse",
                "freshness": "valid",
                "target_resource_id": "role.fixture",
                "target_version_ref": "2",
                "validation_basis": {"scope_ref": proj_a}
            }),
            86_400_000,
        );

        fixture
            .store
            .register_principal(
                HARNESS_SERVICE_PRINCIPAL,
                "service",
                HARNESS_SERVICE_PRINCIPAL,
            )
            .unwrap();
        let snap_sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let snap_id = "snap-delta7-judg";
        let obs_hash = stage_cas_object(
            &fixture.store,
            b"{\"exit_code\":0}",
            "application/json",
            "evidence",
            &obs_a_id.to_string(),
        );
        let claim_doc = json!({
            "claim_id": "claim",
            "subject": {
                "subject_id": "cand-d7",
                "subject_revision": 1,
                "scope_id": "scope",
                "scope_revision": 1,
                "snapshot_ref": {"kind": "git_tree", "id": snap_id, "sha256": snap_sha}
            }
        });
        let claim_bytes = canonicalize_to_vec(&claim_doc).unwrap();
        let claim_a_hash = stage_cas_object(
            &fixture.store,
            &claim_bytes,
            "application/json",
            "evidence",
            &claim_a_id.to_string(),
        );
        let claim_b_hash = stage_cas_object(
            &fixture.store,
            &claim_bytes,
            "application/json",
            "evidence",
            &claim_b_id.to_string(),
        );
        let res_snap_hash = stage_cas_object(
            &fixture.store,
            b"# Connector Doc M2",
            "text/markdown",
            "connector_snapshot",
            "snap-m2-0",
        );

        let acc_ref = acc_seed;
        let sec_ref = sec_seed;
        let res_ref = res_seed;
        let repo_root_str = git_repo_path.display().to_string();
        let old_oid_json = serde_json::to_string(
            &GitObjectId::parse(unleash_protocol::GitObjectFormat::Sha1, &old_oid_seed).unwrap(),
        )
        .unwrap();
        let new_oid_json = serde_json::to_string(
            &GitObjectId::parse(unleash_protocol::GitObjectFormat::Sha1, &new_oid_seed).unwrap(),
        )
        .unwrap();

        fixture
            .store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                tx.execute(
                    "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                     VALUES(?1, 'user', ?1, 'active', ?2)",
                    rusqlite::params![actor_str, now.as_i64()],
                )?;
                // Créer proj_b (avec repo-secret-b), mission_b, et actions pour obs_a / claim_b
                tx.execute(
                    "INSERT INTO projects(project_id, name, weight, state, repositories_json, revision, created_at_ms)
                     VALUES(?1, 'ProjB', 1, 'active', ?2, 1, ?3)",
                    rusqlite::params![
                        proj_b.to_string(),
                        json!([{"repo_id": "repo-secret-b"}]).to_string(),
                        now.as_i64()
                    ],
                )?;
                tx.execute(
                    "INSERT INTO missions(
                        mission_id, goal_id, project_id, owner_kind, owner_user_id, owner_agent_id,
                        completion_policy, leader_agent_id, worktree_id, state, revision
                     ) VALUES(?1, NULL, ?2, 'user', ?3, NULL, 'mechanical', NULL, NULL, 'active', 1)",
                    rusqlite::params![mission_b.to_string(), proj_b.to_string(), actor_str],
                )?;
                // Secret connecteur pour TestConnectorAccount / RefreshResource
                tx.execute(
                    "INSERT INTO secret_references(
                        secret_ref_id, opaque_secret_ref, namespace, purpose, secret_kind,
                        target_kind, target_id, scope_kind, scope_id, backend_kind,
                        status, revision, created_at_ms, updated_at_ms
                     ) VALUES(?1, ?1, 'connectors', 'connector_auth', 'api_token', 'connector', ?2, 'user', 'default', 'local_keyring', 'active', 1, ?3, ?3)",
                    rusqlite::params![sec_ref, acc_ref, now.as_i64()],
                )?;
                // Actions ancrées dans proj_a vs proj_b (sans run_id pour tester RecordJudgment avec run_id=None, action_id=None, project_id=None)
                for (aid, pid) in [(act_a_id, proj_a), (act_b_id, proj_b)] {
                    tx.execute(
                        "INSERT INTO actions(
                            action_id, origin_kind, control_principal_id, run_id, step_id,
                            invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
                            authorization_ref, policy_revision, resource_lease_id, authority_generation,
                            daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
                            revision, created_at_ms, project_id, updated_at_ms
                         ) VALUES(
                            ?1, 'control_plane', ?5, NULL, NULL,
                            NULL, NULL, NULL, 'RunTests', 'sha256:0000000000000000000000000000000000000000000000000000000000000000',
                            NULL, 0, NULL, ?2,
                            1, 1, 'observed_success', 'observe_then_decide', NULL,
                            1, ?3, ?4, ?3
                         )",
                        rusqlite::params![
                            aid.to_string(),
                            auth_gen.to_string(),
                            now.as_i64(),
                            pid.to_string(),
                            HARNESS_SERVICE_PRINCIPAL,
                        ],
                    )?;
                }
                let worker_p = String::from("worker:delta7");
                tx.execute(
                    "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                     VALUES(?1, 'agent', ?1, 'active', ?2)",
                    rusqlite::params![worker_p, now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO evidence(
                        evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                        producer_id, observed_at_ms, schema_version, supersedes_id, availability
                     ) VALUES(?1, 'observation', ?2, NULL, ?3, ?4, ?5, ?6, 1, NULL, 'available')",
                    rusqlite::params![
                        obs_a_id.to_string(),
                        act_a_id.to_string(),
                        snap_id,
                        obs_hash.as_prefixed_str(),
                        HARNESS_SERVICE_PRINCIPAL,
                        now.as_i64(),
                    ],
                )?;
                tx.execute(
                    "INSERT INTO evidence(
                        evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                        producer_id, observed_at_ms, schema_version, supersedes_id, availability
                     ) VALUES(?1, 'claim', ?2, NULL, ?3, ?4, ?5, ?6, 1, NULL, 'available')",
                    rusqlite::params![
                        claim_a_id.to_string(),
                        act_a_id.to_string(),
                        snap_id,
                        claim_a_hash.as_prefixed_str(),
                        worker_p,
                        now.as_i64(),
                    ],
                )?;
                tx.execute(
                    "INSERT INTO evidence(
                        evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                        producer_id, observed_at_ms, schema_version, supersedes_id, availability
                     ) VALUES(?1, 'claim', ?2, NULL, ?3, ?4, ?5, ?6, 1, NULL, 'available')",
                    rusqlite::params![
                        claim_b_id.to_string(),
                        act_b_id.to_string(),
                        snap_id,
                        claim_b_hash.as_prefixed_str(),
                        worker_p,
                        now.as_i64(),
                    ],
                )?;
                // Candidat d'intégration réel (sera publié en 'published' puis passé en 'reconciled')
                tx.execute(
                    "INSERT INTO integration_candidates(
                        candidate_id, project_id, project_revision, revision, repo_id,
                        repository_root_path, target_ref, git_profile_digest, old_oid_json,
                        source_oid_json, new_oid_json
                     ) VALUES(?1, ?2, 1, 0, 'repo-main', ?3, 'refs/heads/integration_ok', 'sha256:0000000000000000000000000000000000000000000000000000000000000000', ?4, ?4, ?5)",
                    rusqlite::params![
                        cand_rec_uuid.to_string(),
                        proj_a.to_string(),
                        repo_root_str,
                        old_oid_json,
                        new_oid_json,
                    ],
                )?;
                let _ = (&res_ref, res_snap_hash);
                Ok(())
            })
            .unwrap();

        seed_custom_discovery_receipt(
            &fixture.store,
            disc_other_proj,
            proj_b,
            auth_gen,
            "create",
            &json!({
                "schema_version": "unleash.discovery.v1",
                "receipt_id": disc_other_proj,
                "decision": "create",
                "freshness": "valid",
                "validation_basis": {"scope_ref": proj_b}
            }),
            86_400_000,
        );

        fixture.store.shutdown().unwrap();
        (proj_a, snap_sha.to_owned())
    })
    .await
    .unwrap();

    let daemon_cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        auth_verifier: Arc::new(TestAuthVerifier {
            allowed_project: proj_a,
        }),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(daemon_cfg).await.unwrap()
    else {
        panic!("daemon attendu démarré");
    };
    let sock = handle.socket_path().to_path_buf();
    let mut cli = UnleashClient::connect(ClientConfig::new(sock.clone(), ClientKind::Cli, "d7"))
        .await
        .unwrap();
    let mut scoped_a = UnleashClient::connect(
        ClientConfig::new(sock.clone(), ClientKind::Cli, "d7")
            .with_capabilities(vec![String::from("scope:a")]),
    )
    .await
    .unwrap();
    let harness = UnleashClient::connect(
        ClientConfig::new(sock, ClientKind::Worker, "d7")
            .with_capabilities(vec![String::from("harness:service")]),
    )
    .await
    .unwrap();

    // ---- 1. E2 : BindRole refus sur reçus F009 non conformes, puis succès avec vrai `RecordDiscoveryDecision` (`create`) et `reuse` ----
    for (idx, bad_disc) in [disc_wrong_role, disc_block, disc_expired, disc_other_proj]
        .into_iter()
        .enumerate()
    {
        let err = assert_ipc_error(
            cli.send_command(&cmd_env(
                &cli,
                0x7100 + u128::try_from(idx).unwrap(),
                Some(proj_a),
                RUN.as_uuid(),
                Revision::new(2),
                "BindRole",
                json!({
                    "run_id": RUN.to_string(),
                    "slot_id": "future",
                    "role_ref": {"id": "role.fixture", "version": 2, "scope": {"kind": "project", "owner_id": proj_a}},
                    "discovery_receipt_id": bad_disc
                }),
            ))
            .await,
            ErrorCode::ContractViolation,
        );
        assert_eq!(err.reason_code, Some(ReasonCode::DiscoveryRequired));
    }

    // Vrai parcours F009 IPC : DeclareWorkIntent -> DiscoverResources -> GetCommandReceipt -> RecordDiscoveryDecision (decision = 'create')
    let intent_id = Uuid::from_u128(0x7150_0001);
    let r_intent = cli
        .send_command(&cmd_env(
            &cli,
            0x7151,
            Some(proj_a),
            intent_id,
            Revision::INITIAL,
            "DeclareWorkIntent",
            json!({
                "category": "technical_resource",
                "objective": "Valider BindRole avec vrai reçu create",
                "mission_id": null,
                "constraints": [],
                "deadline_at": null
            }),
        ))
        .await
        .unwrap();
    let query_agg = Uuid::from_u128(0x7150_0002);
    let r_disc = cli
        .send_command(&cmd_env(
            &cli,
            0x7152,
            Some(proj_a),
            query_agg,
            Revision::INITIAL,
            "DiscoverResources",
            json!({
                "intent_id": r_intent.aggregate_id,
                "intent_revision": r_intent.new_revision,
                "resource_kinds": ["technical_resource"],
                "query": "role.fixture",
                "scope": {
                    "project_id": proj_a,
                    "repo_ids": [],
                    "source_binding_ids": [],
                    "registry_scopes": ["project"]
                },
                "consumer_context_ref": null,
                "include_unmerged": false,
                "required_freshness": "current",
                "limit": 20
            }),
        ))
        .await
        .unwrap();
    let page = cli
        .query(&query_env(
            0x7153,
            Some(proj_a),
            "GetCommandReceipt",
            json!({
                "command_id": r_disc.command_id,
                "result_ref": format!("discovery-query:{query_agg}")
            }),
        ))
        .await
        .unwrap()
        .result;
    let cat_rev = page["catalog_revision"].as_u64().unwrap();
    let r_dec = cli
        .send_command(&cmd_env(
            &cli,
            0x7154,
            Some(proj_a),
            Uuid::from_u128(0x7150_0003),
            Revision::INITIAL,
            "RecordDiscoveryDecision",
            json!({
                "intent_id": r_intent.aggregate_id,
                "intent_revision": r_intent.new_revision,
                "query_ids": [query_agg],
                "purpose": "pre_creation",
                "decision": "create",
                "strategy": "new",
                "candidate_ids": [],
                "justification": "Reçu create réel F009 pour BindRole",
                "target_resource_id": null,
                "target_version_ref": null,
                "supersedes_receipt_id": null,
                "creation_use_id": null,
                "expected_catalog_revision": cat_rev
            }),
        ))
        .await
        .unwrap();
    let real_create_disc_id = r_dec.result_ref.clone().unwrap();

    let r_bind_create = cli
        .send_command(&cmd_env(
            &cli,
            0x7155,
            Some(proj_a),
            RUN.as_uuid(),
            Revision::new(2),
            "BindRole",
            json!({
                "run_id": RUN.to_string(),
                "slot_id": "future",
                "role_ref": {"id": "role.fixture", "version": 2, "scope": {"kind": "project", "owner_id": proj_a}},
                "discovery_receipt_id": real_create_disc_id
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_bind_create.state, ReceiptState::Completed);

    let r_bind_reuse = cli
        .send_command(&cmd_env(
            &cli,
            0x7156,
            Some(proj_a),
            RUN.as_uuid(),
            r_bind_create.new_revision,
            "BindRole",
            json!({
                "run_id": RUN.to_string(),
                "slot_id": "future_reuse",
                "role_ref": {"id": "role.fixture", "version": 2, "scope": {"kind": "project", "owner_id": proj_a}},
                "discovery_receipt_id": disc_reuse_ok
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_bind_reuse.state, ReceiptState::Completed);

    // ---- 2. M3 resolve_studio_scope non-oracle (`repository` autre projet vs inexistant -> identique NotFoundOrHidden) ----
    let err_repo_other = assert_ipc_error(
        scoped_a
            .send_command(&cmd_env(
                &scoped_a,
                0x7201,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "CreateRoleDraft",
                json!({
                    "role_id": "role.repo.other",
                    "scope_kind": "repository",
                    "scope_owner_key": "repo-secret-b",
                    "content": "secret"
                }),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );
    let err_repo_missing = assert_ipc_error(
        scoped_a
            .send_command(&cmd_env(
                &scoped_a,
                0x7202,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "CreateRoleDraft",
                json!({
                    "role_id": "role.repo.missing",
                    "scope_kind": "repository",
                    "scope_owner_key": "repo-missing",
                    "content": "missing"
                }),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );
    assert_eq!(err_repo_other.reason_code, None);
    assert_eq!(err_repo_other.reason_code, err_repo_missing.reason_code);

    // ---- 3. M2 SaveRoleDraft après évolution DB + S2 DeprecateRoleVersion strict + M4 ExportBundle rédaction ----
    let draft_m2 = Uuid::from_u128(0x7210);
    let r_cr = cli
        .send_command(&cmd_env(
            &cli,
            0x7211,
            Some(proj_a),
            draft_m2,
            Revision::INITIAL,
            "CreateRoleDraft",
            json!({
                "role_id": "role.m4.export",
                "scope_kind": "project",
                "content": serde_json::to_string(&json!({
                    "title": "M4 Redact",
                    "instructions_markdown": "v1",
                    "contract": {},
                    "permissions": [],
                    "dependencies": [],
                    "metadata": {"discovery_receipt_id": real_create_disc_id}
                })).unwrap()
            }),
        ))
        .await
        .unwrap();
    let save1 = cmd_env(
        &cli,
        0x7212,
        Some(proj_a),
        draft_m2,
        r_cr.new_revision,
        "SaveRoleDraft",
        json!({"role_id": "role.m4.export", "content": "https://secret_token@vault.invalid/path access_token=tok_a1 auth_token=tok_a2 session_secret=sec_a3 bearer_token=bt_a4 oauth_secret=oa_a5 signing_key=sk_a6 my_credential=cr_a7"}),
    );
    let r_save1 = cli.send_command(&save1).await.unwrap();
    let save2 = cmd_env(
        &cli,
        0x7213,
        Some(proj_a),
        draft_m2,
        r_save1.new_revision,
        "SaveRoleDraft",
        json!({"content": "https://secret_token@vault.invalid/path access_token=tok_a1 auth_token=tok_a2 session_secret=sec_a3 bearer_token=bt_a4 oauth_secret=oa_a5 signing_key=sk_a6 my_credential=cr_a7"}),
    );
    let r_save2 = cli.send_command(&save2).await.unwrap();

    // Retry save1 (expected_revision=1) alors que le brouillon est désormais en révision 3 !
    let mut save1_retry = save1.clone();
    save1_retry.request_id = RequestId::from_u128(0x7212_0001);
    assert_eq!(cli.send_command(&save1_retry).await.unwrap(), r_save1);

    // Conflit d'idempotence si contenu modifié sur save1.command_id
    let mut save1_conflict = save1.clone();
    save1_conflict.request_id = RequestId::from_u128(0x7212_0002);
    save1_conflict.payload = serde_json::from_value(json!({"content": "tampered"})).unwrap();
    assert_ipc_error(
        cli.send_command(&save1_conflict).await,
        ErrorCode::IdempotencyConflict,
    );

    let r_val = cli
        .send_command(&cmd_env(
            &cli,
            0x7214,
            Some(proj_a),
            draft_m2,
            r_save2.new_revision,
            "ValidateRole",
            json!({"draft_id": draft_m2.to_string()}),
        ))
        .await
        .unwrap();
    let eval_m4 = r_val
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap()
        .to_owned();
    let r_pub = cli
        .send_command(&cmd_env(
            &cli,
            0x7215,
            Some(proj_a),
            draft_m2,
            r_val.new_revision,
            "PublishRoleVersion",
            json!({
                "draft_id": draft_m2.to_string(),
                "evaluation_report_id": eval_m4,
                "discovery_receipt_id": real_create_disc_id
            }),
        ))
        .await
        .unwrap();
    let role_m4_ver_id = r_pub
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("registry-version:")
        .unwrap()
        .to_owned();

    // S2 : version non numérique ou "0" refusée explicitement (`InvalidArgument`)
    for (idx, bad_ver) in ["latest", "v0"].into_iter().enumerate() {
        assert_ipc_error(
            cli.send_command(&cmd_env(
                &cli,
                0x7220 + u128::try_from(idx).unwrap(),
                Some(proj_a),
                r_pub.aggregate_id,
                Revision::new(1),
                "DeprecateRoleVersion",
                json!({
                    "artifact_id": role_m4_ver_id,
                    "version": bad_ver,
                    "reason": "strict parse"
                }),
            ))
            .await,
            ErrorCode::InvalidArgument,
        );
    }

    // M4 ExportBundle vérification rédaction complète
    let r_exp = cli
        .send_command(&cmd_env(
            &cli,
            0x7225,
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "ExportBundle",
            json!({
                "target_ref": {"kind": "role", "id": role_m4_ver_id},
                "format": "markdown"
            }),
        ))
        .await
        .unwrap();
    let exp_hash: Sha256Digest = r_exp
        .result_ref
        .as_deref()
        .unwrap()
        .split(':')
        .skip(2)
        .collect::<Vec<_>>()
        .join(":")
        .parse()
        .unwrap();

    // ---- 4. M2 RebuildIndex (`snapshot_id = None`) retry après délai + après évolution DB ----
    let reb1 = cmd_env(
        &cli,
        0x7230,
        Some(proj_a),
        Uuid::from_u128(0x7230_0001),
        Revision::INITIAL,
        "RebuildIndex",
        json!({"scope": "project", "reason": "m2 first build"}),
    );
    let r_reb1 = cli.send_command(&reb1).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    let mut reb1_retry_delay = reb1.clone();
    reb1_retry_delay.request_id = RequestId::from_u128(0x7230_0002);
    assert_eq!(cli.send_command(&reb1_retry_delay).await.unwrap(), r_reb1);

    // Faire évoluer `index_generations` avec un 2e RebuildIndex, puis rejouer reb1
    let _r_reb2 = cli
        .send_command(&cmd_env(
            &cli,
            0x7231,
            Some(proj_a),
            Uuid::from_u128(0x7231_0001),
            Revision::INITIAL,
            "RebuildIndex",
            json!({"scope": "project", "reason": "m2 second build"}),
        ))
        .await
        .unwrap();
    let mut reb1_retry_after = reb1.clone();
    reb1_retry_after.request_id = RequestId::from_u128(0x7230_0003);
    assert_eq!(cli.send_command(&reb1_retry_after).await.unwrap(), r_reb1);

    let mut reb1_conflict = reb1.clone();
    reb1_conflict.request_id = RequestId::from_u128(0x7230_0004);
    reb1_conflict.payload =
        serde_json::from_value(json!({"scope": "project", "reason": "mutated reason"})).unwrap();
    assert_ipc_error(
        cli.send_command(&reb1_conflict).await,
        ErrorCode::IdempotencyConflict,
    );

    // ---- 5. M3 GetReportSnapshot / CompareReports uniformité `NotFoundOrHidden` (`reason_code: None`) ----
    let rep_a = cli
        .send_command(&cmd_env(
            &cli,
            0x7240,
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({"subject": {"kind": "project", "id": proj_a}, "format": "json"}),
        ))
        .await
        .unwrap()
        .result_ref
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();
    let rep_b = cli
        .send_command(&cmd_env(
            &cli,
            0x7241,
            Some(proj_b),
            Uuid::new_v4(),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({"subject": {"kind": "project", "id": proj_b}, "format": "json"}),
        ))
        .await
        .unwrap()
        .result_ref
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();

    let missing_rep = Uuid::new_v4().to_string();
    let e_get_missing = assert_query_ipc_error(
        scoped_a
            .query(&query_env(
                0x7242,
                Some(proj_a),
                "GetReportSnapshot",
                json!({"report_id": missing_rep}),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );
    let e_get_other = assert_query_ipc_error(
        scoped_a
            .query(&query_env(
                0x7243,
                Some(proj_a),
                "GetReportSnapshot",
                json!({"report_id": rep_b}),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );
    assert_eq!(e_get_missing.reason_code, None);
    assert_eq!(e_get_other.reason_code, e_get_missing.reason_code);

    let e_cmp_missing = assert_query_ipc_error(
        scoped_a
            .query(&query_env(
                0x7244,
                Some(proj_a),
                "CompareReports",
                json!({"left_report_id": rep_a, "right_report_id": missing_rep}),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );
    let e_cmp_other = assert_query_ipc_error(
        scoped_a
            .query(&query_env(
                0x7245,
                Some(proj_a),
                "CompareReports",
                json!({"left_report_id": rep_a, "right_report_id": rep_b}),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );
    assert_eq!(e_cmp_missing.reason_code, None);
    assert_eq!(e_cmp_other.reason_code, e_cmp_missing.reason_code);

    // M5 pré-condition Git réel : publication `published` créée par IPC puis bloquée (`TerminalImmutable`)
    assert_eq!(
        read_git_ref_oid(repo_dir.path(), "refs/heads/integration_ok").await,
        old_oid
    );
    let r_pub_ok = cli
        .send_command(&cmd_env(
            &cli,
            0x725E,
            Some(proj_a),
            cand_rec_uuid,
            Revision::INITIAL,
            "PublishIntegration",
            json!({
                "target_ref": "refs/heads/integration_ok",
                "candidate_id": cand_rec_uuid.to_string(),
                "candidate_revision": 0,
                "repo_id": "repo-main"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_pub_ok.state, ReceiptState::Completed);
    assert_eq!(
        read_git_ref_oid(repo_dir.path(), "refs/heads/integration_ok").await,
        new_oid
    );
    let err_published = assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x725F,
            Some(proj_a),
            cand_rec_uuid,
            Revision::INITIAL,
            "PublishIntegration",
            json!({"target_ref": "refs/heads/integration_ok", "candidate_id": cand_rec_uuid.to_string()}),
        ))
        .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(
        err_published.reason_code,
        Some(ReasonCode::TerminalImmutable)
    );

    // ---- 6. M2 & M3 Connecteurs : compte MCP attribué + seed resource -> Assign* non-oracle -> RefreshResource & TestConnectorAccount replay ----
    drop(harness);
    drop(scoped_a);
    drop(cli);
    handle
        .shutdown_graceful("seed connector delta7")
        .await
        .unwrap();

    {
        let cfg = StoreConfig::new(data.path());
        let mut sc = cfg;
        sc.owner_uid = effective_uid();
        let acc_ref = acc_id.clone();
        let sec_ref = sec_id.clone();
        let res_ref = res_a_id.clone();
        let binding_digest = unleash_protocol::canonical_sha256(&json!({
            "provider_kind": "mcp",
            "principal_issuer": "https://mcp.example.local",
            "principal_subject_type": "service",
            "principal_subject_id": "mcp-d7-svc",
            "tenant_or_workspace_id": "ws-d7",
        }))
        .unwrap()
        .as_prefixed_str();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(sc).unwrap();
            let h = stage_cas_object(&store, b"# Delta7 M2", "text/markdown", "snap", "s-d7");
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    tx.execute(
                        "UPDATE integration_publications
                            SET state = 'reconciled',
                                reconciliation_status = 'effect_observed',
                                updated_at_ms = ?2
                          WHERE candidate_id = ?1",
                        rusqlite::params![cand_rec_uuid.to_string(), now.as_i64()],
                    )?;
                    tx.execute(
                        "INSERT INTO connector_accounts(
                            connector_account_id, provider_kind, client_profile, profile_ref,
                            principal_issuer, principal_subject_type, principal_subject_id,
                            tenant_or_workspace_id, binding_digest, auth_generation, secret_ref_id,
                            consented_scopes_json, state, revision, created_at_ms, updated_at_ms
                         ) VALUES(?1, 'mcp', 'internal_token', NULL, 'https://mcp.example.local', 'service', 'mcp-d7-svc', 'ws-d7', ?2, 1, ?3, '[\"read:metadata\",\"read:content\"]', 'active', 1, ?4, ?4)",
                        rusqlite::params![acc_ref, binding_digest, sec_ref, now.as_i64()],
                    )?;
                    tx.execute(
                        "INSERT INTO connector_resources(
                            resource_id, connector_account_id, provider_kind, resource_kind,
                            provider_object_id, container_id, title, mime_type, parent_refs_json,
                            capabilities_json, access_state, permissions_observed_at_ms, updated_at_ms
                         ) VALUES(?1, ?2, 'mcp', 'page', 'ext-d7', 'ws-d7', 'DocM2', 'text/markdown', '[]', '[\"preview\"]', 'accessible', ?3, ?3)",
                        rusqlite::params![res_ref, acc_ref, now.as_i64()],
                    )?;
                    tx.execute(
                        "INSERT INTO connector_resource_snapshots(
                            snapshot_id, resource_id, connector_account_id, auth_generation,
                            revision_ref, content_hash, extraction_version, capture_consistency,
                            byte_count, observed_at_ms
                         ) VALUES('snap-m2-0', ?1, ?2, 1, 'r0', ?3, 'md.v1', 'immutable_version_coherent', 11, ?4)",
                        rusqlite::params![res_ref, acc_ref, h.as_prefixed_str(), now.as_i64()],
                    )?;
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let mcp_double = TestConnectorHttpDouble::start().await;
    let d7_keyring = Arc::new(LocalSecureKeyring::new());
    d7_keyring
        .store(
            &SecretRef::new(&sec_id).unwrap(),
            SecretString::new("secret_delta7_mcp_token".into()),
        )
        .unwrap();
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        auth_verifier: Arc::new(TestAuthVerifier {
            allowed_project: proj_a,
        }),
        provider_keyring: d7_keyring,
        connector_runtime: Arc::new(ConnectorRuntimeConfig {
            mcp_probe: Some(McpAccountProbeConfig {
                probe_url: format!("{}/mcp/probe", mcp_double.base_url),
                security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
                timeouts: HttpTimeouts::default(),
            }),
            ..ConnectorRuntimeConfig::default()
        }),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon attendu redémarré");
    };
    let sock = handle.socket_path().to_path_buf();
    let mut cli = UnleashClient::connect(ClientConfig::new(sock.clone(), ClientKind::Cli, "d7"))
        .await
        .unwrap();
    let mut scoped_a = UnleashClient::connect(
        ClientConfig::new(sock.clone(), ClientKind::Cli, "d7")
            .with_capabilities(vec![String::from("scope:a")]),
    )
    .await
    .unwrap();
    let mut harness = UnleashClient::connect(
        ClientConfig::new(sock, ClientKind::Worker, "d7")
            .with_capabilities(vec![String::from("harness:service")]),
    )
    .await
    .unwrap();

    // M3 AssignResource & AssignDocumentScope cross-project owner_id -> NotFoundOrHidden (sans oracle ScopeDenied)
    let e_ar_cross = assert_ipc_error(
        scoped_a
            .send_command(&cmd_env(
                &scoped_a,
                0x7251,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "AssignResource",
                json!({
                    "connector_account_id": acc_id,
                    "resource_id": res_a_id,
                    "owner_type": "mission",
                    "owner_id": mission_b,
                    "access_mode": "read_only",
                    "revision_policy": "latest_at_activation"
                }),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );
    assert_eq!(e_ar_cross.reason_code, None);
    let e_ads_cross = assert_ipc_error(
        scoped_a
            .send_command(&cmd_env(
                &scoped_a,
                0x7252,
                Some(proj_a),
                Uuid::new_v4(),
                Revision::INITIAL,
                "AssignDocumentScope",
                json!({
                    "connector_account_id": acc_id,
                    "root": "/",
                    "owner_type": "project",
                    "owner_id": proj_b,
                    "access_mode": "read_only"
                }),
            ))
            .await,
        ErrorCode::NotFoundOrHidden,
    );
    assert_eq!(e_ads_cross.reason_code, None);

    cli.send_command(&cmd_env(
        &cli,
        0x7253,
        Some(proj_a),
        Uuid::from_u128(0x7253_0001),
        Revision::INITIAL,
        "AssignResource",
        json!({
            "connector_account_id": acc_id,
            "resource_id": res_a_id,
            "owner_type": "project",
            "owner_id": proj_a,
            "access_mode": "read_only",
            "revision_policy": "latest_at_activation"
        }),
    ))
    .await
    .unwrap();

    let test1 = cmd_env(
        &cli,
        0x7254,
        None,
        acc_uuid,
        Revision::new(1),
        "TestConnectorAccount",
        json!({"connector_account_id": acc_id, "provider": "mcp", "auth_mode": "secret_ref"}),
    );
    let r_test1 = cli.send_command(&test1).await.unwrap();

    let ref1 = cmd_env(
        &cli,
        0x7255,
        Some(proj_a),
        acc_uuid,
        Revision::INITIAL,
        "RefreshResource",
        json!({"connector_account_id": acc_id, "resource_id": res_a_id, "mode": "snapshot_refresh"}),
    );
    let r_ref1 = cli.send_command(&ref1).await.unwrap();

    // Retry RefreshResource après >= 25ms
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    let mut ref1_delay = ref1.clone();
    ref1_delay.request_id = RequestId::from_u128(0x7255_0001);
    assert_eq!(cli.send_command(&ref1_delay).await.unwrap(), r_ref1);

    // 2e RefreshResource + DisconnectAccount -> retry ref1 et test1 doivent encore rejouer proprement !
    cli.send_command(&cmd_env(
        &cli,
        0x7256,
        Some(proj_a),
        acc_uuid,
        Revision::INITIAL,
        "RefreshResource",
        json!({"connector_account_id": acc_id, "resource_id": res_a_id, "mode": "delta_sync"}),
    ))
    .await
    .unwrap();
    cli.send_command(&cmd_env(
        &cli,
        0x7257,
        None,
        acc_uuid,
        r_test1.new_revision,
        "DisconnectAccount",
        json!({"connector_account_id": acc_id, "revocation": "local_only", "reason": "m2 check"}),
    ))
    .await
    .unwrap();

    let mut ref1_after_disconnect = ref1.clone();
    ref1_after_disconnect.request_id = RequestId::from_u128(0x7255_0002);
    assert_eq!(
        cli.send_command(&ref1_after_disconnect).await.unwrap(),
        r_ref1
    );

    let mut test1_after_disconnect = test1.clone();
    test1_after_disconnect.request_id = RequestId::from_u128(0x7254_0001);
    assert_eq!(
        cli.send_command(&test1_after_disconnect).await.unwrap(),
        r_test1
    );

    let mut ref1_conflict = ref1.clone();
    ref1_conflict.request_id = RequestId::from_u128(0x7255_0003);
    ref1_conflict.payload =
        serde_json::from_value(json!({"connector_account_id": acc_id, "resource_id": "other-res"}))
            .unwrap();
    assert_ipc_error(
        cli.send_command(&ref1_conflict).await,
        ErrorCode::IdempotencyConflict,
    );

    // ---- 7. M5 : PublishIntegration bloqué sur `'reconciled'` + RecordJudgment interdit mélange cross-projets sans ancrage ----
    let err_reconciled = assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x7260,
            Some(proj_a),
            cand_rec_uuid,
            Revision::INITIAL,
            "PublishIntegration",
            json!({"target_ref": "refs/heads/integration_ok", "candidate_id": cand_rec_uuid.to_string()}),
        ))
        .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(
        err_reconciled.reason_code,
        Some(ReasonCode::TerminalImmutable)
    );
    assert_eq!(
        read_git_ref_oid(repo_dir.path(), "refs/heads/integration_ok").await,
        new_oid
    );

    let err_mix = assert_ipc_error(
        harness
            .send_command(&cmd_env(
                &harness,
                0x7261,
                None,
                Uuid::new_v4(),
                Revision::INITIAL,
                "RecordJudgment",
                json!({
                    "contract_ref": {"kind": "contract", "id": "contract.fixture", "version": "1"},
                    "subject": {
                        "subject_id": "cand-d7",
                        "subject_revision": 1,
                        "scope_id": proj_a.to_string(),
                        "scope_revision": 1,
                        "snapshot_ref": {"kind": "git_tree", "id": "snap-delta7-judg", "sha256": snap_sha_hex}
                    },
                    "verdict": "satisfied",
                    "observation_ids": [obs_a_id],
                    "claim_ids": [claim_b_id],
                    "reason": "cross project mix must fail",
                    "authority_ref": HARNESS_SERVICE_PRINCIPAL
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(
        err_mix.reason_code,
        Some(ReasonCode::EvidenceSnapshotMismatch)
    );

    let r_same_proj = harness
        .send_command(&cmd_env(
            &harness,
            0x7262,
            None,
            Uuid::new_v4(),
            Revision::INITIAL,
            "RecordJudgment",
            json!({
                "contract_ref": {"kind": "contract", "id": "contract.fixture", "version": "1"},
                "subject": {
                    "subject_id": "cand-d7",
                    "subject_revision": 1,
                    "scope_id": proj_a.to_string(),
                    "scope_revision": 1,
                    "snapshot_ref": {"kind": "git_tree", "id": "snap-delta7-judg", "sha256": snap_sha_hex}
                },
                "verdict": "satisfied",
                "observation_ids": [obs_a_id],
                "claim_ids": [claim_a_id],
                "reason": "same project without explicit envelope project",
                "authority_ref": HARNESS_SERVICE_PRINCIPAL
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_same_proj.state, ReceiptState::Completed);

    // ---- 8. S1 CreateReportSnapshot bloqué sous scope gelé + inspection M4 CAS ----
    drop(harness);
    drop(scoped_a);
    drop(cli);
    handle.shutdown_graceful("freeze s1 check").await.unwrap();

    let exp_text = tokio::task::spawn_blocking(move || {
        let mut sc = StoreConfig::new(data.path());
        sc.owner_uid = effective_uid();
        let store = UnleashStore::open(sc).unwrap();
        let exp_bytes = store.read_verified_object_bytes(exp_hash).unwrap();
        let exp_text = String::from_utf8(exp_bytes).unwrap();
        let cap_hash = stage_cas_object(&store, b"{}", "application/json", "restore", "r-s1");
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let restore_id = Uuid::from_u128(0x7400_0001).to_string();
                tx.execute(
                    "INSERT INTO restore_imports(
                        restore_id, command_receipt_id, backup_id,
                        source_authority_generation, target_authority_generation,
                        capsule_object_hash, coverage, state, frozen_scopes_json, revision
                     ) VALUES(?1, 'rcpt-s1', 'bkp-s1', 'gen-old', 'gen-new', ?2, 'partial', 'activated', ?3, 1)",
                    rusqlite::params![
                        restore_id,
                        cap_hash.as_prefixed_str(),
                        json!([proj_a.to_string()]).to_string(),
                    ],
                )?;
                tx.execute(
                    "INSERT INTO recovery_scope_freezes(
                        scope_id, restore_id, reason, global_freeze, state, created_at_ms
                     ) VALUES(?1, ?2, 's1_freeze', 0, 'frozen', ?3)",
                    rusqlite::params![proj_a.to_string(), restore_id, now.as_i64()],
                )?;
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
        (exp_text, data)
    })
    .await
    .unwrap();

    for forbidden in [
        "tok_a1",
        "tok_a2",
        "sec_a3",
        "bt_a4",
        "oa_a5",
        "sk_a6",
        "cr_a7",
        "secret_token",
    ] {
        assert!(
            !exp_text.0.contains(forbidden),
            "secret `{forbidden}` ne doit pas fuiter dans ExportBundle: {}",
            exp_text.0
        );
    }
    assert!(exp_text.0.contains("https://[REDACTED]@vault.invalid/path"));
    assert!(exp_text.0.contains("access_token=[REDACTED]"));
    assert!(exp_text.0.contains("signing_key=[REDACTED]"));

    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(exp_text.1.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        auth_verifier: Arc::new(TestAuthVerifier {
            allowed_project: proj_a,
        }),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon attendu redémarré");
    };
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "d7",
    ))
    .await
    .unwrap();
    let err_s1 = assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x7401,
            Some(proj_a),
            Uuid::new_v4(),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({"subject": {"kind": "project", "id": proj_a}}),
        ))
        .await,
        ErrorCode::ResourceBusy,
    );
    assert_eq!(err_s1.reason_code, Some(ReasonCode::RecoveryInProgress));
    drop(cli);
    handle.shutdown_graceful("delta7 done").await.unwrap();
}

// ============================================================================
// TEST A01-203 : Réconciliation PublishIntegration (outcome_unknown -> reconciled)
// ============================================================================

#[tokio::test]
async fn t_a01_203_reconcile_outcome_unknown_integration_releases_lease_and_unblocks_next_publish()
{
    let proj_a = ProjectId::from_u128(0xA203_0001);
    let bench = TestBench::new("w3bd-a01-203", proj_a);
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    cli.send_command(&cmd_env(
        &cli,
        0x203_0001,
        Some(proj_a),
        proj_a.as_uuid(),
        Revision::INITIAL,
        "CreateProject",
        json!({"name": "A01-203 Proj", "weight": 1}),
    ))
    .await
    .unwrap();
    let auth_gen = cli.hello().authority_generation;
    drop(cli);
    handle.shutdown_graceful("setup a01-203").await.unwrap();

    let repo_dir = local_test_dir("a01-203-git").unwrap();
    let (old_oid_hex, new_oid_hex, next_oid_hex) = setup_git_repo(repo_dir.path()).await;
    git_exec(repo_dir.path(), &["branch", "integration_r2", &old_oid_hex]).await;
    git_exec(repo_dir.path(), &["branch", "integration_r3", &old_oid_hex]).await;

    let cand_r1_unk = Uuid::from_u128(0xA203_1001);
    let cand_r1_next = Uuid::from_u128(0xA203_1002);
    let cand_r2_unk = Uuid::from_u128(0xA203_1003);
    let cand_r2_next = Uuid::from_u128(0xA203_1004);
    let cand_r3_unk = Uuid::from_u128(0xA203_1005);
    let cand_r3_next = Uuid::from_u128(0xA203_1006);

    {
        let cfg = bench.store_config();
        let repo_root_str = repo_dir.path().to_string_lossy().into_owned();
        let old_obj = json!({"format": "sha1", "hex": old_oid_hex});
        let new_obj = json!({"format": "sha1", "hex": new_oid_hex});
        let next_obj = json!({"format": "sha1", "hex": next_oid_hex});
        let prof_digest = Sha256Digest::from_bytes(b"git-profile-203").as_prefixed_str();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            let owner = format!("uid:{}", effective_uid());
            let _ = store.register_principal(&owner, "user", &owner);
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _now| {
                    for (cid, ref_name, old_j, new_j) in [
                        (
                            cand_r1_unk,
                            "refs/heads/integration_unk",
                            &old_obj,
                            &new_obj,
                        ),
                        (
                            cand_r1_next,
                            "refs/heads/integration_unk",
                            &old_obj,
                            &next_obj,
                        ),
                        (cand_r2_unk, "refs/heads/integration_r2", &old_obj, &new_obj),
                        (
                            cand_r2_next,
                            "refs/heads/integration_r2",
                            &old_obj,
                            &next_obj,
                        ),
                        (cand_r3_unk, "refs/heads/integration_r3", &old_obj, &new_obj),
                        (
                            cand_r3_next,
                            "refs/heads/integration_r3",
                            &new_obj,
                            &next_obj,
                        ),
                    ] {
                        tx.execute(
                            "INSERT INTO integration_candidates(
                                candidate_id, project_id, project_revision, revision, repo_id,
                                repository_root_path, target_ref, git_profile_digest, old_oid_json,
                                source_oid_json, new_oid_json
                             ) VALUES(?1, ?2, 1, 0, 'repo-main', ?3, ?4, ?5, ?6, ?7, ?8)",
                            rusqlite::params![
                                cid.to_string(),
                                proj_a.to_string(),
                                repo_root_str,
                                ref_name,
                                prof_digest,
                                old_j.to_string(),
                                old_j.to_string(),
                                new_j.to_string(),
                            ],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    // Cas 1 : Lockfile Git -> `outcome_unknown`, redémarrage -> `suspect`, puis `ReconcileAction(confirmed_failure_no_effect)`
    // passe la publication à `reconciled`, libère le bail et débloque `cand_r1_next`.
    let lock_r1 = repo_dir.path().join(".git/refs/heads/integration_unk.lock");
    std::fs::write(&lock_r1, b"race-lock\n").unwrap();
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;
    let err_r1 = assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x203_0010,
            Some(proj_a),
            cand_r1_unk,
            Revision::INITIAL,
            "PublishIntegration",
            json!({"target_ref": "refs/heads/integration_unk", "candidate_id": cand_r1_unk.to_string()}),
        ))
        .await,
        ErrorCode::OutcomeUnknown,
    );
    assert_eq!(err_r1.reason_code, Some(ReasonCode::GitOutcomeUnknown));
    let _ = std::fs::remove_file(&lock_r1);

    drop(cli);
    handle.shutdown_graceful("restart r1").await.unwrap();
    let handle = bench.start().await;
    let mut cli = bench.connect(&handle, ClientKind::Cli).await;

    // Sans réconciliation, la branche reste bloquée (`ResourceBusy`).
    let _blocked = assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x203_0011,
            Some(proj_a),
            cand_r1_next,
            Revision::INITIAL,
            "PublishIntegration",
            json!({"target_ref": "refs/heads/integration_unk", "candidate_id": cand_r1_next.to_string()}),
        ))
        .await,
        ErrorCode::ResourceBusy,
    );

    let (action_r1_s, rev_r1): (String, i64) = {
        let cfg = bench.store_config();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            let pair = store
                .read_snapshot(|conn, _| {
                    conn.query_row(
                        "SELECT ip.action_id, a.revision
                         FROM integration_publications ip
                         JOIN actions a ON a.action_id = ip.action_id
                         WHERE ip.candidate_id = ?1",
                        [cand_r1_unk.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .map_err(unleash_store::StoreError::from_rusqlite)
                })
                .unwrap();
            store.shutdown().unwrap();
            pair
        })
        .await
        .unwrap()
    };
    let action_r1: ActionId = action_r1_s.parse().unwrap();
    let rec_r1 = cli
        .send_command(&cmd_env(
            &cli,
            0x203_0012,
            Some(proj_a),
            action_r1.as_uuid(),
            Revision::new(u64::try_from(rev_r1).unwrap()),
            "ReconcileAction",
            json!({
                "action_id": action_r1,
                "outcome": "confirmed_failure_no_effect",
                "reason": "verrou retiré, cible inchangée"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(rec_r1.state, ReceiptState::Completed);

    let gi_r1: GetIntegrationResponse = serde_json::from_value(
        cli.query(&query_env(
            0x203_0013,
            Some(proj_a),
            "GetIntegration",
            json!({"candidate_id": cand_r1_unk.to_string()}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(
        gi_r1.state, "reconciled",
        "A01-203: ReconcileAction doit faire passer integration_publications à 'reconciled'"
    );

    let pub_r1_next = cli
        .send_command(&cmd_env(
            &cli,
            0x203_0014,
            Some(proj_a),
            cand_r1_next,
            Revision::INITIAL,
            "PublishIntegration",
            json!({"target_ref": "refs/heads/integration_unk", "candidate_id": cand_r1_next.to_string()}),
        ))
        .await
        .unwrap();
    assert_eq!(pub_r1_next.state, ReceiptState::Completed);
    assert_eq!(
        read_git_ref_oid(repo_dir.path(), "refs/heads/integration_unk").await,
        next_oid_hex
    );

    // Cas 2 : ResolveActionOutcome(abandon_effect) sur `outcome_unknown` libère aussi la branche.
    let lock_r2 = repo_dir.path().join(".git/refs/heads/integration_r2.lock");
    std::fs::write(&lock_r2, b"race-lock-2\n").unwrap();
    let _ = assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x203_0020,
            Some(proj_a),
            cand_r2_unk,
            Revision::INITIAL,
            "PublishIntegration",
            json!({"target_ref": "refs/heads/integration_r2", "candidate_id": cand_r2_unk.to_string()}),
        ))
        .await,
        ErrorCode::OutcomeUnknown,
    );
    let _ = std::fs::remove_file(&lock_r2);

    let (action_r2_s, rev_r2): (String, i64) = {
        let cfg = bench.store_config();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            let pair = store
                .read_snapshot(|conn, _| {
                    conn.query_row(
                        "SELECT ip.action_id, a.revision
                         FROM integration_publications ip
                         JOIN actions a ON a.action_id = ip.action_id
                         WHERE ip.candidate_id = ?1",
                        [cand_r2_unk.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .map_err(unleash_store::StoreError::from_rusqlite)
                })
                .unwrap();
            store.shutdown().unwrap();
            pair
        })
        .await
        .unwrap()
    };
    let action_r2: ActionId = action_r2_s.parse().unwrap();
    let res_r2 = cli
        .send_command(&cmd_env(
            &cli,
            0x203_0021,
            Some(proj_a),
            action_r2.as_uuid(),
            Revision::new(u64::try_from(rev_r2).unwrap()),
            "ResolveActionOutcome",
            json!({
                "action_id": action_r2,
                "disposition": "abandon_effect",
                "reason": "abandon manuel après verrou"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(res_r2.state, ReceiptState::Completed);

    let pub_r2_next = cli
        .send_command(&cmd_env(
            &cli,
            0x203_0022,
            Some(proj_a),
            cand_r2_next,
            Revision::INITIAL,
            "PublishIntegration",
            json!({"target_ref": "refs/heads/integration_r2", "candidate_id": cand_r2_next.to_string()}),
        ))
        .await
        .unwrap();
    assert_eq!(pub_r2_next.state, ReceiptState::Completed);
    assert_eq!(
        read_git_ref_oid(repo_dir.path(), "refs/heads/integration_r2").await,
        next_oid_hex
    );

    // Cas 3 : Course/verrou sur `refs/heads/integration_r3` donnant `OutcomeUnknown`, puis
    // réconciliation `ReconcileAction(confirmed_success)` avec preuve durable -> `reconciled`,
    // libération du bail et déblocage de `cand_r3_next` (`new_oid -> next_oid`).
    let lock_r3 = repo_dir.path().join(".git/refs/heads/integration_r3.lock");
    std::fs::write(&lock_r3, b"race-lock-3\n").unwrap();
    let err_r3 = assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0x203_0030,
            Some(proj_a),
            cand_r3_unk,
            Revision::INITIAL,
            "PublishIntegration",
            json!({"target_ref": "refs/heads/integration_r3", "candidate_id": cand_r3_unk.to_string()}),
        ))
        .await,
        ErrorCode::OutcomeUnknown,
    );
    assert_eq!(err_r3.reason_code, Some(ReasonCode::GitOutcomeUnknown));
    let _ = std::fs::remove_file(&lock_r3);
    git_exec(
        repo_dir.path(),
        &["update-ref", "refs/heads/integration_r3", &new_oid_hex],
    )
    .await;
    let _ = auth_gen;

    let (action_r3_s, rev_r3, ev_r3_s): (String, i64, String) = {
        let cfg = bench.store_config();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(cfg).unwrap();
            let triple = store
                .read_snapshot(|conn, _| {
                    conn.query_row(
                        "SELECT ip.action_id, a.revision, ip.evidence_id
                         FROM integration_publications ip
                         JOIN actions a ON a.action_id = ip.action_id
                         WHERE ip.candidate_id = ?1",
                        [cand_r3_unk.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .map_err(unleash_store::StoreError::from_rusqlite)
                })
                .unwrap();
            store.shutdown().unwrap();
            triple
        })
        .await
        .unwrap()
    };
    let action_r3: ActionId = action_r3_s.parse().unwrap();
    let rec_r3 = cli
        .send_command(&cmd_env(
            &cli,
            0x203_0031,
            Some(proj_a),
            action_r3.as_uuid(),
            Revision::new(u64::try_from(rev_r3).unwrap()),
            "ReconcileAction",
            json!({
                "action_id": action_r3,
                "outcome": "confirmed_success",
                "observation_evidence_id": ev_r3_s,
                "reason": "état désiré déjà présent sur la cible"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(rec_r3.state, ReceiptState::Completed);

    let gi_r3: GetIntegrationResponse = serde_json::from_value(
        cli.query(&query_env(
            0x203_0032,
            Some(proj_a),
            "GetIntegration",
            json!({"candidate_id": cand_r3_unk.to_string()}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(gi_r3.state, "reconciled");
    assert_eq!(
        gi_r3.publications[0]
            .reconciliation_status
            .map(|s| format!("{s:?}")),
        Some(String::from("EffectObserved"))
    );

    let pub_r3_next = cli
        .send_command(&cmd_env(
            &cli,
            0x203_0033,
            Some(proj_a),
            cand_r3_next,
            Revision::INITIAL,
            "PublishIntegration",
            json!({"target_ref": "refs/heads/integration_r3", "candidate_id": cand_r3_next.to_string()}),
        ))
        .await
        .unwrap();
    assert_eq!(pub_r3_next.state, ReceiptState::Completed);
    assert_eq!(
        read_git_ref_oid(repo_dir.path(), "refs/heads/integration_r3").await,
        next_oid_hex
    );

    drop(cli);
    handle.shutdown_graceful("a01-203 done").await.unwrap();
}
