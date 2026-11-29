// SPDX-License-Identifier: Apache-2.0
//! Dépôt Git et mandat de Run pour le témoin IPC de préparation F010.

use std::{
    error::Error,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::process::Command;
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{
    ActionId, ActionState, ActorId, AgentLevel, CommandId, DispatchId, MissionId, ProjectId,
    RequestId, Revision, Sequence, Sha256Digest,
};
use unleash_platform::{current_boot_identity, effective_uid};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, EventEnvelope, GitObjectFormat, GitObjectId,
    ListWorktreesResult, ProtocolVersion, QueryEnvelope, ReceiptState, WorktreeItem,
    WorktreeOwnership, canonical_sha256,
};
use unleash_store::{
    BrokerObservationCause, BrokerPhase, CutpointObserver, IntegrationCandidateId,
    IntegrationCandidateRecord, ReadEventsOutcome, StoreConfig, UnleashStore,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

use super::workflow_run::{self, RUN};

pub(super) type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

pub(super) const TARGET_REF: &str = "refs/heads/integration";
pub(super) const REPO_ID: &str = "repo-01";
const MISSION: MissionId = MissionId::from_u128(0xf010_0401);
const ATTEMPT: Uuid = Uuid::from_u128(0xf010_0402);
const WORKFLOW_ID: &str = "workflow.merge-only";
const POLICY_VERSION: &str = "f010-fixture-policy-v1";
const STRATEGY: &str = "ff_only";
const TRACKED: &str = "tracked.txt";
const STAGED: &str = "staged workspace bytes";
const UNSTAGED: &[u8] = b"unstaged workspace bytes\n";

#[derive(Debug, PartialEq, Eq)]
pub(super) struct CheckoutSnapshot {
    pub(super) resolved_head: GitObjectId,
    symbolic_head: Vec<u8>,
    index: Vec<u8>,
    tracked_file: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct UnfinishedObservation {
    action_id: ActionId,
    dispatch_id: DispatchId,
    pub(super) state: ActionState,
    pub(super) reason: Option<String>,
}

pub(super) struct IntegrationFixture {
    data: TempDir,
    _rendezvous: TempDir,
    repository: TempDir,
    template: TempDir,
    daemon: DaemonConfig,
    store: StoreConfig,
    project: ProjectId,
    definition_hash: Sha256Digest,
    pub(super) old_oid: GitObjectId,
    pub(super) source_oid: GitObjectId,
}

impl IntegrationFixture {
    pub(super) async fn new() -> TestResult<Self> {
        let data = local_test_dir("f010-prepare-data")?;
        let rendezvous = local_test_dir("f010-prepare-rdv")?;
        let repository = local_test_dir("f010-prepare-repo")?;
        let template = local_test_dir("f010-prepare-tmpl")?;
        let (old_oid, source_oid) = prepare_git(repository.path(), template.path()).await?;
        std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))?;
        let daemon = DaemonConfig {
            data_root: Some(data.path().to_owned()),
            rendezvous_dir: Some(rendezvous.path().to_owned()),
            ..DaemonConfig::default()
        };
        let mut store = StoreConfig::new(data.path());
        store.owner_uid = effective_uid();
        current_boot_identity()?
            .as_str()
            .clone_into(&mut store.boot_identity);
        let seed_config = store.clone();
        let (project, definition_hash) =
            tokio::task::spawn_blocking(move || seed_workflow(seed_config)).await??;
        Ok(Self {
            data,
            _rendezvous: rendezvous,
            repository,
            template,
            daemon,
            store,
            project,
            definition_hash,
            old_oid,
            source_oid,
        })
    }

    pub(super) async fn start(&self) -> TestResult<(DaemonHandle, UnleashClient)> {
        self.start_with_cutpoints(None).await
    }

    pub(super) async fn start_with_cutpoints(
        &self,
        cutpoints: Option<Arc<dyn CutpointObserver>>,
    ) -> TestResult<(DaemonHandle, UnleashClient)> {
        let mut config = self.daemon.clone();
        config.store_overrides.cutpoints = cutpoints;
        let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(config).await? else {
            return Err("daemon de fixture attendu démarré".into());
        };
        let client = UnleashClient::connect(ClientConfig::new(
            daemon.socket_path().to_owned(),
            ClientKind::Cli,
            "test",
        ))
        .await?;
        Ok((daemon, client))
    }

    pub(super) async fn prepare_command(
        &self,
        client: &mut UnleashClient,
    ) -> TestResult<(CommandEnvelope, Revision)> {
        let project_revision = self.attach_repository(client).await?;
        let policy_version = self.configure_policy(client).await?;
        self.start_run(client, project_revision).await?;
        let command = self.command(
            client,
            0xf010_0410,
            "PrepareIntegration",
            (ATTEMPT, Revision::INITIAL),
            json!({
                "repo_id": REPO_ID,
                "mission_id": MISSION,
                "source_oid": self.source_oid,
                "target_ref": TARGET_REF,
                "expected_target_oid": self.old_oid,
                "strategy": STRATEGY,
                "workflow_run_id": RUN,
                "policy_version": policy_version,
                "required_validation_ids": [],
            }),
        )?;
        Ok((command, project_revision))
    }

    fn command(
        &self,
        client: &UnleashClient,
        id: u128,
        verb: &str,
        (aggregate_id, expected_revision): (Uuid, Revision),
        payload: Value,
    ) -> TestResult<CommandEnvelope> {
        Ok(CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(id),
            command_id: CommandId::from_u128(id),
            authority_generation: client.hello().authority_generation,
            actor_ref: None,
            project_id: Some(self.project),
            aggregate_id,
            expected_revision,
            command_type: verb.to_owned(),
            payload: serde_json::from_value(payload)?,
        })
    }

    async fn query(
        &self,
        client: &mut UnleashClient,
        id: u128,
        operation: &str,
        payload: Map<String, Value>,
    ) -> TestResult<Value> {
        Ok(client
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(id),
                project_id: Some(self.project),
                query_type: operation.to_owned(),
                payload,
            })
            .await?
            .result)
    }

    async fn attach_repository(&self, client: &mut UnleashClient) -> TestResult<Revision> {
        let root = self.repository_path()?;
        let command = self.command(
            client,
            0xf010_0403,
            "ReviseProject",
            (self.project.as_uuid(), Revision::new(1)),
            json!({
                "name": "F010 preparation fixture",
                "description": "dépôt Git temporaire",
                "weight": 1,
                "primary_root_path": null,
                "sources": [],
                "repositories": [{
                    "repo_id": REPO_ID,
                    "root_path": root,
                    "default_branch": "integration",
                }],
                "settings_json": {},
            }),
        )?;
        let receipt = client.send_command(&command).await?;
        assert_eq!(receipt.new_revision, Revision::new(2));
        let repository = json!([{
            "repo_id": REPO_ID,
            "root_path": root,
            "default_branch": "integration",
        }]);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let project = self
                    .query(client, 0xf010_0404, "GetProject", Map::new())
                    .await?;
                if project.get("revision") == Some(&json!(receipt.new_revision)) {
                    assert_eq!(project.get("repositories"), Some(&repository));
                    return Ok(receipt.new_revision);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?
    }

    async fn configure_policy(&self, client: &mut UnleashClient) -> TestResult<String> {
        let command = self.command(
            client,
            0xf010_0405,
            "SetPolicy",
            (self.project.as_uuid(), Revision::INITIAL),
            json!({
                "scope_kind": "project",
                "scope_id": self.project,
                "isolation_mode": "standard",
                "policy_version": POLICY_VERSION,
                "reason": "politique de fixture sur le dépôt temporaire",
            }),
        )?;
        let receipt = client.send_command(&command).await?;
        assert_eq!(receipt.new_revision, Revision::new(1));
        let policy = self
            .query(client, 0xf010_0406, "ReadPolicySummary", Map::new())
            .await?;
        let version = policy
            .pointer("/project_policy/policy_version")
            .and_then(Value::as_str)
            .ok_or("version de politique du projet absente")?;
        assert_eq!(version, POLICY_VERSION);
        Ok(version.to_owned())
    }

    async fn start_run(
        &self,
        client: &mut UnleashClient,
        project_revision: Revision,
    ) -> TestResult {
        let assignment = self.command(
            client,
            0xf010_0407,
            "AssignMission",
            (MISSION.as_uuid(), Revision::INITIAL),
            json!({
                "completion_policy": "mechanical",
                "scopes": {"integration": {"kind": "project", "revision": project_revision}},
            }),
        )?;
        let mandate = client.send_command(&assignment).await?;
        let scope: Sha256Digest = mandate
            .result_ref
            .as_deref()
            .and_then(|reference| reference.strip_prefix("mission-scope:"))
            .ok_or("portée d’intégration absente du reçu de mission")?
            .parse()?;
        let create = self.command(
            client,
            0xf010_0408,
            "CreateRun",
            (RUN.as_uuid(), Revision::INITIAL),
            json!({
                "mission_id": MISSION,
                "source": {
                    "kind": "workflow_version",
                    "id": WORKFLOW_ID,
                    "version": 1,
                    "digest": self.definition_hash,
                },
                "purpose": "operational",
                "predecessor_run_id": null,
                "selection_reason": "intégration de la contribution de fixture",
                "scope_ref": scope,
            }),
        )?;
        let prepared = client.send_command(&create).await?;
        assert_eq!(prepared.state, ReceiptState::Completed);
        let start = self.command(
            client,
            0xf010_0409,
            "StartRun",
            (RUN.as_uuid(), prepared.new_revision),
            json!({}),
        )?;
        let started = client.send_command(&start).await?;
        assert_eq!(started.state, ReceiptState::Completed);
        let run = self
            .query(
                client,
                0xf010_040a,
                "GetRun",
                Map::from_iter([("run_id".to_owned(), json!(RUN))]),
            )
            .await?;
        assert_eq!(run.get("state"), Some(&json!("running")));
        assert_eq!(run.get("mission_id"), Some(&json!(MISSION)));
        assert_eq!(
            run.get("definition_hash"),
            Some(&json!(self.definition_hash))
        );
        assert_eq!(
            run.pointer("/plan/scope_manifest_hash"),
            Some(&json!(scope))
        );
        assert_eq!(
            run.pointer("/plan/scopes/integration"),
            Some(&json!({"scope_id": self.project, "scope_revision": project_revision}))
        );
        Ok(())
    }

    pub(super) fn repository_path(&self) -> TestResult<String> {
        let path = self.repository.path().canonicalize()?;
        Ok(path
            .to_str()
            .ok_or("chemin Git de fixture non UTF-8")?
            .to_owned())
    }

    pub(super) async fn target_oid(&self) -> TestResult<GitObjectId> {
        oid(self.repository.path(), self.template.path(), TARGET_REF).await
    }

    pub(super) fn git_worktrees_path(&self) -> PathBuf {
        self.repository.path().join(".git/worktrees")
    }

    pub(super) async fn checkout_bytes(&self) -> TestResult<CheckoutSnapshot> {
        let repo = self.repository.path();
        Ok(CheckoutSnapshot {
            resolved_head: oid(repo, self.template.path(), "HEAD").await?,
            symbolic_head: tokio::fs::read(repo.join(".git/HEAD")).await?,
            index: tokio::fs::read(repo.join(".git/index")).await?,
            tracked_file: tokio::fs::read(repo.join(TRACKED)).await?,
        })
    }

    async fn worktrees(&self, client: &mut UnleashClient) -> TestResult<Vec<WorktreeItem>> {
        let inventory: ListWorktreesResult = serde_json::from_value(
            self.query(
                client,
                0xf010_0423,
                "ListWorktrees",
                Map::from_iter([("repo_id".to_owned(), json!(REPO_ID))]),
            )
            .await?,
        )?;
        assert_eq!(inventory.repo_id, REPO_ID);
        assert_eq!(inventory.project_id, self.project);
        assert!(inventory.next_cursor.is_none());
        Ok(inventory.items)
    }

    pub(super) async fn assert_original_worktree_only(
        &self,
        client: &mut UnleashClient,
    ) -> TestResult {
        let items = self.worktrees(client).await?;
        let [original] = items.as_slice() else {
            return Err("seul le checkout d’origine doit être visible".into());
        };
        assert_eq!(original.path, self.repository_path()?);
        assert_eq!(original.ownership, WorktreeOwnership::External);
        assert!(matches!(
            tokio::fs::symlink_metadata(self.data.path().join("worktrees")).await,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        ));
        Ok(())
    }

    pub(super) async fn managed_worktree(
        &self,
        client: &mut UnleashClient,
    ) -> TestResult<WorktreeItem> {
        let mut managed = self
            .worktrees(client)
            .await?
            .into_iter()
            .filter(|item| item.ownership == WorktreeOwnership::Managed);
        let worktree = managed.next().ok_or("worktree d’intégration géré absent")?;
        assert!(managed.next().is_none());
        let parent = self.data.path().canonicalize()?.join("worktrees");
        assert_eq!(Path::new(&worktree.path).parent(), Some(parent.as_path()));
        assert_eq!(worktree.head_oid.as_ref(), Some(&self.source_oid));
        assert!(worktree.branch_ref.is_none());
        Ok(worktree)
    }

    pub(super) async fn read_prepared_result(
        &self,
        candidate: IntegrationCandidateId,
        receipt: &CommandReceipt,
    ) -> TestResult<(IntegrationCandidateRecord, EventEnvelope)> {
        let config = self.store.clone();
        let project = self.project;
        let cursor = receipt.event_cursor;
        let attempt = receipt.aggregate_id;
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(config)?;
            let record = store.get_integration_candidate(project, candidate);
            let events = store.read_events(cursor.stream_id, Sequence::new(0), 100, None);
            store.shutdown()?;
            let ReadEventsOutcome::Events { events, .. } = events? else {
                return Err("lecture du journal d’intégration indisponible".into());
            };
            let mut observations = events.into_iter().filter(|event| {
                event.aggregate_id == attempt && event.event_type == "IntegrationPrepared"
            });
            let prepared = observations
                .next()
                .ok_or("événement IntegrationPrepared absent")?;
            assert!(observations.next().is_none());
            assert_eq!(prepared.sequence, cursor.sequence);
            Ok((record?, prepared))
        })
        .await?
    }

    /// Reads the retained broker observation while the completion is still absent.
    pub(super) async fn unfinished_observation(
        &self,
        command: &CommandEnvelope,
    ) -> TestResult<UnfinishedObservation> {
        let config = self.store.clone();
        let (attempt, command_id) = (
            command.aggregate_id.to_string(),
            command.command_id.to_string(),
        );
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(config)?;
            let snapshot = store.read_snapshot(|conn, _| {
                let evidence: (String, String, String) = conn.query_row(
                    "SELECT p.action_id,d.dispatch_id,o.phase_json
                     FROM integration_preparations p
                     JOIN broker_dispatches d USING (action_id)
                     JOIN broker_phase_records o USING (action_id,evaluation_id)
                     WHERE p.attempt_id=?1 AND p.command_id=?2 AND p.observation_json IS NULL
                       AND o.phase_key LIKE 'observation:%'",
                    [&attempt, &command_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
                let counts: (i64, i64, i64, i64, i64, i64) = conn.query_row(
                    "SELECT
                       (SELECT COUNT(*) FROM integration_preparations),
                       (SELECT COUNT(*) FROM worktrees),
                       (SELECT COUNT(*) FROM broker_dispatches),
                       (SELECT COUNT(*) FROM integration_candidates),
                       (SELECT COUNT(*) FROM command_receipts WHERE command_id=?1),
                       (SELECT COUNT(*) FROM events WHERE event_type='IntegrationPrepared')",
                    [&command_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                        ))
                    },
                )?;
                Ok((evidence, counts))
            });
            store.shutdown()?;
            let ((action, dispatch, document), counts) = snapshot?;
            assert_eq!(counts, (1, 1, 1, 0, 0, 0));
            checked_observation(&action, &dispatch, &document)
        })
        .await?
    }
}

