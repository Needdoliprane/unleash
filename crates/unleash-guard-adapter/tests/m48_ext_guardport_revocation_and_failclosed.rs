// SPDX-License-Identifier: Apache-2.0
//! Tests d'extension `unleash-guard-adapter` (`M48` / `F017` / `HYP-SYS-022/073/085`) :
//! Vérification de bout en bout sur serveur HTTP loopback réel des garde-fous fail-closed
//! `GuardPort v1/v1.1` :
//! 1. Rejet strict d'une signature HMAC falsifiée sur `/v1/health` (`Unauthorized`) ;
//! 2. Rejet strict de champs JSON inconnus (`deny_unknown_fields`) ;
//! 3. Rotation multi-clés `x-unleash-guard-key-id` (`kid`) avec clé active + précédente acceptées
//!    et `kid` inconnu refusé ;
//! 4. Distinction exacte `audit: "unavailable"` (`audit_deferred = true`) sur `POST /v1/revocations`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use unleash_action_broker::{GuardHealthStatus, GuardPort as _, GuardSubjectActionRequest};
use unleash_domain::Revision;
use unleash_guard_adapter::{
    GUARD_HEALTH_RESPONSE_HMAC_DOMAIN, GuardAdapterConfig, GuardAdapterError, GuardHealthResponse,
    HttpGuardAdapter, WireHealthStatus, WireRevocationAuditStatus, WireRevocationRequest,
    WireRevocationResponse, hmac_sha256_hex_with_domain,
};

async fn spawn_one_shot_json_server(
    body: String,
    kid_header: Option<&'static str>,
) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let mut req_buf = [0_u8; 8192];
        let _ = stream.read(&mut req_buf).await;
        let kid = kid_header
            .map(|k| format!("x-unleash-guard-key-id: {k}\r\n"))
            .unwrap_or_default();
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n{kid}content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.shutdown().await;
    });
    addr
}

fn signed_health(key: &[u8]) -> String {
    let mut payload = GuardHealthResponse {
        schema_version: String::from("unleash.guard.v1"),
        status: WireHealthStatus::Healthy,
        contract_version: String::from("unleash.guard.v1"),
        policy_version: String::from("48"),
        checked_at_ms: 1_765_000_000_000,
        signature_sha256: None,
    };
    let canonical = serde_jcs::to_string(&payload).expect("jcs");
    let sig =
        hmac_sha256_hex_with_domain(key, GUARD_HEALTH_RESPONSE_HMAC_DOMAIN, canonical.as_bytes())
            .expect("hmac");
    payload.signature_sha256 = Some(sig);
    serde_json::to_string(&payload).expect("json")
}

