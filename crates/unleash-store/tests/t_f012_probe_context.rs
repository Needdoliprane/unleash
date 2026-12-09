// SPDX-License-Identifier: Apache-2.0
//! T-F012-009/014/018 : rattachement des manifestes et contexte de probe sans session.
#![expect(
    clippy::unwrap_used,
    reason = "Assertions et graphes relationnels synthétiques du banc SQLite"
)]

use unleash_domain::{Sha256Digest, TimestampMs};
use unleash_protocol::{SetProviderProfilePayload, canonical_sha256, canonicalize_to_vec};
use unleash_store::{
    PrepareObjectRequest, ProviderProfileConfiguration, PublishObjectReferenceRequest, StoreConfig,
    StoreError, UnleashStore, WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

fn manifests(store: &UnleashStore) -> Vec<Vec<rusqlite::types::Value>> {
    store
        .read_snapshot(|conn, _| {
            let mut statement =
                conn.prepare("SELECT * FROM model_call_manifests ORDER BY manifest_id")?;
            let count = statement.column_count();
            let rows = statement.query_map([], |row| {
                (0..count)
                    .map(|index| row.get(index))
                    .collect::<Result<Vec<_>, _>>()
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap()
}

fn seed_session_context(store: &UnleashStore, hash: Sha256Digest, name: &'static str) {
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            let agent = format!("{name}-agent");
            let session = format!("{name}-session");
            let context = format!("{name}-context");
            tx.execute(
                "INSERT INTO agents (agent_id, level, state, revision)
                 VALUES (?1, 'N', 'eligible', 0)",
                [&agent],
            )?;
            tx.execute(
                "INSERT INTO sessions (session_id, agent_id, revision, state, created_at_ms)
                 VALUES (?1, ?2, 0, 'open', ?3)",
                rusqlite::params![session, agent, now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO context_manifests
                 (manifest_id, session_id, base_session_revision, content_hash,
                  schema_version, created_at_ms)
                 VALUES (?1, ?2, 0, ?3, 2, ?4)",
                rusqlite::params![context, session, hash.to_string(), now.as_i64()],
            )?;
            Ok(())
        })
        .unwrap();
}

fn seed_invocation_manifests(store: &UnleashStore) -> Sha256Digest {
    let hash = publish_fixture(store);
    seed_session_context(store, hash, "invocation");
    store
        .register_principal("probe-operator", "user", "probe-operator")
        .unwrap();
    let daemon = store.daemon_state().unwrap();
    store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
        tx.execute("INSERT INTO effective_bundles(bundle_hash,schema_version,role_version_id,requested_model_profile_version_id,allowed_model_policy_hash,initial_context_manifest_id,scope_id,scope_revision,content_object_hash) VALUES('invocation-bundle',1,'invocation-role','invocation-profile',?1,'invocation-context','global',0,?1)",[hash.to_string()])?;
        tx.execute("INSERT INTO command_receipts(actor_id,command_id,authority_generation,receipt_id,request_id,command_type,command_digest,aggregate_id,state,response_state,response_json,response_retained_until_ms,committed_at_ms) VALUES('probe-operator','invocation-command',?1,'invocation-receipt','invocation-request','TestProviderProfile',?2,'invocation-probe','accepted','full','{}',?3,?4)",rusqlite::params![daemon.authority_generation.to_string(),hash.to_string(),now.as_i64()+86_400_000,now.as_i64()])?;
        tx.execute("INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,event_ordinal,event_type,schema_version,actor_ref,actor_id,occurred_at_ms,recorded_at_ms,payload_json,payload_state,payload_hash,sensitivity,causation_kind,causation_id,causation_receipt_id,correlation_id) VALUES('invocation-event',?1,'invocation','invocation-invocation',1,0,'InvocationQueued',1,'probe-operator','probe-operator',?2,?2,'{}','full',?3,'restricted','command','invocation-receipt','invocation-receipt','invocation-command')",rusqlite::params![daemon.stream_id.to_string(),now.as_i64(),hash.to_string()])?;
        tx.execute("INSERT INTO invocations(invocation_id,agent_id,session_id,trigger_event_id,effective_bundle_hash,context_manifest_id,state,admission_class,revision,created_at_ms) VALUES('invocation-invocation','invocation-agent','invocation-session','invocation-event','invocation-bundle','invocation-context','running','work',1,?1)",[now.as_i64()])?;
        tx.execute("INSERT INTO invocation_attempts(attempt_id,invocation_id,ordinal,authority_generation,daemon_epoch,fence,state,started_at_ms) VALUES('invocation-attempt','invocation-invocation',1,?1,?2,1,'running',?3)",rusqlite::params![daemon.authority_generation.to_string(),i64::try_from(daemon.daemon_epoch.as_u64()).unwrap(),now.as_i64()])?;
        tx.execute("INSERT INTO actions(action_id,origin_kind,invocation_id,attempt_id,action_type,payload_hash,policy_revision,authority_generation,daemon_epoch,fence,state,reconcile_strategy,revision,created_at_ms) VALUES('invocation-action','invocation','invocation-invocation','invocation-attempt','model_dispatch',?1,0,?2,?3,1,'prepared','observe_then_decide',1,?4)",rusqlite::params![hash.to_string(),daemon.authority_generation.to_string(),i64::try_from(daemon.daemon_epoch.as_u64()).unwrap(),now.as_i64()])?;
        tx.execute("INSERT INTO model_calls(model_call_id,action_id,owner_kind,invocation_id,trigger_event_id,state,revision) VALUES('invocation-call','invocation-action','invocation','invocation-invocation','invocation-event','prepared',1)",[])?;
        tx.execute(
            "INSERT INTO model_call_manifests
             (manifest_id, model_call_id, manifest_kind, ordinal, parent_manifest_id,
              context_manifest_id, provider_id, resolved_model_id, capabilities_hash,
              allowed_model_policy_hash, request_payload_hash, usage_object_hash,
              result_object_hash, content_object_hash, created_at_ms, context_kind)
             VALUES
                 ('invocation-request-manifest', 'invocation-call', 'request', 1, NULL,
                  'invocation-context', 'provider-exact', 'model-exact', ?1, ?1, ?1,
                  NULL, NULL, ?1, ?2, 'invocation_context'),
                 ('invocation-result-manifest', 'invocation-call', 'result', 1,
                  'invocation-request-manifest', 'invocation-context', 'provider-exact',
                  'reported-model', ?1, ?1, ?1, ?1, ?1, ?1, ?2, 'invocation_context')",
            rusqlite::params![hash.to_string(), now.as_i64()],
        )?;
        Ok(())
    }).unwrap();
    hash
}

#[test]
fn t_f012_009_current_schema_retains_invocation_manifest_links_after_reopen() {
    let directory = local_test_dir("f012-current-invocation-manifests").unwrap();
    let config = StoreConfig::new(directory.path());
    let store = UnleashStore::open(config.clone()).unwrap();
    seed_invocation_manifests(&store);
    let before = manifests(&store);
    assert_eq!(before.len(), 2);
    store.shutdown().unwrap();

    let reopened = UnleashStore::open(config).unwrap();
    assert_eq!(manifests(&reopened), before);
    let (foreign_keys, links, admission_triggers): (i64, i64, i64) = reopened
        .read_snapshot(|conn, _| {
            Ok((
                conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get(0)
                })?,
                conn.query_row(
                    "SELECT COUNT(*) FROM model_call_manifests m
                     JOIN model_calls c ON c.model_call_id = m.model_call_id
                     JOIN invocations i ON i.invocation_id = c.invocation_id
                     JOIN context_manifests x ON x.manifest_id = m.context_manifest_id
                     WHERE m.context_kind = 'invocation_context'
                       AND m.provider_probe_context_id IS NULL
                       AND i.session_id = x.session_id
                       AND ((m.manifest_kind = 'request' AND m.parent_manifest_id IS NULL)
                         OR (m.manifest_kind = 'result'
                             AND m.parent_manifest_id = 'invocation-request-manifest'))",
                    [],
                    |row| row.get(0),
                )?,
                conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_schema
                     WHERE type = 'trigger' AND name LIKE 'admission_source_model_call_manifests_%'",
                    [],
                    |row| row.get(0),
                )?,
            ))
        })
        .unwrap();
    assert_eq!((foreign_keys, links, admission_triggers), (0, 2, 3));
    reopened.shutdown().unwrap();
}

