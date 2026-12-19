// SPDX-License-Identifier: Apache-2.0
//! Wave 2 Red-Team Security & Mission A Persistence (`RT-SEC-04`, `g0028-ux-craft-redteam-e2e`):
//! - Un profil fournisseur actif ne sérialise pas `subject_status` (100 % rétro-compatible).
//! - Après `RevokeSubject(subject_kind="provider_profile")`, `ListProviderProfiles` et
//!   `GetProviderProfile` exposent `"subject_status": "revoked"` (persistant après redémarrage).
//! - Un profil révoqué/suspendu est bloqué fail-closed (`SubjectRevoked`) sur
//!   `SetPolicy(provider_probe_mandate)` ET `SendHumanMessage(assistant_request)`.
//! - `SendHumanMessage` avec `model_policy: "forbidden"` est refusé fail-closed (`ModelCallsForbidden`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::os::unix::fs::PermissionsExt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, RequestId, Revision};
use unleash_protocol::{ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, ReceiptState};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

fn into_object(payload: Value) -> Map<String, Value> {
    match payload {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn make_cmd(
    client: &UnleashClient,
    id: u128,
    aggregate_id: Uuid,
    expected_revision: u64,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id,
        expected_revision: Revision::new(expected_revision),
        command_type: command_type.to_owned(),
        payload: into_object(payload),
    }
}

fn make_query(id: u128, query_type: &str, payload: Value) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        query_type: query_type.to_owned(),
        project_id: None,
        payload: into_object(payload),
    }
}

fn local_profile_payload(model: &str) -> Value {
    json!({
        "provider_kind": "ollama",
        "dialect": { "kind": "ollama_chat", "version": 1 },
        "endpoint": "http://127.0.0.1:11434/",
        "model": model,
        "locality": "local_only",
        "server_management": "user_managed",
        "auth": { "kind": "none" },
        "limits": {
            "max_inflight": 1,
            "connect_timeout_ms": 2000,
            "queue_timeout_ms": 1000,
            "load_timeout_ms": 180_000,
            "first_token_timeout_ms": 60_000,
            "generation_timeout_ms": 60_000
        },
        "declared_capabilities": ["text"],
        "pricing": { "kind": "none_local" }
    })
}

