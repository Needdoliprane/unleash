// SPDX-License-Identifier: Apache-2.0
//! Durabilité des candidats d’intégration déjà préparés au port interne du Store.

use std::{path::Path, sync::Arc};

use serde_json::{Map, json};
use unleash_domain::{ActorId, IdGeneratorPort, ProjectId, RequestId, Revision, Sha256Digest};
use unleash_protocol::{
    CommandEnvelope, GitObjectFormat, GitObjectId, ProtocolVersion, ReceiptState,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, DirectIntegrationTarget,
    IntegrationTargetPrecondition, PreparedIntegrationCandidateInput, ProjectRecord,
    ProjectRepositorySpec, StoreConfig, StoreError, UnleashStore,
};
use unleash_testkit::{DeterministicIdGenerator, local_test_dir};

const REPO_ID: &str = "repo-integration";

fn commit_project(
    store: &UnleashStore,
    ids: &DeterministicIdGenerator,
    project_id: ProjectId,
    command_type: &str,
    expected_revision: Revision,
    mutation: CommandMutation,
) {
    store
        .commit_command(CommitCommandRequest {
            actor_id: ActorId::new("user:f010-fixture").unwrap(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(ids.new_uuid()),
                command_id: ids.new_command_id(),
                authority_generation: store.active_authority_generation().unwrap(),
                actor_ref: None,
                project_id: Some(project_id),
                aggregate_id: project_id.as_uuid(),
                expected_revision,
                command_type: command_type.to_owned(),
                payload: Map::new(),
            },
            target_aggregate: AggregateKind::Project,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation,
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
        .unwrap();
}

fn repository(root: &Path) -> ProjectRepositorySpec {
    ProjectRepositorySpec {
        repo_id: REPO_ID.to_owned(),
        root_path: root.canonicalize().unwrap().display().to_string(),
        default_branch: Some("workspace".to_owned()),
    }
}

fn create_project_with_repositories(
    store: &UnleashStore,
    ids: &DeterministicIdGenerator,
    name: &str,
    repositories: &[ProjectRepositorySpec],
) -> ProjectRecord {
    let project_id = ProjectId::from_uuid(ids.new_uuid());
    commit_project(
        store,
        ids,
        project_id,
        "CreateProject",
        Revision::INITIAL,
        CommandMutation::CreateProject {
            project_id,
            name: name.to_owned(),
            weight: 1,
        },
    );
    revise_repositories(store, ids, project_id, name, Revision::new(1), repositories)
}

fn revise_repositories(
    store: &UnleashStore,
    ids: &DeterministicIdGenerator,
    project_id: ProjectId,
    name: &str,
    expected_revision: Revision,
    repositories: &[ProjectRepositorySpec],
) -> ProjectRecord {
    commit_project(
        store,
        ids,
        project_id,
        "ReviseProject",
        expected_revision,
        CommandMutation::ReviseProject {
            project_id,
            name: name.to_owned(),
            description: String::new(),
            weight: 1,
            primary_root_path: repositories.first().map(|repo| repo.root_path.clone()),
            sources: Vec::new(),
            repositories: repositories.to_vec(),
            settings_json: json!({}),
        },
    );
    let attached = store.get_project(project_id).unwrap();
    assert_eq!(attached.revision, expected_revision.next());
    assert_eq!(attached.repositories.as_slice(), repositories);
    attached
}

fn open_store(root: &Path) -> (StoreConfig, UnleashStore, Arc<DeterministicIdGenerator>) {
    let ids = Arc::new(DeterministicIdGenerator::new(0xf010_0004));
    let mut config = StoreConfig::new(root);
    config.id_generator = ids.clone();
    let store = UnleashStore::open(config.clone()).unwrap();
    (config, store, ids)
}

fn initial_candidate(project: &ProjectRecord) -> PreparedIntegrationCandidateInput {
    let source_oid = GitObjectId::parse(GitObjectFormat::Sha256, &"2".repeat(64)).unwrap();
    PreparedIntegrationCandidateInput {
        project_id: project.project_id,
        expected_project_revision: project.revision,
        repo_id: REPO_ID.to_owned(),
        target: DirectIntegrationTarget {
            ref_name: "refs/heads/initial-integration".to_owned(),
            precondition: IntegrationTargetPrecondition::RefAbsent,
            git_profile_digest: Sha256Digest::from_bytes(b"f010 synthetic Git profile"),
        },
        new_oid: source_oid.clone(),
        source_oid,
    }
}

fn assert_no_candidates(store: &UnleashStore) {
    let count = store
        .read_snapshot(|conn, _| {
            conn.query_row("SELECT COUNT(*) FROM integration_candidates", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(StoreError::from_rusqlite)
        })
        .unwrap();
    assert_eq!(count, 0);
}

// T-F010-004 / REQ-GIT-004. Les OID synthétiques matérialisent le résultat du préparateur au port Store.
#[test]
fn t_f010_004_reopens_the_project_integration_candidate() {
    let data_root = local_test_dir("f010-candidate-store").unwrap();
    let workspace = local_test_dir("f010-candidate-workspace").unwrap();
    let other_workspace = local_test_dir("f010-candidate-other-workspace").unwrap();
    let (config, store, ids) = open_store(data_root.path());
    let owner_repository = repository(workspace.path());
    let other_repository = repository(other_workspace.path());
    let project = create_project_with_repositories(
        &store,
        &ids,
        "Integration fixture",
        std::slice::from_ref(&owner_repository),
    );
    let other = create_project_with_repositories(
        &store,
        &ids,
        "Other fixture project",
        std::slice::from_ref(&other_repository),
    );

    let old_oid = GitObjectId::parse(GitObjectFormat::Sha256, &"1".repeat(64)).unwrap();
    let initial_candidate_input = initial_candidate(&project);
    let source_oid = initial_candidate_input.source_oid;
    let merged_oid = GitObjectId::parse(GitObjectFormat::Sha256, &"3".repeat(64)).unwrap();
    let git_profile_digest = initial_candidate_input.target.git_profile_digest;
    let plans = [
        (
            DirectIntegrationTarget {
                ref_name: "refs/heads/integration".to_owned(),
                precondition: IntegrationTargetPrecondition::ObservedOid(old_oid),
                git_profile_digest,
            },
            merged_oid,
        ),
        (
            initial_candidate_input.target,
            initial_candidate_input.new_oid,
        ),
    ];
    let candidates = plans.clone().map(|(target, new_oid)| {
        store
            .record_prepared_integration_candidate(PreparedIntegrationCandidateInput {
                project_id: project.project_id,
                expected_project_revision: project.revision,
                repo_id: REPO_ID.to_owned(),
                target,
                source_oid: source_oid.clone(),
                new_oid,
            })
            .unwrap()
    });
    let [existing, initial] = &candidates;
    assert_ne!(existing.candidate_id, initial.candidate_id);
    let other_candidate = store
        .record_prepared_integration_candidate(initial_candidate(&other))
        .unwrap();
    store.shutdown().unwrap();

    let reopened = UnleashStore::open(config).unwrap();
    assert_eq!(
        reopened.get_project(other.project_id).unwrap().repositories,
        other.repositories
    );
    for ((target, new_oid), committed) in plans.into_iter().zip(candidates) {
        let loaded = reopened
            .get_integration_candidate(project.project_id, committed.candidate_id)
            .unwrap();
        assert_eq!(loaded.project_id, project.project_id);
        assert_eq!(loaded.project_revision, project.revision);
        assert_eq!(loaded.candidate_id, committed.candidate_id);
        assert_eq!(loaded.revision, committed.revision);
        assert_eq!(loaded.repo_id, REPO_ID);
        assert_eq!(loaded.repository_root_path, owner_repository.root_path);
        assert_eq!(loaded.target.ref_name, target.ref_name);
        assert_eq!(loaded.target.precondition, target.precondition);
        assert_eq!(loaded.target.git_profile_digest, git_profile_digest);
        assert_eq!(loaded.source_oid, source_oid);
        assert_eq!(loaded.new_oid, new_oid);
        assert!(matches!(
            reopened.get_integration_candidate(other.project_id, committed.candidate_id),
            Err(StoreError::NotFound(_))
        ));
    }
    let loaded_other = reopened
        .get_integration_candidate(other.project_id, other_candidate.candidate_id)
        .unwrap();
    assert_eq!(
        loaded_other.repository_root_path,
        other_repository.root_path
    );
    assert!(matches!(
        reopened.get_integration_candidate(project.project_id, other_candidate.candidate_id),
        Err(StoreError::NotFound(_))
    ));
    reopened.shutdown().unwrap();
}

// T-F010-004 / REQ-GIT-004
#[test]
fn t_f010_004_refuses_stale_candidate_project_revision() {
    let data_root = local_test_dir("f010-candidate-stale").unwrap();
    let original = local_test_dir("f010-candidate-original").unwrap();
    let replacement = local_test_dir("f010-candidate-replacement").unwrap();
    let (_, store, ids) = open_store(data_root.path());
    let before = create_project_with_repositories(
        &store,
        &ids,
        "Integration fixture",
        &[repository(original.path())],
    );
    let prepared = initial_candidate(&before);
    let current = revise_repositories(
        &store,
        &ids,
        before.project_id,
        &before.name,
        before.revision,
        &[repository(replacement.path())],
    );

    let refusal = store.record_prepared_integration_candidate(prepared);
    assert!(
        matches!(
            &refusal,
            Err(StoreError::RevisionConflict {
                current_revision,
                expected_revision,
                command_id: None,
            }) if *current_revision == current.revision && *expected_revision == before.revision
        ),
        "refus inattendu pour le rattachement périmé : {refusal:?}"
    );
    assert_no_candidates(&store);
    store.shutdown().unwrap();
}

// T-F010-004 / REQ-GIT-004
#[test]
fn t_f010_004_refuses_ambiguous_candidate_repository() {
    let data_root = local_test_dir("f010-candidate-ambiguous").unwrap();
    let first = local_test_dir("f010-candidate-first-repo").unwrap();
    let second = local_test_dir("f010-candidate-second-repo").unwrap();
    let (_, store, ids) = open_store(data_root.path());
    let project = create_project_with_repositories(
        &store,
        &ids,
        "Integration fixture",
        &[repository(first.path()), repository(second.path())],
    );

    let refusal = store.record_prepared_integration_candidate(initial_candidate(&project));
    assert!(
        matches!(
            &refusal,
            Err(StoreError::InvalidArgument {
                reason: None,
                message,
            }) if message == "identifiant de dépôt ambigu dans le projet"
        ),
        "refus inattendu pour les deux rattachements homonymes : {refusal:?}"
    );
    assert_no_candidates(&store);
    store.shutdown().unwrap();
}
