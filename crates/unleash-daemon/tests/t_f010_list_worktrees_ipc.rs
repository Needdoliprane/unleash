// SPDX-License-Identifier: Apache-2.0
//! T-F010-001 — inventaire IPC en lecture seule et pagination d’une même collecte.

use std::{os::unix::fs::PermissionsExt, path::Path, time::Duration};

use serde_json::json;
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::worktrees::{
    GitObjectFormat, GitObjectId, InventoryCoverageStatus, ListWorktreesResult, WorktreeDirty,
    WorktreeItem, WorktreeOwnership,
};
use unleash_protocol::{ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, ReceiptState};
use unleash_testkit::local_test_dir;

#[allow(
    clippy::unwrap_used,
    reason = "Les commandes Git ne préparent que le dépôt temporaire de la fixture"
)]
async fn git(repo: &Path, template: &Path, args: &[&str]) -> String {
    let mut command = tokio::process::Command::new("git");
    command
        .current_dir(repo)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TEMPLATE_DIR", template)
        .env("GIT_TERMINAL_PROMPT", "0")
        .kill_on_drop(true)
        .args(args);
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[allow(
    clippy::unwrap_used,
    reason = "La création et le rattachement sont des prérequis du parcours IPC"
)]
async fn attach_repository(client: &mut UnleashClient, project: ProjectId, repo: &Path) {
    let mut command = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0x00f0_1001),
        command_id: CommandId::from_u128(0x00f0_1002),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: Some(project),
        aggregate_id: project.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: "CreateProject".to_owned(),
        payload: serde_json::from_value(json!({"name":"F010 fixture", "weight":1})).unwrap(),
    };
    let receipt = client.send_command(&command).await.unwrap();
    // Ces commandes préparent l'inventaire ; A1 validera séparément leurs états après la cascade.
    // Un reçu accepté ne prouve pas la fin : on attend l'effet observable dans les deux cas.
    assert!(matches!(
        receipt.state,
        ReceiptState::Accepted | ReceiptState::Completed
    ));
    assert_eq!(receipt.command_id, command.command_id);
    assert_eq!(receipt.aggregate_id, project.as_uuid());
    assert_eq!(receipt.new_revision, Revision::new(1));
    wait_for_project(client, project, Revision::new(1), None).await;
    command.request_id = RequestId::from_u128(0x00f0_1003);
    command.command_id = CommandId::from_u128(0x00f0_1004);
    "ReviseProject".clone_into(&mut command.command_type);
    command.expected_revision = receipt.new_revision;
    command.payload = serde_json::from_value(json!({
        "name": "F010 fixture",
        "description": "dépôt local temporaire",
        "weight": 1,
        "primary_root_path": null,
        "sources": [],
        "repositories": [{
            "repo_id": "repo-01",
            "root_path": repo.to_str().unwrap(),
            "default_branch": "integration"
        }],
        "settings_json": {}
    }))
    .unwrap();
    let receipt = client.send_command(&command).await.unwrap();
    assert!(matches!(
        receipt.state,
        ReceiptState::Accepted | ReceiptState::Completed
    ));
    assert_eq!(receipt.command_id, command.command_id);
    assert_eq!(receipt.aggregate_id, project.as_uuid());
    assert_eq!(receipt.new_revision, Revision::new(2));
    wait_for_project(client, project, Revision::new(2), Some(repo)).await;
}

/// Attend que `GetProject` rende le projet à la révision attendue, dépôt rattaché compris quand
/// `repo` est fourni. L'inventaire ne court ainsi jamais après un état qui n'existe pas encore.
#[allow(
    clippy::indexing_slicing,
    reason = "La fixture lit les champs de la projection qu'elle attend"
)]
async fn wait_for_project(
    client: &mut UnleashClient,
    project: ProjectId,
    revision: Revision,
    repo: Option<&Path>,
) {
    let reached = |result: &serde_json::Value| {
        result["revision"] == json!(revision)
            && repo.is_none_or(|repo| {
                result["repositories"]
                    .as_array()
                    .is_some_and(|repositories| {
                        repositories
                            .iter()
                            .any(|entry| entry["root_path"].as_str() == repo.to_str())
                    })
            })
    };
    let observed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let query = QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0x00f0_10ff),
                query_type: "GetProject".to_owned(),
                project_id: Some(project),
                payload: serde_json::Map::new(),
            };
            if client
                .query(&query)
                .await
                .is_ok_and(|response| reached(&response.result))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .is_ok();
    assert!(
        observed,
        "projet attendu à la révision {}",
        revision.as_u64()
    );
}

