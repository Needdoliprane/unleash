// SPDX-License-Identifier: Apache-2.0
//! Suite d'audit sécurité Run-2 M6 (`INV-029`, `INV-035`, `INV-048`, `REQ-SEC-001`,
//! `REQ-SEC-003`, `REQ-SEC-004`).

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing,
    clippy::similar_names,
    reason = "Suite d'audit sécurité Run-2 M6 sur vrai daemon, IPC Unix et modules d'isolation"
)]

#[expect(
    dead_code,
    reason = "La fixture workflow_run partagée expose des helpers additionnels non utilisés ici"
)]
#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod workflow_run;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, params};
use secrecy::SecretString;
use serde_json::{Map, Value, json};
use unleash_action_broker::{
    ActionBroker, ActionIntent, ActionProvenance, ActionSubject, AuthorityLayer,
    AuthorizationOutcome, BrokerConfig, CallerIdentity, ConfigureGuardCommand, EffectsClass,
    GuardConstraint, GuardMappingProfile, GuardMode, IsolationMode as BrokerIsolationMode,
    IsolationRequirements, LocalAuthorityFallbackPolicy, NormalizedResourceRef,
    PlatformKeyringSecretStore, ScopeKind, compute_effective_authority,
};
use unleash_client::{
    ClientConfig, ClientError, CommandCorrelationQueue, CorrelationState, UnleashClient,
};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, Capability, DaemonConfig, DaemonHandle,
    DaemonStartOutcome, PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActionId, ActorId, AgentId, AgentLevel, AuthorityGeneration, BackupId, CommandId, DaemonEpoch,
    DaemonMode, DataLocality, DraftId, EvidenceId, Fence, GoalId, HostId, IdGeneratorPort,
    InvocationId, LineageFence, ManifestId, MissionId, ModelPolicy, OperationId, ProcessId,
    ProcessRunUuid, ProjectId, ReconcileStrategy, RequestId, Revision, RunId, SecretRef, SessionId,
    Sha256Digest, TimestampMs, WorktreeId,
};
use unleash_platform::isolation::{
    IsolationProfileKind, LinuxSeccompArch, OsIsolationPreflight, StrictIsolationError,
    StrictIsolationSpec, build_linux_bwrap_plan_for_arch, build_macos_seatbelt_profile,
    probe_host_isolation_with, render_macos_seatbelt_profile,
};
use unleash_platform::{KeyringPort, LocalSecureKeyring, PeerCredentials, effective_uid};
use unleash_process_host::{
    CONTROL_SECRET_FILENAME, EnvironmentMode, FencingGate, HostBootstrapSpec, HostControlSecret,
    IsolationMode as HostIsolationMode, OsIsolationBackendProbe, OsProcessInspector,
    ProcessHostError, ProcessHostServer, ResourceKind, effective_environment_digest_v1,
    explicit_environment_v1, store_control_secret,
};
use unleash_protocol::dto::{
    DiscoverTerminalsResponse, GetActivitySnapshotResponse, GetSecretReferenceStatusResponse,
    ListProcessesResponse, RemoteRevocationState, SecretReferenceState,
};
use unleash_protocol::{
    ClientKind, ClientUploadSegment, CommandEnvelope, ErrorCode, EventCausationKind, HelloRequest,
    IpcError, ProtocolVersion, QueryEnvelope, QueryResponse, ReasonCode, ReceiptState, RetryClass,
    Sensitivity, canonicalize_to_vec,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, EventAppendSpec, PrepareObjectRequest,
    PublishObjectReferenceRequest, StoreConfig, UnleashStore, WriteCriticality,
};
use unleash_testkit::{
    BrokerExecutionSpy, DeterministicGuardDouble, DeterministicIdGenerator, ManualClock,
    ManualClockTimer, ScriptedGuardOutcome, SecretResolutionSpy, TestIsolationProbe,
    local_test_dir,
};
use uuid::Uuid;
use workflow_run::RUN;

const PROJECT_A: ProjectId = ProjectId::from_u128(0x5001);

const HARNESS_SERVICE_PRINCIPAL: &str = "harness:trusted-observer";

struct AuditAuthVerifier {
    allowed_project: ProjectId,
}

impl AuthVerifierPort for AuditAuthVerifier {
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
            let actor_ref = format!("scoped:uid:{}", peer.uid);
            let actor_id = ActorId::new(&actor_ref).map_err(|e| {
                IpcError::new(
                    ErrorCode::AuthenticationFailed,
                    None,
                    e.to_string(),
                    RetryClass::Never,
                )
            })?;
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: hello.client_kind,
                actor_ref,
                actor_id,
                capabilities: caps,
                allowed_projects: Some(allowed),
            });
        }
        if hello.client_kind == ClientKind::Worker {
            if hello.capabilities.iter().any(|c| c == "harness:service") {
                let mut caps = HashSet::new();
                caps.insert(Capability::QueryDaemonDiagnostic);
                caps.insert(Capability::WorkerReport);
                let actor_id = ActorId::new(HARNESS_SERVICE_PRINCIPAL).map_err(|e| {
                    IpcError::new(
                        ErrorCode::AuthenticationFailed,
                        None,
                        e.to_string(),
                        RetryClass::Never,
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
            if let Some(worker_cap) = hello
                .capabilities
                .iter()
                .find(|c| c.starts_with("worker-agent:"))
            {
                let agent_suffix = worker_cap.trim_start_matches("worker-agent:");
                let actor_ref = format!("worker:agent:{agent_suffix}");
                let mut caps = HashSet::new();
                caps.insert(Capability::QueryDaemonDiagnostic);
                caps.insert(Capability::WorkerReport);
                let actor_id = ActorId::new(&actor_ref).map_err(|e| {
                    IpcError::new(
                        ErrorCode::AuthenticationFailed,
                        None,
                        e.to_string(),
                        RetryClass::Never,
                    )
                })?;
                return Ok(AuthenticatedSession {
                    peer_creds: peer,
                    client_kind: ClientKind::Worker,
                    actor_ref,
                    actor_id,
                    capabilities: caps,
                    allowed_projects: None,
                });
            }
        }
        PeerUidAuthVerifier.authenticate_peer(peer, hello)
    }
}

struct IdSeq(AtomicU64);

impl IdSeq {
    fn new(start: u64) -> Self {
        Self(AtomicU64::new(start))
    }

    fn next(&self) -> u128 {
        u128::from(self.0.fetch_add(1, Ordering::Relaxed))
    }
}

fn store_config(data_root: &Path) -> StoreConfig {
    let mut cfg = StoreConfig::new(data_root);
    cfg.owner_uid = effective_uid();
    cfg
}

async fn boot_daemon(data_root: &Path, rdv_dir: &Path, allowed_project: ProjectId) -> DaemonHandle {
    std::fs::set_permissions(rdv_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let cfg = DaemonConfig {
        data_root: Some(data_root.to_path_buf()),
        rendezvous_dir: Some(rdv_dir.to_path_buf()),
        auth_verifier: Arc::new(AuditAuthVerifier { allowed_project }),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("Daemon attendu démarré");
    };
    handle
}

fn cmd_env(
    auth: AuthorityGeneration,
    seq: &IdSeq,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload_val: Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(seq.next()),
        command_id: CommandId::from_u128(seq.next()),
        authority_generation: auth,
        actor_ref: None,
        project_id,
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload: match payload_val {
            Value::Object(m) => m,
            _ => Map::new(),
        },
    }
}

fn qry_env(
    seq: &IdSeq,
    project_id: Option<ProjectId>,
    query_type: &str,
    payload_val: Value,
) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(seq.next()),
        query_type: query_type.to_owned(),
        project_id,
        payload: match payload_val {
            Value::Object(m) => m,
            _ => Map::new(),
        },
    }
}

fn expect_remote_err<T: std::fmt::Debug>(res: Result<T, ClientError>) -> IpcError {
    match res {
        Err(ClientError::Remote(err)) => err,
        other => panic!("Erreur IPC distante attendue, reçu {other:?}"),
    }
}

fn assert_non_oracle_pair<T: std::fmt::Debug, U: std::fmt::Debug>(
    foreign_res: Result<T, ClientError>,
    missing_res: Result<U, ClientError>,
    label: &str,
) {
    let e_foreign = expect_remote_err(foreign_res);
    let e_missing = expect_remote_err(missing_res);
    assert_eq!(
        e_foreign.code,
        ErrorCode::NotFoundOrHidden,
        "{label}: projet étranger doit renvoyer NotFoundOrHidden, reçu {e_foreign:?}"
    );
    assert_eq!(
        e_foreign.reason_code, None,
        "{label}: projet étranger doit avoir reason_code=None, reçu {e_foreign:?}"
    );
    assert_eq!(
        e_missing.code,
        ErrorCode::NotFoundOrHidden,
        "{label}: ressource absente doit renvoyer NotFoundOrHidden, reçu {e_missing:?}"
    );
    assert_eq!(
        e_missing.reason_code, None,
        "{label}: ressource absente doit avoir reason_code=None, reçu {e_missing:?}"
    );
    assert_eq!(
        e_foreign.message, e_missing.message,
        "{label}: message divergent entre ressource projet B et ressource inexistante (oracle!)"
    );
}

fn stage_cas_object(
    store: &UnleashStore,
    bytes: &[u8],
    media_type: &str,
    owner_kind: &str,
    owner_id: &str,
) -> Sha256Digest {
    let digest = Sha256Digest::from_bytes(bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: digest,
            byte_length: u64::try_from(bytes.len()).unwrap(),
            media_type: media_type.to_owned(),
            owner_kind: owner_kind.to_owned(),
            owner_id: owner_id.to_owned(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&handle, bytes).unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id,
            object_hash: digest,
            object_generation: handle.object_generation,
            owner_kind: owner_kind.to_owned(),
            owner_id: owner_id.to_owned(),
            source_field: String::from("audit_fixture"),
        })
        .unwrap();
    digest
}

