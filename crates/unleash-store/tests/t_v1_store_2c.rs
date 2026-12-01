// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration Wave 2C (`unleash-store`) :
//! - Connecteurs documentaires F013 (`connectors.rs`, 17 opérations + finalisation) ;
//! - Moteur de connaissances et d'indexation F009 (`knowledge_index.rs`, 9 opérations) ;
//! - Publication Git et cycle de vie des worktrees F010 (`integration_publication.rs`, 4 opérations).

use rusqlite::params;
use serde_json::json;
use unleash_domain::{
    ActionId, ActorId, AuthorityGeneration, CommandId, EvidenceId, LeaseId, MissionId, ProjectId,
    RequestId, Revision, Sha256Digest, TimestampMs, WorktreeId,
};
use unleash_protocol::{ErrorCode, GitObjectFormat, GitObjectId, ReasonCode};
use unleash_store::connectors::{
    AssignDocumentScopeRequest, AssignResourceRequest, BrowseResourcesQuery,
    CancelAccountConnectionRequest, CaptureConsistency, CompleteAccountConnectionRequest,
    ConfigureWatchRequest, ConnectAccountRequest, ConnectorAccessMode, ConnectorAccountState,
    ConnectorAccountTestOutcome, ConnectorAssignmentState, ConnectorClientProfile,
    ConnectorCommandContext, ConnectorConnectionInitialState, ConnectorConnectionState,
    ConnectorOwnerType, ConnectorProviderKind, ConnectorResourceAccessState,
    ConnectorRevisionPolicy, ConnectorTargetKind, ConnectorWatchState, DisconnectAccountRequest,
    ListAssignmentsQuery, ListConnectorAccountsQuery, PreviewResourceQuery, PrincipalSubjectType,
    ProviderPrincipalBinding, RefreshResourceRequest, RemoveAssignmentRequest,
    SearchResourcesQuery, TestConnectorAccountRequest,
};
use unleash_store::integration_publication::{
    GetWorkspaceDiffQuery, GitReconciliationStatus, IntegrationCommandContext,
    IntegrationPublicationState, PublishIntegrationRequest, RetireWorktreeRequest,
};
use unleash_store::knowledge_index::{
    AttachDiscoveryReceiptRequest, DependencyEdgeState, DiscoveryUseKind, IndexGenerationState,
    KnowledgeCommandContext, KnowledgeCoverageStatus, KnowledgeEntityKind,
    KnowledgeFreshnessStatus, ListDependenciesQuery, ListWorkspacesQuery, RebuildIndexRequest,
    RequestDependencyRequest, RequiredFreshness, SearchKnowledgeQuery, SourceSnapshotConsistency,
    SourceSnapshotKind, WorkspaceKind, WorkspaceState,
};
use unleash_store::{StoreConfig, StoreError, UnleashStore, WriteCriticality};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn open_test_store(
    label: &str,
) -> Result<(tempfile::TempDir, UnleashStore), Box<dyn std::error::Error>> {
    let dir = local_test_dir(label)?;
    let config = StoreConfig::new(dir.path().join("store"));
    let store = UnleashStore::open(config)?;
    Ok((dir, store))
}

fn conn_cmd(
    auth: AuthorityGeneration,
    seq: u128,
) -> Result<ConnectorCommandContext, Box<dyn std::error::Error>> {
    Ok(ConnectorCommandContext {
        actor_id: ActorId::new("uid:1000")?,
        command_id: CommandId::from_u128(1000 + seq),
        request_id: RequestId::from_u128(2000 + seq),
        authority_generation: auth,
    })
}

fn know_cmd(
    auth: AuthorityGeneration,
    seq: u128,
) -> Result<KnowledgeCommandContext, Box<dyn std::error::Error>> {
    Ok(KnowledgeCommandContext {
        actor_id: ActorId::new("uid:1000")?,
        command_id: CommandId::from_u128(3000 + seq),
        request_id: RequestId::from_u128(4000 + seq),
        authority_generation: auth,
    })
}

fn git_cmd(
    auth: AuthorityGeneration,
    seq: u128,
) -> Result<IntegrationCommandContext, Box<dyn std::error::Error>> {
    Ok(IntegrationCommandContext {
        actor_id: ActorId::new("uid:1000")?,
        command_id: CommandId::from_u128(5000 + seq),
        request_id: RequestId::from_u128(6000 + seq),
        authority_generation: auth,
    })
}

fn seed_secret_and_object(
    store: &UnleashStore,
    secret_ref_id: &str,
    obj_hash: Sha256Digest,
) -> TestResult {
    store.execute_in_writer_tx(WriteCriticality::Normal, {
        let sec_id = secret_ref_id.to_owned();
        move |tx, now| {
            tx.execute(
                "INSERT INTO secret_references(
                    secret_ref_id, opaque_secret_ref, namespace, purpose, secret_kind, target_kind,
                    target_id, backend_kind, status, created_at_ms, updated_at_ms
                 ) VALUES(?1, ?2, 'connectors', 'oauth_refresh', 'token', 'connector_account',
                          'acc-1', 'keychain', 'active', ?3, ?3)",
                params![sec_id, format!("secret://vault/{sec_id}"), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO object_records(
                    object_hash, object_generation, relative_path, byte_length, media_type, state,
                    created_at_ms
                 ) VALUES(?1, 1, ?2, 2048, 'text/markdown', 'live', ?3)",
                params![
                    obj_hash.as_prefixed_str(),
                    format!("objects/{}", obj_hash.hex()),
                    now.as_i64()
                ],
            )?;
            Ok(())
        }
    })?;
    Ok(())
}

fn sample_binding(sub: &str) -> ProviderPrincipalBinding {
    ProviderPrincipalBinding {
        principal_issuer: "https://accounts.google.com".to_owned(),
        principal_subject_type: PrincipalSubjectType::User,
        principal_subject_id: sub.to_owned(),
        tenant_or_workspace_id: Some("workspace-ovpt".to_owned()),
    }
}