#[allow(
    clippy::unwrap_used,
    reason = "Le dépôt temporaire fournit l’OID et les fichiers des checkouts de fixture"
)]
async fn init_repository(repo: &Path, template: &Path) -> String {
    let version = git(repo, template, &["--version"]).await;
    assert!(version.starts_with("git version "));
    git(
        repo,
        template,
        &[
            "init",
            "--object-format=sha1",
            "--initial-branch=integration",
        ],
    )
    .await;
    let tracked = repo.join("tracked.txt");
    std::fs::write(&tracked, b"base\n").unwrap();
    git(repo, template, &["add", "--", "tracked.txt"]).await;
    git(
        repo,
        template,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "fixture",
        ],
    )
    .await;
    let head_oid = git(repo, template, &["rev-parse", "HEAD"]).await;
    assert_eq!(head_oid.len(), 40);
    head_oid
}

#[allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "Les deux parcours d’inventaire utilisent le daemon de leur fixture locale"
)]
async fn connect_fixture(data: &Path, rendezvous: &Path) -> (DaemonHandle, UnleashClient) {
    std::fs::set_permissions(rendezvous, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = DaemonConfig {
        data_root: Some(data.to_path_buf()),
        rendezvous_dir: Some(rendezvous.to_path_buf()),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(config).await.unwrap() else {
        panic!("daemon attendu démarré");
    };
    let client = UnleashClient::connect(ClientConfig::new(
        daemon.socket_path().to_owned(),
        ClientKind::Cli,
        "test",
    ))
    .await
    .unwrap();
    (daemon, client)
}

#[allow(
    clippy::unwrap_used,
    reason = "Exemple canonique de requête de la fixture"
)]
fn inventory_query(project: ProjectId) -> QueryEnvelope {
    let mut query: QueryEnvelope = serde_json::from_str(include_str!(
        "../../../.claude/examples/ipc-list-worktrees-query.json"
    ))
    .unwrap();
    query.project_id = Some(project);
    query
}

#[tokio::test]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "Le scénario IPC conserve les preuves avant/après de la fixture"
)]
async fn t_f010_001_lists_dirty_external_worktree_without_mutation() {
    let repo_dir = local_test_dir("f010-repo").unwrap();
    let repo = std::fs::canonicalize(repo_dir.path()).unwrap();
    let template = local_test_dir("f010-git-template").unwrap();
    let head_oid = init_repository(&repo, template.path()).await;
    let tracked = repo.join("tracked.txt");
    std::fs::write(&tracked, b"modified\r\n").unwrap();

    let data = local_test_dir("f010-data").unwrap();
    let rendezvous = local_test_dir("f010-rdv").unwrap();
    let (daemon, mut client) = connect_fixture(data.path(), rendezvous.path()).await;
    let project = ProjectId::from_u128(0x00f0_1005);
    attach_repository(&mut client, project, &repo).await;

    let index = repo.join(".git/index");
    let head = repo.join(".git/HEAD");
    let branch = repo.join(".git/refs/heads/integration");
    let before = [
        std::fs::read(&tracked).unwrap(),
        std::fs::read(&index).unwrap(),
        std::fs::read(&head).unwrap(),
        std::fs::read(&branch).unwrap(),
    ];
    let query = inventory_query(project);
    let response = client.query(&query).await.unwrap();
    assert_eq!(response.request_id, query.request_id);
    let result = &response.result;
    let digest = result["git_profile_digest"].as_str().unwrap();
    assert_eq!(digest.len(), 71);
    assert!(digest.starts_with("sha256:"));
    assert!(
        digest[7..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    let observed_at = result["observed_at"].as_str().unwrap();
    chrono::DateTime::parse_from_rfc3339(observed_at).unwrap();
    assert_eq!(
        *result,
        json!({
            "project_id": project,
            "repo_id": "repo-01",
            "object_format": "sha1",
            "git_profile_digest": digest,
            "observed_at": observed_at,
            "items": [{
                "path": repo.to_str().unwrap(),
                "head_oid": {"format": "sha1", "hex": head_oid},
                "branch_ref": "refs/heads/integration",
                "dirty": "dirty",
                "operations": [],
                "operations_complete": true,
                "operation_branches": [],
                "operation_branches_complete": true,
                "ownership": "external"
            }],
            "coverage": {"status": "complete"},
            "next_cursor": null
        })
    );
    let after = [
        std::fs::read(&tracked).unwrap(),
        std::fs::read(&index).unwrap(),
        std::fs::read(&head).unwrap(),
        std::fs::read(&branch).unwrap(),
    ];
    assert_eq!(before, after);
    drop(client);
    daemon
        .shutdown_graceful("F010 fixture terminée")
        .await
        .unwrap();
}

#[allow(
    clippy::unwrap_used,
    reason = "Les faits attendus viennent de la fixture Git créée"
)]
fn clean_external_item(path: &Path, head_oid: &str, branch_ref: &str) -> WorktreeItem {
    WorktreeItem {
        path: path.to_str().unwrap().to_owned(),
        head_oid: Some(GitObjectId::parse(GitObjectFormat::Sha1, head_oid).unwrap()),
        branch_ref: Some(branch_ref.to_owned()),
        dirty: WorktreeDirty::Clean,
        operations: Vec::new(),
        operations_complete: true,
        operation_branches: Vec::new(),
        operation_branches_complete: true,
        ownership: WorktreeOwnership::External,
    }
}