fn table_count_ro(db_path: &Path, table: &str) -> i64 {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

// ============================================================================
// 1. Canaris secrets (INV-048, REQ-SEC-003)
// ============================================================================
#[tokio::test]
async fn m6_audit_01_secret_canaries_rejected_and_redacted_end_to_end() {
    let data = local_test_dir("m6-sec1-dat").unwrap();
    let rdv = local_test_dir("m6-sec1-rdv").unwrap();
    let seq = IdSeq::new(0xA100_0001);
    let proj_a = ProjectId::from_u128(0xA101_0001);

    let handle = boot_daemon(data.path(), rdv.path(), proj_a).await;
    let sock = handle.socket_path().to_path_buf();
    let mut cli = UnleashClient::connect(ClientConfig::new(sock, ClientKind::Cli, "m6-sec1"))
        .await
        .unwrap();
    let auth = cli.hello().authority_generation;

    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj_a),
        proj_a.as_uuid(),
        Revision::INITIAL,
        "CreateProject",
        json!({ "name": "Audit Secret Canaries", "weight": 1 }),
    ))
    .await
    .unwrap();

    let sref_bad = Uuid::from_u128(0xA102_0001);
    for (idx, canary) in [
        "sk-live-canary-m6audit-999",
        "access_token=canary-m6audit-tok",
        "access_token = canary-m6audit-spaced",
        r#"{"access_token":"canary-m6audit-json"}"#,
        "Authorization: Bearer canary-hdr-tok",
        "os-secret:sk-live-canary",
        "vault://tok@vault.example/kv",
        "https://tok_canary@vault.example/path",
        "-----BEGIN PRIVATE KEY-----",
        "https://user:tok_canary2@vault.example/path",
        "Bearer canary-bearer-token-m6audit",
    ]
    .into_iter()
    .enumerate()
    {
        let res = cli
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(proj_a),
                sref_bad,
                Revision::INITIAL,
                "SetSecretReference",
                json!({
                    "opaque_secret_ref": canary,
                    "target_kind": "provider_profile",
                    "target_id": format!("prof-audit-{idx}"),
                    "scope_kind": "project",
                    "scope_id": proj_a.to_string(),
                    "reason": format!("canary-probe-{idx}")
                }),
            ))
            .await;
        let err = match res {
            Err(ClientError::Remote(e)) => e,
            other => panic!(
                "Canari '{canary}' aurait dû être refusé sur SetSecretReference (INV-048), reçu {other:?}"
            ),
        };
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        assert!(
            !err.message.contains(canary),
            "Le message IpcError ne doit jamais échoïr le canari '{canary}' : {}",
            err.message
        );
    }

    // Références opaques canoniques (os-secret:, vault://, keychain://, env-ref:) + libellé normal acceptés
    for (idx, valid_ref) in [
        "os-secret:ovpt-unleash/openai/default",
        "vault://kv/secret:v1",
        "env-ref:token:1",
    ]
    .into_iter()
    .enumerate()
    {
        let sref_canon = Uuid::from_u128(0xA102_0100 + u128::try_from(idx).unwrap());
        let rcpt = cli
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(proj_a),
                sref_canon,
                Revision::INITIAL,
                "SetSecretReference",
                json!({
                    "opaque_secret_ref": valid_ref,
                    "target_kind": "provider_profile",
                    "target_id": format!("prof-canon-{idx}"),
                    "scope_kind": "project",
                    "scope_id": proj_a.to_string(),
                    "reason": "Rotation api_key: ref mise à jour"
                }),
            ))
            .await
            .unwrap();
        assert_eq!(rcpt.state, ReceiptState::Completed);

        let st = cli
            .query(&qry_env(
                &seq,
                Some(proj_a),
                "GetSecretReferenceStatus",
                json!({ "secret_ref_id": sref_canon.to_string() }),
            ))
            .await
            .unwrap();
        assert!(
            !st.result.to_string().contains(valid_ref),
            "GetSecretReferenceStatus ne doit jamais exposer '{valid_ref}'"
        );
    }

    // Référence opaque valide : jamais exposée dans GetSecretReferenceStatus ni dans logs/projections
    let import_id = Uuid::from_u128(0xA102_0010);
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj_a),
        import_id,
        Revision::INITIAL,
        "BeginSecretImport",
        json!({
            "namespace": "provider",
            "purpose": "api_key",
            "secret_kind": "bearer_token",
            "target_kind": "provider_profile",
            "target_id": "prof-clean-a",
            "scope_kind": "project",
            "scope_id": proj_a.to_string()
        }),
    ))
    .await
    .unwrap();
    let opaque_marker = "keychain://ovpt/audit-m6/prof-clean-opaque-ref";
    let sref_ok = Uuid::from_u128(0xA102_0011);
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj_a),
        sref_ok,
        Revision::INITIAL,
        "SetSecretReference",
        json!({
            "opaque_secret_ref": opaque_marker,
            "target_kind": "provider_profile",
            "target_id": "prof-clean-a",
            "scope_kind": "project",
            "scope_id": proj_a.to_string(),
            "reason": "reference opaque valide"
        }),
    ))
    .await
    .unwrap();

    let status_raw = cli
        .query(&qry_env(
            &seq,
            Some(proj_a),
            "GetSecretReferenceStatus",
            json!({ "secret_ref_id": sref_ok.to_string() }),
        ))
        .await
        .unwrap();
    let status_typed: GetSecretReferenceStatusResponse =
        serde_json::from_value(status_raw.result.clone()).unwrap();
    assert_eq!(status_typed.items.len(), 1);
    assert_eq!(status_typed.items[0].status, SecretReferenceState::Active);
    assert_eq!(
        status_typed.items[0].remote_revocation_state,
        RemoteRevocationState::NotApplicable
    );
    assert!(
        !status_raw.result.to_string().contains(opaque_marker),
        "GetSecretReferenceStatus ne doit jamais exposer opaque_secret_ref"
    );

    // Préparer un rôle + un rapport contenant des canaris dans le texte libre -> vérifier rédaction sur ExportBundle et ExportReport
    let intent_id = Uuid::from_u128(0xA103_0001);
    let r_int = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            intent_id,
            Revision::INITIAL,
            "DeclareWorkIntent",
            json!({
                "category": "technical_resource",
                "objective": "Audit export redaction",
                "mission_id": null,
                "constraints": [],
                "deadline_at": null
            }),
        ))
        .await
        .unwrap();
    let q_id = Uuid::from_u128(0xA103_0002);
    let r_disc = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            q_id,
            Revision::INITIAL,
            "DiscoverResources",
            json!({
                "intent_id": r_int.aggregate_id,
                "intent_revision": r_int.new_revision,
                "resource_kinds": ["technical_resource"],
                "query": "role.audit.redact",
                "scope": { "project_id": proj_a, "repo_ids": [], "source_binding_ids": [], "registry_scopes": ["project"] },
                "consumer_context_ref": null,
                "include_unmerged": false,
                "required_freshness": "current",
                "limit": 10
            }),
        ))
        .await
        .unwrap();
    let cat_rev = cli
        .query(&qry_env(
            &seq,
            Some(proj_a),
            "GetCommandReceipt",
            json!({ "command_id": r_disc.command_id, "result_ref": format!("discovery-query:{q_id}") }),
        ))
        .await
        .unwrap()
        .result["catalog_revision"]
        .as_u64()
        .unwrap();
    let disc_id = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            Uuid::from_u128(0xA103_0003),
            Revision::INITIAL,
            "RecordDiscoveryDecision",
            json!({
                "intent_id": r_int.aggregate_id,
                "intent_revision": r_int.new_revision,
                "query_ids": [q_id],
                "purpose": "pre_creation",
                "decision": "create",
                "strategy": "new",
                "candidate_ids": [],
                "justification": "Create role for redaction test",
                "target_resource_id": null,
                "target_version_ref": null,
                "supersedes_receipt_id": null,
                "creation_use_id": null,
                "expected_catalog_revision": cat_rev
            }),
        ))
        .await
        .unwrap()
        .result_ref
        .unwrap();

    let role_draft = Uuid::from_u128(0xA104_0001);
    let r_cr = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            role_draft,
            Revision::INITIAL,
            "CreateRoleDraft",
            json!({
                "role_id": "role.audit.redact",
                "scope_kind": "project",
                "content": "clean start",
                "discovery_receipt_id": disc_id
            }),
        ))
        .await
        .unwrap();
    let leaked_text = "leak1=sk-live-canary-m6export access_token=canary_tok_export url=https://tok_canary_exp@vault.example/x pem=-----BEGIN PRIVATE KEY-----CANARYSECRET-----END PRIVATE KEY-----";
    let r_save = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            role_draft,
            r_cr.new_revision,
            "SaveRoleDraft",
            json!({ "content": leaked_text }),
        ))
        .await
        .unwrap();
    let r_val = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            role_draft,
            r_save.new_revision,
            "ValidateRole",
            json!({ "draft_id": role_draft.to_string() }),
        ))
        .await
        .unwrap();
    let eval_rep = r_val
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap()
        .to_owned();
    let r_pub = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            role_draft,
            r_save.new_revision,
            "PublishRoleVersion",
            json!({
                "draft_id": role_draft.to_string(),
                "evaluation_report_id": eval_rep,
                "discovery_receipt_id": disc_id
            }),
        ))
        .await
        .unwrap();
    let role_ver_id = r_pub
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("registry-version:")
        .unwrap()
        .to_owned();

    let r_bundle = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            Uuid::from_u128(0xA105_0001),
            Revision::INITIAL,
            "ExportBundle",
            json!({
                "target_ref": { "kind": "role", "id": role_ver_id },
                "format": "markdown"
            }),
        ))
        .await
        .unwrap();
    let bundle_digest: Sha256Digest = r_bundle
        .result_ref
        .as_deref()
        .unwrap()
        .split(':')
        .skip(2)
        .collect::<Vec<_>>()
        .join(":")
        .parse()
        .unwrap();

    // Injecter également une preuve contenant un canari et vérifier ExportReport
    let r_goal = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            GoalId::from_u128(0xA106_0001).as_uuid(),
            Revision::INITIAL,
            "CreateGoal",
            json!({
                "title": "Objectif avec access_token=canary_goal_tok et https://tok_goal@vault.example/g",
                "completion_policy": "human",
                "definition_ref": "def.goal.audit",
                "criteria": ["test redaction ExportReport"]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_goal.state, ReceiptState::Completed);

    let r_snap = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            Uuid::from_u128(0xA106_0002),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({ "subject": { "kind": "project", "id": proj_a }, "format": "json" }),
        ))
        .await
        .unwrap();
    let report_id = r_snap
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();
    let r_exp_rep = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            Uuid::from_u128(0xA106_0003),
            Revision::INITIAL,
            "ExportReport",
            json!({ "report_id": report_id, "format": "json", "include_evidence_refs": true }),
        ))
        .await
        .unwrap();
    let report_digest: Sha256Digest = r_exp_rep
        .result_ref
        .as_deref()
        .unwrap()
        .split(':')
        .skip(2)
        .collect::<Vec<_>>()
        .join(":")
        .parse()
        .unwrap();

    drop(cli);
    handle.shutdown_graceful("m6_sec1 done").await.unwrap();

    let data_path = data.path().to_path_buf();
    let (bundle_text, report_text) = tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(store_config(&data_path)).unwrap();
        let b_str =
            String::from_utf8(store.read_verified_object_bytes(bundle_digest).unwrap()).unwrap();
        let r_str =
            String::from_utf8(store.read_verified_object_bytes(report_digest).unwrap()).unwrap();
        store.shutdown().unwrap();
        (b_str, r_str)
    })
    .await
    .unwrap();

    for canary in [
        "sk-live-canary-m6export",
        "canary_tok_export",
        "tok_canary_exp",
        "CANARYSECRET",
        "canary_goal_tok",
        "tok_goal",
        opaque_marker,
    ] {
        assert!(
            !bundle_text.contains(canary),
            "ExportBundle ne doit jamais contenir le canari '{canary}' : {bundle_text}"
        );
        assert!(
            !report_text.contains(canary),
            "ExportReport ne doit jamais contenir le canari '{canary}' : {report_text}"
        );
    }
    assert!(bundle_text.contains("[REDACTED]"));
}

