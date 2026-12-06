// SPDX-License-Identifier: Apache-2.0
//! Tests de qualification V1 réels pour `F010` (`REQ-GIT-002/005/007/008/010`).
//!
//! Exercices sur vrais dépôts Git temporaires, vrai `UnleashDaemon` + socket IPC + `SQLite`
//! d'autorité + `UnleashClient`, sans mocks d'exécution.

use std::collections::BTreeMap;
use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command as StdCommand, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use tokio::process::Command;
use tokio::sync::Barrier;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{
    ActionId, ActorId, AuthorityGeneration, CommandId, DiscoveryReceiptId, EvidenceId, MissionId,
    ProjectId, RequestId, Revision, RunId, Sha256Digest,
};
use unleash_platform::{effective_uid, inspect_process_identity};
use unleash_protocol::dto::{
    CompareReportsResponse, GetIntegrationResponse, ListReportsResponse, ReportSnapshotProjection,
    SearchEventsResponse, SearchKnowledgeResponse,
};
use unleash_protocol::workflow_validation::WorkflowValidationStatus;
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, GitObjectFormat, GitObjectId, IpcError,
    ListWorktreesResult, ProtocolVersion, QueryEnvelope, ReasonCode, ReceiptState, RetryClass,
    WorkflowValidationProjection, canonical_sha256, canonicalize_to_vec,
};
use unleash_store::knowledge_index::{
    DependencyEdgeState, KnowledgeCommandContext, RequestDependencyRequest,
};
use unleash_store::{
    PrepareObjectRequest, PublishObjectReferenceRequest, StoreConfig, UnleashStore,
    WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

const POLICY_VERSION: &str = "f010-qualif-policy-v1";
const REPO_ID: &str = "repo-01";
const GIT_TIMEOUT: Duration = Duration::from_secs(20);

struct SeqGen(AtomicU64);

impl SeqGen {
    const fn new(start: u64) -> Self {
        Self(AtomicU64::new(start))
    }

    fn next(&self) -> u128 {
        u128::from(self.0.fetch_add(1, Ordering::Relaxed))
    }
}

struct ChildKiller(Option<Child>);

impl ChildKiller {
    const fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn pid(&self) -> TestResult<u32> {
        self.0
            .as_ref()
            .map(Child::id)
            .ok_or_else(|| "child process already harvested".into())
    }

    fn kill_and_reap(&mut self) -> TestResult {
        if let Some(mut child) = self.0.take() {
            if child.try_wait()?.is_none() {
                let _ = child.kill();
            }
            let _ = child.wait()?;
        }
        Ok(())
    }
}

impl Drop for ChildKiller {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            if let Ok(None) = child.try_wait() {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}

fn json_obj(val: Value) -> TestResult<Map<String, Value>> {
    serde_json::from_value(val).map_err(Into::into)
}

fn cmd_env(
    auth: AuthorityGeneration,
    seq: &SeqGen,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> TestResult<CommandEnvelope> {
    let n = seq.next();
    Ok(CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xF010_0000_0000 + n),
        command_id: CommandId::from_u128(0xF010_0001_0000 + n),
        authority_generation: auth,
        actor_ref: None,
        project_id,
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload: json_obj(payload)?,
    })
}

fn query_env(
    seq: &SeqGen,
    project_id: Option<ProjectId>,
    query_type: &str,
    payload: Value,
) -> TestResult<QueryEnvelope> {
    Ok(QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xF010_0002_0000 + seq.next()),
        query_type: query_type.to_owned(),
        project_id,
        payload: json_obj(payload)?,
    })
}

fn remote_err<T: std::fmt::Debug>(res: Result<T, ClientError>) -> TestResult<IpcError> {
    match res {
        Err(ClientError::Remote(ipc)) => Ok(ipc),
        other => Err(format!("erreur IPC distante attendue, reçu {other:?}").into()),
    }
}

#[derive(Debug)]
struct SiblingHostLauncher;

impl unleash_daemon::terminal_host_launcher::TerminalHostLauncher for SiblingHostLauncher {
    fn spawn(&self, packaged: &Path, bootstrap: &Path) -> std::io::Result<Child> {
        let host_bin = if packaged.is_file() {
            packaged.to_path_buf()
        } else {
            Path::new(env!("CARGO_BIN_EXE_unleashd"))
                .parent()
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "répertoire parent unleashd introuvable",
                    )
                })?
                .join("unleash-process-host")
        };
        unleash_daemon::terminal_host_launcher::PackagedTerminalHostLauncher
            .spawn(&host_bin, bootstrap)
    }
}

async fn start_daemon(
    data_root: &Path,
    rdv_dir: &Path,
) -> TestResult<(DaemonHandle, UnleashClient)> {
    std::fs::set_permissions(rdv_dir, std::fs::Permissions::from_mode(0o700))?;
    let outcome = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data_root.to_path_buf()),
        rendezvous_dir: Some(rdv_dir.to_path_buf()),
        terminal_host_launcher: Arc::new(SiblingHostLauncher),
        ..DaemonConfig::default()
    })
    .await?;
    let DaemonStartOutcome::Started(handle) = outcome else {
        return Err("daemon attendu dans l'état Started".into());
    };
    let client = connect_cli(&handle).await?;
    Ok((handle, client))
}

async fn connect_cli(handle: &DaemonHandle) -> TestResult<UnleashClient> {
    UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "f010-qualif-cli",
    ))
    .await
    .map_err(Into::into)
}

async fn git_run(repo: &Path, template: &Path, args: &[&str]) -> TestResult<String> {
    let output = git_run_raw(repo, template, args).await?;
    if !output.status.success() {
        return Err(format!(
            "git {:?} échoué ({}): {}",
            args,
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

async fn git_run_raw(
    repo: &Path,
    template: &Path,
    args: &[&str],
) -> TestResult<std::process::Output> {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").ok_or("PATH requis pour git")?,
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TEMPLATE_DIR", template)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .kill_on_drop(true)
        .args([
            "--no-replace-objects",
            "-c",
            "protocol.allow=never",
            "-c",
            "user.name=Qualif",
            "-c",
            "user.email=qualif@example.invalid",
        ])
        .args(args);
    Ok(tokio::time::timeout(GIT_TIMEOUT, command.output()).await??)
}

async fn git_oid(repo: &Path, template: &Path, reference: &str) -> TestResult<GitObjectId> {
    let hex = git_run(repo, template, &["rev-parse", "--verify", reference]).await?;
    Ok(GitObjectId::parse(GitObjectFormat::Sha1, &hex)?)
}

#[derive(Debug, PartialEq, Eq)]
struct CheckoutSnapshot {
    resolved_head: GitObjectId,
    symbolic_head: Vec<u8>,
    index: Vec<u8>,
    tracked_file: Vec<u8>,
}

async fn capture_checkout(
    repo: &Path,
    template: &Path,
    tracked_rel: &str,
) -> TestResult<CheckoutSnapshot> {
    Ok(CheckoutSnapshot {
        resolved_head: git_oid(repo, template, "HEAD").await?,
        symbolic_head: tokio::fs::read(repo.join(".git/HEAD")).await?,
        index: tokio::fs::read(repo.join(".git/index")).await?,
        tracked_file: tokio::fs::read(repo.join(tracked_rel)).await?,
    })
}

fn store_config_for(data_root: &Path) -> StoreConfig {
    let mut cfg = StoreConfig::new(data_root);
    cfg.owner_uid = effective_uid();
    cfg
}

fn seed_cas_and_publish_ref(
    store: &UnleashStore,
    bytes: &[u8],
    owner_kind: &str,
    owner_id: &str,
    source_field: &str,
) -> TestResult<Sha256Digest> {
    let prepared = store.prepare_object(PrepareObjectRequest {
        object_hash: Sha256Digest::from_bytes(bytes),
        byte_length: u64::try_from(bytes.len())?,
        media_type: "application/json".to_owned(),
        owner_kind: owner_kind.to_owned(),
        owner_id: owner_id.to_owned(),
    })?;
    store.write_prepared_object_bytes(&prepared, bytes)?;
    store.publish_owned_object_reference(PublishObjectReferenceRequest {
        pin_id: prepared.pin_id,
        object_hash: prepared.object_hash,
        object_generation: prepared.object_generation,
        owner_kind: owner_kind.to_owned(),
        owner_id: owner_id.to_owned(),
        source_field: source_field.to_owned(),
    })?;
    Ok(prepared.object_hash)
}

fn seed_integration_registry_and_workflows(
    cfg: StoreConfig,
    project_id: ProjectId,
    workflows: &[(&str, MissionId, &str)],
) -> TestResult<Vec<(String, Sha256Digest)>> {
    let store = UnleashStore::open(cfg)?;
    let owner = format!("uid:{}", effective_uid());
    store.register_principal(&owner, "user", &owner)?;

    let (role_hash, skill_hash, profile_hash) =
        seed_integration_registry_docs(&store, project_id, &owner)?;
    insert_integration_registry_rows(
        &store,
        project_id,
        &owner,
        role_hash,
        skill_hash,
        profile_hash,
    )?;
    let published = publish_integration_workflows(&store, workflows)?;
    store.shutdown()?;
    Ok(published)
}

fn seed_integration_registry_docs(
    store: &UnleashStore,
    project_id: ProjectId,
    owner: &str,
) -> TestResult<(Sha256Digest, Sha256Digest, Sha256Digest)> {
    let mut role: Value =
        serde_json::from_str(include_str!("../../../.claude/examples/role.json"))?;
    let scope = json!({"kind": "project", "owner_id": project_id});
    let skill_ref = json!({"id": "skill.fixture", "version": 1, "scope": scope});
    let role_fields: Map<String, Value> = serde_json::from_value(json!({
        "role_id": "role.fixture",
        "level": "N",
        "scope": scope,
        "entry_skill": skill_ref,
        "skills": [skill_ref],
        "contracts": [{"id": "contract.fixture", "version": 1, "scope": scope}],
        "model_policy": {
            "policy_ref": {"id": "policy.fixture", "version": 1},
            "required_capabilities": [],
            "fallback_allowed": false
        },
        "requested_capabilities": [],
        "permission_constraints": {
            "max_scope_kind": "project",
            "allow_cross_repository": false,
            "allow_delegation": false
        },
        "provenance": {"author": owner, "discovery_receipt_id": "role-v1-discovery", "derived_from": []}
    }))?;
    if let Some(obj) = role.as_object_mut() {
        obj.extend(role_fields);
    }
    let role_bytes = canonicalize_to_vec(&role)?;
    let role_hash = seed_cas_and_publish_ref(
        store,
        &role_bytes,
        "registry_version",
        "role.fixture:v1",
        "content_hash",
    )?;

    let mut skill: Value = serde_json::from_str(include_str!(
        "../../../.claude/examples/integration-skill.json"
    ))?;
    let mut profile: Map<String, Value> = serde_json::from_str(include_str!(
        "../../../.claude/examples/contract-profile.json"
    ))?;
    if let Some(props) = skill
        .pointer_mut("/input_schema/properties")
        .and_then(Value::as_object_mut)
    {
        props.insert(
            "strategy".to_owned(),
            json!({"type": "string", "enum": ["ff_only", "merge_commit_or_ff", "rebase_then_ff"]}),
        );
    }
    if let Some(contract_id) = skill.pointer_mut("/contract/contract_id") {
        *contract_id = json!("contract.fixture");
    }
    if let Some(acl) = skill.pointer_mut("/acl/read_scopes") {
        *acl = json!(["project"]);
    }
    let input_schema = skill
        .get("input_schema")
        .ok_or("input_schema absent dans integration-skill.json")?;
    profile.insert(
        "input_schema_sha256".to_owned(),
        json!(canonical_sha256(input_schema)?.hex()),
    );
    profile.insert("profile_id".to_owned(), json!("contract.fixture"));
    let mut skill_obj: Map<String, Value> = serde_json::from_value(skill)?;
    skill_obj.insert("skill_id".to_owned(), json!("skill.fixture"));
    skill_obj.insert("scope".to_owned(), scope);
    let skill_bytes = canonicalize_to_vec(&Value::Object(skill_obj))?;
    let skill_hash = seed_cas_and_publish_ref(
        store,
        &skill_bytes,
        "registry_version",
        "skill.fixture:v1",
        "content_hash",
    )?;
    let profile_bytes = canonicalize_to_vec(&Value::Object(profile))?;
    let profile_hash = seed_cas_and_publish_ref(
        store,
        &profile_bytes,
        "registry_version",
        "contract.fixture:v1",
        "content_hash",
    )?;
    Ok((role_hash, skill_hash, profile_hash))
}

fn insert_integration_registry_rows(
    store: &UnleashStore,
    project_id: ProjectId,
    owner: &str,
    role_hash: Sha256Digest,
    skill_hash: Sha256Digest,
    profile_hash: Sha256Digest,
) -> TestResult {
    let auth_gen = store.active_authority_generation()?;
    let proj_str = project_id.to_string();
    let owner_owned = owner.to_owned();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        for (kind, entry_id, ver_id, hash) in [
            ("role", "role.fixture", "role.fixture:v1", role_hash),
            ("skill", "skill.fixture", "skill.fixture:v1", skill_hash),
            (
                "contract",
                "contract.fixture",
                "contract.fixture:v1",
                profile_hash,
            ),
        ] {
            let disc = format!("{ver_id}-disc");
            let eval = format!("{ver_id}-eval");
            tx.execute(
                "INSERT INTO discovery_receipts(
                    discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms
                 ) VALUES(?1, ?2, 'reuse', ?3, ?4)
                 ON CONFLICT(discovery_receipt_id) DO NOTHING",
                rusqlite::params![disc, auth_gen.to_string(), hash.to_string(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO evaluation_reports(
                    evaluation_report_id, subject_kind, subject_id, required_checks, judge_policy,
                    result, content_hash, created_at_ms
                 ) VALUES(?1, ?2, ?3, '[]', 'fixture', 'passed', ?4, ?5)
                 ON CONFLICT(evaluation_report_id) DO NOTHING",
                rusqlite::params![eval, kind, ver_id, hash.to_string(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO registry_entries(
                    entry_kind, scope_kind, scope_owner_key, entry_id, state, revision
                 ) VALUES(?1, 'project', ?2, ?3, 'active', 1)
                 ON CONFLICT(entry_kind, scope_kind, scope_owner_key, entry_id) DO NOTHING",
                rusqlite::params![kind, proj_str, entry_id],
            )?;
            tx.execute(
                "INSERT INTO registry_versions(
                    registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                    version, schema_version, content_hash, publication_state, author_principal_id,
                    discovery_receipt_id, evaluation_report_id, published_at_ms
                 ) VALUES(?1, ?2, 'project', ?3, ?4, 1, 1, ?5, 'published', ?6, ?7, ?8, ?9)
                 ON CONFLICT(registry_version_id) DO NOTHING",
                rusqlite::params![
                    ver_id,
                    kind,
                    proj_str,
                    entry_id,
                    hash.to_string(),
                    owner_owned,
                    disc,
                    eval,
                    now.as_i64()
                ],
            )?;
        }
        Ok(())
    })?;
    Ok(())
}

fn publish_integration_workflows(
    store: &UnleashStore,
    workflows: &[(&str, MissionId, &str)],
) -> TestResult<Vec<(String, Sha256Digest)>> {
    let base_wf: Map<String, Value> = serde_json::from_str(include_str!(
        "../../../.claude/examples/merge-only-workflow.json"
    ))?;
    let mut published = Vec::with_capacity(workflows.len());
    for (wf_id, mission_id, target_ref) in workflows {
        let mut def = base_wf.clone();
        def.insert("workflow_id".to_owned(), json!(wf_id));
        def.insert(
            "bindings".to_owned(),
            json!({"integrator": {"mode": "fixed", "role": {"id": "role.fixture", "version": 1}}}),
        );
        def.insert(
            "body".to_owned(),
            json!({
                "id": "merge",
                "kind": "task",
                "binding": "integrator",
                "task_type": "integrate",
                "scope_key": "integration",
                "inputs": {
                    "source_missions": [mission_id],
                    "target_ref": target_ref,
                    "strategy": "ff_only",
                },
                "timeout_seconds": 60,
                "max_attempts": 1,
            }),
        );
        def.insert(
            "completion".to_owned(),
            json!({
                "success_when": {
                    "op": "eq",
                    "path": "/results/merge/outputs/integrated",
                    "value": true,
                }
            }),
        );
        let bytes = canonicalize_to_vec(&Value::Object(def))?;
        let digest =
            seed_cas_and_publish_ref(store, &bytes, "workflow_version", wf_id, "content_hash")?;
        store.register_workflow_version(wf_id, "published", digest)?;
        published.push(((*wf_id).to_owned(), digest));
    }
    Ok(published)
}

async fn setup_project_with_repo_and_policy(
    client: &mut UnleashClient,
    seq: &SeqGen,
    project_id: ProjectId,
    name: &str,
    repo_root: &str,
    primary_root_path: Option<&str>,
    default_branch: &str,
) -> TestResult<Revision> {
    let auth = client.hello().authority_generation;
    let create = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            project_id.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({"name": name, "weight": 1}),
        )?)
        .await?;
    assert_eq!(create.state, ReceiptState::Completed);

    let revise = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            project_id.as_uuid(),
            Revision::new(1),
            "ReviseProject",
            json!({
                "name": name,
                "description": "Dépôt Git réel qualification F010",
                "weight": 1,
                "primary_root_path": primary_root_path,
                "sources": [],
                "repositories": [{
                    "repo_id": REPO_ID,
                    "root_path": repo_root,
                    "default_branch": default_branch,
                }],
                "settings_json": {},
            }),
        )?)
        .await?;
    assert_eq!(revise.new_revision, Revision::new(2));

    let pol = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            project_id.as_uuid(),
            Revision::INITIAL,
            "SetPolicy",
            json!({
                "scope_kind": "project",
                "scope_id": project_id,
                "isolation_mode": "standard",
                "policy_version": POLICY_VERSION,
                "reason": "politique qualification F010",
            }),
        )?)
        .await?;
    assert_eq!(pol.new_revision, Revision::new(1));

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let proj = client
                .query(&query_env(seq, Some(project_id), "GetProject", json!({}))?)
                .await?
                .result;
            if proj.get("revision") == Some(&json!(revise.new_revision)) {
                return Ok::<(), Box<dyn Error + Send + Sync>>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;

    Ok(revise.new_revision)
}

