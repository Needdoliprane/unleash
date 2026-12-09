// SPDX-License-Identifier: Apache-2.0
//! REQ-CORE-003/005, REQ-KNOW-001: explicit workspace adoption on the real IPC socket.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]

use serde_json::{Map, Value, json};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{
    DaemonConfig, DaemonHandle, DaemonStartOutcome, PostCommitAction, PostCommitHook, UnleashDaemon,
};
use unleash_domain::{CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::{ClientKind, CommandEnvelope, ErrorCode, ProtocolVersion, QueryEnvelope};
use unleash_testkit::local_test_dir;

struct DropWorkspaceReply {
    command_id: CommandId,
    armed: AtomicBool,
}

impl PostCommitHook for DropWorkspaceReply {
    fn after_commit(&self, envelope: &CommandEnvelope) -> PostCommitAction {
        if envelope.command_id == self.command_id && self.armed.swap(false, Ordering::AcqRel) {
            PostCommitAction::DropConnection
        } else {
            PostCommitAction::Continue
        }
    }
}

fn object(value: Value) -> Map<String, Value> {
    let Value::Object(object) = value else {
        panic!("fixture payload must be an object");
    };
    object
}

async fn start(config: DaemonConfig) -> (DaemonHandle, UnleashClient) {
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(config).await.unwrap() else {
        panic!("fixture daemon required");
    };
    let client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "workspace-adoption-test",
    ))
    .await
    .unwrap();
    (handle, client)
}

fn command(
    client: &UnleashClient,
    project: ProjectId,
    id: u128,
    revision: u64,
    operation: &str,
    payload: Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: Some(project),
        aggregate_id: project.as_uuid(),
        expected_revision: Revision::new(revision),
        command_type: operation.to_owned(),
        payload: object(payload),
    }
}

async fn read(
    client: &mut UnleashClient,
    project: ProjectId,
    operation: &str,
    payload: Value,
) -> Result<Value, ClientError> {
    client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xa0ff),
            query_type: operation.to_owned(),
            project_id: Some(project),
            payload: object(payload),
        })
        .await
        .map(|response| response.result)
}

fn project_revision(root: &str, adopt: bool) -> Value {
    let mut payload = json!({
        "name":"Projet explicite", "description":"dossier de test local", "weight":1,
        "primary_root_path":null,
        "sources":[{"kind":"directory","path_or_uri":root,"label":"Dossier","read_only":false}],
        "repositories":[], "settings_json":{}
    });
    if adopt {
        payload["adopt_workspace"] = json!({"root_path":root});
    }
    payload
}