// ============================================================================
// 2. Anti-oracles & isolation inter-projets sur les 6 domaines IPC (INV-029)
// ============================================================================
#[tokio::test]
async fn m6_audit_02_cross_project_non_oracles_across_six_domains() {
    let data = local_test_dir("m6-sec2-dat").unwrap();
    let rdv = local_test_dir("m6-sec2-rdv").unwrap();
    let seq = IdSeq::new(0xA200_0001);
    let proj_b = ProjectId::from_u128(0xA201_0002);

    let wt_b = WorktreeId::from_u128(0xA202_0001);
    let snap_a = String::from("snap-m6-a");
    let snap_b = String::from("snap-m6-b");
    let op_b = OperationId::from_u128(0xA202_0002);
    let man_b = ManifestId::from_u128(0xA202_0003);
    let sess_b = SessionId::from_u128(0xA203_0002);
    let goal_b = GoalId::from_u128(0xA202_0004);
    let mission_b = MissionId::from_u128(0xA202_0005);
    let conv_b = Uuid::from_u128(0xA202_0010).to_string();
    let msg_b = Uuid::from_u128(0xA202_0011).to_string();
    let run_b = RunId::from_u128(0xA202_0006);
    let wf_draft_b = DraftId::from_u128(0xA202_0007);
    let auto_draft_b = Uuid::from_u128(0xA202_0008);
    let dr_b = String::from("dr-m6-b");
    let acc_b = Uuid::from_u128(0xA202_0009);
    let res_b = String::from("res-m6-b");
    let act_b = ActionId::from_u128(0xA202_000A);
    let inv_b = InvocationId::from_u128(0xA202_000B);
    let proc_b = ProcessId::from_u128(0xA202_000C);
    let purged_digest_b = Sha256Digest::from_bytes(b"m6-sec2-purged-b");
    let live_digest_a = Sha256Digest::from_bytes(b"m6-sec2-live-a");

    let data_path = data.path().to_path_buf();
    let snap_a_c = snap_a.clone();
    let snap_b_c = snap_b.clone();
    let conv_b_c = conv_b.clone();
    let msg_b_c = msg_b.clone();
    let dr_b_c = dr_b.clone();
    let res_b_c = res_b.clone();
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(store_config(&data_path)).unwrap();
        store.initialize_daemon_principals().unwrap();
        let actor = format!("uid:{}", effective_uid());
        store.register_principal(&actor, "user", &actor).unwrap();
        let daemon = store.daemon_state().unwrap();
        let auth_gen = daemon.authority_generation.to_string();
        let daemon_epoch = i64::try_from(daemon.daemon_epoch.as_u64()).unwrap();

        let proj_a_cmd = CommandId::from_u128(0xA201_F001);
        store
            .commit_command(CommitCommandRequest {
                actor_id: ActorId::new(&actor).unwrap(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(0xA201_F001),
                    command_id: proj_a_cmd,
                    authority_generation: daemon.authority_generation,
                    actor_ref: Some(actor.clone()),
                    project_id: Some(PROJECT_A),
                    aggregate_id: PROJECT_A.as_uuid(),
                    expected_revision: Revision::INITIAL,
                    command_type: String::from("CreateProject"),
                    payload: Map::new(),
                },
                target_aggregate: AggregateKind::Project,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::CreateProject {
                    project_id: PROJECT_A,
                    name: String::from("ProjA"),
                    weight: 1,
                },
                events: vec![EventAppendSpec {
                    event_type: String::from("ProjectCreated"),
                    aggregate_type: AggregateKind::Project,
                    aggregate_id: PROJECT_A.as_uuid(),
                    aggregate_revision: Revision::new(1),
                    project_id: Some(PROJECT_A),
                    correlation_id: Uuid::from_u128(0xA201_F001),
                    causation_kind: EventCausationKind::Command,
                    causation_id: None,
                    payload: Map::new(),
                    sensitivity: Sensitivity::Project,
                    outbox_destinations: Vec::new(),
                }],
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap();

        let digest_b = stage_cas_object(&store, b"{}", "application/json", "audit", "b-obj");
        let del_digest_b = stage_cas_object(&store, b"{\"del\":1}", "application/json", "audit", "b-del");
        let _ = stage_cas_object(&store, b"{\"ok\":true}", "application/json", "audit", "a-live");
        let csv_b = b"id,amount\nx,10\n";
        let csv_b_hash = Sha256Digest::from_bytes(csv_b);

        let proj_b_s = proj_b.to_string();
        let purged_b_s = purged_digest_b.as_prefixed_str();
        let live_b_s = digest_b.as_prefixed_str();
        let del_b_s = del_digest_b.as_prefixed_str();
        let live_a_s = live_digest_a.as_prefixed_str();
        let n1_b = AgentId::from_u128(0xA203_0001);
        let owner_uid_now = i64::from(effective_uid());
        let caller_pid_now = i64::from(std::process::id());

        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let ts = now.as_i64();
                let (trig_ev, rcpt_id): (String, String) = tx.query_row(
                    "SELECT event_id, causation_receipt_id FROM events ORDER BY sequence ASC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                tx.execute(
                    "UPDATE projects SET repositories_json = ?2 WHERE project_id = ?1",
                    params![
                        PROJECT_A.to_string(),
                        json!([{"repo_id":"repo-a","root_path":"/tmp/repo-a","default_branch":"main"}]).to_string(),
                    ],
                )?;
                tx.execute(
                    "INSERT INTO projects(project_id,name,weight,state,repositories_json,revision,created_at_ms)
                     VALUES(?1,'ProjB',1,'active',?2,1,?3)",
                    params![
                        proj_b_s,
                        json!([{"repo_id":"repo-secret-b","root_path":"/tmp/repo-b","default_branch":"main"}]).to_string(),
                        ts,
                    ],
                )?;
                tx.execute(
                    "INSERT OR REPLACE INTO object_records(object_hash,object_generation,relative_path,byte_length,media_type,state,delete_operation_id,created_at_ms,project_id)
                     VALUES(?1,1,'objects/a-live',11,'application/json','live',NULL,?2,?3),
                           (?4,1,'objects/b-purged',16,'application/json','tombstone',NULL,?2,?5),
                           (?6,1,'objects/b-csv',14,'text/csv','live',NULL,?2,?5),
                           (?7,1,'objects/b-del',9,'application/json','tombstone',?8,?2,?5)",
                    params![
                        live_a_s,
                        ts,
                        PROJECT_A.to_string(),
                        purged_b_s,
                        proj_b_s,
                        csv_b_hash.as_prefixed_str(),
                        del_b_s,
                        op_b.to_string(),
                    ],
                )?;
                // 1. core_admin fixtures in PROJECT_B
                tx.execute(
                    "INSERT INTO worktrees(worktree_id,project_id,repo_id,canonical_path,state,revision,created_at_ms)
                     VALUES(?1,?2,'repo-secret-b','/tmp/wt-b','active',1,?3)",
                    params![wt_b.to_string(), proj_b_s, ts],
                )?;
                tx.execute(
                    "INSERT INTO source_snapshots(snapshot_id,project_id,source_kind,source_ref,content_digest,generation,consistency,policy_revision,revision,observed_at_ms,state)
                     VALUES(?1,?2,'file_snapshot','src:b',?3,1,'atomic_fs_coherent',1,1,?4,'live'),
                           (?5,?6,'file_snapshot','src:a',?7,1,'atomic_fs_coherent',1,1,?4,'live')",
                    params![snap_b_c, proj_b_s, live_b_s, ts, snap_a_c, PROJECT_A.to_string(), live_a_s],
                )?;
                tx.execute(
                    "INSERT INTO object_deletions(delete_operation_id,object_hash,object_generation,relative_path,reason,decision_receipt_id,state,created_at_ms,completed_at_ms)
                     VALUES(?1,?2,1,'objects/b-del','audit',?3,'completed',?4,?4)",
                    params![op_b.to_string(), del_b_s, rcpt_id, ts],
                )?;
                tx.execute(
                    "INSERT INTO agents(agent_id,level,project_id,state,revision)
                     VALUES(?1,'N+1',?2,'active',1)",
                    params![n1_b.to_string(), proj_b_s],
                )?;
                tx.execute(
                    "INSERT INTO sessions(session_id,agent_id,head_manifest_id,revision,state,created_at_ms)
                     VALUES(?1,?2,NULL,1,'open',?3)",
                    params![sess_b.to_string(), n1_b.to_string(), ts],
                )?;
                tx.execute(
                    "INSERT INTO context_manifests(manifest_id,session_id,base_session_revision,content_hash,schema_version,created_at_ms)
                     VALUES(?1,?2,0,?3,1,?4)",
                    params![man_b.to_string(), sess_b.to_string(), live_b_s, ts],
                )?;
                // 2. missions_conv fixtures in PROJECT_B
                tx.execute(
                    "INSERT INTO goals(goal_id,project_id,owner_kind,owner_user_id,completion_policy,state,definition_ref,revision,created_at_ms)
                     VALUES(?1,?2,'user',?3,'human','active','def.b',1,?4)",
                    params![goal_b.to_string(), proj_b_s, actor, ts],
                )?;
                tx.execute(
                    "INSERT INTO missions(mission_id,goal_id,project_id,owner_kind,owner_user_id,completion_policy,state,revision)
                     VALUES(?1,?2,?3,'user',?4,'human','active',1)",
                    params![mission_b.to_string(), goal_b.to_string(), proj_b_s, actor],
                )?;
                tx.execute(
                    "INSERT INTO conversations(conversation_id,project_id,mission_id,subject_kind,subject_id,title,participants_json,state,revision,created_at_ms,updated_at_ms)
                     VALUES(?1,?2,?3,'mission',?3,'ConvSecretB','[]','open',1,?4,?4)",
                    params![conv_b_c, proj_b_s, mission_b.to_string(), ts],
                )?;
                tx.execute(
                    "INSERT INTO conversation_messages(message_id,conversation_id,sender_principal_id,recipient_agent_id,audience,body_text,attachments_json,visible_to_n2,needs_processing,created_at_ms)
                     VALUES(?1,?2,?3,?4,'direct','secret-msg-b','[]',0,0,?5)",
                    params![msg_b_c, conv_b_c, actor, n1_b.to_string(), ts],
                )?;
                // 3. workflows_auto fixtures in PROJECT_B
                tx.execute(
                    "INSERT INTO workflow_drafts(draft_id,project_id,source_kind,text_hash,text_utf8,revision,created_by_actor,created_at_ms,updated_at_ms)
                     VALUES(?1,?2,'text',?3,?4,1,?5,?6,?6)",
                    params![wf_draft_b.to_string(), proj_b_s, live_b_s, b"{}".to_vec(), actor, ts],
                )?;
                tx.execute(
                    "INSERT INTO workflow_versions(workflow_version_id,schema_version,visibility,content_hash,created_at_ms,publication_project_id)
                     VALUES('wfv-sec-b',1,'published',?1,?2,?3)",
                    params![live_b_s, ts, proj_b_s],
                )?;
                tx.execute(
                    "INSERT INTO workflow_runs(run_id,mission_id,workflow_version_id,purpose,selection_reason,effective_bundle_hash,state,revision,started_at_ms)
                     VALUES(?1,?2,'wfv-sec-b','operational','sec-b',?3,'running',1,?4)",
                    params![run_b.to_string(), mission_b.to_string(), live_b_s, ts],
                )?;
                tx.execute(
                    "INSERT INTO automation_drafts(draft_id,project_id,entry_id,origin_kind,content_hash,supported_modes_json,state,revision,created_by_principal_id,created_at_ms,updated_at_ms)
                     VALUES(?1,?2,'auto.secret.b','manual',?3,'[\"replay\"]','draft',1,?4,?5,?5)",
                    params![auto_draft_b.to_string(), proj_b_s, live_b_s, actor, ts],
                )?;
                tx.execute(
                    "INSERT INTO source_bindings(source_binding_id,project_id,kind,target_ref,state,revision,created_at_ms)
                     VALUES('sb-sec-b',?1,'client_upload',?2,'active',1,?3)",
                    params![proj_b_s, csv_b_hash.as_prefixed_str(), ts],
                )?;
                tx.execute(
                    "INSERT INTO automation_data_revisions(data_revision_id,source_binding_id,schema_hash,parser_profile_hash,content_hash,row_count,validation_receipt_id,created_at_ms)
                     VALUES(?1,'sb-sec-b',?2,?2,?3,1,?4,?5)",
                    params![dr_b_c, live_b_s, csv_b_hash.as_prefixed_str(), rcpt_id, ts],
                )?;
                // 4. skills_reports + connectors + security_recovery fixtures in PROJECT_B
                tx.execute(
                    "INSERT INTO connector_accounts(connector_account_id,provider_kind,client_profile,principal_issuer,principal_subject_type,principal_subject_id,binding_digest,auth_generation,consented_scopes_json,state,revision,created_at_ms,updated_at_ms)
                     VALUES(?1,'mcp','internal_token','local','service','mcp-b',?2,1,'[]','active',1,?3,?3)",
                    params![acc_b.to_string(), live_b_s, ts],
                )?;
                tx.execute(
                    "INSERT INTO connector_resources(resource_id,connector_account_id,provider_kind,resource_kind,provider_object_id,container_id,title,mime_type,parent_refs_json,capabilities_json,access_state,permissions_observed_at_ms,updated_at_ms)
                     VALUES(?1,?2,'mcp','page','ext-b','ws-b','DocB','text/markdown','[]','[\"preview\"]','accessible',?3,?3)",
                    params![res_b_c, acc_b.to_string(), ts],
                )?;
                tx.execute(
                    "INSERT INTO connector_resource_snapshots(snapshot_id,resource_id,connector_account_id,auth_generation,revision_ref,content_hash,extraction_version,capture_consistency,byte_count,observed_at_ms)
                     VALUES('snap-conn-b',?1,?2,1,'r0',?3,'md.v1','immutable_version_coherent',2,?4)",
                    params![res_b_c, acc_b.to_string(), live_b_s, ts],
                )?;
                tx.execute(
                    "INSERT INTO connector_assignments(assignment_id,connector_account_id,target_kind,resource_id,scope_descriptor_json,owner_type,owner_id,access_mode,revision_policy,pinned_snapshot_id,state,revision,created_at_ms,updated_at_ms)
                     VALUES('assign-conn-b',?1,'resource',?2,NULL,'project',?3,'read_only','latest_at_activation',NULL,'active',1,?4,?4)",
                    params![acc_b.to_string(), res_b_c, proj_b_s, ts],
                )?;
                tx.execute(
                    "INSERT INTO provider_profiles(profile_version_ref,provider_id,locality,pricing_version,source_kind,created_at_ms,profile_id,profile_version,config_object_hash,config_digest,config_json,preparation_digest,scope_kind,scope_owner_key,principal_id,actor_id,receipt_id)
                     VALUES('prof-b-secret:v1','ollama','local_only','v1','user_declared',?1,'prof-b-secret',1,?2,?2,'{}',?2,'project',?3,?4,?4,?5)",
                    params![ts, live_b_s, proj_b_s, actor, rcpt_id],
                )?;
                tx.execute(
                    "INSERT INTO effective_bundles(bundle_hash,schema_version,role_version_id,workflow_version_id,requested_model_profile_version_id,allowed_model_policy_hash,initial_context_manifest_id,scope_id,scope_revision,content_object_hash)
                     VALUES(?1,1,'role:b:v1','wfv-sec-b','prof-b-secret:v1',?1,?2,?3,1,?1)",
                    params![live_b_s, man_b.to_string(), proj_b_s],
                )?;
                tx.execute(
                    "INSERT INTO invocations(invocation_id,agent_id,session_id,trigger_event_id,run_id,effective_bundle_hash,context_manifest_id,state,wait_reason,admission_class,revision,created_at_ms)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,'waiting_durable','timer','work',1,?8)",
                    params![inv_b.to_string(), n1_b.to_string(), sess_b.to_string(), trig_ev, run_b.to_string(), live_b_s, man_b.to_string(), ts],
                )?;
                tx.execute(
                    "INSERT INTO actions(action_id,origin_kind,control_principal_id,run_id,action_type,payload_hash,authorization_ref,policy_revision,authority_generation,daemon_epoch,fence,state,reconcile_strategy,revision,created_at_ms,project_id,updated_at_ms)
                     VALUES(?1,'control_plane',?2,?3,'ext_call',?4,'auth-b',1,?5,?6,1,'outcome_unknown','observe_then_decide',1,?7,?8,?7)",
                    params![act_b.to_string(), actor, run_b.to_string(), live_b_s, auth_gen, daemon_epoch, ts, proj_b_s],
                )?;
                tx.execute(
                    "INSERT INTO processes(process_id,action_id,process_run_uuid,authority_generation,host_id,pid,pgid,boot_identity,start_identity,identity_backend,owner_uid,cwd_ref,worktree_id,state,last_observed_at_ms)
                     VALUES(?1,?2,?3,?4,'local',?5,?5,NULL,NULL,'procfs',?6,'/tmp/wt-b',?7,'live',?8)",
                    params![
                        proc_b.to_string(),
                        act_b.to_string(),
                        Uuid::from_u128(0xA202_000D).to_string(),
                        auth_gen,
                        caller_pid_now,
                        owner_uid_now,
                        wt_b.to_string(),
                        ts,
                    ],
                )?;
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
    })
    .await
    .unwrap();

    let handle = boot_daemon(data.path(), rdv.path(), PROJECT_A).await;
    let sock = handle.socket_path().to_path_buf();
    let mut admin = UnleashClient::connect(ClientConfig::new(
        sock.clone(),
        ClientKind::Cli,
        "m6-sec2-adm",
    ))
    .await
    .unwrap();
    let mut scoped_a = UnleashClient::connect(
        ClientConfig::new(sock, ClientKind::Cli, "m6-sec2-scoped")
            .with_capabilities(vec![String::from("scope:a")]),
    )
    .await
    .unwrap();
    let auth = admin.hello().authority_generation;

    // Rapports B vs A créés via IPC admin
    let rep_a_id = admin
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(PROJECT_A),
            Uuid::from_u128(0xA204_0001),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({ "subject": { "kind": "project", "id": PROJECT_A }, "format": "json" }),
        ))
        .await
        .unwrap()
        .result_ref
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();
    let rep_b_id = admin
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_b),
            Uuid::from_u128(0xA204_0002),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({ "subject": { "kind": "project", "id": proj_b }, "format": "json" }),
        ))
        .await
        .unwrap()
        .result_ref
        .unwrap()
        .strip_prefix("report:")
        .unwrap()
        .to_owned();

    let missing_uuid = Uuid::from_u128(0xDEAD_BEEF_9999);

    // Domaine 1 : core_admin
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetWorktree",
                json!({ "worktree_id": wt_b.to_string() }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetWorktree",
                json!({ "worktree_id": missing_uuid.to_string() }),
            ))
            .await,
        "core_admin::GetWorktree",
    );
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetContextManifest",
                json!({ "manifest_id": man_b }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetContextManifest",
                json!({ "manifest_id": missing_uuid }),
            ))
            .await,
        "core_admin::GetContextManifest",
    );
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetSnapshot",
                json!({ "snapshot_id": snap_b }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetSnapshot",
                json!({ "snapshot_id": "snap-missing-999" }),
            ))
            .await,
        "core_admin::GetSnapshot",
    );
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetOperation",
                json!({ "operation_id": op_b }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetOperation",
                json!({ "operation_id": missing_uuid }),
            ))
            .await,
        "core_admin::GetOperation",
    );
    // E4-1 : RequestContextCompaction (session étrangère vs absente -> même message sans UUID)
    assert_non_oracle_pair(
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                sess_b.as_uuid(),
                Revision::new(1),
                "RequestContextCompaction",
                json!({
                    "session_id": sess_b,
                    "manifest_id": man_b,
                    "strategy": "summary",
                    "reason": "probe compaction"
                }),
            ))
            .await,
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                missing_uuid,
                Revision::new(1),
                "RequestContextCompaction",
                json!({
                    "session_id": SessionId::from_uuid(missing_uuid),
                    "manifest_id": ManifestId::from_uuid(missing_uuid),
                    "strategy": "summary",
                    "reason": "probe compaction"
                }),
            ))
            .await,
        "core_admin::RequestContextCompaction",
    );
    // E4-2 : GetWorkspaceDiff (repo étranger vs absent, avec et sans snapshots du projet autorisé)
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetWorkspaceDiff",
                json!({ "repo_id": "repo-secret-b" }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetWorkspaceDiff",
                json!({ "repo_id": "repo-missing-999" }),
            ))
            .await,
        "core_admin::GetWorkspaceDiff(repo_id)",
    );
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetWorkspaceDiff",
                json!({
                    "repo_id": "repo-secret-b",
                    "base_snapshot_id": snap_a,
                    "target_snapshot_id": snap_a
                }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetWorkspaceDiff",
                json!({
                    "repo_id": "repo-missing-999",
                    "base_snapshot_id": snap_a,
                    "target_snapshot_id": snap_a
                }),
            ))
            .await,
        "core_admin::GetWorkspaceDiff(repo_id+snapshots)",
    );
    // E4-3 : GetActivitySnapshot filtré sur mission/run étrangers -> vue vide identique à inexistant
    for (filter_key, foreign_val, missing_val) in [
        ("mission_id", json!(mission_b), json!(missing_uuid)),
        ("run_id", json!(run_b), json!(missing_uuid)),
    ] {
        let mut p_foreign = Map::new();
        p_foreign.insert(filter_key.to_owned(), foreign_val);
        let mut p_missing = Map::new();
        p_missing.insert(filter_key.to_owned(), missing_val);

        let r_foreign: GetActivitySnapshotResponse = serde_json::from_value(
            scoped_a
                .query(&qry_env(
                    &seq,
                    Some(PROJECT_A),
                    "GetActivitySnapshot",
                    Value::Object(p_foreign),
                ))
                .await
                .unwrap()
                .result,
        )
        .unwrap();
        let r_missing: GetActivitySnapshotResponse = serde_json::from_value(
            scoped_a
                .query(&qry_env(
                    &seq,
                    Some(PROJECT_A),
                    "GetActivitySnapshot",
                    Value::Object(p_missing),
                ))
                .await
                .unwrap()
                .result,
        )
        .unwrap();
        assert_eq!(r_foreign.active_runs, 0);
        assert_eq!(r_foreign.active_terminals, 0);
        assert_eq!(r_foreign.unknown_outcome_actions, 0);
        assert!(r_foreign.recent_events.is_empty());
        assert_eq!(r_foreign.active_runs, r_missing.active_runs);
        assert_eq!(r_foreign.active_terminals, r_missing.active_terminals);
        assert_eq!(
            r_foreign.unknown_outcome_actions,
            r_missing.unknown_outcome_actions
        );
        assert_eq!(r_foreign.recent_events, r_missing.recent_events);
    }
    // E4-4 : ListProcesses & DiscoverTerminals filtrés sur entité étrangère -> liste vide identique à inexistant
    for (filter_key, foreign_val, missing_val) in [
        ("mission_id", json!(mission_b), json!(missing_uuid)),
        (
            "worktree_id",
            json!(wt_b.to_string()),
            json!(missing_uuid.to_string()),
        ),
    ] {
        let mut p_foreign = Map::new();
        p_foreign.insert(filter_key.to_owned(), foreign_val);
        let mut p_missing = Map::new();
        p_missing.insert(filter_key.to_owned(), missing_val);

        let lp_foreign: ListProcessesResponse = serde_json::from_value(
            scoped_a
                .query(&qry_env(
                    &seq,
                    Some(PROJECT_A),
                    "ListProcesses",
                    Value::Object(p_foreign),
                ))
                .await
                .unwrap()
                .result,
        )
        .unwrap();
        let lp_missing: ListProcessesResponse = serde_json::from_value(
            scoped_a
                .query(&qry_env(
                    &seq,
                    Some(PROJECT_A),
                    "ListProcesses",
                    Value::Object(p_missing),
                ))
                .await
                .unwrap()
                .result,
        )
        .unwrap();
        assert!(lp_foreign.items.is_empty());
        assert!(lp_foreign.next_cursor.is_none());
        assert_eq!(lp_foreign.items.len(), lp_missing.items.len());
    }
    let dt_foreign: DiscoverTerminalsResponse = serde_json::from_value(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "DiscoverTerminals",
                json!({ "mission_id": mission_b }),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    let dt_missing: DiscoverTerminalsResponse = serde_json::from_value(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "DiscoverTerminals",
                json!({ "mission_id": missing_uuid }),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert!(dt_foreign.items.is_empty());
    assert!(dt_foreign.next_cursor.is_none());
    assert_eq!(dt_foreign.items.len(), dt_missing.items.len());

    // Domaine 2 : missions_conv
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetGoal",
                json!({ "goal_id": goal_b }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetGoal",
                json!({ "goal_id": missing_uuid }),
            ))
            .await,
        "missions_conv::GetGoal",
    );
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetMission",
                json!({ "mission_id": mission_b }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetMission",
                json!({ "mission_id": missing_uuid }),
            ))
            .await,
        "missions_conv::GetMission",
    );
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetConversation",
                json!({ "conversation_id": conv_b }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetConversation",
                json!({ "conversation_id": missing_uuid.to_string() }),
            ))
            .await,
        "missions_conv::GetConversation",
    );
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetMessage",
                json!({ "message_id": msg_b }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetMessage",
                json!({ "message_id": missing_uuid.to_string() }),
            ))
            .await,
        "missions_conv::GetMessage",
    );

    // Domaine 3 : workflows_auto (queries + ImportAutomationData CAS cross-projet)
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetRun",
                json!({ "run_id": run_b }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetRun",
                json!({ "run_id": missing_uuid }),
            ))
            .await,
        "workflows_auto::GetRun",
    );
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetWorkflowDraft",
                json!({ "draft_id": wf_draft_b }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetWorkflowDraft",
                json!({ "draft_id": missing_uuid }),
            ))
            .await,
        "workflows_auto::GetWorkflowDraft",
    );
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetAutomationDraft",
                json!({ "draft_id": auto_draft_b.to_string() }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetAutomationDraft",
                json!({ "draft_id": missing_uuid.to_string() }),
            ))
            .await,
        "workflows_auto::GetAutomationDraft",
    );
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetAutomationDataRevision",
                json!({ "data_revision_id": dr_b }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetAutomationDataRevision",
                json!({ "data_revision_id": "dr-missing-999" }),
            ))
            .await,
        "workflows_auto::GetAutomationDataRevision",
    );
    let foreign_csv_hash = Sha256Digest::from_bytes(b"id,amount\nx,10\n");
    let absent_csv_hash = Sha256Digest::from_bytes(b"id,amount\nmissing,0\n");
    // E3 + INV-029 : client_upload sans segments sur hash étranger, hash CAS non client_upload, ou hash absent ->
    // erreur identique InvalidArgument / CLIENT_UPLOAD_MISMATCH (zéro oracle CAS ni repli hors client_upload)
    let cu_foreign = expect_remote_err(
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                Uuid::from_u128(0xA205_0001),
                Revision::INITIAL,
                "ImportAutomationData",
                json!({
                    "source": {
                        "kind": "client_upload",
                        "byte_length": 14,
                        "sha256": foreign_csv_hash.as_prefixed_str()
                    }
                }),
            ))
            .await,
    );
    let cu_absent = expect_remote_err(
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                Uuid::from_u128(0xA205_0002),
                Revision::INITIAL,
                "ImportAutomationData",
                json!({
                    "source": {
                        "kind": "client_upload",
                        "byte_length": 14,
                        "sha256": absent_csv_hash.as_prefixed_str()
                    }
                }),
            ))
            .await,
    );
    let cu_non_upload = expect_remote_err(
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                Uuid::from_u128(0xA205_0003),
                Revision::INITIAL,
                "ImportAutomationData",
                json!({
                    "source": {
                        "kind": "client_upload",
                        "byte_length": 11,
                        "sha256": live_digest_a.as_prefixed_str()
                    }
                }),
            ))
            .await,
    );
    for e in [&cu_foreign, &cu_absent, &cu_non_upload] {
        assert_eq!(e.code, ErrorCode::InvalidArgument);
        assert_eq!(e.reason_code, Some(ReasonCode::ClientUploadMismatch));
    }
    assert_eq!(cu_foreign.message, cu_absent.message);
    assert_eq!(cu_non_upload.message, cu_absent.message);

    // Domaine 4 : skills_reports
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetReportSnapshot",
                json!({ "report_id": rep_b_id }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetReportSnapshot",
                json!({ "report_id": missing_uuid.to_string() }),
            ))
            .await,
        "skills_reports::GetReportSnapshot",
    );
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "CompareReports",
                json!({ "left_report_id": rep_a_id, "right_report_id": rep_b_id }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "CompareReports",
                json!({ "left_report_id": rep_a_id, "right_report_id": missing_uuid.to_string() }),
            ))
            .await,
        "skills_reports::CompareReports",
    );
    assert_non_oracle_pair(
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                Uuid::from_u128(0xA205_0011),
                Revision::INITIAL,
                "CreateRoleDraft",
                json!({
                    "role_id": "role.probe.repo",
                    "scope_kind": "repository",
                    "scope_owner_key": "repo-secret-b",
                    "content": "probe"
                }),
            ))
            .await,
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                Uuid::from_u128(0xA205_0012),
                Revision::INITIAL,
                "CreateRoleDraft",
                json!({
                    "role_id": "role.probe.repo2",
                    "scope_kind": "repository",
                    "scope_owner_key": "repo-missing-999",
                    "content": "probe"
                }),
            ))
            .await,
        "skills_reports::CreateRoleDraft(repository)",
    );

    // Domaine 5 : connectors
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetResource",
                json!({ "resource_id": res_b }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "GetResource",
                json!({ "resource_id": "res-missing-999" }),
            ))
            .await,
        "connectors::GetResource",
    );
    assert_non_oracle_pair(
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "PreviewResource",
                json!({ "resource_id": res_b }),
            ))
            .await,
        scoped_a
            .query(&qry_env(
                &seq,
                Some(PROJECT_A),
                "PreviewResource",
                json!({ "resource_id": "res-missing-999" }),
            ))
            .await,
        "connectors::PreviewResource",
    );
    assert_non_oracle_pair(
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                Uuid::from_u128(0xA205_0021),
                Revision::INITIAL,
                "AssignResource",
                json!({
                    "connector_account_id": acc_b.to_string(),
                    "resource_id": res_b,
                    "owner_type": "mission",
                    "owner_id": mission_b,
                    "access_mode": "read_only",
                    "revision_policy": "latest_at_activation"
                }),
            ))
            .await,
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                Uuid::from_u128(0xA205_0022),
                Revision::INITIAL,
                "AssignResource",
                json!({
                    "connector_account_id": missing_uuid.to_string(),
                    "resource_id": "res-missing-999",
                    "owner_type": "mission",
                    "owner_id": missing_uuid,
                    "access_mode": "read_only",
                    "revision_policy": "latest_at_activation"
                }),
            ))
            .await,
        "connectors::AssignResource",
    );

    // Domaine 6 : security_recovery (déclassification CAS & profil + action + invocation)
    let declass_base = json!({
        "sources": [{ "source_ref": format!("project:{PROJECT_A}"), "policy_before": "confidential", "policy_after": "project" }],
        "transformation": "redact",
        "destination": "profile:prof-b-secret",
        "content_digest": live_digest_a,
        "scope": "session",
        "valid_until_ms": 4_102_444_800_000_i64,
        "justification": "probe cross profile"
    });
    let declass_missing = json!({
        "sources": [{ "source_ref": format!("project:{PROJECT_A}"), "policy_before": "confidential", "policy_after": "project" }],
        "transformation": "redact",
        "destination": "profile:prof-missing-999",
        "content_digest": live_digest_a,
        "scope": "session",
        "valid_until_ms": 4_102_444_800_000_i64,
        "justification": "probe cross profile"
    });
    assert_non_oracle_pair(
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                Uuid::from_u128(0xA205_0031),
                Revision::INITIAL,
                "RecordDeclassificationDecision",
                declass_base,
            ))
            .await,
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                Uuid::from_u128(0xA205_0032),
                Revision::INITIAL,
                "RecordDeclassificationDecision",
                declass_missing,
            ))
            .await,
        "security_recovery::RecordDeclassificationDecision(profile)",
    );
    assert_non_oracle_pair(
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                Uuid::from_u128(0xA205_0033),
                Revision::INITIAL,
                "RecordDeclassificationDecision",
                json!({
                    "sources": [{ "source_ref": format!("project:{PROJECT_A}"), "policy_before": "confidential", "policy_after": "project" }],
                    "transformation": "redact",
                    "destination": "profile:prof-missing-999",
                    "content_digest": purged_digest_b,
                    "scope": "session",
                    "valid_until_ms": 4_102_444_800_000_i64,
                    "justification": "probe cross CAS tombstone"
                }),
            ))
            .await,
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                Uuid::from_u128(0xA205_0034),
                Revision::INITIAL,
                "RecordDeclassificationDecision",
                json!({
                    "sources": [{ "source_ref": format!("project:{PROJECT_A}"), "policy_before": "confidential", "policy_after": "project" }],
                    "transformation": "redact",
                    "destination": "profile:prof-missing-999",
                    "content_digest": absent_csv_hash,
                    "scope": "session",
                    "valid_until_ms": 4_102_444_800_000_i64,
                    "justification": "probe cross CAS absent"
                }),
            ))
            .await,
        "security_recovery::RecordDeclassificationDecision(CAS)",
    );
    assert_non_oracle_pair(
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                act_b.as_uuid(),
                Revision::new(1),
                "ResolveActionOutcome",
                json!({ "action_id": act_b, "disposition": "acknowledge_unknown", "reason": "probe" }),
            ))
            .await,
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                missing_uuid,
                Revision::new(1),
                "ResolveActionOutcome",
                json!({ "action_id": ActionId::from_uuid(missing_uuid), "disposition": "acknowledge_unknown", "reason": "probe" }),
            ))
            .await,
        "security_recovery::ResolveActionOutcome",
    );
    assert_non_oracle_pair(
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                inv_b.as_uuid(),
                Revision::new(1),
                "ResumeRecoveredInvocation",
                json!({ "invocation_id": inv_b, "budget_verified": true, "reason": "probe" }),
            ))
            .await,
        scoped_a
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                missing_uuid,
                Revision::new(1),
                "ResumeRecoveredInvocation",
                json!({ "invocation_id": InvocationId::from_uuid(missing_uuid), "budget_verified": true, "reason": "probe" }),
            ))
            .await,
        "security_recovery::ResumeRecoveredInvocation",
    );

    drop((scoped_a, admin));
    handle.shutdown_graceful("m6_sec2 done").await.unwrap();
}

