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

fn attach_repository(
    store: &UnleashStore,
    ids: &DeterministicIdGenerator,
    name: &str,
    root: &Path,
) -> ProjectRecord {
    let project_id = ProjectId::from_uuid(ids.new_uuid());
    let actor_id = ActorId::new("user:f010-fixture").unwrap();
    let authority_generation = store.active_authority_generation().unwrap();
    let commit = |command_type: &str, expected_revision, mutation| {
        store
            .commit_command(CommitCommandRequest {
                actor_id: actor_id.clone(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_uuid(ids.new_uuid()),
                    command_id: ids.new_command_id(),
                    authority_generation,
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
    };
    commit(
        "CreateProject",
        Revision::INITIAL,
        CommandMutation::CreateProject {
            project_id,
            name: name.to_owned(),
            weight: 1,
        },
    );
    let root_path = root.canonicalize().unwrap().display().to_string();
    let repository = ProjectRepositorySpec {
        repo_id: REPO_ID.to_owned(),
        root_path: root_path.clone(),
        default_branch: Some("workspace".to_owned()),
    };
    commit(
        "ReviseProject",
        Revision::new(1),
        CommandMutation::ReviseProject {
            project_id,
            name: name.to_owned(),
            description: String::new(),
            weight: 1,
            primary_root_path: Some(root_path),
            sources: Vec::new(),
            repositories: vec![repository.clone()],
            settings_json: json!({}),
        },
    );
    let attached = store.get_project(project_id).unwrap();
    assert_eq!(attached.revision, Revision::new(2));
    assert_eq!(attached.repositories, [repository]);
    attached
}

// T-F010-004 / REQ-GIT-004. Les OID synthétiques matérialisent le résultat du préparateur au port Store.
#[test]
fn t_f010_004_reopens_the_project_integration_candidate() {
    let data_root = local_test_dir("f010-candidate-store").unwrap();
    let workspace = local_test_dir("f010-candidate-workspace").unwrap();
    let other_workspace = local_test_dir("f010-candidate-other-workspace").unwrap();
    let ids = Arc::new(DeterministicIdGenerator::new(0xf010_0004));
    let mut config = StoreConfig::new(data_root.path());
    config.id_generator = ids.clone();
    let store = UnleashStore::open(config.clone()).unwrap();
    let project = attach_repository(&store, &ids, "Integration fixture", workspace.path());
    let other = attach_repository(
        &store,
        &ids,
        "Other fixture project",
        other_workspace.path(),
    );

    let old_oid = GitObjectId::parse(GitObjectFormat::Sha256, &"1".repeat(64)).unwrap();
    let source_oid = GitObjectId::parse(GitObjectFormat::Sha256, &"2".repeat(64)).unwrap();
    let merged_oid = GitObjectId::parse(GitObjectFormat::Sha256, &"3".repeat(64)).unwrap();
    let git_profile_digest = Sha256Digest::from_bytes(b"f010 synthetic Git profile");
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
            DirectIntegrationTarget {
                ref_name: "refs/heads/initial-integration".to_owned(),
                precondition: IntegrationTargetPrecondition::RefAbsent,
                git_profile_digest,
            },
            source_oid.clone(),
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
    reopened.shutdown().unwrap();
}