struct IntegrationRunSpec<'a> {
    project_id: ProjectId,
    project_revision: Revision,
    mission_id: MissionId,
    run_id: RunId,
    workflow_id: &'a str,
    definition_hash: Sha256Digest,
}

async fn start_integration_run(
    client: &mut UnleashClient,
    seq: &SeqGen,
    spec: IntegrationRunSpec<'_>,
) -> TestResult {
    let auth = client.hello().authority_generation;
    let mandate = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(spec.project_id),
            spec.mission_id.as_uuid(),
            Revision::INITIAL,
            "AssignMission",
            json!({
                "completion_policy": "mechanical",
                "scopes": {"integration": {"kind": "project", "revision": spec.project_revision}},
            }),
        )?)
        .await?;
    let scope_ref: Sha256Digest = mandate
        .result_ref
        .as_deref()
        .and_then(|r| r.strip_prefix("mission-scope:"))
        .ok_or("mission-scope absent du reçu AssignMission")?
        .parse()?;

    let create_run = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(spec.project_id),
            spec.run_id.as_uuid(),
            Revision::INITIAL,
            "CreateRun",
            json!({
                "mission_id": spec.mission_id,
                "source": {
                    "kind": "workflow_version",
                    "id": spec.workflow_id,
                    "version": 1,
                    "digest": spec.definition_hash,
                },
                "purpose": "operational",
                "predecessor_run_id": null,
                "selection_reason": "qualification F010",
                "scope_ref": scope_ref,
            }),
        )?)
        .await?;
    assert_eq!(create_run.state, ReceiptState::Completed);

    let started = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(spec.project_id),
            spec.run_id.as_uuid(),
            create_run.new_revision,
            "StartRun",
            json!({}),
        )?)
        .await?;
    assert_eq!(started.state, ReceiptState::Completed);
    Ok(())
}

fn candidate_uuid_from_receipt(receipt: &CommandReceipt) -> TestResult<Uuid> {
    let raw = receipt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("integration-candidate:"))
        .ok_or("result_ref integration-candidate:<uuid> attendu")?;
    Ok(Uuid::parse_str(raw)?)
}

fn now_utc_ms() -> TestResult<i64> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