fn assert_invocation_context_is_refused(store: &UnleashStore, source_manifest: &'static str) {
    let before = manifests(store);
    let result = store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
        Ok(tx.execute(
            "INSERT INTO model_call_manifests
             (manifest_id, model_call_id, manifest_kind, ordinal, parent_manifest_id,
              context_manifest_id, provider_id, resolved_model_id, capabilities_hash,
              allowed_model_policy_hash, request_payload_hash, usage_object_hash,
              result_object_hash, content_object_hash, created_at_ms, context_kind)
             SELECT 'wrong-context-manifest', model_call_id, manifest_kind, ordinal + 1,
                    parent_manifest_id, 'other-context', provider_id, resolved_model_id,
                    capabilities_hash, allowed_model_policy_hash, request_payload_hash,
                    usage_object_hash, result_object_hash, content_object_hash, created_at_ms,
                    'invocation_context'
             FROM model_call_manifests WHERE manifest_id = ?1",
            [source_manifest],
        )?)
    });
    assert!(
        matches!(
            &result,
            Err(StoreError::InvariantViolation(detail))
                if detail == "model context does not belong to model origin"
        ),
        "le writer doit refuser le rattachement au contexte : {result:?}"
    );
    assert_eq!(manifests(store), before);
}

#[test]
fn t_f012_009_current_schema_refuses_invocation_context_for_probe() {
    let directory = local_test_dir("f012-current-ambiguous-probe").unwrap();
    let store = UnleashStore::open(StoreConfig::new(directory.path())).unwrap();
    let hash = seed_probe_manifest(&store);
    seed_session_context(&store, hash, "other");
    assert_invocation_context_is_refused(&store, "fixture-manifest");
    store.shutdown().unwrap();
}