#[tokio::test]
async fn t_v2_workspace_adoption_explicit_atomic_durable() {
    let rendezvous = local_test_dir("workspace-v2-rdv").unwrap();
    std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("workspace-v2-data").unwrap();
    let source = local_test_dir("workspace-v2-source").unwrap();
    let alias_dir = local_test_dir("workspace-v2-alias").unwrap();
    let alias = alias_dir.path().join("source");
    symlink(source.path(), &alias).unwrap();
    let root = source.path().to_str().unwrap();
    let drop_reply = Arc::new(DropWorkspaceReply {
        command_id: CommandId::from_u128(0xa004),
        armed: AtomicBool::new(true),
    });
    let config = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        post_commit_hook: Some(drop_reply.clone()),
        ..DaemonConfig::default()
    };
    let (handle, mut client) = start(config.clone()).await;
    let project = ProjectId::from_u128(0xa001);
    let create = command(
        &client,
        project,
        0xa002,
        0,
        "CreateProject",
        json!({"name":"Projet","weight":1}),
    );
    client.send_command(&create).await.unwrap();
    let revise = command(
        &client,
        project,
        0xa003,
        1,
        "ReviseProject",
        project_revision(root, false),
    );
    client.send_command(&revise).await.unwrap();
    assert_eq!(
        read(&mut client, project, "ListWorkspaces", json!({}))
            .await
            .unwrap()["items"],
        json!([]),
        "a declared source alone must not create an implicit workspace"
    );
    let mut payload = project_revision(root, true);
    payload["adopt_workspace"]["root_path"] = json!(alias.to_str().unwrap());
    let adopt = command(&client, project, 0xa004, 2, "ReviseProject", payload);
    assert!(matches!(
        client.send_command(&adopt).await,
        Err(ClientError::Disconnected { .. })
    ));
    assert!(!drop_reply.armed.load(Ordering::Acquire));
    drop(client);
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "workspace-after-lost-reply",
    ))
    .await
    .unwrap();
    let retained = client
        .get_command_receipt(RequestId::from_u128(0xa0fe), adopt.command_id)
        .await
        .unwrap();
    let receipt = client.send_command(&adopt).await.unwrap();
    assert_eq!(receipt, retained.receipt);
    let rows = read(&mut client, project, "ListWorkspaces", json!({}))
        .await
        .unwrap();
    let spaces = rows["items"].as_array().unwrap();
    assert_eq!(spaces.len(), 1);
    let space = spaces[0].clone();
    assert_eq!(
        receipt.result_ref,
        Some(format!(
            "workspace:{}",
            space["workspace_id"].as_str().unwrap()
        ))
    );
    assert_eq!(
        space["root_path"],
        std::fs::canonicalize(source.path())
            .unwrap()
            .to_str()
            .unwrap()
    );
    assert_eq!(space["kind"], "directory");
    assert_eq!(space["status"], "active");
    assert_eq!(space["revision"], 1);
    assert!(space.get("worktree_id").is_none());
    assert!(space.get("repo_id").is_none());
    assert_eq!(
        client.send_command(&adopt).await.unwrap().receipt_id,
        receipt.receipt_id
    );
    let again = command(
        &client,
        project,
        0xa005,
        3,
        "ReviseProject",
        project_revision(root, true),
    );
    let repeated = client.send_command(&again).await.unwrap();
    assert_eq!(repeated.result_ref, receipt.result_ref);
    assert_eq!(
        read(&mut client, project, "ListWorkspaces", json!({}))
            .await
            .unwrap()["items"],
        rows["items"],
        "repeat adoption keeps the exact workspace identity and observed state"
    );
    let mut second_client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "workspace-concurrent",
    ))
    .await
    .unwrap();
    let concurrent_a = command(
        &client,
        project,
        0xa006,
        4,
        "ReviseProject",
        project_revision(root, true),
    );
    let concurrent_b = command(
        &second_client,
        project,
        0xa007,
        4,
        "ReviseProject",
        project_revision(root, true),
    );
    let (a, b) = tokio::join!(
        client.send_command(&concurrent_a),
        second_client.send_command(&concurrent_b)
    );
    assert_eq!(
        usize::from(a.is_ok()) + usize::from(b.is_ok()),
        1,
        "one compare-and-swap winner"
    );
    assert!(
        matches!(a.as_ref().err().or_else(|| b.as_ref().err()),Some(ClientError::Remote(error)) if error.code == ErrorCode::RevisionConflict)
    );
    assert_eq!(
        read(&mut client, project, "ListWorkspaces", json!({}))
            .await
            .unwrap()["items"],
        rows["items"]
    );
    drop(second_client);
    drop(client);
    handle.shutdown_graceful("workspace restart").await.unwrap();
    drop(handle);
    let (handle, mut client) = start(config).await;
    assert_eq!(
        read(&mut client, project, "ListWorkspaces", json!({}))
            .await
            .unwrap()["items"],
        rows["items"]
    );
    assert_eq!(
        client.send_command(&adopt).await.unwrap().receipt_id,
        receipt.receipt_id
    );
    handle
        .shutdown_graceful("workspace complete")
        .await
        .unwrap();
}