#[tokio::test]
async fn t_m48_ext_guardport_multi_key_rotation_tamper_and_unknown_field_fail_closed() {
    let key_old = b"m48-guard-key-old-0123456789abcdef";
    let key_new = b"m48-guard-key-new-fedcba9876543210";

    // 1a. Clé active `kid-new` acceptée dans le trousseau multi-clés.
    let ok_addr = spawn_one_shot_json_server(signed_health(key_new), Some("kid-new")).await;
    let ok_cfg = GuardAdapterConfig::builder(format!("http://{ok_addr}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-new", key_new.to_vec())
        .add_previous_hmac_key("kid-old", key_old.to_vec())
        .build()
        .expect("cfg");
    let ok_adapter = HttpGuardAdapter::new(ok_cfg).expect("adapter");
    let health = ok_adapter
        .check_health()
        .await
        .expect("valid active kid health");
    assert_eq!(health.policy_revision, Some(Revision::new(48)));

    // 1b. Clé précédente `kid-old` également acceptée pendant la fenêtre de rotation sans coupure.
    let prev_addr = spawn_one_shot_json_server(signed_health(key_old), Some("kid-old")).await;
    let prev_cfg = GuardAdapterConfig::builder(format!("http://{prev_addr}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-new", key_new.to_vec())
        .add_previous_hmac_key("kid-old", key_old.to_vec())
        .build()
        .expect("cfg");
    let prev_adapter = HttpGuardAdapter::new(prev_cfg).expect("adapter");
    let prev_health = prev_adapter
        .check_health()
        .await
        .expect("valid previous kid health");
    assert_eq!(prev_health.policy_revision, Some(Revision::new(48)));

    // 2. En-tête `kid` inconnu strictement refusé fail-closed (`Unauthorized` sur wire, `Unavailable` sur GuardPort).
    let unknown_kid_addr =
        spawn_one_shot_json_server(signed_health(key_new), Some("kid-unknown")).await;
    let uk_cfg = GuardAdapterConfig::builder(format!("http://{unknown_kid_addr}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-new", key_new.to_vec())
        .build()
        .expect("cfg");
    let uk_adapter = HttpGuardAdapter::new(uk_cfg).expect("adapter");
    assert!(matches!(
        uk_adapter.probe_health_wire().await,
        Err(GuardAdapterError::Unauthorized { .. })
    ));

    // 3. Signature altérée -> `Unauthorized` fail-closed sur wire & `Unavailable` sur GuardPort::check_health.
    let mut tampered: serde_json::Value =
        serde_json::from_str(&signed_health(key_new)).expect("parse");
    tampered["policy_version"] = json!("999-tampered");
    let tamper_addr = spawn_one_shot_json_server(tampered.to_string(), Some("kid-new")).await;
    let tamper_cfg = GuardAdapterConfig::builder(format!("http://{tamper_addr}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-new", key_new.to_vec())
        .build()
        .expect("cfg");
    let tamper_adapter = HttpGuardAdapter::new(tamper_cfg).expect("adapter");
    assert!(matches!(
        tamper_adapter.probe_health_wire().await,
        Err(GuardAdapterError::Unauthorized { .. })
    ));

    let tamper_addr_2 = spawn_one_shot_json_server(tampered.to_string(), Some("kid-new")).await;
    let tamper_cfg_2 = GuardAdapterConfig::builder(format!("http://{tamper_addr_2}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-new", key_new.to_vec())
        .build()
        .expect("cfg");
    let tamper_adapter_2 = HttpGuardAdapter::new(tamper_cfg_2).expect("adapter");
    let degraded_report = tamper_adapter_2
        .check_health()
        .await
        .expect("fail-closed health report");
    assert_eq!(degraded_report.status, GuardHealthStatus::Unavailable);

    // 4. Champ inconnu injecté -> rejet strict `deny_unknown_fields`.
    let mut extra: serde_json::Value =
        serde_json::from_str(&signed_health(key_new)).expect("parse");
    extra["injected_bypass"] = json!(true);
    let extra_addr = spawn_one_shot_json_server(extra.to_string(), Some("kid-new")).await;
    let extra_cfg = GuardAdapterConfig::builder(format!("http://{extra_addr}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-new", key_new.to_vec())
        .build()
        .expect("cfg");
    let extra_adapter = HttpGuardAdapter::new(extra_cfg).expect("adapter");
    assert!(extra_adapter.probe_health_wire().await.is_err());
}

#[tokio::test]
async fn t_m48_ext_guardport_revocation_audit_deferred_roundtrip() {
    let key = b"m48-guard-revocation-hmac-key-2026".to_vec();
    let key_bg = key.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let mut raw = Vec::new();
        let mut buf = [0_u8; 4096];
        loop {
            let Ok(n) = stream.read(&mut buf).await else {
                return;
            };
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers_str = String::from_utf8_lossy(&raw[..sep]);
                let cl = headers_str
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if raw.len() >= sep + 4 + cl {
                    let body_bytes = &raw[sep + 4..sep + 4 + cl];
                    let incoming: WireRevocationRequest =
                        serde_json::from_slice(body_bytes).expect("parse revocation req");
                    let mut reply = WireRevocationResponse {
                        schema_version: incoming.schema_version,
                        request_id: incoming.request_id,
                        revocation_id: incoming.revocation_id.clone(),
                        remote_ref: format!("aig-rev-{}", incoming.revocation_id),
                        status: String::from("revoked"),
                        subject_kind: incoming.subject_kind,
                        subject_key: incoming.subject_key,
                        scope: incoming.scope,
                        project_id: incoming.project_id,
                        reason: incoming.reason,
                        revision: incoming.revision,
                        revoked_at_ms: 1_765_000_000_000,
                        audit_ref: String::from("audit:deferred:m48"),
                        audit: Some(WireRevocationAuditStatus::Unavailable),
                        signature_sha256: None,
                    };
                    reply.sign_hmac(&key_bg).expect("sign revocation reply");
                    let body = serde_json::to_string(&reply).expect("serialize reply");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nx-unleash-guard-key-id: kid-rev\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                    break;
                }
            }
        }
    });

    let cfg = GuardAdapterConfig::builder(format!("http://{addr}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-rev", key)
        .build()
        .expect("cfg");
    let adapter = HttpGuardAdapter::new(cfg).expect("adapter");
    let receipt = adapter
        .revoke_subject(&GuardSubjectActionRequest {
            subject_key: String::from("agent:m48-test"),
            project_id: None,
            reason: String::from("Rotation de sécurité M48"),
            revision: Revision::new(1),
            actor_id: Some(String::from("operator:m48")),
            revocation_id: None,
        })
        .await
        .expect("revoke_subject audit=unavailable");
    assert!(receipt.audit_deferred);
    assert!(receipt.remote_ref.starts_with("aig-rev-"));
}