// ============================================================================
// F013 — Connecteurs documentaires (17 opérations + finalisation)
// ============================================================================

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario bout-en-bout complet des comptes et connexions F013"
)]
fn t_f013_connect_complete_identity_guard_cancel_test_disconnect() -> TestResult {
    let (_dir, store) = open_test_store("f013-accounts")?;
    let auth = store.daemon_state()?.authority_generation;
    let obj_hash = Sha256Digest::from_bytes(b"doc-v1");
    seed_secret_and_object(&store, "sec-conn-1", obj_hash)?;
    let far_future = TimestampMs::new(i64::MAX / 2);

    // 1. ConnectAccount (rejet BYO sans profile_ref)
    let bad_byo = ConnectAccountRequest {
        command: conn_cmd(auth, 1)?,
        connection_id: "conn-bad".to_owned(),
        connector_account_id: None,
        provider_kind: ConnectorProviderKind::GoogleDrive,
        client_profile: ConnectorClientProfile::BringYourOwn,
        profile_ref: None,
        requested_scopes: vec!["drive.readonly".to_owned()],
        initial_state: ConnectorConnectionInitialState::Pending,
        consent_url: None,
        remediation: None,
        expires_at_ms: far_future,
        expected_revision: Revision::INITIAL,
    };
    assert!(matches!(
        store.connect_account(bad_byo),
        Err(StoreError::InvalidArgument { .. })
    ));

    // 2. ConnectAccount + idempotence + conflit d'idempotence
    let connect_req = ConnectAccountRequest {
        command: conn_cmd(auth, 2)?,
        connection_id: "conn-1".to_owned(),
        connector_account_id: None,
        provider_kind: ConnectorProviderKind::GoogleDrive,
        client_profile: ConnectorClientProfile::OvptOfficial,
        profile_ref: None,
        requested_scopes: vec!["drive.readonly".to_owned()],
        initial_state: ConnectorConnectionInitialState::UserActionRequired,
        consent_url: Some("https://accounts.google.com/o/oauth2/v2/auth".to_owned()),
        remediation: Some(json!({"step": "open_browser"})),
        expires_at_ms: far_future,
        expected_revision: Revision::INITIAL,
    };
    let created = store.connect_account(connect_req.clone())?;
    assert_eq!(
        created.connection.state,
        ConnectorConnectionState::UserActionRequired
    );
    assert_eq!(created.connection.revision, Revision::new(1));

    // Rejeu idempotent exact -> même reçu
    let replayed = store.connect_account(connect_req.clone())?;
    assert_eq!(replayed.receipt_id, created.receipt_id);
    assert_eq!(replayed.connection, created.connection);

    // Même command_id avec payload différent -> IdempotencyConflict
    let mut conflicting = connect_req;
    conflicting.requested_scopes = vec!["drive.metadata.readonly".to_owned()];
    assert!(matches!(
        store.connect_account(conflicting),
        Err(StoreError::IdempotencyConflict { .. })
    ));

    // GetAccountConnection
    let fetched_conn = store.get_account_connection("conn-1")?;
    assert_eq!(fetched_conn.connection_id, "conn-1");

    // 3. CompleteAccountConnection -> crée connector_accounts lié à sec-conn-1
    let completed = store.complete_account_connection(CompleteAccountConnectionRequest {
        command: conn_cmd(auth, 3)?,
        connection_id: "conn-1".to_owned(),
        connector_account_id: "acc-1".to_owned(),
        expected_connection_revision: Revision::new(1),
        expected_account_revision: Some(Revision::INITIAL),
        principal_binding: sample_binding("google-sub-alice"),
        secret_ref_id: Some("sec-conn-1".to_owned()),
        consented_scopes: vec!["drive.readonly".to_owned()],
    })?;
    assert_eq!(completed.account.state, ConnectorAccountState::Active);
    assert_eq!(completed.account.auth_generation, 1);
    assert_eq!(
        completed.account.secret_ref_id.as_deref(),
        Some("sec-conn-1")
    );

    // 4. Réauthentification avec identité différente -> AccountIdentityMismatch
    let reauth_conn = store.connect_account(ConnectAccountRequest {
        command: conn_cmd(auth, 4)?,
        connection_id: "conn-reauth".to_owned(),
        connector_account_id: Some("acc-1".to_owned()),
        provider_kind: ConnectorProviderKind::GoogleDrive,
        client_profile: ConnectorClientProfile::OvptOfficial,
        profile_ref: None,
        requested_scopes: vec!["drive.readonly".to_owned()],
        initial_state: ConnectorConnectionInitialState::Pending,
        consent_url: None,
        remediation: None,
        expires_at_ms: far_future,
        expected_revision: Revision::INITIAL,
    })?;
    let mismatch_err = store
        .complete_account_connection(CompleteAccountConnectionRequest {
            command: conn_cmd(auth, 5)?,
            connection_id: "conn-reauth".to_owned(),
            connector_account_id: "acc-1".to_owned(),
            expected_connection_revision: reauth_conn.connection.revision,
            expected_account_revision: Some(Revision::new(1)),
            principal_binding: sample_binding("google-sub-bob"),
            secret_ref_id: Some("sec-conn-1".to_owned()),
            consented_scopes: vec!["drive.readonly".to_owned()],
        })
        .err()
        .ok_or("attendu AccountIdentityMismatch")?;
    assert_eq!(mismatch_err.error_code(), ErrorCode::CapabilityDenied);
    assert_eq!(
        mismatch_err.reason_code(),
        Some(ReasonCode::AccountIdentityMismatch)
    );

    // CancelAccountConnection sur conn-reauth
    let cancelled = store.cancel_account_connection(CancelAccountConnectionRequest {
        command: conn_cmd(auth, 6)?,
        connection_id: "conn-reauth".to_owned(),
        expected_revision: Revision::new(1),
        reason_code: Some("USER_CANCELLED".to_owned()),
    })?;
    assert_eq!(
        cancelled.connection.state,
        ConnectorConnectionState::Cancelled
    );

    // 5. TestConnectorAccount -> transitions active / auth_required / access_unverified / access_revoked
    let tested = store.test_connector_account(TestConnectorAccountRequest {
        command: conn_cmd(auth, 7)?,
        connector_account_id: "acc-1".to_owned(),
        expected_revision: Revision::new(1),
        outcome: ConnectorAccountTestOutcome::AuthRequired,
        observed_scopes: None,
        detail: Some("token expired".to_owned()),
    })?;
    assert_eq!(tested.account.state, ConnectorAccountState::AuthRequired);
    assert_eq!(tested.account.revision, Revision::new(2));

    // Révision obsolète -> RevisionConflict
    assert!(matches!(
        store.test_connector_account(TestConnectorAccountRequest {
            command: conn_cmd(auth, 8)?,
            connector_account_id: "acc-1".to_owned(),
            expected_revision: Revision::new(1),
            outcome: ConnectorAccountTestOutcome::Active,
            observed_scopes: None,
            detail: None,
        }),
        Err(StoreError::RevisionConflict { .. })
    ));

    // 6. GetConnectorAccount + ListConnectorAccounts
    let fetched_acc = store.get_connector_account("acc-1")?;
    assert_eq!(fetched_acc.state, ConnectorAccountState::AuthRequired);
    let listed = store.list_connector_accounts(ListConnectorAccountsQuery {
        provider_kind: Some(ConnectorProviderKind::GoogleDrive),
        state: None,
        limit: Some(10),
        opaque_cursor: None,
    })?;
    assert_eq!(listed.items.len(), 1);

    // 7. DisconnectAccount -> état disconnected, secret_ref_id effacé
    let disconnected = store.disconnect_account(DisconnectAccountRequest {
        command: conn_cmd(auth, 9)?,
        connector_account_id: "acc-1".to_owned(),
        expected_revision: Revision::new(2),
    })?;
    assert_eq!(
        disconnected.account.state,
        ConnectorAccountState::Disconnected
    );
    assert_eq!(disconnected.account.secret_ref_id, None);
    assert_eq!(disconnected.account.revision, Revision::new(3));

    store.shutdown()?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario bout-en-bout complet des ressources, snapshots, affectations et watches F013"
)]
fn t_f013_resources_snapshots_assignments_watches_and_queries() -> TestResult {
    let (_dir, store) = open_test_store("f013-resources")?;
    let auth = store.daemon_state()?.authority_generation;
    let hash_v1 = Sha256Digest::from_bytes(b"spec-content-v1");
    let hash_v2 = Sha256Digest::from_bytes(b"spec-content-v2");
    seed_secret_and_object(&store, "sec-r1", hash_v1)?;
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO object_records(
                object_hash, object_generation, relative_path, byte_length, media_type, state,
                created_at_ms
             ) VALUES(?1, 1, ?2, 4096, 'text/markdown', 'live', ?3)",
            params![hash_v2.as_prefixed_str(), "objects/v2", now.as_i64()],
        )?;
        Ok(())
    })?;

    // Créer compte actif acc-1
    let far_future = TimestampMs::new(i64::MAX / 2);
    store.connect_account(ConnectAccountRequest {
        command: conn_cmd(auth, 20)?,
        connection_id: "conn-r1".to_owned(),
        connector_account_id: None,
        provider_kind: ConnectorProviderKind::Notion,
        client_profile: ConnectorClientProfile::InternalToken,
        profile_ref: None,
        requested_scopes: vec!["read_content".to_owned()],
        initial_state: ConnectorConnectionInitialState::Pending,
        consent_url: None,
        remediation: None,
        expires_at_ms: far_future,
        expected_revision: Revision::INITIAL,
    })?;
    store.complete_account_connection(CompleteAccountConnectionRequest {
        command: conn_cmd(auth, 21)?,
        connection_id: "conn-r1".to_owned(),
        connector_account_id: "acc-r1".to_owned(),
        expected_connection_revision: Revision::new(1),
        expected_account_revision: None,
        principal_binding: ProviderPrincipalBinding {
            principal_issuer: "https://api.notion.com".to_owned(),
            principal_subject_type: PrincipalSubjectType::Integration,
            principal_subject_id: "bot-42".to_owned(),
            tenant_or_workspace_id: Some("ws-notion-1".to_owned()),
        },
        secret_ref_id: Some("sec-r1".to_owned()),
        consented_scopes: vec!["read_content".to_owned()],
    })?;

    // RefreshResource : 2 ressources visibles + 1 ressource masquée (missing_or_hidden)
    let r1 = store.refresh_resource(RefreshResourceRequest {
        command: conn_cmd(auth, 22)?,
        resource_id: "res-1".to_owned(),
        connector_account_id: "acc-r1".to_owned(),
        provider_kind: ConnectorProviderKind::Notion,
        resource_kind: "page".to_owned(),
        provider_object_id: "notion-page-1".to_owned(),
        container_id: Some("space-a".to_owned()),
        title: "Architecture Unleash".to_owned(),
        mime_type: Some("text/markdown".to_owned()),
        parent_refs: vec!["root-folder".to_owned()],
        display_url: Some("https://notion.so/arch".to_owned()),
        revision_hint: Some("rev-1".to_owned()),
        capabilities: vec!["read".to_owned()],
        access_state: ConnectorResourceAccessState::Accessible,
        permissions_observed_at_ms: TimestampMs::new(5000),
        snapshot_id: "snap-r1-v1".to_owned(),
        revision_ref: "rev-1".to_owned(),
        content_hash: hash_v1,
        extraction_version: "notion-v1".to_owned(),
        capture_consistency: CaptureConsistency::ImmutableVersionCoherent,
        byte_count: 2048,
        evidence_ref: None,
    })?;
    assert_eq!(r1.snapshot.auth_generation, 1);

    store.refresh_resource(RefreshResourceRequest {
        command: conn_cmd(auth, 23)?,
        resource_id: "res-2".to_owned(),
        connector_account_id: "acc-r1".to_owned(),
        provider_kind: ConnectorProviderKind::Notion,
        resource_kind: "page".to_owned(),
        provider_object_id: "notion-page-2".to_owned(),
        container_id: Some("space-a".to_owned()),
        title: "Budget Q4".to_owned(),
        mime_type: Some("text/markdown".to_owned()),
        parent_refs: vec!["root-folder".to_owned()],
        display_url: None,
        revision_hint: Some("rev-2".to_owned()),
        capabilities: vec!["read".to_owned()],
        access_state: ConnectorResourceAccessState::Accessible,
        permissions_observed_at_ms: TimestampMs::new(5001),
        snapshot_id: "snap-r2-v1".to_owned(),
        revision_ref: "rev-2".to_owned(),
        content_hash: hash_v2,
        extraction_version: "notion-v1".to_owned(),
        capture_consistency: CaptureConsistency::Unverified,
        byte_count: 4096,
        evidence_ref: None,
    })?;

    store.refresh_resource(RefreshResourceRequest {
        command: conn_cmd(auth, 24)?,
        resource_id: "res-hidden".to_owned(),
        connector_account_id: "acc-r1".to_owned(),
        provider_kind: ConnectorProviderKind::Notion,
        resource_kind: "page".to_owned(),
        provider_object_id: "notion-secret-page".to_owned(),
        container_id: Some("space-a".to_owned()),
        title: "Secret HR".to_owned(),
        mime_type: None,
        parent_refs: vec!["root-folder".to_owned()],
        display_url: None,
        revision_hint: None,
        capabilities: vec![],
        access_state: ConnectorResourceAccessState::MissingOrHidden,
        permissions_observed_at_ms: TimestampMs::new(5002),
        snapshot_id: "snap-hidden-v1".to_owned(),
        revision_ref: "rev-h".to_owned(),
        content_hash: hash_v1,
        extraction_version: "notion-v1".to_owned(),
        capture_consistency: CaptureConsistency::Inconsistent,
        byte_count: 100,
        evidence_ref: None,
    })?;

    // BrowseResources avec pagination (exclut missing_or_hidden !)
    let page1 = store.browse_resources(BrowseResourcesQuery {
        connector_account_id: "acc-r1".to_owned(),
        container_id: Some("space-a".to_owned()),
        parent_ref: Some("root-folder".to_owned()),
        limit: Some(1),
        opaque_cursor: None,
    })?;
    assert_eq!(page1.items.len(), 1);
    assert_eq!(
        page1.items.first().map(|r| r.resource_id.as_str()),
        Some("res-1")
    );
    let cursor = page1.opaque_next_cursor.ok_or("curseur attendu")?;
    let page2 = store.browse_resources(BrowseResourcesQuery {
        connector_account_id: "acc-r1".to_owned(),
        container_id: Some("space-a".to_owned()),
        parent_ref: Some("root-folder".to_owned()),
        limit: Some(5),
        opaque_cursor: Some(cursor),
    })?;
    assert_eq!(page2.items.len(), 1);
    assert_eq!(
        page2.items.first().map(|r| r.resource_id.as_str()),
        Some("res-2")
    );
    assert!(page2.opaque_next_cursor.is_none());

    // SearchResources : ne révèle jamais res-hidden
    let search_hidden = store.search_resources(SearchResourcesQuery {
        connector_account_id: Some("acc-r1".to_owned()),
        provider_kind: None,
        resource_kind: None,
        query: "secret hr".to_owned(),
        limit: Some(10),
        opaque_cursor: None,
    })?;
    assert!(search_hidden.items.is_empty());

    let search_arch = store.search_resources(SearchResourcesQuery {
        connector_account_id: Some("acc-r1".to_owned()),
        provider_kind: Some(ConnectorProviderKind::Notion),
        resource_kind: Some("page".to_owned()),
        query: "architecture".to_owned(),
        limit: Some(10),
        opaque_cursor: None,
    })?;
    assert_eq!(search_arch.items.len(), 1);

    // GetResource + PreviewResource (y compris avertissement sur capture_consistency=unverified)
    assert!(matches!(
        store.get_resource("res-hidden"),
        Err(StoreError::NotFound(_))
    ));
    let detail = store.get_resource("res-1")?;
    assert_eq!(
        detail
            .latest_snapshot
            .as_ref()
            .map(|s| s.snapshot_id.as_str()),
        Some("snap-r1-v1")
    );
    let preview2 = store.preview_resource(PreviewResourceQuery {
        resource_id: "res-2".to_owned(),
        snapshot_id: None,
    })?;
    assert_eq!(preview2.object_byte_length, 4096);
    assert!(
        preview2
            .warnings
            .iter()
            .any(|w| w.contains("capture_consistency=unverified"))
    );

    // AssignResource (pinned_revision sans snapshot refusé ; avec snapshot accepté ; déduplication)
    assert!(matches!(
        store.assign_resource(AssignResourceRequest {
            command: conn_cmd(auth, 25)?,
            assignment_id: "asg-bad".to_owned(),
            connector_account_id: "acc-r1".to_owned(),
            resource_id: "res-1".to_owned(),
            owner_type: ConnectorOwnerType::Project,
            owner_id: "proj-x".to_owned(),
            access_mode: ConnectorAccessMode::ReadSnapshotPinned,
            revision_policy: ConnectorRevisionPolicy::PinnedRevision,
            pinned_snapshot_id: None,
            expected_revision: Revision::INITIAL,
        }),
        Err(StoreError::InvalidArgument { .. })
    ));

    let assigned = store.assign_resource(AssignResourceRequest {
        command: conn_cmd(auth, 26)?,
        assignment_id: "asg-1".to_owned(),
        connector_account_id: "acc-r1".to_owned(),
        resource_id: "res-1".to_owned(),
        owner_type: ConnectorOwnerType::Project,
        owner_id: "proj-x".to_owned(),
        access_mode: ConnectorAccessMode::ReadSnapshotPinned,
        revision_policy: ConnectorRevisionPolicy::PinnedRevision,
        pinned_snapshot_id: Some("snap-r1-v1".to_owned()),
        expected_revision: Revision::INITIAL,
    })?;
    assert_eq!(
        assigned.assignment.target_kind,
        ConnectorTargetKind::Resource
    );

    // Ajout dupliqué -> conserve une seule identité métier ("asg-1")
    let dedup = store.assign_resource(AssignResourceRequest {
        command: conn_cmd(auth, 27)?,
        assignment_id: "asg-dup".to_owned(),
        connector_account_id: "acc-r1".to_owned(),
        resource_id: "res-1".to_owned(),
        owner_type: ConnectorOwnerType::Project,
        owner_id: "proj-x".to_owned(),
        access_mode: ConnectorAccessMode::ReadOnly,
        revision_policy: ConnectorRevisionPolicy::LatestAtActivation,
        pinned_snapshot_id: None,
        expected_revision: Revision::INITIAL,
    })?;
    assert_eq!(dedup.assignment.assignment_id, "asg-1");

    // AssignDocumentScope
    let scope_asg = store.assign_document_scope(AssignDocumentScopeRequest {
        command: conn_cmd(auth, 28)?,
        assignment_id: "asg-scope-1".to_owned(),
        connector_account_id: "acc-r1".to_owned(),
        scope_descriptor: json!({"container_id": "space-a", "include_children": true}),
        owner_type: ConnectorOwnerType::Mission,
        owner_id: "mission-1".to_owned(),
        access_mode: ConnectorAccessMode::ReadOnly,
        revision_policy: ConnectorRevisionPolicy::LatestAtActivation,
        pinned_snapshot_id: None,
        expected_revision: Revision::INITIAL,
    })?;
    assert_eq!(
        scope_asg.assignment.target_kind,
        ConnectorTargetKind::DocumentScope
    );

    // ListAssignments + RemoveAssignment
    let all_asg = store.list_assignments(ListAssignmentsQuery {
        connector_account_id: Some("acc-r1".to_owned()),
        owner_type: None,
        owner_id: None,
        state: Some(ConnectorAssignmentState::Active),
        target_kind: None,
        limit: Some(20),
        opaque_cursor: None,
    })?;
    assert_eq!(all_asg.items.len(), 2);

    let removed = store.remove_assignment(RemoveAssignmentRequest {
        command: conn_cmd(auth, 29)?,
        assignment_id: "asg-1".to_owned(),
        expected_revision: Revision::new(1),
    })?;
    assert_eq!(removed.assignment.state, ConnectorAssignmentState::Removed);

    // ConfigureWatch : bornes poll_interval_s (30..=86400) + upsert
    assert!(matches!(
        store.configure_watch(ConfigureWatchRequest {
            command: conn_cmd(auth, 30)?,
            watch_id: "watch-bad".to_owned(),
            connector_account_id: "acc-r1".to_owned(),
            scope: json!({"container_id": "space-a"}),
            provider_cursor: None,
            poll_interval_s: 29,
            state: ConnectorWatchState::Active,
            last_poll_at_ms: None,
            last_error_code: None,
            expected_revision: Revision::INITIAL,
        }),
        Err(StoreError::InvalidArgument { .. })
    ));
    let w1 = store.configure_watch(ConfigureWatchRequest {
        command: conn_cmd(auth, 31)?,
        watch_id: "watch-1".to_owned(),
        connector_account_id: "acc-r1".to_owned(),
        scope: json!({"container_id": "space-a"}),
        provider_cursor: Some("cur-1".to_owned()),
        poll_interval_s: 60,
        state: ConnectorWatchState::Active,
        last_poll_at_ms: Some(TimestampMs::new(5010)),
        last_error_code: None,
        expected_revision: Revision::INITIAL,
    })?;
    assert_eq!(w1.watch.revision, Revision::new(1));
    let w2 = store.configure_watch(ConfigureWatchRequest {
        command: conn_cmd(auth, 32)?,
        watch_id: "watch-1".to_owned(),
        connector_account_id: "acc-r1".to_owned(),
        scope: json!({"container_id": "space-a"}),
        provider_cursor: Some("cur-2".to_owned()),
        poll_interval_s: 86_400,
        state: ConnectorWatchState::Paused,
        last_poll_at_ms: Some(TimestampMs::new(5020)),
        last_error_code: None,
        expected_revision: Revision::new(1),
    })?;
    assert_eq!(w2.watch.revision, Revision::new(2));
    assert_eq!(w2.watch.state, ConnectorWatchState::Paused);

    store.shutdown()?;
    Ok(())
}

