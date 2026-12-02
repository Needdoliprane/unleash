// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration Wave 2C (`unleash-store`) :
//! - Connecteurs documentaires F013 (`connectors.rs`, 17 opérations + finalisation) ;
//! - Moteur de connaissances et d'indexation F009 (`knowledge_index.rs`, 9 opérations) ;
//! - Publication Git et cycle de vie des worktrees F010 (`integration_publication.rs`, 4 opérations).

use rusqlite::params;
use serde_json::json;
use unleash_domain::{
    ActionId, ActorId, AuthorityGeneration, CommandId, EvidenceId, LeaseId, MissionId, ProjectId,
    ReceiptId, RequestId, Revision, Sha256Digest, TimestampMs, WorktreeId,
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
    SearchResourcesQuery, TestConnectorAccountAttributedRequest,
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
use unleash_store::{
    ReceiptInspectionOutcome, StoreConfig, StoreError, UnleashStore, WriteCriticality,
};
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

fn assert_receipt_inspectable(
    store: &UnleashStore,
    actor_id: &ActorId,
    command_id: CommandId,
    expected_receipt_id: ReceiptId,
) -> TestResult {
    let inspected = store.inspect_command_receipt(actor_id, command_id)?;
    match inspected {
        ReceiptInspectionOutcome::Full(full) => {
            assert_eq!(full.receipt.receipt_id, expected_receipt_id);
            assert_eq!(full.receipt.command_id, command_id);
            Ok(())
        }
        ReceiptInspectionOutcome::Tombstone { .. } => {
            Err("attendu ReceiptInspectionOutcome::Full".into())
        }
    }
}

fn assert_event_logged(
    store: &UnleashStore,
    aggregate_type: &str,
    event_type: &str,
    receipt_id: ReceiptId,
    command_id: CommandId,
) -> TestResult {
    let count: i64 = store.read_snapshot({
        let agg = aggregate_type.to_owned();
        let ev = event_type.to_owned();
        move |conn, _| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM events
                  WHERE aggregate_type = ?1
                    AND event_type = ?2
                    AND causation_receipt_id = ?3
                    AND command_id = ?4",
                params![agg, ev, receipt_id.to_string(), command_id.to_string()],
                |row| row.get(0),
            )?)
        }
    })?;
    assert_eq!(
        count, 1,
        "événement attendu absent : {aggregate_type}/{event_type}"
    );
    Ok(())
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

