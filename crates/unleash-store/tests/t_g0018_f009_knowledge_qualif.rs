// SPDX-License-Identifier: Apache-2.0
//! Lot B qualification tests for F009 knowledge engine in `unleash-store`:
//! - `T-F009-006` (`REQ-KNOW-006`, `EV-F009-006`)
//! - `T-F009-007` (`REQ-KNOW-007`, `EV-F009-007`)
//! - `T-F009-012` (`REQ-KNOW-012`, `EV-F009-012`)

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::params;
use serde_json::{Value, json};
use unleash_domain::{
    ActorId, AuthorityGeneration, CommandId, DaemonMode, EvidenceId, MissionId, ProjectId,
    RequestId, Revision, Sha256Digest,
};
use unleash_protocol::{
    CommandEnvelope, DiscoverResourcesPayload, ErrorCode, ProtocolVersion, ReasonCode,
    ReceiptState, RetryClass, canonicalize_to_vec, discovery_query_result_ref,
};
use unleash_store::knowledge_index::{
    AttachDiscoveryReceiptRequest, DependencyEdgeState, DiscoveryUseKind, IndexGenerationState,
    KnowledgeCommandContext, KnowledgeCoverageStatus, KnowledgeEntityKind,
    KnowledgeFreshnessStatus, ListDependenciesQuery, ListWorkspacesQuery, MAX_KNOWLEDGE_PAGE_SIZE,
    RebuildIndexRequest, RequestDependencyRequest, RequiredFreshness, SearchKnowledgeQuery,
    SourceSnapshotConsistency, SourceSnapshotKind, WorkspaceKind, WorkspaceState,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, CommitOutcome, CutpointObserver,
    DEFAULT_MIN_FREE_SPACE_BYTES, FixedDiskSpaceProbe, MonotonicClockPort, PrepareObjectRequest,
    PublishObjectReferenceRequest, StoreConfig, StoreCutpoint, StoreError, UnleashStore,
    WriteCriticality,
};
use unleash_testkit::{
    Cutpoint, CutpointController, DeterministicIdGenerator, ManualClock, local_test_dir,
};
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

struct ClockAdapter(Arc<ManualClock>);

impl MonotonicClockPort for ClockAdapter {
    fn monotonic_now(&self) -> Duration {
        self.0.monotonic_now()
    }
}

struct CutpointAdapter(CutpointController);

impl CutpointObserver for CutpointAdapter {
    fn hit(&self, cutpoint: StoreCutpoint) -> Result<(), StoreError> {
        let cp = match cutpoint {
            StoreCutpoint::C0BeforeCommandTx => Cutpoint::C0,
            StoreCutpoint::C1BeforeCommandCommit => Cutpoint::C1,
            StoreCutpoint::C2AfterCommandCommit => Cutpoint::C2,
            _ => return Ok(()),
        };
        self.0.hit(cp).map_err(|err| StoreError::CutpointInjected {
            cutpoint: cp.as_str().to_owned(),
            message: err.to_string(),
        })
    }
}

fn know_cmd(auth: AuthorityGeneration, seq: u128) -> TestResult<KnowledgeCommandContext> {
    Ok(KnowledgeCommandContext {
        actor_id: ActorId::new("uid:1000")?,
        command_id: CommandId::from_u128(0xF009_0000_0000 + seq),
        request_id: RequestId::from_u128(0xF009_1000_0000 + seq),
        authority_generation: auth,
    })
}

fn seed_live_manifest_object(
    store: &UnleashStore,
    owner_id: &str,
    payload: &Value,
) -> TestResult<Sha256Digest> {
    let bytes = canonicalize_to_vec(payload)?;
    let hash = Sha256Digest::from_bytes(&bytes);
    let len = u64::try_from(bytes.len())?;
    let prep = store.prepare_object(PrepareObjectRequest {
        object_hash: hash,
        byte_length: len,
        media_type: "application/json".to_owned(),
        owner_kind: "source_snapshot".to_owned(),
        owner_id: owner_id.to_owned(),
    })?;
    store.write_prepared_object_bytes(&prep, &bytes)?;
    store.publish_object_reference(PublishObjectReferenceRequest {
        pin_id: prep.pin_id,
        object_hash: hash,
        object_generation: prep.object_generation,
        owner_kind: "source_snapshot".to_owned(),
        owner_id: owner_id.to_owned(),
        source_field: "manifest_object_hash".to_owned(),
    })?;
    Ok(hash)
}

