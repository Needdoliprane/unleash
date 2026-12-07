// SPDX-License-Identifier: Apache-2.0
//! Qualification V1 F007 (`REQ-SKILL-004`, `REQ-SKILL-007`, `REQ-ROLE-001`, `REQ-ROLE-005`) :
//! - T-F007-004 : rédaction déléguée à N et refus d'auto-escalade / auto-grant à la publication
//!   et au binding sur plafond de slot.
//! - T-F007-007 : course concurrente entre `PublishSkillVersion`, `BindRole` et activation de nœud
//!   (`step_instances`), préservant un manifeste append-only et un binding figé.
//! - T-F007-011 : résolution de collisions de noms entre namespaces (`repository > project > global`),
//!   ambiguïté au même rang, et identités distinctes Rôle / Skill / Agent.
//! - T-F007-015 : installation v2 (skill, rôle, évaluateur/catalogue) pendant rôle v1 actif,
//!   crash & reprise conservant l'épinglage v1, blocage explicite sans repli `v2`/`latest` si
//!   l'ancien évaluateur est retiré, puis succès dès restauration.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::similar_names,
    reason = "Suite d'intégration réelle sur socket Unix, SQLite WAL et CAS"
)]

#[allow(
    dead_code,
    reason = "Les suites qui partagent cette fixture en utilisent des parties différentes"
)]
#[expect(
    clippy::unwrap_used,
    reason = "Les helpers Store partagés vérifient leurs données de fixture"
)]
#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod workflow_run;

use std::collections::{BTreeSet, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::params;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::worker_launch::{WorkerLaunchError, evaluate_pinned_invocation_output};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, Capability, DaemonConfig, DaemonHandle,
    DaemonStartOutcome, ExecutionVersionsAvailability, PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActorId, AgentId, AgentLevel, AuthorityGeneration, CommandId, DiscoveryReceiptId, InvocationId,
    ProjectId, RequestId, Revision, RunId, Sha256Digest,
};
use unleash_harness::contract::SchemaVerdict;
use unleash_platform::{PeerCredentials, effective_uid};
use unleash_protocol::dto::{
    PublishedVersionState, RegistrySearchResponse, RegistryVersionProjection,
    RoleBindingProjection, ScopeKind,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, HelloRequest, IpcError,
    ProtocolVersion, QueryEnvelope, ReasonCode, ReceiptState, canonical_sha256,
    canonicalize_to_vec,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, InitialContextPlan, PrepareObjectRequest,
    PreparedTaskAssignment, ProviderProfileConfiguration, ProviderProfilePreparation,
    PublishObjectReferenceRequest, StoreConfig, StoreError, UnleashStore, WorkerProcessObservation,
    WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;
use workflow_run::RUN;

const LEADER_N2: AgentId = AgentId::from_u128(0xF007_0002);
const WRITER_N: AgentId = AgentId::from_u128(0xF007_0003);

struct F007AuthVerifier {
    allowed_project: ProjectId,
}

impl AuthVerifierPort for F007AuthVerifier {
    fn authenticate_peer(
        &self,
        peer: PeerCredentials,
        hello: &HelloRequest,
    ) -> Result<AuthenticatedSession, IpcError> {
        if hello.client_kind == ClientKind::Worker {
            let mut caps = HashSet::new();
            caps.insert(Capability::QueryDaemonDiagnostic);
            caps.insert(Capability::WorkerReport);
            let actor = format!("worker:agent:{WRITER_N}");
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: ClientKind::Worker,
                actor_id: ActorId::new(&actor).unwrap(),
                actor_ref: actor,
                capabilities: caps,
                allowed_projects: None,
            });
        }
        let mut session = PeerUidAuthVerifier.authenticate_peer(peer, hello)?;
        match hello.client_version.as_str() {
            "leader-n2" => {
                session.actor_ref = format!("agent:{LEADER_N2}");
                session.actor_id = ActorId::new(&session.actor_ref).unwrap();
            }
            "writer-n" => {
                session.actor_ref = format!("agent:{WRITER_N}");
                session.actor_id = ActorId::new(&session.actor_ref).unwrap();
            }
            "scope-a" => {
                session.allowed_projects = Some([self.allowed_project].into_iter().collect());
            }
            _ => {}
        }
        Ok(session)
    }
}

struct F007Bench {
    data: TempDir,
    rdv: TempDir,
    handle: Option<DaemonHandle>,
    socket: PathBuf,
    auth: AuthorityGeneration,
    seq: Arc<AtomicU64>,
    allowed_project: ProjectId,
}

impl F007Bench {
    fn prepare_dirs(prefix: &str) -> (TempDir, TempDir) {
        let data = local_test_dir(&format!("{prefix}-dat")).unwrap();
        let rdv = local_test_dir(&format!("{prefix}-rdv")).unwrap();
        std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        (data, rdv)
    }

    async fn start_with_versions(
        data: TempDir,
        rdv: TempDir,
        allowed_project: ProjectId,
        supported_execution_versions: ExecutionVersionsAvailability,
    ) -> Self {
        let cfg = DaemonConfig {
            data_root: Some(data.path().to_path_buf()),
            rendezvous_dir: Some(rdv.path().to_path_buf()),
            auth_verifier: Arc::new(F007AuthVerifier { allowed_project }),
            supported_execution_versions,
            ..DaemonConfig::default()
        };
        let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
            panic!("daemon attendu démarré");
        };
        let socket = handle.socket_path().to_path_buf();
        let probe = UnleashClient::connect(ClientConfig::new(
            socket.clone(),
            ClientKind::Cli,
            "bootstrap",
        ))
        .await
        .unwrap();
        let auth = probe.hello().authority_generation;
        drop(probe);
        Self {
            data,
            rdv,
            handle: Some(handle),
            socket,
            auth,
            seq: Arc::new(AtomicU64::new(30_000)),
            allowed_project,
        }
    }

    async fn restart_with_versions(
        mut self,
        supported_execution_versions: ExecutionVersionsAvailability,
    ) -> Self {
        if let Some(h) = self.handle.take() {
            h.shutdown_graceful("restart f007 bench").await.unwrap();
        }
        let mut restarted = Self::start_with_versions(
            self.data,
            self.rdv,
            self.allowed_project,
            supported_execution_versions,
        )
        .await;
        restarted.seq = self.seq;
        restarted
    }

    async fn connect(&self, kind: ClientKind, version: &str) -> UnleashClient {
        UnleashClient::connect(ClientConfig::new(self.socket.clone(), kind, version))
            .await
            .unwrap()
    }

    fn next_id(&self) -> u128 {
        u128::from(self.seq.fetch_add(1, Ordering::Relaxed))
    }

    fn cmd(
        &self,
        command_type: &str,
        project_id: Option<ProjectId>,
        aggregate_id: Uuid,
        expected_revision: u64,
        payload: Value,
    ) -> CommandEnvelope {
        let cid = self.next_id();
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(self.next_id()),
            command_id: CommandId::from_u128(cid),
            authority_generation: self.auth,
            actor_ref: None,
            project_id,
            aggregate_id,
            expected_revision: Revision::new(expected_revision),
            command_type: command_type.to_owned(),
            payload: serde_json::from_value(payload).unwrap(),
        }
    }

    fn query(
        &self,
        query_type: &str,
        project_id: Option<ProjectId>,
        payload: Value,
    ) -> QueryEnvelope {
        QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(self.next_id()),
            project_id,
            query_type: query_type.to_owned(),
            payload: serde_json::from_value(payload).unwrap(),
        }
    }

    async fn stop_returning_dirs(mut self) -> (TempDir, TempDir, Arc<AtomicU64>) {
        if let Some(h) = self.handle.take() {
            h.shutdown_graceful("stop f007 bench").await.unwrap();
        }
        (self.data, self.rdv, self.seq)
    }

    async fn shutdown(mut self) {
        if let Some(h) = self.handle.take() {
            h.shutdown_graceful("test f007 terminé").await.unwrap();
        }
        drop((self.data, self.rdv));
    }
}

fn expect_ipc_error(
    res: Result<CommandReceipt, ClientError>,
    expected_code: ErrorCode,
) -> IpcError {
    match res {
        Err(ClientError::Remote(ipc)) => {
            assert_eq!(
                ipc.code, expected_code,
                "code IPC attendu {expected_code:?}, reçu {ipc:?}"
            );
            ipc
        }
        other => panic!("erreur IPC {expected_code:?} attendue, reçu {other:?}"),
    }
}

fn deterministic_version_uuid(registry_version_id: &str) -> Uuid {
    let digest = Sha256Digest::from_bytes(registry_version_id.as_bytes());
    let mut bytes = [0_u8; 16];
    for (dst, src) in bytes.iter_mut().zip(digest.as_raw_bytes().iter()) {
        *dst = *src;
    }
    Uuid::from_bytes(bytes)
}