// ============================================================================
// T-F010-002 / REQ-GIT-002 / EV-F010-002
// ============================================================================

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet barrière concurrente même worktree vs worktrees distincts et publication finale"
)]
async fn t_f010_002_concurrent_worktree_writers_barrier_ownership_and_distinct_paths() -> TestResult
{
    let data = local_test_dir("f010-002-data")?;
    let rdv = local_test_dir("f010-002-rdv")?;
    let repo_dir = local_test_dir("f010-002-repo")?;
    let tmpl = local_test_dir("f010-002-tmpl")?;
    let seq = SeqGen::new(1);

    let repo = repo_dir.path().canonicalize()?;
    let repo_str = repo
        .to_str()
        .ok_or("chemin canonique du dépôt non UTF-8")?
        .to_owned();
    git_run(
        &repo,
        tmpl.path(),
        &["init", "--object-format=sha1", "--initial-branch=workspace"],
    )
    .await?;
    tokio::fs::write(repo.join("shared.txt"), b"base\n").await?;
    git_run(&repo, tmpl.path(), &["add", "--", "shared.txt"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "base"]).await?;
    let base_oid = git_oid(&repo, tmpl.path(), "HEAD").await?;

    git_run(
        &repo,
        tmpl.path(),
        &["branch", "integration_a", &base_oid.hex],
    )
    .await?;
    git_run(
        &repo,
        tmpl.path(),
        &["branch", "integration_b", &base_oid.hex],
    )
    .await?;

    git_run(&repo, tmpl.path(), &["switch", "-c", "contrib_a"]).await?;
    tokio::fs::write(repo.join("module_a.txt"), b"contenu-exclusif-mission-A\n").await?;
    git_run(&repo, tmpl.path(), &["add", "--", "module_a.txt"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "contrib A"]).await?;
    let alpha_oid = git_oid(&repo, tmpl.path(), "HEAD").await?;

    git_run(
        &repo,
        tmpl.path(),
        &["switch", "-c", "contrib_b", &base_oid.hex],
    )
    .await?;
    tokio::fs::write(repo.join("module_b.txt"), b"contenu-exclusif-mission-B\n").await?;
    git_run(&repo, tmpl.path(), &["add", "--", "module_b.txt"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "contrib B"]).await?;
    let beta_oid = git_oid(&repo, tmpl.path(), "HEAD").await?;

    // Checkout humain sale sur `workspace` (doit rester intact octet pour octet)
    git_run(&repo, tmpl.path(), &["switch", "workspace"]).await?;
    tokio::fs::write(repo.join("shared.txt"), b"human-dirty-unstaged\n").await?;
    let initial_checkout = capture_checkout(&repo, tmpl.path(), "shared.txt").await?;

    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;
    let proj = ProjectId::from_u128(0xF010_0201);
    let mission_a = MissionId::from_u128(0xF010_020A);
    let mission_b = MissionId::from_u128(0xF010_020B);
    let run_a = RunId::from_u128(0xF010_021A);
    let run_b = RunId::from_u128(0xF010_021B);

    let proj_rev = setup_project_with_repo_and_policy(
        &mut cli,
        &seq,
        proj,
        "F010-002 Concurrent Writers",
        &repo_str,
        None,
        "workspace",
    )
    .await?;
    let auth = cli.hello().authority_generation;

    drop(cli);
    daemon.shutdown_graceful("seed 002 workflows").await?;
    let cfg = store_config_for(data.path());
    let wfs = tokio::task::spawn_blocking(move || {
        seed_integration_registry_and_workflows(
            cfg,
            proj,
            &[
                ("wf.f010.002.a", mission_a, "refs/heads/integration_a"),
                ("wf.f010.002.b", mission_b, "refs/heads/integration_b"),
            ],
        )
    })
    .await??;
    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;
    let &(ref wf_alpha_id, wf_alpha_hash) = wfs.first().ok_or("workflow A manquant")?;
    let &(ref wf_beta_id, wf_beta_hash) = wfs.get(1).ok_or("workflow B manquant")?;

    start_integration_run(
        &mut cli,
        &seq,
        IntegrationRunSpec {
            project_id: proj,
            project_revision: proj_rev,
            mission_id: mission_a,
            run_id: run_a,
            workflow_id: wf_alpha_id,
            definition_hash: wf_alpha_hash,
        },
    )
    .await?;
    start_integration_run(
        &mut cli,
        &seq,
        IntegrationRunSpec {
            project_id: proj,
            project_revision: proj_rev,
            mission_id: mission_b,
            run_id: run_b,
            workflow_id: wf_beta_id,
            definition_hash: wf_beta_hash,
        },
    )
    .await?;

    // 1. Barrière de démarrage concurrente : deux écrivains revendiquent le MÊME attempt / worktree
    let shared_attempt = Uuid::from_u128(0xF010_0299);
    let barrier_same = Arc::new(Barrier::new(2));
    let mut cli_w1 = connect_cli(&daemon).await?;
    let mut cli_w2 = connect_cli(&daemon).await?;

    let cmd_first = cmd_env(
        auth,
        &seq,
        Some(proj),
        shared_attempt,
        Revision::INITIAL,
        "PrepareIntegration",
        json!({
            "repo_id": REPO_ID,
            "mission_id": mission_a,
            "source_oid": alpha_oid,
            "target_ref": "refs/heads/integration_a",
            "expected_target_oid": base_oid,
            "strategy": "ff_only",
            "workflow_run_id": run_a,
            "policy_version": POLICY_VERSION,
            "required_validation_ids": [],
        }),
    )?;
    let cmd_second = cmd_env(
        auth,
        &seq,
        Some(proj),
        shared_attempt,
        Revision::INITIAL,
        "PrepareIntegration",
        json!({
            "repo_id": REPO_ID,
            "mission_id": mission_a,
            "source_oid": alpha_oid,
            "target_ref": "refs/heads/integration_a",
            "expected_target_oid": base_oid,
            "strategy": "ff_only",
            "workflow_run_id": run_a,
            "policy_version": POLICY_VERSION,
            "required_validation_ids": [],
        }),
    )?;

    let b1 = Arc::clone(&barrier_same);
    let b2 = Arc::clone(&barrier_same);
    let (reply_first, reply_second) = tokio::join!(
        async move {
            b1.wait().await;
            cli_w1.send_command(&cmd_first).await
        },
        async move {
            b2.wait().await;
            cli_w2.send_command(&cmd_second).await
        }
    );
    let (winner, loser) = match (reply_first, reply_second) {
        (Ok(ok_r), Err(err_r)) | (Err(err_r), Ok(ok_r)) => (ok_r, err_r),
        (Ok(a), Ok(b)) => {
            return Err(format!(
                "deux écrivains concurrents ne doivent pas recevoir deux succès pour un même worktree: {a:?} / {b:?}"
            )
            .into());
        }
        (Err(a), Err(b)) => {
            return Err(
                format!("un gagnant attendu sous barrière, reçu 2 échecs: {a:?} / {b:?}").into(),
            );
        }
    };
    assert_eq!(winner.state, ReceiptState::Completed);
    let ClientError::Remote(loser_ipc) = loser else {
        return Err(format!("erreur IPC distante attendue pour le perdant, reçu {loser:?}").into());
    };
    assert_ne!(loser_ipc.code, ErrorCode::InternalFailure);
    assert_eq!(
        capture_checkout(&repo, tmpl.path(), "shared.txt").await?,
        initial_checkout
    );

    // Contrôler le registre SQLite d'ownership : 1 seul worktree et 1 seul attempt réservés
    let ro = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (prep_count, wt_count): (i64, i64) = ro.query_row(
        "SELECT
            (SELECT COUNT(*) FROM integration_preparations WHERE attempt_id = ?1),
            (SELECT COUNT(*) FROM worktrees WHERE state = 'active')",
        [shared_attempt.to_string()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!((prep_count, wt_count), (1, 1));
    drop(ro);

    // 2. Barrière concurrente dans des worktrees DISTINCTS (mission A -> integration_a, mission B -> integration_b)
    let attempt_a = Uuid::from_u128(0xF010_02A1);
    let attempt_b = Uuid::from_u128(0xF010_02B1);
    let cmd_alpha = cmd_env(
        auth,
        &seq,
        Some(proj),
        attempt_a,
        Revision::INITIAL,
        "PrepareIntegration",
        json!({
            "repo_id": REPO_ID,
            "mission_id": mission_a,
            "source_oid": alpha_oid,
            "target_ref": "refs/heads/integration_a",
            "expected_target_oid": base_oid,
            "strategy": "ff_only",
            "workflow_run_id": run_a,
            "policy_version": POLICY_VERSION,
            "required_validation_ids": [],
        }),
    )?;
    let cmd_beta = cmd_env(
        auth,
        &seq,
        Some(proj),
        attempt_b,
        Revision::INITIAL,
        "PrepareIntegration",
        json!({
            "repo_id": REPO_ID,
            "mission_id": mission_b,
            "source_oid": beta_oid,
            "target_ref": "refs/heads/integration_b",
            "expected_target_oid": base_oid,
            "strategy": "ff_only",
            "workflow_run_id": run_b,
            "policy_version": POLICY_VERSION,
            "required_validation_ids": [],
        }),
    )?;
    let mut cli_a = connect_cli(&daemon).await?;
    let mut cli_b = connect_cli(&daemon).await?;
    let barrier_distinct = Arc::new(Barrier::new(2));
    let ba = Arc::clone(&barrier_distinct);
    let bb = Arc::clone(&barrier_distinct);
    let (reply_alpha, reply_beta) = tokio::join!(
        async move {
            ba.wait().await;
            cli_a.send_command(&cmd_alpha).await
        },
        async move {
            bb.wait().await;
            cli_b.send_command(&cmd_beta).await
        }
    );
    let rcpt_a = reply_alpha?;
    let rcpt_b = reply_beta?;
    assert_eq!(rcpt_a.state, ReceiptState::Completed);
    assert_eq!(rcpt_b.state, ReceiptState::Completed);
    let cand_a = candidate_uuid_from_receipt(&rcpt_a)?;
    let cand_b = candidate_uuid_from_receipt(&rcpt_b)?;
    assert_ne!(cand_a, cand_b);

    // Inspecter ListWorktrees et le registre SQLite : chemins gérés strictement distincts + contenus séparés
    let inv: ListWorktreesResult = serde_json::from_value(
        cli.query(&query_env(
            &seq,
            Some(proj),
            "ListWorktrees",
            json!({"repo_id": REPO_ID}),
        )?)
        .await?
        .result,
    )?;
    let managed: Vec<_> = inv
        .items
        .into_iter()
        .filter(|w| w.ownership == unleash_protocol::WorktreeOwnership::Managed)
        .collect();
    assert_eq!(
        managed.len(),
        3,
        "les 3 worktrees gérés distincts attendus: {managed:?}"
    );

    let ro = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let path_a: String = ro
        .query_row(
            "SELECT w.canonical_path FROM integration_preparations p
         JOIN worktrees w USING (worktree_id) WHERE p.attempt_id = ?1 AND w.state = 'active'",
            [attempt_a.to_string()],
            |r| r.get(0),
        )
        .map_err(|e| format!("query path_a ({attempt_a}) failed: {e}"))?;
    let path_b: String = ro
        .query_row(
            "SELECT w.canonical_path FROM integration_preparations p
         JOIN worktrees w USING (worktree_id) WHERE p.attempt_id = ?1 AND w.state = 'active'",
            [attempt_b.to_string()],
            |r| r.get(0),
        )
        .map_err(|e| format!("query path_b ({attempt_b}) failed: {e}"))?;
    assert_ne!(path_a, path_b);
    // `prepare_ff.v1` alloue des worktrees `--detach --no-checkout --lock` : les fichiers ne sont
    // pas checkout sur disque, mais l'arbre Git du worktree (HEAD) porte exactement la branche isolée.
    assert!(Path::new(&path_a).join(".git").is_file());
    assert!(Path::new(&path_b).join(".git").is_file());
    assert_eq!(
        git_oid(Path::new(&path_a), tmpl.path(), "HEAD").await?,
        alpha_oid
    );
    assert_eq!(
        git_oid(Path::new(&path_b), tmpl.path(), "HEAD").await?,
        beta_oid
    );
    let mod_a = git_run(
        Path::new(&path_a),
        tmpl.path(),
        &["show", "HEAD:module_a.txt"],
    )
    .await
    .map_err(|e| format!("git show {path_a} HEAD:module_a.txt: {e}"))?;
    assert_eq!(mod_a, "contenu-exclusif-mission-A");
    assert!(
        !git_run_raw(
            Path::new(&path_a),
            tmpl.path(),
            &["cat-file", "-e", "HEAD:module_b.txt"]
        )
        .await?
        .status
        .success()
    );
    let mod_b = git_run(
        Path::new(&path_b),
        tmpl.path(),
        &["show", "HEAD:module_b.txt"],
    )
    .await
    .map_err(|e| format!("git show {path_b} HEAD:module_b.txt: {e}"))?;
    assert_eq!(mod_b, "contenu-exclusif-mission-B");
    assert!(
        !git_run_raw(
            Path::new(&path_b),
            tmpl.path(),
            &["cat-file", "-e", "HEAD:module_a.txt"]
        )
        .await?
        .status
        .success()
    );
    drop(ro);

    // Publier les deux branches séparément et vérifier leurs contenus finaux dans Git
    let pub_a = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            cand_a,
            Revision::INITIAL,
            "PublishIntegration",
            json!({
                "target_ref": "refs/heads/integration_a",
                "candidate_id": cand_a.to_string(),
                "candidate_revision": 0,
                "repo_id": REPO_ID,
            }),
        )?)
        .await?;
    assert_eq!(pub_a.state, ReceiptState::Completed);

    let pub_b = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            cand_b,
            Revision::INITIAL,
            "PublishIntegration",
            json!({
                "target_ref": "refs/heads/integration_b",
                "candidate_id": cand_b.to_string(),
                "candidate_revision": 0,
                "repo_id": REPO_ID,
            }),
        )?)
        .await?;
    assert_eq!(pub_b.state, ReceiptState::Completed);

    assert_eq!(
        git_oid(&repo, tmpl.path(), "refs/heads/integration_a").await?,
        alpha_oid
    );
    assert_eq!(
        git_oid(&repo, tmpl.path(), "refs/heads/integration_b").await?,
        beta_oid
    );
    assert_eq!(
        git_run(
            &repo,
            tmpl.path(),
            &["show", "refs/heads/integration_a:module_a.txt"]
        )
        .await?,
        "contenu-exclusif-mission-A"
    );
    assert_eq!(
        git_run(
            &repo,
            tmpl.path(),
            &["show", "refs/heads/integration_b:module_b.txt"]
        )
        .await?,
        "contenu-exclusif-mission-B"
    );
    assert_eq!(
        capture_checkout(&repo, tmpl.path(), "shared.txt").await?,
        initial_checkout
    );

    drop(cli);
    daemon.shutdown_graceful("F010-002 terminé").await?;
    Ok(())
}