#[tokio::test]
async fn t_v2_workspace_adoption_fail_closed_and_project_scoped() {
    let rendezvous = local_test_dir("workspace-v2-reject-rdv").unwrap();
    std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("workspace-v2-reject-data").unwrap();
    let source = local_test_dir("workspace-v2-reject-source").unwrap();
    let other_source = local_test_dir("workspace-v2-other-source").unwrap();
    let forbidden = source.path().join(".claude");
    std::fs::create_dir(&forbidden).unwrap();
    let link = source.path().join("forbidden-link");
    symlink(&forbidden, &link).unwrap();
    let root = source.path().to_str().unwrap();
    let (handle, mut client) = start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await;
    let project = ProjectId::from_u128(0xb001);
    let other = ProjectId::from_u128(0xb002);
    for (index, id) in [project, other].into_iter().enumerate() {
        let create = command(
            &client,
            id,
            0xb010 + index as u128,
            0,
            "CreateProject",
            json!({"name":"Projet","weight":1}),
        );
        client.send_command(&create).await.unwrap();
    }
    let missing = source.path().join("missing");
    let parent_traversal = source
        .path()
        .join("..")
        .join(source.path().file_name().unwrap());
    for (index, path) in [
        other_source.path().to_str().unwrap(),
        "relative-path",
        missing.to_str().unwrap(),
        forbidden.to_str().unwrap(),
        link.to_str().unwrap(),
        parent_traversal.to_str().unwrap(),
    ]
    .into_iter()
    .enumerate()
    {
        let mut payload = project_revision(root, true);
        payload["adopt_workspace"]["root_path"] = json!(path);
        let invalid = command(
            &client,
            project,
            0xb020 + index as u128,
            1,
            "ReviseProject",
            payload,
        );
        assert!(
            matches!(client.send_command(&invalid).await,Err(ClientError::Remote(error)) if error.code == ErrorCode::InvalidArgument),
            "invalid adoption must be rejected before project/workspace changes"
        );
        assert_eq!(
            read(&mut client, project, "GetProject", json!({}))
                .await
                .unwrap()["revision"],
            1
        );
        assert_eq!(
            read(&mut client, project, "ListWorkspaces", json!({}))
                .await
                .unwrap()["items"],
            json!([])
        );
    }
    let mut unknown = project_revision(root, true);
    unknown["adopt_workspace"]["unexpected"] = json!("DO_NOT_ECHO");
    let invalid = command(&client, project, 0xb030, 1, "ReviseProject", unknown);
    assert!(
        matches!(client.send_command(&invalid).await,Err(ClientError::Remote(error)) if error.code == ErrorCode::InvalidArgument && !error.message.contains("DO_NOT_ECHO"))
    );
    let valid = command(
        &client,
        project,
        0xb031,
        1,
        "ReviseProject",
        project_revision(root, true),
    );
    client.send_command(&valid).await.unwrap();
    let rows = read(&mut client, project, "ListWorkspaces", json!({}))
        .await
        .unwrap();
    let id = rows["items"][0]["workspace_id"].clone();
    assert_eq!(
        read(&mut client, other, "ListWorkspaces", json!({}))
            .await
            .unwrap()["items"],
        json!([])
    );
    assert!(
        matches!(read(&mut client,other,"GetWorkspace",json!({"workspace_id":id})).await,Err(ClientError::Remote(error)) if error.code == ErrorCode::NotFoundOrHidden || error.code == ErrorCode::ScopeDenied)
    );
    let other_adoption = command(
        &client,
        other,
        0xb034,
        1,
        "ReviseProject",
        project_revision(root, true),
    );
    client.send_command(&other_adoption).await.unwrap();
    let other_rows = read(&mut client, other, "ListWorkspaces", json!({}))
        .await
        .unwrap();
    assert_eq!(other_rows["items"].as_array().unwrap().len(), 1);
    assert_ne!(other_rows["items"][0]["workspace_id"], id);
    let stale = command(
        &client,
        project,
        0xb032,
        1,
        "ReviseProject",
        project_revision(root, true),
    );
    assert!(
        matches!(client.send_command(&stale).await,Err(ClientError::Remote(error)) if error.code == ErrorCode::RevisionConflict)
    );
    let mut probe = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Probe,
        "workspace-probe",
    ))
    .await
    .unwrap();
    let denied = command(
        &probe,
        project,
        0xb033,
        2,
        "ReviseProject",
        project_revision(root, true),
    );
    assert!(
        matches!(probe.send_command(&denied).await,Err(ClientError::Remote(error)) if error.code == ErrorCode::CapabilityDenied)
    );
    assert_eq!(
        read(&mut client, project, "ListWorkspaces", json!({}))
            .await
            .unwrap()["items"],
        rows["items"]
    );
    handle
        .shutdown_graceful("workspace rejections complete")
        .await
        .unwrap();
}