#[allow(
    clippy::unwrap_used,
    reason = "La fixture exige une réponse IPC d’inventaire valide"
)]
async fn inventory_page(
    client: &mut UnleashClient,
    project: ProjectId,
    request: u128,
    page_size: u16,
    cursor: Option<&str>,
) -> ListWorktreesResult {
    let mut query = inventory_query(project);
    query.request_id = RequestId::from_u128(request);
    let _ = query
        .payload
        .insert("page_size".to_owned(), json!(page_size));
    let _ = query
        .payload
        .insert("opaque_cursor".to_owned(), json!(cursor));
    let response = client.query(&query).await.unwrap();
    assert_eq!(response.request_id, query.request_id);
    assert!(response.result.get("next_cursor").is_some());
    serde_json::from_value(response.result).unwrap()
}

#[tokio::test]
#[allow(
    clippy::unwrap_used,
    reason = "Montage et résultats attendus de la fixture IPC"
)]
async fn t_f010_001_pages_keep_the_same_worktree_collection_after_a_file_change() {
    let fixture = local_test_dir("f010-pages-repo").unwrap();
    let root = std::fs::canonicalize(fixture.path()).unwrap();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    let template = local_test_dir("f010-git-template").unwrap();
    let head_oid = init_repository(&repo, template.path()).await;
    let linked = root.join("linked");
    git(
        &repo,
        template.path(),
        &[
            "worktree",
            "add",
            "-b",
            "inventory-linked",
            linked.to_str().unwrap(),
            "HEAD",
        ],
    )
    .await;
    let mut expected_items = [
        clean_external_item(&repo, &head_oid, "refs/heads/integration"),
        clean_external_item(&linked, &head_oid, "refs/heads/inventory-linked"),
    ];
    expected_items.sort_by(|left, right| left.path.cmp(&right.path));
    let [first_item, second_item] = &expected_items;

    let data = local_test_dir("f010-pages-data").unwrap();
    let rendezvous = local_test_dir("f010-pages-rdv").unwrap();
    let (daemon, mut client) = connect_fixture(data.path(), rendezvous.path()).await;
    let project = ProjectId::from_u128(0x00f0_1005);
    attach_repository(&mut client, project, &repo).await;

    let initial = inventory_page(&mut client, project, 0x00f0_1010, 2, None).await;
    assert_eq!(initial.project_id, project);
    assert_eq!(initial.repo_id, "repo-01");
    assert_eq!(initial.object_format, GitObjectFormat::Sha1);
    assert_eq!(initial.coverage.status, InventoryCoverageStatus::Complete);
    assert_eq!(initial.items, expected_items);
    assert_eq!(initial.next_cursor, None);

    let first = inventory_page(&mut client, project, 0x00f0_1011, 1, None).await;
    assert_eq!(first.project_id, initial.project_id);
    assert_eq!(first.repo_id, initial.repo_id);
    assert_eq!(first.object_format, initial.object_format);
    assert_eq!(first.git_profile_digest, initial.git_profile_digest);
    assert_eq!(first.coverage, initial.coverage);
    assert_eq!(first.items.as_slice(), std::slice::from_ref(first_item));
    let cursor = first.next_cursor.as_deref().unwrap();
    assert!(!cursor.is_empty());

    let changed = Path::new(&second_item.path).join("tracked.txt");
    assert_eq!(std::fs::read(&changed).unwrap(), b"base\n");
    let new_text = b"changed after the first inventory page\n";
    std::fs::write(&changed, new_text).unwrap();

    let last = inventory_page(&mut client, project, 0x00f0_1012, 1, Some(cursor)).await;
    assert_eq!(
        last,
        ListWorktreesResult {
            items: vec![second_item.clone()],
            next_cursor: None,
            ..first
        }
    );
    assert_eq!(std::fs::read(&changed).unwrap(), new_text);
    drop(client);
    daemon
        .shutdown_graceful("F010 pagination de fixture terminée")
        .await
        .unwrap();
}