// ============================================================================
// 3. Anti-usurpation d'identité & autorité (Cli/Tui/Gui, Worker, Probe)
// ============================================================================
#[tokio::test]
async fn m6_audit_03_identity_and_authority_anti_spoofing() {
    let data = local_test_dir("m6-sec3-dat").unwrap();
    let rdv = local_test_dir("m6-sec3-rdv").unwrap();
    let seq = IdSeq::new(0xA300_0001);

    let agent_a = AgentId::from_u128(0xA301_0001);
    let agent_b = AgentId::from_u128(0xA301_0002);
    let inv_a = InvocationId::from_u128(0xA302_0001);
    let act_a = ActionId::from_u128(0xA303_0001);
    let proc_a = ProcessId::from_u128(0xA304_0001);
    let attempt_a = Uuid::from_u128(0xA305_0001).to_string();

    let data_path = data.path().to_path_buf();
    let attempt_a_c = attempt_a.clone();
    tokio::task::spawn_blocking(move || {
        let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
        let (fixture, create_run_cmd, caller) = workflow_run::prepare_with_role(
            store_config(&data_path),
            actor,
            AgentLevel::N,
            |_, scope, project| {
                *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                    "scope_id": project.to_string(),
                    "scope_revision": 1
                });
            },
            |role| {
                assert!(workflow_run::without_worktree(role));
            },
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

        let worker_a_principal = format!("worker:agent:{agent_a}");
        let worker_b_principal = format!("worker:agent:{agent_b}");
        let cas_hash = stage_cas_object(
            &fixture.store,
            b"{}",
            "application/json",
            "audit",
            "m6-sec3-anchor",
        );
        let caller_pid = i64::from(std::process::id());
        let owner_uid = i64::from(effective_uid());
        let attempt_a_tx = attempt_a_c.clone();

        fixture
            .store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let ts = now.as_i64();
                let (auth_gen, stream_id): (String, String) = tx.query_row(
                    "SELECT authority_generation, stream_id FROM daemon_state WHERE singleton = 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let trig_ev: String = tx.query_row(
                    "SELECT event_id FROM events WHERE stream_id = ?1 ORDER BY sequence ASC LIMIT 1",
                    [&stream_id],
                    |r| r.get(0),
                )?;
                let bundle_hash: String = tx.query_row(
                    "SELECT effective_bundle_hash FROM workflow_runs WHERE run_id = ?1",
                    [RUN.to_string()],
                    |r| r.get(0),
                )?;
                for wp in [
                    HARNESS_SERVICE_PRINCIPAL,
                    &worker_a_principal,
                    &worker_b_principal,
                ] {
                    let kind = if wp == HARNESS_SERVICE_PRINCIPAL {
                        "service"
                    } else {
                        "agent"
                    };
                    tx.execute(
                        "INSERT OR IGNORE INTO principals(principal_id,principal_kind,actor_id,state,created_at_ms)
                         VALUES(?1,?2,?1,'active',?3)",
                        params![wp, kind, ts],
                    )?;
                }
                for ag in [agent_a, agent_b] {
                    tx.execute(
                        "INSERT INTO agents(agent_id,level,project_id,state,revision) VALUES(?1,'N',?2,'active',1)",
                        params![ag.to_string(), PROJECT_A.to_string()],
                    )?;
                }
                let sess_a = SessionId::from_u128(0xA306_0001);
                let man_a = ManifestId::from_u128(0xA307_0001);
                tx.execute(
                    "INSERT INTO sessions(session_id,agent_id,head_manifest_id,revision,state,created_at_ms)
                     VALUES(?1,?2,NULL,1,'open',?3)",
                    params![sess_a.to_string(), agent_a.to_string(), ts],
                )?;
                tx.execute(
                    "INSERT INTO context_manifests(manifest_id,session_id,base_session_revision,content_hash,schema_version,created_at_ms)
                     VALUES(?1,?2,0,?3,1,?4)",
                    params![man_a.to_string(), sess_a.to_string(), cas_hash.as_prefixed_str(), ts],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO effective_bundles(bundle_hash,schema_version,role_version_id,workflow_version_id,requested_model_profile_version_id,allowed_model_policy_hash,initial_context_manifest_id,scope_id,scope_revision,content_object_hash)
                     VALUES(?1,1,'role-v1',NULL,'profile-v1',?2,?3,?4,1,?2)",
                    params![bundle_hash, cas_hash.as_prefixed_str(), man_a.to_string(), PROJECT_A.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO invocations(invocation_id,agent_id,session_id,trigger_event_id,run_id,effective_bundle_hash,context_manifest_id,state,admission_class,revision,created_at_ms)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,'running','work',1,?8)",
                    params![
                        inv_a.to_string(),
                        agent_a.to_string(),
                        sess_a.to_string(),
                        trig_ev,
                        RUN.to_string(),
                        bundle_hash,
                        man_a.to_string(),
                        ts,
                    ],
                )?;
                tx.execute(
                    "INSERT INTO invocation_attempts(attempt_id,invocation_id,ordinal,authority_generation,daemon_epoch,fence,process_id,state,started_at_ms)
                     VALUES(?1,?2,1,?3,1,1,NULL,'running',?4)",
                    params![attempt_a_tx, inv_a.to_string(), auth_gen, ts],
                )?;
                tx.execute(
                    "INSERT INTO actions(action_id,origin_kind,control_principal_id,run_id,invocation_id,attempt_id,action_type,payload_hash,policy_revision,authority_generation,daemon_epoch,fence,state,reconcile_strategy,revision,created_at_ms,project_id,updated_at_ms)
                     VALUES(?1,'invocation',NULL,?2,?3,?4,'RunCommand',?5,1,?6,1,1,'observed_success','observe_then_decide',1,?7,?8,?7)",
                    params![
                        act_a.to_string(),
                        RUN.to_string(),
                        inv_a.to_string(),
                        attempt_a_tx,
                        cas_hash.as_prefixed_str(),
                        auth_gen,
                        ts,
                        PROJECT_A.to_string(),
                    ],
                )?;
                tx.execute(
                    "INSERT INTO processes(process_id,action_id,process_run_uuid,authority_generation,host_id,pid,pgid,boot_identity,start_identity,identity_backend,owner_uid,cwd_ref,worktree_id,state,last_observed_at_ms)
                     VALUES(?1,?2,?3,?4,'local',?5,?5,NULL,NULL,'procfs',?6,'/tmp',NULL,'live',?7)",
                    params![
                        proc_a.to_string(),
                        act_a.to_string(),
                        Uuid::from_u128(0xA308_0001).to_string(),
                        auth_gen,
                        caller_pid,
                        owner_uid,
                        ts,
                    ],
                )?;
                tx.execute(
                    "UPDATE invocation_attempts SET process_id = ?1 WHERE attempt_id = ?2",
                    params![proc_a.to_string(), attempt_a_tx],
                )?;
                Ok(())
            })
            .unwrap();
        fixture.store.shutdown().unwrap();
    })
    .await
    .unwrap();

    let handle = boot_daemon(data.path(), rdv.path(), PROJECT_A).await;
    let sock = handle.socket_path().to_path_buf();

    let mut cli =
        UnleashClient::connect(ClientConfig::new(sock.clone(), ClientKind::Cli, "sec3-cli"))
            .await
            .unwrap();
    let mut tui =
        UnleashClient::connect(ClientConfig::new(sock.clone(), ClientKind::Tui, "sec3-tui"))
            .await
            .unwrap();
    let mut gui =
        UnleashClient::connect(ClientConfig::new(sock.clone(), ClientKind::Gui, "sec3-gui"))
            .await
            .unwrap();
    let mut worker_a = UnleashClient::connect(
        ClientConfig::new(sock.clone(), ClientKind::Worker, "sec3-wa")
            .with_capabilities(vec![format!("worker-agent:{agent_a}")]),
    )
    .await
    .unwrap();
    let mut worker_b = UnleashClient::connect(
        ClientConfig::new(sock.clone(), ClientKind::Worker, "sec3-wb")
            .with_capabilities(vec![format!("worker-agent:{agent_b}")]),
    )
    .await
    .unwrap();
    let mut harness = UnleashClient::connect(
        ClientConfig::new(sock.clone(), ClientKind::Worker, "sec3-h")
            .with_capabilities(vec![String::from("harness:service")]),
    )
    .await
    .unwrap();
    let mut probe =
        UnleashClient::connect(ClientConfig::new(sock, ClientKind::Probe, "sec3-probe"))
            .await
            .unwrap();
    let auth = cli.hello().authority_generation;

    // Aligner invocations, invocation_attempts et processes sur l'incarnation courante du daemon
    {
        let db_path = data.path().join("unleash-authority.db");
        let epoch_now = i64::try_from(handle.daemon_epoch().as_u64()).unwrap();
        let auth_str = auth.to_string();
        let inv_str = inv_a.to_string();
        let att_str = attempt_a.clone();
        let proc_str = proc_a.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = Connection::open(&db_path).unwrap();
            conn.busy_timeout(Duration::from_secs(5)).unwrap();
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
                params![auth_str, epoch_now, att_str],
            )
            .unwrap();
            tx.execute(
                "UPDATE processes
                    SET state = 'live', authority_generation = ?1
                  WHERE process_id = ?2",
                params![auth_str, proc_str],
            )
            .unwrap();
            tx.commit().unwrap();
        })
        .await
        .unwrap();
    }

    let snap_sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let exp_sha = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    let claim_payload = json!({
        "schema_version": "unleash.contract-claim.v1",
        "subject": {
            "subject_id": "cand-sec3",
            "subject_revision": 1,
            "scope_id": PROJECT_A.to_string(),
            "scope_revision": 1,
            "snapshot_ref": { "kind": "git_tree", "id": "snap-sec3", "sha256": snap_sha }
        },
        "statement": "Claim ancré worker A",
        "proposition": {
            "kind": "observable",
            "predicate_ref": { "id": "process.exit_code", "version": 1 },
            "expectation_ref": { "id": "unit", "version": 1, "sha256": exp_sha },
            "execution_binding_id": "exec-sec3",
            "asserted_value": 0
        },
        "observation_ids": [],
        "run_id": RUN,
        "action_id": act_a
    });
    let obs_bytes = canonicalize_to_vec(&json!({"exit_code": 0})).unwrap();
    let obs_hash = Sha256Digest::from_bytes(&obs_bytes);
    let obs_map: Map<String, Value> = serde_json::from_slice(&obs_bytes).unwrap();
    let obs_payload = json!({
        "adapter_id": "cargo-test",
        "adapter_provenance": "harness.v1",
        "action_id": act_a,
        "run_id": RUN,
        "snapshot_ref": "snap-sec3",
        "schema_version": 1,
        "content_hash": obs_hash,
        "observed_at_ms": 1_700_000_002_000_i64,
        "summary": "observation",
        "payload": obs_map
    });
    let judg_payload = json!({
        "contract_ref": { "kind": "contract", "id": "contract.fixture", "version": "1" },
        "subject": claim_payload["subject"],
        "verdict": "satisfied",
        "observation_ids": [Uuid::from_u128(0xDEAD_0001)],
        "claim_ids": [],
        "reason": "anti-spoof judgment",
        "authority_ref": HARNESS_SERVICE_PRINCIPAL,
        "run_id": RUN
    });

    // 3a. Cli / Tui / Gui refusés sur RecordClaim, RecordObservation, RecordJudgment
    for human_client in [&mut cli, &mut tui, &mut gui] {
        for (verb, pl) in [
            ("RecordClaim", claim_payload.clone()),
            ("RecordObservation", obs_payload.clone()),
            ("RecordJudgment", judg_payload.clone()),
        ] {
            let err = expect_remote_err(
                human_client
                    .send_command(&cmd_env(
                        auth,
                        &seq,
                        Some(PROJECT_A),
                        Uuid::from_u128(seq.next()),
                        Revision::INITIAL,
                        verb,
                        pl,
                    ))
                    .await,
            );
            assert_eq!(
                err.code,
                ErrorCode::CapabilityDenied,
                "{verb} sur client humain"
            );
            assert_eq!(err.reason_code, Some(ReasonCode::OperationNotAuthorized));
        }
    }

    // 3b. Usurpation actor_ref sur Cli -> AuthenticationFailed
    let mut forged_cmd = cmd_env(
        auth,
        &seq,
        Some(PROJECT_A),
        Uuid::from_u128(0xA310_0001),
        Revision::INITIAL,
        "CreateGoal",
        json!({ "title": "Usurp", "definition_ref": "def.x", "reason": "r" }),
    );
    forged_cmd.actor_ref = Some(String::from("uid:0:forged-root"));
    assert_eq!(
        expect_remote_err(cli.send_command(&forged_cmd).await).code,
        ErrorCode::AuthenticationFailed
    );

    // 3c. Worker refusé sur CreateProject, StopDaemon, RecordObservation, RecordJudgment
    for (verb, pid, agg, rev, pl) in [
        (
            "CreateProject",
            Some(ProjectId::from_u128(0xA311_0001)),
            ProjectId::from_u128(0xA311_0001).as_uuid(),
            Revision::INITIAL,
            json!({ "name": "ForbidWorker", "weight": 1 }),
        ),
        (
            "StopDaemon",
            None,
            auth.as_uuid(),
            Revision::new(1),
            json!({ "grace_timeout_ms": 0, "reason": "forbid" }),
        ),
        (
            "RecordObservation",
            Some(PROJECT_A),
            Uuid::from_u128(0xA311_0002),
            Revision::INITIAL,
            obs_payload.clone(),
        ),
        (
            "RecordJudgment",
            Some(PROJECT_A),
            Uuid::from_u128(0xA311_0003),
            Revision::INITIAL,
            judg_payload.clone(),
        ),
    ] {
        let err = expect_remote_err(
            worker_a
                .send_command(&cmd_env(auth, &seq, pid, agg, rev, verb, pl))
                .await,
        );
        assert_eq!(err.code, ErrorCode::CapabilityDenied, "Worker sur {verb}");
        assert_eq!(err.reason_code, Some(ReasonCode::OperationNotAuthorized));
    }

    // 3d. Cross-worker RecordClaim : worker_b usurpant l'invocation/action de worker_a est refusé, worker_a passe
    let cross_claim_err = expect_remote_err(
        worker_b
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(PROJECT_A),
                Uuid::from_u128(0xA312_0001),
                Revision::INITIAL,
                "RecordClaim",
                claim_payload.clone(),
            ))
            .await,
    );
    assert_eq!(cross_claim_err.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        cross_claim_err.reason_code,
        Some(ReasonCode::OperationNotAuthorized)
    );

    let ok_claim = worker_a
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(PROJECT_A),
            Uuid::from_u128(0xA312_0002),
            Revision::INITIAL,
            "RecordClaim",
            claim_payload.clone(),
        ))
        .await
        .unwrap();
    assert_eq!(ok_claim.state, ReceiptState::Completed);
    let claim_ev_id: EvidenceId = ok_claim
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evidence:")
        .unwrap()
        .parse()
        .unwrap();

    // Harness service valide RecordObservation -> RecordJudgment sur le claim réel
    let ok_obs = harness
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(PROJECT_A),
            Uuid::from_u128(0xA312_0003),
            Revision::INITIAL,
            "RecordObservation",
            obs_payload,
        ))
        .await
        .unwrap();
    assert_eq!(ok_obs.state, ReceiptState::Completed);
    let obs_ev_id: EvidenceId = ok_obs
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evidence:")
        .unwrap()
        .parse()
        .unwrap();

    let ok_judg = harness
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(PROJECT_A),
            Uuid::from_u128(0xA312_0004),
            Revision::INITIAL,
            "RecordJudgment",
            json!({
                "contract_ref": { "kind": "contract", "id": "contract.fixture", "version": "1" },
                "subject": claim_payload["subject"],
                "verdict": "satisfied",
                "observation_ids": [obs_ev_id],
                "claim_ids": [claim_ev_id],
                "reason": "corroboration harness service M6",
                "authority_ref": HARNESS_SERVICE_PRINCIPAL,
                "run_id": RUN
            }),
        ))
        .await
        .unwrap();
    assert_eq!(ok_judg.state, ReceiptState::Completed);

    // 3e. ClientKind::Probe limité exclusivement à GetDaemonStatus
    let status_ok = probe
        .query(&qry_env(&seq, None, "GetDaemonStatus", json!({})))
        .await
        .unwrap();
    assert_eq!(status_ok.result["mode"], "ready");

    for qtype in ["GetOverview", "ListProjects"] {
        let err = expect_remote_err(probe.query(&qry_env(&seq, None, qtype, json!({}))).await);
        assert_eq!(err.code, ErrorCode::CapabilityDenied, "Probe sur {qtype}");
    }
    for (verb, pl) in [
        (
            "CreateProject",
            json!({ "name": "ProbeDenied", "weight": 1 }),
        ),
        ("RecordClaim", claim_payload),
    ] {
        let err = expect_remote_err(
            probe
                .send_command(&cmd_env(
                    auth,
                    &seq,
                    Some(PROJECT_A),
                    Uuid::from_u128(seq.next()),
                    Revision::INITIAL,
                    verb,
                    pl,
                ))
                .await,
        );
        assert_eq!(err.code, ErrorCode::CapabilityDenied, "Probe sur {verb}");
    }

    // 3f. Rejet ClientUploadSegment + upload_and_submit 1-segment (CapabilityDenied, jamais Disconnected) sur Worker et Probe (M2, E1)
    let w_upload_cid = CommandId::from_u128(seq.next());
    let w_payload = b"id,v\n1,2\n";
    let mut worker_upload_q = CommandCorrelationQueue::in_memory();
    worker_upload_q
        .enqueue(
            CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(seq.next()),
                command_id: w_upload_cid,
                authority_generation: auth,
                actor_ref: None,
                project_id: Some(PROJECT_A),
                aggregate_id: w_upload_cid.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: String::from("ImportAutomationData"),
                payload: serde_json::from_value(json!({
                    "source": {
                        "kind": "client_upload",
                        "byte_length": w_payload.len(),
                        "sha256": Sha256Digest::from_bytes(w_payload)
                    }
                }))
                .unwrap(),
            },
            2_001,
        )
        .unwrap();
    let w_submit_err = expect_remote_err(
        worker_a
            .upload_and_submit(
                &mut worker_upload_q,
                w_upload_cid,
                RequestId::from_u128(seq.next()),
                w_payload,
                2_002,
            )
            .await,
    );
    assert_eq!(w_submit_err.code, ErrorCode::CapabilityDenied);
    assert_eq!(
        w_submit_err.reason_code,
        Some(ReasonCode::OperationNotAuthorized)
    );
    assert!(matches!(
        worker_upload_q.get(w_upload_cid).unwrap().state,
        CorrelationState::Failed { .. }
    ));
    worker_a.reconnect().await.unwrap();

    for (label, client) in [("worker_a", &mut worker_a), ("probe", &mut probe)] {
        let upload_cmd = CommandId::from_u128(seq.next());
        let seg = ClientUploadSegment::from_bytes(upload_cmd, 0, 1, 0, b"id,v\n1,2\n").unwrap();
        client
            .connection_mut()
            .send_json_frame(&seg, "ClientUploadSegment")
            .await
            .unwrap();
        let err = expect_remote_err(
            client
                .connection_mut()
                .read_json_response::<QueryResponse>("IpcError")
                .await,
        );
        assert_eq!(
            err.code,
            ErrorCode::CapabilityDenied,
            "ClientUploadSegment refusé pour {label}"
        );
        assert_eq!(err.reason_code, Some(ReasonCode::OperationNotAuthorized));
        assert!(
            matches!(
                client
                    .connection_mut()
                    .read_json_response::<QueryResponse>("EOF")
                    .await,
                Err(ClientError::Disconnected { .. })
            ),
            "Connexion {label} doit être fermée après rejet ClientUploadSegment"
        );
    }

    drop((probe, harness, worker_b, worker_a, gui, tui, cli));
    handle.shutdown_graceful("m6_sec3 done").await.unwrap();
}