fn checked_observation(
    action: &str,
    dispatch: &str,
    document: &str,
) -> TestResult<UnfinishedObservation> {
    #[derive(serde::Deserialize)]
    struct StoredPhase {
        phase: BrokerPhase,
    }
    let action_id: ActionId = action.parse()?;
    let dispatch_id: DispatchId = dispatch.parse()?;
    let StoredPhase { phase } = serde_json::from_str(document)?;
    let BrokerPhase::Observation {
        action_id: observed_action,
        receipt,
        cause: BrokerObservationCause::Execution,
        reason,
        ..
    } = phase
    else {
        return Err("observation durable du dispatch Git absente".into());
    };
    assert_eq!(observed_action, action_id);
    assert_eq!(receipt.action_id, action_id);
    assert_eq!(receipt.dispatch_id, dispatch_id);
    Ok(UnfinishedObservation {
        action_id,
        dispatch_id,
        state: receipt.state,
        reason,
    })
}

fn seed_workflow(config: StoreConfig) -> TestResult<(ProjectId, Sha256Digest)> {
    let actor = ActorId::new(format!("uid:{}", config.owner_uid))?;
    let mut definition: Map<String, Value> = serde_json::from_str(include_str!(
        "../../../../.claude/examples/merge-only-workflow.json"
    ))?;
    definition.insert(
        "bindings".to_owned(),
        json!({"integrator": {"mode": "fixed", "role": {"id": "role.fixture", "version": 1}}}),
    );
    definition.insert(
        "body".to_owned(),
        json!({
            "id": "merge",
            "kind": "task",
            "binding": "integrator",
            "task_type": "integrate",
            "scope_key": "integration",
            "inputs": {
                "source_missions": [MISSION],
                "target_ref": TARGET_REF,
                "strategy": STRATEGY,
            },
            "timeout_seconds": 60,
            "max_attempts": 1,
        }),
    );
    definition.insert(
        "completion".to_owned(),
        json!({
            "success_when": {
                "op": "eq",
                "path": "/results/merge/outputs/integrated",
                "value": true,
            }
        }),
    );
    let definition = Value::Object(definition);
    let digest = canonical_sha256(&definition)?;
    let (mut skill, profile) = integration_entry_documents()?;
    let (fixture, create, _) = workflow_run::prepare_with_entry_documents(
        config,
        actor,
        AgentLevel::N,
        move |workflow, _, _| *workflow = definition,
        move |fixture_skill, fixture_profile| {
            if let Some(scope) = fixture_skill.get("scope") {
                skill.insert("scope".to_owned(), scope.clone());
            }
            *fixture_skill = Value::Object(skill);
            *fixture_profile = profile;
        },
    );
    fixture.store.shutdown()?;
    Ok((create.project_id.ok_or("projet de fixture absent")?, digest))
}

