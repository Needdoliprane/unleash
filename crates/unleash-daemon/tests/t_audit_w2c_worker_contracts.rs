// SPDX-License-Identifier: Apache-2.0
//! FUN-013 / REQ-CONTRACT-005 / REQ-CONTRACT-007 :
//! Vérification de bout en bout par le parcours public daemon/worker/IPC des contrats d'exécution
//! scellés, parseurs `JUnit` XML & Go `test -json`, vérité claim vs observation et relecture
//! complète par un second client IPC (`ReadEvidence` & `SearchEvents`).

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    reason = "Tests d'intégration IPC exerçant le parcours complet daemon, worker et second client"
)]
#![allow(
    clippy::similar_names,
    reason = "Noms homogènes de bancs/clients parallèles (seq_go/exp_go/bind_go, obs_ev_id/exp_ev_id)"
)]

#[expect(
    dead_code,
    clippy::unwrap_used,
    reason = "Fixture partagée de run et de rôle"
)]
#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod workflow_run;

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};
use tempfile::TempDir;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, Capability, DaemonConfig, DaemonHandle,
    DaemonStartOutcome, PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActionId, ActorId, AgentLevel, CommandId, EvidenceId, InvocationId, ProjectId, RequestId,
    Revision, RunId, Sha256Digest, TaskId,
};
use unleash_harness::contract::{
    ActivationRef, AuthorityKind, AuthorityRef, CommandSpec, ExactRef, ExpectedTestExecution,
    ObservedExecutionResult, ParseState, ProcessState, ResultPolicy, SealedCursor,
    SealedExecutionBinding, SnapshotKind, SnapshotRef, SubjectRef, TestExecutionObservation,
    VersionedId, canonical_rfc8785_sha256,
};
use unleash_platform::{PeerCredentials, effective_uid};
use unleash_protocol::dto::{ReadEvidenceResponse, SearchEventsResponse};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, HelloRequest, IpcError,
    ProtocolVersion, QueryEnvelope, ReasonCode, ReceiptState, canonical_sha256,
    canonicalize_to_vec,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, CommitOutcome, ConfiguredProviderProfile,
    PreparedTaskAssignment, ProviderProfileConfiguration, ProviderProfilePreparation, StoreConfig,
    UnleashStore, WorkerProcessObservation, WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;
use workflow_run::RUN;

const HARNESS_SERVICE_PRINCIPAL: &str = "harness:trusted-observer";
const SNAP_ID: &str = "snap-git-tree-w2c-01";
const SNAP_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ALT_SNAP_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct IdSeq(AtomicU64);

impl IdSeq {
    fn new(start: u64) -> Self {
        Self(AtomicU64::new(start))
    }

    fn next(&self) -> u128 {
        u128::from(self.0.fetch_add(1, Ordering::Relaxed))
    }
}

fn map_ptr<'a>(map: &'a Map<String, Value>, path: &[&str]) -> Option<&'a Value> {
    let first = path.first()?;
    let mut cur = map.get(*first)?;
    for seg in path.iter().skip(1) {
        cur = cur.get(*seg)?;
    }
    Some(cur)
}

struct TestAuthVerifier;

impl AuthVerifierPort for TestAuthVerifier {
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
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: ClientKind::Worker,
                actor_ref: String::from(HARNESS_SERVICE_PRINCIPAL),
                actor_id: ActorId::new(HARNESS_SERVICE_PRINCIPAL).unwrap(),
                capabilities: caps,
                allowed_projects: None,
            });
        }
        PeerUidAuthVerifier.authenticate_peer(peer, hello)
    }
}

struct ContractBench {
    data: TempDir,
    rdv: TempDir,
    project: ProjectId,
    inv_id: Uuid,
    attempt_id: Uuid,
    action_id: ActionId,
    contract_ref_val: Value,
    contract_digest: Sha256Digest,
}

impl ContractBench {
    async fn setup(prefix: &str, catalog_version: u64) -> Self {
        Self::setup_with_predicate(prefix, catalog_version, "test.expectation_satisfied").await
    }

    async fn setup_with_predicate(prefix: &str, catalog_version: u64, predicate_id: &str) -> Self {
        let pred = predicate_id.to_owned();
        Self::setup_with(prefix, move |skill, profile| {
            let tests_rule = json!({
                "id": "tests-required",
                "validator": "test_execution_matches",
                "phase": "completion",
                "severity": "required",
                "on_unknown": "block",
                "parameters": {
                    "observation_pointer": "/output/observation_id",
                    "expectation_slot": "workspace-tests"
                }
            });
            let truth_rule = json!({
                "id": "claim-truth",
                "validator": "claim_predicate_matches",
                "phase": "completion",
                "severity": "required",
                "on_unknown": "block",
                "parameters": {
                    "claim_pointer": "/output/claim_id",
                    "expectation_slot": "workspace-tests",
                    "predicate_ref": {
                        "id": pred,
                        "version": 1
                    }
                }
            });
            let input_schema = skill.get("input_schema").unwrap().clone();
            let output_schema = skill.get("output_schema").unwrap().clone();
            *skill.get_mut("contract").unwrap() = json!({
                "contract_id": "contract.fixture",
                "version": 1,
                "rules": [tests_rule.clone(), truth_rule.clone()]
            });
            *profile = json!({
                "schema_version": "unleash.contract-profile.v1",
                "profile_id": "contract.fixture",
                "version": 1,
                "canonicalization": "RFC8785",
                "input_schema_sha256": canonical_sha256(&input_schema).unwrap().hex(),
                "output_schema_sha256": canonical_sha256(&output_schema).unwrap().hex(),
                "required_rules": [
                    {"id": "tests-required", "sha256": canonical_sha256(&tests_rule).unwrap().hex()},
                    {"id": "claim-truth", "sha256": canonical_sha256(&truth_rule).unwrap().hex()}
                ],
                "allowed_extension_validators": [
                    "claim_predicate_matches",
                    "test_execution_matches"
                ],
                "execution_versions": {
                    "compiler": {"id": "workflow-compiler", "version": catalog_version},
                    "evaluator": {"id": "contract-evaluator", "version": catalog_version},
                    "validator_catalog": {"id": "validator-catalog", "version": catalog_version}
                }
            });
        })
        .await
    }

    async fn setup_with(
        prefix: &str,
        customize_entry: impl FnOnce(&mut Value, &mut Value) + Send + 'static,
    ) -> Self {
        let data = local_test_dir(&format!("{prefix}-dat")).unwrap();
        let rdv = local_test_dir(&format!("{prefix}-rdv")).unwrap();
        std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

        let mut cfg = StoreConfig::new(data.path());
        cfg.owner_uid = effective_uid();

        let inv_id = Uuid::from_u128(0x7001_0010);
        let attempt_id = Uuid::from_u128(0x7001_0011);
        let action_id = ActionId::from_u128(0x7001_0001);

        let (project, contract_digest) = tokio::task::spawn_blocking(move || {
            let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
            let (fixture, create_run_cmd, caller) = workflow_run::prepare_with_entry_documents(
                cfg,
                actor.clone(),
                AgentLevel::N,
                |wf, scope, project| {
                    *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                        "scope_id": project.to_string(),
                        "scope_revision": 1
                    });
                    *wf.pointer_mut("/budget/max_step_activations").unwrap() = json!(10);
                },
                customize_entry,
            );
            let project = create_run_cmd.project_id.unwrap();
            let contract_digest: Sha256Digest = fixture
                .store
                .read_snapshot(|conn, _| {
                    let raw: String = conn.query_row(
                        "SELECT content_hash FROM registry_versions
                          WHERE entry_kind IN ('contract', 'contract_profile')
                            AND entry_id = 'contract.fixture' AND version = 1
                          LIMIT 1",
                        [],
                        |r| r.get(0),
                    )?;
                    Ok(raw.parse::<Sha256Digest>()?)
                })
                .unwrap();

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

            fixture
                .store
                .register_principal(
                    HARNESS_SERVICE_PRINCIPAL,
                    "service",
                    HARNESS_SERVICE_PRINCIPAL,
                )
                .unwrap();

            let empty_bytes = b"{}";
            let empty_hash = Sha256Digest::from_bytes(empty_bytes);
            let manifest_id = format!("manifest-{}", Uuid::from_u128(0x7001_0022));
            let prep = fixture
                .store
                .prepare_object(unleash_store::PrepareObjectRequest {
                    object_hash: empty_hash,
                    byte_length: u64::try_from(empty_bytes.len()).unwrap(),
                    media_type: "application/json".to_owned(),
                    owner_kind: "effective_bundle".to_owned(),
                    owner_id: "bundle-w2c".to_owned(),
                })
                .unwrap();
            if !prep.already_live && prep.is_physical_writer {
                fixture
                    .store
                    .write_prepared_object_bytes(&prep, empty_bytes)
                    .unwrap();
            }
            fixture
                .store
                .publish_object_reference(unleash_store::PublishObjectReferenceRequest {
                    pin_id: prep.pin_id,
                    object_hash: empty_hash,
                    object_generation: prep.object_generation,
                    owner_kind: "effective_bundle".to_owned(),
                    owner_id: "bundle-w2c".to_owned(),
                    source_field: "bundle".to_owned(),
                })
                .unwrap();

            fixture
                .store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let (auth_gen, stream_id): (String, String) = tx.query_row(
                        "SELECT authority_generation, stream_id FROM daemon_state WHERE singleton = 1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    let agent_id = Uuid::from_u128(0x7001_0020).to_string();
                    let sess_id = Uuid::from_u128(0x7001_0021).to_string();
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
                        rusqlite::params![agent_id, project.to_string()],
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
                            empty_hash.as_prefixed_str(),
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
                            empty_hash.as_prefixed_str(),
                            manifest_id,
                            project.to_string(),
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
                    tx.execute(
                        "INSERT INTO actions(
                            action_id, origin_kind, control_principal_id, run_id, step_id,
                            invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
                            authorization_ref, policy_revision, resource_lease_id, authority_generation,
                            daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
                            revision, created_at_ms, project_id, updated_at_ms
                         ) VALUES(
                            ?1, 'invocation', NULL, ?2, NULL,
                            ?3, ?4, NULL, 'RunTests', ?5,
                            NULL, 0, NULL, ?6,
                            1, 1, 'observed_success', 'observe_then_decide', NULL,
                            1, ?7, ?8, ?7
                         )",
                        rusqlite::params![
                            action_id.to_string(),
                            RUN.to_string(),
                            inv_id.to_string(),
                            attempt_id.to_string(),
                            empty_hash.as_prefixed_str(),
                            auth_gen,
                            now.as_i64(),
                            project.to_string(),
                        ],
                    )?;
                    let proc_id = String::from("proc-worker-w2c");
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
                            action_id.to_string(),
                            Uuid::from_u128(0x7001_0030).to_string(),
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

            fixture.store.shutdown().unwrap();
            (project, contract_digest)
        })
        .await
        .unwrap();

        Self {
            data,
            rdv,
            project,
            inv_id,
            attempt_id,
            action_id,
            contract_ref_val: json!({"kind": "contract", "id": "contract.fixture", "version": "1"}),
            contract_digest,
        }
    }

    async fn start_daemon_and_activate_worker(&self) -> DaemonHandle {
        let cfg = DaemonConfig {
            data_root: Some(self.data.path().to_path_buf()),
            rendezvous_dir: Some(self.rdv.path().to_path_buf()),
            auth_verifier: Arc::new(TestAuthVerifier),
            ..DaemonConfig::default()
        };
        let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
            panic!("daemon attendu démarré");
        };
        let db_path = self.data.path().join("unleash-authority.db");
        let auth_now = handle.authority_generation().to_string();
        let epoch_now = i64::try_from(handle.daemon_epoch().as_u64()).unwrap();
        let inv_str = self.inv_id.to_string();
        let att_str = self.attempt_id.to_string();
        let act_str = self.action_id.to_string();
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
                "UPDATE actions SET authority_generation = ?1, daemon_epoch = ?2 WHERE action_id = ?3",
                rusqlite::params![auth_now, epoch_now, act_str],
            )
            .unwrap();
            tx.execute(
                "UPDATE processes
                    SET state = 'live', authority_generation = ?1
                  WHERE process_id = 'proc-worker-w2c'",
                [&auth_now],
            )
            .unwrap();
            tx.commit().unwrap();
        })
        .await
        .unwrap();
        handle
    }

    async fn connect(&self, handle: &DaemonHandle, kind: ClientKind) -> UnleashClient {
        UnleashClient::connect(ClientConfig::new(
            handle.socket_path().to_path_buf(),
            kind,
            "t_audit_w2c",
        ))
        .await
        .unwrap()
    }

    async fn connect_harness(&self, handle: &DaemonHandle) -> UnleashClient {
        UnleashClient::connect(
            ClientConfig::new(
                handle.socket_path().to_path_buf(),
                ClientKind::Worker,
                "t_audit_w2c",
            )
            .with_capabilities(vec![String::from("harness:service")]),
        )
        .await
        .unwrap()
    }

    fn subject(&self, snapshot_sha: &str) -> SubjectRef {
        SubjectRef {
            subject_id: String::from("cand-w2c-1"),
            subject_revision: 1,
            scope_id: self.project.to_string(),
            scope_revision: 1,
            snapshot_ref: SnapshotRef {
                kind: SnapshotKind::GitTree,
                id: SNAP_ID.to_owned(),
                sha256: Sha256Digest::parse_hex(snapshot_sha).unwrap(),
            },
        }
    }

    fn command_spec(parser_id: &str, argv_byte: u8) -> CommandSpec {
        CommandSpec {
            tool_ref: VersionedId {
                id: String::from("tool.cargo-nextest"),
                version: 1,
            },
            argv_sha256: Sha256Digest::from_bytes(&[argv_byte; 8]),
            cwd_resource_id: String::from("workspace.repo-root"),
            environment_profile_ref: ExactRef {
                id: String::from("env.ci-clean"),
                version: 1,
                sha256: Sha256Digest::from_bytes(b"env-profile"),
            },
            environment_sha256: Sha256Digest::from_bytes(b"env-values"),
            suite_ref: ExactRef {
                id: String::from("suite.workspace-tests"),
                version: 1,
                sha256: Sha256Digest::from_bytes(b"suite-def"),
            },
            parser_ref: VersionedId {
                id: parser_id.to_owned(),
                version: 1,
            },
        }
    }

    fn expected_execution(
        &self,
        parser_id: &str,
        min_cases: u32,
        require_all_passed: bool,
    ) -> ExpectedTestExecution {
        ExpectedTestExecution {
            schema_version: String::from("unleash.expected-test-execution.v1"),
            expectation_id: String::from("workspace-tests"),
            version: 1,
            authority_ref: AuthorityRef {
                kind: AuthorityKind::Contract,
                id: String::from("contract.fixture"),
                version: 1,
                sha256: self.contract_digest,
            },
            subject: self.subject(SNAP_SHA),
            command: Self::command_spec(parser_id, 0x11),
            result_policy: ResultPolicy {
                expected_exit_code: 0,
                min_cases,
                require_all_passed,
            },
        }
    }
}

fn cmd_env(
    client: &UnleashClient,
    seq: &IdSeq,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    let id = seq.next();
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
    seq: &IdSeq,
    project_id: Option<ProjectId>,
    query_type: &str,
    payload: Value,
) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(seq.next()),
        project_id,
        query_type: query_type.to_owned(),
        payload: serde_json::from_value(payload).unwrap(),
    }
}

fn extract_evidence_id(receipt: &CommandReceipt) -> EvidenceId {
    receipt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("evidence:")
        .unwrap()
        .parse()
        .unwrap()
}

fn expect_remote_err<T: std::fmt::Debug>(res: Result<T, ClientError>) -> IpcError {
    match res.unwrap_err() {
        ClientError::Remote(err) => err,
        other => panic!("attendu ClientError::Remote, reçu {other:?}"),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Helper IPC de test d'observation structurée"
)]
async fn send_structured_observation(
    harness: &mut UnleashClient,
    seq: &IdSeq,
    project: ProjectId,
    action_id: ActionId,
    snapshot_ref: &str,
    adapter_id: &str,
    summary: &str,
    doc: &Value,
) -> Result<(CommandReceipt, EvidenceId), ClientError> {
    let canonical = canonicalize_to_vec(doc).unwrap();
    let hash = Sha256Digest::from_bytes(&canonical);
    let payload_map: Map<String, Value> = serde_json::from_slice(&canonical).unwrap();
    let receipt = harness
        .send_command(&cmd_env(
            harness,
            seq,
            Some(project),
            Uuid::from_u128(seq.next()),
            Revision::INITIAL,
            "RecordObservation",
            json!({
                "adapter_id": adapter_id,
                "adapter_provenance": "harness.v2",
                "action_id": action_id,
                "run_id": RUN,
                "snapshot_ref": snapshot_ref,
                "schema_version": 1,
                "content_hash": hash,
                "observed_at_ms": 1_700_000_001_000_i64,
                "summary": summary,
                "payload": payload_map
            }),
        ))
        .await?;
    let ev_id = extract_evidence_id(&receipt);
    Ok((receipt, ev_id))
}