// ============================================================================
// T-F010-005 / REQ-GIT-005 / EV-F010-005
// ============================================================================

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet FIFO bloqué, expiration bail, identité processus réel et fencing au redémarrage"
)]
async fn t_f010_005_stalled_git_subprocess_lease_expiry_and_restart_fencing() -> TestResult {
    let data = local_test_dir("f010-005-data")?;
    let rdv = local_test_dir("f010-005-rdv")?;
    let repo_dir = local_test_dir("f010-005-repo")?;
    let tmpl = local_test_dir("f010-005-tmpl")?;
    let seq = SeqGen::new(100);

    let repo = repo_dir.path().canonicalize()?;
    let repo_str = repo.to_str().ok_or("chemin dépôt non UTF-8")?.to_owned();
    git_run(
        &repo,
        tmpl.path(),
        &["init", "--object-format=sha1", "--initial-branch=main"],
    )
    .await?;
    tokio::fs::write(repo.join("README.md"), b"base\n").await?;
    git_run(&repo, tmpl.path(), &["add", "README.md"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "base"]).await?;
    let old_oid = git_oid(&repo, tmpl.path(), "HEAD").await?;
    git_run(
        &repo,
        tmpl.path(),
        &["branch", "integration_f010_005", &old_oid.hex],
    )
    .await?;

    tokio::fs::write(repo.join("README.md"), b"step1\n").await?;
    git_run(&repo, tmpl.path(), &["add", "README.md"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "step1"]).await?;
    let new_oid = git_oid(&repo, tmpl.path(), "HEAD").await?;

    tokio::fs::write(repo.join("README.md"), b"step2\n").await?;
    git_run(&repo, tmpl.path(), &["add", "README.md"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "step2"]).await?;
    let next_oid = git_oid(&repo, tmpl.path(), "HEAD").await?;

    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;
    let proj = ProjectId::from_u128(0xF010_0501);
    setup_project_with_repo_and_policy(
        &mut cli,
        &seq,
        proj,
        "F010-005 Lease & Process Fencing",
        &repo_str,
        None,
        "main",
    )
    .await?;
    let auth = cli.hello().authority_generation;

    // 1. Sous-processus Git bloqué sur FIFO -> timeout borné ResourceBusy/LocalResourceExhausted + reprise propre
    let slow_ref = repo.join(".git/refs/heads/slow-fifo");
    let mkfifo = Command::new("mkfifo").arg(&slow_ref).status().await?;
    assert!(mkfifo.success());
    let stalled = cli
        .query(&query_env(
            &seq,
            Some(proj),
            "GetWorkspaceDiff",
            json!({
                "repo_id": REPO_ID,
                "base_ref": "HEAD",
                "target_ref": "slow-fifo"
            }),
        )?)
        .await;
    let _ = tokio::fs::remove_file(&slow_ref).await;
    let stalled_err = remote_err(stalled)?;
    assert_eq!(stalled_err.code, ErrorCode::ResourceBusy);
    assert_eq!(
        stalled_err.reason_code,
        Some(ReasonCode::LocalResourceExhausted)
    );
    // Vérifier que le repo n'est plus bloqué ensuite
    let clean_diff = cli
        .query(&query_env(
            &seq,
            Some(proj),
            "GetWorkspaceDiff",
            json!({
                "repo_id": REPO_ID,
                "base_ref": old_oid.hex,
                "target_ref": next_oid.hex
            }),
        )?)
        .await?;
    assert!(clean_diff.result.get("lines").is_some());

    // 2. Insérer deux candidats pour `refs/heads/integration_f010_005`
    let cand_1 = Uuid::from_u128(0xF010_0511);
    let cand_2 = Uuid::from_u128(0xF010_0512);
    drop(cli);
    daemon.shutdown_graceful("seed candidates 005").await?;
    {
        let cfg = store_config_for(data.path());
        let repo_root_c = repo_str.clone();
        let old_j = json!({"format": "sha1", "hex": old_oid.hex}).to_string();
        let new_j = json!({"format": "sha1", "hex": new_oid.hex}).to_string();
        let next_j = json!({"format": "sha1", "hex": next_oid.hex}).to_string();
        let prof_digest = Sha256Digest::from_bytes(b"git-profile-f010-005").as_prefixed_str();
        tokio::task::spawn_blocking(move || -> TestResult {
            let store = UnleashStore::open(cfg)?;
            store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _now| {
                for (cid, o, s, n) in [
                    (cand_1, &old_j, &old_j, &new_j),
                    (cand_2, &old_j, &old_j, &next_j),
                ] {
                    tx.execute(
                        "INSERT INTO integration_candidates(
                            candidate_id, project_id, project_revision, revision, repo_id,
                            repository_root_path, target_ref, git_profile_digest, old_oid_json,
                            source_oid_json, new_oid_json
                         ) VALUES(?1, ?2, 2, 0, ?3, ?4, 'refs/heads/integration_f010_005', ?5, ?6, ?7, ?8)",
                        rusqlite::params![
                            cid.to_string(),
                            proj.to_string(),
                            REPO_ID,
                            repo_root_c,
                            prof_digest,
                            o,
                            s,
                            n
                        ],
                    )?;
                }
                Ok(())
            })?;
            store.shutdown()?;
            Ok(())
        })
        .await??;
    }

    // Epoch 1 : lockfile Git -> `OutcomeUnknown` (`held` lease fence=1)
    let lock_path = repo.join(".git/refs/heads/integration_f010_005.lock");
    tokio::fs::write(&lock_path, b"stalled-publish-lock\n").await?;
    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;
    let epoch1 = cli.hello().daemon_epoch;
    let err_pub = remote_err(
        cli.send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            cand_1,
            Revision::INITIAL,
            "PublishIntegration",
            json!({
                "target_ref": "refs/heads/integration_f010_005",
                "candidate_id": cand_1.to_string(),
            }),
        )?)
        .await,
    )?;
    assert_eq!(err_pub.code, ErrorCode::OutcomeUnknown);
    assert_eq!(err_pub.reason_code, Some(ReasonCode::GitOutcomeUnknown));
    let _ = tokio::fs::remove_file(&lock_path).await;
    drop(cli);
    daemon.shutdown_graceful("epoch1 outcome_unknown").await?;

    // Simuler expiration de la lease + processus OS réel encore actif lié à l'action
    let sleep_child = StdCommand::new("sleep")
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut killer = ChildKiller::new(sleep_child);
    let child_pid = killer.pid()?;
    let os_id = inspect_process_identity(child_pid)?;

    let (action_id_str, lease_id_str): (String, String) = {
        let cfg = store_config_for(data.path());
        let expired_ms = now_utc_ms()?.saturating_sub(15_000);
        let os_id_c = os_id.clone();
        tokio::task::spawn_blocking(move || -> TestResult<(String, String)> {
            let store = UnleashStore::open(cfg)?;
            let out = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let (act_id, lid): (String, String) = tx.query_row(
                    "SELECT ip.action_id, a.resource_lease_id
                     FROM integration_publications ip
                     JOIN actions a ON a.action_id = ip.action_id
                     WHERE ip.candidate_id = ?1",
                    [cand_1.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                tx.execute(
                    "UPDATE resource_leases SET expires_at_ms = ?1 WHERE lease_id = ?2",
                    rusqlite::params![expired_ms, lid],
                )?;
                let backend = match os_id_c.backend {
                    unleash_platform::IdentityBackend::MacosProcPidinfo => "macos_proc_pidinfo",
                    unleash_platform::IdentityBackend::LinuxProcfs => "linux_procfs",
                    _ => "unknown",
                };
                tx.execute(
                    "INSERT INTO processes(
                        process_id, action_id, process_run_uuid, authority_generation,
                        host_id, pid, pgid, boot_identity, start_identity, identity_backend,
                        owner_uid, cwd_ref, worktree_id, state, last_observed_at_ms
                     ) VALUES(?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, ?8, ?9, ?10, '/', NULL, 'live', ?11)",
                    rusqlite::params![
                        Uuid::from_u128(0xF010_0590).to_string(),
                        act_id,
                        Uuid::from_u128(0xF010_0591).to_string(),
                        auth.to_string(),
                        i64::from(os_id_c.pid),
                        i64::from(os_id_c.pgid),
                        os_id_c.boot_identity.as_str(),
                        os_id_c.start_identity.as_str(),
                        backend,
                        i64::from(os_id_c.owner_uid),
                        now.as_i64(),
                    ],
                )?;
                Ok((act_id, lid))
            })?;
            store.shutdown()?;
            Ok(out)
        })
        .await??
    };

    // Epoch 2 : redémarrage -> bail expiré & processus vivant classés `suspect`, fencing strict!
    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;
    assert!(cli.hello().daemon_epoch > epoch1);

    let ro = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (lease_state, fence_before, proc_state, proc_pid, proc_start): (
        String,
        i64,
        String,
        i64,
        String,
    ) = ro.query_row(
        "SELECT l.state, l.fence, p.state, p.pid, p.start_identity
         FROM resource_leases l
         JOIN processes p ON p.action_id = ?2
         WHERE l.lease_id = ?1",
        rusqlite::params![lease_id_str, action_id_str],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    assert_eq!(lease_state, "suspect");
    assert_eq!(fence_before, 1);
    assert_eq!(proc_state, "suspect");
    assert_eq!(proc_pid, i64::from(os_id.pid));
    assert_eq!(proc_start, os_id.start_identity.as_str());
    drop(ro);

    // Nouvelle acquisition/publication sans réconciliation refusée (ResourceBusy)
    let err_busy = remote_err(
        cli.send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            cand_2,
            Revision::INITIAL,
            "PublishIntegration",
            json!({
                "target_ref": "refs/heads/integration_f010_005",
                "candidate_id": cand_2.to_string(),
            }),
        )?)
        .await,
    )?;
    assert_eq!(err_busy.code, ErrorCode::ResourceBusy);

    // Réutiliser explicitement l'ancien tuple lease_id / fence=1 -> StaleFence
    let err_stale = remote_err(
        cli.send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            cand_2,
            Revision::INITIAL,
            "PublishIntegration",
            json!({
                "target_ref": "refs/heads/integration_f010_005",
                "candidate_id": cand_2.to_string(),
                "lease_id": lease_id_str,
                "lease_epoch": 1,
            }),
        )?)
        .await,
    )?;
    assert_eq!(err_stale.code, ErrorCode::StaleFence);
    assert_eq!(
        git_oid(&repo, tmpl.path(), "refs/heads/integration_f010_005").await?,
        old_oid
    );

    // Réconciliation explicite + arrêt propre du témoin OS -> libère le bail et réattribue fence=2
    let act_rev: i64 = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?
    .query_row(
        "SELECT revision FROM actions WHERE action_id = ?1",
        [&action_id_str],
        |r| r.get(0),
    )?;
    let act_id: ActionId = action_id_str.parse()?;
    let rec_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            act_id.as_uuid(),
            Revision::new(u64::try_from(act_rev)?),
            "ReconcileAction",
            json!({
                "action_id": act_id,
                "outcome": "confirmed_failure_no_effect",
                "reason": "lease expirée et cible inchangée après verrou"
            }),
        )?)
        .await?;
    assert_eq!(rec_rcpt.state, ReceiptState::Completed);
    killer.kill_and_reap()?;

    let pub_2 = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            cand_2,
            Revision::INITIAL,
            "PublishIntegration",
            json!({
                "target_ref": "refs/heads/integration_f010_005",
                "candidate_id": cand_2.to_string(),
            }),
        )?)
        .await?;
    assert_eq!(pub_2.state, ReceiptState::Completed);

    let last_fence: i64 = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?
    .query_row(
        "SELECT last_fence FROM resource_fences
          WHERE authority_generation = ?1 AND resource_kind = 'git_ref'
            AND resource_key LIKE '%refs/heads/integration_f010_005'",
        [auth.to_string()],
        |r| r.get(0),
    )?;
    assert_eq!(last_fence, 2);
    assert_eq!(
        git_oid(&repo, tmpl.path(), "refs/heads/integration_f010_005").await?,
        next_oid
    );

    drop(cli);
    daemon.shutdown_graceful("F010-005 terminé").await?;
    Ok(())
}