fn integration_entry_documents() -> TestResult<(Map<String, Value>, Value)> {
    let mut skill: Value = serde_json::from_str(include_str!(
        "../../../../.claude/examples/integration-skill.json"
    ))?;
    let mut profile: Map<String, Value> = serde_json::from_str(include_str!(
        "../../../../.claude/examples/contract-profile.json"
    ))?;
    let properties = skill
        .pointer_mut("/input_schema/properties")
        .and_then(Value::as_object_mut)
        .ok_or("propriétés d’entrée de l’intégrateur absentes")?;
    properties.insert(
        "strategy".to_owned(),
        json!({"type": "string", "enum": ["ff_only", "merge_commit_or_ff", "rebase_then_ff"]}),
    );
    let contract_id = skill
        .pointer_mut("/contract/contract_id")
        .ok_or("identité du contrat d’intégrateur absente")?;
    *contract_id = json!("contract.fixture");
    let acl = skill
        .pointer_mut("/acl/read_scopes")
        .ok_or("ACL d’entrée absente")?;
    *acl = json!(["project"]);
    let input_schema = skill.get("input_schema").ok_or("schéma d’entrée absent")?;
    profile.insert(
        "input_schema_sha256".to_owned(),
        json!(canonical_sha256(input_schema)?.hex()),
    );
    profile.insert("profile_id".to_owned(), json!("contract.fixture"));
    let mut skill: Map<String, Value> = serde_json::from_value(skill)?;
    skill.insert("skill_id".to_owned(), json!("skill.fixture"));
    Ok((skill, Value::Object(profile)))
}