#[tokio::test]
async fn rt_sec_04_revoked_provider_profile_persists_status_and_blocks_calls() {
    let rdv = local_test_dir("rt-sec04-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("rt-sec04-data").unwrap();

    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon attendu");
    };

    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "rt-sec04-client",
    ))
    .await
    .unwrap();

    let status = client
        .query(&make_query(1, "GetDaemonStatus", json!({})))
        .await
        .unwrap();
    let owner_uid = status
        .result
        .get("owner_uid")
        .and_then(Value::as_u64)
        .expect("owner_uid présent");
    let principal_id = format!("uid:{owner_uid}");
    let auth_gen = client.hello().authority_generation.as_uuid();

    // 1. Créer deux profils : `revoked_pid` (sans extra_headers, qui sera révoqué) et `active_pid`
    //    (avec `extra_headers["X-Unleash-Profile-Label"]`, qui reste actif).
    let revoked_pid = Uuid::from_u128(0xdead_0001);
    let active_pid = Uuid::from_u128(0xdead_0002);
    let mut labeled_payload = local_profile_payload("llama3.2:3b");
    labeled_payload.as_object_mut().unwrap().insert(
        "extra_headers".to_owned(),
        json!({
            "X-Unleash-Profile-Label": "Serveur Local (copie)"
        }),
    );
    labeled_payload
        .as_object_mut()
        .unwrap()
        .insert("placement_class".to_owned(), json!("local_loopback"));
    for (seq, pid, payload) in [
        (10, revoked_pid, local_profile_payload("qwen2.5:7b")),
        (11, active_pid, labeled_payload),
    ] {
        let rcpt = client
            .send_command(&make_cmd(
                &client,
                seq,
                pid,
                0,
                "SetProviderProfile",
                payload,
            ))
            .await
            .unwrap();
        assert!(matches!(
            rcpt.state,
            ReceiptState::Accepted | ReceiptState::Completed
        ));
    }

    // 2. Avant révocation : `subject_status` et `extra_headers` vides doivent être absents
    //    (rétro-compatibilité), tandis que le libellé non-secret est exposé.
    let before_list = client
        .query(&make_query(12, "ListProviderProfiles", json!({})))
        .await
        .unwrap();
    let before_profiles = before_list
        .result
        .get("profiles")
        .and_then(Value::as_array)
        .unwrap();
    let before_entry = before_profiles
        .iter()
        .find(|p| p.get("profile_id").and_then(Value::as_str) == Some(&revoked_pid.to_string()))
        .expect("profil présent");
    assert!(
        before_entry.get("subject_status").is_none(),
        "profil actif ne doit pas sérialiser subject_status"
    );
    assert!(
        before_entry.get("extra_headers").is_none(),
        "profil sans extra_headers ne doit pas sérialiser extra_headers"
    );
    assert!(
        before_entry.get("placement_class").is_none(),
        "profil sans placement_class explicite ne doit pas sérialiser placement_class"
    );
    let before_active = before_profiles
        .iter()
        .find(|p| p.get("profile_id").and_then(Value::as_str) == Some(&active_pid.to_string()))
        .expect("profil actif présent");
    assert_eq!(
        before_active.get("placement_class").and_then(Value::as_str),
        Some("local_loopback"),
        "ListProviderProfiles doit exposer placement_class lorsqu'il est déclaré (UX-UNLEASH-AIRGAP-NEMOTRON-CLASS-001)"
    );
    assert_eq!(
        before_active
            .get("extra_headers")
            .and_then(|h| h.get("X-Unleash-Profile-Label"))
            .and_then(Value::as_str),
        Some("Serveur Local (copie)"),
        "ListProviderProfiles doit exposer extra_headers non-secrets"
    );

    // 3. `model_policy = "forbidden"` sur profil actif doit être refusé immédiatement.
    let forbidden_msg = client
        .send_command(&make_cmd(
            &client,
            13,
            Uuid::from_u128(0xaaaa_0001),
            0,
            "SendHumanMessage",
            json!({
                "conversation_id": Uuid::from_u128(0xaaaa_0001),
                "body": "Explique cette erreur workflow",
                "assistant_request": {
                    "profile_id": active_pid,
                    "profile_version": 1,
                    "model_policy": "forbidden",
                    "max_output_tokens": 64,
                    "timeout_ms": 5000
                }
            }),
        ))
        .await;
    assert!(
        forbidden_msg.is_err(),
        "SendHumanMessage avec model_policy=forbidden doit échouer fail-closed"
    );

    // 4. Révoquer `revoked_pid` via `RevokeSubject(subject_kind="provider_profile")`.
    let revoke_rcpt = client
        .send_command(&make_cmd(
            &client,
            14,
            revoked_pid,
            0,
            "RevokeSubject",
            json!({
                "subject_kind": "provider_profile",
                "subject_id": revoked_pid.to_string(),
                "scope_kind": "global",
                "scope_id": "global",
                "reason": "Profil retiré en test red-team"
            }),
        ))
        .await
        .unwrap();
    assert!(matches!(
        revoke_rcpt.state,
        ReceiptState::Accepted | ReceiptState::Completed
    ));

    // 5. `ListProviderProfiles` & `GetProviderProfile` doivent exposer `"subject_status": "revoked"`.
    let after_list = client
        .query(&make_query(15, "ListProviderProfiles", json!({})))
        .await
        .unwrap();
    let profiles = after_list
        .result
        .get("profiles")
        .and_then(Value::as_array)
        .unwrap();
    let revoked_row = profiles
        .iter()
        .find(|p| p.get("profile_id").and_then(Value::as_str) == Some(&revoked_pid.to_string()))
        .expect("profil révoqué visible avec son statut");
    assert_eq!(
        revoked_row.get("subject_status").and_then(Value::as_str),
        Some("revoked"),
        "RT-SEC-04: ListProviderProfiles doit exposer subject_status=revoked"
    );
    let active_row = profiles
        .iter()
        .find(|p| p.get("profile_id").and_then(Value::as_str) == Some(&active_pid.to_string()))
        .expect("profil actif présent");
    assert!(
        active_row.get("subject_status").is_none(),
        "profil actif reste sans subject_status"
    );

    let after_detail = client
        .query(&make_query(
            16,
            "GetProviderProfile",
            json!({ "profile_id": revoked_pid, "profile_version": 1 }),
        ))
        .await
        .unwrap();
    assert_eq!(
        after_detail
            .result
            .get("subject_status")
            .and_then(Value::as_str),
        Some("revoked"),
        "RT-SEC-04: GetProviderProfile doit exposer subject_status=revoked"
    );

    // 6. Tenter d'émettre un mandat de sonde sur le profil révoqué -> REFUS fail-closed !
    let expires = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
        + 60_000;
    let mandate_err = client
        .send_command(&make_cmd(
            &client,
            17,
            auth_gen,
            0,
            "SetPolicy",
            json!({
                "scope_kind": "global",
                "scope_id": "global",
                "isolation_mode": "standard",
                "policy_version": "rt-sec04-v1",
                "reason": "attempt probe mandate on revoked profile",
                "provider_probe_mandate": {
                    "kind": "issue",
                    "principal_id": principal_id,
                    "profile_id": revoked_pid,
                    "profile_version": 1,
                    "phase": "inventory",
                    "locality": "local_only",
                    "capability_set": [],
                    "limits": {
                        "timeout_ms": 5000,
                        "max_calls": 0,
                        "max_output_tokens": 0,
                        "max_cost_usd_micros": 0
                    },
                    "expires_at_ms": expires
                }
            }),
        ))
        .await;
    assert!(
        mandate_err.is_err(),
        "RT-SEC-04: SetPolicy(provider_probe_mandate) doit refuser un profil révoqué"
    );

    // 7. Tenter SendHumanMessage sur le profil révoqué -> REFUS fail-closed !
    let msg_err = client
        .send_command(&make_cmd(
            &client,
            18,
            Uuid::from_u128(0xaaaa_0002),
            0,
            "SendHumanMessage",
            json!({
                "conversation_id": Uuid::from_u128(0xaaaa_0002),
                "body": "Must not run on revoked provider profile",
                "assistant_request": {
                    "profile_id": revoked_pid,
                    "profile_version": 1,
                    "model_policy": "allowed_bounded",
                    "max_output_tokens": 64,
                    "timeout_ms": 5000
                }
            }),
        ))
        .await;
    assert!(
        msg_err.is_err(),
        "RT-SEC-04: SendHumanMessage doit refuser un profil révoqué"
    );

    // 8. Redémarrer unleashd -> persistance du statut `revoked` (équivalent F5 + redémarrage).
    drop(client);
    handle.shutdown_graceful("rt-sec04-restart").await.unwrap();

    let DaemonStartOutcome::Started(handle2) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("second daemon attendu");
    };
    let mut client2 = UnleashClient::connect(ClientConfig::new(
        handle2.socket_path().to_path_buf(),
        ClientKind::Cli,
        "rt-sec04-client-2",
    ))
    .await
    .unwrap();
    let persisted = client2
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(19),
            query_type: "ListProviderProfiles".to_owned(),
            project_id: None,
            payload: Map::new(),
        })
        .await
        .unwrap();
    let persisted_profiles = persisted
        .result
        .get("profiles")
        .and_then(Value::as_array)
        .unwrap();
    let persisted_row = persisted_profiles
        .iter()
        .find(|p| p.get("profile_id").and_then(Value::as_str) == Some(&revoked_pid.to_string()))
        .expect("profil révoqué persisté");
    assert_eq!(
        persisted_row.get("subject_status").and_then(Value::as_str),
        Some("revoked")
    );
    let persisted_active = persisted_profiles
        .iter()
        .find(|p| p.get("profile_id").and_then(Value::as_str) == Some(&active_pid.to_string()))
        .expect("profil actif persisté");
    assert_eq!(
        persisted_active
            .get("extra_headers")
            .and_then(|h| h.get("X-Unleash-Profile-Label"))
            .and_then(Value::as_str),
        Some("Serveur Local (copie)"),
        "extra_headers non-secrets doivent persister après redémarrage dans ListProviderProfiles"
    );

    drop(client2);
    handle2.shutdown_graceful("rt-sec04-done").await.unwrap();
}