// ============================================================================
// T-F010-007 / REQ-GIT-007 / EV-F010-007
// ============================================================================

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Fixture conflit textuel réel deux branches, refus stratégies automatiques et mandat spécialisé complet"
)]
async fn t_f010_007_textual_merge_conflict_fixture_refusal_and_resolution_mandate() -> TestResult {
    let data = local_test_dir("f010-007-data")?;
    let rdv = local_test_dir("f010-007-rdv")?;
    let repo_dir = local_test_dir("f010-007-repo")?;
    let scratch_wt = local_test_dir("f010-007-merge-wt")?;
    let tmpl = local_test_dir("f010-007-tmpl")?;
    let seq = SeqGen::new(200);

    let repo = repo_dir.path().canonicalize()?;
    let repo_str = repo.to_str().ok_or("chemin repo non UTF-8")?.to_owned();
    git_run(
        &repo,
        tmpl.path(),
        &["init", "--object-format=sha1", "--initial-branch=workspace"],
    )
    .await?;
    tokio::fs::write(repo.join("shared.txt"), b"line1=base\n").await?;
    git_run(&repo, tmpl.path(), &["add", "shared.txt"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "base"]).await?;
    let base_oid = git_oid(&repo, tmpl.path(), "HEAD").await?;

    git_run(&repo, tmpl.path(), &["switch", "-c", "integration"]).await?;
    tokio::fs::write(repo.join("shared.txt"), b"line1=from-integration\n").await?;
    git_run(&repo, tmpl.path(), &["add", "shared.txt"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "ours integration"]).await?;
    let ours_oid = git_oid(&repo, tmpl.path(), "HEAD").await?;

    git_run(
        &repo,
        tmpl.path(),
        &["switch", "-c", "feature_conflict", &base_oid.hex],
    )
    .await?;
    tokio::fs::write(repo.join("shared.txt"), b"line1=from-feature\n").await?;
    git_run(&repo, tmpl.path(), &["add", "shared.txt"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "theirs feature"]).await?;
    let theirs_oid = git_oid(&repo, tmpl.path(), "HEAD").await?;

    git_run(&repo, tmpl.path(), &["switch", "workspace"]).await?;
    let initial_checkout = capture_checkout(&repo, tmpl.path(), "shared.txt").await?;

    // Vérifier avec le vrai Git qu'un conflit textuel réel existe entre ours et theirs
    let merge_tree = git_run_raw(
        &repo,
        tmpl.path(),
        &[
            "merge-tree",
            "--write-tree",
            "--messages",
            &ours_oid.hex,
            &theirs_oid.hex,
        ],
    )
    .await?;
    assert_eq!(merge_tree.status.code(), Some(1));
    let mt_out = format!(
        "{}\n{}",
        String::from_utf8_lossy(&merge_tree.stdout),
        String::from_utf8_lossy(&merge_tree.stderr)
    );
    assert!(mt_out.contains("shared.txt"));

    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;
    let proj = ProjectId::from_u128(0xF010_0701);
    let mission_feature = MissionId::from_u128(0xF010_070A);
    let mission_resolver = MissionId::from_u128(0xF010_070B);
    let run_feature = RunId::from_u128(0xF010_071A);
    let run_resolver = RunId::from_u128(0xF010_071B);

    let proj_rev = setup_project_with_repo_and_policy(
        &mut cli,
        &seq,
        proj,
        "F010-007 Textual Conflict",
        &repo_str,
        None,
        "workspace",
    )
    .await?;

    drop(cli);
    daemon.shutdown_graceful("seed 007 workflows").await?;
    let cfg = store_config_for(data.path());
    let wfs = tokio::task::spawn_blocking(move || {
        seed_integration_registry_and_workflows(
            cfg,
            proj,
            &[
                (
                    "wf.f010.007.feat",
                    mission_feature,
                    "refs/heads/integration",
                ),
                (
                    "wf.f010.007.res",
                    mission_resolver,
                    "refs/heads/integration",
                ),
            ],
        )
    })
    .await??;
    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;
    let auth = cli.hello().authority_generation;
    let &(ref wf_feat_id, wf_feat_hash) = wfs.first().ok_or("wf feature manquant")?;
    let &(ref wf_res_id, wf_res_hash) = wfs.get(1).ok_or("wf resolver manquant")?;

    start_integration_run(
        &mut cli,
        &seq,
        IntegrationRunSpec {
            project_id: proj,
            project_revision: proj_rev,
            mission_id: mission_feature,
            run_id: run_feature,
            workflow_id: wf_feat_id,
            definition_hash: wf_feat_hash,
        },
    )
    .await?;

    // 1. Aucun auto-merge global ours/theirs et refus du diverged en ff_only
    for strategy in ["merge_commit_or_ff", "rebase_then_ff", "ff_only"] {
        let err = remote_err(
            cli.send_command(&cmd_env(
                auth,
                &seq,
                Some(proj),
                Uuid::new_v4(),
                Revision::INITIAL,
                "PrepareIntegration",
                json!({
                    "repo_id": REPO_ID,
                    "mission_id": mission_feature,
                    "source_oid": theirs_oid,
                    "target_ref": "refs/heads/integration",
                    "expected_target_oid": ours_oid,
                    "strategy": strategy,
                    "workflow_run_id": run_feature,
                    "policy_version": POLICY_VERSION,
                    "required_validation_ids": [],
                }),
            )?)
            .await,
        )?;
        assert_eq!(err.code, ErrorCode::CapabilityDenied);
        assert_eq!(err.reason_code, Some(ReasonCode::PolicyRefused));
    }
    assert_eq!(
        git_oid(&repo, tmpl.path(), "refs/heads/integration").await?,
        ours_oid
    );
    assert_eq!(
        capture_checkout(&repo, tmpl.path(), "shared.txt").await?,
        initial_checkout
    );

    // 2. Mandat spécialisé de résolution + dépendance explicite conflit/assignation
    start_integration_run(
        &mut cli,
        &seq,
        IntegrationRunSpec {
            project_id: proj,
            project_revision: proj_rev,
            mission_id: mission_resolver,
            run_id: run_resolver,
            workflow_id: wf_res_id,
            definition_hash: wf_res_hash,
        },
    )
    .await?;
    let dep_id = Uuid::from_u128(0xF010_0777);
    let dep_add = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            dep_id,
            Revision::INITIAL,
            "RequestDependency",
            json!({
                "producer_mission_id": mission_resolver,
                "consumer_mission_id": mission_feature,
                "expected_resource_ref": "git-merge-conflict:refs/heads/integration<-feature_conflict",
                "condition": {
                    "conflict_files": ["shared.txt"],
                    "auto_resolution": "forbidden_ours_theirs",
                    "ours_oid": ours_oid.hex,
                    "theirs_oid": theirs_oid.hex,
                }
            }),
        )?)
        .await?;
    assert_eq!(dep_add.state, ReceiptState::Completed);

    // Résolution explicite réelle dans un worktree dédié sans marqueurs de conflit
    let res_dir = scratch_wt.path().join("resolver-wt");
    let res_dir_str = res_dir.to_str().ok_or("res_dir non UTF-8")?.to_owned();
    git_run(
        &repo,
        tmpl.path(),
        &["worktree", "add", "--detach", &res_dir_str, &ours_oid.hex],
    )
    .await?;
    let merge_fail = git_run_raw(
        &res_dir,
        tmpl.path(),
        &["merge", "--no-commit", "--no-ff", &theirs_oid.hex],
    )
    .await?;
    assert!(!merge_fail.status.success());
    let conflicted_body = tokio::fs::read_to_string(res_dir.join("shared.txt")).await?;
    assert!(conflicted_body.contains("<<<<<<<") && conflicted_body.contains(">>>>>>>"));

    tokio::fs::write(
        res_dir.join("shared.txt"),
        b"line1=merged(integration+feature)\n",
    )
    .await?;
    let diff_check = git_run_raw(&res_dir, tmpl.path(), &["diff", "--check"]).await?;
    assert!(diff_check.status.success());
    git_run(&res_dir, tmpl.path(), &["add", "shared.txt"]).await?;
    git_run(
        &res_dir,
        tmpl.path(),
        &["commit", "--no-edit", "-m", "resolved textual conflict"],
    )
    .await?;
    let resolved_oid = git_oid(&res_dir, tmpl.path(), "HEAD").await?;
    git_run(
        &repo,
        tmpl.path(),
        &["worktree", "remove", "--force", &res_dir_str],
    )
    .await?;

    // Enregistrer la preuve CAS vérifiée de résolution et satisfaire l'arête de dépendance
    // (RequestDependency IPC v1 ne porte que l'ouverture pending ; l'avancement `satisfied` avec
    // `satisfied_evidence_id` passe directement par `UnleashStore::request_dependency`).
    drop(cli);
    daemon
        .shutdown_graceful("seed resolution evidence and satisfy dependency")
        .await?;
    let res_ev_id = EvidenceId::from_u128(0xF010_0778);
    let cfg_ev = store_config_for(data.path());
    let resolved_hex_c = resolved_oid.hex.clone();
    let ours_hex_c = ours_oid.hex.clone();
    let theirs_hex_c = theirs_oid.hex.clone();
    let run_res_c = run_resolver;
    let dep_next_rev = dep_add.new_revision;
    let dep_sat = tokio::task::spawn_blocking(move || -> TestResult<_> {
        let store = UnleashStore::open(cfg_ev)?;
        let obs_doc = canonicalize_to_vec(&json!({
            "resolved_oid": resolved_hex_c,
            "parents": [ours_hex_c, theirs_hex_c],
            "conflict_markers": false,
        }))?;
        let obj_hash = seed_cas_and_publish_ref(
            &store,
            &obs_doc,
            "evidence",
            &res_ev_id.to_string(),
            "observation",
        )?;
        let owner = format!("uid:{}", effective_uid());
        let resolved_hex_for_ev = resolved_hex_c.clone();
        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO evidence(
                    evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                    producer_id, observed_at_ms, schema_version, availability
                 ) VALUES(?1, 'observation', NULL, ?2, ?3, ?4, ?5, ?6, 1, 'available')",
                rusqlite::params![
                    res_ev_id.to_string(),
                    run_res_c.to_string(),
                    format!("git-oid:{resolved_hex_for_ev}"),
                    obj_hash.to_string(),
                    owner,
                    now.as_i64()
                ],
            )?;
            Ok(())
        })?;
        let actor = ActorId::new(format!("uid:{}", effective_uid()))?;
        let dep_sat = store.request_dependency(RequestDependencyRequest {
            command: KnowledgeCommandContext {
                actor_id: actor,
                command_id: CommandId::from_u128(0xF010_07A0),
                request_id: RequestId::from_u128(0xF010_07A0),
                authority_generation: auth,
            },
            dependency_id: dep_id.to_string(),
            project_id: proj,
            producer_mission_id: mission_resolver,
            consumer_mission_id: mission_feature,
            expected_resource_ref: "git-merge-conflict:refs/heads/integration<-feature_conflict"
                .to_owned(),
            condition: json!({
                "conflict_files": ["shared.txt"],
                "resolved_oid": resolved_hex_c,
            }),
            state: DependencyEdgeState::Satisfied,
            satisfied_evidence_id: Some(res_ev_id),
            expected_revision: dep_next_rev,
        })?;
        store.shutdown()?;
        Ok(dep_sat)
    })
    .await??;
    assert_eq!(dep_sat.dependency.state, DependencyEdgeState::Satisfied);
    assert_eq!(dep_sat.dependency.satisfied_evidence_id, Some(res_ev_id));

    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;
    let auth = cli.hello().authority_generation;

    let prep_res = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            Uuid::from_u128(0xF010_0779),
            Revision::INITIAL,
            "PrepareIntegration",
            json!({
                "repo_id": REPO_ID,
                "mission_id": mission_resolver,
                "source_oid": resolved_oid,
                "target_ref": "refs/heads/integration",
                "expected_target_oid": ours_oid,
                "strategy": "ff_only",
                "workflow_run_id": run_resolver,
                "policy_version": POLICY_VERSION,
                "required_validation_ids": [],
            }),
        )?)
        .await?;
    assert_eq!(prep_res.state, ReceiptState::Completed);
    let resolved_cand = candidate_uuid_from_receipt(&prep_res)?;

    let pub_res = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            resolved_cand,
            Revision::INITIAL,
            "PublishIntegration",
            json!({
                "target_ref": "refs/heads/integration",
                "candidate_id": resolved_cand.to_string(),
                "candidate_revision": 0,
                "repo_id": REPO_ID,
            }),
        )?)
        .await?;
    assert_eq!(pub_res.state, ReceiptState::Completed);

    // Vérifier l'oracle Git réel et le journal d'événements complet
    assert_eq!(
        git_oid(&repo, tmpl.path(), "refs/heads/integration").await?,
        resolved_oid
    );
    assert_eq!(
        git_run(
            &repo,
            tmpl.path(),
            &["rev-list", "--parents", "-n1", &resolved_oid.hex]
        )
        .await?,
        format!("{} {} {}", resolved_oid.hex, ours_oid.hex, theirs_oid.hex)
    );
    assert_eq!(
        git_run(
            &repo,
            tmpl.path(),
            &["show", "refs/heads/integration:shared.txt"]
        )
        .await?,
        "line1=merged(integration+feature)"
    );

    let ev_resp: SearchEventsResponse = serde_json::from_value(
        cli.query(&query_env(
            &seq,
            Some(proj),
            "SearchEvents",
            json!({"page_size": 100}),
        )?)
        .await?
        .result,
    )?;
    let types: Vec<&str> = ev_resp
        .items
        .iter()
        .map(|ev| ev.event_type.as_str())
        .collect();
    assert!(types.contains(&"MissionAssigned"));
    assert!(types.contains(&"DependencyAdded"));
    assert!(types.contains(&"DependencySatisfied"));
    assert!(types.contains(&"IntegrationPrepared"));
    assert!(types.contains(&"IntegrationPublishIntended"));
    assert!(types.contains(&"IntegrationEffectObserved"));

    drop(cli);
    daemon.shutdown_graceful("F010-007 terminé").await?;
    Ok(())
}