// ============================================================================
// F009 — Connaissance & Index (9 opérations)
// ============================================================================

struct KnowledgeSeed {
    project_id: ProjectId,
    mission_a: MissionId,
    mission_b: MissionId,
    mission_c: MissionId,
}

fn seed_knowledge_fixtures(
    store: &UnleashStore,
) -> Result<KnowledgeSeed, Box<dyn std::error::Error>> {
    let project_id = ProjectId::from_u128(101);
    let mission_a = MissionId::from_u128(201);
    let mission_b = MissionId::from_u128(202);
    let mission_c = MissionId::from_u128(203);
    let auth = store.daemon_state()?.authority_generation;

    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES('p-u1', 'user', 'uid:1000', 'active', ?1)",
            [now.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms)
             VALUES(?1, 'Projet F009', 1, 'active', 1, ?2)",
            params![project_id.to_string(), now.as_i64()],
        )?;
        for m in [mission_a, mission_b, mission_c] {
            tx.execute(
                "INSERT INTO missions(
                    mission_id, project_id, owner_kind, owner_user_id, completion_policy, state,
                    revision
                 ) VALUES(?1, ?2, 'user', 'p-u1', 'mechanical', 'active', 1)",
                params![m.to_string(), project_id.to_string()],
            )?;
        }
        tx.execute(
            "INSERT INTO discovery_receipts(
                discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms
             ) VALUES('disc-f009-1', ?1, 'reuse', 'sha256:00000000000000000000000000000000000000000000000000000000000000aa', ?2)",
            params![auth.to_string(), now.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO registry_entries(entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
             VALUES('skill', 'project', ?1, 'email-normalizer', 'published', 1)",
            [project_id.to_string()],
        )?;
        tx.execute(
            "INSERT INTO workspaces(
                workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state,
                revision, created_at_ms, updated_at_ms
             ) VALUES('ws-f009-1', ?1, 'directory', NULL, '/srv/proj/src', NULL, 'active', 1, ?2, ?2)",
            params![project_id.to_string(), now.as_i64()],
        )?;
        Ok(())
    })?;

    Ok(KnowledgeSeed {
        project_id,
        mission_a,
        mission_b,
        mission_c,
    })
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario bout-en-bout complet de la surface F009 (discovery_uses, dépendances, index, recherche)"
)]
fn t_f009_discovery_uses_dependencies_rebuild_index_and_search() -> TestResult {
    let (_dir, store) = open_test_store("f009-knowledge")?;
    let auth = store.daemon_state()?.authority_generation;
    let seed = seed_knowledge_fixtures(&store)?;

    // 1. AttachDiscoveryReceipt (append-only + idempotence)
    let attach_req = AttachDiscoveryReceiptRequest {
        command: know_cmd(auth, 1)?,
        use_id: "use-1".to_owned(),
        discovery_receipt_id: "disc-f009-1".to_owned(),
        project_id: seed.project_id,
        use_kind: DiscoveryUseKind::Authorization,
        predecessor_use_id: None,
        action_id: None,
        target_kind: "skill".to_owned(),
        target_id: "email-normalizer".to_owned(),
        target_version: Some("1".to_owned()),
        target_digest: Some("sha256:abc".to_owned()),
        before_cursor: Some(json!({"seq": 0})),
        after_cursor: None,
    };
    let use1 = store.attach_discovery_receipt(attach_req.clone())?;
    assert_eq!(use1.discovery_use.use_id, "use-1");
    assert_eq!(use1.discovery_use.command_receipt_id, use1.receipt_id);

    // Rejeu idempotent exact -> même reçu
    let use1_replay = store.attach_discovery_receipt(attach_req)?;
    assert_eq!(use1_replay.receipt_id, use1.receipt_id);

    // Deuxième commande avec même use_id -> rejetée (append-only)
    assert!(matches!(
        store.attach_discovery_receipt(AttachDiscoveryReceiptRequest {
            command: know_cmd(auth, 2)?,
            use_id: "use-1".to_owned(),
            discovery_receipt_id: "disc-f009-1".to_owned(),
            project_id: seed.project_id,
            use_kind: DiscoveryUseKind::CreationObservation,
            predecessor_use_id: None,
            action_id: None,
            target_kind: "skill".to_owned(),
            target_id: "email-normalizer".to_owned(),
            target_version: None,
            target_digest: None,
            before_cursor: None,
            after_cursor: None,
        }),
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    // 2. RequestDependency : rejet auto-dépendance + rejet cycle transitif + get/list
    let self_err = store
        .request_dependency(RequestDependencyRequest {
            command: know_cmd(auth, 3)?,
            dependency_id: "dep-self".to_owned(),
            project_id: seed.project_id,
            producer_mission_id: seed.mission_a,
            consumer_mission_id: seed.mission_a,
            expected_resource_ref: "artifact:a".to_owned(),
            condition: json!({"kind": "ready"}),
            state: DependencyEdgeState::Pending,
            satisfied_evidence_id: None,
            expected_revision: Revision::INITIAL,
        })
        .err()
        .ok_or("auto-dépendance devait échouer")?;
    assert_eq!(self_err.reason_code(), Some(ReasonCode::DependencyCycle));

    let dep_ab = store.request_dependency(RequestDependencyRequest {
        command: know_cmd(auth, 4)?,
        dependency_id: "dep-ab".to_owned(),
        project_id: seed.project_id,
        producer_mission_id: seed.mission_a,
        consumer_mission_id: seed.mission_b,
        expected_resource_ref: "schema:v1".to_owned(),
        condition: json!({"kind": "published"}),
        state: DependencyEdgeState::Pending,
        satisfied_evidence_id: None,
        expected_revision: Revision::INITIAL,
    })?;
    assert_eq!(dep_ab.dependency.revision, Revision::new(1));

    store.request_dependency(RequestDependencyRequest {
        command: know_cmd(auth, 5)?,
        dependency_id: "dep-bc".to_owned(),
        project_id: seed.project_id,
        producer_mission_id: seed.mission_b,
        consumer_mission_id: seed.mission_c,
        expected_resource_ref: "api:v1".to_owned(),
        condition: json!({"kind": "published"}),
        state: DependencyEdgeState::Pending,
        satisfied_evidence_id: None,
        expected_revision: Revision::INITIAL,
    })?;

    // Cycle transitif C -> A doit être rejeté avec DependencyCycle
    let cycle_err = store
        .request_dependency(RequestDependencyRequest {
            command: know_cmd(auth, 6)?,
            dependency_id: "dep-ca".to_owned(),
            project_id: seed.project_id,
            producer_mission_id: seed.mission_c,
            consumer_mission_id: seed.mission_a,
            expected_resource_ref: "loop:bad".to_owned(),
            condition: json!({"kind": "published"}),
            state: DependencyEdgeState::Pending,
            satisfied_evidence_id: None,
            expected_revision: Revision::INITIAL,
        })
        .err()
        .ok_or("cycle transitif devait échouer")?;
    assert_eq!(cycle_err.reason_code(), Some(ReasonCode::DependencyCycle));

    // GetDependency + ListDependencies
    let got_dep = store.get_dependency("dep-ab")?;
    assert_eq!(got_dep.producer_mission_id, seed.mission_a);
    let listed_deps = store.list_dependencies(ListDependenciesQuery {
        project_id: seed.project_id,
        producer_mission_id: None,
        consumer_mission_id: None,
        state: Some(DependencyEdgeState::Pending),
        limit: Some(10),
        opaque_cursor: None,
    })?;
    assert_eq!(listed_deps.items.len(), 2);

    // 3. SearchKnowledge avant RebuildIndex : Current -> IndexStale ; CurrentOrExplicitlyPartial -> Unavailable
    let stale_err = store
        .search_knowledge(SearchKnowledgeQuery {
            project_id: seed.project_id,
            query: String::new(),
            entity_kinds: vec![],
            required_freshness: RequiredFreshness::Current,
            limit: Some(20),
            opaque_cursor: None,
        })
        .err()
        .ok_or("IndexStale attendu sans génération active")?;
    assert_eq!(stale_err.error_code(), ErrorCode::ResourceBusy);
    assert_eq!(stale_err.reason_code(), Some(ReasonCode::IndexStale));

    let partial_before = store.search_knowledge(SearchKnowledgeQuery {
        project_id: seed.project_id,
        query: String::new(),
        entity_kinds: vec![],
        required_freshness: RequiredFreshness::CurrentOrExplicitlyPartial,
        limit: Some(20),
        opaque_cursor: None,
    })?;
    assert_eq!(
        partial_before.freshness.status,
        KnowledgeFreshnessStatus::Unavailable
    );
    assert_eq!(
        partial_before.coverage_status,
        KnowledgeCoverageStatus::Unavailable
    );

    // 4. RebuildIndex génération 1 puis génération 2 (bascule atomique active -> previous)
    let gen1 = store.rebuild_index(RebuildIndexRequest {
        command: know_cmd(auth, 7)?,
        project_id: seed.project_id,
        snapshot_id: "snap-k1".to_owned(),
        source_kind: SourceSnapshotKind::GitSnapshot,
        source_ref: "refs/heads/main@1111".to_owned(),
        content_digest: "sha256:snap1".to_owned(),
        source_generation: 1,
        consistency: SourceSnapshotConsistency::GitTreeCoherent,
        manifest_object_hash: None,
        policy_revision: Revision::new(1),
        retained_until_ms: None,
        generation_id: "gen-1".to_owned(),
        index_db_relpath: "indexes/proj-1/gen-1.sqlite".to_owned(),
        analyzer_profile: json!({"rust": "1.94.1"}),
        workspace_id: Some("ws-f009-1".to_owned()),
        expected_active_generation_revision: Some(Revision::INITIAL),
    })?;
    assert_eq!(gen1.generation.state, IndexGenerationState::Active);
    assert!(gen1.previous_generation_id.is_none());

    let gen2 = store.rebuild_index(RebuildIndexRequest {
        command: know_cmd(auth, 8)?,
        project_id: seed.project_id,
        snapshot_id: "snap-k2".to_owned(),
        source_kind: SourceSnapshotKind::GitSnapshot,
        source_ref: "refs/heads/main@2222".to_owned(),
        content_digest: "sha256:snap2".to_owned(),
        source_generation: 2,
        consistency: SourceSnapshotConsistency::GitTreeCoherent,
        manifest_object_hash: None,
        policy_revision: Revision::new(1),
        retained_until_ms: None,
        generation_id: "gen-2".to_owned(),
        index_db_relpath: "indexes/proj-1/gen-2.sqlite".to_owned(),
        analyzer_profile: json!({"rust": "1.94.1"}),
        workspace_id: Some("ws-f009-1".to_owned()),
        expected_active_generation_revision: Some(Revision::new(1)),
    })?;
    assert_eq!(gen2.generation.state, IndexGenerationState::Active);
    assert_eq!(gen2.previous_generation_id.as_deref(), Some("gen-1"));

    // Vérifier en SQLite que gen-1 est bien passé en `previous`
    let gen1_state: String = store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT state FROM index_generations WHERE generation_id = 'gen-1'",
            [],
            |row| row.get(0),
        )?)
    })?;
    assert_eq!(gen1_state, "previous");

    // 5. GetSnapshot, GetWorkspace, ListWorkspaces
    let snap2 = store.get_snapshot("snap-k2")?;
    assert_eq!(snap2.generation, 2);
    let ws = store.get_workspace("ws-f009-1")?;
    assert_eq!(ws.active_snapshot_id.as_deref(), Some("snap-k2"));
    assert_eq!(ws.kind, WorkspaceKind::Directory);
    assert_eq!(ws.state, WorkspaceState::Active);

    let ws_page = store.list_workspaces(ListWorkspacesQuery {
        project_id: seed.project_id,
        kind: Some(WorkspaceKind::Directory),
        state: Some(WorkspaceState::Active),
        limit: Some(10),
        opaque_cursor: None,
    })?;
    assert_eq!(ws_page.items.len(), 1);

    // 6. SearchKnowledge à jour (retourne snapshots, workspaces, discovery_receipts, registry_entries)
    let search_ok = store.search_knowledge(SearchKnowledgeQuery {
        project_id: seed.project_id,
        query: String::new(),
        entity_kinds: vec![],
        required_freshness: RequiredFreshness::Current,
        limit: Some(50),
        opaque_cursor: None,
    })?;
    assert_eq!(
        search_ok.freshness.status,
        KnowledgeFreshnessStatus::Current
    );
    assert_eq!(
        search_ok.freshness.active_generation_id.as_deref(),
        Some("gen-2")
    );
    assert_eq!(search_ok.coverage_status, KnowledgeCoverageStatus::Complete);
    assert!(
        search_ok
            .items
            .iter()
            .any(|i| i.entity_kind == KnowledgeEntityKind::SourceSnapshot
                && i.entity_id == "snap-k2")
    );
    assert!(
        search_ok
            .items
            .iter()
            .any(|i| i.entity_kind == KnowledgeEntityKind::Workspace && i.entity_id == "ws-f009-1")
    );
    assert!(
        search_ok
            .items
            .iter()
            .any(|i| i.entity_kind == KnowledgeEntityKind::DiscoveryReceipt
                && i.entity_id == "disc-f009-1")
    );
    assert!(
        search_ok
            .items
            .iter()
            .any(|i| i.entity_kind == KnowledgeEntityKind::RegistryEntry
                && i.reference == "email-normalizer")
    );

    store.shutdown()?;
    Ok(())
}