async fn prepare_git(repo: &Path, template: &Path) -> TestResult<(GitObjectId, GitObjectId)> {
    git(
        repo,
        template,
        &["init", "--object-format=sha1", "--initial-branch=workspace"],
    )
    .await?;
    tokio::fs::write(repo.join(TRACKED), b"base\n").await?;
    git(repo, template, &["add", "--", TRACKED]).await?;
    git(repo, template, &["commit", "-m", "fixture base"]).await?;
    let old_oid = oid(repo, template, "HEAD").await?;
    git(repo, template, &["branch", "integration", &old_oid.hex]).await?;
    git(repo, template, &["switch", "-c", "contribution"]).await?;
    tokio::fs::write(repo.join(TRACKED), b"contribution\n").await?;
    git(repo, template, &["add", "--", TRACKED]).await?;
    git(repo, template, &["commit", "-m", "fixture contribution"]).await?;
    let source_oid = oid(repo, template, "HEAD").await?;
    assert_ne!(source_oid, old_oid);
    assert_eq!(oid(repo, template, "HEAD^").await?, old_oid);
    git(repo, template, &["switch", "workspace"]).await?;
    prepare_dirty_checkout(repo, template).await?;
    let workspace_oid = oid(repo, template, "HEAD").await?;
    assert_ne!(workspace_oid, source_oid);
    assert_ne!(workspace_oid, old_oid);
    assert_eq!(oid(repo, template, TARGET_REF).await?, old_oid);
    assert_eq!(
        git(repo, template, &["symbolic-ref", "HEAD"]).await?,
        "refs/heads/workspace"
    );
    Ok((old_oid, source_oid))
}