#[test]
fn t_f012_009_current_schema_refuses_cross_session_result() {
    let directory = local_test_dir("f012-current-cross-session").unwrap();
    let store = UnleashStore::open(StoreConfig::new(directory.path())).unwrap();
    let hash = seed_invocation_manifests(&store);
    seed_session_context(&store, hash, "other");
    assert_invocation_context_is_refused(&store, "invocation-result-manifest");
    store.shutdown().unwrap();
}

fn publish_fixture(store: &UnleashStore) -> Sha256Digest {
    let bytes = br#"{"context_mode":"explicit_unleash_history","fixture":"synthetic-probe-v1"}"#;
    let hash = Sha256Digest::from_bytes(bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: bytes.len() as u64,
            media_type: "application/json".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: "probe-fixture".to_owned(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&handle, bytes).unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id,
            object_hash: hash,
            object_generation: handle.object_generation,
            owner_kind: "evidence".to_owned(),
            owner_id: "probe-fixture".to_owned(),
            source_field: "context".to_owned(),
        })
        .unwrap();
    hash
}

/// Identité et reçu de configuration du profil du banc : la résolution exige un reçu réel.
const PROFILE: Uuid = Uuid::from_u128(1003);
const CONTEXT_RECEIPT: Uuid = Uuid::from_u128(1004);