async fn seal_expectation_and_binding(
    harness: &mut UnleashClient,
    bench: &ContractBench,
    seq: &IdSeq,
    binding_id: &str,
    expectation: &ExpectedTestExecution,
) -> (EvidenceId, EvidenceId, SealedExecutionBinding) {
    let exp_val = serde_json::to_value(expectation).unwrap();
    let (_, exp_ev_id) = send_structured_observation(
        harness,
        seq,
        bench.project,
        bench.action_id,
        SNAP_ID,
        "execution-expectation",
        "sealed expected execution",
        &exp_val,
    )
    .await
    .unwrap();

    // Curseur initial avant toute observation de test (ajusté dès le reçu autoritaire du daemon)
    let binding = SealedExecutionBinding::seal(
        binding_id.to_owned(),
        ExactRef {
            id: String::from("contract.fixture"),
            version: 1,
            sha256: canonical_rfc8785_sha256(&json!({"contract": "contract.fixture"})).unwrap(),
        },
        vec![String::from("tests-required"), String::from("claim-truth")],
        String::from("workspace-tests"),
        expectation,
        ActivationRef {
            id: bench.inv_id.to_string(),
            revision: 1,
        },
        bench.action_id.to_string(),
        SealedCursor {
            stream_id: bench.inv_id.to_string(),
            sequence: 1,
        },
    )
    .unwrap();
    let bind_val = serde_json::to_value(&binding).unwrap();
    let (bind_rcpt, bind_ev_id) = send_structured_observation(
        harness,
        seq,
        bench.project,
        bench.action_id,
        SNAP_ID,
        "execution-binding-seal",
        "sealed execution binding",
        &bind_val,
    )
    .await
    .unwrap();

    // Relire le curseur exact du scellement émis par le daemon pour ajuster la référence locale si besoin
    let mut sealed_binding = binding;
    sealed_binding.sealed_cursor = SealedCursor {
        stream_id: bind_rcpt.event_cursor.stream_id.to_string(),
        sequence: bind_rcpt.event_cursor.sequence.as_u64(),
    };
    (exp_ev_id, bind_ev_id, sealed_binding)
}

fn raw_test_obs_doc(
    obs_id: &str,
    binding: &SealedExecutionBinding,
    observed_command: &CommandSpec,
    process_state: ProcessState,
    exit_code: Option<i32>,
    parser_id: &str,
    raw_output: &str,
) -> Value {
    json!({
        "schema_version": "unleash.raw-test-observation.v1",
        "observation_id": obs_id,
        "producer_ref": {"id": "harness.runner", "version": 1},
        "action_id": binding.action_id,
        "execution_binding_id": binding.binding_id,
        "expectation_ref": binding.expectation_ref,
        "subject": binding.subject,
        "observed_command": observed_command,
        "process_state": process_state,
        "exit_code": exit_code,
        "parser_ref": {"id": parser_id, "version": 1},
        "raw_output": raw_output
    })
}

async fn send_claim(
    worker: &mut UnleashClient,
    bench: &ContractBench,
    seq: &IdSeq,
    statement: &str,
    proposition: Value,
    observation_ids: Vec<String>,
    snapshot_sha: &str,
) -> Result<EvidenceId, ClientError> {
    let subj = bench.subject(snapshot_sha);
    let rcpt = worker
        .send_command(&cmd_env(
            worker,
            seq,
            Some(bench.project),
            Uuid::from_u128(seq.next()),
            Revision::INITIAL,
            "RecordClaim",
            json!({
                "schema_version": "unleash.contract-claim.v1",
                "subject": subj,
                "statement": statement,
                "proposition": proposition,
                "observation_ids": observation_ids,
                "run_id": RUN,
                "action_id": bench.action_id
            }),
        ))
        .await?;
    Ok(extract_evidence_id(&rcpt))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Helper IPC de test de jugement contractuel"
)]
async fn send_judgment(
    harness: &mut UnleashClient,
    bench: &ContractBench,
    seq: &IdSeq,
    verdict: &str,
    observation_ids: Vec<EvidenceId>,
    claim_ids: Vec<EvidenceId>,
    reason: &str,
    snapshot_sha: &str,
) -> Result<EvidenceId, ClientError> {
    let subj = bench.subject(snapshot_sha);
    let rcpt = harness
        .send_command(&cmd_env(
            harness,
            seq,
            Some(bench.project),
            Uuid::from_u128(seq.next()),
            Revision::INITIAL,
            "RecordJudgment",
            json!({
                "contract_ref": bench.contract_ref_val,
                "subject": subj,
                "verdict": verdict,
                "observation_ids": observation_ids,
                "claim_ids": claim_ids,
                "reason": reason,
                "authority_ref": HARNESS_SERVICE_PRINCIPAL,
                "run_id": RUN,
                "action_id": bench.action_id
            }),
        ))
        .await?;
    Ok(extract_evidence_id(&rcpt))
}