// ============================================================================
// 4. Isolation écriture ReadOnlyRecovery & recovery_scope_freezes
// ============================================================================
#[tokio::test]
async fn m6_audit_04_read_only_recovery_and_scope_freezes_write_isolation() {
    let data = local_test_dir("m6-sec4-dat").unwrap();
    let rdv = local_test_dir("m6-sec4-rdv").unwrap();
    let seq = IdSeq::new(0xA400_0001);
    let proj_a = ProjectId::from_u128(0xA401_0001);
    let proj_b = ProjectId::from_u128(0xA401_0002);

    let handle = boot_daemon(data.path(), rdv.path(), proj_a).await;
    let sock = handle.socket_path().to_path_buf();
    let mut cli = UnleashClient::connect(ClientConfig::new(sock, ClientKind::Cli, "m6-sec4"))
        .await
        .unwrap();
    let auth = cli.hello().authority_generation;

    let cmd_pre_proj = cmd_env(
        auth,
        &seq,
        Some(proj_a),
        proj_a.as_uuid(),
        Revision::INITIAL,
        "CreateProject",
        json!({ "name": "PreRestoreAudit", "weight": 1 }),
    );
    let pre_rcpt = cli.send_command(&cmd_pre_proj).await.unwrap();

    // Téléversement client_upload commité avant restauration (pour vérifier rejeu en ReadOnlyRecovery)
    let ro_csv = b"id,amount\n1,100\n";
    let ro_imp_cid = CommandId::from_u128(0xA401_9001);
    let ro_imp_env = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(seq.next()),
        command_id: ro_imp_cid,
        authority_generation: auth,
        actor_ref: None,
        project_id: Some(proj_a),
        aggregate_id: Uuid::from_u128(0xA401_9001),
        expected_revision: Revision::INITIAL,
        command_type: String::from("ImportAutomationData"),
        payload: match json!({
            "source": {
                "kind": "client_upload",
                "byte_length": ro_csv.len(),
                "sha256": Sha256Digest::from_bytes(ro_csv)
            }
        }) {
            Value::Object(m) => m,
            _ => Map::new(),
        },
    };
    let mut ro_q = CommandCorrelationQueue::in_memory();
    ro_q.enqueue(ro_imp_env.clone(), 1_000).unwrap();
    let (_, pre_imp_rcpt) = cli
        .upload_and_submit(
            &mut ro_q,
            ro_imp_cid,
            RequestId::from_u128(seq.next()),
            ro_csv,
            1_001,
        )
        .await
        .unwrap();

    // Sauvegarde -> Validation -> RestoreBackup (bascule ReadOnlyRecovery)
    let backup_id = BackupId::from_u128(0xA402_0001);
    cli.send_command(&cmd_env(
        auth,
        &seq,
        None,
        backup_id.as_uuid(),
        Revision::INITIAL,
        "RequestBackup",
        json!({}),
    ))
    .await
    .unwrap();
    let manifest_digest: Sha256Digest = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let res = cli
                .query(&qry_env(
                    &seq,
                    None,
                    "GetBackupManifest",
                    json!({ "backup_id": backup_id }),
                ))
                .await
                .unwrap();
            if res.result["state"] == "completed" {
                break res.result["manifest_digest"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap();
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .unwrap();

    let cmd_val = cmd_env(
        auth,
        &seq,
        None,
        backup_id.as_uuid(),
        Revision::INITIAL,
        "ValidateBackup",
        json!({ "backup_id": backup_id, "expected_manifest_digest": manifest_digest }),
    );
    let val_rcpt = cli.send_command(&cmd_val).await.unwrap();

    let cmd_restore = cmd_env(
        auth,
        &seq,
        None,
        backup_id.as_uuid(),
        Revision::INITIAL,
        "RestoreBackup",
        json!({
            "backup_id": backup_id,
            "expected_manifest_digest": manifest_digest,
            "confirm_exclusive_recovery": true,
            "reason": "audit isolation ecriture ReadOnlyRecovery"
        }),
    );
    let restore_rcpt = cli.send_command(&cmd_restore).await.unwrap();

    let status = cli
        .query(&qry_env(&seq, None, "GetDaemonStatus", json!({})))
        .await
        .unwrap();
    let mode: DaemonMode = serde_json::from_value(status.result["mode"].clone()).unwrap();
    assert_eq!(mode, DaemonMode::ReadOnlyRecovery);

    let db_path = data.path().join("unleash-authority.db");
    let before_principals = table_count_ro(&db_path, "principals");
    let before_obj_refs = table_count_ro(&db_path, "object_references");
    let before_events = table_count_ro(&db_path, "events");

    // Toute nouvelle mutation en ReadOnlyRecovery doit être refusée (`RecoveryInProgress`) sans écrire 1 seule ligne
    for (verb, pid, agg, rev, pl) in [
        (
            "CreateProject",
            Some(proj_b),
            proj_b.as_uuid(),
            Revision::INITIAL,
            json!({ "name": "BlockedRO", "weight": 1 }),
        ),
        (
            "BeginSecretImport",
            Some(proj_a),
            Uuid::from_u128(0xA403_0001),
            Revision::INITIAL,
            json!({ "namespace": "p", "purpose": "k", "target_kind": "provider_profile" }),
        ),
        (
            "RetireWorktree",
            Some(proj_a),
            Uuid::from_u128(0xA403_0002),
            Revision::new(1),
            json!({ "worktree_id": Uuid::from_u128(0xA403_0002).to_string(), "path": "/tmp/never", "reason": "ro" }),
        ),
        (
            "CreateWorkflowDraft",
            Some(proj_a),
            Uuid::from_u128(0xA403_0003),
            Revision::INITIAL,
            json!({ "source": { "kind": "text", "text": "{}" } }),
        ),
        (
            "CreateReportSnapshot",
            Some(proj_a),
            Uuid::from_u128(0xA403_0004),
            Revision::INITIAL,
            json!({ "subject": { "kind": "project", "id": proj_a }, "format": "json" }),
        ),
    ] {
        let err = expect_remote_err(
            cli.send_command(&cmd_env(auth, &seq, pid, agg, rev, verb, pl))
                .await,
        );
        assert_eq!(
            err.code,
            ErrorCode::ResourceBusy,
            "{verb} en ReadOnlyRecovery"
        );
        assert_eq!(
            err.reason_code,
            Some(ReasonCode::RecoveryInProgress),
            "{verb} en ReadOnlyRecovery"
        );
    }

    // Nouvel upload_and_submit refusé en ReadOnlyRecovery (`RecoveryInProgress`), zéro ligne créée
    let blocked_ro_cid = CommandId::from_u128(0xA403_9999);
    let mut blocked_ro_q = CommandCorrelationQueue::in_memory();
    blocked_ro_q
        .enqueue(
            CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(seq.next()),
                command_id: blocked_ro_cid,
                authority_generation: auth,
                actor_ref: None,
                project_id: Some(proj_a),
                aggregate_id: Uuid::from_u128(0xA403_9999),
                expected_revision: Revision::INITIAL,
                command_type: String::from("ImportAutomationData"),
                payload: match json!({
                    "source": {
                        "kind": "client_upload",
                        "byte_length": ro_csv.len(),
                        "sha256": Sha256Digest::from_bytes(ro_csv)
                    }
                }) {
                    Value::Object(m) => m,
                    _ => Map::new(),
                },
            },
            2_000,
        )
        .unwrap();
    let blocked_ro_err = expect_remote_err(
        cli.upload_and_submit(
            &mut blocked_ro_q,
            blocked_ro_cid,
            RequestId::from_u128(seq.next()),
            ro_csv,
            2_001,
        )
        .await,
    );
    assert_eq!(blocked_ro_err.code, ErrorCode::ResourceBusy);
    assert_eq!(
        blocked_ro_err.reason_code,
        Some(ReasonCode::RecoveryInProgress)
    );

    assert_eq!(table_count_ro(&db_path, "principals"), before_principals);
    assert_eq!(
        table_count_ro(&db_path, "object_references"),
        before_obj_refs
    );
    assert_eq!(table_count_ro(&db_path, "events"), before_events);

    // Rejeux vérifiés des commandes déjà committées restent propres en ReadOnlyRecovery (y compris upload_and_submit M2)
    let mut ro_replay_q = CommandCorrelationQueue::in_memory();
    let mut ro_imp_replay = ro_imp_env;
    ro_imp_replay.request_id = RequestId::from_u128(seq.next());
    ro_replay_q.enqueue(ro_imp_replay, 2_002).unwrap();
    let (_, ro_imp_rep_rcpt) = cli
        .upload_and_submit(
            &mut ro_replay_q,
            ro_imp_cid,
            RequestId::from_u128(seq.next()),
            ro_csv,
            2_003,
        )
        .await
        .unwrap();
    assert_eq!(ro_imp_rep_rcpt.receipt_id, pre_imp_rcpt.receipt_id);

    for (orig_cmd, expected_id) in [
        (&cmd_pre_proj, pre_rcpt.receipt_id),
        (&cmd_val, val_rcpt.receipt_id),
        (&cmd_restore, restore_rcpt.receipt_id),
    ] {
        let mut replay = orig_cmd.clone();
        replay.request_id = RequestId::from_u128(seq.next());
        let rep = cli.send_command(&replay).await.unwrap();
        assert_eq!(rep.receipt_id, expected_id);
    }
    assert_eq!(table_count_ro(&db_path, "events"), before_events);

    drop(cli);
    handle.shutdown_graceful("m6_sec4 ro").await.unwrap();

    // Vérifier aussi recovery_scope_freezes ciblant proj_a en mode Ready (proj_a bloqué, proj_b autorisé)
    let data2 = local_test_dir("m6-sec4b-dat").unwrap();
    let rdv2 = local_test_dir("m6-sec4b-rdv").unwrap();
    let data2_path = data2.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(store_config(&data2_path)).unwrap();
        store.initialize_daemon_principals().unwrap();
        let cap_hash = stage_cas_object(&store, b"{}", "application/json", "restore", "r-freeze");
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let ts = now.as_i64();
                for (pid, name) in [(proj_a, "FreezeA"), (proj_b, "UnfrozenB")] {
                    tx.execute(
                        "INSERT INTO projects(project_id,name,weight,state,revision,created_at_ms)
                         VALUES(?1,?2,1,'active',1,?3)",
                        params![pid.to_string(), name, ts],
                    )?;
                }
                let rid = Uuid::from_u128(0xA404_0001).to_string();
                tx.execute(
                    "INSERT INTO restore_imports(restore_id,command_receipt_id,backup_id,source_authority_generation,target_authority_generation,capsule_object_hash,coverage,state,frozen_scopes_json,revision)
                     VALUES(?1,'rcpt-frz','bkp-frz','gen-old','gen-new',?2,'partial','activated',?3,1)",
                    params![rid, cap_hash.as_prefixed_str(), json!([proj_a.to_string()]).to_string()],
                )?;
                tx.execute(
                    "INSERT INTO recovery_scope_freezes(scope_id,restore_id,reason,global_freeze,state,created_at_ms)
                     VALUES(?1,?2,'audit_freeze',0,'frozen',?3)",
                    params![proj_a.to_string(), rid, ts],
                )?;
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
    })
    .await
    .unwrap();

    let handle2 = boot_daemon(data2.path(), rdv2.path(), proj_a).await;
    let mut cli2 = UnleashClient::connect(ClientConfig::new(
        handle2.socket_path().to_path_buf(),
        ClientKind::Cli,
        "m6-sec4b",
    ))
    .await
    .unwrap();
    let auth2 = cli2.hello().authority_generation;

    let frozen_err = expect_remote_err(
        cli2.send_command(&cmd_env(
            auth2,
            &seq,
            Some(proj_a),
            Uuid::from_u128(0xA405_0001),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({ "subject": { "kind": "project", "id": proj_a }, "format": "json" }),
        ))
        .await,
    );
    assert_eq!(frozen_err.code, ErrorCode::ResourceBusy);
    assert_eq!(frozen_err.reason_code, Some(ReasonCode::RecoveryInProgress));

    let unfrozen_ok = cli2
        .send_command(&cmd_env(
            auth2,
            &seq,
            Some(proj_b),
            Uuid::from_u128(0xA405_0002),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({ "subject": { "kind": "project", "id": proj_b }, "format": "json" }),
        ))
        .await
        .unwrap();
    assert_eq!(unfrozen_ok.state, ReceiptState::Completed);

    drop(cli2);
    handle2
        .shutdown_graceful("m6_sec4 freeze done")
        .await
        .unwrap();
}