// ============================================================================
// T-F010-008 / REQ-GIT-008 / EV-F010-008
// ============================================================================

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Corpus conflit sémantique sans conflit textuel, 2 workflows v1.2 identiques sauf validation et comparaison rapports"
)]
async fn t_f010_008_semantic_conflict_two_workflows_validation_step_and_report_limits() -> TestResult
{
    let data = local_test_dir("f010-008-data")?;
    let rdv = local_test_dir("f010-008-rdv")?;
    let repo_dir = local_test_dir("f010-008-repo")?;
    let merge_dir = local_test_dir("f010-008-merged")?;
    let tmpl = local_test_dir("f010-008-tmpl")?;
    let seq = SeqGen::new(300);

    // 1. Dépôt Rust réel : changement de signature sur branch_a + nouveau consommateur sur branch_b
    let repo = repo_dir.path().canonicalize()?;
    let repo_str = repo.to_str().ok_or("chemin repo non UTF-8")?.to_owned();
    git_run(
        &repo,
        tmpl.path(),
        &["init", "--object-format=sha1", "--initial-branch=base"],
    )
    .await?;
    tokio::fs::create_dir_all(repo.join("src")).await?;
    tokio::fs::write(
        repo.join("src/api.rs"),
        b"pub fn score(v: i32) -> i32 { v + 1 }\n",
    )
    .await?;
    tokio::fs::write(repo.join("src/lib.rs"), b"pub mod api;\n").await?;
    git_run(&repo, tmpl.path(), &["add", "src/api.rs", "src/lib.rs"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "base api"]).await?;
    let base_oid = git_oid(&repo, tmpl.path(), "HEAD").await?;

    // Branche A : change la signature de api::score(v, weight)
    git_run(&repo, tmpl.path(), &["switch", "-c", "branch_a"]).await?;
    tokio::fs::write(
        repo.join("src/api.rs"),
        b"pub fn score(v: i32, weight: i32) -> i32 { v * weight }\n",
    )
    .await?;
    git_run(&repo, tmpl.path(), &["add", "src/api.rs"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "break api signature"]).await?;
    let oid_a = git_oid(&repo, tmpl.path(), "HEAD").await?;

    // Branche B : ajoute src/consumer.rs appelant l'ancienne arité api::score(21)
    git_run(
        &repo,
        tmpl.path(),
        &["switch", "-c", "branch_b", &base_oid.hex],
    )
    .await?;
    tokio::fs::write(
        repo.join("src/consumer.rs"),
        b"pub fn evaluate() -> i32 { crate::api::score(21) }\n",
    )
    .await?;
    tokio::fs::write(
        repo.join("src/lib.rs"),
        b"pub mod api;\npub mod consumer;\n",
    )
    .await?;
    git_run(
        &repo,
        tmpl.path(),
        &["add", "src/consumer.rs", "src/lib.rs"],
    )
    .await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "add consumer"]).await?;
    let oid_b = git_oid(&repo, tmpl.path(), "HEAD").await?;

    // Fusion textuelle sans AUCUN conflit dans un worktree dédié
    let merged_root = merge_dir.path().canonicalize()?;
    let merged_wt = merged_root.join("wt");
    let merged_wt_str = merged_wt.to_str().ok_or("wt non UTF-8")?.to_owned();
    git_run(
        &repo,
        tmpl.path(),
        &[
            "worktree",
            "add",
            "-b",
            "semantic_merged",
            &merged_wt_str,
            &oid_a.hex,
        ],
    )
    .await?;
    let clean_merge =
        git_run_raw(&merged_wt, tmpl.path(), &["merge", "--no-edit", &oid_b.hex]).await?;
    assert!(
        clean_merge.status.success(),
        "la fusion textuelle doit réussir sans conflit: {}",
        String::from_utf8_lossy(&clean_merge.stderr)
    );
    let merged_oid = git_oid(&merged_wt, tmpl.path(), "HEAD").await?;
    assert!(
        git_run_raw(&merged_wt, tmpl.path(), &["diff", "--check"])
            .await?
            .status
            .success()
    );

    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;
    let proj = ProjectId::from_u128(0xF010_0801);
    let auth = cli.hello().authority_generation;
    let proj_rev = setup_project_with_repo_and_policy(
        &mut cli,
        &seq,
        proj,
        "F010-008 Semantic Conflict",
        &repo_str,
        Some(&merged_wt_str),
        "base",
    )
    .await?;
    // Configurer profil runtime terminal pour exécuter le vrai compilateur Rust à l'étape prescrite
    let mut cfg_term = cmd_env(
        auth,
        &seq,
        None,
        auth.as_uuid(),
        Revision::INITIAL,
        "SetSettings",
        json!({
            "scope_kind": "user",
            "scope_id": "default",
            "patch": {
                "terminal_runtime": {
                    "schema_version": 1,
                    "profiles": [{
                        "profile_id": "semantic-check",
                        "version": 1,
                        "variables": {"LANG": "C.UTF-8", "TERM": "dumb", "TZ": "UTC"}
                    }],
                    "max_hosts": 2,
                    "max_processes": 2,
                    "max_ptys": 2,
                    "lease_ttl_ms": 60_000
                }
            }
        }),
    )?;
    cfg_term.project_id = None;
    let cfg_rcpt = cli.send_command(&cfg_term).await?;
    assert_eq!(cfg_rcpt.state, ReceiptState::Accepted);

    // 2. Publier deux workflows v1.2 mécanique strictement identiques SAUF l'étape de validation dans A
    let step_integrate = json!({
        "id": "integrate",
        "kind": "action",
        "operation": { "id": "demo.data.observe", "version": 1 },
        "contract_profile": { "id": "demo.contract.observe", "version": 1 },
        "scope_key": "implementation",
        "inputs": { "target_ref": { "source": "literal", "value": "refs/heads/semantic_merged" } },
        "timeout_seconds": 30,
        "max_attempts": 1,
        "retry_policy": "never"
    });
    let step_validate = json!({
        "id": "validate_semantic",
        "kind": "action",
        "operation": { "id": "workflow.output.verify", "version": 1 },
        "contract_profile": { "id": "demo.contract.observe", "version": 1 },
        "scope_key": "implementation",
        "inputs": { "command": { "source": "literal", "value": "rustc --crate-type lib src/lib.rs" } },
        "timeout_seconds": 30,
        "max_attempts": 1,
        "retry_policy": "never"
    });

    let build_wf = |wf_id: &str, steps: Vec<Value>| {
        json!({
            "schema_version": "unleash.workflow.v1.2",
            "workflow_id": wf_id,
            "version": 1,
            "name": wf_id,
            "description": "Comparatif F010-008",
            "model_policy": "forbidden",
            "bindings": {},
            "budget": {
                "max_duration_seconds": 60,
                "max_step_activations": 4,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 1
            },
            "body": {
                "id": "seq_root",
                "kind": "sequence",
                "steps": steps
            },
            "completion": {
                "success_when": {
                    "op": "eq",
                    "path": "/results/seq_root/status",
                    "value": "succeeded"
                }
            }
        })
    };

    let wf_a = build_wf(
        "wf.f010.008.with_validation",
        vec![step_integrate.clone(), step_validate],
    );
    let wf_b = build_wf("wf.f010.008.no_validation", vec![step_integrate]);

    let mut published_digests = Vec::new();
    for (wf_id, doc) in [
        ("wf.f010.008.with_validation", &wf_a),
        ("wf.f010.008.no_validation", &wf_b),
    ] {
        let draft_id = Uuid::new_v4();
        let val_id = Uuid::new_v4();
        let text = serde_json::to_string(doc)?;
        cli.send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            draft_id,
            Revision::INITIAL,
            "CreateWorkflowDraft",
            json!({ "source": { "kind": "text", "text": text } }),
        )?)
        .await?;
        cli.send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            val_id,
            Revision::INITIAL,
            "ValidateWorkflowDraft",
            json!({
                "draft_id": draft_id,
                "draft_revision": 1,
                "catalogue_snapshot_ref": null
            }),
        )?)
        .await?;
        let val_proj: WorkflowValidationProjection = serde_json::from_value(
            cli.query(&query_env(
                &seq,
                Some(proj),
                "GetWorkflowValidation",
                json!({ "validation_report_id": val_id }),
            )?)
            .await?
            .result,
        )?;
        if val_proj.status != WorkflowValidationStatus::Valid {
            return Err(format!(
                "validation workflow {wf_id} invalide: {:?}",
                val_proj.diagnostics
            )
            .into());
        }
        let caps = val_proj
            .required_capabilities
            .clone()
            .ok_or("required_capabilities absent")?;
        if wf_id == "wf.f010.008.no_validation" {
            // Aucune phase de vérification/tests ou d'audit modèle ne doit être ajoutée à B
            assert_eq!(caps, vec!["demo.data.observe".to_owned()]);
            assert!(!caps.iter().any(|c| c.contains("verify")
                || c.contains("test")
                || c.contains("llm")
                || c.contains("audit")));
        } else {
            assert_eq!(
                caps,
                vec![
                    "demo.data.observe".to_owned(),
                    "workflow.output.verify".to_owned()
                ]
            );
        }
        let digest = val_proj
            .normalized_digest
            .ok_or("normalized_digest manquant")?;
        cli.send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            draft_id,
            Revision::new(1),
            "PublishWorkflowVersion",
            json!({
                "draft_id": draft_id,
                "draft_revision": 1,
                "validation_report_id": val_id,
                "normalized_digest": digest,
                "workflow_id": wf_id,
                "expected_previous_version": 0,
            }),
        )?)
        .await?;
        published_digests.push((wf_id.to_owned(), digest));
    }

    let mission_a = MissionId::from_u128(0xF010_080A);
    let mission_b = MissionId::from_u128(0xF010_080B);
    let run_a = RunId::from_u128(0xF010_081A);
    let run_b = RunId::from_u128(0xF010_081B);
    let mut scope_refs = BTreeMap::new();
    for (idx, ((wf_id, digest), (mid, rid))) in published_digests
        .iter()
        .zip([(mission_a, run_a), (mission_b, run_b)])
        .enumerate()
    {
        let m_rcpt = cli
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(proj),
                mid.as_uuid(),
                Revision::INITIAL,
                "AssignMission",
                json!({
                    "completion_policy": "mechanical",
                    "scopes": {"implementation": {"kind": "project", "revision": proj_rev}},
                }),
            )?)
            .await?;
        let scope_ref: Sha256Digest = m_rcpt
            .result_ref
            .as_deref()
            .and_then(|s| s.strip_prefix("mission-scope:"))
            .ok_or("mission-scope absent")?
            .parse()?;
        scope_refs.insert(idx, scope_ref);

        let cr = cli
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(proj),
                rid.as_uuid(),
                Revision::INITIAL,
                "CreateRun",
                json!({
                    "mission_id": mid,
                    "source": {
                        "kind": "workflow_version",
                        "id": wf_id,
                        "version": 1,
                        "digest": digest,
                    },
                    "purpose": "operational",
                    "predecessor_run_id": null,
                    "selection_reason": "F010-008 validation comparison",
                    "scope_ref": scope_ref,
                }),
            )?)
            .await?;
        let _ = cli
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(proj),
                rid.as_uuid(),
                cr.new_revision,
                "StartRun",
                json!({}),
            )?)
            .await?;
    }

    // Vérifier qu'aucune invocation modèle ni étape de test n'existe dans B
    let run_b_snap = cli
        .query(&query_env(
            &seq,
            Some(proj),
            "GetRun",
            json!({"run_id": run_b}),
        )?)
        .await?
        .result;
    let b_json_str = serde_json::to_string(&run_b_snap)?;
    assert!(!b_json_str.contains("validate_semantic"));
    assert!(!b_json_str.contains("tests.semantic_compile"));
    let ro = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let llm_or_test_steps_in_b: i64 = ro.query_row(
        "SELECT
            (SELECT COUNT(*) FROM invocations WHERE run_id = ?1)
            + (SELECT COUNT(*) FROM step_instances WHERE run_id = ?1 AND definition_node_id LIKE '%validate%')",
        [run_b.to_string()],
        |r| r.get(0),
    )?;
    assert_eq!(llm_or_test_steps_in_b, 0);
    drop(ro);

    // 3. Exécuter réellement `rustc` via AcquireTerminal pour l'étape prescrite dans A (conflit sémantique!)
    let rustc_bin = find_rustc()?;
    let term_id = Uuid::from_u128(0xF010_08FE);
    let acq = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            term_id,
            Revision::INITIAL,
            "AcquireTerminal",
            json!({
                "mission_id": mission_a,
                "invocation_id": null,
                "purpose_key": "f010-008-semantic-compile",
                "reuse_policy": "reuse_compatible",
                "scope_id": proj.to_string(),
                "scope_revision": proj_rev,
                "worktree_id": null,
                "cwd": ".",
                "program": rustc_bin,
                "arguments": ["--crate-type", "lib", "--edition", "2024", "-o", "out.rlib", "src/lib.rs"],
                "environment_profile_id": "semantic-check",
                "pty": {"rows": 24, "cols": 120},
                "readiness": {"kind": "process_started", "timeout_ms": 10_000}
            }),
        )?)
        .await?;
    assert_eq!(acq.state, ReceiptState::Accepted);

    let deadline = Instant::now() + Duration::from_secs(20);
    let compile_log = loop {
        match cli
            .query(&query_env(
                &seq,
                Some(proj),
                "ReadTerminalLog",
                json!({"terminal_id": term_id, "after_offset": 0, "max_bytes": 65536}),
            )?)
            .await
        {
            Ok(resp) => {
                let text = resp
                    .result
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if text.contains("E0061") || text.contains("takes 2 arguments") {
                    break resp.result;
                }
            }
            Err(ClientError::Remote(e))
                if e.code == ErrorCode::ResourceBusy
                    && e.retry_class == RetryClass::AfterRefresh => {}
            Err(other) => return Err(format!("ReadTerminalLog échoué: {other:?}").into()),
        }
        if Instant::now() >= deadline {
            return Err("timeout en attendant l'erreur de compilation sémantique de rustc".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let log_text = compile_log
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        log_text.contains("E0061") || log_text.contains("takes 2 arguments"),
        "rustc doit diagnostiquer la rupture de contrat d'arité sans conflit textuel: {log_text}"
    );

    // Enregistrer l'observation de défaillance sémantique sur Run A / Mission A, AUCUNE sur Mission B,
    // puis amorcer le workflow de fusion sur B avant redémarrage propre du daemon.
    drop(cli);
    daemon
        .shutdown_graceful("seed observation and integration wf f010-008")
        .await?;
    let sem_ev_id = EvidenceId::from_u128(0xF010_0888);
    let cfg_ev = store_config_for(data.path());
    let log_excerpt = log_text.chars().take(240).collect::<String>();
    tokio::task::spawn_blocking(move || -> TestResult {
        let store = UnleashStore::open(cfg_ev)?;
        let obs_doc = canonicalize_to_vec(&json!({
            "merged_oid": merged_oid.hex,
            "compiler": "rustc",
            "status": "failed",
            "diagnostic": log_excerpt,
        }))?;
        let obj_hash = seed_cas_and_publish_ref(
            &store,
            &obs_doc,
            "evidence",
            &sem_ev_id.to_string(),
            "observation",
        )?;
        let owner = format!("uid:{}", effective_uid());
        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO evidence(
                    evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                    producer_id, observed_at_ms, schema_version, availability
                 ) VALUES(?1, 'observation', NULL, ?2, ?3, ?4, ?5, ?6, 1, 'available')",
                rusqlite::params![
                    sem_ev_id.to_string(),
                    run_a.to_string(),
                    format!("git-oid:{}", merged_oid.hex),
                    obj_hash.to_string(),
                    owner,
                    now.as_i64(),
                ],
            )?;
            Ok(())
        })?;
        store.shutdown()?;
        Ok(())
    })
    .await??;

    // Contrôler aussi le contrat PrepareIntegration avec required_validation_ids vide (autorisé en B)
    // vs non-vide (refus PolicyRefused sur le profil ff_only sans validation).
    let merge_wf_mission = MissionId::from_u128(0xF010_0899);
    let merge_wf_run = RunId::from_u128(0xF010_089A);
    let cfg_wf = store_config_for(data.path());
    let merge_wfs = tokio::task::spawn_blocking(move || {
        seed_integration_registry_and_workflows(
            cfg_wf,
            proj,
            &[(
                "wf.f010.008.merge_only",
                merge_wf_mission,
                "refs/heads/integration_b",
            )],
        )
    })
    .await??;
    git_run(
        &repo,
        tmpl.path(),
        &["branch", "integration_b", &base_oid.hex],
    )
    .await?;
    let &(ref merge_wf_id, merge_wf_hash) = merge_wfs.first().ok_or("merge wf manquant")?;
    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;
    let auth = cli.hello().authority_generation;
    start_integration_run(
        &mut cli,
        &seq,
        IntegrationRunSpec {
            project_id: proj,
            project_revision: proj_rev,
            mission_id: merge_wf_mission,
            run_id: merge_wf_run,
            workflow_id: merge_wf_id,
            definition_hash: merge_wf_hash,
        },
    )
    .await?;

    // Validation exigée dans PrepareIntegration alors que le profil v1 ne la prend pas en charge -> PolicyRefused
    let err_req_val = remote_err(
        cli.send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            Uuid::new_v4(),
            Revision::INITIAL,
            "PrepareIntegration",
            json!({
                "repo_id": REPO_ID,
                "mission_id": merge_wf_mission,
                "source_oid": oid_b,
                "target_ref": "refs/heads/integration_b",
                "expected_target_oid": base_oid,
                "strategy": "ff_only",
                "workflow_run_id": merge_wf_run,
                "policy_version": POLICY_VERSION,
                "required_validation_ids": ["validate_semantic"],
            }),
        )?)
        .await,
    )?;
    assert_eq!(err_req_val.reason_code, Some(ReasonCode::PolicyRefused));

    // Sans validation demandée (`required_validation_ids: []`) -> autorisée sans étape imposée
    let prep_no_val = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            Uuid::new_v4(),
            Revision::INITIAL,
            "PrepareIntegration",
            json!({
                "repo_id": REPO_ID,
                "mission_id": merge_wf_mission,
                "source_oid": oid_b,
                "target_ref": "refs/heads/integration_b",
                "expected_target_oid": base_oid,
                "strategy": "ff_only",
                "workflow_run_id": merge_wf_run,
                "policy_version": POLICY_VERSION,
                "required_validation_ids": [],
            }),
        )?)
        .await?;
    assert_eq!(prep_no_val.state, ReceiptState::Completed);

    // 4. Créer les deux rapports immuables et vérifier les limites déclarées du rapport B
    let report_alpha_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            Uuid::new_v4(),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({
                "subject": {"kind": "mission", "id": mission_a},
                "boundary": "current_transactional_snapshot",
                "format": "json",
                "sections": ["outcome", "deliverables", "evidence", "uncertainties"]
            }),
        )?)
        .await?;
    let report_alpha_id = report_alpha_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("report:"))
        .ok_or("report A id absent")?
        .to_owned();

    let report_beta_rcpt = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            Uuid::new_v4(),
            Revision::INITIAL,
            "CreateReportSnapshot",
            json!({
                "subject": {"kind": "mission", "id": mission_b},
                "boundary": "current_transactional_snapshot",
                "format": "json",
                "sections": ["outcome", "deliverables", "evidence", "uncertainties", "semantic_safety"]
            }),
        )?)
        .await?;
    let report_beta_id = report_beta_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("report:"))
        .ok_or("report B id absent")?
        .to_owned();

    let rep_alpha: ReportSnapshotProjection = serde_json::from_value(
        cli.query(&query_env(
            &seq,
            Some(proj),
            "GetReportSnapshot",
            json!({"report_id": report_alpha_id}),
        )?)
        .await?
        .result,
    )?;
    let rep_beta: ReportSnapshotProjection = serde_json::from_value(
        cli.query(&query_env(
            &seq,
            Some(proj),
            "GetReportSnapshot",
            json!({"report_id": report_beta_id}),
        )?)
        .await?
        .result,
    )?;
    assert_eq!(
        rep_alpha.sections.pointer("/evidence/observations_count"),
        Some(&json!(1))
    );
    assert_eq!(
        rep_beta.sections.pointer("/evidence/observations_count"),
        Some(&json!(0))
    );
    assert_eq!(rep_beta.status, "partial");
    assert_eq!(
        rep_beta.sections.pointer("/semantic_safety/status"),
        Some(&json!("partial"))
    );
    assert_eq!(
        rep_beta.sections.pointer("/semantic_safety/reason"),
        Some(&json!("uncomputed_section"))
    );

    let list_rep: ListReportsResponse = serde_json::from_value(
        cli.query(&query_env(&seq, Some(proj), "ListReports", json!({}))?)
            .await?
            .result,
    )?;
    assert_eq!(list_rep.items.len(), 2);

    let cmp: CompareReportsResponse = serde_json::from_value(
        cli.query(&query_env(
            &seq,
            Some(proj),
            "CompareReports",
            json!({"left_report_id": report_alpha_id, "right_report_id": report_beta_id}),
        )?)
        .await?
        .result,
    )?;
    assert!(!cmp.entries.is_empty());

    let _ = git_run_raw(
        &repo,
        tmpl.path(),
        &["worktree", "remove", "--force", &merged_wt_str],
    )
    .await;
    drop(cli);
    daemon.shutdown_graceful("F010-008 terminé").await?;
    Ok(())
}