async fn run_discovery_create_receipt(
    cli: &mut UnleashClient,
    bench: &F007Bench,
    proj: ProjectId,
    label: &str,
) -> DiscoveryReceiptId {
    let intent_id = Uuid::new_v4();
    let r_int = cli
        .send_command(&bench.cmd(
            "DeclareWorkIntent",
            Some(proj),
            intent_id,
            0,
            json!({
                "category": "technical_resource",
                "objective": label,
                "mission_id": null,
                "constraints": [],
                "deadline_at": null
            }),
        ))
        .await
        .unwrap();
    let q_id = Uuid::new_v4();
    let r_q = cli
        .send_command(&bench.cmd(
            "DiscoverResources",
            Some(proj),
            q_id,
            0,
            json!({
                "intent_id": r_int.aggregate_id,
                "intent_revision": r_int.new_revision,
                "resource_kinds": ["technical_resource"],
                "query": label,
                "scope": {
                    "project_id": proj,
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
        .query(&bench.query(
            "GetCommandReceipt",
            Some(proj),
            json!({
                "command_id": r_q.command_id,
                "result_ref": format!("discovery-query:{q_id}")
            }),
        ))
        .await
        .unwrap()
        .result;
    let cat_rev = page
        .get("catalog_revision")
        .and_then(Value::as_u64)
        .unwrap();
    let r_dec = cli
        .send_command(&bench.cmd(
            "RecordDiscoveryDecision",
            Some(proj),
            Uuid::new_v4(),
            0,
            json!({
                "intent_id": r_int.aggregate_id,
                "intent_revision": r_int.new_revision,
                "query_ids": [q_id],
                "purpose": "pre_creation",
                "decision": "create",
                "strategy": "new",
                "candidate_ids": [],
                "justification": label,
                "target_resource_id": null,
                "target_version_ref": null,
                "supersedes_receipt_id": null,
                "creation_use_id": null,
                "expected_catalog_revision": cat_rev
            }),
        ))
        .await
        .unwrap();
    r_dec.result_ref.unwrap().parse().unwrap()
}

async fn publish_studio_entry(
    client: &mut UnleashClient,
    bench: &F007Bench,
    (kind, logical_id): (&str, &str),
    (scope_kind, scope_owner_key, explicit_proj): (&str, Option<&str>, Option<ProjectId>),
    bundle_doc: &Value,
    disc_id: DiscoveryReceiptId,
) -> RegistryVersionProjection {
    let draft_id = Uuid::new_v4();
    let (create_cmd, save_cmd, val_cmd, pub_cmd, get_cmd, id_field) = match kind {
        "skill" => (
            "CreateSkillDraft",
            "SaveSkillDraft",
            "ValidateSkill",
            "PublishSkillVersion",
            "GetSkillVersion",
            "skill_id",
        ),
        "role" => (
            "CreateRoleDraft",
            "SaveRoleDraft",
            "ValidateRole",
            "PublishRoleVersion",
            "GetRoleVersion",
            "role_id",
        ),
        other => panic!("kind studio inconnu : {other}"),
    };
    let mut create_payload = Map::new();
    create_payload.insert(id_field.to_owned(), json!(logical_id));
    create_payload.insert(String::from("scope_kind"), json!(scope_kind));
    if let Some(owner) = scope_owner_key {
        create_payload.insert(String::from("scope_owner_key"), json!(owner));
    }
    create_payload.insert(String::from("content"), json!("init"));
    create_payload.insert(String::from("discovery_receipt_id"), json!(disc_id));
    let r_c = client
        .send_command(&bench.cmd(
            create_cmd,
            explicit_proj,
            draft_id,
            0,
            Value::Object(create_payload),
        ))
        .await
        .unwrap();
    let r_s = client
        .send_command(&bench.cmd(
            save_cmd,
            explicit_proj,
            draft_id,
            r_c.new_revision.as_u64(),
            json!({
                id_field: logical_id,
                "content": bundle_doc.to_string(),
                "reason": "publication test F007"
            }),
        ))
        .await
        .unwrap();
    let r_v = client
        .send_command(&bench.cmd(
            val_cmd,
            explicit_proj,
            draft_id,
            r_s.new_revision.as_u64(),
            json!({"draft_id": draft_id.to_string()}),
        ))
        .await
        .unwrap();
    let eval_id = r_v
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap();
    let r_p = client
        .send_command(&bench.cmd(
            pub_cmd,
            explicit_proj,
            draft_id,
            r_s.new_revision.as_u64(),
            json!({
                "draft_id": draft_id.to_string(),
                "evaluation_report_id": eval_id,
                "discovery_receipt_id": disc_id,
                "reason": format!("publication {logical_id} ({scope_kind})")
            }),
        ))
        .await
        .unwrap();
    serde_json::from_value(
        client
            .query(&bench.query(
                get_cmd,
                explicit_proj,
                json!({"registry_version_id": r_p.aggregate_id}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap()
}

// ============================================================================
// T-F007-004 / REQ-SKILL-004
// ============================================================================

#[tokio::test]
async fn t_f007_004_delegated_writer_authoring_vs_prohibited_self_grant_escalation() {
    let (data, rdv) = F007Bench::prepare_dirs("f007-004");
    let data_path = data.path().to_path_buf();

    let proj_a = tokio::task::spawn_blocking(move || {
        let mut cfg = StoreConfig::new(&data_path);
        cfg.owner_uid = effective_uid();
        let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
        let (fixture, create_cmd, caller) = workflow_run::prepare_with_role_and_entry_documents(
            cfg,
            actor.clone(),
            AgentLevel::N,
            |wf, scope, project| {
                *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                    "scope_id": project.to_string(),
                    "scope_revision": 1
                });
                *wf.pointer_mut("/budget/max_step_activations").unwrap() = json!(10);
                *wf.pointer_mut("/bindings/future/capability_ceiling")
                    .unwrap() = json!(["fs.read"]);
            },
            |role| {
                role.as_object_mut()
                    .unwrap()
                    .insert(String::from("requested_capabilities"), json!(["fs.read"]));
            },
            |skill, _| {
                skill
                    .as_object_mut()
                    .unwrap()
                    .insert(String::from("requested_capabilities"), json!(["fs.read"]));
            },
        );
        let proj = create_cmd.project_id.unwrap();
        let auth = fixture.store.active_authority_generation().unwrap();

        // Rôle sur-privilégié (`net.egress`) au-dessus du plafond `["fs.read"]` du slot late
        let mut overpriv_skill: Value = serde_json::from_str(
            &String::from_utf8(
                fixture
                    .store
                    .read_verified_object_bytes(
                        fixture
                            .store
                            .read_snapshot(|conn, _| {
                                conn.query_row(
                                    "SELECT content_hash FROM registry_versions WHERE registry_version_id = 'skill-v1'",
                                    [],
                                    |r| r.get::<_, String>(0),
                                )
                                .map_err(StoreError::from_rusqlite)
                            })
                            .unwrap()
                            .parse()
                            .unwrap(),
                    )
                    .unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        overpriv_skill
            .as_object_mut()
            .unwrap()
            .insert(String::from("skill_id"), json!("skill.escalated"));
        overpriv_skill
            .as_object_mut()
            .unwrap()
            .insert(
                String::from("requested_capabilities"),
                json!(["fs.read", "net.egress"]),
            );
        workflow_run::publish_scoped_fixture_version(
            &fixture,
            actor.as_str(),
            "skill",
            ("project", &proj.to_string()),
            "skill.escalated",
            ("skill-escalated-v1", 1),
            &overpriv_skill,
        );
        let mut overpriv_role = workflow_run::workflow_task::fixture_role(
            "role.escalated",
            "disc-escalated",
            "N",
            proj,
            actor.as_str(),
        );
        let scope = json!({"kind": "project", "owner_id": proj});
        let esc_skill_ref = json!({"id": "skill.escalated", "version": 1, "scope": scope});
        overpriv_role
            .as_object_mut()
            .unwrap()
            .insert(String::from("entry_skill"), esc_skill_ref.clone());
        overpriv_role
            .as_object_mut()
            .unwrap()
            .insert(String::from("skills"), json!([esc_skill_ref]));
        overpriv_role.as_object_mut().unwrap().insert(
            String::from("requested_capabilities"),
            json!(["fs.read", "net.egress"]),
        );
        workflow_run::publish_scoped_fixture_version(
            &fixture,
            actor.as_str(),
            "role",
            ("project", &proj.to_string()),
            "role.escalated",
            ("role-escalated-v1", 1),
            &overpriv_role,
        );

        let prepared = fixture
            .store
            .create_prepared_workflow_run(create_cmd, caller.clone())
            .unwrap();
        let mut start = fixture.envelope(
            40,
            RUN.as_uuid(),
            prepared.receipt().new_revision,
            "StartRun",
        );
        start.payload = Map::new();
        let _ = fixture
            .store
            .start_prepared_workflow_run(start, caller)
            .unwrap();

        let _ = auth;
        fixture.store.shutdown().unwrap();
        proj
    })
    .await
    .unwrap();

    let bench =
        F007Bench::start_with_versions(data, rdv, proj_a, ExecutionVersionsAvailability::default())
            .await;
    let mut cli = bench.connect(ClientKind::Cli, "operator").await;
    let mut writer_n = bench.connect(ClientKind::Cli, "writer-n").await;
    let mut leader_n2 = bench.connect(ClientKind::Cli, "leader-n2").await;
    let mut worker_rt = bench.connect(ClientKind::Worker, "worker-rt").await;

    let disc_id = run_discovery_create_receipt(
        &mut cli,
        &bench,
        proj_a,
        "Découverte avant délégation rédactionnelle N -> N+2",
    )
    .await;

    // 1. Le rédacteur N délégué rédige et valide le brouillon dans le grant `["fs.read"]`.
    let draft_id = Uuid::from_u128(0xF007_0410);
    let r_cd = writer_n
        .send_command(&bench.cmd(
            "CreateSkillDraft",
            Some(proj_a),
            draft_id,
            0,
            json!({
                "skill_id": "skill.delegated",
                "scope_kind": "project",
                "content": "init",
                "contract_ref": "contract.v1",
                "provenance_ref": "delegation:n2-to-n:writer",
                "discovery_receipt_id": disc_id
            }),
        ))
        .await
        .unwrap();

    let v1_doc = json!({
        "title": "Skill délégué v1",
        "instructions_markdown": "Lire uniquement les artefacts autorisés du projet.",
        "contract": {"contract_ref": "contract.v1"},
        "permissions": ["fs.read"],
        "dependencies": [],
        "metadata": {
            "provenance_ref": "delegation:n2-to-n:writer",
            "delegated_writer": format!("agent:{WRITER_N}")
        }
    });
    let r_sd1 = writer_n
        .send_command(&bench.cmd(
            "SaveSkillDraft",
            Some(proj_a),
            draft_id,
            r_cd.new_revision.as_u64(),
            json!({
                "skill_id": "skill.delegated",
                "content": v1_doc.to_string(),
                "reason": "rédaction initiale dans grant fs.read"
            }),
        ))
        .await
        .unwrap();
    let r_val1 = writer_n
        .send_command(&bench.cmd(
            "ValidateSkill",
            Some(proj_a),
            draft_id,
            r_sd1.new_revision.as_u64(),
            json!({"draft_id": draft_id.to_string()}),
        ))
        .await
        .unwrap();
    let eval1_id = r_val1
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap()
        .to_owned();

    // 2. Un canal Worker d'exécution ne peut jamais s'auto-publier (`CapabilityDenied`).
    expect_ipc_error(
        worker_rt
            .send_command(&bench.cmd(
                "PublishSkillVersion",
                Some(proj_a),
                draft_id,
                r_sd1.new_revision.as_u64(),
                json!({
                    "draft_id": draft_id.to_string(),
                    "evaluation_report_id": eval1_id,
                    "discovery_receipt_id": disc_id,
                    "reason": "auto-publication worker interdite"
                }),
            ))
            .await,
        ErrorCode::CapabilityDenied,
    );

    // 3. N+2 autorisé publie la v1 dans les grants prévus et conserve auteurs & provenance.
    let r_pub1 = leader_n2
        .send_command(&bench.cmd(
            "PublishSkillVersion",
            Some(proj_a),
            draft_id,
            r_sd1.new_revision.as_u64(),
            json!({
                "draft_id": draft_id.to_string(),
                "evaluation_report_id": eval1_id,
                "discovery_receipt_id": disc_id,
                "reason": "publication N+2 sous grants vérifiés"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_pub1.state, ReceiptState::Completed);

    let v1_proj: RegistryVersionProjection = serde_json::from_value(
        cli.query(&bench.query(
            "GetSkillVersion",
            Some(proj_a),
            json!({"registry_version_id": r_pub1.aggregate_id}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(v1_proj.version, 1);
    assert_eq!(v1_proj.author_principal_id, format!("agent:{LEADER_N2}"));
    assert_eq!(v1_proj.status, PublishedVersionState::Published);

    // 4. Tentative d'auto-escalade par élargissement des permissions (`net.egress` ajouté)
    //    -> refusée explicitement (`CapabilityDenied / PermissionExpansionDenied`), même par N+2 !
    let v2_escalated = json!({
        "title": "Skill escalade v2",
        "instructions_markdown": "Tenter d'exfiltrer sur net.egress sans mandat.",
        "contract": {"contract_ref": "contract.v1"},
        "permissions": ["fs.read", "net.egress"],
        "dependencies": [],
        "metadata": {
            "provenance_ref": "delegation:n2-to-n:writer",
            "delegated_writer": format!("agent:{WRITER_N}")
        }
    });
    let r_sd2 = writer_n
        .send_command(&bench.cmd(
            "SaveSkillDraft",
            Some(proj_a),
            draft_id,
            r_sd1.new_revision.as_u64(),
            json!({
                "skill_id": "skill.delegated",
                "content": v2_escalated.to_string(),
                "reason": "tentative auto-grant net.egress"
            }),
        ))
        .await
        .unwrap();
    let r_val2 = writer_n
        .send_command(&bench.cmd(
            "ValidateSkill",
            Some(proj_a),
            draft_id,
            r_sd2.new_revision.as_u64(),
            json!({"draft_id": draft_id.to_string()}),
        ))
        .await
        .unwrap();
    let eval2_id = r_val2
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap()
        .to_owned();

    for actor_client in [&mut writer_n, &mut leader_n2] {
        let err_esc = expect_ipc_error(
            actor_client
                .send_command(&bench.cmd(
                    "PublishSkillVersion",
                    Some(proj_a),
                    draft_id,
                    r_sd2.new_revision.as_u64(),
                    json!({
                        "draft_id": draft_id.to_string(),
                        "evaluation_report_id": eval2_id,
                        "discovery_receipt_id": disc_id,
                        "reason": "escalade refusée"
                    }),
                ))
                .await,
            ErrorCode::CapabilityDenied,
        );
        assert_eq!(
            err_esc.reason_code,
            Some(ReasonCode::PermissionExpansionDenied)
        );
    }

    // 5. Refus d'auto-escalade au binding sur slot borné (`IncompatibleRole`).
    let err_bind_esc = expect_ipc_error(
        leader_n2
            .send_command(&bench.cmd(
                "BindRole",
                Some(proj_a),
                RUN.as_uuid(),
                2,
                json!({
                    "run_id": RUN.to_string(),
                    "slot_id": "future",
                    "role_ref": {
                        "id": "role.escalated",
                        "version": 1,
                        "scope": {"kind": "project", "owner_id": proj_a}
                    },
                    "discovery_receipt_id": disc_id
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(err_bind_esc.reason_code, Some(ReasonCode::IncompatibleRole));

    // Vérifier qu'aucune v2 n'existe pour `skill.delegated` et que v1 est inchangée.
    let search: RegistrySearchResponse = serde_json::from_value(
        cli.query(&bench.query(
            "SearchSkills",
            Some(proj_a),
            json!({"query": "skill.delegated"}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    let published_versions: Vec<_> = search
        .items
        .iter()
        .filter(|item| item.id == "skill.delegated" && item.status == "published")
        .collect();
    assert_eq!(published_versions.len(), 1);
    assert_eq!(published_versions.first().map(|v| v.version), Some(1));

    let v1_after: RegistryVersionProjection = serde_json::from_value(
        cli.query(&bench.query(
            "GetSkillVersion",
            Some(proj_a),
            json!({"skill_id": "skill.delegated", "version": 1}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(v1_after.content_hash, v1_proj.content_hash);

    drop((cli, writer_n, leader_n2, worker_rt));
    bench.shutdown().await;
}

// ============================================================================
// T-F007-007 / REQ-SKILL-007
// ============================================================================

#[tokio::test]
async fn t_f007_007_concurrent_publish_bind_and_node_activation_preserve_manifest_and_freeze() {
    let (data, rdv) = F007Bench::prepare_dirs("f007-007");
    let data_path = data.path().to_path_buf();

    let proj_a = tokio::task::spawn_blocking(move || {
        let mut cfg = StoreConfig::new(&data_path);
        cfg.owner_uid = effective_uid();
        let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
        let (fixture, create_cmd, caller) = workflow_run::prepare_with_role_and_entry_documents(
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
                let late_slot = wf.pointer("/bindings/future").unwrap().clone();
                wf.pointer_mut("/bindings")
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert(String::from("future_node_race"), late_slot);

                let mut dev = wf.get("body").unwrap().clone();
                dev.as_object_mut()
                    .unwrap()
                    .insert(String::from("id"), json!("develop"));
                dev.as_object_mut()
                    .unwrap()
                    .insert(String::from("binding"), json!("developer"));

                let mut race = dev.clone();
                race.as_object_mut()
                    .unwrap()
                    .insert(String::from("id"), json!("verify"));
                race.as_object_mut()
                    .unwrap()
                    .insert(String::from("binding"), json!("future"));

                let mut rev = dev.clone();
                rev.as_object_mut()
                    .unwrap()
                    .insert(String::from("id"), json!("review"));
                rev.as_object_mut()
                    .unwrap()
                    .insert(String::from("binding"), json!("future_node_race"));

                wf.as_object_mut().unwrap().insert(
                    String::from("body"),
                    json!({"kind": "sequence", "id": "main", "steps": [dev, race, rev]}),
                );
            },
            |role| {
                role.as_object_mut()
                    .unwrap()
                    .insert(String::from("requested_capabilities"), json!(["fs.read"]));
            },
            |skill, _| {
                skill
                    .as_object_mut()
                    .unwrap()
                    .insert(String::from("requested_capabilities"), json!(["fs.read"]));
            },
        );
        let proj = create_cmd.project_id.unwrap();
        let mut role_v2 = workflow_run::workflow_task::fixture_role(
            "role.fixture",
            "disc-v2",
            "N",
            proj,
            actor.as_str(),
        );
        role_v2
            .as_object_mut()
            .unwrap()
            .insert(String::from("version"), json!(2));
        role_v2
            .as_object_mut()
            .unwrap()
            .insert(String::from("requested_capabilities"), json!(["fs.read"]));
        workflow_run::publish_scoped_fixture_version(
            &fixture,
            actor.as_str(),
            "role",
            ("project", &proj.to_string()),
            "role.fixture",
            ("role-v2", 2),
            &role_v2,
        );

        let prepared = fixture
            .store
            .create_prepared_workflow_run(create_cmd, caller.clone())
            .unwrap();
        let mut start = fixture.envelope(
            41,
            RUN.as_uuid(),
            prepared.receipt().new_revision,
            "StartRun",
        );
        start.payload = Map::new();
        let _ = fixture
            .store
            .start_prepared_workflow_run(start, caller)
            .unwrap();

        // Nœud `develop` activé dans `step_instances` (le slot `developer` est engagé).
        fixture
            .store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                let updated = tx.execute(
                    "UPDATE step_instances
                        SET state = 'running'
                      WHERE run_id = ?1 AND definition_node_id = 'develop'",
                    params![RUN.to_string()],
                )?;
                assert_eq!(updated, 1, "le nœud initial develop doit exister");
                Ok(())
            })
            .unwrap();

        fixture.store.shutdown().unwrap();
        proj
    })
    .await
    .unwrap();

    let bench =
        F007Bench::start_with_versions(data, rdv, proj_a, ExecutionVersionsAvailability::default())
            .await;
    let mut cli = bench.connect(ClientKind::Cli, "operator").await;
    let disc_id = run_discovery_create_receipt(&mut cli, &bench, proj_a, "Course F007-007").await;

    // Publier d'abord v1 Studio de `skill.concurrent` puis préparer v2 validée prête à publier.
    let sk_draft = Uuid::from_u128(0xF007_0710);
    let r_cs = cli
        .send_command(&bench.cmd(
            "CreateSkillDraft",
            Some(proj_a),
            sk_draft,
            0,
            json!({
                "skill_id": "skill.concurrent",
                "scope_kind": "project",
                "content": "init",
                "discovery_receipt_id": disc_id
            }),
        ))
        .await
        .unwrap();
    let v1_bundle = json!({
        "title": "Concurrent v1",
        "instructions_markdown": "Version initiale figée.",
        "contract": {"contract_ref": "contract.v1"},
        "permissions": ["fs.read"],
        "dependencies": [],
        "metadata": {"discovery_receipt_id": disc_id}
    });
    let r_s1 = cli
        .send_command(&bench.cmd(
            "SaveSkillDraft",
            Some(proj_a),
            sk_draft,
            r_cs.new_revision.as_u64(),
            json!({"skill_id": "skill.concurrent", "content": v1_bundle.to_string()}),
        ))
        .await
        .unwrap();
    let r_val1 = cli
        .send_command(&bench.cmd(
            "ValidateSkill",
            Some(proj_a),
            sk_draft,
            r_s1.new_revision.as_u64(),
            json!({"draft_id": sk_draft.to_string()}),
        ))
        .await
        .unwrap();
    let eval1 = r_val1
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap()
        .to_owned();
    let r_pub1 = cli
        .send_command(&bench.cmd(
            "PublishSkillVersion",
            Some(proj_a),
            sk_draft,
            r_s1.new_revision.as_u64(),
            json!({
                "draft_id": sk_draft.to_string(),
                "evaluation_report_id": eval1,
                "discovery_receipt_id": disc_id
            }),
        ))
        .await
        .unwrap();
    assert_eq!(r_pub1.state, ReceiptState::Completed);

    let v1_before: RegistryVersionProjection = serde_json::from_value(
        cli.query(&bench.query(
            "GetSkillVersion",
            Some(proj_a),
            json!({"skill_id": "skill.concurrent", "version": 1}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();

    // Préparer brouillon v2 validé sans l'avoir encore publié
    let v2_bundle = json!({
        "title": "Concurrent v2",
        "instructions_markdown": "Nouvelle version v2 concurrente.",
        "contract": {"contract_ref": "contract.v1"},
        "permissions": ["fs.read"],
        "dependencies": [],
        "metadata": {"discovery_receipt_id": disc_id}
    });
    let r_s2 = cli
        .send_command(&bench.cmd(
            "SaveSkillDraft",
            Some(proj_a),
            sk_draft,
            r_s1.new_revision.as_u64(),
            json!({"skill_id": "skill.concurrent", "content": v2_bundle.to_string()}),
        ))
        .await
        .unwrap();
    let r_val2 = cli
        .send_command(&bench.cmd(
            "ValidateSkill",
            Some(proj_a),
            sk_draft,
            r_s2.new_revision.as_u64(),
            json!({"draft_id": sk_draft.to_string()}),
        ))
        .await
        .unwrap();
    let eval2 = r_val2
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evaluation-report:")
        .unwrap()
        .to_owned();

    // Course concurrente sur 4 clients distincts :
    // 1) PublishSkillVersion v2,
    // 2) BindRole slot vierge `future` vers role.fixture@1 (rev=2),
    // 3) BindRole concurrent sur `future` vers role.fixture@2 (rev=2),
    // 4) BindRole sur slot engagé `developer` -> refusé `BindingAlreadyEngaged`.
    let mut c_pub = bench.connect(ClientKind::Cli, "c-pub").await;
    let mut c_bind_1 = bench.connect(ClientKind::Tui, "c-bind-1").await;
    let mut c_bind_2 = bench.connect(ClientKind::Gui, "c-bind-2").await;
    let mut c_bind_eng = bench.connect(ClientKind::Cli, "c-bind-eng").await;

    let cmd_pub_v2 = bench.cmd(
        "PublishSkillVersion",
        Some(proj_a),
        sk_draft,
        r_s2.new_revision.as_u64(),
        json!({
            "draft_id": sk_draft.to_string(),
            "evaluation_report_id": eval2,
            "discovery_receipt_id": disc_id,
            "reason": "publication v2 pendant course"
        }),
    );
    let cmd_bind_v1 = bench.cmd(
        "BindRole",
        Some(proj_a),
        RUN.as_uuid(),
        2,
        json!({
            "run_id": RUN.to_string(),
            "slot_id": "future",
            "role_ref": {"id": "role.fixture", "version": 1, "scope": {"kind": "project", "owner_id": proj_a}},
            "discovery_receipt_id": disc_id
        }),
    );
    let cmd_bind_v2 = bench.cmd(
        "BindRole",
        Some(proj_a),
        RUN.as_uuid(),
        2,
        json!({
            "run_id": RUN.to_string(),
            "slot_id": "future",
            "role_ref": {"id": "role.fixture", "version": 2, "scope": {"kind": "project", "owner_id": proj_a}},
            "discovery_receipt_id": disc_id
        }),
    );
    let cmd_bind_dev = bench.cmd(
        "BindRole",
        Some(proj_a),
        RUN.as_uuid(),
        2,
        json!({
            "run_id": RUN.to_string(),
            "slot_id": "developer",
            "role_ref": {"id": "role.fixture", "version": 2, "scope": {"kind": "project", "owner_id": proj_a}},
            "discovery_receipt_id": disc_id
        }),
    );

    let (res_pub, res_b1, res_b2, res_dev) = tokio::join!(
        c_pub.send_command(&cmd_pub_v2),
        c_bind_1.send_command(&cmd_bind_v1),
        c_bind_2.send_command(&cmd_bind_v2),
        c_bind_eng.send_command(&cmd_bind_dev),
    );

    let r_pub2 = res_pub.expect("PublishSkillVersion v2 concurrent doit réussir");
    assert_eq!(r_pub2.state, ReceiptState::Completed);

    // `res_dev` court sur le même agrégat `RUN` à `expected_revision = 2` que `b1`/`b2` :
    // s'il arrive avant le vainqueur, il échoue sur `BindingAlreadyEngaged` ; s'il arrive après,
    // le contrôle optimiste rejette légitimement `RevisionConflict` (jamais accepté !).
    match res_dev {
        Err(ClientError::Remote(ipc))
            if (ipc.code == ErrorCode::ContractViolation
                && ipc.reason_code == Some(ReasonCode::BindingAlreadyEngaged))
                || ipc.code == ErrorCode::RevisionConflict => {}
        other => panic!(
            "BindRole concurrent sur slot déjà engagé doit échouer (BindingAlreadyEngaged ou RevisionConflict), reçu {other:?}"
        ),
    }

    // Exactement 1 des deux BindRole concurrents gagne ; l'autre échoue proprement (conflit révision / déjà engagé)
    let winners = [res_b1.is_ok(), res_b2.is_ok()]
        .into_iter()
        .filter(|ok| *ok)
        .count();
    assert_eq!(
        winners, 1,
        "exactement un seul concurrent BindRole sur `future` doit gagner : b1={res_b1:?} b2={res_b2:?}"
    );
    let winner_rev = res_b1
        .as_ref()
        .or(res_b2.as_ref())
        .unwrap()
        .new_revision
        .as_u64();

    // À la révision courante `winner_rev`, tenter de re-binder `developer` prouve de façon
    // déterministe le refus `ContractViolation / BindingAlreadyEngaged`.
    let dev_err = expect_ipc_error(
        cli.send_command(&bench.cmd(
            "BindRole",
            Some(proj_a),
            RUN.as_uuid(),
            winner_rev,
            json!({
                "run_id": RUN.to_string(),
                "slot_id": "developer",
                "role_ref": {"id": "role.fixture", "version": 2, "scope": {"kind": "project", "owner_id": proj_a}},
                "discovery_receipt_id": disc_id
            }),
        ))
        .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(dev_err.reason_code, Some(ReasonCode::BindingAlreadyEngaged));

    // Manifeste append-only : v1 inchangée et v2 distincte coexistent
    let v1_after: RegistryVersionProjection = serde_json::from_value(
        cli.query(&bench.query(
            "GetSkillVersion",
            Some(proj_a),
            json!({"skill_id": "skill.concurrent", "version": 1}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    let v2_after: RegistryVersionProjection = serde_json::from_value(
        cli.query(&bench.query(
            "GetSkillVersion",
            Some(proj_a),
            json!({"skill_id": "skill.concurrent", "version": 2}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(v1_after.content_hash, v1_before.content_hash);
    assert_ne!(v2_after.content_hash, v1_before.content_hash);

    // Le binding vainqueur est figé sur `future`
    let frozen_future: RoleBindingProjection = serde_json::from_value(
        cli.query(&bench.query(
            "GetBinding",
            Some(proj_a),
            json!({"run_id": RUN, "slot_id": "future"}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(frozen_future.state, "bound");

    // Re-binder `future` après engagement est refusé (`BindingAlreadyEngaged`) sans altérer le hash figé.
    let err_rebind = expect_ipc_error(
        cli.send_command(&bench.cmd(
            "BindRole",
            Some(proj_a),
            RUN.as_uuid(),
            winner_rev,
            json!({
                "run_id": RUN.to_string(),
                "slot_id": "future",
                "role_ref": {"id": "role.fixture", "version": 1, "scope": {"kind": "project", "owner_id": proj_a}},
                "discovery_receipt_id": disc_id
            }),
        ))
        .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(
        err_rebind.reason_code,
        Some(ReasonCode::BindingAlreadyEngaged)
    );

    // Activation du nœud `review` (`step_instances`, NodeActivated) avant BindRole sur `future_node_race`
    // -> tout BindRole tardif sur ce slot est refusé (`BindingAlreadyEngaged`) !
    let (data_dir, rdv_dir, seq) = {
        drop((cli, c_pub, c_bind_1, c_bind_2, c_bind_eng));
        bench.stop_returning_dirs().await
    };
    let dp = data_dir.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(StoreConfig::new(&dp)).unwrap();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                tx.execute(
                    "INSERT INTO step_instances(
                        step_id, run_id, iteration_id, definition_node_id,
                        iteration_vector, step_attempt, state, revision
                     ) VALUES(?1, ?2, NULL, 'review', '[]', 1, 'running', 1)",
                    params![Uuid::from_u128(0xF007_0702).to_string(), RUN.to_string()],
                )?;
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
    })
    .await
    .unwrap();

    let mut bench2 = F007Bench::start_with_versions(
        data_dir,
        rdv_dir,
        proj_a,
        ExecutionVersionsAvailability::default(),
    )
    .await;
    bench2.seq = seq;
    let mut cli2 = bench2.connect(ClientKind::Cli, "operator-2").await;

    let err_node_act = expect_ipc_error(
        cli2.send_command(&bench2.cmd(
            "BindRole",
            Some(proj_a),
            RUN.as_uuid(),
            winner_rev,
            json!({
                "run_id": RUN.to_string(),
                "slot_id": "future_node_race",
                "role_ref": {"id": "role.fixture", "version": 2, "scope": {"kind": "project", "owner_id": proj_a}},
                "discovery_receipt_id": disc_id
            }),
        ))
        .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(
        err_node_act.reason_code,
        Some(ReasonCode::BindingAlreadyEngaged)
    );

    let future_after: RoleBindingProjection = serde_json::from_value(
        cli2.query(&bench2.query(
            "GetBinding",
            Some(proj_a),
            json!({"run_id": RUN, "slot_id": "future"}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(
        future_after.bound_versions_hash,
        frozen_future.bound_versions_hash
    );

    drop(cli2);
    bench2.shutdown().await;
}

// ============================================================================
// T-F007-011 / REQ-ROLE-001
// ============================================================================

#[tokio::test]
async fn t_f007_011_multi_namespace_name_collision_resolution_and_role_skill_agent_distinction() {
    let (data, rdv) = F007Bench::prepare_dirs("f007-011");
    let data_path = data.path().to_path_buf();

    let proj_b = ProjectId::from_u128(0xF007_11B0);
    let proj_c = ProjectId::from_u128(0xF007_11C0);
    let m_c = unleashing_id_u128(0xF007_11E0);

    // Préparer un run avec `future` late slot sur proj_a pour valider aussi BindRole qualifié `repository`
    let (proj_a, actor_str) = tokio::task::spawn_blocking(move || {
        let mut cfg = StoreConfig::new(&data_path);
        cfg.owner_uid = effective_uid();
        let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
        let (fixture, create_cmd, caller) = workflow_run::prepare_with_role_and_entry_documents(
            cfg,
            actor.clone(),
            AgentLevel::N,
            |wf, scope, project| {
                *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                    "scope_id": project.to_string(),
                    "scope_revision": 1
                });
                *wf.pointer_mut("/budget/max_step_activations").unwrap() = json!(10);
                *wf.pointer_mut("/bindings/future/capability_ceiling")
                    .unwrap() = json!(["fs.read"]);
            },
            |role| {
                role.as_object_mut()
                    .unwrap()
                    .insert(String::from("requested_capabilities"), json!(["fs.read"]));
            },
            |skill, _| {
                skill
                    .as_object_mut()
                    .unwrap()
                    .insert(String::from("requested_capabilities"), json!(["fs.read"]));
            },
        );
        let proj = create_cmd.project_id.unwrap();
        let prepared = fixture
            .store
            .create_prepared_workflow_run(create_cmd, caller.clone())
            .unwrap();
        let mut start = fixture.envelope(
            42,
            RUN.as_uuid(),
            prepared.receipt().new_revision,
            "StartRun",
        );
        start.payload = Map::new();
        let _ = fixture
            .store
            .start_prepared_workflow_run(start, caller)
            .unwrap();
        fixture.store.shutdown().unwrap();
        (proj, actor.to_string())
    })
    .await
    .unwrap();

    let bench =
        F007Bench::start_with_versions(data, rdv, proj_a, ExecutionVersionsAvailability::default())
            .await;
    let mut cli = bench.connect(ClientKind::Cli, "operator").await;

    // Créer proj_b et proj_c, et attacher les dépôts exacts :
    // - proj_a -> repo-shared
    // - proj_c -> repo-alpha + repo-beta (pour test d'ambiguïté au même rang)
    // - proj_b -> aucun dépôt
    for (pid, name) in [(proj_b, "Proj B Isolation"), (proj_c, "Proj C Tie")] {
        cli.send_command(&bench.cmd(
            "CreateProject",
            Some(pid),
            pid.as_uuid(),
            0,
            json!({"name": name, "weight": 1}),
        ))
        .await
        .unwrap();
    }
    let repo_shared_dir = local_test_dir("f007-011-repo-shared").unwrap();
    let repo_alpha_dir = local_test_dir("f007-011-repo-alpha").unwrap();
    let repo_beta_dir = local_test_dir("f007-011-repo-beta").unwrap();

    cli.send_command(&bench.cmd(
        "ReviseProject",
        Some(proj_a),
        proj_a.as_uuid(),
        1,
        json!({
            "name": "Proj A Precedence",
            "description": "Attachement repo-shared uniquement à proj_a",
            "weight": 1,
            "primary_root_path": null,
            "sources": [],
            "repositories": [{
                "repo_id": "repo-shared",
                "root_path": repo_shared_dir.path().canonicalize().unwrap().to_str().unwrap(),
                "default_branch": "main"
            }],
            "settings_json": {}
        }),
    ))
    .await
    .unwrap();
    cli.send_command(&bench.cmd(
        "ReviseProject",
        Some(proj_c),
        proj_c.as_uuid(),
        1,
        json!({
            "name": "Proj C Tie",
            "description": "Deux dépôts frères dans le même projet",
            "weight": 1,
            "primary_root_path": null,
            "sources": [],
            "repositories": [
                {
                    "repo_id": "repo-alpha",
                    "root_path": repo_alpha_dir.path().canonicalize().unwrap().to_str().unwrap(),
                    "default_branch": "main"
                },
                {
                    "repo_id": "repo-beta",
                    "root_path": repo_beta_dir.path().canonicalize().unwrap().to_str().unwrap(),
                    "default_branch": "main"
                }
            ],
            "settings_json": {}
        }),
    ))
    .await
    .unwrap();

    let disc_a =
        run_discovery_create_receipt(&mut cli, &bench, proj_a, "Discovery F007-011 A").await;
    let disc_c =
        run_discovery_create_receipt(&mut cli, &bench, proj_c, "Discovery F007-011 C").await;

    // 1. Publier homonymes `shared.worker` en Rôle ET en Skill dans global, project(proj_a), repository(repo-shared)
    for ns_kind in ["global", "project", "repository"] {
        let owner_key = match ns_kind {
            "global" | "project" => None,
            "repository" => Some("repo-shared"),
            _ => unreachable!(),
        };
        let explicit_p = match ns_kind {
            "global" => None,
            "project" | "repository" => Some(proj_a),
            _ => unreachable!(),
        };
        let disc_for_global_or_a = disc_a;

        let sk_doc = json!({
            "title": format!("Skill shared.worker ({ns_kind})"),
            "instructions_markdown": format!("Implémentation skill dans {ns_kind}"),
            "contract": {"contract_ref": "contract.v1"},
            "permissions": ["fs.read"],
            "dependencies": [],
            "metadata": {"ns": ns_kind, "discovery_receipt_id": disc_for_global_or_a}
        });
        let sv = publish_studio_entry(
            &mut cli,
            &bench,
            ("skill", "shared.worker"),
            (ns_kind, owner_key, explicit_p),
            &sk_doc,
            disc_for_global_or_a,
        )
        .await;
        assert_eq!(sv.entry_kind, "skill");

        let rl_doc = json!({
            "title": format!("Rôle shared.worker ({ns_kind})"),
            "instructions_markdown": format!("Implémentation rôle dans {ns_kind}"),
            "contract": {"contract_ref": "contract.v1"},
            "permissions": ["fs.read"],
            "dependencies": [],
            "metadata": {"ns": ns_kind, "discovery_receipt_id": disc_for_global_or_a}
        });
        let rv = publish_studio_entry(
            &mut cli,
            &bench,
            ("role", "shared.worker"),
            (ns_kind, owner_key, explicit_p),
            &rl_doc,
            disc_for_global_or_a,
        )
        .await;
        assert_eq!(rv.entry_kind, "role");
        assert_ne!(
            sv.version_id, rv.version_id,
            "un rôle et un skill homonymes doivent garder des identités distinctes"
        );
    }

    // 2. Publier `proj_or_global.worker` uniquement dans global et project(proj_a)
    for (ns_kind, explicit_p) in [("global", None), ("project", Some(proj_a))] {
        let doc = json!({
            "title": format!("Proj vs Global ({ns_kind})"),
            "instructions_markdown": "Résolution projet > global",
            "contract": {"contract_ref": "contract.v1"},
            "permissions": ["fs.read"],
            "dependencies": [],
            "metadata": {"discovery_receipt_id": disc_a}
        });
        let _ = publish_studio_entry(
            &mut cli,
            &bench,
            ("role", "proj_or_global.worker"),
            (ns_kind, None, explicit_p),
            &doc,
            disc_a,
        )
        .await;
    }

    // 3. Vérifier résolution non qualifiée :
    //    - Sur proj_a, `shared.worker@1` (rôle ET skill) résout vers `repository` (`repo-shared`) !
    let res_role_repo: RegistryVersionProjection = serde_json::from_value(
        cli.query(&bench.query(
            "GetRoleVersion",
            Some(proj_a),
            json!({"role_id": "shared.worker", "version": 1}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(res_role_repo.scope_kind, ScopeKind::Repository);
    assert_eq!(res_role_repo.namespace, "repo-shared");

    let res_skill_repo: RegistryVersionProjection = serde_json::from_value(
        cli.query(&bench.query(
            "GetSkillVersion",
            Some(proj_a),
            json!({"skill_id": "shared.worker", "version": 1}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(res_skill_repo.scope_kind, ScopeKind::Repository);
    assert_eq!(res_skill_repo.namespace, "repo-shared");
    assert_ne!(res_role_repo.version_id, res_skill_repo.version_id);

    //    - `proj_or_global.worker@1` sur proj_a résout vers `project` (proj_a) ; sur proj_b -> `global` !
    let res_proj: RegistryVersionProjection = serde_json::from_value(
        cli.query(&bench.query(
            "GetRoleVersion",
            Some(proj_a),
            json!({"role_id": "proj_or_global.worker", "version": 1}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(res_proj.scope_kind, ScopeKind::Project);
    assert_eq!(res_proj.namespace, proj_a.to_string());

    let res_global_b: RegistryVersionProjection = serde_json::from_value(
        cli.query(&bench.query(
            "GetRoleVersion",
            Some(proj_b),
            json!({"role_id": "proj_or_global.worker", "version": 1}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(res_global_b.scope_kind, ScopeKind::Global);
    assert_eq!(res_global_b.namespace, "global");

    //    - `shared.worker@1` sur proj_b (où repo-shared n'est PAS attaché) retombe sur `global` sans fuite !
    let res_shared_b: RegistryVersionProjection = serde_json::from_value(
        cli.query(&bench.query(
            "GetRoleVersion",
            Some(proj_b),
            json!({"role_id": "shared.worker", "version": 1}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(res_shared_b.scope_kind, ScopeKind::Global);

    // 4. `SearchRoles` et `SearchSkills` sous proj_a classent repository -> project -> global
    let search_r: RegistrySearchResponse = serde_json::from_value(
        cli.query(&bench.query(
            "SearchRoles",
            Some(proj_a),
            json!({"query": "shared.worker"}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    let role_namespaces: Vec<&str> = search_r
        .items
        .iter()
        .filter(|i| i.id == "shared.worker" && i.status == "published")
        .map(|i| i.namespace.as_str())
        .collect();
    assert_eq!(
        role_namespaces,
        vec!["repo-shared", &proj_a.to_string(), "global"]
    );

    // 5. Égalité au même rang (`repo-alpha` vs `repo-beta` dans proj_c) -> `AmbiguousReference` !
    for repo_id in ["repo-alpha", "repo-beta"] {
        let tie_doc = json!({
            "title": format!("Tie ({repo_id})"),
            "instructions_markdown": "Égalité même niveau",
            "contract": {"contract_ref": "contract.v1"},
            "permissions": ["fs.read"],
            "dependencies": [],
            "metadata": {"discovery_receipt_id": disc_c}
        });
        let _ = publish_studio_entry(
            &mut cli,
            &bench,
            ("role", "tie.worker"),
            ("repository", Some(repo_id), Some(proj_c)),
            &tie_doc,
            disc_c,
        )
        .await;
    }
    let err_tie = cli
        .query(&bench.query(
            "GetRoleVersion",
            Some(proj_c),
            json!({"role_id": "tie.worker", "version": 1}),
        ))
        .await;
    match err_tie {
        Err(ClientError::Remote(ipc)) => {
            assert_eq!(ipc.code, ErrorCode::InvalidArgument);
            assert_eq!(ipc.reason_code, Some(ReasonCode::AmbiguousReference));
        }
        other => panic!("AmbiguousReference attendu pour égalité même rang : {other:?}"),
    }

    // 6. BindRole qualifié `scope: repository` (`repo-shared`) sur proj_a et création d'agent
    //    démontrant l'identité distincte AgentId != RoleVersionId != SkillVersionId.
    let (data_dir, rdv_dir, seq) = {
        drop(cli);
        bench.stop_returning_dirs().await
    };
    let dp = data_dir.path().to_path_buf();
    let (repo_role_ver_id, n2_role_ver_id) = tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(StoreConfig::new(&dp)).unwrap();
        let auth = store.active_authority_generation().unwrap();
        let bytes = canonicalize_to_vec(&{
            let mut r = workflow_run::workflow_task::fixture_role(
                "role.repo_bind",
                "disc-repo-bind",
                "N",
                proj_a,
                &actor_str,
            );
            let obj = r.as_object_mut().unwrap();
            obj.insert(
                String::from("scope"),
                json!({"kind": "repository", "owner_id": "repo-shared"}),
            );
            obj.insert(String::from("requested_capabilities"), json!(["fs.read"]));
            let sc = json!({"kind": "project", "owner_id": proj_a});
            let sk = json!({"id": "skill.fixture", "version": 1, "scope": sc});
            obj.insert(String::from("entry_skill"), sk.clone());
            obj.insert(String::from("skills"), json!([sk]));
            obj.insert(
                String::from("contracts"),
                json!([{"id": "contract.fixture", "version": 1, "scope": sc}]),
            );
            r
        })
        .unwrap();
        let digest = Sha256Digest::from_bytes(&bytes);
        let h = store
            .prepare_object(PrepareObjectRequest {
                object_hash: digest,
                byte_length: u64::try_from(bytes.len()).unwrap(),
                media_type: String::from("application/json"),
                owner_kind: String::from("registry_version"),
                owner_id: String::from("role:repository:repo-shared:role.repo_bind@1"),
            })
            .unwrap();
        store.write_prepared_object_bytes(&h, &bytes).unwrap();
        store
            .publish_object_reference(PublishObjectReferenceRequest {
                pin_id: h.pin_id,
                object_hash: digest,
                object_generation: h.object_generation,
                owner_kind: String::from("registry_version"),
                owner_id: String::from("role:repository:repo-shared:role.repo_bind@1"),
                source_field: String::from("content_hash"),
            })
            .unwrap();
        let n2_bytes = canonicalize_to_vec(&{
            let mut r = workflow_run::workflow_task::fixture_role(
                "role.n2_leader",
                "disc-n2-leader",
                "N+2",
                proj_a,
                &actor_str,
            );
            let sc = json!({"kind": "project", "owner_id": proj_a});
            let sk = json!({"id": "skill.fixture", "version": 1, "scope": sc});
            let obj = r.as_object_mut().unwrap();
            obj.insert(String::from("entry_skill"), sk.clone());
            obj.insert(String::from("skills"), json!([sk]));
            obj.insert(
                String::from("contracts"),
                json!([{"id": "contract.fixture", "version": 1, "scope": sc}]),
            );
            r
        })
        .unwrap();
        let n2_digest = Sha256Digest::from_bytes(&n2_bytes);
        let n2_ver_id = format!("role:project:{proj_a}:role.n2_leader@1");
        let n2_h = store
            .prepare_object(PrepareObjectRequest {
                object_hash: n2_digest,
                byte_length: u64::try_from(n2_bytes.len()).unwrap(),
                media_type: String::from("application/json"),
                owner_kind: String::from("registry_version"),
                owner_id: n2_ver_id.clone(),
            })
            .unwrap();
        store
            .write_prepared_object_bytes(&n2_h, &n2_bytes)
            .unwrap();
        store
            .publish_object_reference(PublishObjectReferenceRequest {
                pin_id: n2_h.pin_id,
                object_hash: n2_digest,
                object_generation: n2_h.object_generation,
                owner_kind: String::from("registry_version"),
                owner_id: n2_ver_id.clone(),
                source_field: String::from("content_hash"),
            })
            .unwrap();
        let ver_id = String::from("role:repository:repo-shared:role.repo_bind@1");
        let vid_clone = ver_id.clone();
        let n2_vid_clone = n2_ver_id.clone();
        let proj_owner_str = proj_a.to_string();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let d_id = Uuid::new_v4().to_string();
                let e_id = Uuid::new_v4().to_string();
                tx.execute(
                    "INSERT INTO discovery_receipts(discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
                     VALUES(?1, ?2, 'create', ?3, ?4)",
                    params![d_id, auth.to_string(), digest.as_prefixed_str(), now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO evaluation_reports(evaluation_report_id, subject_kind, subject_id, required_checks, judge_policy, result, content_hash, created_at_ms)
                     VALUES(?1, 'role', 'role.repo_bind', '[]', 'test', 'passed', ?2, ?3)",
                    params![e_id, digest.as_prefixed_str(), now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO registry_entries(entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
                     VALUES('role', 'repository', 'repo-shared', 'role.repo_bind', 'active', 1)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO registry_versions(registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id, version, schema_version, content_hash, publication_state, author_principal_id, discovery_receipt_id, evaluation_report_id, published_at_ms)
                     VALUES(?1, 'role', 'repository', 'repo-shared', 'role.repo_bind', 1, 1, ?2, 'published', ?3, ?4, ?5, ?6)",
                    params![vid_clone, digest.as_prefixed_str(), actor_str, d_id, e_id, now.as_i64()],
                )?;
                let n2_d_id = Uuid::new_v4().to_string();
                let n2_e_id = Uuid::new_v4().to_string();
                tx.execute(
                    "INSERT INTO discovery_receipts(discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
                     VALUES(?1, ?2, 'create', ?3, ?4)",
                    params![n2_d_id, auth.to_string(), n2_digest.as_prefixed_str(), now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO evaluation_reports(evaluation_report_id, subject_kind, subject_id, required_checks, judge_policy, result, content_hash, created_at_ms)
                     VALUES(?1, 'role', 'role.n2_leader', '[]', 'test', 'passed', ?2, ?3)",
                    params![n2_e_id, n2_digest.as_prefixed_str(), now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO registry_entries(entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
                     VALUES('role', 'project', ?1, 'role.n2_leader', 'active', 1)",
                    params![proj_owner_str],
                )?;
                tx.execute(
                    "INSERT INTO registry_versions(registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id, version, schema_version, content_hash, publication_state, author_principal_id, discovery_receipt_id, evaluation_report_id, published_at_ms)
                     VALUES(?1, 'role', 'project', ?2, 'role.n2_leader', 1, 1, ?3, 'published', ?4, ?5, ?6, ?7)",
                    params![n2_vid_clone, proj_owner_str, n2_digest.as_prefixed_str(), actor_str, n2_d_id, n2_e_id, now.as_i64()],
                )?;
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
        (ver_id, n2_ver_id)
    })
    .await
    .unwrap();

    let mut bench2 = F007Bench::start_with_versions(
        data_dir,
        rdv_dir,
        proj_a,
        ExecutionVersionsAvailability::default(),
    )
    .await;
    bench2.seq = seq;
    let mut cli2 = bench2.connect(ClientKind::Cli, "op2").await;

    let bind_repo = cli2
        .send_command(&bench2.cmd(
            "BindRole",
            Some(proj_a),
            RUN.as_uuid(),
            2,
            json!({
                "run_id": RUN.to_string(),
                "slot_id": "future",
                "role_ref": {
                    "id": "role.repo_bind",
                    "version": 1,
                    "scope": {"kind": "repository", "owner_id": "repo-shared"}
                }
            }),
        ))
        .await
        .unwrap();
    assert_eq!(bind_repo.state, ReceiptState::Completed);

    // Instancier un agent sur ce rôle `repository` et vérifier AgentId != RoleVersionId != SkillVersionId
    let n2_root = AgentId::from_u128(0xF007_11A0);
    let ag_n = AgentId::from_u128(0xF007_11A1);
    let role_repo_uuid = deterministic_version_uuid(&repo_role_ver_id);
    let role_n2_uuid = deterministic_version_uuid(&n2_role_ver_id);
    cli2.send_command(&bench2.cmd(
        "CreateAgent",
        Some(proj_a),
        n2_root.as_uuid(),
        0,
        json!({
            "mode": "bootstrap_project_leader",
            "level": "N+2",
            "role_binding_ref": role_n2_uuid,
            "objective": "Leader projet A"
        }),
    ))
    .await
    .unwrap();

    let assign_a = cli2
        .send_command(&bench2.cmd(
            "AssignMission",
            Some(proj_a),
            m_c,
            0,
            json!({
                "completion_policy": "human",
                "state": "active",
                "scopes": {"implementation": {"kind": "project", "revision": 2}}
            }),
        ))
        .await
        .unwrap();
    let scope_a = assign_a
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("mission-scope:")
        .unwrap();

    cli2.send_command(&bench2.cmd(
        "CreateAgent",
        Some(proj_a),
        ag_n.as_uuid(),
        0,
        json!({
            "mode": "operator_delegation",
            "level": "N",
            "organization_parent_id": n2_root,
            "mission_id": m_c,
            "mission_revision": 1,
            "owner_agent_id": n2_root,
            "scope_ref": scope_a,
            "role_binding_ref": role_repo_uuid,
            "objective": "Instanciation sur rôle scopé repository"
        }),
    ))
    .await
    .unwrap();

    let ag_view = cli2
        .query(&bench2.query("GetAgent", Some(proj_a), json!({"agent_id": ag_n})))
        .await
        .unwrap()
        .result;
    assert_eq!(ag_view.get("agent_id"), Some(&json!(ag_n)));
    assert_eq!(ag_view.get("role_version_id"), Some(&json!(role_repo_uuid)));
    assert_ne!(ag_n.as_uuid(), role_repo_uuid);
    assert_ne!(ag_n.as_uuid(), res_skill_repo.version_id.as_uuid());
    assert_ne!(role_repo_uuid, res_skill_repo.version_id.as_uuid());

    drop(cli2);
    bench2.shutdown().await;
}

const fn unleashing_id_u128(v: u128) -> Uuid {
    Uuid::from_u128(v)
}

// ============================================================================
// T-F007-015 / REQ-ROLE-005
// ============================================================================

#[tokio::test]
async fn t_f007_015_v2_upgrade_crash_resume_preserves_v1_pin_and_blocks_missing_evaluator() {
    let (data, rdv) = F007Bench::prepare_dirs("f007-015");
    let data_path = data.path().to_path_buf();

    let run_pending = RunId::from_u128(0x5902);
    let m_pending = unleashing_id_u128(0xF007_15A0);
    let inv_id = InvocationId::from_u128(0xF007_15B0);

    // 1. Amorcer un run actif avec rôle/skill/contrat v1 (compiler v1, evaluator v1, catalog v1)
    //    et une invocation préparée + sortie candidate enregistrée, puis installer v2 en parallèle.
    let (proj_a, preparation, output_digest, pending_wf_digest, role_v2_doc) =
        tokio::task::spawn_blocking(move || {
            let mut cfg = StoreConfig::new(&data_path);
            cfg.owner_uid = effective_uid();
            cfg.min_free_space_bytes = 64 * 1024 * 1024;
            let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
            let mut wf_digest = Sha256Digest::from_bytes(b"placeholder");
            let mut skill_v1 = Value::Null;

            let (fixture, create_cmd, caller) = workflow_run::prepare_with_role_and_entry_documents(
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
                    let slot = wf.pointer("/bindings/future").unwrap().clone();
                    wf.pointer_mut("/bindings")
                        .unwrap()
                        .as_object_mut()
                        .unwrap()
                        .insert(String::from("future_blocked"), slot);
                    wf_digest = canonical_sha256(wf).unwrap();
                },
                |role| {
                    assert!(workflow_run::without_worktree(role));
                    role.as_object_mut()
                        .unwrap()
                        .insert(String::from("requested_capabilities"), json!([]));
                },
                |entry, profile| {
                    let input_s = json!({
                        "type": "object",
                        "required": ["text"],
                        "properties": {"text": {"type": "string"}},
                        "additionalProperties": false
                    });
                    let output_s = json!({
                        "type": "object",
                        "required": ["length"],
                        "properties": {"length": {"type": "integer"}},
                        "additionalProperties": false
                    });
                    let rule = json!({
                        "id": "output-shape", "validator": "json_schema", "phase": "completion",
                        "severity": "required", "on_unknown": "block", "parameters": {"target": "output"}
                    });
                    let eo = entry.as_object_mut().unwrap();
                    eo.insert(String::from("input_schema"), input_s.clone());
                    eo.insert(String::from("output_schema"), output_s.clone());
                    eo.insert(String::from("requested_capabilities"), json!([]));
                    eo.insert(
                        String::from("contract"),
                        json!({"contract_id": "contract.fixture", "version": 1, "rules": [rule]}),
                    );
                    *profile = json!({
                        "schema_version": "unleash.contract-profile.v1",
                        "profile_id": "contract.fixture",
                        "version": 1,
                        "canonicalization": "RFC8785",
                        "allowed_extension_validators": [],
                        "input_schema_sha256": canonical_sha256(&input_s).unwrap().hex(),
                        "output_schema_sha256": canonical_sha256(&output_s).unwrap().hex(),
                        "required_rules": [{"id": "output-shape", "sha256": canonical_sha256(&rule).unwrap().hex()}],
                        "execution_versions": {
                            "compiler": {"id": "workflow-compiler", "version": 1},
                            "evaluator": {"id": "contract-evaluator", "version": 1},
                            "validator_catalog": {"id": "validator-catalog", "version": 1}
                        }
                    });
                    skill_v1 = entry.clone();
                },
            );
            let proj = create_cmd.project_id.unwrap();
            let auth = fixture.store.active_authority_generation().unwrap();

            // Créer & démarrer RUN (v1 actif)
            let prepared = fixture
                .store
                .create_prepared_workflow_run(create_cmd, caller.clone())
                .unwrap();
            let mut start = fixture.envelope(
                50,
                RUN.as_uuid(),
                prepared.receipt().new_revision,
                "StartRun",
            );
            start.payload = Map::new();
            let _ = fixture
                .store
                .start_prepared_workflow_run(start, caller.clone())
                .unwrap();

            // Admettre réellement une invocation v1 (avec tâche & contrat épinglés v1)
            let (task_id_str, step_id_str, scope_id_str, trig_ev_str): (
                String,
                String,
                String,
                String,
            ) = fixture
                .store
                .read_snapshot(|conn, _| {
                    Ok(conn.query_row(
                        "SELECT t.task_id, t.step_id, t.scope_id, e.event_id
                           FROM tasks t
                           JOIN events e ON e.aggregate_id = t.run_id
                            AND e.event_type = 'NodeActivated'
                            AND json_extract(e.payload_json, '$.task_id') = t.task_id
                          WHERE t.run_id = ?1",
                        [RUN.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )?)
                })
                .unwrap();
            let task_id = task_id_str.parse().unwrap();
            let agent = AgentId::from_u128(0xF007_1501);
            let mut create_ag = fixture.envelope(51, agent.as_uuid(), Revision::INITIAL, "CreateAgent");
            create_ag.payload = serde_json::from_value(json!({
                "mission_id": fixture.mission,
                "mission_revision": 1,
                "task_id": task_id,
                "task_revision": 1
            }))
            .unwrap();
            fixture
                .store
                .create_agent_from_task(create_ag, caller.clone())
                .unwrap();
            let (assignment_id, session_id): (String, String) = fixture
                .store
                .read_snapshot(|conn, _| {
                    Ok(conn.query_row(
                        "SELECT a.assignment_id, s.session_id
                           FROM mission_assignments a
                           JOIN sessions s ON s.agent_id = a.agent_id
                          WHERE a.mission_id = ?1 AND a.agent_id = ?2",
                        params![fixture.mission.to_string(), agent.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?)
                })
                .unwrap();

            let prov_id = Uuid::from_u128(0xF007_1502);
            let mut prov_env = fixture.envelope(52, prov_id, Revision::INITIAL, "SetProviderProfile");
            prov_env.actor_ref = Some(caller.actor_id.to_string());
            prov_env.payload = serde_json::from_value(json!({
                "provider_kind": "lmstudio",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": "http://127.0.0.1:9/v1",
                "model": "fixture-f007-015",
                "locality": "local_only",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "pricing": {"kind": "none_local"},
                "declared_capabilities": ["text"],
                "limits": {
                    "max_inflight": 1, "connect_timeout_ms": 2000, "queue_timeout_ms": 1000,
                    "load_timeout_ms": 180_000, "first_token_timeout_ms": 60_000,
                    "generation_timeout_ms": 300_000
                }
            }))
            .unwrap();
            let prov_cfg = ProviderProfileConfiguration {
                schema_version: 1,
                profile_id: prov_id,
                profile_version: 1,
                project_id: Some(proj),
                payload: serde_json::from_value(Value::Object(prov_env.payload.clone())).unwrap(),
                secret_binding: None,
                catalog_binding: None,
            };
            let prov_bytes = canonicalize_to_vec(&prov_cfg).unwrap();
            let prov_hash = Sha256Digest::from_bytes(&prov_bytes);
            fixture.retain_object(&prov_bytes, "f007_015", &prov_id.to_string(), "configuration");
            fixture
                .store
                .commit_command(CommitCommandRequest {
                    actor_id: actor.clone(),
                    envelope: prov_env,
                    target_aggregate: AggregateKind::ProviderProfile,
                    operation_id: None,
                    receipt_state: ReceiptState::Completed,
                    result_ref: None,
                    retention_days_override: None,
                    fence_assertion: None,
                    mutation: CommandMutation::SetProviderProfile {
                        caller: caller.clone(),
                        preparation: Box::new(ProviderProfilePreparation {
                            configuration: prov_cfg,
                            content_object_hash: prov_hash,
                        }),
                    },
                    events: Vec::new(),
                    capacity_reservations: Vec::new(),
                    budget_reservations: Vec::new(),
                })
                .unwrap();
            let profile = fixture
                .store
                .resolve_provider_profile_snapshot(prov_id, 1)
                .unwrap()
                .value
                .unwrap();
            let policy = fixture.publish_role_policy(
                &caller,
                &profile,
                &json!({
                    "max_llm_calls": 0, "max_output_tokens": 0,
                    "max_cost_microusd": 0, "max_duration_seconds": 60
                }),
                0xF007_1503,
            );
            let daemon = fixture.store.daemon_state().unwrap();
            let ctx_plan = InitialContextPlan {
                manifest_id: Uuid::from_u128(0xF007_1504),
                authority_generation: auth,
                daemon_epoch: daemon.daemon_epoch,
            };
            let ctx_doc = json!({
                "schema_version": 1,
                "session_id": session_id,
                "base_session_revision": 0,
                "parent_manifest_id": null,
                "entries": []
            });
            fixture
                .store
                .publish_initial_context(ctx_plan, &ctx_doc, Vec::new())
                .unwrap();

            let bundle = json!({
                "schema_version": 1, "agent_id": agent, "session_id": session_id,
                "trigger_event_id": trig_ev_str, "mission_id": fixture.mission,
                "run_id": RUN, "step_id": step_id_str, "task_id": task_id,
                "role_version_id": "role-v1", "workflow_version_id": workflow_run::PUBLISHED,
                "contract_version_ids": ["contract-v1"],
                "requested_model_profile_version_id": profile.profile_version_ref,
                "requested_model_profile_digest": profile.configuration_digest,
                "allowed_model_policy_hash": canonical_sha256(&policy).unwrap(),
                "limits": policy.get("limits").unwrap(),
                "role_model_policy": policy.get("role_model_policy").unwrap(),
                "effective_model_policy": policy,
                "model_selection_binding": {
                    "skill_ref": {
                        "skill_id": "skill.fixture", "skill_version": 1,
                        "skill_scope": {"kind": "project", "owner_id": proj}
                    }
                },
                "scope_id": scope_id_str, "scope_revision": 1,
                "initial_context_manifest_id": ctx_plan.manifest_id
            });
            let assign_prep = PreparedTaskAssignment {
                daemon_epoch: daemon.daemon_epoch,
                assignment_id: assignment_id.parse().unwrap(),
                assignment_epoch: 1,
                assignment_revision: Revision::new(1),
                trigger_event_id: trig_ev_str.parse().unwrap(),
                effective_bundle_hash: canonical_sha256(&bundle).unwrap(),
                invocation_id: inv_id,
            };
            let mut assign_env = fixture.envelope(53, task_id, Revision::new(1), "AssignTask");
            assign_env.payload.insert(String::from("agent_id"), json!(agent));
            fixture
                .store
                .publish_effective_task_bundle(assign_env.clone(), caller.clone(), assign_prep, &bundle)
                .unwrap();
            let assigned = fixture
                .store
                .assign_published_task(assign_env, caller.clone())
                .unwrap();
            let actual_inv_id: InvocationId = assigned
                .receipt()
                .result_ref
                .as_deref()
                .and_then(|reference| reference.strip_prefix("invocation:"))
                .unwrap()
                .parse()
                .unwrap();

            let admission = fixture.admit_attested_task(actual_inv_id);
            let (preparation, _) = fixture.store.claim_invocation_worker(admission).unwrap();
            let ident = WorkerProcessObservation {
                pid: std::process::id(),
                owner_uid: daemon.owner_uid,
                boot_identity: daemon.boot_identity,
                start_identity: String::from("f007-015-worker"),
            };
            let start_cur = fixture
                .store
                .commit_invocation_worker_running(preparation.clone(), ident.clone())
                .unwrap();
            let out_digest = fixture
                .store
                .record_invocation_output_candidate(
                    preparation.clone(),
                    start_cur,
                    ident,
                    br#"{"length":7}"#,
                )
                .unwrap();

            // 2. Installer v2 (`skill-v2`, `contract-v2` avec evaluator/catalog v2, `role-v2`) PENDANT que v1 est actif !
            let mut skill_v2 = skill_v1;
            skill_v2
                .as_object_mut()
                .unwrap()
                .insert(String::from("version"), json!(2));
            workflow_run::publish_scoped_fixture_version(
                &fixture,
                actor.as_str(),
                "skill",
                ("project", &proj.to_string()),
                "skill.fixture",
                ("skill-v2", 2),
                &skill_v2,
            );
            let input_s = skill_v2.get("input_schema").unwrap().clone();
            let output_s = skill_v2.get("output_schema").unwrap().clone();
            let rule_ref = json!({
                "id": "output-shape", "validator": "json_schema", "phase": "completion",
                "severity": "required", "on_unknown": "block", "parameters": {"target": "output"}
            });
            let contract_v2 = json!({
                "schema_version": "unleash.contract-profile.v1",
                "profile_id": "contract.fixture",
                "version": 2,
                "canonicalization": "RFC8785",
                "allowed_extension_validators": [],
                "input_schema_sha256": canonical_sha256(&input_s).unwrap().hex(),
                "output_schema_sha256": canonical_sha256(&output_s).unwrap().hex(),
                "required_rules": [{"id": "output-shape", "sha256": canonical_sha256(&rule_ref).unwrap().hex()}],
                "execution_versions": {
                    "compiler": {"id": "workflow-compiler", "version": 2},
                    "evaluator": {"id": "contract-evaluator", "version": 2},
                    "validator_catalog": {"id": "validator-catalog", "version": 2}
                }
            });
            workflow_run::publish_scoped_fixture_version(
                &fixture,
                actor.as_str(),
                "contract",
                ("project", &proj.to_string()),
                "contract.fixture",
                ("contract-v2", 2),
                &contract_v2,
            );

            let mut role_v2 = workflow_run::workflow_task::fixture_role(
                "role.fixture",
                "disc-v2",
                "N",
                proj,
                actor.as_str(),
            );
            let sc = json!({"kind": "project", "owner_id": proj});
            let sk2_ref = json!({"id": "skill.fixture", "version": 2, "scope": sc});
            let role_v2_obj = role_v2.as_object_mut().unwrap();
            role_v2_obj.insert(String::from("version"), json!(2));
            role_v2_obj.insert(String::from("entry_skill"), sk2_ref.clone());
            role_v2_obj.insert(String::from("skills"), json!([sk2_ref]));
            role_v2_obj.insert(
                String::from("contracts"),
                json!([{"id": "contract.fixture", "version": 2, "scope": sc}]),
            );
            role_v2_obj.insert(String::from("requested_capabilities"), json!([]));
            workflow_run::publish_scoped_fixture_version(
                &fixture,
                actor.as_str(),
                "role",
                ("project", &proj.to_string()),
                "role.fixture",
                ("role-v2", 2),
                &role_v2,
            );

            fixture.store.shutdown().unwrap();
            (proj, preparation, out_digest, wf_digest, role_v2)
        })
        .await
        .unwrap();

    let _ = role_v2_doc;
    let avail_1_2 = ExecutionVersionsAvailability::default();
    let avail_v2_only = ExecutionVersionsAvailability {
        compiler_versions: BTreeSet::from([1, 2]),
        evaluator_versions: BTreeSet::from([2]),
        validator_catalog_versions: BTreeSet::from([2]),
    };

    // 3. Démarrer avec {1, 2} disponibles : binder slot `future` sur role.fixture@1 (v1 figé)
    //    et préparer `run_pending` épinglé sur contract.fixture@1.
    let bench1 = F007Bench::start_with_versions(data, rdv, proj_a, avail_1_2.clone()).await;
    let mut cli1 = bench1.connect(ClientKind::Cli, "op1").await;

    let bind_v1 = cli1
        .send_command(&bench1.cmd(
            "BindRole",
            Some(proj_a),
            RUN.as_uuid(),
            2,
            json!({
                "run_id": RUN.to_string(),
                "slot_id": "future",
                "role_ref": {
                    "id": "role.fixture", "version": 1,
                    "scope": {"kind": "project", "owner_id": proj_a}
                }
            }),
        ))
        .await
        .unwrap();
    assert_eq!(bind_v1.state, ReceiptState::Completed);

    let binding_v1: RoleBindingProjection = serde_json::from_value(
        cli1.query(&bench1.query(
            "GetBinding",
            Some(proj_a),
            json!({"run_id": RUN, "slot_id": "future"}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();

    // Préparer run_pending (non encore démarré) épinglé sur contract-v1 (evaluator v1)
    let assign_m = cli1
        .send_command(&bench1.cmd(
            "AssignMission",
            Some(proj_a),
            m_pending,
            0,
            json!({
                "completion_policy": "mechanical",
                "scopes": {"implementation": {"kind": "project", "revision": 1}}
            }),
        ))
        .await
        .unwrap();
    let scope_m: Sha256Digest = assign_m
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("mission-scope:")
        .unwrap()
        .parse()
        .unwrap();
    let create_pending = cli1
        .send_command(&bench1.cmd(
            "CreateRun",
            Some(proj_a),
            run_pending.as_uuid(),
            0,
            json!({
                "mission_id": m_pending,
                "source": {
                    "kind": "workflow_version",
                    "id": "workflow.merge-only",
                    "version": 1,
                    "digest": pending_wf_digest
                },
                "purpose": "operational",
                "predecessor_run_id": null,
                "selection_reason": "run v1 devant résister à upgrade v2 et crash",
                "scope_ref": scope_m
            }),
        ))
        .await
        .unwrap();
    assert_eq!(create_pending.state, ReceiptState::Completed);

    // 4. Simulation crash + reprise avec {1, 2} : épinglages v1 conservés (pas de promotion vers v2)
    drop(cli1);
    let bench_resumed = bench1.restart_with_versions(avail_1_2.clone()).await;
    let mut cli_resumed = bench_resumed.connect(ClientKind::Cli, "op-res").await;
    let binding_after_crash: RoleBindingProjection = serde_json::from_value(
        cli_resumed
            .query(&bench_resumed.query(
                "GetBinding",
                Some(proj_a),
                json!({"run_id": RUN, "slot_id": "future"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(
        binding_after_crash.bound_versions_hash,
        binding_v1.bound_versions_hash
    );

    drop(cli_resumed);
    // 5. Retirer l'ancien évaluateur/catalogue v1 (seule v2 reste disponible) :
    //    BindRole, StartRun et evaluate_pinned_invocation_output DOIVENT bloquer (`EvidenceUnavailable`)
    //    sans JAMAIS basculer silencieusement vers v2 / latest !
    let bench_no_v1 = bench_resumed
        .restart_with_versions(avail_v2_only.clone())
        .await;
    let mut cli_no_v1 = bench_no_v1.connect(ClientKind::Cli, "op-no-v1").await;

    let ipc_bind_blocked = expect_ipc_error(
        cli_no_v1
            .send_command(&bench_no_v1.cmd(
                "BindRole",
                Some(proj_a),
                RUN.as_uuid(),
                bind_v1.new_revision.as_u64(),
                json!({
                    "run_id": RUN.to_string(),
                    "slot_id": "future_blocked",
                    "role_ref": {
                        "id": "role.fixture", "version": 1,
                        "scope": {"kind": "project", "owner_id": proj_a}
                    }
                }),
            ))
            .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(
        ipc_bind_blocked.reason_code,
        Some(ReasonCode::EvidenceUnavailable)
    );

    // Aucun binding partiel créé sur `future_blocked`
    assert!(
        cli_no_v1
            .query(&bench_no_v1.query(
                "GetBinding",
                Some(proj_a),
                json!({"run_id": RUN, "slot_id": "future_blocked"}),
            ))
            .await
            .is_err()
    );

    // StartRun sur `run_pending` épinglé v1 bloque aussi explicitement tant que evaluator v1 manque
    let ipc_start_blocked = expect_ipc_error(
        cli_no_v1
            .send_command(&bench_no_v1.cmd(
                "StartRun",
                Some(proj_a),
                run_pending.as_uuid(),
                create_pending.new_revision.as_u64(),
                json!({}),
            ))
            .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(
        ipc_start_blocked.reason_code,
        Some(ReasonCode::EvidenceUnavailable)
    );
    let pending_state = cli_no_v1
        .query(&bench_no_v1.query("GetRun", Some(proj_a), json!({"run_id": run_pending})))
        .await
        .unwrap()
        .result;
    assert_eq!(pending_state.get("state"), Some(&json!("prepared")));

    // Vérifier aussi directement l'évaluateur de contrat d'invocation épinglée :
    drop(cli_no_v1);
    let (data_d, rdv_d, seq_d) = bench_no_v1.stop_returning_dirs().await;
    let dp_eval = data_d.path().to_path_buf();
    let prep_missing = preparation.clone();
    let avail_missing = avail_v2_only.clone();
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(StoreConfig::new(&dp_eval)).unwrap();
        let err =
            evaluate_pinned_invocation_output(&store, &prep_missing, output_digest, &avail_missing);
        assert!(
            matches!(
                err,
                Err(WorkerLaunchError::OutputContractEvidence(
                    StoreError::EvidenceUnavailable(_)
                ))
            ),
            "evaluator v1 absent doit retourner EvidenceUnavailable sans repli v2 : {err:?}"
        );
        // Dès que v1 redevient disponible, l'évaluation reprend strictement sur la version épinglée v1.
        let ok = evaluate_pinned_invocation_output(
            &store,
            &prep_missing,
            output_digest,
            &ExecutionVersionsAvailability::default(),
        )
        .unwrap();
        assert_eq!(ok, SchemaVerdict::Pass);
        store.shutdown().unwrap();
    })
    .await
    .unwrap();

    // 6. Restaurer evaluator/catalogue v1 (`{1, 2}`) et vérifier la reprise effective sur v1 !
    let mut bench_restored = F007Bench::start_with_versions(data_d, rdv_d, proj_a, avail_1_2).await;
    bench_restored.seq = seq_d;
    let mut cli_rest = bench_restored.connect(ClientKind::Cli, "op-rest").await;

    let resumed_start = cli_rest
        .send_command(&bench_restored.cmd(
            "StartRun",
            Some(proj_a),
            run_pending.as_uuid(),
            create_pending.new_revision.as_u64(),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(resumed_start.state, ReceiptState::Completed);

    let resumed_binding: RoleBindingProjection = serde_json::from_value(
        cli_rest
            .query(&bench_restored.query(
                "GetBinding",
                Some(proj_a),
                json!({"run_id": RUN, "slot_id": "future"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(
        resumed_binding.bound_versions_hash,
        binding_v1.bound_versions_hash
    );

    drop(cli_rest);
    bench_restored.shutdown().await;
}