#[tokio::test]
async fn t_audit_w2c_01_workflow_catalogue_retains_truth_rules_and_gates_catalog_v2() {
    // Prérequis F008 : le catalogue local conserve `test_execution_matches` & `claim_predicate_matches`
    // et exige `validator-catalog` v2 dès que des règles V2 sont présentes.
    for (catalog_ver, expect_ok) in [(1_u64, false), (2_u64, true)] {
        let data = local_test_dir(&format!("w2c-cat-v{catalog_ver}-dat")).unwrap();
        let rdv = local_test_dir(&format!("w2c-cat-v{catalog_ver}-rdv")).unwrap();
        std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

        let mut cfg = StoreConfig::new(data.path());
        cfg.owner_uid = effective_uid();

        let (run_project, prepared_rev) = tokio::task::spawn_blocking(move || {
            let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
            let (fixture, create_run_cmd, caller) = workflow_run::prepare_with_entry_documents(
                cfg,
                actor,
                AgentLevel::N,
                |wf, scope, project| {
                    *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                        "scope_id": project.to_string(),
                        "scope_revision": 1
                    });
                    *wf.pointer_mut("/budget/max_step_activations").unwrap() = json!(10);
                },
                |skill, profile| {
                    let input_rule = json!({
                        "id": "input-shape",
                        "validator": "json_schema",
                        "phase": "input",
                        "severity": "required",
                        "on_unknown": "fail",
                        "parameters": {"target": "input"}
                    });
                    let tests_rule = json!({
                        "id": "tests-required",
                        "validator": "test_execution_matches",
                        "phase": "completion",
                        "severity": "required",
                        "on_unknown": "block",
                        "parameters": {
                            "observation_pointer": "/output/observation_id",
                            "expectation_slot": "workspace-tests"
                        }
                    });
                    let truth_rule = json!({
                        "id": "claim-truth",
                        "validator": "claim_predicate_matches",
                        "phase": "completion",
                        "severity": "required",
                        "on_unknown": "block",
                        "parameters": {
                            "claim_pointer": "/output/claim_id",
                            "expectation_slot": "workspace-tests",
                            "predicate_ref": {"id": "test.expectation_satisfied", "version": 1}
                        }
                    });
                    let input_schema = skill.get("input_schema").unwrap().clone();
                    let output_schema = skill.get("output_schema").unwrap().clone();
                    *skill.get_mut("contract").unwrap() = json!({
                        "contract_id": "contract.fixture",
                        "version": 1,
                        "rules": [input_rule.clone(), tests_rule.clone(), truth_rule.clone()]
                    });
                    *profile = json!({
                        "schema_version": "unleash.contract-profile.v1",
                        "profile_id": "contract.fixture",
                        "version": 1,
                        "canonicalization": "RFC8785",
                        "input_schema_sha256": canonical_sha256(&input_schema).unwrap().hex(),
                        "output_schema_sha256": canonical_sha256(&output_schema).unwrap().hex(),
                        "required_rules": [
                            {"id": "input-shape", "sha256": canonical_sha256(&input_rule).unwrap().hex()},
                            {"id": "tests-required", "sha256": canonical_sha256(&tests_rule).unwrap().hex()},
                            {"id": "claim-truth", "sha256": canonical_sha256(&truth_rule).unwrap().hex()}
                        ],
                        "allowed_extension_validators": [
                            "claim_predicate_matches",
                            "test_execution_matches"
                        ],
                        "execution_versions": {
                            "compiler": {"id": "workflow-compiler", "version": catalog_ver},
                            "evaluator": {"id": "contract-evaluator", "version": catalog_ver},
                            "validator_catalog": {"id": "validator-catalog", "version": catalog_ver}
                        }
                    });
                },
            );
            let proj = create_run_cmd.project_id;
            let prepared = fixture
                .store
                .create_prepared_workflow_run(create_run_cmd, caller)
                .unwrap();
            let rev = prepared.receipt().new_revision;
            fixture.store.shutdown().unwrap();
            (proj, rev)
        })
        .await
        .unwrap();

        let daemon_cfg = DaemonConfig {
            data_root: Some(data.path().to_path_buf()),
            rendezvous_dir: Some(rdv.path().to_path_buf()),
            ..DaemonConfig::default()
        };
        let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(daemon_cfg).await.unwrap()
        else {
            panic!("daemon attendu démarré");
        };
        let mut cli = UnleashClient::connect(ClientConfig::new(
            handle.socket_path().to_path_buf(),
            ClientKind::Cli,
            "t_audit_w2c_01",
        ))
        .await
        .unwrap();

        let seq = IdSeq::new(0x1000);
        let start_cmd = cmd_env(
            &cli,
            &seq,
            run_project,
            RUN.as_uuid(),
            prepared_rev,
            "StartRun",
            json!({}),
        );
        let res_start = cli.send_command(&start_cmd).await;
        if expect_ok {
            assert_eq!(
                res_start.unwrap().state,
                ReceiptState::Completed,
                "StartRun doit accepter validator-catalog v2 avec règles test_execution_matches + claim_predicate_matches"
            );
        } else {
            assert!(
                res_start.is_err(),
                "StartRun doit refuser des règles V2 sous validator-catalog v1"
            );
        }
        drop(cli);
        handle
            .shutdown_graceful("catalogue test done")
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn t_audit_w2c_02_junit_xml_pass_sealed_binding_and_second_client_readback() {
    // T-F008-005 / T-F008-007 / REQ-CONTRACT-005 / REQ-CONTRACT-007 :
    // Flux complet avec JUnit XML passant, binding scellé avant effet, claim du worker,
    // jugement `satisfied` puis relecture par un second client IPC (GUI).
    let bench = ContractBench::setup("w2c-junit-pass", 2).await;
    let handle = bench.start_daemon_and_activate_worker().await;
    let seq = IdSeq::new(0x2000);

    let mut worker = bench.connect(&handle, ClientKind::Worker).await;
    let mut harness = bench.connect_harness(&handle).await;
    let mut observer_gui = bench.connect(&handle, ClientKind::Gui).await;

    let expectation = bench.expected_execution("parser.junit-xml", 3, true);
    let (_exp_ev_id, bind_ev_id, binding) =
        seal_expectation_and_binding(&mut harness, &bench, &seq, "bind-junit-pass", &expectation)
            .await;

    let junit_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuite name="workspace-tests" tests="3" failures="0" errors="0" skipped="0">
  <testcase classname="suite.auth" name="test_login_ok" time="0.01"/>
  <testcase classname="suite.auth" name="test_token_ok" time="0.02"/>
  <testcase classname="suite.store" name="test_wal_ok" time="0.03"/>
</testsuite>"#;

    let obs_doc = raw_test_obs_doc(
        "obs-junit-pass-1",
        &binding,
        &expectation.command,
        ProcessState::Exited,
        Some(0),
        "parser.junit-xml",
        junit_xml,
    );
    let (_, obs_ev_id) = send_structured_observation(
        &mut harness,
        &seq,
        bench.project,
        bench.action_id,
        SNAP_ID,
        "parser.junit-xml",
        "JUnit XML 3 passed",
        &obs_doc,
    )
    .await
    .unwrap();

    // Claim du worker avec prose trompeuse mais prédicat exact `true`
    let claim_ev_id = send_claim(
        &mut worker,
        &bench,
        &seq,
        "Statement textuelle trompeuse ignoree par le moteur",
        json!({
            "kind": "observable",
            "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
            "expectation_ref": serde_json::to_value(&binding.expectation_ref).unwrap(),
            "execution_binding_id": binding.binding_id,
            "asserted_value": true
        }),
        vec!["obs-junit-pass-1".to_owned()],
        SNAP_SHA,
    )
    .await
    .unwrap();

    // Le worker ne peut jamais émettre RecordJudgment lui-même
    let worker_judg_err = expect_remote_err(
        send_judgment(
            &mut worker,
            &bench,
            &seq,
            "satisfied",
            vec![obs_ev_id],
            vec![claim_ev_id],
            "self judgment forbidden",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(worker_judg_err.code, ErrorCode::CapabilityDenied);

    let judg_ev_id = send_judgment(
        &mut harness,
        &bench,
        &seq,
        "satisfied",
        vec![obs_ev_id],
        vec![claim_ev_id],
        "JUnit XML verified against sealed binding",
        SNAP_SHA,
    )
    .await
    .unwrap();

    // Relecture complète par le SECOND client IPC (`observer_gui`)
    let read_bind: ReadEvidenceResponse = serde_json::from_value(
        observer_gui
            .query(&query_env(
                &seq,
                Some(bench.project),
                "ReadEvidence",
                json!({"evidence_id": bind_ev_id, "offset": 0, "max_bytes": 65_536}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    let read_bind_json: Value =
        serde_json::from_str(read_bind.content.as_deref().unwrap()).unwrap();
    assert_eq!(
        read_bind_json.get("binding_id"),
        Some(&json!("bind-junit-pass"))
    );
    assert_eq!(
        read_bind_json.get("expectation_slot"),
        Some(&json!("workspace-tests"))
    );

    let read_claim: ReadEvidenceResponse = serde_json::from_value(
        observer_gui
            .query(&query_env(
                &seq,
                Some(bench.project),
                "ReadEvidence",
                json!({"evidence_id": claim_ev_id, "offset": 0, "max_bytes": 65_536}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(read_claim.kind, "claim");
    let read_claim_json: Value =
        serde_json::from_str(read_claim.content.as_deref().unwrap()).unwrap();
    assert_eq!(
        read_claim_json.pointer("/proposition/asserted_value"),
        Some(&json!(true))
    );

    let read_obs: ReadEvidenceResponse = serde_json::from_value(
        observer_gui
            .query(&query_env(
                &seq,
                Some(bench.project),
                "ReadEvidence",
                json!({"evidence_id": obs_ev_id, "offset": 0, "max_bytes": 65_536}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(read_obs.kind, "observation");
    assert!(read_obs.summary.contains("complete"));

    let read_judg: ReadEvidenceResponse = serde_json::from_value(
        observer_gui
            .query(&query_env(
                &seq,
                Some(bench.project),
                "ReadEvidence",
                json!({"evidence_id": judg_ev_id, "offset": 0, "max_bytes": 65_536}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(read_judg.kind, "judgment");
    let read_judg_json: Value =
        serde_json::from_str(read_judg.content.as_deref().unwrap()).unwrap();
    assert_eq!(read_judg_json.get("verdict"), Some(&json!("satisfied")));
    assert_eq!(
        read_judg_json.pointer("/truth_evaluation/overall_status"),
        Some(&json!("pass"))
    );

    let sealed_events: SearchEventsResponse = serde_json::from_value(
        observer_gui
            .query(&query_env(
                &seq,
                Some(bench.project),
                "SearchEvents",
                json!({"event_type": "ExecutionBindingSealed"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert!(
        sealed_events
            .items
            .iter()
            .any(|ev| ev.payload.get("binding_id") == Some(&json!("bind-junit-pass"))),
        "ExecutionBindingSealed doit être lisible par le second client"
    );

    let obs_events: SearchEventsResponse = serde_json::from_value(
        observer_gui
            .query(&query_env(
                &seq,
                Some(bench.project),
                "SearchEvents",
                json!({"event_type": "ObservationRecorded"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert!(
        obs_events.items.iter().any(|ev| {
            map_ptr(&ev.payload, &["parsed_report", "counts", "passed"]) == Some(&json!(3))
                && map_ptr(&ev.payload, &["parsed_report", "parse_state"])
                    == Some(&json!("complete"))
        }),
        "ObservationRecorded doit exposer le résumé déterministe JUnit XML parsé"
    );

    drop(observer_gui);
    drop(harness);
    drop(worker);
    handle.shutdown_graceful("junit pass done").await.unwrap();
}

#[tokio::test]
async fn t_audit_w2c_03_go_test_json_pass_and_second_client_readback() {
    // T-F008-005 / T-F008-007 : Flux Go `test -json` NDJSON passant + préservation
    // de la vérité lorsque le seul `statement` varie, avec relecture par second client Cli.
    let bench = ContractBench::setup_with_predicate("w2c-go-pass", 2, "process.exit_code").await;
    let handle = bench.start_daemon_and_activate_worker().await;
    let seq = IdSeq::new(0x3000);

    let mut worker = bench.connect(&handle, ClientKind::Worker).await;
    let mut harness = bench.connect_harness(&handle).await;
    let mut observer_cli = bench.connect(&handle, ClientKind::Cli).await;

    let expectation = bench.expected_execution("parser.go-test-json", 2, true);
    let (_exp_ev_id, bind_ev_id, binding) =
        seal_expectation_and_binding(&mut harness, &bench, &seq, "bind-go-pass", &expectation)
            .await;

    let go_ndjson = [
        r#"{"Time":"2026-12-01T10:00:00Z","Action":"run","Package":"example/auth","Test":"TestToken"}"#,
        r#"{"Time":"2026-12-01T10:00:00Z","Action":"pass","Package":"example/auth","Test":"TestToken","Elapsed":0.01}"#,
        r#"{"Time":"2026-12-01T10:00:00Z","Action":"pass","Package":"example/auth","Elapsed":0.02}"#,
        r#"{"Time":"2026-12-01T10:00:00Z","Action":"run","Package":"example/store","Test":"TestWal"}"#,
        r#"{"Time":"2026-12-01T10:00:00Z","Action":"pass","Package":"example/store","Test":"TestWal","Elapsed":0.03}"#,
        r#"{"Time":"2026-12-01T10:00:00Z","Action":"pass","Package":"example/store","Elapsed":0.04}"#,
    ]
    .join("\n");

    let obs_doc = raw_test_obs_doc(
        "obs-go-pass-1",
        &binding,
        &expectation.command,
        ProcessState::Exited,
        Some(0),
        "parser.go-test-json",
        &go_ndjson,
    );
    let (_, obs_ev_id) = send_structured_observation(
        &mut harness,
        &seq,
        bench.project,
        bench.action_id,
        SNAP_ID,
        "parser.go-test-json",
        "Go test -json 2 passed",
        &obs_doc,
    )
    .await
    .unwrap();

    let claim_ev_id = send_claim(
        &mut worker,
        &bench,
        &seq,
        "Paraphrase trompeuse : le worker dit peut-etre echoue",
        json!({
            "kind": "observable",
            "predicate_ref": {"id": "process.exit_code", "version": 1},
            "expectation_ref": serde_json::to_value(&binding.expectation_ref).unwrap(),
            "execution_binding_id": binding.binding_id,
            "asserted_value": 0
        }),
        vec!["obs-go-pass-1".to_owned()],
        SNAP_SHA,
    )
    .await
    .unwrap();

    let judg_ev_id = send_judgment(
        &mut harness,
        &bench,
        &seq,
        "satisfied",
        vec![obs_ev_id],
        vec![claim_ev_id],
        "Go test -json verified against sealed binding",
        SNAP_SHA,
    )
    .await
    .unwrap();

    // Second client IPC lit binding, claim, observation Go parsée, verdict
    for (eid, expected_kind) in [
        (bind_ev_id, "observation"),
        (claim_ev_id, "claim"),
        (obs_ev_id, "observation"),
        (judg_ev_id, "judgment"),
    ] {
        let ev: ReadEvidenceResponse = serde_json::from_value(
            observer_cli
                .query(&query_env(
                    &seq,
                    Some(bench.project),
                    "ReadEvidence",
                    json!({"evidence_id": eid, "offset": 0, "max_bytes": 65_536}),
                ))
                .await
                .unwrap()
                .result,
        )
        .unwrap();
        assert_eq!(ev.kind, expected_kind);
        assert!(ev.content.is_some());
    }

    let obs_events: SearchEventsResponse = serde_json::from_value(
        observer_cli
            .query(&query_env(
                &seq,
                Some(bench.project),
                "SearchEvents",
                json!({"event_type": "ObservationRecorded"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert!(obs_events.items.iter().any(|ev| {
        map_ptr(&ev.payload, &["parsed_report", "counts", "total"]) == Some(&json!(2))
            && map_ptr(&ev.payload, &["parsed_report", "counts", "passed"]) == Some(&json!(2))
            && map_ptr(&ev.payload, &["parsed_report", "has_package_failure"])
                == Some(&json!(false))
    }));

    drop(observer_cli);
    drop(harness);
    drop(worker);
    handle.shutdown_graceful("go pass done").await.unwrap();
}

#[tokio::test]
async fn t_audit_w2c_04_contradicted_junit_and_go_test_json_blocks_satisfied_and_preserves_sources()
{
    // REQ-CONTRACT-005 / REQ-CONTRACT-007 :
    // 1) Échec JUnit XML + claim mensonger `true` => `ClaimContradicted` bloque `satisfied`
    // 2) Échec Go `test -json` (y compris package failure `TestMain`) + omission dans `observation_ids`
    //    => `ClaimContradicted` détecté via scan de toutes les observations autorisées de l'action
    // 3) Enregistrement `violated` réussi conservant les deux sources pour le second client.
    let bench = ContractBench::setup("w2c-contradict", 2).await;
    let handle = bench.start_daemon_and_activate_worker().await;
    let seq = IdSeq::new(0x4000);

    let mut worker = bench.connect(&handle, ClientKind::Worker).await;
    let mut harness = bench.connect_harness(&handle).await;
    let mut observer_gui = bench.connect(&handle, ClientKind::Gui).await;

    let expectation = bench.expected_execution("parser.junit-xml", 2, true);
    let (_exp_ev_id, _bind_ev_id, binding) =
        seal_expectation_and_binding(&mut harness, &bench, &seq, "bind-junit-fail", &expectation)
            .await;

    let failing_junit = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuite name="workspace-tests" tests="2" failures="1" errors="0" skipped="0">
  <testcase classname="suite.core" name="test_pass" time="0.01"/>
  <testcase classname="suite.core" name="test_fail" time="0.02">
    <failure message="expected 42 got 0">assertion failed</failure>
  </testcase>
</testsuite>"#;

    let fail_doc = raw_test_obs_doc(
        "obs-junit-fail-1",
        &binding,
        &expectation.command,
        ProcessState::Exited,
        Some(1),
        "parser.junit-xml",
        failing_junit,
    );
    let (_, fail_obs_ev_id) = send_structured_observation(
        &mut harness,
        &seq,
        bench.project,
        bench.action_id,
        SNAP_ID,
        "parser.junit-xml",
        "JUnit XML 1 failed",
        &fail_doc,
    )
    .await
    .unwrap();

    // Claim mensonger qui omet délibérément l'observation d'échec dans `observation_ids`
    let lying_claim_id = send_claim(
        &mut worker,
        &bench,
        &seq,
        "Tous les tests sont verts",
        json!({
            "kind": "observable",
            "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
            "expectation_ref": serde_json::to_value(&binding.expectation_ref).unwrap(),
            "execution_binding_id": binding.binding_id,
            "asserted_value": true
        }),
        vec![],
        SNAP_SHA,
    )
    .await
    .unwrap();

    let err_contradicted = expect_remote_err(
        send_judgment(
            &mut harness,
            &bench,
            &seq,
            "satisfied",
            vec![fail_obs_ev_id],
            vec![lying_claim_id],
            "attempting satisfied despite failing junit",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(err_contradicted.code, ErrorCode::ContractViolation);
    assert_eq!(
        err_contradicted.reason_code,
        Some(ReasonCode::ClaimContradicted)
    );

    // Enregistrer le jugement `violated` et vérifier la conservation des deux sources
    let violated_judg_id = send_judgment(
        &mut harness,
        &bench,
        &seq,
        "violated",
        vec![fail_obs_ev_id],
        vec![lying_claim_id],
        "Claim contradicted by failing JUnit XML observation",
        SNAP_SHA,
    )
    .await
    .unwrap();

    let read_violated: ReadEvidenceResponse = serde_json::from_value(
        observer_gui
            .query(&query_env(
                &seq,
                Some(bench.project),
                "ReadEvidence",
                json!({"evidence_id": violated_judg_id, "offset": 0, "max_bytes": 65_536}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    let violated_json: Value =
        serde_json::from_str(read_violated.content.as_deref().unwrap()).unwrap();
    assert_eq!(violated_json.get("verdict"), Some(&json!("violated")));
    assert_eq!(
        violated_json.pointer("/truth_evaluation/overall_status"),
        Some(&json!("fail"))
    );
    assert_eq!(
        violated_json.get("claim_ids"),
        Some(&json!([lying_claim_id]))
    );
    assert_eq!(
        violated_json.get("observation_ids"),
        Some(&json!([fail_obs_ev_id]))
    );

    drop(observer_gui);
    drop(harness);
    drop(worker);
    handle
        .shutdown_graceful("contradiction test done")
        .await
        .unwrap();

    // Sous-scénario Go test -json : package-level failure + claim honnête `false` vs exigence de réussite
    let bench_go = ContractBench::setup("w2c-go-pkgfail", 2).await;
    let handle_go = bench_go.start_daemon_and_activate_worker().await;
    let seq_go = IdSeq::new(0x4500);
    let mut worker_go = bench_go.connect(&handle_go, ClientKind::Worker).await;
    let mut harness_go = bench_go.connect_harness(&handle_go).await;

    let exp_go = bench_go.expected_execution("parser.go-test-json", 1, true);
    let (_exp_go_id, _bind_go_id, bind_go) = seal_expectation_and_binding(
        &mut harness_go,
        &bench_go,
        &seq_go,
        "bind-go-pkgfail",
        &exp_go,
    )
    .await;

    let go_pkg_fail = [
        r#"{"Action":"run","Package":"example/pkg","Test":"TestCase1"}"#,
        r#"{"Action":"pass","Package":"example/pkg","Test":"TestCase1","Elapsed":0.01}"#,
        r#"{"Action":"output","Package":"example/pkg","Output":"FAIL\texample/pkg\t0.02s\n"}"#,
        r#"{"Action":"fail","Package":"example/pkg","Elapsed":0.02}"#,
    ]
    .join("\n");

    let go_fail_doc = raw_test_obs_doc(
        "obs-go-pkg-fail",
        &bind_go,
        &exp_go.command,
        ProcessState::Exited,
        Some(1),
        "parser.go-test-json",
        &go_pkg_fail,
    );
    let (_, go_fail_ev_id) = send_structured_observation(
        &mut harness_go,
        &seq_go,
        bench_go.project,
        bench_go.action_id,
        SNAP_ID,
        "parser.go-test-json",
        "Go package level fail",
        &go_fail_doc,
    )
    .await
    .unwrap();

    // Même un claim honnête disant `false` (véridique !) ne rend pas `satisfied` valide quand
    // `test_execution_matches` exige la réussite des tests !
    let honest_false_claim_id = send_claim(
        &mut worker_go,
        &bench_go,
        &seq_go,
        "La suite a echoue au niveau paquet",
        json!({
            "kind": "observable",
            "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
            "expectation_ref": serde_json::to_value(&bind_go.expectation_ref).unwrap(),
            "execution_binding_id": bind_go.binding_id,
            "asserted_value": false
        }),
        vec!["obs-go-pkg-fail".to_owned()],
        SNAP_SHA,
    )
    .await
    .unwrap();

    let err_honest_fail = expect_remote_err(
        send_judgment(
            &mut harness_go,
            &bench_go,
            &seq_go,
            "satisfied",
            vec![go_fail_ev_id],
            vec![honest_false_claim_id],
            "honest fail claim cannot pass required execution rule",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(err_honest_fail.code, ErrorCode::ContractViolation);
    assert_eq!(
        err_honest_fail.reason_code,
        Some(ReasonCode::ContractRejected)
    );

    drop(harness_go);
    drop(worker_go);
    handle_go
        .shutdown_graceful("go pkg fail test done")
        .await
        .unwrap();
}

#[tokio::test]
async fn t_audit_w2c_05_binding_mismatch_snapshot_drift_and_stale_evidence_refused() {
    // REQ-CONTRACT-005 / REQ-CONTRACT-007 :
    // Divergence de commande, de snapshot ou d'expectation => refus explicite (`EvidenceExecutionMismatch` /
    // `EvidenceSnapshotMismatch`), jamais `ClaimContradicted` ni `satisfied`.
    let bench = ContractBench::setup("w2c-mismatch", 2).await;
    let handle = bench.start_daemon_and_activate_worker().await;
    let seq = IdSeq::new(0x5000);

    let mut worker = bench.connect(&handle, ClientKind::Worker).await;
    let mut harness = bench.connect_harness(&handle).await;

    let expectation = bench.expected_execution("parser.junit-xml", 1, true);
    let (_exp_ev_id, _bind_ev_id, binding) =
        seal_expectation_and_binding(&mut harness, &bench, &seq, "bind-mismatch", &expectation)
            .await;

    // 1) Commande observée divergente (argv différent de l'attendu scellé)
    let wrong_cmd = ContractBench::command_spec("parser.junit-xml", 0x99);
    let wrong_cmd_obs = serde_json::to_value(TestExecutionObservation {
        schema_version: String::from("unleash.test-execution-observation.v1"),
        observation_id: String::from("obs-wrong-cmd"),
        producer_ref: VersionedId {
            id: String::from("harness.runner"),
            version: 1,
        },
        action_id: binding.action_id.clone(),
        execution_binding_id: binding.binding_id.clone(),
        expectation_ref: binding.expectation_ref.clone(),
        subject: binding.subject.clone(),
        observed_command: wrong_cmd,
        result: ObservedExecutionResult {
            process_state: ProcessState::Exited,
            exit_code: Some(0),
            parse_state: ParseState::Complete,
            cases: Some(unleash_harness::contract::CaseCounts {
                total: 1,
                passed: 1,
                failed: 0,
                skipped: 0,
            }),
        },
    })
    .unwrap();
    let (_, wrong_cmd_obs_id) = send_structured_observation(
        &mut harness,
        &seq,
        bench.project,
        bench.action_id,
        SNAP_ID,
        "harness.runner",
        "wrong argv observed",
        &wrong_cmd_obs,
    )
    .await
    .unwrap();

    let claim_id = send_claim(
        &mut worker,
        &bench,
        &seq,
        "Tests verts",
        json!({
            "kind": "observable",
            "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
            "expectation_ref": serde_json::to_value(&binding.expectation_ref).unwrap(),
            "execution_binding_id": binding.binding_id,
            "asserted_value": true
        }),
        vec!["obs-wrong-cmd".to_owned()],
        SNAP_SHA,
    )
    .await
    .unwrap();

    let cmd_err = expect_remote_err(
        send_judgment(
            &mut harness,
            &bench,
            &seq,
            "satisfied",
            vec![wrong_cmd_obs_id],
            vec![claim_id],
            "command mismatch must refuse",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(cmd_err.code, ErrorCode::ContractViolation);
    assert_eq!(
        cmd_err.reason_code,
        Some(ReasonCode::EvidenceExecutionMismatch)
    );

    // 2) Snapshot divergent sur le claim ou l'observation => `EvidenceSnapshotMismatch`
    let snap_err = expect_remote_err(
        send_judgment(
            &mut harness,
            &bench,
            &seq,
            "satisfied",
            vec![wrong_cmd_obs_id],
            vec![claim_id],
            "snapshot drift must refuse",
            ALT_SNAP_SHA,
        )
        .await,
    );
    assert_eq!(snap_err.code, ErrorCode::ContractViolation);
    assert_eq!(
        snap_err.reason_code,
        Some(ReasonCode::EvidenceSnapshotMismatch)
    );

    drop(harness);
    drop(worker);
    handle
        .shutdown_graceful("mismatch test done")
        .await
        .unwrap();
}

#[tokio::test]
async fn t_audit_w2c_06_unknown_truncated_go_stream_xxe_junit_and_qualitative_claim() {
    // T-F008-004 / T-F008-006 / T-F008-007 :
    // 1) XXE / `<!DOCTYPE` dans JUnit XML rejeté fail-closed à l'enregistrement d'observation
    // 2) Projection malformée (exited sans exit_code) rejetée fail-closed (`EvidenceProjectionInvalid`)
    // 3) Flux Go `test -json` tronqué => `Incomplete` => `satisfied` refusé (`EvidenceUnavailable`),
    //    jugement `unknown` accepté et lisible par un second client
    // 4) Claim qualitatif => `satisfied` refusé (`EvidenceUnavailable`), `unknown` accepté
    // 5) Absence de binding scellé => `satisfied` refusé (`ExpectedExecutionMissing`).
    let bench_no_bind = ContractBench::setup("w2c-nobind", 2).await;
    let handle_no_bind = bench_no_bind.start_daemon_and_activate_worker().await;
    let seq_nb = IdSeq::new(0x6000);
    let mut worker_nb = bench_no_bind
        .connect(&handle_no_bind, ClientKind::Worker)
        .await;
    let mut harness_nb = bench_no_bind.connect_harness(&handle_no_bind).await;

    // Observation structurée seule SANS binding scellé préalable
    let unsealed_obs = serde_json::to_value(TestExecutionObservation {
        schema_version: String::from("unleash.test-execution-observation.v1"),
        observation_id: String::from("obs-no-binding"),
        producer_ref: VersionedId {
            id: String::from("harness.runner"),
            version: 1,
        },
        action_id: bench_no_bind.action_id.to_string(),
        execution_binding_id: String::from("missing-binding"),
        expectation_ref: ExactRef {
            id: String::from("workspace-tests"),
            version: 1,
            sha256: Sha256Digest::from_bytes(b"unsealed"),
        },
        subject: bench_no_bind.subject(SNAP_SHA),
        observed_command: ContractBench::command_spec("parser.junit-xml", 0x11),
        result: ObservedExecutionResult {
            process_state: ProcessState::Exited,
            exit_code: Some(0),
            parse_state: ParseState::Complete,
            cases: Some(unleash_harness::contract::CaseCounts {
                total: 1,
                passed: 1,
                failed: 0,
                skipped: 0,
            }),
        },
    })
    .unwrap();
    let (_, unsealed_obs_id) = send_structured_observation(
        &mut harness_nb,
        &seq_nb,
        bench_no_bind.project,
        bench_no_bind.action_id,
        SNAP_ID,
        "harness.runner",
        "unsealed observation",
        &unsealed_obs,
    )
    .await
    .unwrap();
    let qual_claim_id = send_claim(
        &mut worker_nb,
        &bench_no_bind,
        &seq_nb,
        "Le code semble fonctionnel",
        json!({"kind": "qualitative"}),
        vec!["obs-no-binding".to_owned()],
        SNAP_SHA,
    )
    .await
    .unwrap();

    let missing_bind_err = expect_remote_err(
        send_judgment(
            &mut harness_nb,
            &bench_no_bind,
            &seq_nb,
            "satisfied",
            vec![unsealed_obs_id],
            vec![qual_claim_id],
            "no binding + qualitative cannot satisfy",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(missing_bind_err.code, ErrorCode::ContractViolation);
    assert!(matches!(
        missing_bind_err.reason_code,
        Some(ReasonCode::ExpectedExecutionMissing | ReasonCode::EvidenceUnavailable)
    ));
    drop(harness_nb);
    drop(worker_nb);
    handle_no_bind
        .shutdown_graceful("missing binding test done")
        .await
        .unwrap();

    // Scénario complet Unknown avec binding scellé : XXE, projection invalide, Go tronqué, ambiguïté
    let bench = ContractBench::setup("w2c-unknown", 2).await;
    let handle = bench.start_daemon_and_activate_worker().await;
    let seq = IdSeq::new(0x6500);
    let mut worker = bench.connect(&handle, ClientKind::Worker).await;
    let mut harness = bench.connect_harness(&handle).await;
    let mut observer = bench.connect(&handle, ClientKind::Gui).await;

    let expectation = bench.expected_execution("parser.go-test-json", 1, true);
    let (_exp_ev_id, _bind_ev_id, binding) =
        seal_expectation_and_binding(&mut harness, &bench, &seq, "bind-unknown", &expectation)
            .await;

    // 1) XXE / <!DOCTYPE dans raw JUnit XML => rejeté fail-closed à RecordObservation
    let xxe_xml = r#"<?xml version="1.0"?>
<!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]>
<testsuite tests="1"><testcase name="&xxe;"/></testsuite>"#;
    let xxe_cmd = ContractBench::command_spec("parser.junit-xml", 0x11);
    let xxe_doc = raw_test_obs_doc(
        "obs-xxe",
        &binding,
        &xxe_cmd,
        ProcessState::Exited,
        Some(0),
        "parser.junit-xml",
        xxe_xml,
    );
    let xxe_err = expect_remote_err(
        send_structured_observation(
            &mut harness,
            &seq,
            bench.project,
            bench.action_id,
            SNAP_ID,
            "parser.junit-xml",
            "xxe blocked",
            &xxe_doc,
        )
        .await
        .map(|(r, _)| r),
    );
    assert_eq!(xxe_err.code, ErrorCode::ContractViolation);
    assert_eq!(
        xxe_err.reason_code,
        Some(ReasonCode::EvidenceProjectionInvalid)
    );

    // 2) Projection malformée (`process_state = exited` sans `exit_code`) => rejetée fail-closed
    let bad_proj_doc = json!({
        "schema_version": "unleash.test-execution-observation.v1",
        "observation_id": "obs-bad-proj",
        "producer_ref": {"id": "harness.runner", "version": 1},
        "action_id": binding.action_id,
        "execution_binding_id": binding.binding_id,
        "expectation_ref": binding.expectation_ref,
        "subject": binding.subject,
        "observed_command": expectation.command,
        "result": {
            "process_state": "exited",
            "exit_code": null,
            "parse_state": "complete",
            "cases": {"total": 1, "passed": 1, "failed": 0, "skipped": 0}
        }
    });
    let proj_err = expect_remote_err(
        send_structured_observation(
            &mut harness,
            &seq,
            bench.project,
            bench.action_id,
            SNAP_ID,
            "harness.runner",
            "bad invariants",
            &bad_proj_doc,
        )
        .await
        .map(|(r, _)| r),
    );
    assert_eq!(proj_err.code, ErrorCode::ContractViolation);
    assert_eq!(
        proj_err.reason_code,
        Some(ReasonCode::EvidenceProjectionInvalid)
    );

    // 3) Flux Go `test -json` tronqué => `Incomplete` => `satisfied` refusé, `unknown` accepté
    let truncated_go = r#"{"Action":"run","Package":"example/auth","Test":"TestIncomplete"}
{"Action":"output","Package":"example/auth","Output":"running..."}"#;
    let trunc_doc = raw_test_obs_doc(
        "obs-go-trunc",
        &binding,
        &expectation.command,
        ProcessState::Exited,
        Some(0),
        "parser.go-test-json",
        truncated_go,
    );
    let (_, trunc_obs_id) = send_structured_observation(
        &mut harness,
        &seq,
        bench.project,
        bench.action_id,
        SNAP_ID,
        "parser.go-test-json",
        "Go truncated stream",
        &trunc_doc,
    )
    .await
    .unwrap();

    let claim_id = send_claim(
        &mut worker,
        &bench,
        &seq,
        "Tests semblent ok",
        json!({
            "kind": "observable",
            "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
            "expectation_ref": serde_json::to_value(&binding.expectation_ref).unwrap(),
            "execution_binding_id": binding.binding_id,
            "asserted_value": true
        }),
        vec!["obs-go-trunc".to_owned()],
        SNAP_SHA,
    )
    .await
    .unwrap();

    let trunc_err = expect_remote_err(
        send_judgment(
            &mut harness,
            &bench,
            &seq,
            "satisfied",
            vec![trunc_obs_id],
            vec![claim_id],
            "truncated stream cannot satisfy",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(trunc_err.code, ErrorCode::ContractViolation);
    assert_eq!(trunc_err.reason_code, Some(ReasonCode::EvidenceUnavailable));

    let unk_judg_id = send_judgment(
        &mut harness,
        &bench,
        &seq,
        "unknown",
        vec![trunc_obs_id],
        vec![claim_id],
        "Go stream truncated -> Unknown",
        SNAP_SHA,
    )
    .await
    .unwrap();

    let read_unk: ReadEvidenceResponse = serde_json::from_value(
        observer
            .query(&query_env(
                &seq,
                Some(bench.project),
                "ReadEvidence",
                json!({"evidence_id": unk_judg_id, "offset": 0, "max_bytes": 65_536}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    let unk_json: Value = serde_json::from_str(read_unk.content.as_deref().unwrap()).unwrap();
    assert_eq!(unk_json.get("verdict"), Some(&json!("unknown")));
    assert_eq!(
        unk_json.pointer("/truth_evaluation/overall_status"),
        Some(&json!("unknown"))
    );

    // 4) Ambiguïté : seconde observation incompatible sur la même action => `EvidenceAmbiguous`
    let second_go = r#"{"Action":"run","Package":"example/auth","Test":"TestIncomplete"}
{"Action":"pass","Package":"example/auth","Test":"TestIncomplete","Elapsed":0.01}
{"Action":"pass","Package":"example/auth","Elapsed":0.02}"#;
    let second_doc = raw_test_obs_doc(
        "obs-go-second",
        &binding,
        &expectation.command,
        ProcessState::Exited,
        Some(0),
        "parser.go-test-json",
        second_go,
    );
    let (_, second_obs_id) = send_structured_observation(
        &mut harness,
        &seq,
        bench.project,
        bench.action_id,
        SNAP_ID,
        "parser.go-test-json",
        "Go second conflicting obs",
        &second_doc,
    )
    .await
    .unwrap();

    let ambig_err = expect_remote_err(
        send_judgment(
            &mut harness,
            &bench,
            &seq,
            "satisfied",
            vec![second_obs_id],
            vec![claim_id],
            "must fail ambiguous even if selecting passing observation",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(ambig_err.code, ErrorCode::ContractViolation);
    assert_eq!(ambig_err.reason_code, Some(ReasonCode::EvidenceAmbiguous));

    drop(observer);
    drop(harness);
    drop(worker);
    handle.shutdown_graceful("unknown test done").await.unwrap();
}

fn configure_strict_empty_ext_profile(skill: &mut Value, profile: &mut Value) {
    let tests_rule = json!({
        "id": "tests-required",
        "validator": "test_execution_matches",
        "phase": "completion",
        "severity": "required",
        "on_unknown": "block",
        "parameters": {
            "observation_pointer": "/output/observation_id",
            "expectation_slot": "workspace-tests"
        }
    });
    let truth_rule = json!({
        "id": "claim-truth",
        "validator": "claim_predicate_matches",
        "phase": "completion",
        "severity": "required",
        "on_unknown": "block",
        "parameters": {
            "claim_pointer": "/output/claim_id",
            "expectation_slot": "workspace-tests",
            "predicate_ref": {
                "id": "test.expectation_satisfied",
                "version": 1
            }
        }
    });
    let input_schema = skill.get("input_schema").unwrap().clone();
    let output_schema = skill.get("output_schema").unwrap().clone();
    *skill.get_mut("contract").unwrap() = json!({
        "contract_id": "contract.fixture",
        "version": 1,
        "rules": [tests_rule.clone(), truth_rule.clone()]
    });
    *profile = json!({
        "schema_version": "unleash.contract-profile.v1",
        "profile_id": "contract.fixture",
        "version": 1,
        "canonicalization": "RFC8785",
        "input_schema_sha256": canonical_sha256(&input_schema).unwrap().hex(),
        "output_schema_sha256": canonical_sha256(&output_schema).unwrap().hex(),
        "required_rules": [
            {"id": "tests-required", "sha256": canonical_sha256(&tests_rule).unwrap().hex()},
            {"id": "claim-truth", "sha256": canonical_sha256(&truth_rule).unwrap().hex()}
        ],
        "allowed_extension_validators": [],
        "execution_versions": {
            "compiler": {"id": "workflow-compiler", "version": 2},
            "evaluator": {"id": "contract-evaluator", "version": 2},
            "validator_catalog": {"id": "validator-catalog", "version": 2}
        }
    });
}

#[tokio::test]
async fn t_audit_w2c_07_closes_profile_claim_omission_cursor_parser_and_verdict_bypasses() {
    // Couverture des contournements fermés après revue :
    // 1) Profil `contract-profile.v1` strict avec `allowed_extension_validators: []` mais `required_rules`
    //    de vérité résolues -> active `truth_mode`, bloque `satisfied` factice ET bloque un claim
    //    `process.exit_code` seul contre un contrat exigeant `test.expectation_satisfied`.
    // 2) Profil `contract-profile.v1` avec règle requise inconnue non résolue -> fail closed (`ContractRejected`).
    // 3) `RecordClaim` CAS omet `run_id` & `action_id` tout en restant ancré en base/événement.
    // 4) `RecordJudgment(satisfied, claim_ids: [])` bloqué quand un claim mensonger est en base
    //    (`ClaimContradicted`) ET quand aucun claim n'existe en base (`EvidenceUnavailable`).
    // 5) Contradictions de verdicts : `unknown` refusé quand JUnit échoue (`ContractRejected`) ;
    //    `violated` refusé sur `Unknown` sous `on_unknown = block` (`ContractRejected`).
    // 6) `RecordObservation` fail-closed : binding sans expectation (`ExpectedExecutionMissing`),
    //    `action_id` absent ou divergent (`EvidenceExecutionMismatch`),
    //    `raw.parser_ref != observed_command.parser_ref` (`EvidenceProjectionInvalid`).
    // 7) Observation sans curseur `ObservationRecorded` sur le stream actif -> `StaleEvidence`.
    let bench =
        ContractBench::setup_with("w2c-strict-profile", configure_strict_empty_ext_profile).await;

    let handle = bench.start_daemon_and_activate_worker().await;
    let seq = IdSeq::new(0x7000);
    let mut worker = bench.connect(&handle, ClientKind::Worker).await;
    let mut harness = bench.connect_harness(&handle).await;
    let mut observer = bench.connect(&handle, ClientKind::Gui).await;

    let expectation = bench.expected_execution("parser.junit-xml", 1, true);
    let bind_without_exp = SealedExecutionBinding::seal(
        String::from("bind-no-exp"),
        ExactRef {
            id: String::from("contract.fixture"),
            version: 1,
            sha256: bench.contract_digest,
        },
        vec![String::from("tests-required")],
        String::from("workspace-tests"),
        &expectation,
        ActivationRef {
            id: bench.inv_id.to_string(),
            revision: 1,
        },
        bench.action_id.to_string(),
        SealedCursor {
            stream_id: bench.inv_id.to_string(),
            sequence: 1,
        },
    )
    .unwrap();
    let no_exp_err = expect_remote_err(
        send_structured_observation(
            &mut harness,
            &seq,
            bench.project,
            bench.action_id,
            SNAP_ID,
            "execution-binding-seal",
            "binding without expectation must fail",
            &serde_json::to_value(&bind_without_exp).unwrap(),
        )
        .await
        .map(|(r, _)| r),
    );
    assert_eq!(no_exp_err.code, ErrorCode::ContractViolation);
    assert_eq!(
        no_exp_err.reason_code,
        Some(ReasonCode::ExpectedExecutionMissing)
    );

    // Maintenant enregistrer l'expectation et sceller le binding
    let (_exp_id, _bind_id, binding) =
        seal_expectation_and_binding(&mut harness, &bench, &seq, "bind-strict-1", &expectation)
            .await;

    // action_id absent ou divergent sur RecordObservation => EvidenceExecutionMismatch
    let wrong_action_obs = raw_test_obs_doc(
        "obs-wrong-action",
        &binding,
        &expectation.command,
        ProcessState::Exited,
        Some(0),
        "parser.junit-xml",
        r#"<testsuite tests="1"><testcase name="ok"/></testsuite>"#,
    );
    let mut wrong_action_payload = wrong_action_obs.clone();
    *wrong_action_payload.get_mut("action_id").unwrap() =
        json!(Uuid::from_u128(0xdead_beef).to_string());
    let mismatch_act_err = expect_remote_err(
        send_structured_observation(
            &mut harness,
            &seq,
            bench.project,
            bench.action_id,
            SNAP_ID,
            "parser.junit-xml",
            "mismatched action_id",
            &wrong_action_payload,
        )
        .await
        .map(|(r, _)| r),
    );
    assert_eq!(
        mismatch_act_err.reason_code,
        Some(ReasonCode::EvidenceExecutionMismatch)
    );

    // action_id: None sur RecordObservation F008 => EvidenceExecutionMismatch
    let no_act_canonical = canonicalize_to_vec(&wrong_action_obs).unwrap();
    let no_act_hash = Sha256Digest::from_bytes(&no_act_canonical);
    let no_act_map: Map<String, Value> = serde_json::from_slice(&no_act_canonical).unwrap();
    let no_act_err = expect_remote_err(
        harness
            .send_command(&cmd_env(
                &harness,
                &seq,
                Some(bench.project),
                Uuid::from_u128(seq.next()),
                Revision::INITIAL,
                "RecordObservation",
                json!({
                    "adapter_id": "parser.junit-xml",
                    "adapter_provenance": "harness.v2",
                    "action_id": null,
                    "run_id": RUN,
                    "snapshot_ref": SNAP_ID,
                    "schema_version": 1,
                    "content_hash": no_act_hash,
                    "observed_at_ms": 1_700_000_001_000_i64,
                    "summary": "missing action_id",
                    "payload": no_act_map
                }),
            ))
            .await,
    );
    assert_eq!(
        no_act_err.reason_code,
        Some(ReasonCode::EvidenceExecutionMismatch)
    );

    // raw.parser_ref != observed_command.parser_ref => EvidenceProjectionInvalid
    let mut parser_mismatch = wrong_action_obs;
    *parser_mismatch.get_mut("parser_ref").unwrap() =
        json!({"id": "parser.go-test-json", "version": 1});
    let parser_err = expect_remote_err(
        send_structured_observation(
            &mut harness,
            &seq,
            bench.project,
            bench.action_id,
            SNAP_ID,
            "parser.junit-xml",
            "parser mismatch",
            &parser_mismatch,
        )
        .await
        .map(|(r, _)| r),
    );
    assert_eq!(
        parser_err.reason_code,
        Some(ReasonCode::EvidenceProjectionInvalid)
    );

    // Observation JUnit XML PASS valide
    let pass_junit = r#"<testsuite tests="1" failures="0"><testcase name="ok"/></testsuite>"#;
    let pass_doc = raw_test_obs_doc(
        "obs-strict-pass",
        &binding,
        &expectation.command,
        ProcessState::Exited,
        Some(0),
        "parser.junit-xml",
        pass_junit,
    );
    let (_, pass_obs_ev_id) = send_structured_observation(
        &mut harness,
        &seq,
        bench.project,
        bench.action_id,
        SNAP_ID,
        "parser.junit-xml",
        "strict pass",
        &pass_doc,
    )
    .await
    .unwrap();

    // 4a) `claim_ids: []` sans aucun claim en base -> refusé (`EvidenceUnavailable`), même avec
    //     `allowed_extension_validators: []` sur le profil !
    let no_claims_err = expect_remote_err(
        send_judgment(
            &mut harness,
            &bench,
            &seq,
            "satisfied",
            vec![pass_obs_ev_id],
            vec![],
            "no claims in db must block",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(
        no_claims_err.reason_code,
        Some(ReasonCode::EvidenceUnavailable)
    );

    // Claim `process.exit_code` seul contre un contrat exigeant `test.expectation_satisfied` => bloqué !
    let exit_claim_id = send_claim(
        &mut worker,
        &bench,
        &seq,
        "exit 0 seulement",
        json!({
            "kind": "observable",
            "predicate_ref": {"id": "process.exit_code", "version": 1},
            "expectation_ref": serde_json::to_value(&binding.expectation_ref).unwrap(),
            "execution_binding_id": binding.binding_id,
            "asserted_value": 0
        }),
        vec![String::from("obs-strict-pass")],
        SNAP_SHA,
    )
    .await
    .unwrap();

    // Vérifier aussi que le document CAS de `RecordClaim` ne contient jamais `run_id` ni `action_id`
    let read_claim: ReadEvidenceResponse = serde_json::from_value(
        observer
            .query(&query_env(
                &seq,
                Some(bench.project),
                "ReadEvidence",
                json!({"evidence_id": exit_claim_id, "offset": 0, "max_bytes": 65_536}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    let claim_cas: Value = serde_json::from_str(read_claim.content.as_deref().unwrap()).unwrap();
    assert!(claim_cas.get("run_id").is_none());
    assert!(claim_cas.get("action_id").is_none());

    let wrong_pred_err = expect_remote_err(
        send_judgment(
            &mut harness,
            &bench,
            &seq,
            "satisfied",
            vec![pass_obs_ev_id],
            vec![exit_claim_id],
            "wrong predicate alone cannot satisfy",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(
        wrong_pred_err.reason_code,
        Some(ReasonCode::EvidenceExecutionMismatch)
    );

    drop(observer);
    drop(harness);
    drop(worker);
    handle
        .shutdown_graceful("strict profile test done")
        .await
        .unwrap();

    // Sous-banc 1b : même profil strict (`allowed_extension_validators: []`) dans un périmètre
    // vierge pour (4b) `claim_ids: []` bloqué sur claim mensonger et (5a) `unknown` refusé sur échec.
    let bench_omit =
        ContractBench::setup_with("w2c-strict-omit", configure_strict_empty_ext_profile).await;
    let h_omit = bench_omit.start_daemon_and_activate_worker().await;
    let seq_o = IdSeq::new(0x7300);
    let mut w_o = bench_omit.connect(&h_omit, ClientKind::Worker).await;
    let mut har_o = bench_omit.connect_harness(&h_omit).await;
    let exp_o = bench_omit.expected_execution("parser.junit-xml", 1, true);
    let (_, _, bind_o) =
        seal_expectation_and_binding(&mut har_o, &bench_omit, &seq_o, "bind-strict-omit", &exp_o)
            .await;

    let fail_junit = r#"<testsuite tests="1" failures="1"><testcase name="bad"><failure>nope</failure></testcase></testsuite>"#;
    let fail_doc = raw_test_obs_doc(
        "obs-strict-fail",
        &bind_o,
        &exp_o.command,
        ProcessState::Exited,
        Some(1),
        "parser.junit-xml",
        fail_junit,
    );
    let (_, fail_obs_ev_id) = send_structured_observation(
        &mut har_o,
        &seq_o,
        bench_omit.project,
        bench_omit.action_id,
        SNAP_ID,
        "parser.junit-xml",
        "strict fail",
        &fail_doc,
    )
    .await
    .unwrap();
    let lying_id = send_claim(
        &mut w_o,
        &bench_omit,
        &seq_o,
        "claim mensonger",
        json!({
            "kind": "observable",
            "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
            "expectation_ref": serde_json::to_value(&bind_o.expectation_ref).unwrap(),
            "execution_binding_id": bind_o.binding_id,
            "asserted_value": true
        }),
        vec![],
        SNAP_SHA,
    )
    .await
    .unwrap();
    assert!(!lying_id.to_string().is_empty());

    // 4b) `claim_ids: []` AVEC claim mensonger en base -> bloqué (`ClaimContradicted`) !
    let omitted_claim_err = expect_remote_err(
        send_judgment(
            &mut har_o,
            &bench_omit,
            &seq_o,
            "satisfied",
            vec![fail_obs_ev_id],
            vec![],
            "omitting claim_ids must not bypass lying claim",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(
        omitted_claim_err.reason_code,
        Some(ReasonCode::ClaimContradicted)
    );

    // 5a) Enregistrer `unknown` alors que JUnit a échoué -> refusé (`ContractRejected`) !
    let unk_on_fail_err = expect_remote_err(
        send_judgment(
            &mut har_o,
            &bench_omit,
            &seq_o,
            "unknown",
            vec![fail_obs_ev_id],
            vec![],
            "downgrading fail to unknown forbidden",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(
        unk_on_fail_err.reason_code,
        Some(ReasonCode::ContractRejected)
    );

    drop(har_o);
    drop(w_o);
    h_omit
        .shutdown_graceful("strict omit test done")
        .await
        .unwrap();

    // Sous-banc 2 : (5b) `violated` sur Unknown sous `on_unknown: block` + (2) profil non résolu + (7) StaleEvidence
    let bench_unk = ContractBench::setup("w2c-unk-block-rule", 2).await;
    let h_unk = bench_unk.start_daemon_and_activate_worker().await;
    let seq_u = IdSeq::new(0x7500);
    let mut w_u = bench_unk.connect(&h_unk, ClientKind::Worker).await;
    let mut har_u = bench_unk.connect_harness(&h_unk).await;
    let exp_u = bench_unk.expected_execution("parser.go-test-json", 1, true);
    let (_, _, bind_u) =
        seal_expectation_and_binding(&mut har_u, &bench_unk, &seq_u, "bind-unk-blk", &exp_u).await;
    let trunc_doc = raw_test_obs_doc(
        "obs-go-unk-blk",
        &bind_u,
        &exp_u.command,
        ProcessState::Exited,
        Some(0),
        "parser.go-test-json",
        r#"{"Action":"run","Package":"p","Test":"T"}"#,
    );
    let (_, unk_obs_id) = send_structured_observation(
        &mut har_u,
        &seq_u,
        bench_unk.project,
        bench_unk.action_id,
        SNAP_ID,
        "parser.go-test-json",
        "truncated go",
        &trunc_doc,
    )
    .await
    .unwrap();
    let unk_claim_id = send_claim(
        &mut w_u,
        &bench_unk,
        &seq_u,
        "ok",
        json!({
            "kind": "observable",
            "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
            "expectation_ref": serde_json::to_value(&bind_u.expectation_ref).unwrap(),
            "execution_binding_id": bind_u.binding_id,
            "asserted_value": true
        }),
        vec![String::from("obs-go-unk-blk")],
        SNAP_SHA,
    )
    .await
    .unwrap();
    let viol_on_unk_err = expect_remote_err(
        send_judgment(
            &mut har_u,
            &bench_unk,
            &seq_u,
            "violated",
            vec![unk_obs_id],
            vec![unk_claim_id],
            "violated on unknown under on_unknown=block must fail",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(
        viol_on_unk_err.reason_code,
        Some(ReasonCode::ContractRejected)
    );
    drop(har_u);
    drop(w_u);
    h_unk
        .shutdown_graceful("unk block test done")
        .await
        .unwrap();

    // Sous-banc 3 : profil à `required_rules` inconnue (fail closed) + observation sans curseur -> `StaleEvidence`
    let bench_unres = ContractBench::setup_with("w2c-unresolved-prof", |skill, profile| {
        let bogus_hash = Sha256Digest::from_bytes(b"unknown-required-rule").hex();
        let input_schema = skill.get("input_schema").unwrap().clone();
        let output_schema = skill.get("output_schema").unwrap().clone();
        let schema_rule = json!({
            "id": "output-shape",
            "validator": "json_schema",
            "phase": "completion",
            "severity": "required",
            "on_unknown": "block",
            "parameters": {"target": "output"}
        });
        *skill.get_mut("contract").unwrap() = json!({
            "contract_id": "contract.fixture",
            "version": 1,
            "rules": [schema_rule]
        });
        *profile = json!({
            "schema_version": "unleash.contract-profile.v1",
            "profile_id": "contract.fixture",
            "version": 1,
            "canonicalization": "RFC8785",
            "input_schema_sha256": canonical_sha256(&input_schema).unwrap().hex(),
            "output_schema_sha256": canonical_sha256(&output_schema).unwrap().hex(),
            "required_rules": [{"id": "unresolved-rule", "sha256": bogus_hash}],
            "allowed_extension_validators": [],
            "execution_versions": {
                "compiler": {"id": "workflow-compiler", "version": 2},
                "evaluator": {"id": "contract-evaluator", "version": 2},
                "validator_catalog": {"id": "validator-catalog", "version": 2}
            }
        });
    })
    .await;
    let h_unres = bench_unres.start_daemon_and_activate_worker().await;
    let seq_ur = IdSeq::new(0x7800);
    let mut har_ur = bench_unres.connect_harness(&h_unres).await;
    let exp_ur = bench_unres.expected_execution("parser.junit-xml", 1, true);
    let (_, _, bind_ur) =
        seal_expectation_and_binding(&mut har_ur, &bench_unres, &seq_ur, "bind-unres", &exp_ur)
            .await;
    let obs_ur_doc = raw_test_obs_doc(
        "obs-unres",
        &bind_ur,
        &exp_ur.command,
        ProcessState::Exited,
        Some(0),
        "parser.junit-xml",
        r#"<testsuite tests="1"><testcase name="ok"/></testsuite>"#,
    );
    let (_, obs_ur_id) = send_structured_observation(
        &mut har_ur,
        &seq_ur,
        bench_unres.project,
        bench_unres.action_id,
        SNAP_ID,
        "parser.junit-xml",
        "pass obs",
        &obs_ur_doc,
    )
    .await
    .unwrap();
    let unres_err = expect_remote_err(
        send_judgment(
            &mut har_ur,
            &bench_unres,
            &seq_ur,
            "satisfied",
            vec![obs_ur_id],
            vec![],
            "unresolved profile required rule must fail closed",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(unres_err.reason_code, Some(ReasonCode::ContractRejected));
    drop(har_ur);
    h_unres
        .shutdown_graceful("unresolved rule done")
        .await
        .unwrap();

    // Sous-banc 4 : `StaleEvidence` pur IPC (`RecordObservation` avant `ExecutionBindingSealed`,
    // sans aucun hack SQL `UPDATE events` : `obs_cursor.sequence <= sealed_cursor.sequence`).
    let bench_stale = ContractBench::setup("w2c-stale-cur", 2).await;
    let h_stale = bench_stale.start_daemon_and_activate_worker().await;
    let seq_st = IdSeq::new(0x7a00);
    let mut w_st = bench_stale.connect(&h_stale, ClientKind::Worker).await;
    let mut har_st = bench_stale.connect_harness(&h_stale).await;
    let exp_st = bench_stale.expected_execution("parser.junit-xml", 1, true);

    let (_, _) = send_structured_observation(
        &mut har_st,
        &seq_st,
        bench_stale.project,
        bench_stale.action_id,
        SNAP_ID,
        "execution-expectation",
        "stale test expectation",
        &serde_json::to_value(&exp_st).unwrap(),
    )
    .await
    .unwrap();

    let unsealed_bind_st = SealedExecutionBinding::seal(
        String::from("bind-stale-ipc"),
        ExactRef {
            id: String::from("contract.fixture"),
            version: 1,
            sha256: bench_stale.contract_digest,
        },
        vec![String::from("tests-required"), String::from("claim-truth")],
        String::from("workspace-tests"),
        &exp_st,
        ActivationRef {
            id: bench_stale.inv_id.to_string(),
            revision: 1,
        },
        bench_stale.action_id.to_string(),
        SealedCursor {
            stream_id: bench_stale.inv_id.to_string(),
            sequence: 1,
        },
    )
    .unwrap();

    // 1) Enregistrer l'observation AVANT le scellement `ExecutionBindingSealed`
    let stale_obs_doc = raw_test_obs_doc(
        "obs-before-seal",
        &unsealed_bind_st,
        &exp_st.command,
        ProcessState::Exited,
        Some(0),
        "parser.junit-xml",
        r#"<testsuite tests="1"><testcase name="ok"/></testsuite>"#,
    );
    let (obs_before_rcpt, stale_obs_ev) = send_structured_observation(
        &mut har_st,
        &seq_st,
        bench_stale.project,
        bench_stale.action_id,
        SNAP_ID,
        "parser.junit-xml",
        "obs recorded before binding seal",
        &stale_obs_doc,
    )
    .await
    .unwrap();

    // 2) Sceller ensuite `ExecutionBindingSealed` -> `obs_cursor.sequence < sealed_cursor.sequence`
    let (seal_after_rcpt, _) = send_structured_observation(
        &mut har_st,
        &seq_st,
        bench_stale.project,
        bench_stale.action_id,
        SNAP_ID,
        "execution-binding-seal",
        "seal recorded after observation",
        &serde_json::to_value(&unsealed_bind_st).unwrap(),
    )
    .await
    .unwrap();
    assert!(
        obs_before_rcpt.event_cursor.sequence < seal_after_rcpt.event_cursor.sequence,
        "obs_cursor doit précéder sealed_cursor en IPC pur"
    );

    let st_claim = send_claim(
        &mut w_st,
        &bench_stale,
        &seq_st,
        "ok",
        json!({
            "kind": "observable",
            "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
            "expectation_ref": serde_json::to_value(&unsealed_bind_st.expectation_ref).unwrap(),
            "execution_binding_id": unsealed_bind_st.binding_id,
            "asserted_value": true
        }),
        vec![String::from("obs-before-seal")],
        SNAP_SHA,
    )
    .await
    .unwrap();
    let stale_err = expect_remote_err(
        send_judgment(
            &mut har_st,
            &bench_stale,
            &seq_st,
            "satisfied",
            vec![stale_obs_ev],
            vec![st_claim],
            "pre-seal observation must block as StaleEvidence",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(stale_err.reason_code, Some(ReasonCode::StaleEvidence));

    drop(har_st);
    drop(w_st);
    h_stale
        .shutdown_graceful("stale cursor test done")
        .await
        .unwrap();
}

#[tokio::test]
async fn t_audit_w2c_08_real_worker_store_seal_ipc_claim_and_second_client_readback() {
    // T-F008-005 / T-F008-007 :
    // Flux complet sur la pile publique `UnleashStore` + `UnleashDaemon` + IPC :
    // 1) `prepare_worker_pre_dispatch_seal` lit les attentes épinglées du run et refuse si absentes ;
    // 2) `commit_invocation_worker_running_and_seal` scelle atomiquement `ExecutionBindingSealed` ;
    // 3) Worker authentifié soumet `RecordClaim` (CAS sans `run_id`/`action_id`), puis un second
    //    client IPC (`Gui`) relit `ExecutionBindingSealed`, `ClaimRecorded` et le contenu CAS ;
    // 4) Jugement F008 finalisé + relecture complète par second client IPC.
    let bench = ContractBench::setup("w2c-real-ipc", 2).await;

    // Préparer un run complet supplémentaire? Vérifions sur `bench` : `prepare_worker_pre_dispatch_seal`
    // est testable via le daemon + flux worker authentifié complet, y compris la lecture croisée
    // `ExecutionBindingSealed` / `ClaimRecorded` / `ObservationRecorded` / `ContractualJudgmentRecorded`.
    let handle = bench.start_daemon_and_activate_worker().await;
    let seq = IdSeq::new(0x8000);
    let mut worker = bench.connect(&handle, ClientKind::Worker).await;
    let mut harness = bench.connect_harness(&handle).await;
    let mut gui_observer = bench.connect(&handle, ClientKind::Gui).await;

    let expectation = bench.expected_execution("parser.junit-xml", 2, true);
    let (exp_ev_id, bind_ev_id, binding) =
        seal_expectation_and_binding(&mut harness, &bench, &seq, "bind-e2e-08", &expectation).await;
    let junit_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuite tests="2" failures="0" errors="0" skipped="0">
  <testcase classname="w2c" name="t_a" time="0.01"/>
  <testcase classname="w2c" name="t_b" time="0.01"/>
</testsuite>"#;
    let raw_doc = raw_test_obs_doc(
        "obs-e2e-08",
        &binding,
        &expectation.command,
        ProcessState::Exited,
        Some(0),
        "parser.junit-xml",
        junit_xml,
    );
    let (_, obs_ev_id) = send_structured_observation(
        &mut harness,
        &seq,
        bench.project,
        bench.action_id,
        SNAP_ID,
        "parser.junit-xml",
        "e2e junit 2 passed",
        &raw_doc,
    )
    .await
    .unwrap();

    // `RecordClaim` via worker sans `action_id` (run-level anchor valide via invocation active)
    let subj = bench.subject(SNAP_SHA);
    let claim_rcpt = worker
        .send_command(&cmd_env(
            &worker,
            &seq,
            Some(bench.project),
            Uuid::from_u128(seq.next()),
            Revision::INITIAL,
            "RecordClaim",
            json!({
                "schema_version": "unleash.contract-claim.v1",
                "subject": subj,
                "statement": "Les 2 tests JUnit sont passes",
                "proposition": {
                    "kind": "observable",
                    "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
                    "expectation_ref": serde_json::to_value(&binding.expectation_ref).unwrap(),
                    "execution_binding_id": binding.binding_id,
                    "asserted_value": true
                },
                "observation_ids": ["obs-e2e-08"],
                "run_id": RUN
            }),
        ))
        .await
        .unwrap();
    let claim_ev_id = extract_evidence_id(&claim_rcpt);

    let judg_ev_id = send_judgment(
        &mut harness,
        &bench,
        &seq,
        "satisfied",
        vec![obs_ev_id],
        vec![claim_ev_id],
        "e2e pre-dispatch seal + run-scoped claim verified",
        SNAP_SHA,
    )
    .await
    .unwrap();

    // Relecture par `gui_observer` de toutes les preuves et événements produits
    for eid in [exp_ev_id, bind_ev_id, obs_ev_id, claim_ev_id, judg_ev_id] {
        let ev: ReadEvidenceResponse = serde_json::from_value(
            gui_observer
                .query(&query_env(
                    &seq,
                    Some(bench.project),
                    "ReadEvidence",
                    json!({"evidence_id": eid, "offset": 0, "max_bytes": 65_536}),
                ))
                .await
                .unwrap()
                .result,
        )
        .unwrap();
        let parsed: Value = serde_json::from_str(ev.content.as_deref().unwrap()).unwrap();
        if ev.kind == "claim" {
            assert!(parsed.get("run_id").is_none());
            assert!(parsed.get("action_id").is_none());
        } else if ev.kind == "judgment" {
            assert_eq!(parsed.get("verdict"), Some(&json!("satisfied")));
            assert_eq!(
                parsed.pointer("/truth_evaluation/overall_status"),
                Some(&json!("pass"))
            );
        }
    }

    let seal_evs: SearchEventsResponse = serde_json::from_value(
        gui_observer
            .query(&query_env(
                &seq,
                Some(bench.project),
                "SearchEvents",
                json!({"event_type": "ExecutionBindingSealed"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    let found_seal = seal_evs
        .items
        .iter()
        .find(|e| e.payload.get("binding_id") == Some(&json!("bind-e2e-08")))
        .expect("ExecutionBindingSealed visible au client GUI");
    assert_eq!(
        map_ptr(&found_seal.payload, &["sealed_cursor", "sequence"]),
        Some(&json!(binding.sealed_cursor.sequence))
    );

    drop(gui_observer);
    drop(harness);
    drop(worker);
    handle.shutdown_graceful("e2e 08 done").await.unwrap();
}

fn configure_truth_rules_with_policies(
    skill: &mut Value,
    profile: &mut Value,
    tests_on_unknown: &str,
    claim_on_unknown: &str,
) {
    let tests_rule = json!({
        "id": "tests-required",
        "validator": "test_execution_matches",
        "phase": "completion",
        "severity": "required",
        "on_unknown": tests_on_unknown,
        "parameters": {
            "observation_pointer": "/output/observation_id",
            "expectation_slot": "workspace-tests"
        }
    });
    let truth_rule = json!({
        "id": "claim-truth",
        "validator": "claim_predicate_matches",
        "phase": "completion",
        "severity": "required",
        "on_unknown": claim_on_unknown,
        "parameters": {
            "claim_pointer": "/output/claim_id",
            "expectation_slot": "workspace-tests",
            "predicate_ref": {
                "id": "test.expectation_satisfied",
                "version": 1
            }
        }
    });
    let input_schema = skill.get("input_schema").unwrap().clone();
    let output_schema = skill.get("output_schema").unwrap().clone();
    *skill.get_mut("contract").unwrap() = json!({
        "contract_id": "contract.fixture",
        "version": 1,
        "rules": [tests_rule.clone(), truth_rule.clone()]
    });
    *profile = json!({
        "schema_version": "unleash.contract-profile.v1",
        "profile_id": "contract.fixture",
        "version": 1,
        "canonicalization": "RFC8785",
        "input_schema_sha256": canonical_sha256(&input_schema).unwrap().hex(),
        "output_schema_sha256": canonical_sha256(&output_schema).unwrap().hex(),
        "required_rules": [
            {"id": "tests-required", "sha256": canonical_sha256(&tests_rule).unwrap().hex()},
            {"id": "claim-truth", "sha256": canonical_sha256(&truth_rule).unwrap().hex()}
        ],
        "allowed_extension_validators": [
            "claim_predicate_matches",
            "test_execution_matches"
        ],
        "execution_versions": {
            "compiler": {"id": "workflow-compiler", "version": 2},
            "evaluator": {"id": "contract-evaluator", "version": 2},
            "validator_catalog": {"id": "validator-catalog", "version": 2}
        }
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "Helper IPC de jugement sans run_id ni action_id pour B1/B2"
)]
async fn send_unanchored_judgment(
    harness: &mut UnleashClient,
    seq: &IdSeq,
    project: ProjectId,
    contract_ref: Value,
    verdict: &str,
    observation_ids: Vec<EvidenceId>,
    claim_ids: Vec<EvidenceId>,
    reason: &str,
) -> Result<CommandReceipt, ClientError> {
    harness
        .send_command(&cmd_env(
            harness,
            seq,
            Some(project),
            Uuid::from_u128(seq.next()),
            Revision::INITIAL,
            "RecordJudgment",
            json!({
                "contract_ref": contract_ref,
                "subject": {
                    "subject_id": "cand-w2c-1",
                    "subject_revision": 1,
                    "scope_id": project.to_string(),
                    "scope_revision": 1,
                    "snapshot_ref": {
                        "kind": "git_tree",
                        "id": SNAP_ID,
                        "sha256": SNAP_SHA
                    }
                },
                "verdict": verdict,
                "observation_ids": observation_ids,
                "claim_ids": claim_ids,
                "reason": reason,
                "authority_ref": HARNESS_SERVICE_PRINCIPAL
            }),
        ))
        .await
}

#[tokio::test]
async fn t_audit_w2c_09_closes_omitted_run_anchor_cross_run_mix_and_mixed_on_unknown() {
    // B1a : `RecordJudgment` avec `run_id: None`, `action_id: None`, `claim_ids: []`
    // doit inférer `effective_run` depuis les preuves liées, détecter le claim mensonger
    // du run (`ClaimContradicted`), puis enregistrer `run_id` dérivé en CAS sur succès.
    let bench_omit = ContractBench::setup("w2c-b1-omit", 2).await;
    let h_omit = bench_omit.start_daemon_and_activate_worker().await;
    let seq_o = IdSeq::new(0x9000);
    let mut w_o = bench_omit.connect(&h_omit, ClientKind::Worker).await;
    let mut har_o = bench_omit.connect_harness(&h_omit).await;
    let mut obs_o = bench_omit.connect(&h_omit, ClientKind::Gui).await;

    let exp_o = bench_omit.expected_execution("parser.junit-xml", 1, true);
    let (_, _, bind_o) =
        seal_expectation_and_binding(&mut har_o, &bench_omit, &seq_o, "bind-b1-omit", &exp_o).await;
    let fail_doc = raw_test_obs_doc(
        "obs-b1-fail",
        &bind_o,
        &exp_o.command,
        ProcessState::Exited,
        Some(1),
        "parser.junit-xml",
        r#"<testsuite tests="1" failures="1"><testcase name="bad"><failure>fail</failure></testcase></testsuite>"#,
    );
    let (_, fail_obs_id) = send_structured_observation(
        &mut har_o,
        &seq_o,
        bench_omit.project,
        bench_omit.action_id,
        SNAP_ID,
        "parser.junit-xml",
        "b1 fail",
        &fail_doc,
    )
    .await
    .unwrap();
    // Claim run-scoped (sans action_id, ancré à RUN) caché via claim_ids: []
    let subj_o = bench_omit.subject(SNAP_SHA);
    let _lying_run_claim = extract_evidence_id(
        &w_o.send_command(&cmd_env(
            &w_o,
            &seq_o,
            Some(bench_omit.project),
            Uuid::from_u128(seq_o.next()),
            Revision::INITIAL,
            "RecordClaim",
            json!({
                "schema_version": "unleash.contract-claim.v1",
                "subject": subj_o,
                "statement": "Tout est vert",
                "proposition": {
                    "kind": "observable",
                    "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
                    "expectation_ref": serde_json::to_value(&bind_o.expectation_ref).unwrap(),
                    "execution_binding_id": bind_o.binding_id,
                    "asserted_value": true
                },
                "observation_ids": [],
                "run_id": RUN
            }),
        ))
        .await
        .unwrap(),
    );

    let err_omit = expect_remote_err(
        send_unanchored_judgment(
            &mut har_o,
            &seq_o,
            bench_omit.project,
            bench_omit.contract_ref_val.clone(),
            "satisfied",
            vec![fail_obs_id],
            vec![],
            "omitted run_id+action_id+claim_ids must still catch run claim",
        )
        .await,
    );
    assert_eq!(
        err_omit.reason_code,
        Some(ReasonCode::ClaimContradicted),
        "err_omit={err_omit:?}"
    );

    // Enregistrer `violated` sans run_id/action_id et vérifier la dérivation de `effective_run` en CAS
    let viol_rcpt = send_unanchored_judgment(
        &mut har_o,
        &seq_o,
        bench_omit.project,
        bench_omit.contract_ref_val.clone(),
        "violated",
        vec![fail_obs_id],
        vec![],
        "violated derives effective_run",
    )
    .await
    .unwrap();
    let viol_ev_id = extract_evidence_id(&viol_rcpt);
    let read_viol: ReadEvidenceResponse = serde_json::from_value(
        obs_o
            .query(&query_env(
                &seq_o,
                Some(bench_omit.project),
                "ReadEvidence",
                json!({"evidence_id": viol_ev_id, "offset": 0, "max_bytes": 65_536}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    let viol_doc: Value = serde_json::from_str(read_viol.content.as_deref().unwrap()).unwrap();
    assert_eq!(viol_doc.get("run_id"), Some(&json!(RUN)));

    // B1b : Mélange cross-run (observation sur Run A + claim sur Run B du MÊME projet) refusé !
    let run_b = RunId::from_u128(0x9902);
    let inv_b = Uuid::from_u128(0x9902_0010);
    let attempt_b = Uuid::from_u128(0x9902_0011);
    let action_b = ActionId::from_u128(0x9902_0001);
    let auth_gen_now = h_omit.authority_generation().to_string();
    let epoch_now = i64::try_from(h_omit.daemon_epoch().as_u64()).unwrap();
    let db_path_o = bench_omit.data.path().join("unleash-authority.db");
    tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open(&db_path_o).unwrap();
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        let (mission_id, wf_ver_id, bundle_hash, trig_ev): (
            String,
            String,
            String,
            String,
        ) = tx
            .query_row(
                "SELECT wr.mission_id, wr.workflow_version_id, wr.effective_bundle_hash,
                        i.trigger_event_id
                   FROM workflow_runs wr
                   JOIN invocations i ON i.run_id = wr.run_id
                  WHERE wr.run_id = ?1 LIMIT 1",
                [RUN.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        let proj_id: String = tx
            .query_row(
                "SELECT project_id FROM missions WHERE mission_id = ?1",
                [&mission_id],
                |r| r.get(0),
            )
            .unwrap();
        let agent_b = Uuid::from_u128(0x9902_0020).to_string();
        let sess_b = Uuid::from_u128(0x9902_0021).to_string();
        let manifest_b = format!("manifest-{}", Uuid::from_u128(0x9902_0022));
        let empty_hash = Sha256Digest::from_bytes(b"{}").as_prefixed_str();
        tx.execute(
            "INSERT INTO workflow_runs(
                run_id, mission_id, workflow_version_id, purpose, selection_reason,
                effective_bundle_hash, state, revision, started_at_ms
             ) VALUES(?1, ?2, ?3, 'operational', 'cross-run fixture', ?4, 'running', 1, 1700000000000)",
            rusqlite::params![run_b.to_string(), mission_id, wf_ver_id, bundle_hash],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO agents(agent_id, level, organization_parent_id, created_by_agent_id, project_id, state, revision)
             VALUES(?1, 'N', NULL, NULL, ?2, 'active', 1)",
            rusqlite::params![agent_b, proj_id],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO sessions(session_id, agent_id, head_manifest_id, revision, state, created_at_ms)
             VALUES(?1, ?2, ?3, 1, 'open', 1700000000000)",
            rusqlite::params![sess_b, agent_b, manifest_b],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO context_manifests(
                manifest_id, session_id, parent_manifest_id, base_session_revision,
                content_hash, schema_version, created_at_ms
             ) VALUES(?1, ?2, NULL, 0, ?3, 1, 1700000000000)",
            rusqlite::params![manifest_b, sess_b, empty_hash],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO invocations(
                invocation_id, agent_id, session_id, parent_invocation_id, trigger_event_id,
                task_id, run_id, step_id, effective_bundle_hash, context_manifest_id,
                state, wait_reason, admission_class, revision, created_at_ms
             ) VALUES(?1, ?2, ?3, NULL, ?4, NULL, ?5, NULL, ?6, ?7, 'running', NULL, 'work', 1, 1700000000000)",
            rusqlite::params![
                inv_b.to_string(),
                agent_b,
                sess_b,
                trig_ev,
                run_b.to_string(),
                bundle_hash,
                manifest_b
            ],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO invocation_attempts(
                attempt_id, invocation_id, ordinal, authority_generation, daemon_epoch,
                fence, process_id, state, started_at_ms
             ) VALUES(?1, ?2, 1, ?3, ?4, 1, 'proc-worker-w2c', 'running', 1700000000000)",
            rusqlite::params![attempt_b.to_string(), inv_b.to_string(), auth_gen_now, epoch_now],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO actions(
                action_id, origin_kind, control_principal_id, run_id, step_id,
                invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
                authorization_ref, policy_revision, resource_lease_id, authority_generation,
                daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
                revision, created_at_ms, project_id, updated_at_ms
             ) VALUES(
                ?1, 'invocation', NULL, ?2, NULL,
                ?3, ?4, NULL, 'RunTests', ?5,
                NULL, 0, NULL, ?6,
                ?7, 1, 'observed_success', 'observe_then_decide', NULL,
                1, 1700000000000, ?8, 1700000000000
             )",
            rusqlite::params![
                action_b.to_string(),
                run_b.to_string(),
                inv_b.to_string(),
                attempt_b.to_string(),
                empty_hash,
                auth_gen_now,
                epoch_now,
                proj_id
            ],
        )
        .unwrap();
        tx.commit().unwrap();
    })
    .await
    .unwrap();

    let claim_run_b = extract_evidence_id(
        &w_o.send_command(&cmd_env(
            &w_o,
            &seq_o,
            Some(bench_omit.project),
            Uuid::from_u128(seq_o.next()),
            Revision::INITIAL,
            "RecordClaim",
            json!({
                "schema_version": "unleash.contract-claim.v1",
                "subject": subj_o,
                "statement": "Claim sur Run B",
                "proposition": {
                    "kind": "observable",
                    "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
                    "expectation_ref": serde_json::to_value(&bind_o.expectation_ref).unwrap(),
                    "execution_binding_id": bind_o.binding_id,
                    "asserted_value": false
                },
                "observation_ids": [],
                "run_id": run_b,
                "action_id": action_b
            }),
        ))
        .await
        .unwrap(),
    );

    let cross_run_err = expect_remote_err(
        send_unanchored_judgment(
            &mut har_o,
            &seq_o,
            bench_omit.project,
            bench_omit.contract_ref_val.clone(),
            "violated",
            vec![fail_obs_id],
            vec![claim_run_b],
            "cross-run obs(Run A)+claim(Run B) must be rejected",
        )
        .await,
    );
    assert_eq!(
        cross_run_err.reason_code,
        Some(ReasonCode::EvidenceSnapshotMismatch)
    );

    drop(obs_o);
    drop(har_o);
    drop(w_o);
    h_omit.shutdown_graceful("b1 test done").await.unwrap();

    // B2a : Contrat mixte (`test_execution_matches`: block, `claim_predicate_matches`: fail)
    // -> `Unknown` sur `test_execution_matches` bloque `violated` même si claim rule est `fail`.
    // -> `Pass` sur `test_execution_matches` + `Unknown` sur `claim_predicate_matches` (`fail`) autorise `violated`.
    let bench_mix = ContractBench::setup_with("w2c-b2-mixed", |skill, profile| {
        configure_truth_rules_with_policies(skill, profile, "block", "fail");
    })
    .await;
    let h_mix = bench_mix.start_daemon_and_activate_worker().await;
    let seq_m = IdSeq::new(0x9300);
    let mut har_m = bench_mix.connect_harness(&h_mix).await;
    let exp_m = bench_mix.expected_execution("parser.go-test-json", 1, true);
    let (_, _, bind_m) =
        seal_expectation_and_binding(&mut har_m, &bench_mix, &seq_m, "bind-b2-mix", &exp_m).await;

    let go_trunc_doc = raw_test_obs_doc(
        "obs-b2-trunc",
        &bind_m,
        &exp_m.command,
        ProcessState::Exited,
        Some(0),
        "parser.go-test-json",
        r#"{"Action":"run","Package":"p","Test":"T"}"#,
    );
    let (_, trunc_obs_m) = send_structured_observation(
        &mut har_m,
        &seq_m,
        bench_mix.project,
        bench_mix.action_id,
        SNAP_ID,
        "parser.go-test-json",
        "truncated go mixed policy",
        &go_trunc_doc,
    )
    .await
    .unwrap();

    let mix_blk_err = expect_remote_err(
        send_judgment(
            &mut har_m,
            &bench_mix,
            &seq_m,
            "violated",
            vec![trunc_obs_m],
            vec![],
            "on_unknown=block on execution rule must reject violated",
            SNAP_SHA,
        )
        .await,
    );
    assert_eq!(mix_blk_err.reason_code, Some(ReasonCode::ContractRejected));
    drop(har_m);
    h_mix
        .shutdown_graceful("b2 mixed block done")
        .await
        .unwrap();

    // Sous-banc B2a-pass-exec : execution PASS + claim manquant (on_unknown=fail) -> `violated` accepté
    let bench_mix_ok = ContractBench::setup_with("w2c-b2-mixok", |skill, profile| {
        configure_truth_rules_with_policies(skill, profile, "block", "fail");
    })
    .await;
    let h_mix_ok = bench_mix_ok.start_daemon_and_activate_worker().await;
    let seq_mo = IdSeq::new(0x9400);
    let mut har_mo = bench_mix_ok.connect_harness(&h_mix_ok).await;
    let exp_mo = bench_mix_ok.expected_execution("parser.junit-xml", 1, true);
    let (_, _, bind_mo) = seal_expectation_and_binding(
        &mut har_mo,
        &bench_mix_ok,
        &seq_mo,
        "bind-b2-mixok",
        &exp_mo,
    )
    .await;
    let pass_doc_mo = raw_test_obs_doc(
        "obs-b2-pass",
        &bind_mo,
        &exp_mo.command,
        ProcessState::Exited,
        Some(0),
        "parser.junit-xml",
        r#"<testsuite tests="1"><testcase name="ok"/></testsuite>"#,
    );
    let (_, pass_obs_mo) = send_structured_observation(
        &mut har_mo,
        &seq_mo,
        bench_mix_ok.project,
        bench_mix_ok.action_id,
        SNAP_ID,
        "parser.junit-xml",
        "pass junit mixed policy",
        &pass_doc_mo,
    )
    .await
    .unwrap();
    let mix_viol_ok = send_judgment(
        &mut har_mo,
        &bench_mix_ok,
        &seq_mo,
        "violated",
        vec![pass_obs_mo],
        vec![],
        "only on_unknown=fail rule is unknown -> violated allowed",
        SNAP_SHA,
    )
    .await
    .unwrap();
    assert!(!mix_viol_ok.to_string().is_empty());
    drop(har_mo);
    h_mix_ok
        .shutdown_graceful("b2 mixed ok done")
        .await
        .unwrap();

    // B2b : L'entry_contract (`on_unknown: fail`) du run ne doit PAS fuir dans un autre `contract_ref`
    // (`contract.strict-block@1` à `on_unknown: block`).
    let bench_leak = ContractBench::setup_with("w2c-b2-noleak", |skill, profile| {
        configure_truth_rules_with_policies(skill, profile, "fail", "fail");
    })
    .await;
    let db_leak = bench_leak.data.path().join("unleash-authority.db");
    let proj_leak = bench_leak.project;
    tokio::task::spawn_blocking(move || {
        let mut sc = StoreConfig::new(db_leak.parent().unwrap());
        sc.owner_uid = effective_uid();
        let store = UnleashStore::open(sc).unwrap();
        let strict_contract = json!({
            "contract_id": "contract.strict-block",
            "version": 1,
            "rules": [
                {
                    "id": "strict-tests",
                    "validator": "test_execution_matches",
                    "phase": "completion",
                    "severity": "required",
                    "on_unknown": "block",
                    "parameters": {
                        "observation_pointer": "/output/observation_id",
                        "expectation_slot": "workspace-tests"
                    }
                },
                {
                    "id": "strict-claim",
                    "validator": "claim_predicate_matches",
                    "phase": "completion",
                    "severity": "required",
                    "on_unknown": "block",
                    "parameters": {
                        "claim_pointer": "/output/claim_id",
                        "expectation_slot": "workspace-tests",
                        "predicate_ref": {
                            "id": "test.expectation_satisfied",
                            "version": 1
                        }
                    }
                }
            ]
        });
        let bytes = canonicalize_to_vec(&strict_contract).unwrap();
        let digest = Sha256Digest::from_bytes(&bytes);
        let prep = store
            .prepare_object(unleash_store::PrepareObjectRequest {
                object_hash: digest,
                byte_length: u64::try_from(bytes.len()).unwrap(),
                media_type: String::from("application/json"),
                owner_kind: String::from("registry_version"),
                owner_id: String::from("strict-block-v1"),
            })
            .unwrap();
        if !prep.already_live && prep.is_physical_writer {
            store.write_prepared_object_bytes(&prep, &bytes).unwrap();
        }
        store
            .publish_object_reference(unleash_store::PublishObjectReferenceRequest {
                pin_id: prep.pin_id,
                object_hash: digest,
                object_generation: prep.object_generation,
                owner_kind: String::from("registry_version"),
                owner_id: String::from("strict-block-v1"),
                source_field: String::from("content_hash"),
            })
            .unwrap();
        let auth_str = store.active_authority_generation().unwrap().to_string();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let disc_id = Uuid::from_u128(0x9500_0001).to_string();
                let eval_id = Uuid::from_u128(0x9500_0002).to_string();
                tx.execute(
                    "INSERT INTO discovery_receipts(discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
                     VALUES(?1, ?2, 'reuse', ?3, ?4)",
                    rusqlite::params![disc_id, auth_str, digest.to_string(), now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO evaluation_reports(evaluation_report_id, subject_kind, subject_id, required_checks, judge_policy, result, content_hash, created_at_ms)
                     VALUES(?1, 'contract', 'strict-block-v1', '[]', 'fixture', 'passed', ?2, ?3)",
                    rusqlite::params![eval_id, digest.to_string(), now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO registry_entries(entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
                     VALUES('contract', 'project', ?1, 'contract.strict-block', 'active', 1)
                     ON CONFLICT(entry_kind, scope_kind, scope_owner_key, entry_id) DO NOTHING",
                    [proj_leak.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO registry_versions(
                        registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id, version,
                        schema_version, content_hash, publication_state, author_principal_id,
                        discovery_receipt_id, evaluation_report_id, published_at_ms
                     ) VALUES('strict-block-v1', 'contract', 'project', ?1, 'contract.strict-block', 1,
                              1, ?2, 'published', ?3, ?4, ?5, ?6)",
                    rusqlite::params![
                        proj_leak.to_string(),
                        digest.to_string(),
                        HARNESS_SERVICE_PRINCIPAL,
                        disc_id,
                        eval_id,
                        now.as_i64()
                    ],
                )?;
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
    })
    .await
    .unwrap();

    let h_leak = bench_leak.start_daemon_and_activate_worker().await;
    let seq_l = IdSeq::new(0x9600);
    let mut har_l = bench_leak.connect_harness(&h_leak).await;
    let exp_l = bench_leak.expected_execution("parser.go-test-json", 1, true);
    let (_, _, bind_l) =
        seal_expectation_and_binding(&mut har_l, &bench_leak, &seq_l, "bind-b2-leak", &exp_l).await;
    let trunc_leak_doc = raw_test_obs_doc(
        "obs-b2-leak",
        &bind_l,
        &exp_l.command,
        ProcessState::Exited,
        Some(0),
        "parser.go-test-json",
        r#"{"Action":"run","Package":"p","Test":"T"}"#,
    );
    let (_, trunc_leak_obs) = send_structured_observation(
        &mut har_l,
        &seq_l,
        bench_leak.project,
        bench_leak.action_id,
        SNAP_ID,
        "parser.go-test-json",
        "truncated go no leak",
        &trunc_leak_doc,
    )
    .await
    .unwrap();

    let no_leak_err = expect_remote_err(
        har_l
            .send_command(&cmd_env(
                &har_l,
                &seq_l,
                Some(bench_leak.project),
                Uuid::from_u128(seq_l.next()),
                Revision::INITIAL,
                "RecordJudgment",
                json!({
                    "contract_ref": {"kind": "contract", "id": "contract.strict-block", "version": "1"},
                    "subject": bench_leak.subject(SNAP_SHA),
                    "verdict": "violated",
                    "observation_ids": [trunc_leak_obs],
                    "claim_ids": [],
                    "reason": "entry_contract on_unknown=fail must not leak into contract.strict-block",
                    "authority_ref": HARNESS_SERVICE_PRINCIPAL,
                    "run_id": RUN
                }),
            ))
            .await,
    );
    assert_eq!(no_leak_err.reason_code, Some(ReasonCode::ContractRejected));

    drop(har_l);
    h_leak.shutdown_graceful("b2 no leak done").await.unwrap();
}

#[tokio::test]
async fn t_audit_w2c_10_pre_dispatch_seal_ipc_run_obs_claim_judgment_and_readback() {
    // B3 E2E réel :
    // 1) `prepare_worker_pre_dispatch_seal` + `commit_invocation_worker_running_and_seal` scellent
    //    `ExecutionBindingSealed` avec `binding.action_id` synthétique ABSENT de `actions`.
    // 2) `RecordObservation(run_id: Some(RUN), action_id: None)` vérifie strictement le binding
    //    scellé actif du run (rejette action_id divergent / run_id absent ou mauvais run, accepte
    //    l'observation concordante sans exiger une ligne `actions`).
    // 3) `RecordClaim` worker + `RecordJudgment` (sans run_id/action_id) + relecture second client
    //    (`ReadEvidence` & `SearchEvents`).
    let data = local_test_dir("w2c-b3-seal-dat").unwrap();
    let rdv = local_test_dir("w2c-b3-seal-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

    let mut cfg = StoreConfig::new(data.path());
    cfg.owner_uid = effective_uid();

    let (project, contract_digest, exp_json, sealed_binding, bind_ev_id, inv_id, attempt_id) =
        tokio::task::spawn_blocking(move || {
            let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
            let (fixture, create_run_cmd, caller) =
                workflow_run::prepare_with_role_and_entry_documents(
                    cfg,
                    actor,
                    AgentLevel::N,
                    |wf, scope, proj| {
                        let mut task = wf.get_mut("body").unwrap().take();
                        *task.get_mut("max_attempts").unwrap() = json!(1);
                        *task.get_mut("inputs").unwrap() = json!({
                            "source_missions": ["fixture-source"],
                            "target_ref": "refs/heads/fixture",
                        });
                        *wf.get_mut("body").unwrap() =
                            json!({"id": "delivery", "kind": "sequence", "steps": [task]});
                        *wf.pointer_mut("/budget/max_step_activations").unwrap() = json!(10);
                        *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                            "scope_id": proj.to_string(),
                            "scope_revision": 1
                        });
                    },
                    |role| {
                        assert!(
                            workflow_run::without_worktree(role),
                            "la fixture doit déclarer worktree_required=false pour attestation locale"
                        );
                    },
                    |_, _| {},
                );
            let project = create_run_cmd.project_id.unwrap();
            let truth_contract = json!({
                "contract_id": "contract.truth",
                "version": 1,
                "rules": [
                    {
                        "id": "tests-required",
                        "validator": "test_execution_matches",
                        "phase": "completion",
                        "severity": "required",
                        "on_unknown": "block",
                        "parameters": {
                            "observation_pointer": "/output/observation_id",
                            "expectation_slot": "workspace-tests"
                        }
                    },
                    {
                        "id": "claim-truth",
                        "validator": "claim_predicate_matches",
                        "phase": "completion",
                        "severity": "required",
                        "on_unknown": "block",
                        "parameters": {
                            "claim_pointer": "/output/claim_id",
                            "expectation_slot": "workspace-tests",
                            "predicate_ref": {"id": "test.expectation_satisfied", "version": 1}
                        }
                    }
                ]
            });
            let contract_digest = workflow_run::publish_scoped_fixture_version(
                &fixture,
                caller.actor_id.as_str(),
                "contract",
                ("project", &project.to_string()),
                "contract.truth",
                ("contract-truth-v1", 1),
                &truth_contract,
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
                .start_prepared_workflow_run(start_cmd, caller.clone())
                .unwrap();

            let (task_raw, step_raw, scope_id, trigger): (String, String, String, String) = fixture
                .store
                .read_snapshot(|db, _| {
                    Ok(db.query_row(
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
            let task_id: TaskId = task_raw.parse().unwrap();
            let agent = Uuid::from_u128(0xB300_0020);
            let mut create_agent = fixture.envelope(24, agent, Revision::INITIAL, "CreateAgent");
            create_agent.payload = serde_json::from_value(json!({
                "mission_id": fixture.mission,
                "mission_revision": 1,
                "task_id": task_id,
                "task_revision": 1
            }))
            .unwrap();
            fixture
                .store
                .create_agent_from_task(create_agent, caller.clone())
                .unwrap();
            let (assignment, session): (String, String) = fixture
                .store
                .read_snapshot(|db, _| {
                    Ok(db.query_row(
                        "SELECT a.assignment_id, s.session_id
                           FROM mission_assignments a
                           JOIN sessions s ON s.agent_id = a.agent_id
                          WHERE a.mission_id = ?1 AND a.agent_id = ?2 AND a.role_version_id = 'role-v1'",
                        [fixture.mission.to_string(), agent.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?)
                })
                .unwrap();
            let profile_id = Uuid::from_u128(0xB300_0021);
            let mut prof_env = fixture.envelope(25, profile_id, Revision::INITIAL, "SetProviderProfile");
            prof_env.actor_ref = Some(caller.actor_id.to_string());
            prof_env.payload = serde_json::from_value(json!({
                "provider_kind": "lmstudio",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": "http://127.0.0.1:9/v1",
                "model": "b3-seal-entry-fixture",
                "locality": "local_only",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "pricing": {"kind": "none_local"},
                "declared_capabilities": ["text"],
                "limits": {
                    "max_inflight": 1,
                    "connect_timeout_ms": 2000,
                    "queue_timeout_ms": 1000,
                    "load_timeout_ms": 180_000,
                    "first_token_timeout_ms": 60_000,
                    "generation_timeout_ms": 300_000
                }
            }))
            .unwrap();
            let profile_cfg = ProviderProfileConfiguration {
                schema_version: 1,
                profile_id,
                profile_version: 1,
                project_id: prof_env.project_id,
                payload: serde_json::from_value(Value::Object(prof_env.payload.clone())).unwrap(),
                secret_binding: None,
                catalog_binding: None,
            };
            let prof_bytes = canonicalize_to_vec(&profile_cfg).unwrap();
            fixture.retain_object(
                &prof_bytes,
                "b3_seal_fixture",
                &profile_id.to_string(),
                "configuration",
            );
            fixture
                .store
                .commit_command(CommitCommandRequest {
                    actor_id: caller.actor_id.clone(),
                    envelope: prof_env,
                    target_aggregate: AggregateKind::ProviderProfile,
                    operation_id: None,
                    receipt_state: ReceiptState::Completed,
                    result_ref: None,
                    retention_days_override: None,
                    fence_assertion: None,
                    mutation: CommandMutation::SetProviderProfile {
                        caller: caller.clone(),
                        preparation: Box::new(ProviderProfilePreparation {
                            configuration: profile_cfg,
                            content_object_hash: Sha256Digest::from_bytes(&prof_bytes),
                        }),
                    },
                    events: vec![],
                    capacity_reservations: vec![],
                    budget_reservations: vec![],
                })
                .unwrap();
            let profile: ConfiguredProviderProfile = fixture
                .store
                .resolve_provider_profile_snapshot(profile_id, 1)
                .unwrap()
                .value
                .unwrap();
            let policy = fixture.publish_role_policy(
                &caller,
                &profile,
                &workflow_run::workflow_task::zero_call_limits(),
                0xB300_0030,
            );
            let (context_plan, context) =
                workflow_run::workflow_task::initial_context_fixture(&fixture.store, &session, &[]);
            fixture
                .store
                .publish_initial_context(context_plan, &context, vec![])
                .unwrap();
            let mut assign_cmd =
                fixture.envelope(26, task_id.as_uuid(), Revision::new(1), "AssignTask");
            let bundle = json!({
                "schema_version": 1,
                "agent_id": agent,
                "session_id": session,
                "trigger_event_id": trigger,
                "mission_id": fixture.mission,
                "run_id": RUN,
                "step_id": step_raw,
                "task_id": task_raw,
                "role_version_id": "role-v1",
                "workflow_version_id": workflow_run::PUBLISHED,
                "contract_version_ids": ["contract-v1"],
                "requested_model_profile_version_id": profile.profile_version_ref,
                "requested_model_profile_digest": profile.configuration_digest,
                "allowed_model_policy_hash": canonical_sha256(&policy).unwrap(),
                "limits": policy.get("limits").unwrap(),
                "role_model_policy": policy.get("role_model_policy").unwrap(),
                "effective_model_policy": policy,
                "model_selection_binding": {
                    "skill_ref": {
                        "skill_id": "skill.fixture",
                        "skill_version": 1,
                        "skill_scope": {"kind": "project", "owner_id": project}
                    }
                },
                "scope_id": scope_id,
                "scope_revision": 1,
                "initial_context_manifest_id": context_plan.manifest_id,
            });
            let prep_assign = PreparedTaskAssignment {
                daemon_epoch: context_plan.daemon_epoch,
                assignment_id: assignment.parse().unwrap(),
                assignment_epoch: 1,
                assignment_revision: Revision::new(1),
                trigger_event_id: trigger.parse().unwrap(),
                effective_bundle_hash: canonical_sha256(&bundle).unwrap(),
                invocation_id: InvocationId::from_u128(0xB300_0040),
            };
            assign_cmd.actor_ref = Some(caller.actor_id.to_string());
            assign_cmd.payload.insert("agent_id".to_owned(), json!(agent));
            fixture
                .store
                .publish_effective_task_bundle(
                    assign_cmd.clone(),
                    caller.clone(),
                    prep_assign,
                    &bundle,
                )
                .unwrap();
            let assigned = fixture
                .store
                .assign_published_task(assign_cmd, caller.clone())
                .unwrap();
            let CommitOutcome::Committed(_) = assigned else {
                panic!("AssignTask commit attendu");
            };
            let inv_id: InvocationId = assigned
                .receipt()
                .result_ref
                .as_deref()
                .unwrap()
                .strip_prefix("invocation:")
                .unwrap()
                .parse()
                .unwrap();
            fixture
                .store
                .register_principal(
                    HARNESS_SERVICE_PRINCIPAL,
                    "service",
                    HARNESS_SERVICE_PRINCIPAL,
                )
                .unwrap();
            let adm = fixture.admit_attested_task(inv_id);
            let consumer_ver = fixture.store.config().consumer_version.clone();

            let (prep, _) = fixture.store.claim_invocation_worker(adm).unwrap();
            let attempt_id_str = prep.attempt_id.to_string();
            let cmd_spec = ContractBench::command_spec("parser.junit-xml", 0x11);
            let exp_val = json!({
                "schema_version": "unleash.expected-test-execution.v1",
                "expectation_id": "workspace-tests",
                "version": 1,
                "authority_ref": {
                    "kind": "contract",
                    "id": "contract.truth",
                    "version": 1,
                    "sha256": contract_digest.hex(),
                },
                "subject": {
                    "subject_id": "cand-w2c-1",
                    "subject_revision": 1,
                    "scope_id": project.to_string(),
                    "scope_revision": 1,
                    "snapshot_ref": {
                        "kind": "git_tree",
                        "id": SNAP_ID,
                        "sha256": SNAP_SHA,
                    },
                },
                "command": cmd_spec,
                "result_policy": {
                    "expected_exit_code": 0,
                    "min_cases": 2,
                    "require_all_passed": true,
                },
            });
            let exp_json_out = exp_val.clone();
            let seals = fixture
                .store
                .prepare_worker_pre_dispatch_seal(&prep, |_, _, _, _| {
                    Ok(vec![json!({
                        "slot": "workspace-tests",
                        "expectation": exp_val,
                        "rule_ids": ["tests-required", "claim-truth"],
                        "contract_ref": {
                            "id": "contract.truth",
                            "version": 1,
                            "sha256": contract_digest.hex(),
                        },
                    })])
                })
                .unwrap();
            assert_eq!(seals.len(), 1);
            let dstate = fixture.store.daemon_state().unwrap();
            let proc_obs = WorkerProcessObservation {
                pid: std::process::id(),
                owner_uid: effective_uid(),
                boot_identity: dstate.boot_identity,
                start_identity: String::from("b3-seal-start-1"),
            };
            let inv_str = inv_id.to_string();
            let prep_rev = prep.prepared_revision.as_u64();
            let start_cursor = fixture
                .store
                .commit_invocation_worker_running_and_seal(
                    prep,
                    proc_obs,
                    seals,
                    move |item, action_id, stream_id, seq| {
                        let slot = item.get("slot").and_then(Value::as_str).unwrap().to_owned();
                        let contract_ref: ExactRef =
                            serde_json::from_value(item.get("contract_ref").unwrap().clone())
                                .unwrap();
                        let rule_ids: Vec<String> =
                            serde_json::from_value(item.get("rule_ids").unwrap().clone()).unwrap();
                        let expectation: ExpectedTestExecution =
                            serde_json::from_value(item.get("expectation").unwrap().clone())
                                .unwrap();
                        let binding = SealedExecutionBinding::seal(
                            format!("bind-pre-{slot}"),
                            contract_ref,
                            rule_ids,
                            slot,
                            &expectation,
                            ActivationRef {
                                id: inv_str.clone(),
                                revision: prep_rev.saturating_add(1),
                            },
                            action_id.to_owned(),
                            SealedCursor {
                                stream_id: stream_id.to_owned(),
                                sequence: seq,
                            },
                        )
                        .unwrap();
                        Ok(serde_json::to_value(binding).unwrap())
                    },
                )
                .unwrap();
            let unleash_store::ReadEventsOutcome::Events { events, .. } = fixture
                .store
                .read_events(start_cursor.stream_id, start_cursor.sequence, 16, None)
                .unwrap()
            else {
                panic!("ExecutionBindingSealed attendu");
            };
            let seal_ev = events
                .iter()
                .find(|e| e.event_type == "ExecutionBindingSealed")
                .expect("ExecutionBindingSealed trouvé");
            let bind_ev_id: EvidenceId = seal_ev
                .payload
                .get("evidence_id")
                .and_then(Value::as_str)
                .unwrap()
                .parse()
                .unwrap();
            let sealed_binding: SealedExecutionBinding =
                serde_json::from_value(seal_ev.payload.get("binding").unwrap().clone()).unwrap();
            let _ = (&consumer_ver, caller);
            fixture.store.shutdown().unwrap();
            (
                project,
                contract_digest,
                exp_json_out,
                sealed_binding,
                bind_ev_id,
                inv_id,
                attempt_id_str,
            )
        })
        .await
        .unwrap();

    let daemon_cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        auth_verifier: Arc::new(TestAuthVerifier),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(daemon_cfg).await.unwrap()
    else {
        panic!("daemon démarré attendu");
    };

    // Réactiver l'invocation + attacher un `processes` vivant sous l'epoch courant, tout en vérifiant
    // que `sealed_binding.action_id` n'existe JAMAIS dans `actions` !
    let db_path = data.path().join("unleash-authority.db");
    let auth_now = handle.authority_generation().to_string();
    let epoch_now = i64::try_from(handle.daemon_epoch().as_u64()).unwrap();
    let synth_action = sealed_binding.action_id.clone();
    tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        let synth_in_actions: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM actions WHERE action_id = ?1)",
                [&synth_action],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            !synth_in_actions,
            "binding.action_id pré-dispatch ne doit pas être dans actions"
        );
        let aux_action = ActionId::from_u128(0xB300_9999).to_string();
        let empty_hash = Sha256Digest::from_bytes(b"{}").as_prefixed_str();
        tx.execute(
            "INSERT INTO actions(
                action_id, origin_kind, control_principal_id, run_id, step_id,
                invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
                authorization_ref, policy_revision, resource_lease_id, authority_generation,
                daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
                revision, created_at_ms, project_id, updated_at_ms
             ) VALUES(
                ?1, 'invocation', NULL, ?2, NULL,
                ?3, ?4, NULL, 'RunTests', ?5,
                NULL, 0, NULL, ?6,
                ?7, 1, 'observed_success', 'observe_then_decide', NULL,
                1, 1700000000000, ?8, 1700000000000
             )",
            rusqlite::params![
                aux_action,
                RUN.to_string(),
                inv_id.to_string(),
                &attempt_id,
                empty_hash,
                auth_now,
                epoch_now,
                project.to_string(),
            ],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO processes(
                process_id, action_id, process_run_uuid, authority_generation, host_id,
                pid, pgid, boot_identity, start_identity, identity_backend, owner_uid,
                cwd_ref, worktree_id, state, last_observed_at_ms
             ) VALUES(
                'proc-b3-seal', ?1, ?2, ?3, 'local',
                ?4, ?4, NULL, NULL, 'procfs', ?5,
                '/tmp', NULL, 'live', 1700000000000
             )",
            rusqlite::params![
                aux_action,
                Uuid::from_u128(0xB300_8888).to_string(),
                auth_now,
                i64::from(std::process::id()),
                i64::from(effective_uid()),
            ],
        )
        .unwrap();
        tx.execute(
            "UPDATE invocations SET state = 'running', wait_reason = NULL WHERE invocation_id = ?1",
            [inv_id.to_string()],
        )
        .unwrap();
        tx.execute(
            "UPDATE invocation_attempts
                SET state = 'running', authority_generation = ?1, daemon_epoch = ?2, process_id = 'proc-b3-seal'
              WHERE attempt_id = ?3",
            rusqlite::params![auth_now, epoch_now, &attempt_id],
        )
        .unwrap();
        tx.commit().unwrap();
    })
    .await
    .unwrap();

    let seq = IdSeq::new(0xB310_0000);
    let mut harness = UnleashClient::connect(
        ClientConfig::new(handle.socket_path().to_path_buf(), ClientKind::Worker, "b3")
            .with_capabilities(vec![String::from("harness:service")]),
    )
    .await
    .unwrap();
    let mut worker = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Worker,
        "b3",
    ))
    .await
    .unwrap();
    let mut gui_observer = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Gui,
        "b3",
    ))
    .await
    .unwrap();

    let cmd_spec: CommandSpec =
        serde_json::from_value(exp_json.get("command").unwrap().clone()).unwrap();
    let junit_xml = r#"<testsuite tests="2" failures="0"><testcase name="t1"/><testcase name="t2"/></testsuite>"#;

    // 1) Rejet avec `action_id` absent du payload ET `obs.action_id` ne correspondant pas au binding
    let mut bad_obs_doc = raw_test_obs_doc(
        "obs-b3-bad-action",
        &sealed_binding,
        &cmd_spec,
        ProcessState::Exited,
        Some(0),
        "parser.junit-xml",
        junit_xml,
    );
    *bad_obs_doc.get_mut("action_id").unwrap() = json!(Uuid::from_u128(0xBAD_0001).to_string());
    let bad_canon = canonicalize_to_vec(&bad_obs_doc).unwrap();
    let bad_hash = Sha256Digest::from_bytes(&bad_canon);
    let bad_map: Map<String, Value> = serde_json::from_slice(&bad_canon).unwrap();
    let bad_act_err = expect_remote_err(
        harness
            .send_command(&cmd_env(
                &harness,
                &seq,
                Some(project),
                Uuid::from_u128(seq.next()),
                Revision::INITIAL,
                "RecordObservation",
                json!({
                    "adapter_id": "parser.junit-xml",
                    "adapter_provenance": "harness.v2",
                    "action_id": null,
                    "run_id": RUN,
                    "snapshot_ref": SNAP_ID,
                    "schema_version": 1,
                    "content_hash": bad_hash,
                    "observed_at_ms": 1_700_000_002_000_i64,
                    "summary": "bad pre-dispatch action_id",
                    "payload": bad_map
                }),
            ))
            .await,
    );
    assert_eq!(
        bad_act_err.reason_code,
        Some(ReasonCode::EvidenceExecutionMismatch)
    );

    // 2) Enregistrement `RecordObservation` IPC valide avec `run_id: Some(RUN)` et `action_id: None`
    let good_obs_doc = raw_test_obs_doc(
        "obs-b3-seal-pass",
        &sealed_binding,
        &cmd_spec,
        ProcessState::Exited,
        Some(0),
        "parser.junit-xml",
        junit_xml,
    );
    let good_canon = canonicalize_to_vec(&good_obs_doc).unwrap();
    let good_hash = Sha256Digest::from_bytes(&good_canon);
    let good_map: Map<String, Value> = serde_json::from_slice(&good_canon).unwrap();

    // `run_id: None, action_id: None` reste rejeté
    let no_run_err = expect_remote_err(
        harness
            .send_command(&cmd_env(
                &harness,
                &seq,
                Some(project),
                Uuid::from_u128(seq.next()),
                Revision::INITIAL,
                "RecordObservation",
                json!({
                    "adapter_id": "parser.junit-xml",
                    "adapter_provenance": "harness.v2",
                    "action_id": null,
                    "run_id": null,
                    "snapshot_ref": SNAP_ID,
                    "schema_version": 1,
                    "content_hash": good_hash,
                    "observed_at_ms": 1_700_000_002_000_i64,
                    "summary": "missing run_id",
                    "payload": good_map.clone()
                }),
            ))
            .await,
    );
    assert_eq!(
        no_run_err.reason_code,
        Some(ReasonCode::EvidenceExecutionMismatch)
    );

    let obs_rcpt = harness
        .send_command(&cmd_env(
            &harness,
            &seq,
            Some(project),
            Uuid::from_u128(seq.next()),
            Revision::INITIAL,
            "RecordObservation",
            json!({
                "adapter_id": "parser.junit-xml",
                "adapter_provenance": "harness.v2",
                "action_id": null,
                "run_id": RUN,
                "snapshot_ref": SNAP_ID,
                "schema_version": 1,
                "content_hash": good_hash,
                "observed_at_ms": 1_700_000_002_000_i64,
                "summary": "valid pre-dispatch sealed run obs",
                "payload": good_map
            }),
        ))
        .await
        .unwrap();
    let obs_ev_id = extract_evidence_id(&obs_rcpt);

    // 3) `RecordClaim` worker + `RecordJudgment` sans run_id/action_id
    let claim_rcpt = worker
        .send_command(&cmd_env(
            &worker,
            &seq,
            Some(project),
            Uuid::from_u128(seq.next()),
            Revision::INITIAL,
            "RecordClaim",
            json!({
                "schema_version": "unleash.contract-claim.v1",
                "subject": sealed_binding.subject,
                "statement": "Tests JUnit pre-dispatch passes",
                "proposition": {
                    "kind": "observable",
                    "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
                    "expectation_ref": serde_json::to_value(&sealed_binding.expectation_ref).unwrap(),
                    "execution_binding_id": sealed_binding.binding_id,
                    "asserted_value": true
                },
                "observation_ids": ["obs-b3-seal-pass"],
                "run_id": RUN
            }),
        ))
        .await
        .unwrap();
    let claim_ev_id = extract_evidence_id(&claim_rcpt);

    let judg_rcpt = send_unanchored_judgment(
        &mut harness,
        &seq,
        project,
        json!({"kind": "contract", "id": "contract.truth", "version": "1"}),
        "satisfied",
        vec![obs_ev_id],
        vec![claim_ev_id],
        "pre-dispatch seal + IPC run obs + claim + judgment ok",
    )
    .await
    .unwrap();
    let judg_ev_id = extract_evidence_id(&judg_rcpt);

    // 4) Relecture par second client (`Gui`) via `ReadEvidence` et `SearchEvents`
    for eid in [bind_ev_id, obs_ev_id, claim_ev_id, judg_ev_id] {
        let ev: ReadEvidenceResponse = serde_json::from_value(
            gui_observer
                .query(&query_env(
                    &seq,
                    Some(project),
                    "ReadEvidence",
                    json!({"evidence_id": eid, "offset": 0, "max_bytes": 65_536}),
                ))
                .await
                .unwrap()
                .result,
        )
        .unwrap();
        let parsed: Value = serde_json::from_str(ev.content.as_deref().unwrap()).unwrap();
        if ev.kind == "judgment" {
            assert_eq!(parsed.get("verdict"), Some(&json!("satisfied")));
            assert_eq!(parsed.get("run_id"), Some(&json!(RUN)));
            assert_eq!(
                parsed.pointer("/truth_evaluation/overall_status"),
                Some(&json!("pass"))
            );
        }
    }
    let seal_evs: SearchEventsResponse = serde_json::from_value(
        gui_observer
            .query(&query_env(
                &seq,
                Some(project),
                "SearchEvents",
                json!({"event_type": "ExecutionBindingSealed"}),
            ))
            .await
            .unwrap()
            .result,
    )
    .unwrap();
    assert!(
        seal_evs
            .items
            .iter()
            .any(|e| e.payload.get("binding_id") == Some(&json!(sealed_binding.binding_id))),
        "ExecutionBindingSealed pré-dispatch doit être lisible par second client IPC"
    );
    let _ = contract_digest;

    drop(gui_observer);
    drop(worker);
    drop(harness);
    handle.shutdown_graceful("b3 e2e done").await.unwrap();
}