/// Publie une version 1 locale sans tarif, au contenu canonique, et rend son JSON et son digest.
fn configured_profile(store: &UnleashStore, profile_id: Uuid) -> (String, Sha256Digest) {
    let payload: SetProviderProfilePayload = serde_json::from_value(serde_json::json!({
        "provider_kind":"lmstudio","dialect":{"kind":"openai_chat_completions","version":1},
        "endpoint":"http://127.0.0.1:1234/v1","model":"fixture-model","locality":"local_only",
        "server_management":"user_managed","auth":{"kind":"none"},
        "limits":{"max_inflight":1,"connect_timeout_ms":2000,"queue_timeout_ms":1000,
            "load_timeout_ms":180_000,"first_token_timeout_ms":60_000,
            "generation_timeout_ms":300_000},
        "declared_capabilities":["text"],"pricing":{"kind":"none_local"}
    }))
    .unwrap();
    let configuration = ProviderProfileConfiguration {
        schema_version: 1,
        profile_id,
        profile_version: 1,
        project_id: None,
        payload,
        secret_binding: None,
        catalog_binding: None,
    };
    let config_json = String::from_utf8(canonicalize_to_vec(&configuration).unwrap()).unwrap();
    let digest = canonical_sha256(&configuration).unwrap();
    let bytes = config_json.as_bytes();
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: digest,
            byte_length: bytes.len() as u64,
            media_type: "application/json".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: "probe-fixture".to_owned(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&handle, bytes).unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id,
            object_hash: digest,
            object_generation: handle.object_generation,
            owner_kind: "evidence".to_owned(),
            owner_id: "probe-fixture".to_owned(),
            source_field: "profile".to_owned(),
        })
        .unwrap();
    (config_json, digest)
}

fn seed_probe_manifest(store: &UnleashStore) -> Sha256Digest {
    store
        .register_principal("probe-operator", "user", "probe-operator")
        .unwrap();
    let hash = publish_fixture(store);
    // Le catalogue courant n'admet que des versions configurées (`REQ-MODEL-012`).
    let (config_json, profile_digest) = configured_profile(store, PROFILE);
    let daemon = store.daemon_state().unwrap();
    let result=store.execute_in_writer_tx(WriteCriticality::Critical,move|tx,now:TimestampMs|{
        tx.execute("INSERT INTO command_receipts(actor_id,command_id,authority_generation,receipt_id,request_id,command_type,command_digest,aggregate_id,state,response_state,response_json,response_retained_until_ms,committed_at_ms) VALUES('probe-operator','fixture-command',?1,'fixture-receipt','fixture-request','TestProviderProfile',?2,'fixture-probe','accepted','full','{}',?3,?4)",rusqlite::params![daemon.authority_generation.to_string(),hash.to_string(),now.as_i64()+86_400_000,now.as_i64()])?;
        tx.execute("INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,event_ordinal,event_type,schema_version,actor_ref,actor_id,occurred_at_ms,recorded_at_ms,payload_json,payload_state,payload_hash,sensitivity,causation_kind,causation_id,causation_receipt_id,correlation_id) VALUES('fixture-event',?1,'provider_probe','fixture-probe',1,0,'ProviderProbePrepared',1,'probe-operator','probe-operator',?2,?2,'{}','full',?3,'restricted','command','fixture-receipt','fixture-receipt','fixture-command')",rusqlite::params![daemon.stream_id.to_string(),now.as_i64(),hash.to_string()])?;
        tx.execute("INSERT INTO command_receipts(actor_id,command_id,authority_generation,receipt_id,request_id,command_type,command_digest,aggregate_id,state,response_state,response_json,response_retained_until_ms,committed_at_ms) VALUES('probe-operator','fixture-profile',?1,?2,'fixture-profile','SetProviderProfile','fixture',?3,'accepted','full','{}',?4,?5)",rusqlite::params![daemon.authority_generation.to_string(),CONTEXT_RECEIPT.to_string(),PROFILE.to_string(),now.as_i64()+86_400_000,now.as_i64()])?;
        tx.execute("INSERT INTO provider_profiles(profile_version_ref,provider_id,locality,pricing_version,price_valid_until_ms,source_kind,pricing_stale_policy,created_at_ms,profile_id,profile_version,config_object_hash,config_digest,config_json,preparation_digest,scope_kind,scope_owner_key,principal_id,actor_id,receipt_id,catalog_id,catalog_version) VALUES('fixture-profile@1','lmstudio','local_only','none_local',NULL,'user_declared','block',?1,?2,1,?3,?3,?4,?5,'user','default','probe-operator','probe-operator',?6,NULL,NULL)",rusqlite::params![now.as_i64(),PROFILE.to_string(),profile_digest.to_string(),config_json,hash.to_string(),CONTEXT_RECEIPT.to_string()])?;
        tx.execute("INSERT INTO provider_probes(probe_id,command_receipt_id,principal_id,profile_version_ref,context_hash,phase,state,admission_class,authority_generation,daemon_epoch,fence,revision,queued_at_ms) VALUES('fixture-probe','fixture-receipt','probe-operator','fixture-profile@1',?1,'generation_probe','queued','work',?2,?3,0,1,?4)",rusqlite::params![hash.to_string(),daemon.authority_generation.to_string(),i64::try_from(daemon.daemon_epoch.as_u64()).unwrap(),now.as_i64()])?;
        tx.execute("INSERT INTO actions(action_id,origin_kind,control_principal_id,action_type,payload_hash,policy_revision,authority_generation,daemon_epoch,fence,state,reconcile_strategy,revision,created_at_ms) VALUES('fixture-action','control_plane','probe-operator','model_dispatch',?1,0,?2,?3,0,'prepared','observe_then_decide',1,?4)",rusqlite::params![hash.to_string(),daemon.authority_generation.to_string(),i64::try_from(daemon.daemon_epoch.as_u64()).unwrap(),now.as_i64()])?;
        tx.execute("INSERT INTO model_calls(model_call_id,action_id,owner_kind,provider_probe_id,trigger_event_id,state,revision) VALUES('fixture-call','fixture-action','provider_probe','fixture-probe','fixture-event','prepared',1)",[])?;
        tx.execute("INSERT INTO provider_probe_contexts(probe_id,receipt_id,actor_id,principal_id,profile_version_ref,authority_generation,daemon_epoch,action_id,model_call_id,manifest_id,preparation_digest,context_digest,context_json,created_at_ms) VALUES('fixture-probe','fixture-receipt','probe-operator','probe-operator','fixture-profile@1',?1,?2,'fixture-action','fixture-call','fixture-manifest',?3,?3,'{}',?4)",rusqlite::params![daemon.authority_generation.to_string(),i64::try_from(daemon.daemon_epoch.as_u64()).unwrap(),hash.to_string(),now.as_i64()])?;
        // The NULL is valid only together with the explicit probe variant.
        tx.execute("INSERT INTO model_call_manifests(manifest_id,model_call_id,manifest_kind,ordinal,context_manifest_id,context_kind,provider_probe_context_id,provider_id,resolved_model_id,capabilities_hash,allowed_model_policy_hash,request_payload_hash,content_object_hash,created_at_ms) VALUES('fixture-manifest','fixture-call','request',1,NULL,'provider_probe_context','fixture-probe','fixture-provider','fixture-model',?1,?1,?1,?1,?2)",rusqlite::params![hash.to_string(),now.as_i64()])?;
        Ok(())
    });
    assert!(
        result.is_ok(),
        "provider_probe_context must not require an invocation session: {result:?}"
    );
    hash
}

