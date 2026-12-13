// SPDX-License-Identifier: Apache-2.0
//! Tests de conformité `GuardPort` v1/v1.1 (`FV-3`, `AUD-GUARD-009`, `AUD-X-011`, `PNC-G11`, `CDX-SYS-020`) :
//! 1. Copie épinglée par SHA-256 des **13 vecteurs JCS/HMAC v2** d'`ai-guard` (`schemas/guard-v1-jcs-hmac-vectors.json`),
//!    incluant les 4 vecteurs UTF-8 non-ASCII, les échappements et la contrainte `approval_v1` ;
//! 2. Rotation multi-clés HMAC par en-tête `x-unleash-guard-key-id` (`kid`) en mode fail-closed strict.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use unleash_guard_adapter::{
    GUARD_REVOCATION_RESPONSE_HMAC_DOMAIN, GuardAdapterConfig, GuardAdapterError,
    GuardHealthResponse, HttpGuardAdapter, WireHealthStatus, WireRevocationResponse,
    hmac_sha256_hex_with_domain, verify_hmac_sha256_hex_with_domain,
};

/// Condensat SHA-256 épinglé de `ai-guard/schemas/guard-v1-jcs-hmac-vectors.json` (13 vecteurs).
const PINNED_VECTORS_SHA256: &str =
    "0734f9061f3507cd08a768d6374dbb6f1fc21c0060bbe8f1e263c3a29d181b9d";

const VECTORS_FIXTURE_BYTES: &[u8] = include_bytes!("fixtures/guard-v1-jcs-hmac-vectors.json");

#[derive(Debug, Deserialize)]
struct VectorsFile {
    test_hmac_key_utf8: String,
    test_hmac_key_hex: String,
    vectors: Vec<VectorEntry>,
}

#[derive(Debug, Deserialize)]
struct VectorEntry {
    id: String,
    domain_ascii: String,
    domain_hex_with_nul: String,
    payload_without_signature: Value,
    jcs_utf8: String,
    jcs_hex: String,
    expected_signature_sha256: String,
}

#[test]
fn t_fv3_13_pinned_ai_guard_jcs_hmac_vectors_match_byte_for_byte() {
    let actual_sha = hex::encode(Sha256::digest(VECTORS_FIXTURE_BYTES));
    assert_eq!(
        actual_sha, PINNED_VECTORS_SHA256,
        "le fichier épinglé guard-v1-jcs-hmac-vectors.json a dérivé de la référence ai-guard"
    );

    let parsed: VectorsFile =
        serde_json::from_slice(VECTORS_FIXTURE_BYTES).expect("valid vectors JSON");
    assert_eq!(
        parsed.vectors.len(),
        13,
        "les 13 vecteurs JCS/HMAC v2 d'ai-guard doivent tous être vérifiés"
    );
    assert_eq!(
        hex::encode(parsed.test_hmac_key_utf8.as_bytes()),
        parsed.test_hmac_key_hex
    );
    let key = parsed.test_hmac_key_utf8.as_bytes();

    for vec in &parsed.vectors {
        let mut expected_domain = vec.domain_ascii.as_bytes().to_vec();
        expected_domain.push(0);
        assert_eq!(
            hex::encode(&expected_domain),
            vec.domain_hex_with_nul,
            "domain_hex_with_nul discordant pour {}",
            vec.id
        );

        let jcs = serde_jcs::to_string(&vec.payload_without_signature)
            .unwrap_or_else(|e| panic!("serde_jcs failed for {}: {e}", vec.id));
        assert_eq!(
            jcs, vec.jcs_utf8,
            "canonisation RFC 8785 JCS UTF-8 divergente pour {}",
            vec.id
        );
        assert_eq!(
            hex::encode(jcs.as_bytes()),
            vec.jcs_hex,
            "canonisation RFC 8785 JCS hex divergente pour {}",
            vec.id
        );

        let sig = hmac_sha256_hex_with_domain(key, &expected_domain, jcs.as_bytes())
            .unwrap_or_else(|e| panic!("hmac failed for {}: {e}", vec.id));
        assert_eq!(
            sig, vec.expected_signature_sha256,
            "signature HMAC-SHA256 divergente pour {}",
            vec.id
        );
        verify_hmac_sha256_hex_with_domain(key, &expected_domain, jcs.as_bytes(), &sig)
            .unwrap_or_else(|e| panic!("verify_hmac failed for {}: {e}", vec.id));
    }
}

async fn spawn_one_shot_health_server(
    body: String,
    kid_header: Option<&'static str>,
) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let mut req_buf = [0u8; 4096];
        let _ = stream.read(&mut req_buf).await;
        let kid_line = kid_header
            .map(|k| format!("x-unleash-guard-key-id: {k}\r\n"))
            .unwrap_or_default();
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n{kid_line}content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.shutdown().await;
    });
    addr
}