async fn prepare_dirty_checkout(repo: &Path, template: &Path) -> TestResult {
    let tracked = repo.join(TRACKED);
    tokio::fs::write(&tracked, b"workspace commit\n").await?;
    git(repo, template, &["add", "--", TRACKED]).await?;
    git(repo, template, &["commit", "-m", "fixture workspace"]).await?;
    tokio::fs::write(&tracked, format!("{STAGED}\n")).await?;
    git(repo, template, &["add", "--", TRACKED]).await?;
    tokio::fs::write(&tracked, UNSTAGED).await?;
    assert_eq!(
        git(repo, template, &["show", ":tracked.txt"]).await?,
        STAGED
    );
    assert_eq!(tokio::fs::read(tracked).await?, UNSTAGED);
    Ok(())
}

async fn oid(repo: &Path, template: &Path, reference: &str) -> TestResult<GitObjectId> {
    let hex = git(repo, template, &["rev-parse", "--verify", reference]).await?;
    Ok(GitObjectId::parse(GitObjectFormat::Sha1, &hex)?)
}

// Environnement borné du même type que le banc d’adoption de ref.
async fn git(repo: &Path, template: &Path, args: &[&str]) -> TestResult<String> {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").ok_or("PATH requis pour Git")?,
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
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args);
    let output = tokio::time::timeout(Duration::from_secs(15), command.output()).await??;
    assert!(
        output.status.success(),
        "Git de fixture {args:?} : {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}