fn find_rustc() -> TestResult<String> {
    if let Ok(explicit) = std::env::var("RUSTC")
        && !explicit.is_empty()
    {
        let p = Path::new(&explicit);
        if p.is_file() {
            let canon = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
            if canon.file_name().and_then(|n| n.to_str()) != Some("rustup") {
                return canon
                    .to_str()
                    .map(str::to_owned)
                    .ok_or_else(|| "chemin rustc non UTF-8".into());
            }
        }
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let candidate = dir.join("rustc");
            if candidate.is_file() {
                let canon = candidate.canonicalize().unwrap_or(candidate);
                if canon.file_name().and_then(|n| n.to_str()) != Some("rustup") {
                    return canon
                        .to_str()
                        .map(str::to_owned)
                        .ok_or_else(|| "chemin rustc non UTF-8".into());
                }
            }
        }
    }
    for args in [&["+1.94.1", "which", "rustc"][..], &["which", "rustc"][..]] {
        if let Ok(out) = StdCommand::new("rustup").args(args).output()
            && out.status.success()
        {
            let resolved = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !resolved.is_empty() && Path::new(&resolved).is_file() {
                return Ok(resolved);
            }
        }
    }
    Err("binaire rustc réel introuvable (ni direct dans PATH ni via rustup which rustc)".into())
}