fn signed_health_json(key: Option<&[u8]>) -> String {
    let mut resp = GuardHealthResponse {
        schema_version: String::from("unleash.guard.v1"),
        status: WireHealthStatus::Healthy,
        contract_version: String::from("unleash.guard.v1"),
        policy_version: String::from("12"),
        checked_at_ms: 1_764_860_400_123,
        signature_sha256: None,
    };
    if let Some(k) = key {
        resp.sign_hmac(k).expect("sign health");
    }
    serde_json::to_string(&resp).expect("json")
}

#[tokio::test]
async fn t_pnc_g11_hmac_kid_multi_key_rotation_and_fail_closed_rejections() {
    let active_key = b"active-hmac-key-0123456789abcdef".to_vec();
    let prev_key = b"previous-hmac-key-fedcba98765432".to_vec();

    // 1. Clé active + kid actif -> OK.
    let addr = spawn_one_shot_health_server(
        signed_health_json(Some(&active_key)),
        Some("kid-active-2026"),
    )
    .await;
    let cfg = GuardAdapterConfig::builder(format!("http://{addr}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-active-2026", active_key.clone())
        .add_previous_hmac_key("kid-prev-2025", prev_key.clone())
        .build()
        .expect("config");
    let adapter = HttpGuardAdapter::new(cfg).expect("adapter");
    assert!(adapter.probe_health_wire().await.is_ok());

    // 2. Clé précédente + kid précédent -> OK (rotation en recouvrement).
    let addr =
        spawn_one_shot_health_server(signed_health_json(Some(&prev_key)), Some("kid-prev-2025"))
            .await;
    let cfg = GuardAdapterConfig::builder(format!("http://{addr}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-active-2026", active_key.clone())
        .add_previous_hmac_key("kid-prev-2025", prev_key.clone())
        .build()
        .expect("config");
    let adapter = HttpGuardAdapter::new(cfg).expect("adapter");
    assert!(adapter.probe_health_wire().await.is_ok());

    // 3. Cross-kid (signé avec clé active mais annoncé avec kid précédent) -> FAIL CLOSED.
    let addr =
        spawn_one_shot_health_server(signed_health_json(Some(&active_key)), Some("kid-prev-2025"))
            .await;
    let cfg = GuardAdapterConfig::builder(format!("http://{addr}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-active-2026", active_key.clone())
        .add_previous_hmac_key("kid-prev-2025", prev_key.clone())
        .build()
        .expect("config");
    let adapter = HttpGuardAdapter::new(cfg).expect("adapter");
    assert!(matches!(
        adapter.probe_health_wire().await,
        Err(GuardAdapterError::Unauthorized { .. })
    ));

    // 4. kid inconnu -> FAIL CLOSED (zéro repli vers une autre clé).
    let addr = spawn_one_shot_health_server(
        signed_health_json(Some(&active_key)),
        Some("kid-unknown-999"),
    )
    .await;
    let cfg = GuardAdapterConfig::builder(format!("http://{addr}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-active-2026", active_key.clone())
        .add_previous_hmac_key("kid-prev-2025", prev_key.clone())
        .build()
        .expect("config");
    let adapter = HttpGuardAdapter::new(cfg).expect("adapter");
    assert!(matches!(
        adapter.probe_health_wire().await,
        Err(GuardAdapterError::Unauthorized { .. })
    ));

    // 5. Réponse non signée alors que HMAC est configuré -> FAIL CLOSED.
    let addr = spawn_one_shot_health_server(signed_health_json(None), None).await;
    let cfg = GuardAdapterConfig::builder(format!("http://{addr}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-active-2026", active_key.clone())
        .build()
        .expect("config");
    let adapter = HttpGuardAdapter::new(cfg).expect("adapter");
    assert!(matches!(
        adapter.probe_health_wire().await,
        Err(GuardAdapterError::Unauthorized { .. })
    ));

    // 6. Endpoint hors loopback sans HMAC avec require_hmac_off_loopback(true) -> refusé au build.
    let err = GuardAdapterConfig::builder("https://ai-guard.internal:8443")
        .require_hmac_off_loopback(true)
        .build()
        .expect_err("non-loopback without HMAC must fail closed");
    assert!(matches!(err, GuardAdapterError::InvalidConfig { .. }));
}

#[tokio::test]
async fn t_hyp_sys_022_073_085_revocation_optional_audit_unavailable_signed_and_strict() {
    let hmac_key = b"test-revocation-hmac-key-0123456789abcdef";
    let base_nominal = serde_json::json!({
        "schema_version": "unleash.guard.v1",
        "request_id": "0193a8c0-1000-7000-8000-000000000101",
        "revocation_id": "0193a8c0-1000-7000-8000-000000000102",
        "remote_ref": "aig-rev-0193a8c0-1000-7000-8000-000000000102",
        "status": "revoked",
        "subject_kind": "agent",
        "subject_key": "agent:0193a8c0-0004-7000-8000-000000000004",
        "scope": "global",
        "project_id": null,
        "reason": "Revocation under audit outage verification",
        "revision": 42,
        "revoked_at_ms": 1_764_860_415_000_i64,
        "audit_ref": "audit:tenant-a:seq:108"
    });

    // 1. Nominal (sans `audit`) : signature directe JCS/HMAC identique à ai-guard.
    let nominal_jcs = serde_jcs::to_string(&base_nominal).expect("nominal jcs");
    let nominal_sig = hmac_sha256_hex_with_domain(
        hmac_key,
        GUARD_REVOCATION_RESPONSE_HMAC_DOMAIN,
        nominal_jcs.as_bytes(),
    )
    .expect("nominal sig");
    let mut nominal_signed = base_nominal.clone();
    nominal_signed["signature_sha256"] = serde_json::json!(nominal_sig);
    let parsed_nominal =
        WireRevocationResponse::parse_strict(&nominal_signed.to_string()).expect("parse nominal");
    parsed_nominal
        .verify_hmac(hmac_key)
        .expect("verify nominal hmac");

    // 2. Variante `audit: "unavailable"` : acceptée, incluse dans la projection signée, HMAC distinct.
    let mut unavailable = base_nominal.clone();
    unavailable["audit"] = serde_json::json!("unavailable");
    let unavailable_jcs = serde_jcs::to_string(&unavailable).expect("unavailable jcs");
    let unavailable_sig = hmac_sha256_hex_with_domain(
        hmac_key,
        GUARD_REVOCATION_RESPONSE_HMAC_DOMAIN,
        unavailable_jcs.as_bytes(),
    )
    .expect("unavailable sig");
    assert_ne!(
        unavailable_sig, nominal_sig,
        "HMAC must cover optional audit=unavailable"
    );
    let mut unavailable_signed = unavailable.clone();
    unavailable_signed["signature_sha256"] = serde_json::json!(unavailable_sig);
    let parsed_unavail = WireRevocationResponse::parse_strict(&unavailable_signed.to_string())
        .expect("parse audit=unavailable");
    parsed_unavail
        .verify_hmac(hmac_key)
        .expect("verify audit=unavailable hmac");

    // 3. Rejet d'une signature nominale réutilisée sur `audit: "unavailable"` (tampering).
    let mut forged = unavailable.clone();
    forged["signature_sha256"] = serde_json::json!(nominal_sig);
    let parsed_forged =
        WireRevocationResponse::parse_strict(&forged.to_string()).expect("parse forged");
    assert!(matches!(
        parsed_forged.verify_hmac(hmac_key),
        Err(GuardAdapterError::Unauthorized { .. })
    ));

    // 4. Rejets stricts : `audit: null`, valeur inconnue, champ supplémentaire.
    for invalid_mut in [
        |v: &mut Value| {
            v["audit"] = Value::Null;
        },
        |v: &mut Value| {
            v["audit"] = serde_json::json!("degraded");
        },
        |v: &mut Value| {
            v["audit"] = serde_json::json!("");
        },
        |v: &mut Value| {
            v["extra_field"] = serde_json::json!("forbidden");
        },
    ] {
        let mut candidate = base_nominal.clone();
        invalid_mut(&mut candidate);
        assert!(
            WireRevocationResponse::parse_strict(&candidate.to_string()).is_err(),
            "must reject invalid revocation payload: {candidate}"
        );
    }

    // 5. Aller-retour HTTP réel `read_revocation` : distingue l'audit différé + rejette HMAC falsifié.
    let addr = spawn_one_shot_health_server(unavailable_signed.to_string(), None).await;
    let cfg = GuardAdapterConfig::builder(format!("http://{addr}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-rev", hmac_key.to_vec())
        .build()
        .expect("config");
    let adapter = HttpGuardAdapter::new(cfg).expect("adapter");
    let receipt = adapter
        .read_revocation("0193a8c0-1000-7000-8000-000000000102")
        .await
        .expect("read_revocation with signed audit=unavailable");
    assert_eq!(
        receipt.remote_ref,
        "aig-rev-0193a8c0-1000-7000-8000-000000000102"
    );
    assert!(
        receipt.audit_deferred,
        "receipt must distinguish deferred audit when ai-guard returns audit=unavailable"
    );

    let addr_nominal = spawn_one_shot_health_server(nominal_signed.to_string(), None).await;
    let cfg_nom = GuardAdapterConfig::builder(format!("http://{addr_nominal}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-rev", hmac_key.to_vec())
        .build()
        .expect("config");
    let adapter_nom = HttpGuardAdapter::new(cfg_nom).expect("adapter");
    let nom_receipt = adapter_nom
        .read_revocation("0193a8c0-1000-7000-8000-000000000102")
        .await
        .expect("read_revocation nominal");
    assert!(
        !nom_receipt.audit_deferred,
        "nominal revocation must have audit_deferred=false"
    );

    let addr_forged = spawn_one_shot_health_server(forged.to_string(), None).await;
    let cfg_forged = GuardAdapterConfig::builder(format!("http://{addr_forged}"))
        .allow_loopback_http(true)
        .hmac_key_with_id("kid-rev", hmac_key.to_vec())
        .build()
        .expect("config");
    let adapter_forged = HttpGuardAdapter::new(cfg_forged).expect("adapter");
    assert!(matches!(
        adapter_forged
            .read_revocation("0193a8c0-1000-7000-8000-000000000102")
            .await,
        Err(GuardAdapterError::Unauthorized { .. })
    ));
}