fn seed_discovery_receipt_with_details(
    store: &UnleashStore,
    auth: AuthorityGeneration,
    project_id: ProjectId,
    suffix: &str,
    seed_base: u128,
    valid_until_offset_ms: i64,
) -> TestResult<String> {
    let disc_id = format!("disc-{suffix}");
    let content_hash = Sha256Digest::from_bytes(disc_id.as_bytes());
    let suffix_owned = suffix.to_owned();
    let disc_owned = disc_id.clone();

    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let now_i64 = now.as_i64();
        tx.execute(
            "INSERT INTO discovery_receipts(
                discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms
             ) VALUES(?1, ?2, 'reuse', ?3, ?4)",
            params![
                disc_owned,
                auth.to_string(),
                content_hash.as_prefixed_str(),
                now_i64
            ],
        )?;
        let rcpt_intent = format!("rcpt-intent-{suffix_owned}");
        let rcpt_query = format!("rcpt-query-{suffix_owned}");
        let rcpt_detail = format!("rcpt-detail-{suffix_owned}");
        for (idx, rcpt_id) in [&rcpt_intent, &rcpt_query, &rcpt_detail].iter().enumerate() {
            let offset = seed_base * 10 + u128::try_from(idx).unwrap_or(0);
            let cmd_id = CommandId::from_u128(0x9000_0000 + offset);
            let req_id = RequestId::from_u128(0x9500_0000 + offset);
            tx.execute(
                "INSERT INTO command_receipts(
                    actor_id, command_id, request_id, receipt_id, authority_generation, command_type,
                    command_digest, aggregate_id, state, response_state, response_json,
                    response_retained_until_ms, committed_at_ms
                 ) VALUES('uid:1000', ?1, ?2, ?3, ?4, 'SeedDiscovery', ?5, ?3, 'completed', 'tombstone', NULL, ?6, ?7)",
                params![
                    cmd_id.to_string(),
                    req_id.to_string(),
                    rcpt_id,
                    auth.to_string(),
                    content_hash.as_prefixed_str(),
                    now_i64 + 86_400_000,
                    now_i64,
                ],
            )?;
        }
        let intent_id = format!("intent-{suffix_owned}");
        let query_id = format!("query-{suffix_owned}");
        let decision_id = format!("decision-{suffix_owned}");
        tx.execute(
            "INSERT INTO work_intents(
                intent_id, project_id, mission_id, category, objective, constraints_json,
                deadline_at_ms, owner_principal_id, authority_generation, command_receipt_id,
                revision, created_at_ms
             ) VALUES(?1, ?2, NULL, 'technical_resource', 'Découverte helper existant', '[]', NULL, 'p-u1', ?3, ?4, 1, ?5)",
            params![intent_id, project_id.to_string(), auth.to_string(), rcpt_intent, now_i64],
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
                format!("cmd-q-{suffix_owned}"),
                auth.to_string(),
                rcpt_query,
                now_i64,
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
                disc_owned,
                decision_id,
                rcpt_detail,
                project_id.to_string(),
                query_id,
                now_i64 + valid_until_offset_ms,
            ],
        )?;
        Ok(())
    })?;
    Ok(disc_id)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet d'intégration T-F009-006 (corpus Unicode, ambiguïtés, profils conditionnels et lacunes)"
)]
fn t_f009_006_corpus_unicode_conditional_profiles_confidence_and_gaps() -> TestResult {
    // Corpus de connaissances connu : ambiguïté d'entrées homonymes (portée projet vs global),
    // identifiants/chemins/positions Unicode conservés octet pour octet, profils de build
    // conditionnels entre générations (`active` -> `previous` -> `obsolete`), provenance et
    // niveau de preuve sans fabrication sur `registry_entries`, et visibilité explicite des lacunes.
    let dir = local_test_dir("f009-006-corpus")?;
    let store = UnleashStore::open(StoreConfig::new(dir.path()))?;
    let auth = store.active_authority_generation()?;
    let proj_a = ProjectId::from_u128(0xF009_0601);
    let proj_other = ProjectId::from_u128(0xF009_0602);

    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let ts = now.as_i64();
        tx.execute(
            "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES('p-u1', 'user', 'uid:1000', 'active', ?1)",
            [ts],
        )?;
        tx.execute(
            "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms)
             VALUES(?1, 'Corpus F009-006', 1, 'active', 1, ?2),
                   (?3, 'Autre Corpus', 1, 'active', 1, ?2)",
            params![proj_a.to_string(), ts, proj_other.to_string()],
        )?;
        // Deux entrées homonymes `parser::resolve_token` (portée projet vs portée globale) + identifiant Unicode
        tx.execute(
            "INSERT INTO registry_entries(entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
             VALUES
                ('skill', 'project', ?1, 'parser::resolve_token', 'published', 1),
                ('skill', 'global', 'global', 'parser::resolve_token', 'published', 1),
                ('role', 'project', ?1, 'café::résoudre_données_λ', 'published', 1),
                ('skill', 'project', ?2, 'parser::resolve_token', 'published', 1)",
            params![proj_a.to_string(), proj_other.to_string()],
        )?;
        // Workspaces avec chemins Unicode et accents combinés/multibytes
        tx.execute(
            "INSERT INTO workspaces(
                workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state,
                revision, created_at_ms, updated_at_ms
             ) VALUES
                ('ws-unicode-jp', ?1, 'git_worktree', NULL, '/repos/日本語/モジュール/src_λ', NULL, 'active', 1, ?2, ?2),
                ('ws-hidden-other', ?3, 'git_worktree', NULL, '/repos/other/parser::resolve_token', NULL, 'active', 1, ?2, ?2)",
            params![proj_a.to_string(), ts, proj_other.to_string()],
        )?;
        Ok(())
    })?;

    // Manifeste de corpus avec positions UTF-8 (octet) et UTF-16 exactes sur symboles Unicode
    let unicode_line = "/* café λ */ pub fn résoudre_données_λ(clé: &str) -> Result<(), 错误>";
    let utf8_byte_offset = unicode_line
        .find("résoudre_données_λ")
        .ok_or("symbole Unicode absent")?;
    let prefix_str = unicode_line
        .get(..utf8_byte_offset)
        .ok_or("préfixe UTF-8 invalide")?;
    let utf16_offset = prefix_str.encode_utf16().count();
    let utf8_end = utf8_byte_offset + "résoudre_données_λ".len();
    if utf8_byte_offset == utf16_offset {
        return Err("le préfixe multibyte devait distinguer offset octet UTF-8 et UTF-16".into());
    }
    let unicode_span_manifest = json!({
        "schema_version": 1,
        "corpus": "f009-006-known-refs",
        "positions": [
            {
                "symbol": "café::résoudre_données_λ",
                "file": "src/日本語/モジュール/mod.rs",
                "line": 1,
                "utf8_byte_span": [utf8_byte_offset, utf8_end],
                "utf16_unit_start": utf16_offset,
                "ambiguities": ["skill:project:parser::resolve_token", "skill:global:parser::resolve_token"],
                "cfg_profile": {"target_os": "macos", "feature": "tls"}
            }
        ],
        "gaps": ["conditional_windows_branch_unindexed"]
    });
    let manifest_hash_1 = seed_live_manifest_object(&store, "snap-u1", &unicode_span_manifest)?;

    // Refus explicite si le manifeste CAS n'existe pas en état live
    let missing_manifest_hash = Sha256Digest::from_bytes(b"manifest-absent");
    let err_missing_manifest = store
        .rebuild_index(RebuildIndexRequest {
            command: know_cmd(auth, 1)?,
            project_id: proj_a,
            snapshot_id: "snap-missing-manifest".to_owned(),
            source_kind: SourceSnapshotKind::GitSnapshot,
            source_ref: "refs/heads/main@0000".to_owned(),
            content_digest: "sha256:bad".to_owned(),
            source_generation: 1,
            consistency: SourceSnapshotConsistency::GitTreeCoherent,
            manifest_object_hash: Some(missing_manifest_hash),
            policy_revision: Revision::new(1),
            retained_until_ms: None,
            generation_id: "gen-bad".to_owned(),
            index_db_relpath: "indexes/f009-006/bad.sqlite".to_owned(),
            analyzer_profile: json!({"cfg": "missing"}),
            workspace_id: None,
            expected_active_generation_revision: Some(Revision::INITIAL),
        })
        .err()
        .ok_or("manifest_object_hash absent devait être refusé")?;
    assert_eq!(
        err_missing_manifest.error_code(),
        ErrorCode::ContractViolation
    );

    // Génération 1 : profil conditionnel macOS/tls + manifeste Unicode exact
    let res_g1 = store.rebuild_index(RebuildIndexRequest {
        command: know_cmd(auth, 2)?,
        project_id: proj_a,
        snapshot_id: "snap-u1".to_owned(),
        source_kind: SourceSnapshotKind::GitSnapshot,
        source_ref: "refs/heads/main@cfg_tls_résoudre_données_λ".to_owned(),
        content_digest: "sha256:u1".to_owned(),
        source_generation: 1,
        consistency: SourceSnapshotConsistency::GitTreeCoherent,
        manifest_object_hash: Some(manifest_hash_1),
        policy_revision: Revision::new(1),
        retained_until_ms: None,
        generation_id: "gen-cfg-tls".to_owned(),
        index_db_relpath: "indexes/f009-006/tls.sqlite".to_owned(),
        analyzer_profile: json!({
            "language": "rust",
            "cfg": ["unix", "feature=\"tls\""],
            "coverage_gaps": ["conditional_windows_branch_unindexed"]
        }),
        workspace_id: Some("ws-unicode-jp".to_owned()),
        expected_active_generation_revision: Some(Revision::INITIAL),
    })?;
    assert_eq!(res_g1.generation.state, IndexGenerationState::Active);
    assert_eq!(res_g1.snapshot.manifest_object_hash, Some(manifest_hash_1));
    let stored_snap = store.get_snapshot("snap-u1")?;
    assert_eq!(
        stored_snap.source_ref,
        "refs/heads/main@cfg_tls_résoudre_données_λ"
    );
    let manifest_bytes = store.read_verified_object_bytes(manifest_hash_1)?;
    let decoded_manifest: Value = serde_json::from_slice(&manifest_bytes)?;
    assert_eq!(decoded_manifest, unicode_span_manifest);

    // Recherche ambiguë (`parser::resolve_token`) : retourne les deux portées du projet autorisé
    // SANS fuiter proj_other et SANS inventer de preuve sur `registry_entries`.
    let amb_res = store.search_knowledge(SearchKnowledgeQuery {
        project_id: proj_a,
        query: "parser::resolve_token".to_owned(),
        entity_kinds: vec![KnowledgeEntityKind::RegistryEntry],
        required_freshness: RequiredFreshness::Current,
        limit: Some(20),
        opaque_cursor: None,
    })?;
    assert_eq!(amb_res.coverage_status, KnowledgeCoverageStatus::Complete);
    assert_eq!(amb_res.items.len(), 2);
    let scopes: Vec<&str> = amb_res
        .items
        .iter()
        .map(|it| it.access_scope.as_str())
        .collect();
    assert!(scopes.contains(&"global"));
    assert!(scopes.contains(&format!("project:{proj_a}").as_str()));
    assert!(!scopes.contains(&format!("project:{proj_other}").as_str()));
    for entry in &amb_res.items {
        assert_eq!(entry.digest, None);
        assert_eq!(entry.observed_at_ms, None);
        assert_eq!(entry.consistency, None);
        assert_eq!(entry.method, None);
    }

    // Recherche Unicode (`RÉSOUDRE_DONNÉES_Λ` insensible à la casse Unicode via to_lowercase)
    let uni_res = store.search_knowledge(SearchKnowledgeQuery {
        project_id: proj_a,
        query: "RÉSOUDRE_DONNÉES_Λ".to_owned(),
        entity_kinds: vec![],
        required_freshness: RequiredFreshness::Current,
        limit: Some(20),
        opaque_cursor: None,
    })?;
    assert!(
        uni_res.items.iter().any(|it| {
            it.entity_kind == KnowledgeEntityKind::SourceSnapshot
                && it.entity_id == "snap-u1"
                && it.consistency.as_deref() == Some("git_tree_coherent")
                && it.method.as_deref() == Some("index_generation:gen-cfg-tls")
                && it.digest.as_deref() == Some("sha256:u1")
        }),
        "snapshot Unicode attendu avec méthode et cohérence exactes : {:?}",
        uni_res.items
    );
    assert!(
        uni_res
            .items
            .iter()
            .any(|it| it.entity_kind == KnowledgeEntityKind::RegistryEntry
                && it.reference == "café::résoudre_données_λ")
    );

    // Génération 2 : changement de configuration conditionnelle -> gen-cfg-tls devient `previous`
    let res_g2 = store.rebuild_index(RebuildIndexRequest {
        command: know_cmd(auth, 3)?,
        project_id: proj_a,
        snapshot_id: "snap-u2".to_owned(),
        source_kind: SourceSnapshotKind::FileSnapshot,
        source_ref: "dir/日本語/no_default_features".to_owned(),
        content_digest: "sha256:u2".to_owned(),
        source_generation: 2,
        consistency: SourceSnapshotConsistency::AtomicFsCoherent,
        manifest_object_hash: None,
        policy_revision: Revision::new(1),
        retained_until_ms: None,
        generation_id: "gen-cfg-minimal".to_owned(),
        index_db_relpath: "indexes/f009-006/minimal.sqlite".to_owned(),
        analyzer_profile: json!({
            "language": "rust",
            "cfg": ["not(feature=\"tls\")"],
            "coverage_gaps": []
        }),
        workspace_id: Some("ws-unicode-jp".to_owned()),
        expected_active_generation_revision: Some(Revision::new(1)),
    })?;
    assert_eq!(
        res_g2.previous_generation_id.as_deref(),
        Some("gen-cfg-tls")
    );
    assert_eq!(
        res_g2.generation.analyzer_profile,
        json!({
            "language": "rust",
            "cfg": ["not(feature=\"tls\")"],
            "coverage_gaps": []
        })
    );

    // Un snapshot plus récent non encore indexé rend l'index `Stale` et expose la lacune
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO source_snapshots(
                snapshot_id, project_id, source_kind, source_ref, content_digest, generation,
                consistency, manifest_object_hash, policy_revision, revision, observed_at_ms,
                retained_until_ms, state
             ) VALUES('snap-u3-unindexed', ?1, 'file_snapshot', 'dir/日本語/dirty_unverified', 'sha256:u3', 3, 'unverified', NULL, 1, 1, ?2, NULL, 'live')",
            params![proj_a.to_string(), now.as_i64() + 10],
        )?;
        Ok(())
    })?;

    let err_stale = store
        .search_knowledge(SearchKnowledgeQuery {
            project_id: proj_a,
            query: "dirty_unverified".to_owned(),
            entity_kinds: vec![],
            required_freshness: RequiredFreshness::Current,
            limit: Some(20),
            opaque_cursor: None,
        })
        .err()
        .ok_or("IndexStale exigé lorsque snap-u3-unindexed dépasse la génération active")?;
    assert_eq!(err_stale.error_code(), ErrorCode::ResourceBusy);
    assert_eq!(err_stale.reason_code(), Some(ReasonCode::IndexStale));

    let partial = store.search_knowledge(SearchKnowledgeQuery {
        project_id: proj_a,
        query: "dirty_unverified".to_owned(),
        entity_kinds: vec![],
        required_freshness: RequiredFreshness::CurrentOrExplicitlyPartial,
        limit: Some(20),
        opaque_cursor: None,
    })?;
    assert_eq!(partial.freshness.status, KnowledgeFreshnessStatus::Stale);
    assert_eq!(partial.coverage_status, KnowledgeCoverageStatus::Stale);
    assert_eq!(
        partial.freshness.active_snapshot_id.as_deref(),
        Some("snap-u2")
    );
    assert_eq!(
        partial.freshness.latest_live_snapshot_id.as_deref(),
        Some("snap-u3-unindexed")
    );
    assert!(
        !partial.limitations.is_empty(),
        "les lacunes doivent être publiées explicitement : {:?}",
        partial.limitations
    );
    let unindexed_hit = partial
        .items
        .iter()
        .find(|it| it.entity_id == "snap-u3-unindexed")
        .ok_or("snap-u3-unindexed attendu dans la recherche partielle")?;
    assert_eq!(unindexed_hit.consistency.as_deref(), Some("unverified"));
    assert_eq!(
        unindexed_hit.method.as_deref(),
        Some("source_snapshot:file_snapshot")
    );

    store.shutdown()?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet d'intégration T-F009-007 (découverte inter-missions, branches non mergées et ACL)"
)]
fn t_f009_007_cross_mission_unmerged_synonymous_helper_acl_and_ownership() -> TestResult {
    // Découverte inter-missions / branches non mergées d'un helper synonymique, distinction entre
    // découverte dans le graphe/index et disponibilité effective dans le worktree demandeur,
    // identification du propriétaire producteur, et étanchéité ACL stricte entre projets.
    let dir = local_test_dir("f009-007-cross-mission")?;
    let store = UnleashStore::open(StoreConfig::new(dir.path()))?;
    let auth = store.active_authority_generation()?;
    let proj_allowed = ProjectId::from_u128(0xF009_0701);
    let proj_forbidden = ProjectId::from_u128(0xF009_0702);
    let mission_producer = MissionId::from_u128(0xF009_0711);
    let mission_consumer = MissionId::from_u128(0xF009_0712);
    let mission_other = MissionId::from_u128(0xF009_0721);
    let evidence_ok = EvidenceId::from_u128(0xF009_0731);

    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let ts = now.as_i64();
        tx.execute(
            "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES('p-u1', 'user', 'uid:1000', 'active', ?1)",
            [ts],
        )?;
        tx.execute(
            "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms)
             VALUES(?1, 'Projet Autorisé', 1, 'active', 1, ?2),
                   (?3, 'Projet Confidentiel Interdit', 1, 'active', 1, ?2)",
            params![proj_allowed.to_string(), ts, proj_forbidden.to_string()],
        )?;
        for (mid, pid) in [
            (mission_producer, proj_allowed),
            (mission_consumer, proj_allowed),
            (mission_other, proj_forbidden),
        ] {
            tx.execute(
                "INSERT INTO missions(
                    mission_id, project_id, owner_kind, owner_user_id, completion_policy, state,
                    revision
                 ) VALUES(?1, ?2, 'user', 'p-u1', 'mechanical', 'active', 1)",
                params![mid.to_string(), pid.to_string()],
            )?;
        }
        tx.execute(
            "INSERT INTO worktrees(
                worktree_id, project_id, repo_id, canonical_path, state, revision, created_at_ms
             ) VALUES
                ('wt-alpha', ?1, 'repo-core', '/srv/wt-alpha-unmerged', 'active', 1, ?3),
                ('wt-beta', ?1, 'repo-core', '/srv/wt-beta-consumer', 'active', 1, ?3),
                ('wt-forbidden', ?2, 'repo-secret', '/srv/wt-forbidden-secret', 'active', 1, ?3)",
            params![proj_allowed.to_string(), proj_forbidden.to_string(), ts],
        )?;
        tx.execute(
            "INSERT INTO workspaces(
                workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state,
                revision, created_at_ms, updated_at_ms
             ) VALUES
                ('ws-alpha-helper', ?1, 'git_worktree', 'wt-alpha', '/srv/wt-alpha-unmerged/helpers/normalize_rfc8785', NULL, 'active', 1, ?3, ?3),
                ('ws-alpha-retired', ?1, 'git_worktree', NULL, '/srv/wt-retired/helpers/normalize_rfc8785', NULL, 'retired', 1, ?3, ?3),
                ('ws-beta-consumer', ?1, 'git_worktree', 'wt-beta', '/srv/wt-beta-consumer/src', NULL, 'active', 1, ?3, ?3),
                ('ws-forbidden-helper', ?2, 'git_worktree', 'wt-forbidden', '/srv/wt-forbidden-secret/helpers/normalize_rfc8785_secret', NULL, 'active', 1, ?3, ?3)",
            params![proj_allowed.to_string(), proj_forbidden.to_string(), ts],
        )?;
        tx.execute(
            "INSERT INTO registry_entries(entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
             VALUES
                ('skill', 'project', ?1, 'canonicalize-json-helper', 'published', 1),
                ('skill', 'project', ?2, 'secret-normalize_rfc8785-forbidden', 'published', 1)",
            params![proj_allowed.to_string(), proj_forbidden.to_string()],
        )?;
        let ev_hash = Sha256Digest::from_bytes(b"helper-branch-ready");
        tx.execute(
            "INSERT INTO object_records(
                object_hash, object_generation, relative_path, byte_length, media_type, state,
                created_at_ms
             ) VALUES(?1, 1, 'objects/ev-helper', 64, 'application/json', 'live', ?2)",
            params![ev_hash.as_prefixed_str(), ts],
        )?;
        tx.execute(
            "INSERT INTO evidence(
                evidence_id, kind, action_id, run_id, snapshot_ref, object_hash, producer_id,
                observed_at_ms, schema_version, availability
             ) VALUES(?1, 'observation', NULL, NULL, 'refs/heads/feat/normalize_rfc8785', ?2, 'p-u1', ?3, 1, 'available')",
            params![evidence_ok.to_string(), ev_hash.as_prefixed_str(), ts],
        )?;
        Ok(())
    })?;

    // Indexer la branche non mergée du producteur dans proj_allowed ET le dépôt interdit dans proj_forbidden
    store.rebuild_index(RebuildIndexRequest {
        command: know_cmd(auth, 10)?,
        project_id: proj_allowed,
        snapshot_id: "snap-branch-alpha".to_owned(),
        source_kind: SourceSnapshotKind::GitSnapshot,
        source_ref: "refs/heads/feat/normalize_rfc8785@aaaa1111".to_owned(),
        content_digest: "sha256:branchalpha".to_owned(),
        source_generation: 1,
        consistency: SourceSnapshotConsistency::GitTreeCoherent,
        manifest_object_hash: None,
        policy_revision: Revision::new(1),
        retained_until_ms: None,
        generation_id: "gen-allowed-1".to_owned(),
        index_db_relpath: "indexes/allowed/gen1.sqlite".to_owned(),
        analyzer_profile: json!({"unmerged_branches": ["refs/heads/feat/normalize_rfc8785"]}),
        workspace_id: Some("ws-alpha-helper".to_owned()),
        expected_active_generation_revision: Some(Revision::INITIAL),
    })?;
    store.rebuild_index(RebuildIndexRequest {
        command: know_cmd(auth, 11)?,
        project_id: proj_forbidden,
        snapshot_id: "snap-secret-forb".to_owned(),
        source_kind: SourceSnapshotKind::GitSnapshot,
        source_ref: "refs/heads/feat/normalize_rfc8785_secret@ffff9999".to_owned(),
        content_digest: "sha256:branchforb".to_owned(),
        source_generation: 1,
        consistency: SourceSnapshotConsistency::GitTreeCoherent,
        manifest_object_hash: None,
        policy_revision: Revision::new(1),
        retained_until_ms: None,
        generation_id: "gen-forbidden-1".to_owned(),
        index_db_relpath: "indexes/forbidden/gen1.sqlite".to_owned(),
        analyzer_profile: json!({"unmerged_branches": ["refs/heads/feat/normalize_rfc8785_secret"]}),
        workspace_id: Some("ws-forbidden-helper".to_owned()),
        expected_active_generation_revision: Some(Revision::INITIAL),
    })?;

    // Enregistrer la dépendance inter-missions entre producteur (branche non mergée) et consommateur
    let dep = store.request_dependency(RequestDependencyRequest {
        command: know_cmd(auth, 12)?,
        dependency_id: "dep-helper-unmerged".to_owned(),
        project_id: proj_allowed,
        producer_mission_id: mission_producer,
        consumer_mission_id: mission_consumer,
        expected_resource_ref: "helper:normalize_rfc8785".to_owned(),
        condition: json!({
            "kind": "unmerged_branch_helper",
            "branch": "refs/heads/feat/normalize_rfc8785",
            "merged": false,
            "producer_worktree": "wt-alpha"
        }),
        state: DependencyEdgeState::Pending,
        satisfied_evidence_id: None,
        expected_revision: Revision::INITIAL,
    })?;
    assert_eq!(dep.dependency.producer_mission_id, mission_producer);
    assert_eq!(dep.dependency.consumer_mission_id, mission_consumer);

    // SearchKnowledge sur `proj_allowed` découvre l'espace et la branche non mergée tout en
    // isolant totalement les entités de `proj_forbidden`.
    let search_allowed = store.search_knowledge(SearchKnowledgeQuery {
        project_id: proj_allowed,
        query: "normalize_rfc8785".to_owned(),
        entity_kinds: vec![],
        required_freshness: RequiredFreshness::Current,
        limit: Some(50),
        opaque_cursor: None,
    })?;
    assert_eq!(
        search_allowed.coverage_status,
        KnowledgeCoverageStatus::Complete
    );
    assert!(
        search_allowed
            .items
            .iter()
            .any(|it| it.entity_id == "ws-alpha-helper" && it.state == "active")
    );
    assert!(
        search_allowed
            .items
            .iter()
            .any(|it| it.entity_id == "ws-alpha-retired" && it.state == "retired")
    );
    assert!(
        search_allowed
            .items
            .iter()
            .any(|it| it.entity_id == "snap-branch-alpha")
    );
    assert!(
        !search_allowed
            .items
            .iter()
            .any(|it| it.entity_id.contains("forbidden")
                || it.reference.contains("secret")
                || it.access_scope.contains(&proj_forbidden.to_string())),
        "fuite ACL cross-projet interdite : {:?}",
        search_allowed.items
    );

    // Distinction découverte vs disponibilité courante dans le worktree consommateur :
    // `list_workspaces` expose `wt-alpha` vs `wt-beta`, et `list_dependencies` relie le candidat
    // découvert à sa mission propriétaire et à l'état `Pending` (non encore fusionné/satisfait).
    let deps_consumer = store.list_dependencies(ListDependenciesQuery {
        project_id: proj_allowed,
        producer_mission_id: None,
        consumer_mission_id: Some(mission_consumer),
        state: None,
        limit: Some(10),
        opaque_cursor: None,
    })?;
    assert_eq!(deps_consumer.items.len(), 1);
    let consumer_dep = deps_consumer.items.first().ok_or("dépendance attendue")?;
    assert_eq!(consumer_dep.state, DependencyEdgeState::Pending);
    assert_eq!(consumer_dep.producer_mission_id, mission_producer);

    let ws_active = store.list_workspaces(ListWorkspacesQuery {
        project_id: proj_allowed,
        kind: Some(WorkspaceKind::GitWorktree),
        state: Some(WorkspaceState::Active),
        limit: Some(10),
        opaque_cursor: None,
    })?;
    let producer_ws = ws_active
        .items
        .iter()
        .find(|w| w.workspace_id == "ws-alpha-helper")
        .ok_or("workspace producteur actif attendu")?;
    let consumer_ws = ws_active
        .items
        .iter()
        .find(|w| w.workspace_id == "ws-beta-consumer")
        .ok_or("workspace consommateur actif attendu")?;
    assert_ne!(producer_ws.worktree_id, consumer_ws.worktree_id);
    assert_eq!(
        producer_ws.active_snapshot_id.as_deref(),
        Some("snap-branch-alpha")
    );
    assert_eq!(consumer_ws.active_snapshot_id, None);

    // Le passage à `Satisfied` exige une preuve disponible puis reste immutable.
    let err_no_ev = store
        .request_dependency(RequestDependencyRequest {
            command: know_cmd(auth, 13)?,
            dependency_id: "dep-helper-unmerged".to_owned(),
            project_id: proj_allowed,
            producer_mission_id: mission_producer,
            consumer_mission_id: mission_consumer,
            expected_resource_ref: "helper:normalize_rfc8785".to_owned(),
            condition: dep.dependency.condition.clone(),
            state: DependencyEdgeState::Satisfied,
            satisfied_evidence_id: None,
            expected_revision: dep.dependency.revision,
        })
        .err()
        .ok_or("Satisfied sans preuve devait échouer")?;
    assert_eq!(
        err_no_ev.reason_code(),
        Some(ReasonCode::EvidenceUnavailable)
    );

    let sat = store.request_dependency(RequestDependencyRequest {
        command: know_cmd(auth, 14)?,
        dependency_id: "dep-helper-unmerged".to_owned(),
        project_id: proj_allowed,
        producer_mission_id: mission_producer,
        consumer_mission_id: mission_consumer,
        expected_resource_ref: "helper:normalize_rfc8785".to_owned(),
        condition: dep.dependency.condition,
        state: DependencyEdgeState::Satisfied,
        satisfied_evidence_id: Some(evidence_ok),
        expected_revision: dep.dependency.revision,
    })?;
    assert_eq!(sat.dependency.state, DependencyEdgeState::Satisfied);
    assert_eq!(sat.dependency.satisfied_evidence_id, Some(evidence_ok));

    // ACL cross-projet sur AttachDiscoveryReceipt et refus fermé DiscoverResources(include_unmerged=true)
    let forbidden_disc =
        seed_discovery_receipt_with_details(&store, auth, proj_forbidden, "forb-acl", 7, 600_000)?;
    let err_acl = store
        .attach_discovery_receipt(AttachDiscoveryReceiptRequest {
            command: know_cmd(auth, 15)?,
            use_id: "use-cross-proj".to_owned(),
            discovery_receipt_id: forbidden_disc,
            project_id: proj_allowed,
            use_kind: DiscoveryUseKind::Authorization,
            predecessor_use_id: None,
            action_id: None,
            target_kind: "workspace".to_owned(),
            target_id: "ws-alpha-helper".to_owned(),
            target_version: None,
            target_digest: None,
            before_cursor: None,
            after_cursor: None,
        })
        .err()
        .ok_or("reçu cross-projet devait être rejeté")?;
    assert_eq!(err_acl.error_code(), ErrorCode::ScopeDenied);
    assert_eq!(
        err_acl.reason_code(),
        Some(ReasonCode::DiscoveryOriginMismatch)
    );

    // Vérifier aussi que DiscoverResources refuse fail-closed `include_unmerged: true`
    let actor = ActorId::new("uid:1000")?;
    let intent_id = Uuid::from_u128(0xF009_0740);
    let intent_payload = json!({
        "category": "technical_resource",
        "objective": "Tester refus include_unmerged sur DiscoverResources",
        "mission_id": null,
        "constraints": [],
        "deadline_at": null,
    });
    let intent_out = store.commit_command(CommitCommandRequest {
        actor_id: actor.clone(),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xF009_0741),
            command_id: CommandId::from_u128(0xF009_0741),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(proj_allowed),
            aggregate_id: intent_id,
            expected_revision: Revision::INITIAL,
            command_type: "DeclareWorkIntent".to_owned(),
            payload: serde_json::from_value(intent_payload.clone())?,
        },
        target_aggregate: AggregateKind::DiscoveryIntent,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::DeclareWorkIntent(Box::new(serde_json::from_value(
            intent_payload,
        )?)),
        events: Vec::new(),
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    })?;
    let intent_rev = match intent_out {
        CommitOutcome::Committed(r) | CommitOutcome::IdempotentReplay(r) => r.new_revision,
    };
    let q_id = Uuid::from_u128(0xF009_0742);
    let unmerged_query = json!({
        "intent_id": intent_id,
        "intent_revision": intent_rev,
        "resource_kinds": ["technical_resource"],
        "query": "normalize_rfc8785",
        "scope": {
            "project_id": proj_allowed,
            "repo_ids": [],
            "source_binding_ids": [],
            "registry_scopes": ["project"],
        },
        "consumer_context_ref": null,
        "include_unmerged": true,
        "required_freshness": "current",
        "limit": 20,
    });
    let parsed_q: DiscoverResourcesPayload = serde_json::from_value(unmerged_query.clone())?;
    let err_unmerged = store
        .commit_command(CommitCommandRequest {
            actor_id: actor,
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0xF009_0743),
                command_id: CommandId::from_u128(0xF009_0743),
                authority_generation: auth,
                actor_ref: None,
                project_id: Some(proj_allowed),
                aggregate_id: q_id,
                expected_revision: Revision::INITIAL,
                command_type: "DiscoverResources".to_owned(),
                payload: serde_json::from_value(unmerged_query)?,
            },
            target_aggregate: AggregateKind::DiscoveryQuery,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(discovery_query_result_ref(q_id)),
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::DiscoverResources(Box::new(parsed_q)),
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
        .err()
        .ok_or("DiscoverResources(include_unmerged=true) devait être refusé")?;
    assert_eq!(err_unmerged.error_code(), ErrorCode::CapabilityDenied);
    assert_eq!(
        err_unmerged.reason_code(),
        Some(ReasonCode::CapabilityUnavailable)
    );

    store.shutdown()?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet d'intégration T-F009-012 (bornes WAL/queue/curseur, lecteur bloqué et disque plein)"
)]
fn t_f009_012_bounded_admission_giant_payloads_stalled_reader_and_disk_full() -> TestResult {
    // Bornes mémoire/WAL/file/délais du moteur de connaissances : distinction stricte entre
    // projet absent (`NotFound`), index indisponible (`Unavailable` + limites), recherche vide
    // légitime (`Complete` avec `items == []`), curseur/limite invalides, croissance WAL géante,
    // file writer bornée sous contention (`Backpressure`), neutralisation d'un lecteur bloqué
    // (> read_timeout 5s), espace disque bas (< 1 GiB) et vrai `SQLITE_FULL`.
    let dir = local_test_dir("f009-012-bounds")?;
    let clock = Arc::new(ManualClock::default());
    let ids = Arc::new(DeterministicIdGenerator::new(0xF009_1200));
    let disk_probe = Arc::new(FixedDiskSpaceProbe::new(DEFAULT_MIN_FREE_SPACE_BYTES * 8));
    let ctrl = CutpointController::new();

    let mut cfg = StoreConfig::new(dir.path());
    cfg.writer_queue_capacity = 2;
    cfg.max_tx_wal_growth_bytes = 256 * 1024;
    cfg.clock = Arc::clone(&clock) as Arc<dyn unleash_domain::ClockPort>;
    cfg.monotonic_clock = Arc::new(ClockAdapter(Arc::clone(&clock)));
    cfg.id_generator = ids;
    cfg.disk_space_probe = disk_probe.clone();
    cfg.cutpoints = Arc::new(CutpointAdapter(ctrl.clone()));

    let store = Arc::new(UnleashStore::open(cfg)?);
    let auth = store.active_authority_generation()?;
    let proj_ok = ProjectId::from_u128(0xF009_1201);
    let proj_missing = ProjectId::from_u128(0xF009_1299);

    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let ts = now.as_i64();
        tx.execute(
            "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES('p-u1', 'user', 'uid:1000', 'active', ?1)",
            [ts],
        )?;
        tx.execute(
            "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms)
             VALUES(?1, 'Bornes F009-012', 1, 'active', 1, ?2)",
            params![proj_ok.to_string(), ts],
        )?;
        Ok(())
    })?;

    // 1. Distinctions projet absent vs index indisponible vs limites hors plage vs recherche vide
    let err_missing_proj = store
        .search_knowledge(SearchKnowledgeQuery {
            project_id: proj_missing,
            query: String::new(),
            entity_kinds: vec![],
            required_freshness: RequiredFreshness::CurrentOrExplicitlyPartial,
            limit: Some(10),
            opaque_cursor: None,
        })
        .err()
        .ok_or("projet absent devait retourner NotFound")?;
    assert_eq!(err_missing_proj.error_code(), ErrorCode::NotFoundOrHidden);

    let unavail = store.search_knowledge(SearchKnowledgeQuery {
        project_id: proj_ok,
        query: String::new(),
        entity_kinds: vec![],
        required_freshness: RequiredFreshness::CurrentOrExplicitlyPartial,
        limit: Some(10),
        opaque_cursor: None,
    })?;
    assert_eq!(
        unavail.coverage_status,
        KnowledgeCoverageStatus::Unavailable
    );
    assert!(!unavail.limitations.is_empty());

    for bad_limit in [Some(0), Some(MAX_KNOWLEDGE_PAGE_SIZE + 1)] {
        let err = store
            .search_knowledge(SearchKnowledgeQuery {
                project_id: proj_ok,
                query: String::new(),
                entity_kinds: vec![],
                required_freshness: RequiredFreshness::CurrentOrExplicitlyPartial,
                limit: bad_limit,
                opaque_cursor: None,
            })
            .err()
            .ok_or("limit hors borne devait être refusée")?;
        assert_eq!(err.error_code(), ErrorCode::InvalidArgument);
    }
    let giant_cursor = format!("p_{}", "1".repeat(520));
    for bad_cursor in ["", "invalid", "p_not_int", giant_cursor.as_str()] {
        let err = store
            .search_knowledge(SearchKnowledgeQuery {
                project_id: proj_ok,
                query: String::new(),
                entity_kinds: vec![],
                required_freshness: RequiredFreshness::CurrentOrExplicitlyPartial,
                limit: Some(10),
                opaque_cursor: Some(bad_cursor.to_owned()),
            })
            .err()
            .ok_or("curseur invalide ou surdimensionné devait être refusé")?;
        assert_eq!(err.error_code(), ErrorCode::InvalidArgument);
    }

    // Index valide gen-1
    let g1 = store.rebuild_index(RebuildIndexRequest {
        command: know_cmd(auth, 100)?,
        project_id: proj_ok,
        snapshot_id: "snap-bounds-1".to_owned(),
        source_kind: SourceSnapshotKind::FileSnapshot,
        source_ref: "src/main.rs".to_owned(),
        content_digest: "sha256:bounds1".to_owned(),
        source_generation: 1,
        consistency: SourceSnapshotConsistency::AtomicFsCoherent,
        manifest_object_hash: None,
        policy_revision: Revision::new(1),
        retained_until_ms: None,
        generation_id: "gen-bounds-1".to_owned(),
        index_db_relpath: "indexes/bounds/g1.sqlite".to_owned(),
        analyzer_profile: json!({"rust": "1.94.1"}),
        workspace_id: None,
        expected_active_generation_revision: Some(Revision::INITIAL),
    })?;
    assert_eq!(g1.generation.state, IndexGenerationState::Active);

    // Recherche légitime sans correspondance -> `Complete`, `items` vide, `limitations` vide
    let empty_ok = store.search_knowledge(SearchKnowledgeQuery {
        project_id: proj_ok,
        query: "symbole_inexistant_999".to_owned(),
        entity_kinds: vec![],
        required_freshness: RequiredFreshness::Current,
        limit: Some(10),
        opaque_cursor: None,
    })?;
    assert_eq!(empty_ok.coverage_status, KnowledgeCoverageStatus::Complete);
    assert!(empty_ok.items.is_empty());
    assert!(empty_ok.limitations.is_empty());

    // 2. Fichier / profil d'index géant dépassant `max_tx_wal_growth_bytes` (256 KiB) -> `TxWalGrowthExceeded`
    let giant_blob = "X".repeat(600 * 1024);
    let err_giant = store
        .rebuild_index(RebuildIndexRequest {
            command: know_cmd(auth, 101)?,
            project_id: proj_ok,
            snapshot_id: "snap-giant".to_owned(),
            source_kind: SourceSnapshotKind::FileSnapshot,
            source_ref: "src/giant_generated.rs".to_owned(),
            content_digest: "sha256:giant".to_owned(),
            source_generation: 2,
            consistency: SourceSnapshotConsistency::Unverified,
            manifest_object_hash: None,
            policy_revision: Revision::new(1),
            retained_until_ms: None,
            generation_id: "gen-giant".to_owned(),
            index_db_relpath: "indexes/bounds/giant.sqlite".to_owned(),
            analyzer_profile: json!({"giant_payload": giant_blob}),
            workspace_id: None,
            expected_active_generation_revision: Some(Revision::new(1)),
        })
        .err()
        .ok_or("profil géant devait dépasser max_tx_wal_growth_bytes")?;
    assert!(matches!(err_giant, StoreError::TxWalGrowthExceeded { .. }));
    assert_eq!(err_giant.error_code(), ErrorCode::InvalidArgument);
    assert_eq!(
        err_giant.reason_code(),
        Some(ReasonCode::SchemaLimitExceeded)
    );
    assert!(store.get_snapshot("snap-giant").is_err());

    // 3. Espace disque bas (< 1 GiB) -> StorageLowSpace avant mutation de l'index actif
    disk_probe.set_bytes(DEFAULT_MIN_FREE_SPACE_BYTES / 2);
    let err_low_space = store
        .rebuild_index(RebuildIndexRequest {
            command: know_cmd(auth, 102)?,
            project_id: proj_ok,
            snapshot_id: "snap-low-space".to_owned(),
            source_kind: SourceSnapshotKind::FileSnapshot,
            source_ref: "src/low_space.rs".to_owned(),
            content_digest: "sha256:low".to_owned(),
            source_generation: 2,
            consistency: SourceSnapshotConsistency::AtomicFsCoherent,
            manifest_object_hash: None,
            policy_revision: Revision::new(1),
            retained_until_ms: None,
            generation_id: "gen-low-space".to_owned(),
            index_db_relpath: "indexes/bounds/low.sqlite".to_owned(),
            analyzer_profile: json!({"rust": "1.94.1"}),
            workspace_id: None,
            expected_active_generation_revision: Some(Revision::new(1)),
        })
        .err()
        .ok_or("espace disque bas devait bloquer RebuildIndex")?;
    assert!(matches!(err_low_space, StoreError::StorageLowSpace { .. }));
    assert_eq!(err_low_space.error_code(), ErrorCode::ResourceBusy);
    assert_eq!(
        err_low_space.reason_code(),
        Some(ReasonCode::StorageLowSpace)
    );
    assert_eq!(err_low_space.retry_class(), RetryClass::AfterHumanDecision);
    assert!(store.get_snapshot("snap-low-space").is_err());
    disk_probe.set_bytes(DEFAULT_MIN_FREE_SPACE_BYTES * 8);

    // 4. Lecteur bloqué (analyseur ou lecteur lent) dépassant `read_timeout` (5s) -> neutralisé
    let held_reader = store.begin_held_reader()?;
    clock.advance(Duration::from_secs(6));
    let tick = store.run_wal_maintenance_tick()?;
    assert!(held_reader.is_aborted());
    assert!(held_reader.is_released());
    assert!(tick.expired_readers_terminated >= 1);

    // 5. Saturation bornée de la file writer (`writer_queue_capacity = 2`) sous blocage déterministe
    let barrier = ctrl.arm_barrier(Cutpoint::C1, Duration::from_secs(10));
    let actor = ActorId::new("uid:1000")?;
    let make_noop = |seq: u128| -> TestResult<CommitCommandRequest> {
        Ok(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0xF009_2000 + seq),
                command_id: CommandId::from_u128(0xF009_2000 + seq),
                authority_generation: auth,
                actor_ref: Some("uid:1000".to_owned()),
                project_id: None,
                aggregate_id: auth.as_uuid(),
                expected_revision: Revision::new(u64::try_from(seq)?),
                command_type: "NoopCommand".to_owned(),
                payload: serde_json::Map::new(),
            },
            target_aggregate: AggregateKind::Daemon,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::NoopDaemonBump,
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
    };

    let s1 = Arc::clone(&store);
    let r1 = make_noop(0)?;
    let t1 = std::thread::spawn(move || s1.commit_command(r1));
    barrier.wait_arrived(1, Duration::from_secs(5))?;

    // Remplir les 2 places exactes de la file d'attente pendant que le writer attend à C1
    let mut queued = Vec::new();
    for seq in 1_u128..=2 {
        let s = Arc::clone(&store);
        let r = make_noop(seq)?;
        queued.push(std::thread::spawn(move || s.commit_command(r)));
    }
    let fill_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while store.wal_telemetry().queue_depth < 2 && std::time::Instant::now() < fill_deadline {
        std::thread::yield_now();
    }
    assert_eq!(store.wal_telemetry().queue_depth, 2);
    // Attendre que la profondeur atteigne la capacité exacte de la file via sonde réelle sans sleep fixe
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut overflow_hit = false;
    while std::time::Instant::now() < deadline {
        let probe_res = store.rebuild_index(RebuildIndexRequest {
            command: know_cmd(auth, 109)?,
            project_id: proj_ok,
            snapshot_id: "snap-backpressure".to_owned(),
            source_kind: SourceSnapshotKind::FileSnapshot,
            source_ref: "src/bp.rs".to_owned(),
            content_digest: "sha256:bp".to_owned(),
            source_generation: 2,
            consistency: SourceSnapshotConsistency::AtomicFsCoherent,
            manifest_object_hash: None,
            policy_revision: Revision::new(1),
            retained_until_ms: None,
            generation_id: "gen-bp".to_owned(),
            index_db_relpath: "indexes/bounds/bp.sqlite".to_owned(),
            analyzer_profile: json!({"rust": "1.94.1"}),
            workspace_id: None,
            expected_active_generation_revision: Some(Revision::new(1)),
        });
        if let Err(StoreError::Backpressure { max_depth, .. }) = probe_res {
            assert_eq!(max_depth, 2);
            overflow_hit = true;
            break;
        }
        std::thread::yield_now();
    }
    barrier.release();
    t1.join().map_err(|_| "thread t1 panicked")??;
    for h in queued {
        let _ = h.join().map_err(|_| "queued writer panicked")?;
    }
    assert!(
        overflow_hit,
        "Backpressure devait refuser le débordement au-delà de writer_queue_capacity=2"
    );
    assert_eq!(store.daemon_state()?.mode, DaemonMode::Ready);
    Arc::into_inner(store)
        .ok_or("store encore partagé")?
        .shutdown()?;

    // 6. Vrai `SQLITE_FULL` sur base isolée sous `PRAGMA max_page_count` lors d'un RebuildIndex
    let dir_full = local_test_dir("f009-012-full")?;
    let full_store = UnleashStore::open(StoreConfig::new(dir_full.path()))?;
    let full_auth = full_store.active_authority_generation()?;
    full_store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms)
             VALUES(?1, 'Full Proj', 1, 'active', 1, ?2)",
            params![proj_ok.to_string(), now.as_i64()],
        )?;
        let page_count: i64 = tx.pragma_query_value(None, "page_count", |r| r.get(0))?;
        tx.pragma_update(None, "max_page_count", page_count)?;
        Ok(())
    })?;
    let err_full = full_store
        .rebuild_index(RebuildIndexRequest {
            command: know_cmd(full_auth, 200)?,
            project_id: proj_ok,
            snapshot_id: "snap-disk-full".to_owned(),
            source_kind: SourceSnapshotKind::FileSnapshot,
            source_ref: "src/disk_full.rs".to_owned(),
            content_digest: "sha256:full".to_owned(),
            source_generation: 1,
            consistency: SourceSnapshotConsistency::AtomicFsCoherent,
            manifest_object_hash: None,
            policy_revision: Revision::new(1),
            retained_until_ms: None,
            generation_id: "gen-disk-full".to_owned(),
            index_db_relpath: "indexes/full/g1.sqlite".to_owned(),
            analyzer_profile: json!({"large_meta": "Z".repeat(64 * 1024)}),
            workspace_id: None,
            expected_active_generation_revision: Some(Revision::INITIAL),
        })
        .err()
        .ok_or("SQLITE_FULL attendu sous max_page_count saturé")?;
    assert!(matches!(err_full, StoreError::StorageFull(_)));
    assert_eq!(err_full.error_code(), ErrorCode::InternalFailure);
    assert_eq!(err_full.reason_code(), Some(ReasonCode::StorageFull));
    assert_eq!(err_full.retry_class(), RetryClass::AfterHumanDecision);
    full_store.shutdown()?;
    Ok(())
}