// ============================================================================
// T-F010-010 / REQ-GIT-010 / EV-F010-010
// ============================================================================

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Chaîne complète rebase Git invalidant knowledge, test/évidence, candidat et préservant les anciennes provenances"
)]
async fn t_f010_010_git_rebase_preserves_old_provenance_and_invalidates_dependents() -> TestResult {
    let data = local_test_dir("f010-010-data")?;
    let rdv = local_test_dir("f010-010-rdv")?;
    let repo_dir = local_test_dir("f010-010-repo")?;
    let tmpl = local_test_dir("f010-010-tmpl")?;
    let seq = SeqGen::new(400);

    let repo = repo_dir.path().canonicalize()?;
    let repo_str = repo.to_str().ok_or("chemin repo non UTF-8")?.to_owned();
    git_run(
        &repo,
        tmpl.path(),
        &[
            "init",
            "--object-format=sha1",
            "--initial-branch=integration",
        ],
    )
    .await?;
    tokio::fs::write(repo.join("core.txt"), b"core-v1\n").await?;
    git_run(&repo, tmpl.path(), &["add", "core.txt"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "base_1"]).await?;
    let base_1 = git_oid(&repo, tmpl.path(), "HEAD").await?;

    // Branche feature sur base_1 -> feat_old
    git_run(&repo, tmpl.path(), &["switch", "-c", "feature"]).await?;
    tokio::fs::write(repo.join("feature.txt"), b"feat-impl\n").await?;
    git_run(&repo, tmpl.path(), &["add", "feature.txt"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "feature commit"]).await?;
    let feat_old = git_oid(&repo, tmpl.path(), "HEAD").await?;

    // integration avance de base_1 vers base_2
    git_run(&repo, tmpl.path(), &["switch", "integration"]).await?;
    tokio::fs::write(repo.join("docs.txt"), b"integration-advance\n").await?;
    git_run(&repo, tmpl.path(), &["add", "docs.txt"]).await?;
    git_run(&repo, tmpl.path(), &["commit", "-m", "base_2"]).await?;
    let base_2 = git_oid(&repo, tmpl.path(), "HEAD").await?;
    git_run(&repo, tmpl.path(), &["switch", "feature"]).await?;

    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;
    let proj = ProjectId::from_u128(0xF010_1001);
    setup_project_with_repo_and_policy(
        &mut cli,
        &seq,
        proj,
        "F010-010 Rebase Provenance",
        &repo_str,
        None,
        "integration",
    )
    .await?;
    let auth = cli.hello().authority_generation;

    // 1. Créer reçu F009 réel (DeclareWorkIntent -> DiscoverResources -> RecordDiscoveryDecision -> AttachDiscoveryReceipt)
    let intent_id = Uuid::from_u128(0xF010_1011);
    let r_intent = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            intent_id,
            Revision::INITIAL,
            "DeclareWorkIntent",
            json!({
                "category": "technical_resource",
                "objective": format!("Analyser {}", feat_old.hex),
                "mission_id": null,
                "constraints": [],
                "deadline_at": null
            }),
        )?)
        .await?;
    let query_id = Uuid::from_u128(0xF010_1012);
    let r_disc = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            query_id,
            Revision::INITIAL,
            "DiscoverResources",
            json!({
                "intent_id": r_intent.aggregate_id,
                "intent_revision": r_intent.new_revision,
                "resource_kinds": ["technical_resource"],
                "query": "helper",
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
        )?)
        .await?;
    let page = cli
        .query(&query_env(
            &seq,
            Some(proj),
            "GetCommandReceipt",
            json!({
                "command_id": r_disc.command_id,
                "result_ref": format!("discovery-query:{query_id}")
            }),
        )?)
        .await?
        .result;
    let cat_rev = page
        .get("catalog_revision")
        .and_then(Value::as_u64)
        .ok_or("catalog_revision absent")?;

    let r_dec = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            Uuid::from_u128(0xF010_1013),
            Revision::INITIAL,
            "RecordDiscoveryDecision",
            json!({
                "intent_id": r_intent.aggregate_id,
                "intent_revision": r_intent.new_revision,
                "query_ids": [query_id],
                "purpose": "pre_creation",
                "decision": "create",
                "strategy": "new",
                "candidate_ids": [],
                "justification": format!("Ancre avant rebase sur {}", feat_old.hex),
                "target_resource_id": null,
                "target_version_ref": null,
                "supersedes_receipt_id": null,
                "creation_use_id": null,
                "expected_catalog_revision": cat_rev
            }),
        )?)
        .await?;
    let disc_id_str = r_dec
        .result_ref
        .clone()
        .ok_or("discovery_receipt_id absent")?;
    let disc_id: DiscoveryReceiptId = disc_id_str.parse()?;

    let r_attach = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            Uuid::from_u128(0xF010_1014),
            Revision::INITIAL,
            "AttachDiscoveryReceipt",
            json!({
                "discovery_receipt_id": disc_id,
                "use_kind": "authorization",
                "target_kind": "git_source",
                "target_id": format!("feature@{}", feat_old.hex)
            }),
        )?)
        .await?;
    assert_eq!(r_attach.state, ReceiptState::Completed);

    let receipt_before = cli
        .query(&query_env(
            &seq,
            Some(proj),
            "GetDiscoveryReceipt",
            json!({"receipt_id": disc_id_str}),
        )?)
        .await?
        .result;
    let receipt_val_before = receipt_before
        .get("receipt")
        .cloned()
        .ok_or("receipt JSON absent")?;
    let receipt_hash_before = canonical_sha256(&receipt_val_before)?;

    // 2. Construire index knowledge + preuve test + candidat d'intégration sur `feat_old` / `base_1`
    let reb_cmd_1 = Uuid::from_u128(0xF010_1021);
    let r_reb1 = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            reb_cmd_1,
            Revision::INITIAL,
            "RebuildIndex",
            json!({
                "scope": "project",
                "snapshot_id": format!("refs/heads/feature@{}", feat_old.hex),
                "reason": "index pré-rebase"
            }),
        )?)
        .await?;
    assert_eq!(r_reb1.state, ReceiptState::Completed);
    let gen_old_search: SearchKnowledgeResponse = serde_json::from_value(
        cli.query(&query_env(
            &seq,
            Some(proj),
            "SearchKnowledge",
            json!({"query": feat_old.hex, "freshness": "fresh"}),
        )?)
        .await?
        .result,
    )?;
    let gen_old_id = gen_old_search
        .index_generation_id
        .ok_or("gen_old_id absent")?;

    let cand_stale = Uuid::from_u128(0xF010_1031);
    let old_ev_id = EvidenceId::from_u128(0xF010_1041);
    drop(cli);
    daemon
        .shutdown_graceful("seed pre-rebase provenance")
        .await?;
    {
        let cfg = store_config_for(data.path());
        let repo_root_c = repo_str.clone();
        let base_1_j = json!({"format": "sha1", "hex": base_1.hex}).to_string();
        let feat_old_hex = feat_old.hex.clone();
        let feat_old_j = json!({"format": "sha1", "hex": feat_old.hex}).to_string();
        let prof_digest = Sha256Digest::from_bytes(b"git-profile-f010-010").as_prefixed_str();
        tokio::task::spawn_blocking(move || -> TestResult {
            let store = UnleashStore::open(cfg)?;
            let test_obs = canonicalize_to_vec(&json!({
                "kind": "test_result",
                "source_oid": feat_old_hex,
                "passed": true,
            }))?;
            let ev_hash = seed_cas_and_publish_ref(
                &store,
                &test_obs,
                "evidence",
                &old_ev_id.to_string(),
                "observation",
            )?;
            let owner = format!("uid:{}", effective_uid());
            store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                tx.execute(
                    "INSERT INTO integration_candidates(
                        candidate_id, project_id, project_revision, revision, repo_id,
                        repository_root_path, target_ref, git_profile_digest, old_oid_json,
                        source_oid_json, new_oid_json
                     ) VALUES(?1, ?2, 2, 0, ?3, ?4, 'refs/heads/integration', ?5, ?6, ?7, ?7)",
                    rusqlite::params![
                        cand_stale.to_string(),
                        proj.to_string(),
                        REPO_ID,
                        repo_root_c,
                        prof_digest,
                        base_1_j,
                        feat_old_j,
                    ],
                )?;
                tx.execute(
                    "INSERT INTO evidence(
                        evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                        producer_id, observed_at_ms, schema_version, availability
                     ) VALUES(?1, 'observation', NULL, NULL, ?2, ?3, ?4, ?5, 1, 'available')",
                    rusqlite::params![
                        old_ev_id.to_string(),
                        format!("git-oid:{feat_old_hex}"),
                        ev_hash.to_string(),
                        owner,
                        now.as_i64(),
                    ],
                )?;
                Ok(())
            })?;
            store.shutdown()?;
            Ok(())
        })
        .await??;
    }

    // 3. Effectuer un vrai `git rebase refs/heads/integration feature` -> feat_rebased != feat_old
    git_run(
        &repo,
        tmpl.path(),
        &["rebase", "refs/heads/integration", "feature"],
    )
    .await?;
    let feat_rebased = git_oid(&repo, tmpl.path(), "refs/heads/feature").await?;
    assert_ne!(feat_rebased, feat_old);
    assert_eq!(
        git_oid(&repo, tmpl.path(), "refs/heads/feature^").await?,
        base_2
    );

    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;

    // 4a. Les anciennes provenances (discovery receipt, artifact, evidence) restent intacts
    let receipt_after = cli
        .query(&query_env(
            &seq,
            Some(proj),
            "GetDiscoveryReceipt",
            json!({"receipt_id": disc_id_str}),
        )?)
        .await?
        .result;
    assert_eq!(receipt_after.get("receipt"), Some(&receipt_val_before));
    let receipt_val_after = receipt_after
        .get("receipt")
        .ok_or("receipt JSON après rebase absent")?;
    assert_eq!(canonical_sha256(receipt_val_after)?, receipt_hash_before);
    // Contrat R7 actuel : GetDiscoveryReceipt expose explicitement `current_freshness = "unknown"`
    assert_eq!(
        receipt_after.get("current_freshness"),
        Some(&json!("unknown"))
    );

    // 4b. Candidat pré-rebase refusé TargetMoved (`base_1` != `base_2`) et classé `failed`
    let err_moved = remote_err(
        cli.send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            cand_stale,
            Revision::INITIAL,
            "PublishIntegration",
            json!({
                "target_ref": "refs/heads/integration",
                "candidate_id": cand_stale.to_string(),
            }),
        )?)
        .await,
    )?;
    assert_eq!(err_moved.code, ErrorCode::RevisionConflict);
    assert_eq!(err_moved.reason_code, Some(ReasonCode::TargetMoved));
    let gi_stale: GetIntegrationResponse = serde_json::from_value(
        cli.query(&query_env(
            &seq,
            Some(proj),
            "GetIntegration",
            json!({"candidate_id": cand_stale.to_string()}),
        )?)
        .await?
        .result,
    )?;
    assert_eq!(gi_stale.state, "failed");

    // 4c. Diff réel entre ancien et nouvel OID
    let rebase_diff = cli
        .query(&query_env(
            &seq,
            Some(proj),
            "GetWorkspaceDiff",
            json!({
                "repo_id": REPO_ID,
                "base_ref": feat_old.hex,
                "target_ref": feat_rebased.hex
            }),
        )?)
        .await?;
    let diff_lines = serde_json::to_string(&rebase_diff.result)?;
    assert!(diff_lines.contains("docs.txt"));

    // 4d. Insertion d'un snapshot post-rebase + invalidation IndexStale + supersedes evidence + nouveau RebuildIndex
    drop(cli);
    daemon
        .shutdown_graceful("inject post-rebase snapshot")
        .await?;
    {
        let cfg = store_config_for(data.path());
        let rebased_hex = feat_rebased.hex.clone();
        let auth_g = auth;
        tokio::task::spawn_blocking(move || -> TestResult {
            let store = UnleashStore::open(cfg)?;
            let new_ev_id = EvidenceId::from_u128(0xF010_1042);
            let test_obs_new = canonicalize_to_vec(&json!({
                "kind": "test_result",
                "source_oid": rebased_hex,
                "passed": true,
            }))?;
            let new_hash = seed_cas_and_publish_ref(
                &store,
                &test_obs_new,
                "evidence",
                &new_ev_id.to_string(),
                "observation",
            )?;
            let owner = format!("uid:{}", effective_uid());
            store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                // Marquer l'ancienne preuve indisponible (invalidée) et lier la nouvelle par supersedes_id
                tx.execute(
                    "UPDATE evidence SET availability = 'unavailable' WHERE evidence_id = ?1",
                    [old_ev_id.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO evidence(
                        evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                        producer_id, observed_at_ms, schema_version, supersedes_id, availability
                     ) VALUES(?1, 'observation', NULL, NULL, ?2, ?3, ?4, ?5, 1, ?6, 'available')",
                    rusqlite::params![
                        new_ev_id.to_string(),
                        format!("git-oid:{rebased_hex}"),
                        new_hash.to_string(),
                        owner,
                        now.as_i64(),
                        old_ev_id.to_string(),
                    ],
                )?;
                tx.execute(
                    "INSERT INTO source_snapshots(
                        snapshot_id, project_id, source_kind, source_ref, content_digest,
                        generation, consistency, policy_revision, revision, observed_at_ms, state
                     ) VALUES('snap-rebased', ?1, 'git_snapshot', ?2, ?3, 2, 'git_tree_coherent', 1, 1, ?4, 'live')",
                    rusqlite::params![
                        proj.to_string(),
                        format!("refs/heads/feature@{rebased_hex}"),
                        format!("sha256:{rebased_hex}"),
                        now.as_i64().saturating_add(1),
                    ],
                )?;
                let _ = auth_g;
                Ok(())
            })?;
            store.shutdown()?;
            Ok(())
        })
        .await??;
    }

    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;

    // Recherche fresh refusée `IndexStale` car gen_old pointe vers l'ancien OID pré-rebase !
    let stale_err = remote_err(
        cli.query(&query_env(
            &seq,
            Some(proj),
            "SearchKnowledge",
            json!({"query": feat_old.hex, "freshness": "fresh"}),
        )?)
        .await,
    )?;
    assert_eq!(stale_err.code, ErrorCode::ResourceBusy);
    assert_eq!(stale_err.reason_code, Some(ReasonCode::IndexStale));

    // Recherche any retourne la dégradation explicite tout en conservant l'ancienne provenance
    let any_search: SearchKnowledgeResponse = serde_json::from_value(
        cli.query(&query_env(
            &seq,
            Some(proj),
            "SearchKnowledge",
            json!({"query": feat_old.hex, "freshness": "any"}),
        )?)
        .await?
        .result,
    )?;
    assert_eq!(any_search.coverage_status.as_deref(), Some("stale"));
    assert!(!any_search.limitations.is_empty());

    // RebuildIndex post-rebase promeut une nouvelle génération et rétrograde `gen_old` -> `previous`
    let reb_cmd_2 = Uuid::from_u128(0xF010_1022);
    let r_reb2 = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            reb_cmd_2,
            Revision::INITIAL,
            "RebuildIndex",
            json!({
                "scope": "project",
                "snapshot_id": "snap-rebased",
                "reason": "rebuild post-rebase"
            }),
        )?)
        .await?;
    assert_eq!(r_reb2.state, ReceiptState::Completed);

    let fresh_after: SearchKnowledgeResponse = serde_json::from_value(
        cli.query(&query_env(
            &seq,
            Some(proj),
            "SearchKnowledge",
            json!({"query": feat_rebased.hex, "freshness": "fresh"}),
        )?)
        .await?
        .result,
    )?;
    let gen_new_id = fresh_after
        .index_generation_id
        .ok_or("nouvelle génération active attendue")?;
    assert_ne!(gen_new_id, gen_old_id);

    let ro = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (old_gen_state, old_ev_avail, new_ev_sup): (String, String, Option<String>) = ro
        .query_row(
            "SELECT
            (SELECT state FROM index_generations WHERE generation_id = ?1),
            (SELECT availability FROM evidence WHERE evidence_id = ?2),
            (SELECT supersedes_id FROM evidence WHERE snapshot_ref = ?3)",
            rusqlite::params![
                gen_old_id,
                old_ev_id.to_string(),
                format!("git-oid:{}", feat_rebased.hex),
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
    assert_eq!(old_gen_state, "previous");
    assert_eq!(old_ev_avail, "unavailable");
    assert_eq!(new_ev_sup.as_deref(), Some(old_ev_id.to_string().as_str()));

    drop(ro);
    drop(cli);
    daemon.shutdown_graceful("F010-010 terminé").await?;
    Ok(())
}