// ============================================================================
// 5. Confinement fichiers & anti-traversée (ProjectFile & RestoreBackup)
// ============================================================================
#[tokio::test]
async fn m6_audit_05_file_confinement_and_anti_traversal() {
    let data = local_test_dir("m6-sec5-dat").unwrap();
    let rdv = local_test_dir("m6-sec5-rdv").unwrap();
    let fs_root = local_test_dir("m6-sec5-fs").unwrap();
    let seq = IdSeq::new(0xA500_0001);
    let proj_a = ProjectId::from_u128(0xA501_0001);

    // Racine projet légitime imbriquée sous un parent `.claude/worktrees/proj-demo` !
    let proj_dir = fs_root
        .path()
        .join(".claude")
        .join("worktrees")
        .join("proj-demo");
    std::fs::create_dir_all(proj_dir.join("data")).unwrap();
    std::fs::create_dir_all(proj_dir.join(".claude")).unwrap();
    let outside_csv = fs_root.path().join("outside-secret.csv");
    let outside_manifest = fs_root.path().join("outside-manifest.json");
    std::fs::write(&outside_csv, b"id,secret\n1,outside\n").unwrap();
    std::fs::write(&outside_manifest, b"{\"backup_id\":\"outside\"}").unwrap();
    std::fs::write(proj_dir.join("data/valid.csv"), b"id,amount\n1,42\n").unwrap();
    std::fs::write(proj_dir.join(".env"), b"API_KEY=canary\n").unwrap();
    std::fs::write(proj_dir.join(".env.local"), b"SECRET=canary\n").unwrap();
    std::fs::write(
        proj_dir.join(".claude/secret.csv"),
        b"id,secret\n1,claude\n",
    )
    .unwrap();
    symlink(&outside_csv, proj_dir.join("data/escape.csv")).unwrap();

    let proj_root_str = proj_dir.canonicalize().unwrap().display().to_string();
    let data_path = data.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(store_config(&data_path)).unwrap();
        store.initialize_daemon_principals().unwrap();
        let actor = format!("uid:{}", effective_uid());
        store.register_principal(&actor, "user", &actor).unwrap();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                tx.execute(
                    "INSERT INTO projects(project_id,name,weight,state,primary_root_path,revision,created_at_ms)
                     VALUES(?1,'ConfinementProj',1,'active',?2,1,?3)",
                    params![proj_a.to_string(), proj_root_str, now.as_i64()],
                )?;
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
    })
    .await
    .unwrap();

    let handle = boot_daemon(data.path(), rdv.path(), proj_a).await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "m6-sec5",
    ))
    .await
    .unwrap();
    let auth = cli.hello().authority_generation;

    // Chemins illégaux / évasion refusés
    for bad_path in [
        "../outside-secret.csv",
        "../../../outside-secret.csv",
        "/etc/passwd",
        "data/escape.csv",
        ".env",
        ".env.local",
        ".claude/secret.csv",
    ] {
        let err = expect_remote_err(
            cli.send_command(&cmd_env(
                auth,
                &seq,
                Some(proj_a),
                Uuid::from_u128(seq.next()),
                Revision::INITIAL,
                "ImportAutomationData",
                json!({ "source": { "kind": "project_file", "path": bad_path } }),
            ))
            .await,
        );
        assert_eq!(
            err.code,
            ErrorCode::InvalidArgument,
            "ProjectFile('{bad_path}') doit être rejeté"
        );
    }

    // Projet valide même avec parent `.claude/worktrees/` accepté
    let valid_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj_a),
            Uuid::from_u128(0xA502_0001),
            Revision::INITIAL,
            "ImportAutomationData",
            json!({ "source": { "kind": "project_file", "path": "data/valid.csv" } }),
        ))
        .await
        .unwrap();
    assert_eq!(valid_rcpt.state, ReceiptState::Completed);

    // Confinement RestoreBackup & ValidateBackup : rejet traversée + non-oracle FS hors backups_dir
    let bkp_id = BackupId::from_u128(0xA503_0001);
    let err_trav = expect_remote_err(
        cli.send_command(&cmd_env(
            auth,
            &seq,
            None,
            bkp_id.as_uuid(),
            Revision::INITIAL,
            "RestoreBackup",
            json!({
                "backup_id": bkp_id,
                "confirm_exclusive_recovery": true,
                "manifest_path": "../../etc/passwd"
            }),
        ))
        .await,
    );
    assert_eq!(err_trav.code, ErrorCode::InvalidArgument);

    let err_existing_out = expect_remote_err(
        cli.send_command(&cmd_env(
            auth,
            &seq,
            None,
            bkp_id.as_uuid(),
            Revision::INITIAL,
            "RestoreBackup",
            json!({
                "backup_id": bkp_id,
                "confirm_exclusive_recovery": true,
                "manifest_path": outside_manifest.display().to_string()
            }),
        ))
        .await,
    );
    let err_missing_out = expect_remote_err(
        cli.send_command(&cmd_env(
            auth,
            &seq,
            None,
            bkp_id.as_uuid(),
            Revision::INITIAL,
            "RestoreBackup",
            json!({
                "backup_id": bkp_id,
                "confirm_exclusive_recovery": true,
                "manifest_path": "/tmp/definitely-absent-ovpt-audit-m6/manifest.json"
            }),
        ))
        .await,
    );
    assert_eq!(err_existing_out.code, ErrorCode::ScopeDenied);
    assert_eq!(err_existing_out.reason_code, Some(ReasonCode::AccessDenied));
    assert_eq!(err_existing_out.code, err_missing_out.code);
    assert_eq!(err_existing_out.reason_code, err_missing_out.reason_code);
    assert_eq!(
        err_existing_out.message, err_missing_out.message,
        "RestoreBackup manifest_path ne doit produire aucun oracle d'existence FS"
    );

    drop(cli);
    handle.shutdown_graceful("m6_sec5 done").await.unwrap();
}