#[test]
fn t_f012_014_generation_manifest_accepts_a_probe_without_agent_session() {
    let directory = local_test_dir("f012-probe-context").unwrap();
    let store = UnleashStore::open(StoreConfig::new(directory.path())).unwrap();
    seed_probe_manifest(&store);
    let counts: (i64, i64, i64) = store
        .read_snapshot(|conn, _| {
            Ok((
                conn.query_row("SELECT COUNT(*) FROM agents", [], |row| row.get(0))?,
                conn.query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))?,
                conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get(0)
                })?,
            ))
        })
        .unwrap();
    assert_eq!(counts, (0, 0, 0));
    let naked=store.execute_in_writer_tx(WriteCriticality::Critical,|tx,_|{
        tx.execute("INSERT INTO model_call_manifests(manifest_id,model_call_id,manifest_kind,ordinal,context_manifest_id,provider_id,resolved_model_id,capabilities_hash,allowed_model_policy_hash,request_payload_hash,content_object_hash,created_at_ms) SELECT 'naked',model_call_id,'request',2,NULL,provider_id,resolved_model_id,capabilities_hash,allowed_model_policy_hash,request_payload_hash,content_object_hash,created_at_ms FROM model_call_manifests WHERE manifest_id='fixture-manifest'",[])?;Ok(())});
    assert!(naked.is_err());
}