async fn fixture_git(root: &std::path::Path, args: &[&str]) {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        tokio::process::Command::new("git")
            .current_dir(root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .kill_on_drop(true)
            .args(args)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        output.status.success(),
        "git fixture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn t_v2_workspace_adoption_keeps_declared_git_access() {
    let rendezvous = local_test_dir("workspace-v2-git-rdv").unwrap();
    std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("workspace-v2-git-data").unwrap();
    let source = local_test_dir("workspace-v2-git-source").unwrap();
    fixture_git(
        source.path(),
        &[
            "-c",
            "init.templateDir=",
            "init",
            "-q",
            "--initial-branch=main",
        ],
    )
    .await;
    std::fs::write(source.path().join("tracked.txt"), b"before\n").unwrap();
    fixture_git(
        source.path(),
        &["-c", "core.hooksPath=/dev/null", "add", "--", "tracked.txt"],
    )
    .await;
    fixture_git(
        source.path(),
        &[
            "-c",
            "user.name=Workspace fixture",
            "-c",
            "user.email=workspace@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-qm",
            "fixture",
        ],
    )
    .await;
    std::fs::write(source.path().join("tracked.txt"), b"after\n").unwrap();
    let root = std::fs::canonicalize(source.path()).unwrap();
    let root = root.to_str().unwrap();
    let aliases = local_test_dir("workspace-v2-git-aliases").unwrap();
    let alias = aliases.path().join("repository");
    symlink(source.path(), &alias).unwrap();
    let (handle, mut client) = start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await;
    let project = ProjectId::from_u128(0xc001);
    let other = ProjectId::from_u128(0xc002);
    for (index, (owner, repository)) in [(project, "repo-visible"), (other, "repo-other-project")]
        .into_iter()
        .enumerate()
    {
        let create = command(
            &client,
            owner,
            0xc010 + index as u128,
            0,
            "CreateProject",
            json!({"name":"Projet Git","weight":1}),
        );
        client.send_command(&create).await.unwrap();
        let mut payload = project_revision(root, true);
        let declared_root = if owner == other {
            alias.to_str().unwrap()
        } else {
            root
        };
        payload["repositories"] =
            json!([{"repo_id":repository,"root_path":declared_root,"default_branch":"main"}]);
        let adopt = command(
            &client,
            owner,
            0xc020 + index as u128,
            1,
            "ReviseProject",
            payload,
        );
        client.send_command(&adopt).await.unwrap();
        let spaces = read(&mut client, owner, "ListWorkspaces", json!({}))
            .await
            .unwrap();
        assert_eq!(
            spaces["items"][0]["repo_id"], repository,
            "only the same project's declared repository is linked"
        );
        let space = read(
            &mut client,
            owner,
            "GetWorkspace",
            json!({"workspace_id":spaces["items"][0]["workspace_id"]}),
        )
        .await
        .unwrap();
        assert_eq!(space["repo_id"], repository);
    }
    let diff = read(
        &mut client,
        project,
        "GetWorkspaceDiff",
        json!({"repo_id":"repo-visible"}),
    )
    .await
    .unwrap();
    assert!(
        diff["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "tracked.txt")
    );
    assert!(
        diff["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line.as_str().is_some_and(|line| line.contains("+after")))
    );
    assert!(
        matches!(read(&mut client,project,"GetWorkspaceDiff",json!({"repo_id":"repo-other-project"})).await,Err(ClientError::Remote(error)) if error.code==ErrorCode::NotFoundOrHidden || error.code==ErrorCode::ScopeDenied)
    );
    let mut ambiguous = project_revision(root, false);
    ambiguous["repositories"] = json!([
        {"repo_id":"repo-visible","root_path":root,"default_branch":"main"},
        {"repo_id":"repo-ambiguous","root_path":root,"default_branch":"main"}
    ]);
    let revision = command(&client, project, 0xc030, 2, "ReviseProject", ambiguous);
    client.send_command(&revision).await.unwrap();
    let spaces = read(&mut client, project, "ListWorkspaces", json!({}))
        .await
        .unwrap();
    assert!(
        spaces["items"][0].get("repo_id").is_none(),
        "an ambiguous declaration must not choose a repository"
    );
    handle
        .shutdown_graceful("workspace Git complete")
        .await
        .unwrap();
}