fn seed_active_notion_account(
    store: &UnleashStore,
    auth: AuthorityGeneration,
    account_id: &str,
    secret_ref_id: &str,
    seq_base: u128,
) -> TestResult {
    let far_future = TimestampMs::new(i64::MAX / 2);
    let conn_id = format!("conn-{account_id}");
    store.connect_account(ConnectAccountRequest {
        command: conn_cmd(auth, seq_base)?,
        connection_id: conn_id.clone(),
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
        command: conn_cmd(auth, seq_base + 1)?,
        connection_id: conn_id,
        connector_account_id: account_id.to_owned(),
        expected_connection_revision: Revision::new(1),
        expected_account_revision: None,
        principal_binding: ProviderPrincipalBinding {
            principal_issuer: "https://api.notion.com".to_owned(),
            principal_subject_type: PrincipalSubjectType::Integration,
            principal_subject_id: format!("bot-{account_id}"),
            tenant_or_workspace_id: Some("ws-notion-1".to_owned()),
        },
        secret_ref_id: Some(secret_ref_id.to_owned()),
        consented_scopes: vec!["read_content".to_owned()],
    })?;
    Ok(())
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
    // Secret révoqué pour vérifier le rejet (M2)
    store.execute_in_writer_tx(WriteCriticality::Normal, |tx, now| {
        tx.execute(
            "INSERT INTO secret_references(
                secret_ref_id, opaque_secret_ref, namespace, purpose, secret_kind, target_kind,
                target_id, backend_kind, status, created_at_ms, updated_at_ms
             ) VALUES('sec-revoked', 'secret://vault/rev', 'connectors', 'oauth_refresh', 'token',
                      'connector_account', 'acc-1', 'keychain', 'revoked_local', ?1, ?1)",
            [now.as_i64()],
        )?;
        Ok(())
    })?;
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

    // 2. ConnectAccount + idempotence (même request_id ET nouveau request_id -> B1/E1) + inspect_command_receipt (S1)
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
    assert_receipt_inspectable(
        &store,
        &connect_req.command.actor_id,
        connect_req.command.command_id,
        created.receipt_id,
    )?;
    assert_event_logged(
        &store,
        "connector_connection",
        "ConnectorAccountConnectionUpdated",
        created.receipt_id,
        connect_req.command.command_id,
    )?;

    // Rejeu idempotent avec un NOUVEAU request_id -> même reçu (B1/E1)
    let mut replay_new_req_id = connect_req.clone();
    replay_new_req_id.command.request_id = RequestId::from_u128(999_001);
    let replayed = store.connect_account(replay_new_req_id)?;
    assert_eq!(replayed.receipt_id, created.receipt_id);
    assert_eq!(replayed.connection, created.connection);

    // Même command_id avec payload différent -> IdempotencyConflict
    let mut conflicting = connect_req.clone();
    conflicting.requested_scopes = vec!["drive.metadata.readonly".to_owned()];
    assert!(matches!(
        store.connect_account(conflicting),
        Err(StoreError::IdempotencyConflict { .. })
    ));

    // Branche UPDATE de ConnectAccount : interdit la mutation de provider_kind/client_profile/profile_ref (B3)
    let mut bad_mut = connect_req.clone();
    bad_mut.command = conn_cmd(auth, 100)?;
    bad_mut.expected_revision = Revision::new(1);
    bad_mut.provider_kind = ConnectorProviderKind::Notion;
    assert!(matches!(
        store.connect_account(bad_mut),
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    // Branche UPDATE valide avec autre acteur : conserve created_by_actor (M1)
    let mut upd_req = connect_req;
    upd_req.command = ConnectorCommandContext {
        actor_id: ActorId::new("uid:2000")?,
        command_id: CommandId::from_u128(1101),
        request_id: RequestId::from_u128(2101),
        authority_generation: auth,
    };
    upd_req.expected_revision = Revision::new(1);
    upd_req.consent_url =
        Some("https://accounts.google.com/o/oauth2/v2/auth?prompt=consent".to_owned());
    let updated_conn = store.connect_account(upd_req)?;
    assert_eq!(updated_conn.connection.revision, Revision::new(2));
    assert_eq!(updated_conn.connection.created_by_actor, "uid:1000");

    // GetAccountConnection
    let fetched_conn = store.get_account_connection("conn-1")?;
    assert_eq!(fetched_conn.connection_id, "conn-1");
    assert_eq!(fetched_conn.created_by_actor, "uid:1000");

    // 3. CompleteAccountConnection rejette un secret_ref non actif (M2)
    assert!(matches!(
        store.complete_account_connection(CompleteAccountConnectionRequest {
            command: conn_cmd(auth, 102)?,
            connection_id: "conn-1".to_owned(),
            connector_account_id: "acc-1".to_owned(),
            expected_connection_revision: Revision::new(2),
            expected_account_revision: Some(Revision::INITIAL),
            principal_binding: sample_binding("google-sub-alice"),
            secret_ref_id: Some("sec-revoked".to_owned()),
            consented_scopes: vec!["drive.readonly".to_owned()],
        }),
        Err(StoreError::CapabilityDenied {
            reason: ReasonCode::SecretAccessDenied,
            ..
        })
    ));

    // CompleteAccountConnection valide -> crée connector_accounts lié à sec-conn-1
    let completed_cmd = conn_cmd(auth, 3)?;
    let completed = store.complete_account_connection(CompleteAccountConnectionRequest {
        command: completed_cmd.clone(),
        connection_id: "conn-1".to_owned(),
        connector_account_id: "acc-1".to_owned(),
        expected_connection_revision: Revision::new(2),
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
    assert_event_logged(
        &store,
        "connector_account",
        "ConnectorAccountConnected",
        completed.receipt_id,
        completed_cmd.command_id,
    )?;

    // 4. Réauthentification avec identité différente (sub OU tenant_or_workspace_id None vs Some) -> AccountIdentityMismatch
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

    let mut tenant_mismatch = sample_binding("google-sub-alice");
    tenant_mismatch.tenant_or_workspace_id = None;
    let tenant_err = store
        .complete_account_connection(CompleteAccountConnectionRequest {
            command: conn_cmd(auth, 105)?,
            connection_id: "conn-reauth".to_owned(),
            connector_account_id: "acc-1".to_owned(),
            expected_connection_revision: reauth_conn.connection.revision,
            expected_account_revision: Some(Revision::new(1)),
            principal_binding: tenant_mismatch,
            secret_ref_id: Some("sec-conn-1".to_owned()),
            consented_scopes: vec!["drive.readonly".to_owned()],
        })
        .err()
        .ok_or("attendu AccountIdentityMismatch sur tenant None vs Some")?;
    assert_eq!(
        tenant_err.reason_code(),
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
    let tested =
        store.test_connector_account_attributed(TestConnectorAccountAttributedRequest {
            command: conn_cmd(auth, 7)?,
            connector_account_id: "acc-1".to_owned(),
            expected_revision: Revision::new(1),
            outcome: ConnectorAccountTestOutcome::AuthRequired,
            verification: None,
            auth_mode: None,
            detail: Some("token expired".to_owned()),
        })?;
    assert_eq!(tested.account.state, ConnectorAccountState::AuthRequired);
    assert_eq!(tested.account.revision, Revision::new(2));

    // Révision obsolète -> RevisionConflict
    assert!(matches!(
        store.test_connector_account_attributed(TestConnectorAccountAttributedRequest {
            command: conn_cmd(auth, 8)?,
            connector_account_id: "acc-1".to_owned(),
            expected_revision: Revision::new(1),
            outcome: ConnectorAccountTestOutcome::Active,
            verification: None,
            auth_mode: None,
            detail: None,
        }),
        Err(StoreError::RevisionConflict { .. })
    ));

    // Promotion Active sans preuve distante attribuée -> ContractRejected
    assert!(matches!(
        store.test_connector_account_attributed(TestConnectorAccountAttributedRequest {
            command: conn_cmd(auth, 10)?,
            connector_account_id: "acc-1".to_owned(),
            expected_revision: Revision::new(2),
            outcome: ConnectorAccountTestOutcome::Active,
            verification: None,
            auth_mode: None,
            detail: None,
        }),
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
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
    seed_active_notion_account(&store, auth, "acc-r1", "sec-r1", 20)?;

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
        byte_count: 2048,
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

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Tests adversariaux F013 couvrant E2, E3, M3, M4 et S3"
)]
fn t_f013_adversarial_revocation_isolation_and_strict_guards() -> TestResult {
    let (_dir, store) = open_test_store("f013-adversarial")?;
    let auth = store.daemon_state()?.authority_generation;
    let hash_v1 = Sha256Digest::from_bytes(b"doc-adv-v1");
    seed_secret_and_object(&store, "sec-adv-1", hash_v1)?;
    seed_active_notion_account(&store, auth, "acc-adv", "sec-adv-1", 40)?;

    // S3 : byte_count incohérent avec object_records.byte_length (2048) -> refusé
    assert!(matches!(
        store.refresh_resource(RefreshResourceRequest {
            command: conn_cmd(auth, 42)?,
            resource_id: "res-bad-bytes".to_owned(),
            connector_account_id: "acc-adv".to_owned(),
            provider_kind: ConnectorProviderKind::Notion,
            resource_kind: "page".to_owned(),
            provider_object_id: "p-bad".to_owned(),
            container_id: Some("space-1".to_owned()),
            title: "Bad Bytes".to_owned(),
            mime_type: None,
            parent_refs: vec![],
            display_url: None,
            revision_hint: None,
            capabilities: vec!["read".to_owned()],
            access_state: ConnectorResourceAccessState::Accessible,
            permissions_observed_at_ms: TimestampMs::new(1000),
            snapshot_id: "snap-bad-bytes".to_owned(),
            revision_ref: "r1".to_owned(),
            content_hash: hash_v1,
            extraction_version: "v1".to_owned(),
            capture_consistency: CaptureConsistency::ImmutableVersionCoherent,
            byte_count: 999,
            evidence_ref: None,
        }),
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    // Créer 3 ressources : accessible, unverified, et une qui sera ensuite révoquée
    store.refresh_resource(RefreshResourceRequest {
        command: conn_cmd(auth, 43)?,
        resource_id: "res-ok".to_owned(),
        connector_account_id: "acc-adv".to_owned(),
        provider_kind: ConnectorProviderKind::Notion,
        resource_kind: "page".to_owned(),
        provider_object_id: "p-ok".to_owned(),
        container_id: Some("space-1".to_owned()),
        title: "Accessible Doc".to_owned(),
        mime_type: Some("text/markdown".to_owned()),
        parent_refs: vec![],
        display_url: None,
        revision_hint: None,
        capabilities: vec!["read".to_owned()],
        access_state: ConnectorResourceAccessState::Accessible,
        permissions_observed_at_ms: TimestampMs::new(1001),
        snapshot_id: "snap-ok".to_owned(),
        revision_ref: "r1".to_owned(),
        content_hash: hash_v1,
        extraction_version: "v1".to_owned(),
        capture_consistency: CaptureConsistency::ImmutableVersionCoherent,
        byte_count: 2048,
        evidence_ref: None,
    })?;
    store.refresh_resource(RefreshResourceRequest {
        command: conn_cmd(auth, 44)?,
        resource_id: "res-unv".to_owned(),
        connector_account_id: "acc-adv".to_owned(),
        provider_kind: ConnectorProviderKind::Notion,
        resource_kind: "page".to_owned(),
        provider_object_id: "p-unv".to_owned(),
        container_id: Some("space-1".to_owned()),
        title: "Unverified Confidential".to_owned(),
        mime_type: Some("text/markdown".to_owned()),
        parent_refs: vec![],
        display_url: None,
        revision_hint: None,
        capabilities: vec!["read".to_owned()],
        access_state: ConnectorResourceAccessState::Unverified,
        permissions_observed_at_ms: TimestampMs::new(1002),
        snapshot_id: "snap-unv".to_owned(),
        revision_ref: "r1".to_owned(),
        content_hash: hash_v1,
        extraction_version: "v1".to_owned(),
        capture_consistency: CaptureConsistency::Unverified,
        byte_count: 2048,
        evidence_ref: None,
    })?;

    // M4 : mutation de (provider_object_id, container_id) sur un resource_id existant refusée
    assert!(matches!(
        store.refresh_resource(RefreshResourceRequest {
            command: conn_cmd(auth, 45)?,
            resource_id: "res-ok".to_owned(),
            connector_account_id: "acc-adv".to_owned(),
            provider_kind: ConnectorProviderKind::Notion,
            resource_kind: "page".to_owned(),
            provider_object_id: "p-mutated".to_owned(),
            container_id: Some("space-1".to_owned()),
            title: "Accessible Doc".to_owned(),
            mime_type: None,
            parent_refs: vec![],
            display_url: None,
            revision_hint: None,
            capabilities: vec!["read".to_owned()],
            access_state: ConnectorResourceAccessState::Accessible,
            permissions_observed_at_ms: TimestampMs::new(1003),
            snapshot_id: "snap-ok-mut".to_owned(),
            revision_ref: "r2".to_owned(),
            content_hash: hash_v1,
            extraction_version: "v1".to_owned(),
            capture_consistency: CaptureConsistency::ImmutableVersionCoherent,
            byte_count: 2048,
            evidence_ref: None,
        }),
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    // E2 : unverified exclu de browse/search et rejeté par get/preview/assign
    let browsed = store.browse_resources(BrowseResourcesQuery {
        connector_account_id: "acc-adv".to_owned(),
        container_id: None,
        parent_ref: None,
        limit: Some(10),
        opaque_cursor: None,
    })?;
    assert_eq!(browsed.items.len(), 1);
    assert_eq!(
        browsed.items.first().map(|r| r.resource_id.as_str()),
        Some("res-ok")
    );
    let searched = store.search_resources(SearchResourcesQuery {
        connector_account_id: Some("acc-adv".to_owned()),
        provider_kind: None,
        resource_kind: None,
        query: "unverified confidential".to_owned(),
        limit: Some(10),
        opaque_cursor: None,
    })?;
    assert!(searched.items.is_empty());
    let get_unv = store
        .get_resource("res-unv")
        .err()
        .ok_or("res-unv devait être refusée")?;
    assert_eq!(
        get_unv.reason_code(),
        Some(ReasonCode::ConnectorAccessUnverified)
    );
    let prev_unv = store
        .preview_resource(PreviewResourceQuery {
            resource_id: "res-unv".to_owned(),
            snapshot_id: None,
        })
        .err()
        .ok_or("preview res-unv devait être refusée")?;
    assert_eq!(
        prev_unv.reason_code(),
        Some(ReasonCode::ConnectorAccessUnverified)
    );
    let asg_unv = store
        .assign_resource(AssignResourceRequest {
            command: conn_cmd(auth, 46)?,
            assignment_id: "asg-unv".to_owned(),
            connector_account_id: "acc-adv".to_owned(),
            resource_id: "res-unv".to_owned(),
            owner_type: ConnectorOwnerType::Project,
            owner_id: "p1".to_owned(),
            access_mode: ConnectorAccessMode::ReadOnly,
            revision_policy: ConnectorRevisionPolicy::LatestAtActivation,
            pinned_snapshot_id: None,
            expected_revision: Revision::INITIAL,
        })
        .err()
        .ok_or("assign res-unv devait être refusée")?;
    assert_eq!(
        asg_unv.reason_code(),
        Some(ReasonCode::ConnectorAccessUnverified)
    );

    // M3 : LatestAtActivation avec pinned_snapshot_id ou ReadSnapshotPinned -> refusé
    assert!(matches!(
        store.assign_resource(AssignResourceRequest {
            command: conn_cmd(auth, 47)?,
            assignment_id: "asg-incoherent".to_owned(),
            connector_account_id: "acc-adv".to_owned(),
            resource_id: "res-ok".to_owned(),
            owner_type: ConnectorOwnerType::Project,
            owner_id: "p1".to_owned(),
            access_mode: ConnectorAccessMode::ReadOnly,
            revision_policy: ConnectorRevisionPolicy::LatestAtActivation,
            pinned_snapshot_id: Some("snap-ok".to_owned()),
            expected_revision: Revision::INITIAL,
        }),
        Err(StoreError::InvalidArgument { .. })
    ));
    assert!(matches!(
        store.assign_resource(AssignResourceRequest {
            command: conn_cmd(auth, 48)?,
            assignment_id: "asg-incoherent-2".to_owned(),
            connector_account_id: "acc-adv".to_owned(),
            resource_id: "res-ok".to_owned(),
            owner_type: ConnectorOwnerType::Project,
            owner_id: "p1".to_owned(),
            access_mode: ConnectorAccessMode::ReadSnapshotPinned,
            revision_policy: ConnectorRevisionPolicy::LatestAtActivation,
            pinned_snapshot_id: None,
            expected_revision: Revision::INITIAL,
        }),
        Err(StoreError::InvalidArgument { .. })
    ));

    // Affecter res-ok, puis révoquer res-ok via refresh_resource -> bascule atomique de l'affectation en access_revoked (E2)
    store.assign_resource(AssignResourceRequest {
        command: conn_cmd(auth, 49)?,
        assignment_id: "asg-ok-1".to_owned(),
        connector_account_id: "acc-adv".to_owned(),
        resource_id: "res-ok".to_owned(),
        owner_type: ConnectorOwnerType::Project,
        owner_id: "p1".to_owned(),
        access_mode: ConnectorAccessMode::ReadOnly,
        revision_policy: ConnectorRevisionPolicy::LatestAtActivation,
        pinned_snapshot_id: None,
        expected_revision: Revision::INITIAL,
    })?;
    store.refresh_resource(RefreshResourceRequest {
        command: conn_cmd(auth, 50)?,
        resource_id: "res-ok".to_owned(),
        connector_account_id: "acc-adv".to_owned(),
        provider_kind: ConnectorProviderKind::Notion,
        resource_kind: "page".to_owned(),
        provider_object_id: "p-ok".to_owned(),
        container_id: Some("space-1".to_owned()),
        title: "Accessible Doc".to_owned(),
        mime_type: Some("text/markdown".to_owned()),
        parent_refs: vec![],
        display_url: None,
        revision_hint: None,
        capabilities: vec![],
        access_state: ConnectorResourceAccessState::Revoked,
        permissions_observed_at_ms: TimestampMs::new(1004),
        snapshot_id: "snap-ok-revoked".to_owned(),
        revision_ref: "r-rev".to_owned(),
        content_hash: hash_v1,
        extraction_version: "v1".to_owned(),
        capture_consistency: CaptureConsistency::Inconsistent,
        byte_count: 2048,
        evidence_ref: None,
    })?;

    // Vérifier que l'affectation est passée atomiquement à access_revoked (révision 2)
    let rev_asg = store.list_assignments(ListAssignmentsQuery {
        connector_account_id: Some("acc-adv".to_owned()),
        owner_type: None,
        owner_id: None,
        state: Some(ConnectorAssignmentState::AccessRevoked),
        target_kind: None,
        limit: Some(10),
        opaque_cursor: None,
    })?;
    assert_eq!(rev_asg.items.len(), 1);
    assert_eq!(
        rev_asg.items.first().map(|a| a.revision),
        Some(Revision::new(2))
    );

    // GetResource et PreviewResource refusent la ressource révoquée sans fuite (E2)
    let get_rev = store
        .get_resource("res-ok")
        .err()
        .ok_or("res-ok révoquée devait être refusée")?;
    assert_eq!(
        get_rev.reason_code(),
        Some(ReasonCode::ConnectorAccessRevoked)
    );
    let prev_rev = store
        .preview_resource(PreviewResourceQuery {
            resource_id: "res-ok".to_owned(),
            snapshot_id: Some("snap-ok".to_owned()),
        })
        .err()
        .ok_or("preview res-ok révoquée devait être refusée")?;
    assert_eq!(
        prev_rev.reason_code(),
        Some(ReasonCode::ConnectorAccessRevoked)
    );

    // M3 : réactiver une affectation Removed -> TerminalImmutable
    let scope_asg = store.assign_document_scope(AssignDocumentScopeRequest {
        command: conn_cmd(auth, 51)?,
        assignment_id: "asg-rm-1".to_owned(),
        connector_account_id: "acc-adv".to_owned(),
        scope_descriptor: json!({"container_id": "space-1"}),
        owner_type: ConnectorOwnerType::Project,
        owner_id: "p1".to_owned(),
        access_mode: ConnectorAccessMode::ReadOnly,
        revision_policy: ConnectorRevisionPolicy::LatestAtActivation,
        pinned_snapshot_id: None,
        expected_revision: Revision::INITIAL,
    })?;
    store.remove_assignment(RemoveAssignmentRequest {
        command: conn_cmd(auth, 52)?,
        assignment_id: scope_asg.assignment.assignment_id,
        expected_revision: Revision::new(1),
    })?;
    let reactivate_err = store
        .assign_document_scope(AssignDocumentScopeRequest {
            command: conn_cmd(auth, 53)?,
            assignment_id: "asg-rm-1".to_owned(),
            connector_account_id: "acc-adv".to_owned(),
            scope_descriptor: json!({"container_id": "space-1"}),
            owner_type: ConnectorOwnerType::Project,
            owner_id: "p1".to_owned(),
            access_mode: ConnectorAccessMode::ReadOnly,
            revision_policy: ConnectorRevisionPolicy::LatestAtActivation,
            pinned_snapshot_id: None,
            expected_revision: Revision::new(2),
        })
        .err()
        .ok_or("réactivation Removed devait être refusée")?;
    assert_eq!(
        reactivate_err.reason_code(),
        Some(ReasonCode::TerminalImmutable)
    );

    // E3 : compte passé en access_revoked puis identity_mismatch bloque browse/search/watch/refresh
    store.test_connector_account_attributed(TestConnectorAccountAttributedRequest {
        command: conn_cmd(auth, 54)?,
        connector_account_id: "acc-adv".to_owned(),
        expected_revision: Revision::new(1),
        outcome: ConnectorAccountTestOutcome::AccessRevoked,
        verification: None,
        auth_mode: None,
        detail: Some("403 revoked".to_owned()),
    })?;
    assert_eq!(
        store
            .browse_resources(BrowseResourcesQuery {
                connector_account_id: "acc-adv".to_owned(),
                container_id: None,
                parent_ref: None,
                limit: Some(10),
                opaque_cursor: None,
            })
            .err()
            .and_then(|e| e.reason_code()),
        Some(ReasonCode::ConnectorAccessRevoked)
    );
    assert_eq!(
        store
            .configure_watch(ConfigureWatchRequest {
                command: conn_cmd(auth, 55)?,
                watch_id: "w-blocked".to_owned(),
                connector_account_id: "acc-adv".to_owned(),
                scope: json!({"container_id": "space-1"}),
                provider_cursor: None,
                poll_interval_s: 60,
                state: ConnectorWatchState::Active,
                last_poll_at_ms: None,
                last_error_code: None,
                expected_revision: Revision::INITIAL,
            })
            .err()
            .and_then(|e| e.reason_code()),
        Some(ReasonCode::ConnectorAccessRevoked)
    );
    // Simuler un compte en identity_mismatch et vérifier AccountIdentityMismatch sur refresh + watch
    store.execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
        tx.execute(
            "UPDATE connector_accounts SET state = 'identity_mismatch' WHERE connector_account_id = 'acc-adv'",
            [],
        )?;
        Ok(())
    })?;
    assert_eq!(
        store
            .refresh_resource(RefreshResourceRequest {
                command: conn_cmd(auth, 56)?,
                resource_id: "res-new-blocked".to_owned(),
                connector_account_id: "acc-adv".to_owned(),
                provider_kind: ConnectorProviderKind::Notion,
                resource_kind: "page".to_owned(),
                provider_object_id: "p-blocked".to_owned(),
                container_id: None,
                title: "Blocked".to_owned(),
                mime_type: None,
                parent_refs: vec![],
                display_url: None,
                revision_hint: None,
                capabilities: vec![],
                access_state: ConnectorResourceAccessState::Accessible,
                permissions_observed_at_ms: TimestampMs::new(1005),
                snapshot_id: "snap-blocked".to_owned(),
                revision_ref: "r1".to_owned(),
                content_hash: hash_v1,
                extraction_version: "v1".to_owned(),
                capture_consistency: CaptureConsistency::ImmutableVersionCoherent,
                byte_count: 2048,
                evidence_ref: None,
            })
            .err()
            .and_then(|e| e.reason_code()),
        Some(ReasonCode::AccountIdentityMismatch)
    );

    store.shutdown()?;
    Ok(())
}

// ============================================================================
// F009 — Connaissance & Index (9 opérations)
// ============================================================================

struct KnowledgeSeed {
    project_id: ProjectId,
    other_project_id: ProjectId,
    mission_a: MissionId,
    mission_b: MissionId,
    mission_c: MissionId,
    evidence_available: EvidenceId,
    evidence_missing: EvidenceId,
    action_same_proj: ActionId,
    action_other_proj: ActionId,
    live_manifest_hash: Sha256Digest,
    tombstone_manifest_hash: Sha256Digest,
}

struct DiscoverySeedSpec<'a> {
    suffix: &'a str,
    seed_base: u128,
    valid_until_ms: i64,
    with_details: bool,
}

fn seed_discovery_receipt_chain_tx(
    tx: &rusqlite::Transaction<'_>,
    now_ms: i64,
    auth: AuthorityGeneration,
    project_id: ProjectId,
    spec: &DiscoverySeedSpec<'_>,
) -> Result<(), StoreError> {
    let suffix = spec.suffix;
    let disc_id = format!("disc-{suffix}");
    let content_hash = Sha256Digest::from_bytes(disc_id.as_bytes());
    tx.execute(
        "INSERT INTO discovery_receipts(
            discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms
         ) VALUES(?1, ?2, 'reuse', ?3, ?4)",
        params![
            disc_id,
            auth.to_string(),
            content_hash.as_prefixed_str(),
            now_ms
        ],
    )?;
    if !spec.with_details {
        return Ok(());
    }
    let rcpt_intent = format!("rcpt-intent-{suffix}");
    let rcpt_query = format!("rcpt-query-{suffix}");
    let rcpt_detail = format!("rcpt-detail-{suffix}");
    for (idx, rcpt_id) in [&rcpt_intent, &rcpt_query, &rcpt_detail].iter().enumerate() {
        let offset = spec.seed_base * 10 + u128::try_from(idx).unwrap_or(0);
        let cmd_id = CommandId::from_u128(90_000 + offset);
        let req_id = RequestId::from_u128(95_000 + offset);
        tx.execute(
            "INSERT INTO command_receipts(
                actor_id, command_id, request_id, receipt_id, authority_generation, command_type,
                command_digest, aggregate_id, state, response_state, response_json,
                response_retained_until_ms, committed_at_ms
             ) VALUES('uid:seed', ?1, ?2, ?3, ?4, 'SeedDiscovery', ?5, ?3, 'completed', 'tombstone', NULL, ?6, ?7)",
            params![
                cmd_id.to_string(),
                req_id.to_string(),
                rcpt_id,
                auth.to_string(),
                content_hash.as_prefixed_str(),
                now_ms + 86_400_000,
                now_ms,
            ],
        )?;
    }
    let intent_id = format!("intent-{suffix}");
    let query_id = format!("query-{suffix}");
    let decision_id = format!("decision-{suffix}");
    tx.execute(
        "INSERT INTO work_intents(
            intent_id, project_id, mission_id, category, objective, constraints_json,
            deadline_at_ms, owner_principal_id, authority_generation, command_receipt_id,
            revision, created_at_ms
         ) VALUES(?1, ?2, NULL, 'discovery', 'Reuse existing skill', '[]', NULL, 'p-u1', ?3, ?4, 1, ?5)",
        params![
            intent_id,
            project_id.to_string(),
            auth.to_string(),
            rcpt_intent,
            now_ms,
        ],
    )?;
    tx.execute(
        "INSERT INTO discovery_queries(
            query_id, project_id, project_revision, intent_id, intent_revision, mission_id,
            mission_revision, command_id, owner_principal_id, authority_generation,
            command_receipt_id, request_json, page_json, coverage_ref, catalog_revision,
            observed_at_ms
         ) VALUES(?1, ?2, 1, ?3, 1, NULL, NULL, ?4, 'p-u1', ?5, ?6, '{}', '{}', 'cov:1', 1, ?7)",
        params![
            query_id,
            project_id.to_string(),
            intent_id,
            format!("cmd-q-{suffix}"),
            auth.to_string(),
            rcpt_query,
            now_ms,
        ],
    )?;
    tx.execute(
        "INSERT INTO discovery_query_access_observations(query_id, actor_suspensions_json)
         VALUES(?1, '[]')",
        [&query_id],
    )?;
    tx.execute(
        "INSERT INTO discovery_receipt_details(
            discovery_receipt_id, decision_id, command_receipt_id, project_id, query_id,
            owner_principal_id, object_generation, valid_until_ms
         ) VALUES(?1, ?2, ?3, ?4, ?5, 'p-u1', 1, ?6)",
        params![
            disc_id,
            decision_id,
            rcpt_detail,
            project_id.to_string(),
            query_id,
            spec.valid_until_ms,
        ],
    )?;
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "Initialisation complète des fixtures F009 incluant discovery_receipt_details, preuves et actions"
)]
fn seed_knowledge_fixtures(
    store: &UnleashStore,
) -> Result<KnowledgeSeed, Box<dyn std::error::Error>> {
    let project_id = ProjectId::from_u128(101);
    let other_project_id = ProjectId::from_u128(102);
    let mission_a = MissionId::from_u128(201);
    let mission_b = MissionId::from_u128(202);
    let mission_c = MissionId::from_u128(203);
    let evidence_available = EvidenceId::from_u128(210);
    let evidence_missing = EvidenceId::from_u128(211);
    let action_same_proj = ActionId::from_u128(220);
    let action_other_proj = ActionId::from_u128(221);
    let live_manifest_hash = Sha256Digest::from_bytes(b"manifest-live");
    let tombstone_manifest_hash = Sha256Digest::from_bytes(b"manifest-tombstone");
    let auth = store.daemon_state()?.authority_generation;

    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES('p-u1', 'user', 'uid:1000', 'active', ?1)",
            [now.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms)
             VALUES(?1, 'Projet F009', 1, 'active', 1, ?2),
                   (?3, 'Autre Projet', 1, 'active', 1, ?2)",
            params![
                project_id.to_string(),
                now.as_i64(),
                other_project_id.to_string()
            ],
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
        // Reçus de découverte : valide, sans détails, expiré, autre projet
        seed_discovery_receipt_chain_tx(
            tx,
            now.as_i64(),
            auth,
            project_id,
            &DiscoverySeedSpec {
                suffix: "f009-1",
                seed_base: 1,
                valid_until_ms: now.as_i64() + 600_000,
                with_details: true,
            },
        )?;
        seed_discovery_receipt_chain_tx(
            tx,
            now.as_i64(),
            auth,
            project_id,
            &DiscoverySeedSpec {
                suffix: "f009-2",
                seed_base: 2,
                valid_until_ms: now.as_i64() + 600_000,
                with_details: true,
            },
        )?;
        seed_discovery_receipt_chain_tx(
            tx,
            now.as_i64(),
            auth,
            project_id,
            &DiscoverySeedSpec {
                suffix: "no-details",
                seed_base: 3,
                valid_until_ms: now.as_i64() + 600_000,
                with_details: false,
            },
        )?;
        seed_discovery_receipt_chain_tx(
            tx,
            now.as_i64(),
            auth,
            project_id,
            &DiscoverySeedSpec {
                suffix: "expired",
                seed_base: 4,
                valid_until_ms: now.as_i64() - 10,
                with_details: true,
            },
        )?;
        seed_discovery_receipt_chain_tx(
            tx,
            now.as_i64(),
            auth,
            other_project_id,
            &DiscoverySeedSpec {
                suffix: "other-proj",
                seed_base: 5,
                valid_until_ms: now.as_i64() + 600_000,
                with_details: true,
            },
        )?;

        tx.execute(
            "INSERT INTO object_records(
                object_hash, object_generation, relative_path, byte_length, media_type, state,
                created_at_ms
             ) VALUES
                (?1, 1, 'objects/m-live', 128, 'application/json', 'live', ?3),
                (?2, 1, 'objects/m-tomb', 128, 'application/json', 'tombstone', ?3)",
            params![
                live_manifest_hash.as_prefixed_str(),
                tombstone_manifest_hash.as_prefixed_str(),
                now.as_i64(),
            ],
        )?;
        tx.execute(
            "INSERT INTO evidence(
                evidence_id, kind, action_id, run_id, snapshot_ref, object_hash, producer_id,
                observed_at_ms, schema_version, availability
             ) VALUES
                (?1, 'observation', NULL, NULL, NULL, ?3, 'p-u1', ?4, 1, 'available'),
                (?2, 'observation', NULL, NULL, NULL, ?3, 'p-u1', ?4, 1, 'unavailable')",
            params![
                evidence_available.to_string(),
                evidence_missing.to_string(),
                live_manifest_hash.as_prefixed_str(),
                now.as_i64(),
            ],
        )?;
        tx.execute(
            "INSERT INTO actions(
                action_id, origin_kind, control_principal_id, action_type, payload_hash,
                policy_revision, authority_generation, daemon_epoch, fence, state,
                reconcile_strategy, revision, created_at_ms, project_id
             ) VALUES
                (?1, 'control_plane', 'p-u1', 'knowledge.create', 'sha256:k1', 1, ?3, 1, 1,
                 'observed_success', 'observe_then_decide', 1, ?4, ?5),
                (?2, 'control_plane', 'p-u1', 'knowledge.create', 'sha256:k2', 1, ?3, 1, 1,
                 'observed_success', 'observe_then_decide', 1, ?4, ?6)",
            params![
                action_same_proj.to_string(),
                action_other_proj.to_string(),
                auth.to_string(),
                now.as_i64(),
                project_id.to_string(),
                other_project_id.to_string(),
            ],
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
        other_project_id,
        mission_a,
        mission_b,
        mission_c,
        evidence_available,
        evidence_missing,
        action_same_proj,
        action_other_proj,
        live_manifest_hash,
        tombstone_manifest_hash,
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

    // 1. AttachDiscoveryReceipt (append-only + idempotence nouveau request_id + inspect_command_receipt)
    let attach_req = AttachDiscoveryReceiptRequest {
        command: know_cmd(auth, 1)?,
        use_id: "use-1".to_owned(),
        discovery_receipt_id: "disc-f009-1".to_owned(),
        project_id: seed.project_id,
        use_kind: DiscoveryUseKind::Authorization,
        predecessor_use_id: None,
        action_id: Some(seed.action_same_proj),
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
    assert_receipt_inspectable(
        &store,
        &attach_req.command.actor_id,
        attach_req.command.command_id,
        use1.receipt_id,
    )?;
    assert_event_logged(
        &store,
        "discovery_receipt",
        "DiscoveryUseAuthorized",
        use1.receipt_id,
        attach_req.command.command_id,
    )?;

    // Rejeu idempotent avec NOUVEAU request_id -> même reçu (B1/E1)
    let mut replay_attach = attach_req;
    replay_attach.command.request_id = RequestId::from_u128(999_101);
    let use1_replay = store.attach_discovery_receipt(replay_attach)?;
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

    let dep_ab_cmd = know_cmd(auth, 4)?;
    let dep_ab = store.request_dependency(RequestDependencyRequest {
        command: dep_ab_cmd.clone(),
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
    assert_event_logged(
        &store,
        "dependency_edge",
        "DependencyAdded",
        dep_ab.receipt_id,
        dep_ab_cmd.command_id,
    )?;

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

    // 4. RebuildIndex générations 1 -> 2 -> 3 (active -> previous -> obsolete, M6) + rejeu idempotent nouveau request_id
    let gen1 = store.rebuild_index(RebuildIndexRequest {
        command: know_cmd(auth, 7)?,
        project_id: seed.project_id,
        snapshot_id: "snap-k1".to_owned(),
        source_kind: SourceSnapshotKind::GitSnapshot,
        source_ref: "refs/heads/main@1111".to_owned(),
        content_digest: "sha256:snap1".to_owned(),
        source_generation: 1,
        consistency: SourceSnapshotConsistency::GitTreeCoherent,
        manifest_object_hash: Some(seed.live_manifest_hash),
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

    let gen2_req = RebuildIndexRequest {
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
    };
    let gen2 = store.rebuild_index(gen2_req.clone())?;
    assert_eq!(gen2.generation.state, IndexGenerationState::Active);
    assert_eq!(gen2.previous_generation_id.as_deref(), Some("gen-1"));
    assert_event_logged(
        &store,
        "index_generation",
        "IndexGenerationPublished",
        gen2.receipt_id,
        gen2_req.command.command_id,
    )?;

    // Rejeu idempotent de gen-2 avec un nouveau request_id -> conserve previous_generation_id = Some("gen-1")
    let mut gen2_replay_req = gen2_req;
    gen2_replay_req.command.request_id = RequestId::from_u128(999_102);
    let gen2_replay = store.rebuild_index(gen2_replay_req)?;
    assert_eq!(gen2_replay.receipt_id, gen2.receipt_id);
    assert_eq!(gen2_replay.previous_generation_id.as_deref(), Some("gen-1"));

    // 3e génération : gen-1 -> obsolete, gen-2 -> previous, gen-3 -> active (M6)
    let gen3 = store.rebuild_index(RebuildIndexRequest {
        command: know_cmd(auth, 9)?,
        project_id: seed.project_id,
        snapshot_id: "snap-k3".to_owned(),
        source_kind: SourceSnapshotKind::GitSnapshot,
        source_ref: "refs/heads/main@3333".to_owned(),
        content_digest: "sha256:snap3".to_owned(),
        source_generation: 3,
        consistency: SourceSnapshotConsistency::GitTreeCoherent,
        manifest_object_hash: None,
        policy_revision: Revision::new(1),
        retained_until_ms: None,
        generation_id: "gen-3".to_owned(),
        index_db_relpath: "indexes/proj-1/gen-3.sqlite".to_owned(),
        analyzer_profile: json!({"rust": "1.94.1"}),
        workspace_id: Some("ws-f009-1".to_owned()),
        expected_active_generation_revision: Some(Revision::new(1)),
    })?;
    assert_eq!(gen3.previous_generation_id.as_deref(), Some("gen-2"));

    let (gen1_state, gen2_state): (String, String) = store.read_snapshot(|conn, _| {
        let s1: String = conn.query_row(
            "SELECT state FROM index_generations WHERE generation_id = 'gen-1'",
            [],
            |row| row.get(0),
        )?;
        let s2: String = conn.query_row(
            "SELECT state FROM index_generations WHERE generation_id = 'gen-2'",
            [],
            |row| row.get(0),
        )?;
        Ok((s1, s2))
    })?;
    assert_eq!(gen1_state, "obsolete");
    assert_eq!(gen2_state, "previous");

    // 5. GetSnapshot, GetWorkspace, ListWorkspaces
    let snap3 = store.get_snapshot("snap-k3")?;
    assert_eq!(snap3.generation, 3);
    let ws = store.get_workspace("ws-f009-1")?;
    assert_eq!(ws.active_snapshot_id.as_deref(), Some("snap-k3"));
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

    // 6. SearchKnowledge à jour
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
        Some("gen-3")
    );
    assert_eq!(search_ok.coverage_status, KnowledgeCoverageStatus::Complete);
    assert!(
        search_ok
            .items
            .iter()
            .any(|i| i.entity_kind == KnowledgeEntityKind::SourceSnapshot
                && i.entity_id == "snap-k3")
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

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Tests adversariaux F009 couvrant E4, E5, M5 et M6"
)]
fn t_f009_adversarial_discovery_dependencies_and_freshness_guards() -> TestResult {
    let (_dir, store) = open_test_store("f009-adversarial")?;
    let auth = store.daemon_state()?.authority_generation;
    let seed = seed_knowledge_fixtures(&store)?;

    // E4 : AttachDiscoveryReceipt fail-closed
    // 1) Sans ligne discovery_receipt_details -> DiscoveryEvidenceMissing
    let no_details_err = store
        .attach_discovery_receipt(AttachDiscoveryReceiptRequest {
            command: know_cmd(auth, 30)?,
            use_id: "use-nodet".to_owned(),
            discovery_receipt_id: "disc-no-details".to_owned(),
            project_id: seed.project_id,
            use_kind: DiscoveryUseKind::Authorization,
            predecessor_use_id: None,
            action_id: None,
            target_kind: "skill".to_owned(),
            target_id: "s1".to_owned(),
            target_version: None,
            target_digest: None,
            before_cursor: None,
            after_cursor: None,
        })
        .err()
        .ok_or("reçu sans discovery_receipt_details devait échouer")?;
    assert_eq!(
        no_details_err.reason_code(),
        Some(ReasonCode::DiscoveryEvidenceMissing)
    );

    // 2) Reçu d'un autre projet -> DiscoveryOriginMismatch
    let cross_proj_err = store
        .attach_discovery_receipt(AttachDiscoveryReceiptRequest {
            command: know_cmd(auth, 31)?,
            use_id: "use-cross".to_owned(),
            discovery_receipt_id: "disc-other-proj".to_owned(),
            project_id: seed.project_id,
            use_kind: DiscoveryUseKind::Authorization,
            predecessor_use_id: None,
            action_id: None,
            target_kind: "skill".to_owned(),
            target_id: "s1".to_owned(),
            target_version: None,
            target_digest: None,
            before_cursor: None,
            after_cursor: None,
        })
        .err()
        .ok_or("reçu d'un autre projet devait échouer")?;
    assert_eq!(
        cross_proj_err.reason_code(),
        Some(ReasonCode::DiscoveryOriginMismatch)
    );

    // 3) Reçu expiré -> ReceiptValidationExpired
    let exp_err = store
        .attach_discovery_receipt(AttachDiscoveryReceiptRequest {
            command: know_cmd(auth, 32)?,
            use_id: "use-exp".to_owned(),
            discovery_receipt_id: "disc-expired".to_owned(),
            project_id: seed.project_id,
            use_kind: DiscoveryUseKind::Authorization,
            predecessor_use_id: None,
            action_id: None,
            target_kind: "skill".to_owned(),
            target_id: "s1".to_owned(),
            target_version: None,
            target_digest: None,
            before_cursor: None,
            after_cursor: None,
        })
        .err()
        .ok_or("reçu expiré devait échouer")?;
    assert_eq!(
        exp_err.reason_code(),
        Some(ReasonCode::ReceiptValidationExpired)
    );

    // 4) Action d'un autre projet -> DiscoveryOriginMismatch
    let bad_act_err = store
        .attach_discovery_receipt(AttachDiscoveryReceiptRequest {
            command: know_cmd(auth, 33)?,
            use_id: "use-bad-act".to_owned(),
            discovery_receipt_id: "disc-f009-1".to_owned(),
            project_id: seed.project_id,
            use_kind: DiscoveryUseKind::Authorization,
            predecessor_use_id: None,
            action_id: Some(seed.action_other_proj),
            target_kind: "skill".to_owned(),
            target_id: "s1".to_owned(),
            target_version: None,
            target_digest: None,
            before_cursor: None,
            after_cursor: None,
        })
        .err()
        .ok_or("action cross-project devait échouer")?;
    assert_eq!(
        bad_act_err.reason_code(),
        Some(ReasonCode::DiscoveryOriginMismatch)
    );

    // 5) Exclusivité d'un seul Authorization par reçu + predecessor_use_id sur le même reçu
    store.attach_discovery_receipt(AttachDiscoveryReceiptRequest {
        command: know_cmd(auth, 34)?,
        use_id: "use-auth-1".to_owned(),
        discovery_receipt_id: "disc-f009-1".to_owned(),
        project_id: seed.project_id,
        use_kind: DiscoveryUseKind::Authorization,
        predecessor_use_id: None,
        action_id: None,
        target_kind: "skill".to_owned(),
        target_id: "s1".to_owned(),
        target_version: None,
        target_digest: None,
        before_cursor: None,
        after_cursor: None,
    })?;
    assert!(matches!(
        store.attach_discovery_receipt(AttachDiscoveryReceiptRequest {
            command: know_cmd(auth, 35)?,
            use_id: "use-auth-2".to_owned(),
            discovery_receipt_id: "disc-f009-1".to_owned(),
            project_id: seed.project_id,
            use_kind: DiscoveryUseKind::Authorization,
            predecessor_use_id: None,
            action_id: None,
            target_kind: "skill".to_owned(),
            target_id: "s1".to_owned(),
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
    // predecessor_use_id appartenant à un autre reçu -> DiscoveryOriginMismatch
    let bad_pred_err = store
        .attach_discovery_receipt(AttachDiscoveryReceiptRequest {
            command: know_cmd(auth, 36)?,
            use_id: "use-bad-pred".to_owned(),
            discovery_receipt_id: "disc-f009-2".to_owned(),
            project_id: seed.project_id,
            use_kind: DiscoveryUseKind::CreationObservation,
            predecessor_use_id: Some("use-auth-1".to_owned()),
            action_id: None,
            target_kind: "skill".to_owned(),
            target_id: "s1".to_owned(),
            target_version: None,
            target_digest: None,
            before_cursor: None,
            after_cursor: None,
        })
        .err()
        .ok_or("predecessor_use_id d'un autre reçu devait échouer")?;
    assert_eq!(
        bad_pred_err.reason_code(),
        Some(ReasonCode::DiscoveryOriginMismatch)
    );

    // M5 : RequestDependency : Satisfied sans preuve ou preuve indisponible -> EvidenceUnavailable ;
    // terminaux Satisfied/Cancelled -> TerminalImmutable ; RevisionConflict avant détection de cycle
    store.request_dependency(RequestDependencyRequest {
        command: know_cmd(auth, 37)?,
        dependency_id: "dep-1".to_owned(),
        project_id: seed.project_id,
        producer_mission_id: seed.mission_a,
        consumer_mission_id: seed.mission_b,
        expected_resource_ref: "res:1".to_owned(),
        condition: json!({"kind": "ready"}),
        state: DependencyEdgeState::Pending,
        satisfied_evidence_id: None,
        expected_revision: Revision::INITIAL,
    })?;
    store.request_dependency(RequestDependencyRequest {
        command: know_cmd(auth, 38)?,
        dependency_id: "dep-2".to_owned(),
        project_id: seed.project_id,
        producer_mission_id: seed.mission_b,
        consumer_mission_id: seed.mission_c,
        expected_resource_ref: "res:2".to_owned(),
        condition: json!({"kind": "ready"}),
        state: DependencyEdgeState::Pending,
        satisfied_evidence_id: None,
        expected_revision: Revision::INITIAL,
    })?;
    // Révision obsolète sur dep-1 doit remonter RevisionConflict AVANT le cycle C -> A
    assert!(matches!(
        store.request_dependency(RequestDependencyRequest {
            command: know_cmd(auth, 39)?,
            dependency_id: "dep-1".to_owned(),
            project_id: seed.project_id,
            producer_mission_id: seed.mission_c,
            consumer_mission_id: seed.mission_a,
            expected_resource_ref: "res:1".to_owned(),
            condition: json!({"kind": "ready"}),
            state: DependencyEdgeState::Pending,
            satisfied_evidence_id: None,
            expected_revision: Revision::new(99),
        }),
        Err(StoreError::RevisionConflict { .. })
    ));
    assert!(matches!(
        store.request_dependency(RequestDependencyRequest {
            command: know_cmd(auth, 40)?,
            dependency_id: "dep-1".to_owned(),
            project_id: seed.project_id,
            producer_mission_id: seed.mission_a,
            consumer_mission_id: seed.mission_b,
            expected_resource_ref: "res:1".to_owned(),
            condition: json!({"kind": "ready"}),
            state: DependencyEdgeState::Satisfied,
            satisfied_evidence_id: None,
            expected_revision: Revision::new(1),
        }),
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            ..
        })
    ));
    assert!(matches!(
        store.request_dependency(RequestDependencyRequest {
            command: know_cmd(auth, 41)?,
            dependency_id: "dep-1".to_owned(),
            project_id: seed.project_id,
            producer_mission_id: seed.mission_a,
            consumer_mission_id: seed.mission_b,
            expected_resource_ref: "res:1".to_owned(),
            condition: json!({"kind": "ready"}),
            state: DependencyEdgeState::Satisfied,
            satisfied_evidence_id: Some(seed.evidence_missing),
            expected_revision: Revision::new(1),
        }),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    store.request_dependency(RequestDependencyRequest {
        command: know_cmd(auth, 42)?,
        dependency_id: "dep-1".to_owned(),
        project_id: seed.project_id,
        producer_mission_id: seed.mission_a,
        consumer_mission_id: seed.mission_b,
        expected_resource_ref: "res:1".to_owned(),
        condition: json!({"kind": "ready"}),
        state: DependencyEdgeState::Satisfied,
        satisfied_evidence_id: Some(seed.evidence_available),
        expected_revision: Revision::new(1),
    })?;
    let term_err = store
        .request_dependency(RequestDependencyRequest {
            command: know_cmd(auth, 43)?,
            dependency_id: "dep-1".to_owned(),
            project_id: seed.project_id,
            producer_mission_id: seed.mission_a,
            consumer_mission_id: seed.mission_b,
            expected_resource_ref: "res:1".to_owned(),
            condition: json!({"kind": "ready"}),
            state: DependencyEdgeState::Blocked,
            satisfied_evidence_id: None,
            expected_revision: Revision::new(2),
        })
        .err()
        .ok_or("mutation d'une dépendance Satisfied devait échouer")?;
    assert_eq!(term_err.reason_code(), Some(ReasonCode::TerminalImmutable));

    // M6 : RebuildIndex rejette un manifest_object_hash non-live
    assert!(matches!(
        store.rebuild_index(RebuildIndexRequest {
            command: know_cmd(auth, 44)?,
            project_id: seed.project_id,
            snapshot_id: "snap-bad-man".to_owned(),
            source_kind: SourceSnapshotKind::GitSnapshot,
            source_ref: "refs/heads/main@bad".to_owned(),
            content_digest: "sha256:bad".to_owned(),
            source_generation: 1,
            consistency: SourceSnapshotConsistency::GitTreeCoherent,
            manifest_object_hash: Some(seed.tombstone_manifest_hash),
            policy_revision: Revision::new(1),
            retained_until_ms: None,
            generation_id: "gen-bad-man".to_owned(),
            index_db_relpath: "indexes/bad.sqlite".to_owned(),
            analyzer_profile: json!({}),
            workspace_id: None,
            expected_active_generation_revision: Some(Revision::INITIAL),
        }),
        Err(StoreError::EvidenceUnavailable(_))
    ));

    // E5 : RebuildIndex valide, puis tombstone du snapshot -> jamais Current (Stale / IndexStale !)
    store.rebuild_index(RebuildIndexRequest {
        command: know_cmd(auth, 45)?,
        project_id: seed.project_id,
        snapshot_id: "snap-live-1".to_owned(),
        source_kind: SourceSnapshotKind::GitSnapshot,
        source_ref: "refs/heads/main@1".to_owned(),
        content_digest: "sha256:l1".to_owned(),
        source_generation: 1,
        consistency: SourceSnapshotConsistency::GitTreeCoherent,
        manifest_object_hash: Some(seed.live_manifest_hash),
        policy_revision: Revision::new(1),
        retained_until_ms: None,
        generation_id: "gen-live-1".to_owned(),
        index_db_relpath: "indexes/live-1.sqlite".to_owned(),
        analyzer_profile: json!({}),
        workspace_id: None,
        expected_active_generation_revision: Some(Revision::INITIAL),
    })?;
    store.execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
        tx.execute(
            "UPDATE source_snapshots SET state = 'tombstone' WHERE snapshot_id = 'snap-live-1'",
            [],
        )?;
        Ok(())
    })?;
    let tomb_err = store
        .search_knowledge(SearchKnowledgeQuery {
            project_id: seed.project_id,
            query: String::new(),
            entity_kinds: vec![],
            required_freshness: RequiredFreshness::Current,
            limit: Some(10),
            opaque_cursor: None,
        })
        .err()
        .ok_or("IndexStale attendu sur snapshot tombstoné")?;
    assert_eq!(tomb_err.reason_code(), Some(ReasonCode::IndexStale));
    let tomb_partial = store.search_knowledge(SearchKnowledgeQuery {
        project_id: seed.project_id,
        query: String::new(),
        entity_kinds: vec![],
        required_freshness: RequiredFreshness::CurrentOrExplicitlyPartial,
        limit: Some(10),
        opaque_cursor: None,
    })?;
    assert_eq!(
        tomb_partial.freshness.status,
        KnowledgeFreshnessStatus::Stale
    );
    assert_eq!(tomb_partial.coverage_status, KnowledgeCoverageStatus::Stale);

    // Vérifier aussi que l'autre projet n'a aucune fuite
    assert_eq!(
        store
            .search_knowledge(SearchKnowledgeQuery {
                project_id: seed.other_project_id,
                query: String::new(),
                entity_kinds: vec![],
                required_freshness: RequiredFreshness::CurrentOrExplicitlyPartial,
                limit: Some(10),
                opaque_cursor: None,
            })?
            .freshness
            .status,
        KnowledgeFreshnessStatus::Unavailable
    );

    store.shutdown()?;
    Ok(())
}

// ============================================================================
// F010 — Publication Git & Worktrees (4 opérations)
// ============================================================================

struct GitSeed {
    project_id: ProjectId,
    other_project_id: ProjectId,
    candidate_id: unleash_store::IntegrationCandidateId,
    candidate_id_2: unleash_store::IntegrationCandidateId,
    worktree_id: WorktreeId,
    worktree_reconcile_id: WorktreeId,
    action_ok: ActionId,
    action_unknown: ActionId,
    action_other_proj: ActionId,
    lease_id: LeaseId,
    lease_wrong_key_id: LeaseId,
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
    let other_project_id = ProjectId::from_u128(399);
    let candidate_id = unleash_store::IntegrationCandidateId::from_uuid(Uuid::from_u128(302));
    let candidate_id_2 = unleash_store::IntegrationCandidateId::from_uuid(Uuid::from_u128(312));
    let worktree_id = WorktreeId::from_u128(303);
    let worktree_reconcile_id = WorktreeId::from_u128(313);
    let action_ok = ActionId::from_u128(304);
    let action_unknown = ActionId::from_u128(305);
    let action_other_proj = ActionId::from_u128(315);
    let lease_id = LeaseId::from_u128(306);
    let lease_wrong_key_id = LeaseId::from_u128(317);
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
             VALUES(?1, 'Projet F010', 1, 'active', 1, ?2),
                   (?3, 'Autre F010', 1, 'active', 1, ?2)",
            params![
                project_id.to_string(),
                now.as_i64(),
                other_project_id.to_string()
            ],
        )?;
        for cid in [candidate_id, candidate_id_2] {
            tx.execute(
                "INSERT INTO integration_candidates(
                    candidate_id, project_id, project_revision, revision, repo_id, repository_root_path,
                    target_ref, git_profile_digest, old_oid_json, source_oid_json, new_oid_json
                 ) VALUES(?1, ?2, 1, 2, 'repo-1', '/tmp/repo-1', 'refs/heads/integration', ?3, ?4, ?5, ?6)",
                params![
                    cid.to_string(),
                    project_id.to_string(),
                    profile_digest.as_prefixed_str(),
                    old_json,
                    src_json,
                    new_json,
                ],
            )?;
        }
        tx.execute(
            "INSERT INTO resource_fences(authority_generation, resource_kind, resource_key, last_fence)
             VALUES
                (?1, 'git_target', 'repo-1:refs/heads/integration', 7),
                (?1, 'git_target', 'repo-1:refs/heads/other', 7)",
            [auth.to_string()],
        )?;
        tx.execute(
            "INSERT INTO resource_leases(
                lease_id, authority_generation, resource_kind, resource_key, owner_type, owner_id,
                daemon_epoch, fence, boot_identity, ttl_ms, last_heartbeat_seq, expires_at_ms, state
             ) VALUES
                (?1, ?2, 'git_target', 'repo-1:refs/heads/integration', 'action', ?3, 1, 7, 'boot-1', 30000, 0, ?4, 'held'),
                (?5, ?2, 'git_target', 'repo-1:refs/heads/other', 'action', ?3, 1, 7, 'boot-1', 30000, 0, ?4, 'held')",
            params![
                lease_id.to_string(),
                auth.to_string(),
                action_ok.to_string(),
                now.as_i64() + 600_000,
                lease_wrong_key_id.to_string(),
            ],
        )?;
        tx.execute(
            "INSERT INTO actions(
                action_id, origin_kind, control_principal_id, action_type, payload_hash,
                policy_revision, resource_lease_id, authority_generation, daemon_epoch, fence,
                state, reconcile_strategy, revision, created_at_ms, project_id
             ) VALUES
                (?1, 'control_plane', 'p-git', 'git.publish', 'sha256:act-ok', 1, ?2, ?3, 1, 7,
                 'observed_success', 'observe_then_decide', 1, ?4, ?5),
                (?6, 'control_plane', 'p-git', 'git.publish', 'sha256:act-unk', 1, ?2, ?3, 1, 7,
                 'outcome_unknown', 'observe_then_decide', 1, ?4, ?5),
                (?7, 'control_plane', 'p-git', 'git.publish', 'sha256:act-oth', 1, ?2, ?3, 1, 7,
                 'observed_success', 'observe_then_decide', 1, ?4, ?8)",
            params![
                action_ok.to_string(),
                lease_id.to_string(),
                auth.to_string(),
                now.as_i64(),
                project_id.to_string(),
                action_unknown.to_string(),
                action_other_proj.to_string(),
                other_project_id.to_string(),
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
             VALUES
                (?1, ?2, 'repo-1', '/var/unleash/worktrees/repo-1/wt-1', 'active', 1, ?3),
                (?4, ?2, 'repo-1', '/var/unleash/worktrees/repo-1/wt-rec', 'needs_reconciliation', 1, ?3)",
            params![
                worktree_id.to_string(),
                project_id.to_string(),
                now.as_i64(),
                worktree_reconcile_id.to_string(),
            ],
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
        other_project_id,
        candidate_id,
        candidate_id_2,
        worktree_id,
        worktree_reconcile_id,
        action_ok,
        action_unknown,
        action_other_proj,
        lease_id,
        lease_wrong_key_id,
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

    // Enregistrer l'état outcome_unknown + rejeu idempotent nouveau request_id + inspect_command_receipt
    let unk_req = PublishIntegrationRequest {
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
    };
    let unk_pub = store.publish_integration(unk_req.clone())?;
    assert_eq!(
        unk_pub.publication.state,
        IntegrationPublicationState::OutcomeUnknown
    );
    assert_receipt_inspectable(
        &store,
        &unk_req.command.actor_id,
        unk_req.command.command_id,
        unk_pub.receipt_id,
    )?;
    assert_event_logged(
        &store,
        "integration_publication",
        "IntegrationEffectObserved",
        unk_pub.receipt_id,
        unk_req.command.command_id,
    )?;
    let mut unk_replay_req = unk_req;
    unk_replay_req.command.request_id = RequestId::from_u128(999_201);
    assert_eq!(
        store.publish_integration(unk_replay_req)?.receipt_id,
        unk_pub.receipt_id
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
        candidate_id: Some(seed.candidate_id),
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

    // 4. RetireWorktree : refus si dirty ; refus si processus actif ; puis succès + idempotence nouveau request_id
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
    assert_receipt_inspectable(
        &store,
        &retire_req.command.actor_id,
        retire_req.command.command_id,
        retired.receipt_id,
    )?;
    assert_event_logged(
        &store,
        "worktree",
        "WorktreeRetired",
        retired.receipt_id,
        retire_req.command.command_id,
    )?;

    // Rejeu idempotent avec NOUVEAU request_id -> même reçu et mêmes retired_workspace_ids
    let mut retire_replay_req = retire_req;
    retire_replay_req.command.request_id = RequestId::from_u128(999_202);
    let retired_replay = store.retire_worktree(retire_replay_req)?;
    assert_eq!(retired_replay.receipt_id, retired.receipt_id);
    assert_eq!(
        retired_replay.retired_workspace_ids,
        vec!["ws-git-1".to_owned()]
    );

    let ws_after = store.get_workspace("ws-git-1")?;
    assert_eq!(ws_after.state, WorkspaceState::Retired);

    store.shutdown()?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Tests adversariaux F010 couvrant B2, E6, E7, E8 et M8"
)]
fn t_f010_adversarial_publication_lease_and_worktree_guards() -> TestResult {
    let (_dir, store) = open_test_store("f010-adversarial")?;
    let auth = store.daemon_state()?.authority_generation;
    let seed = seed_git_fixtures(&store)?;

    // E7 : bail expiré, daemon_epoch obsolète, mauvaise resource_key, action d'un autre projet -> rejetés
    store.execute_in_writer_tx(WriteCriticality::Normal, {
        let lid = seed.lease_id.to_string();
        move |tx, now| {
            tx.execute(
                "UPDATE resource_leases SET expires_at_ms = ?1 WHERE lease_id = ?2",
                params![now.as_i64() - 10, lid],
            )?;
            Ok(())
        }
    })?;
    assert!(matches!(
        store.publish_integration(PublishIntegrationRequest {
            command: git_cmd(auth, 30)?,
            publication_id: "pub-exp".to_owned(),
            project_id: seed.project_id,
            candidate_id: seed.candidate_id,
            expected_candidate_revision: Revision::new(2),
            repo_id: "repo-1".to_owned(),
            target_ref: "refs/heads/integration".to_owned(),
            action_id: seed.action_ok,
            lease_id: seed.lease_id,
            lease_epoch: 7,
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
    store.execute_in_writer_tx(WriteCriticality::Normal, {
        let lid = seed.lease_id.to_string();
        move |tx, now| {
            tx.execute(
                "UPDATE resource_leases SET expires_at_ms = ?1, daemon_epoch = 0 WHERE lease_id = ?2",
                params![now.as_i64() + 600_000, lid],
            )?;
            Ok(())
        }
    })?;
    assert!(matches!(
        store.publish_integration(PublishIntegrationRequest {
            command: git_cmd(auth, 130)?,
            publication_id: "pub-old-epoch".to_owned(),
            project_id: seed.project_id,
            candidate_id: seed.candidate_id,
            expected_candidate_revision: Revision::new(2),
            repo_id: "repo-1".to_owned(),
            target_ref: "refs/heads/integration".to_owned(),
            action_id: seed.action_ok,
            lease_id: seed.lease_id,
            lease_epoch: 7,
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
    store.execute_in_writer_tx(WriteCriticality::Normal, {
        let lid = seed.lease_id.to_string();
        move |tx, _| {
            tx.execute(
                "UPDATE resource_leases SET daemon_epoch = 1 WHERE lease_id = ?1",
                [lid],
            )?;
            Ok(())
        }
    })?;
    assert!(matches!(
        store.publish_integration(PublishIntegrationRequest {
            command: git_cmd(auth, 31)?,
            publication_id: "pub-wrong-key".to_owned(),
            project_id: seed.project_id,
            candidate_id: seed.candidate_id,
            expected_candidate_revision: Revision::new(2),
            repo_id: "repo-1".to_owned(),
            target_ref: "refs/heads/integration".to_owned(),
            action_id: seed.action_ok,
            lease_id: seed.lease_wrong_key_id,
            lease_epoch: 7,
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
    assert!(matches!(
        store.publish_integration(PublishIntegrationRequest {
            command: git_cmd(auth, 32)?,
            publication_id: "pub-other-proj".to_owned(),
            project_id: seed.project_id,
            candidate_id: seed.candidate_id,
            expected_candidate_revision: Revision::new(2),
            repo_id: "repo-1".to_owned(),
            target_ref: "refs/heads/integration".to_owned(),
            action_id: seed.action_other_proj,
            lease_id: seed.lease_id,
            lease_epoch: 7,
            scope_id: "scope-int".to_owned(),
            state: IntegrationPublicationState::Intended,
            reconciliation_status: None,
            observed_old_oid: None,
            observed_new_oid: None,
            evidence_id: None,
            expected_revision: Revision::INITIAL,
        }),
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    // B2/E6 : Published avec TargetDiverged ou observed_new_oid != candidate.new_oid -> ContractRejected
    assert!(matches!(
        store.publish_integration(PublishIntegrationRequest {
            command: git_cmd(auth, 33)?,
            publication_id: "pub-diverged".to_owned(),
            project_id: seed.project_id,
            candidate_id: seed.candidate_id,
            expected_candidate_revision: Revision::new(2),
            repo_id: "repo-1".to_owned(),
            target_ref: "refs/heads/integration".to_owned(),
            action_id: seed.action_ok,
            lease_id: seed.lease_id,
            lease_epoch: 7,
            scope_id: "scope-int".to_owned(),
            state: IntegrationPublicationState::Published,
            reconciliation_status: Some(GitReconciliationStatus::TargetDiverged),
            observed_old_oid: Some(seed.old_oid.clone()),
            observed_new_oid: Some(seed.new_oid.clone()),
            evidence_id: None,
            expected_revision: Revision::INITIAL,
        }),
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));
    assert!(matches!(
        store.publish_integration(PublishIntegrationRequest {
            command: git_cmd(auth, 34)?,
            publication_id: "pub-wrong-oid".to_owned(),
            project_id: seed.project_id,
            candidate_id: seed.candidate_id,
            expected_candidate_revision: Revision::new(2),
            repo_id: "repo-1".to_owned(),
            target_ref: "refs/heads/integration".to_owned(),
            action_id: seed.action_ok,
            lease_id: seed.lease_id,
            lease_epoch: 7,
            scope_id: "scope-int".to_owned(),
            state: IntegrationPublicationState::Published,
            reconciliation_status: Some(GitReconciliationStatus::EffectObserved),
            observed_old_oid: Some(seed.old_oid.clone()),
            observed_new_oid: Some(seed.old_oid.clone()),
            evidence_id: None,
            expected_revision: Revision::INITIAL,
        }),
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));

    // Enregistrer outcome_unknown sur candidate_id, puis vérifier le blocage de InFlight/Failed/Intended et d'une 2e publication_id
    store.publish_integration(PublishIntegrationRequest {
        command: git_cmd(auth, 35)?,
        publication_id: "pub-unk-1".to_owned(),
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
    for (idx, forbidden_state) in [
        IntegrationPublicationState::Intended,
        IntegrationPublicationState::InFlight,
        IntegrationPublicationState::Failed,
        IntegrationPublicationState::Published,
    ]
    .into_iter()
    .enumerate()
    {
        assert!(matches!(
            store.publish_integration(PublishIntegrationRequest {
                command: git_cmd(auth, 36 + u128::try_from(idx).unwrap_or(0))?,
                publication_id: "pub-unk-1".to_owned(),
                project_id: seed.project_id,
                candidate_id: seed.candidate_id,
                expected_candidate_revision: Revision::new(2),
                repo_id: "repo-1".to_owned(),
                target_ref: "refs/heads/integration".to_owned(),
                action_id: seed.action_unknown,
                lease_id: seed.lease_id,
                lease_epoch: 7,
                scope_id: "scope-int".to_owned(),
                state: forbidden_state,
                reconciliation_status: None,
                observed_old_oid: None,
                observed_new_oid: None,
                evidence_id: None,
                expected_revision: Revision::new(1),
            }),
            Err(StoreError::ActionOutcomeUnknown { .. })
        ));
    }
    // 2e publication_id sur un candidat ayant une publication outcome_unknown -> ActionOutcomeUnknown
    assert!(matches!(
        store.publish_integration(PublishIntegrationRequest {
            command: git_cmd(auth, 42)?,
            publication_id: "pub-unk-retry".to_owned(),
            project_id: seed.project_id,
            candidate_id: seed.candidate_id,
            expected_candidate_revision: Revision::new(2),
            repo_id: "repo-1".to_owned(),
            target_ref: "refs/heads/integration".to_owned(),
            action_id: seed.action_ok,
            lease_id: seed.lease_id,
            lease_epoch: 7,
            scope_id: "scope-int".to_owned(),
            state: IntegrationPublicationState::Intended,
            reconciliation_status: None,
            observed_old_oid: None,
            observed_new_oid: None,
            evidence_id: None,
            expected_revision: Revision::INITIAL,
        }),
        Err(StoreError::ActionOutcomeUnknown { .. })
    ));

    // Published valide sur candidate_id_2 -> terminal immuable (B2) + bloque 2e publication_id
    store.publish_integration(PublishIntegrationRequest {
        command: git_cmd(auth, 43)?,
        publication_id: "pub-ok-2".to_owned(),
        project_id: seed.project_id,
        candidate_id: seed.candidate_id_2,
        expected_candidate_revision: Revision::new(2),
        repo_id: "repo-1".to_owned(),
        target_ref: "refs/heads/integration".to_owned(),
        action_id: seed.action_ok,
        lease_id: seed.lease_id,
        lease_epoch: 7,
        scope_id: "scope-int".to_owned(),
        state: IntegrationPublicationState::Published,
        reconciliation_status: Some(GitReconciliationStatus::EffectObserved),
        observed_old_oid: Some(seed.old_oid.clone()),
        observed_new_oid: Some(seed.new_oid),
        evidence_id: Some(seed.evidence_id),
        expected_revision: Revision::INITIAL,
    })?;
    let mut_term = store
        .publish_integration(PublishIntegrationRequest {
            command: git_cmd(auth, 44)?,
            publication_id: "pub-ok-2".to_owned(),
            project_id: seed.project_id,
            candidate_id: seed.candidate_id_2,
            expected_candidate_revision: Revision::new(2),
            repo_id: "repo-1".to_owned(),
            target_ref: "refs/heads/integration".to_owned(),
            action_id: seed.action_ok,
            lease_id: seed.lease_id,
            lease_epoch: 7,
            scope_id: "scope-int".to_owned(),
            state: IntegrationPublicationState::Failed,
            reconciliation_status: None,
            observed_old_oid: None,
            observed_new_oid: None,
            evidence_id: None,
            expected_revision: Revision::new(1),
        })
        .err()
        .ok_or("mutation d'une publication Published devait échouer")?;
    assert_eq!(mut_term.reason_code(), Some(ReasonCode::TerminalImmutable));

    // E8/M8 : RetireWorktree bloque les processus `lost` et `identity_mismatch`, et bloque `needs_reconciliation`
    let rec_err = store
        .retire_worktree(RetireWorktreeRequest {
            command: git_cmd(auth, 45)?,
            project_id: seed.project_id,
            worktree_id: seed.worktree_reconcile_id,
            expected_revision: Revision::new(1),
            reason: "cleanup".to_owned(),
            retention_policy: "standard_q12".to_owned(),
            is_dirty: false,
        })
        .err()
        .ok_or("needs_reconciliation devait échouer avec GitOutcomeUnknown")?;
    assert_eq!(rec_err.reason_code(), Some(ReasonCode::GitOutcomeUnknown));

    for (idx, proc_state) in ["lost", "identity_mismatch"].into_iter().enumerate() {
        let proc_id = format!("proc-adv-{idx}");
        let state_owned = proc_state.to_owned();
        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO processes(
                    process_id, action_id, process_run_uuid, authority_generation, identity_backend,
                    owner_uid, cwd_ref, worktree_id, state, last_observed_at_ms
                 ) VALUES(?1, ?2, ?3, ?4, 'linux_procfs', 1000, '/tmp', ?5, ?6, ?7)",
                params![
                    proc_id,
                    seed.action_ok.to_string(),
                    format!("run-adv-{idx}"),
                    auth.to_string(),
                    seed.worktree_id.to_string(),
                    state_owned,
                    now.as_i64(),
                ],
            )?;
            Ok(())
        })?;
        let blk = store
            .retire_worktree(RetireWorktreeRequest {
                command: git_cmd(auth, 50 + u128::try_from(idx).unwrap_or(0))?,
                project_id: seed.project_id,
                worktree_id: seed.worktree_id,
                expected_revision: Revision::new(1),
                reason: "cleanup".to_owned(),
                retention_policy: "standard_q12".to_owned(),
                is_dirty: false,
            })
            .err()
            .ok_or("ACTIVE_PROCESS attendu sur lost/identity_mismatch")?;
        assert_eq!(blk.reason_code(), Some(ReasonCode::ActiveProcess));
        let proc_id_cleanup = format!("proc-adv-{idx}");
        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE processes SET state = 'exited' WHERE process_id = ?1",
                [proc_id_cleanup],
            )?;
            Ok(())
        })?;
    }

    // Assurer qu'on a bien utilisé other_project_id (pas de dead_code)
    assert_ne!(seed.project_id, seed.other_project_id);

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
