// SPDX-License-Identifier: Apache-2.0
//! REQ-MODEL-002/012, REQ-UI-010: exact chat defaults through the real socket.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "Synthetic local fixtures and explicit contract assertions"
)]
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::{ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

fn command(
    c: &UnleashClient,
    id: u128,
    project: Option<ProjectId>,
    aggregate: Uuid,
    revision: u64,
    op: &str,
    payload: &Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: c.hello().authority_generation,
        actor_ref: None,
        project_id: project,
        aggregate_id: aggregate,
        expected_revision: Revision::new(revision),
        command_type: op.into(),
        payload: payload.as_object().unwrap().clone(),
    }
}
fn profile_payload() -> Value {
    json!({"provider_kind":"lmstudio","dialect":{"kind":"openai_chat_completions","version":1},"endpoint":"http://127.0.0.1:9/v1","model":"offline-default","locality":"local_only","server_management":"user_managed","auth":{"kind":"none"},"limits":{"max_inflight":1,"connect_timeout_ms":2000,"queue_timeout_ms":1000,"load_timeout_ms":180_000,"first_token_timeout_ms":60000,"generation_timeout_ms":300_000},"declared_capabilities":["text"],"pricing":{"kind":"none_local"}})
}
async fn read(c: &mut UnleashClient, p: Option<ProjectId>) -> Value {
    c.query(&QueryEnvelope {protocol_version:ProtocolVersion,request_id:RequestId::from_u128(0xdcff),query_type:"ReadSettings".into(),project_id:p,payload:json!({"scope_kind":if p.is_some(){"project"}else{"user"},"scope_id":p.map_or_else(||"default".into(),|id|id.to_string())}).as_object().unwrap().clone()}).await.unwrap().result
}
fn settings(
    c: &UnleashClient,
    id: u128,
    p: Option<ProjectId>,
    rev: u64,
    patch: &Value,
) -> CommandEnvelope {
    let aggregate = p.map_or_else(|| c.hello().authority_generation.as_uuid(), |p| p.as_uuid());
    command(
        c,
        id,
        p,
        aggregate,
        rev,
        "SetSettings",
        &json!({"scope_kind":if p.is_some(){"project"}else{"user"},"scope_id":p.map_or_else(||"default".into(),|id|id.to_string()),"patch":patch}),
    )
}
#[tokio::test]
async fn t_v2_chat_default_exact_version_scope_cas_clear_and_restart() {
    let rdv = local_test_dir("chat-default-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("chat-default-data").unwrap();
    let config = DaemonConfig {
        data_root: Some(data.path().into()),
        rendezvous_dir: Some(rdv.path().into()),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(h) = UnleashDaemon::start(config.clone()).await.unwrap() else {
        panic!("fixture")
    };
    let mut c = UnleashClient::connect(ClientConfig::new(
        h.socket_path().to_path_buf(),
        ClientKind::Cli,
        "chat-default",
    ))
    .await
    .unwrap();
    let p = ProjectId::from_u128(0xdc01);
    let other = ProjectId::from_u128(0xdc02);
    let global = Uuid::from_u128(0xdc10);
    let local = Uuid::from_u128(0xdc11);
    for (id, project) in [(0xdc21, p), (0xdc22, other)] {
        let e = command(
            &c,
            id,
            Some(project),
            project.as_uuid(),
            0,
            "CreateProject",
            &json!({"name":"Default profile","weight":1}),
        );
        c.send_command(&e).await.unwrap();
    }
    for (id, profile, project, rev) in [
        (0xdc30, global, None, 0),
        (0xdc31, global, None, 1),
        (0xdc32, local, Some(p), 0),
    ] {
        let e = command(
            &c,
            id,
            project,
            profile,
            rev,
            "SetProviderProfile",
            &profile_payload(),
        );
        c.send_command(&e).await.unwrap();
    }
    for (project, profile) in [(None, global), (Some(p), local)] {
        let response = c
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0xdc3a),
                query_type: "GetProviderProfile".into(),
                project_id: project,
                payload: json!({"profile_id":profile,"profile_version":1})
                    .as_object()
                    .unwrap()
                    .clone(),
            })
            .await
            .unwrap()
            .result;
        assert_eq!(
            response["data_locality"], "local_only",
            "exact profile exposes the declared constraint"
        );
        assert_eq!(
            response["qualification"], "required",
            "declared locality does not qualify a provider"
        );
        assert_eq!(
            response["observations"],
            json!([]),
            "configuration creates no locality observation"
        );
        let page = c
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0xdc3b),
                query_type: "ListProviderProfiles".into(),
                project_id: project,
                payload: json!({"limit":10}).as_object().unwrap().clone(),
            })
            .await
            .unwrap()
            .result;
        let rows = page["profiles"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["data_locality"], "local_only");
        assert_eq!(rows[0]["qualification"], "required");
    }
    let initial = read(&mut c, Some(p)).await;
    assert!(
        initial.get("chat_default_profile").is_some(),
        "ReadSettings must explicitly project the absence of a chat preference"
    );
    assert_eq!(initial["chat_default_profile"], Value::Null);
    let set = settings(
        &c,
        0xdc40,
        Some(p),
        0,
        &json!({"chat_default_profile":{"operation":"set","profile_id":global,"profile_version":1}}),
    );
    let receipt = c.send_command(&set).await.unwrap();
    assert_eq!(c.send_command(&set).await.unwrap(), receipt);
    let selected = read(&mut c, Some(p)).await;
    assert_eq!(
        selected["chat_default_profile"]["profile_id"],
        global.to_string()
    );
    assert_eq!(selected["chat_default_profile"]["profile_version"], 1);
    assert!(
        selected["chat_default_profile"]["configuration_digest"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    let stale = settings(
        &c,
        0xdc41,
        Some(p),
        0,
        &json!({"chat_default_profile":{"operation":"clear"}}),
    );
    assert!(c.send_command(&stale).await.is_err());
    for (id, scope, profile, version) in [
        (0xdc42, Some(p), global, 99),
        (0xdc43, Some(other), local, 1),
        (0xdc44, None, local, 1),
        (0xdc45, Some(p), Uuid::nil(), 1),
        (0xdc4b, Some(p), Uuid::from_u128(0xdc999), 1),
        (0xdc4c, Some(p), global, 0),
        (0xdc4d, Some(p), global, 9_007_199_254_740_992_u64),
    ] {
        let rev = u64::from(scope == Some(p));
        let e = settings(
            &c,
            id,
            scope,
            rev,
            &json!({"chat_default_profile":{"operation":"set","profile_id":profile,"profile_version":version}}),
        );
        assert!(c.send_command(&e).await.is_err());
    }
    let personal = settings(
        &c,
        0xdc49,
        None,
        0,
        &json!({"chat_default_profile":{"operation":"set","profile_id":global,"profile_version":2}}),
    );
    c.send_command(&personal).await.unwrap();
    assert_eq!(
        read(&mut c, None).await["chat_default_profile"]["profile_version"],
        2
    );
    let unrelated = settings(
        &c,
        0xdc46,
        Some(p),
        1,
        &json!({"confirm_retention_shortening":false}),
    );
    c.send_command(&unrelated).await.unwrap();
    assert_eq!(
        read(&mut c, Some(p)).await["chat_default_profile"],
        selected["chat_default_profile"]
    );
    let replace = settings(
        &c,
        0xdc47,
        Some(p),
        2,
        &json!({"chat_default_profile":{"operation":"set","profile_id":local,"profile_version":1}}),
    );
    c.send_command(&replace).await.unwrap();
    drop(c);
    h.shutdown_graceful("chat default restart").await.unwrap();
    drop(h);
    let DaemonStartOutcome::Started(h) = UnleashDaemon::start(config).await.unwrap() else {
        panic!("fixture")
    };
    let mut c = UnleashClient::connect(ClientConfig::new(
        h.socket_path().to_path_buf(),
        ClientKind::Cli,
        "chat-default-reopen",
    ))
    .await
    .unwrap();
    assert_eq!(
        read(&mut c, Some(p)).await["chat_default_profile"]["profile_id"],
        local.to_string()
    );
    let clear = settings(
        &c,
        0xdc48,
        Some(p),
        3,
        &json!({"chat_default_profile":{"operation":"clear"}}),
    );
    c.send_command(&clear).await.unwrap();
    let cleared = read(&mut c, Some(p)).await;
    assert_eq!(cleared["chat_default_profile"], Value::Null);
    assert_eq!(
        read(&mut c, None).await["chat_default_profile"]["profile_version"],
        2
    );
    let personal_clear = settings(
        &c,
        0xdc4a,
        None,
        1,
        &json!({"chat_default_profile":{"operation":"clear"}}),
    );
    c.send_command(&personal_clear).await.unwrap();
    assert_eq!(
        read(&mut c, None).await["chat_default_profile"],
        Value::Null
    );
    drop(c);
    h.shutdown_graceful("chat default restart").await.unwrap();
    let db = rusqlite::Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let calls: i64 = db
        .query_row("SELECT COUNT(*) FROM model_calls", [], |r| r.get(0))
        .unwrap();
    assert_eq!(calls, 0);
    for table in ["actions", "provider_probes", "capacity_reservations"] {
        let count: i64 = db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            count, 0,
            "preference must not create effects, probes or admission slots"
        );
    }
}