// ============================================================================
// 6. Isolation OS stricte & AI-Guard fail-closed
// ============================================================================
#[tokio::test]
async fn m6_audit_06_strict_os_isolation_and_ai_guard_fail_closed() {
    let dir = local_test_dir("m6-sec6-iso").unwrap();
    let work_dir = dir.path().join("worktree");
    let data_dir = dir.path().join("data");
    let sock_dir = dir.path().join("rdv");
    let prof_dir = dir.path().join("prof");
    let keychain_file = dir.path().join("keychains/login.keychain-db");
    let cred_dir = dir.path().join("creds/.ssh");
    let claude_dir = dir.path().join(".claude");
    std::fs::create_dir_all(&work_dir).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&sock_dir).unwrap();
    std::fs::create_dir_all(&prof_dir).unwrap();
    std::fs::create_dir_all(keychain_file.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&cred_dir).unwrap();
    std::fs::create_dir_all(&claude_dir).unwrap();
    std::fs::set_permissions(&sock_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&prof_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

    // 6a. Vérifier tous les profils StrictIsolationSpec (`WorkspaceCommand`, `LocalManagedService`, `BrowserEngine`)
    for kind in [
        IsolationProfileKind::WorkspaceCommand,
        IsolationProfileKind::LocalManagedService,
        IsolationProfileKind::BrowserEngine,
    ] {
        let spec = StrictIsolationSpec {
            profile_kind: kind,
            assigned_write_roots: vec![work_dir.clone()],
            data_root: data_dir.clone(),
            socket_dir: sock_dir.clone(),
            keychain_paths: vec![keychain_file.clone()],
            declared_credential_paths: vec![cred_dir.clone()],
            egress_proxy_addr: None,
            extra_loopback_control_ports: if kind == IsolationProfileKind::BrowserEngine {
                vec![9222]
            } else {
                vec![]
            },
            profile_output_dir: prof_dir.clone(),
        };

        let sb = build_macos_seatbelt_profile(&spec).unwrap();
        let sbpl = render_macos_seatbelt_profile(&spec).unwrap();
        assert_eq!(sb.sbpl, sbpl);
        assert!(sbpl.contains("(deny file-write* (subpath \"/\"))"));
        assert!(sbpl.contains("(deny network*)"));
        assert!(sbpl.contains("[cC][lL][aA][uU][dD][eE]"));
        assert!(sbpl.contains(&data_dir.canonicalize().unwrap().display().to_string()));
        assert!(sbpl.contains(&sock_dir.canonicalize().unwrap().display().to_string()));
        assert!(
            !sbpl.contains("(allow network-outbound)"),
            "network-outbound doit être refusé par défaut (profile={kind:?})"
        );
        if kind != IsolationProfileKind::BrowserEngine {
            assert!(!sbpl.contains("9222"));
        }

        let clean_env = BTreeMap::from([(String::from("LANG"), String::from("C.UTF-8"))]);
        let bwrap = build_linux_bwrap_plan_for_arch(
            "/bin/true",
            &[],
            &clean_env,
            &spec,
            LinuxSeccompArch::for_host(),
        )
        .unwrap();
        assert!(bwrap.bwrap_args.iter().any(|a| a == "--unshare-all"));
        assert!(bwrap.bwrap_args.iter().any(|a| a == "--unshare-net"));
        assert!(bwrap.bwrap_args.iter().any(|a| a == "--clearenv"));
        assert!(bwrap.egress_bridge.is_none());
        assert!(bwrap.seccomp_filter.blocked_syscalls.contains(&"ptrace"));
        assert!(bwrap.seccomp_filter.blocked_syscalls.contains(&"mount"));
        assert!(
            bwrap
                .bwrap_args
                .iter()
                .any(|a| a.contains(".claude") || a.contains(&data_dir.display().to_string()))
        );
    }

    // 6b. Prévol absent -> StrictIsolationError::StrictIsolationUnavailable (jamais de faux positif ni repli)
    let missing_preflight = OsIsolationPreflight::with_paths(
        dir.path().join("missing/sandbox-exec"),
        dir.path().join("missing/bwrap"),
    );
    let probe_err = probe_host_isolation_with(&missing_preflight).unwrap_err();
    assert!(matches!(
        probe_err,
        StrictIsolationError::StrictIsolationUnavailable {
            backend_missing: true,
            ..
        }
    ));

    // 6c. ProcessHostServer::start en mode StrictServiceV1 sans backend -> fail-closed sans repli Standard
    let host_rt_raw = dir.path().join("host-rt");
    std::fs::create_dir_all(&host_rt_raw).unwrap();
    std::fs::set_permissions(&host_rt_raw, std::fs::Permissions::from_mode(0o700)).unwrap();
    let host_rt = host_rt_raw.canonicalize().unwrap();
    let ctrl_secret_path = host_rt.join(CONTROL_SECRET_FILENAME);
    let ctrl_secret = HostControlSecret::generate().unwrap();
    store_control_secret(&ctrl_secret_path, &ctrl_secret).unwrap();

    let service_cwd_raw = dir.path().join("service-cwd");
    std::fs::create_dir_all(&service_cwd_raw).unwrap();
    std::fs::set_permissions(&service_cwd_raw, std::fs::Permissions::from_mode(0o700)).unwrap();
    let service_cwd = service_cwd_raw.canonicalize().unwrap();

    let child_tmp = service_cwd.join("child-tmp");
    std::fs::create_dir_all(&child_tmp).unwrap();
    std::fs::set_permissions(&child_tmp, std::fs::Permissions::from_mode(0o700)).unwrap();
    let explicit_env = BTreeMap::from([(String::from("LANG"), String::from("C.UTF-8"))]);
    let eff_env = explicit_environment_v1(&explicit_env, &child_tmp).unwrap();
    let eff_digest = effective_environment_digest_v1(&eff_env).unwrap();
    let canon_program = std::path::Path::new("/usr/bin/true")
        .canonicalize()
        .or_else(|_| std::path::Path::new("/bin/true").canonicalize())
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let strict_bootstrap = HostBootstrapSpec {
        protocol_version: FencingGate::PROTOCOL_VERSION,
        environment_mode: EnvironmentMode::StrictServiceV1,
        expected_effective_environment_digest: eff_digest,
        allocation_context_digest: Sha256Digest::from_bytes(b"alloc-m6-sec6"),
        runtime_dir: host_rt.clone(),
        host_id: HostId::from_u128(0xA601_0001),
        process_id: ProcessId::from_u128(0xA601_0002),
        terminal_id: None,
        process_run_uuid: ProcessRunUuid::from_u128(0xA601_0003),
        authority_generation: AuthorityGeneration::from_u128(0xA601_0004),
        daemon_epoch: DaemonEpoch::INITIAL,
        resource_fence: Fence::new(1),
        action_id: ActionId::from_u128(0xA601_0005),
        mission_id: None,
        owner_agent_id: None,
        worktree_id: None,
        cwd: service_cwd.clone(),
        program: canon_program,
        arguments: vec![],
        explicit_env,
        resource_kind: ResourceKind::Service,
        isolation_mode: HostIsolationMode::Strict,
        strict_spec: Some(StrictIsolationSpec {
            profile_kind: IsolationProfileKind::LocalManagedService,
            assigned_write_roots: vec![service_cwd, child_tmp],
            data_root: data_dir.canonicalize().unwrap(),
            socket_dir: sock_dir.canonicalize().unwrap(),
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: None,
            extra_loopback_control_ports: vec![],
            profile_output_dir: host_rt.clone(),
        }),
        isolation_profile_kind: Some(IsolationProfileKind::LocalManagedService),
        control_secret_path: ctrl_secret_path,
        canaries_secret_path: None,
        max_segment_bytes: 4096,
        max_total_log_bytes: 16384,
        max_volatile_bytes: 4096,
    };
    let missing_host_probe = OsIsolationBackendProbe::with_paths(
        dir.path().join("missing/sandbox-exec"),
        dir.path().join("missing/bwrap"),
    );
    let Err(host_err) = ProcessHostServer::start(
        &strict_bootstrap,
        &missing_host_probe,
        Box::new(OsProcessInspector),
        None,
    ) else {
        panic!("ProcessHostServer StrictServiceV1 doit refuser en fail-closed");
    };
    assert!(
        matches!(
            host_err,
            ProcessHostError::IsolationBackendMissing { .. }
                | ProcessHostError::IsolationObligationUnenforceable { .. }
        ),
        "Attendu IsolationBackendMissing ou IsolationObligationUnenforceable, reçu {host_err:?}"
    );

    // 6d. ActionBroker strict isolation & AI-Guard fail-closed (GuardRequired + NoneAccepted / Deny / Unavailable / Timeout)
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(606));
    let iso_probe = Arc::new(TestIsolationProbe::standard_available());
    let spy = Arc::new(BrokerExecutionSpy::new());
    let keyring = Arc::new(LocalSecureKeyring::new());
    let secret_ref = SecretRef::new("os-secret:m6-audit/token").unwrap();
    keyring
        .store(
            &secret_ref,
            SecretString::from("canary-sec6-tok".to_owned()),
        )
        .unwrap();
    let secret_spy = Arc::new(SecretResolutionSpy::new(Arc::new(
        PlatformKeyringSecretStore::new(keyring),
    )));
    let fence = LineageFence::new(
        AuthorityGeneration::from_u128(6),
        DaemonEpoch::INITIAL,
        Fence::new(1),
    );
    let broker = ActionBroker::new_for_test_memory(
        clock.clone(),
        clock.clone(),
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        ids.clone(),
        iso_probe.clone(),
        spy.clone(),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        BrokerConfig::for_test(fence),
    );

    let proj_id = ProjectId::from_u128(0xA602_0001);
    let strict_auth = compute_effective_authority(
        Some(proj_id),
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: String::from("strict_audit"),
            allowed_effects: Some(BTreeSet::from([EffectsClass::ProcessExec])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([String::from("process.spawn")])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![work_dir.clone()]),
            allowed_network_hosts: Some(BTreeSet::new()),
            allowed_secret_refs: Some(BTreeSet::from([secret_ref.as_opaque_str().to_owned()])),
            model_policy: ModelPolicy::Forbidden,
            data_locality: DataLocality::LocalOnly,
            isolation_mode: BrokerIsolationMode::Strict,
            require_action_isolation: true,
            max_scope_kind: ScopeKind::Project,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    );

    let make_intent = |path: &Path| {
        let payload = json!({ "verb": "process.spawn", "path": path.display().to_string() });
        ActionIntent {
            action_id: ids.new_action_id(),
            subject: ActionSubject::new_control_plane(
                ActorId::new("uid:501").unwrap(),
                String::from("cmd:m6-sec6"),
            )
            .unwrap(),
            project_id: Some(proj_id),
            verb: String::from("process.spawn"),
            resource_refs: vec![NormalizedResourceRef::Path(path.to_path_buf())],
            payload_digest: ActionIntent::compute_payload_digest(&payload).unwrap(),
            reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
            effects_class: EffectsClass::ProcessExec,
            scope_revision: Revision::new(1),
            policy_revision: Revision::INITIAL,
            lineage_fence: fence,
            action_deadline: TimestampMs::new(1_767_225_660_000),
            isolation_requirements: IsolationRequirements::from_authority(&strict_auth),
            secret_refs: vec![secret_ref.clone()],
            provenance: ActionProvenance::EngineInternal,
        }
    };

    let target_file = work_dir.join("run.sh");
    std::fs::write(&target_file, b"#!/bin/true\n").unwrap();

    iso_probe.set_missing_backend("linux-bubblewrap", "installer bwrap");
    let err_missing = broker
        .authorize_action(make_intent(&target_file), &strict_auth)
        .await
        .unwrap_err()
        .to_ipc_error(None);
    assert_eq!(err_missing.code, ErrorCode::IsolationUnavailable);
    assert_eq!(
        err_missing.reason_code,
        Some(ReasonCode::IsolationBackendMissing)
    );

    iso_probe.set_unenforceable("linux-bubblewrap", "user namespaces desactives");
    let err_unenf = broker
        .authorize_action(make_intent(&target_file), &strict_auth)
        .await
        .unwrap_err()
        .to_ipc_error(None);
    assert_eq!(err_unenf.code, ErrorCode::IsolationUnavailable);
    assert_eq!(
        err_unenf.reason_code,
        Some(ReasonCode::IsolationObligationUnenforceable)
    );

    // AI-Guard GuardRequired fail-closed : NoneAccepted avec contrainte, Deny, Unavailable, Timeout
    iso_probe.set_available("linux-bubblewrap");
    let admin_id = CallerIdentity::admin(ActorId::new("uid:501").unwrap());
    let guard_double = Arc::new(DeterministicGuardDouble::with_profile(
        clock,
        GuardMappingProfile::NoneAccepted,
    ));
    broker
        .configure_guard(
            &admin_id,
            ConfigureGuardCommand {
                endpoint: Some(String::from("unix:///tmp/audit-guard.sock")),
                guard_mode: Some(GuardMode::GuardRequired),
                ..ConfigureGuardCommand::default()
            },
            Some(guard_double.clone()),
        )
        .await
        .unwrap();

    guard_double.push_outcome(ScriptedGuardOutcome::Allow {
        expiry_offset_ms: Some(60_000),
        constraints: vec![GuardConstraint {
            constraint_id: String::from("c-egress"),
            kind: String::from("egress_loopback_only"),
            parameters: BTreeMap::new(),
            contradiction_group: None,
            continuous: true,
        }],
    });
    let err_none_acc = broker
        .authorize_action(make_intent(&target_file), &strict_auth)
        .await
        .unwrap_err()
        .to_ipc_error(None);
    assert_eq!(
        err_none_acc.reason_code,
        Some(ReasonCode::GuardObligationUnsatisfied)
    );

    for outcome in [
        ScriptedGuardOutcome::Deny {
            reason_code: String::from("POLICY_DENY"),
            detail: String::from("blocked"),
        },
        ScriptedGuardOutcome::Unavailable {
            reason: String::from("guard down"),
        },
        ScriptedGuardOutcome::TimeoutError,
    ] {
        guard_double.push_outcome(outcome);
        let outcome_res = broker
            .authorize_action(make_intent(&target_file), &strict_auth)
            .await;
        assert!(
            outcome_res.is_err(),
            "GuardRequired doit refuser en fail-closed si AI-Guard refuse/échoue: {outcome_res:?}"
        );
        assert!(
            !matches!(outcome_res, Ok(AuthorizationOutcome::Authorized(_))),
            "Jamais d'autorisation sans décision Guard valide"
        );
    }

    spy.assert_zero_dispatches();
    secret_spy.assert_zero_secret_resolutions();

    // 6e. IPC réel ConfigureGuard + ReadGuardHealth (aucun endpoint clair sur ReadGuardHealth)
    let daemon = boot_daemon(&data_dir, &sock_dir, proj_id).await;
    let mut ipc = UnleashClient::connect(ClientConfig::new(
        daemon.socket_path().to_path_buf(),
        ClientKind::Cli,
        "m6-sec6-ipc",
    ))
    .await
    .unwrap();
    let d_auth = ipc.hello().authority_generation;
    let seq = IdSeq::new(0xA610_0001);
    ipc.send_command(&cmd_env(
        d_auth,
        &seq,
        None,
        d_auth.as_uuid(),
        Revision::INITIAL,
        "ConfigureGuard",
        json!({
            "config": {
                "config_id": "default",
                "guard_mode": "broker_only",
                "endpoint": null,
                "transport": "none",
                "secret_ref_id": null,
                "evaluate_timeout_ms": 2000,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 300,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "none_accepted",
                "reason": "audit guard configuration"
            }
        }),
    ))
    .await
    .unwrap();
    let health = ipc
        .query(&qry_env(&seq, None, "ReadGuardHealth", json!({})))
        .await
        .unwrap();
    assert_eq!(health.result["guard_mode"], "broker_only");
    assert_eq!(health.result["guard_mapping_profile"], "none_accepted");
    assert!(health.result.get("endpoint").is_none());

    drop(ipc);
    daemon.shutdown_graceful("m6_sec6 done").await.unwrap();
}