// ============================================================================
// F010 — Publication Git & Worktrees (4 opérations)
// ============================================================================

struct GitSeed {
    project_id: ProjectId,
    candidate_id: unleash_store::IntegrationCandidateId,
    worktree_id: WorktreeId,
    action_ok: ActionId,
    action_unknown: ActionId,
    lease_id: LeaseId,
    evidence_id: EvidenceId,
    old_oid: GitObjectId,
    new_oid: GitObjectId,
}

#[expect(
    clippy::too_many_lines,
    reason = "Initialisation complète des fixtures SQLite F010 pour les tests d'intégration"
)]
fn seed_git_fixtures(store: &UnleashStore) -> Result<GitSeed, Box<dyn std::error::Error>> {
    let auth = store.daemon_state()?.authority_generation;
    let project_id = ProjectId::from_u128(301);
    let candidate_id = unleash_store::IntegrationCandidateId::from_uuid(Uuid::from_u128(302));
    let worktree_id = WorktreeId::from_u128(303);
    let action_ok = ActionId::from_u128(304);
    let action_unknown = ActionId::from_u128(305);
    let lease_id = LeaseId::from_u128(306);
    let evidence_id = EvidenceId::from_u128(307);
    let old_oid = GitObjectId::parse(
        GitObjectFormat::Sha1,
        "1111111111111111111111111111111111111111",
    )?;
    let source_oid = GitObjectId::parse(
        GitObjectFormat::Sha1,
        "2222222222222222222222222222222222222222",
    )?;
    let new_oid = GitObjectId::parse(
        GitObjectFormat::Sha1,
        "3333333333333333333333333333333333333333",
    )?;
    let profile_digest = Sha256Digest::from_bytes(b"git-profile-2.43");
    let obj_hash = Sha256Digest::from_bytes(b"git-reconcile-evidence");

    let old_json = serde_json::to_string(&old_oid)?;
    let src_json = serde_json::to_string(&source_oid)?;
    let new_json = serde_json::to_string(&new_oid)?;

    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES('p-git', 'service', 'svc:git', 'active', ?1)",
            [now.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms)
             VALUES(?1, 'Projet F010', 1, 'active', 1, ?2)",
            params![project_id.to_string(), now.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO integration_candidates(
                candidate_id, project_id, project_revision, revision, repo_id, repository_root_path,
                target_ref, git_profile_digest, old_oid_json, source_oid_json, new_oid_json
             ) VALUES(?1, ?2, 1, 2, 'repo-1', '/tmp/repo-1', 'refs/heads/integration', ?3, ?4, ?5, ?6)",
            params![
                candidate_id.to_string(),
                project_id.to_string(),
                profile_digest.as_prefixed_str(),
                old_json,
                src_json,
                new_json,
            ],
        )?;
        tx.execute(
            "INSERT INTO resource_fences(authority_generation, resource_kind, resource_key, last_fence)
             VALUES(?1, 'git_target', 'repo-1:refs/heads/integration', 7)",
            [auth.to_string()],
        )?;
        tx.execute(
            "INSERT INTO resource_leases(
                lease_id, authority_generation, resource_kind, resource_key, owner_type, owner_id,
                daemon_epoch, fence, boot_identity, ttl_ms, last_heartbeat_seq, expires_at_ms, state
             ) VALUES(?1, ?2, 'git_target', 'repo-1:refs/heads/integration', 'action', ?3,
                      1, 7, 'boot-1', 30000, 0, ?4, 'held')",
            params![
                lease_id.to_string(),
                auth.to_string(),
                action_ok.to_string(),
                now.as_i64() + 30_000,
            ],
        )?;
        tx.execute(
            "INSERT INTO actions(
                action_id, origin_kind, control_principal_id, action_type, payload_hash,
                policy_revision, resource_lease_id, authority_generation, daemon_epoch, fence,
                state, reconcile_strategy, revision, created_at_ms
             ) VALUES(?1, 'control_plane', 'p-git', 'git.publish', 'sha256:act-ok', 1, ?2, ?3, 1, 7,
                      'observed_success', 'observe_then_decide', 1, ?4)",
            params![
                action_ok.to_string(),
                lease_id.to_string(),
                auth.to_string(),
                now.as_i64(),
            ],
        )?;
        tx.execute(
            "INSERT INTO actions(
                action_id, origin_kind, control_principal_id, action_type, payload_hash,
                policy_revision, resource_lease_id, authority_generation, daemon_epoch, fence,
                state, reconcile_strategy, revision, created_at_ms
             ) VALUES(?1, 'control_plane', 'p-git', 'git.publish', 'sha256:act-unk', 1, ?2, ?3, 1, 7,
                      'outcome_unknown', 'observe_then_decide', 1, ?4)",
            params![
                action_unknown.to_string(),
                lease_id.to_string(),
                auth.to_string(),
                now.as_i64(),
            ],
        )?;
        tx.execute(
            "INSERT INTO object_records(
                object_hash, object_generation, relative_path, byte_length, media_type, state,
                created_at_ms
             ) VALUES(?1, 1, 'objects/ev-git', 64, 'application/json', 'live', ?2)",
            params![obj_hash.as_prefixed_str(), now.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO evidence(
                evidence_id, kind, action_id, run_id, snapshot_ref, object_hash, producer_id,
                observed_at_ms, schema_version, availability
             ) VALUES(?1, 'observation', ?2, NULL, 'snap-git-2', ?3, 'p-git', ?4, 1, 'available')",
            params![
                evidence_id.to_string(),
                action_unknown.to_string(),
                obj_hash.as_prefixed_str(),
                now.as_i64(),
            ],
        )?;
        tx.execute(
            "INSERT INTO source_snapshots(
                snapshot_id, project_id, source_kind, source_ref, content_digest, generation,
                consistency, policy_revision, revision, observed_at_ms, state
             ) VALUES
                ('snap-git-1', ?1, 'git_snapshot', 'refs/heads/integration@1111', 'sha256:base', 1, 'git_tree_coherent', 1, 1, ?2, 'live'),
                ('snap-git-2', ?1, 'git_snapshot', 'refs/heads/integration@3333', 'sha256:head', 2, 'git_tree_coherent', 1, 1, ?3, 'live')",
            params![project_id.to_string(), now.as_i64(), now.as_i64() + 1],
        )?;
        tx.execute(
            "INSERT INTO worktrees(worktree_id, project_id, repo_id, canonical_path, state, revision, created_at_ms)
             VALUES(?1, ?2, 'repo-1', '/var/unleash/worktrees/repo-1/wt-1', 'active', 1, ?3)",
            params![worktree_id.to_string(), project_id.to_string(), now.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO workspaces(
                workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state,
                revision, created_at_ms, updated_at_ms
             ) VALUES('ws-git-1', ?1, 'git_worktree', ?2, '/var/unleash/worktrees/repo-1/wt-1', 'snap-git-2', 'active', 1, ?3, ?3)",
            params![project_id.to_string(), worktree_id.to_string(), now.as_i64()],
        )?;
        Ok(())
    })?;

    Ok(GitSeed {
        project_id,
        candidate_id,
        worktree_id,
        action_ok,
        action_unknown,
        lease_id,
        evidence_id,
        old_oid,
        new_oid,
    })
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario bout-en-bout complet F010 (publication, garde outcome_unknown, diff, retrait worktree)"
)]
fn t_f010_publish_outcome_unknown_guard_workspace_diff_and_retire_worktree() -> TestResult {
    let (_dir, store) = open_test_store("f010-git")?;
    let auth = store.daemon_state()?.authority_generation;
    let seed = seed_git_fixtures(&store)?;

    // 1. StaleFence si lease_epoch obsolète
    assert!(matches!(
        store.publish_integration(PublishIntegrationRequest {
            command: git_cmd(auth, 1)?,
            publication_id: "pub-stale".to_owned(),
            project_id: seed.project_id,
            candidate_id: seed.candidate_id,
            expected_candidate_revision: Revision::new(2),
            repo_id: "repo-1".to_owned(),
            target_ref: "refs/heads/integration".to_owned(),
            action_id: seed.action_ok,
            lease_id: seed.lease_id,
            lease_epoch: 6,
            scope_id: "scope-int".to_owned(),
            state: IntegrationPublicationState::Intended,
            reconciliation_status: None,
            observed_old_oid: None,
            observed_new_oid: None,
            evidence_id: None,
            expected_revision: Revision::INITIAL,
        }),
        Err(StoreError::StaleFence { .. })
    ));

    // 2. INTERDIT : promouvoir une action outcome_unknown en published
    let promo_err = store
        .publish_integration(PublishIntegrationRequest {
            command: git_cmd(auth, 2)?,
            publication_id: "pub-unk".to_owned(),
            project_id: seed.project_id,
            candidate_id: seed.candidate_id,
            expected_candidate_revision: Revision::new(2),
            repo_id: "repo-1".to_owned(),
            target_ref: "refs/heads/integration".to_owned(),
            action_id: seed.action_unknown,
            lease_id: seed.lease_id,
            lease_epoch: 7,
            scope_id: "scope-int".to_owned(),
            state: IntegrationPublicationState::Published,
            reconciliation_status: Some(GitReconciliationStatus::OutcomeUnknown),
            observed_old_oid: None,
            observed_new_oid: None,
            evidence_id: None,
            expected_revision: Revision::INITIAL,
        })
        .err()
        .ok_or("promotion outcome_unknown -> published devait être refusée")?;
    assert_eq!(promo_err.error_code(), ErrorCode::OutcomeUnknown);

    // Enregistrer l'état outcome_unknown est autorisé, puis réconciliation explicite avec preuve
    let unk_pub = store.publish_integration(PublishIntegrationRequest {
        command: git_cmd(auth, 3)?,
        publication_id: "pub-unk".to_owned(),
        project_id: seed.project_id,
        candidate_id: seed.candidate_id,
        expected_candidate_revision: Revision::new(2),
        repo_id: "repo-1".to_owned(),
        target_ref: "refs/heads/integration".to_owned(),
        action_id: seed.action_unknown,
        lease_id: seed.lease_id,
        lease_epoch: 7,
        scope_id: "scope-int".to_owned(),
        state: IntegrationPublicationState::OutcomeUnknown,
        reconciliation_status: Some(GitReconciliationStatus::OutcomeUnknown),
        observed_old_oid: Some(seed.old_oid.clone()),
        observed_new_oid: None,
        evidence_id: None,
        expected_revision: Revision::INITIAL,
    })?;
    assert_eq!(
        unk_pub.publication.state,
        IntegrationPublicationState::OutcomeUnknown
    );

    // Impossible de passer directement de outcome_unknown à published
    assert!(matches!(
        store.publish_integration(PublishIntegrationRequest {
            command: git_cmd(auth, 4)?,
            publication_id: "pub-unk".to_owned(),
            project_id: seed.project_id,
            candidate_id: seed.candidate_id,
            expected_candidate_revision: Revision::new(2),
            repo_id: "repo-1".to_owned(),
            target_ref: "refs/heads/integration".to_owned(),
            action_id: seed.action_unknown,
            lease_id: seed.lease_id,
            lease_epoch: 7,
            scope_id: "scope-int".to_owned(),
            state: IntegrationPublicationState::Published,
            reconciliation_status: Some(GitReconciliationStatus::EffectObserved),
            observed_old_oid: Some(seed.old_oid.clone()),
            observed_new_oid: Some(seed.new_oid.clone()),
            evidence_id: Some(seed.evidence_id),
            expected_revision: Revision::new(1),
        }),
        Err(StoreError::ActionOutcomeUnknown { .. })
    ));

    // Réconciliation explicite avec preuve durable -> Reconciled
    let reconciled = store.publish_integration(PublishIntegrationRequest {
        command: git_cmd(auth, 5)?,
        publication_id: "pub-unk".to_owned(),
        project_id: seed.project_id,
        candidate_id: seed.candidate_id,
        expected_candidate_revision: Revision::new(2),
        repo_id: "repo-1".to_owned(),
        target_ref: "refs/heads/integration".to_owned(),
        action_id: seed.action_unknown,
        lease_id: seed.lease_id,
        lease_epoch: 7,
        scope_id: "scope-int".to_owned(),
        state: IntegrationPublicationState::Reconciled,
        reconciliation_status: Some(GitReconciliationStatus::EffectObserved),
        observed_old_oid: Some(seed.old_oid.clone()),
        observed_new_oid: Some(seed.new_oid.clone()),
        evidence_id: Some(seed.evidence_id),
        expected_revision: Revision::new(1),
    })?;
    assert_eq!(
        reconciled.publication.state,
        IntegrationPublicationState::Reconciled
    );
    assert_eq!(reconciled.publication.revision, Revision::new(2));

    // 3. GetWorktree + GetWorkspaceDiff
    let wt_proj = store.get_worktree(seed.project_id, seed.worktree_id)?;
    assert_eq!(wt_proj.worktree.state, "active");
    assert_eq!(wt_proj.linked_workspace_ids, vec!["ws-git-1".to_owned()]);
    assert_eq!(wt_proj.active_process_count, 0);

    let diff = store.get_workspace_diff(GetWorkspaceDiffQuery {
        project_id: seed.project_id,
        workspace_id: Some("ws-git-1".to_owned()),
        worktree_id: None,
        candidate_id: None,
        base_snapshot_id: Some("snap-git-1".to_owned()),
    })?;
    assert!(diff.has_diff_reference);
    assert_eq!(
        diff.base_snapshot.as_ref().map(|s| s.snapshot_id.as_str()),
        Some("snap-git-1")
    );
    assert_eq!(
        diff.active_snapshot
            .as_ref()
            .map(|s| s.snapshot_id.as_str()),
        Some("snap-git-2")
    );
    let cand_diff = diff.candidate_diff.ok_or("candidate_diff attendu")?;
    assert_eq!(cand_diff.publication_id.as_deref(), Some("pub-unk"));
    assert_eq!(
        cand_diff.publication_state,
        Some(IntegrationPublicationState::Reconciled)
    );
    assert_eq!(
        cand_diff.reconciliation_status,
        Some(GitReconciliationStatus::EffectObserved)
    );

    // 4. RetireWorktree : refus si dirty ; refus si processus actif ; puis succès + idempotence
    let dirty_err = store
        .retire_worktree(RetireWorktreeRequest {
            command: git_cmd(auth, 6)?,
            project_id: seed.project_id,
            worktree_id: seed.worktree_id,
            expected_revision: Revision::new(1),
            reason: "fin de mission".to_owned(),
            retention_policy: "standard_q12".to_owned(),
            is_dirty: true,
        })
        .err()
        .ok_or("DIRTY_WORKTREE attendu")?;
    assert_eq!(dirty_err.error_code(), ErrorCode::ResourceBusy);
    assert_eq!(dirty_err.reason_code(), Some(ReasonCode::DirtyWorktree));

    // Insérer un processus actif puis vérifier ACTIVE_PROCESS
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO processes(
                process_id, action_id, process_run_uuid, authority_generation, identity_backend,
                owner_uid, cwd_ref, worktree_id, state, last_observed_at_ms
             ) VALUES('proc-1', ?1, 'run-uuid-1', ?2, 'linux_procfs', 1000, '/tmp', ?3, 'live', ?4)",
            params![
                seed.action_ok.to_string(),
                auth.to_string(),
                seed.worktree_id.to_string(),
                now.as_i64(),
            ],
        )?;
        Ok(())
    })?;
    let proc_err = store
        .retire_worktree(RetireWorktreeRequest {
            command: git_cmd(auth, 7)?,
            project_id: seed.project_id,
            worktree_id: seed.worktree_id,
            expected_revision: Revision::new(1),
            reason: "fin de mission".to_owned(),
            retention_policy: "standard_q12".to_owned(),
            is_dirty: false,
        })
        .err()
        .ok_or("ACTIVE_PROCESS attendu")?;
    assert_eq!(proc_err.error_code(), ErrorCode::ResourceBusy);
    assert_eq!(proc_err.reason_code(), Some(ReasonCode::ActiveProcess));

    // Terminer le processus puis retirer le worktree
    store.execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
        tx.execute(
            "UPDATE processes SET state = 'exited' WHERE process_id = 'proc-1'",
            [],
        )?;
        Ok(())
    })?;

    let retire_req = RetireWorktreeRequest {
        command: git_cmd(auth, 8)?,
        project_id: seed.project_id,
        worktree_id: seed.worktree_id,
        expected_revision: Revision::new(1),
        reason: "fin de mission".to_owned(),
        retention_policy: "standard_q12".to_owned(),
        is_dirty: false,
    };
    let retired = store.retire_worktree(retire_req.clone())?;
    assert_eq!(retired.worktree.state, "retired");
    assert_eq!(retired.worktree.revision, Revision::new(2));
    assert_eq!(retired.retired_workspace_ids, vec!["ws-git-1".to_owned()]);

    // Rejeu idempotent exact -> même reçu
    let retired_replay = store.retire_worktree(retire_req)?;
    assert_eq!(retired_replay.receipt_id, retired.receipt_id);

    // Workspace rattaché également passé en `retired`
    let ws_after = store.get_workspace("ws-git-1")?;
    assert_eq!(ws_after.state, WorkspaceState::Retired);

    store.shutdown()?;
    Ok(())
}

#[test]
fn t_v1_store_2c_dtos_deny_unknown_fields() {
    let bad_conn = serde_json::from_str::<BrowseResourcesQuery>(
        r#"{"connector_account_id":"acc-1","unexpected_field":true}"#,
    );
    assert!(bad_conn.is_err());

    let bad_know = serde_json::from_str::<SearchKnowledgeQuery>(
        r#"{"project_id":"00000000-0000-0000-0000-000000000001","query":"","entity_kinds":[],"required_freshness":"current","extra":1}"#,
    );
    assert!(bad_know.is_err());

    let bad_git = serde_json::from_str::<GetWorkspaceDiffQuery>(
        r#"{"project_id":"00000000-0000-0000-0000-000000000001","workspace_id":"ws-1","unknown":42}"#,
    );
    assert!(bad_git.is_err());
}
