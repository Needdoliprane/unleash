// SPDX-License-Identifier: Apache-2.0
//! Mandat 08: Vérification stricte de consommation du bundle `aifm.workflow-execution.v1`
//! (pièces jointes assainies CDR / trusted, zéro original brut, intégrité SHA-256 des pages PNG).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::similar_names,
    clippy::indexing_slicing
)]

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use unleash_aifm_bootstrap::{
    AifmHttpClient, BootstrapError, HEADER_RECEIPT_SHA256, InstallationTrustConfig,
    LoadedTrustMaterial, SCHEMA_ATTACHMENT_PAGE_REQUEST_V1, SCHEMA_ATTACHMENT_PAGE_RESPONSE_V1,
    SCHEMA_MANIFEST_V2, SCHEMA_WORKFLOW_EXECUTION_V1, WorkerMissionManifest,
    WorkerWebhookAttachmentPageRequest, decode_webhook_attachment_page_strict,
    materialize_workflow_execution_bundle, prefixed_sha256,
};
use unleash_domain::Sha256Digest;
use unleash_testkit::local_test_dir;
use uuid::Uuid;
use zeroize::Zeroizing;

fn sample_manifest_with_bundle(bundle: &serde_json::Value) -> serde_json::Value {
    let wf_bytes = b"version = 1\nname = \"analyse-candidature-rh\"\n";
    let wf_digest = prefixed_sha256(wf_bytes);
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, wf_bytes);
    let zero_sha = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    json!({
        "schema_version": SCHEMA_MANIFEST_V2,
        "mission": {
            "mission_id": "11111111-1111-4111-8111-111111111111",
            "tenant_id": "22222222-2222-4222-8222-222222222222",
            "project_id": "33333333-3333-4333-8333-333333333333",
            "run_id": "44444444-4444-4444-8444-444444444444",
            "attempt_id": "55555555-5555-4555-8555-555555555555",
            "generation": 1,
            "workflow": "analyse-candidature-rh",
            "revision": 1,
            "installation_id": "66666666-6666-4666-8666-666666666666",
            "policy_digest": zero_sha,
            "image_digest": zero_sha,
            "expires_at": 1_900_000_000
        },
        "workflow": {
            "name": "analyse-candidature-rh",
            "revision": 1,
            "digest": wf_digest,
            "content_base64": b64,
            "published_by": "webhook:77777777-7777-4777-8777-777777777777"
        },
        "admission_id": "88888888-8888-4888-8888-888888888888",
        "mission_kind": "workflow_run",
        "allow_external": false,
        "model_policy": "local_only",
        "workflow_execution_bundle": bundle
    })
}

#[test]
fn consumes_valid_cdr_sanitized_bundle_and_verifies_page_sha256() {
    let png_bytes = b"\x89PNG\r\n\x1a\nFAKE_CLEAN_PIXEL_STREAM";
    let page_sha = prefixed_sha256(png_bytes);
    let wf_sha = "sha256:4a9c3b8e0d1274f9e2b65a1c8d7e9f0123456789abcdef0123456789abcdef01";
    let att_id = "99999999-9999-4999-8999-999999999999";

    let raw = sample_manifest_with_bundle(&json!({
        "schema_version": SCHEMA_WORKFLOW_EXECUTION_V1,
        "event_uid": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        "trigger_id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
        "trust_mode": "untrusted",
        "workflow_sha256": wf_sha,
        "inputs": { "candidat_nom": "Alice Martin", "poste_ref": "rust-sr-01" },
        "attachments": [{
            "attachment_id": att_id,
            "filename": "cv_alice.pdf",
            "detected_mime": "application/pdf",
            "trust_mode": "untrusted",
            "cdr_status": "SANITIZED",
            "sanitized_pages_count": 1,
            "sanitized_pages": [{
                "page_number": 1,
                "mime": "image/png",
                "sha256": page_sha,
                "width": 800,
                "height": 1040,
                "size_bytes": png_bytes.len()
            }],
            "sanitized_text": "Alice Martin - Ingenieure Rust",
            "cdr_report": { "verdict": "SANITIZED", "neutralized_elements": ["pdf_javascript"] }
        }],
        "c14_relay": {
            "endpoint": "/internal/v1/worker-missions/llm-relay",
            "zero_secret": true
        },
        "guardport": {
            "version": "v1.1",
            "require_approval_for_external_effects": true,
            "mfa_acr": "urn:ovpt:loa:2"
        }
    }));

    let manifest: WorkerMissionManifest = serde_json::from_value(raw).expect("valid manifest");
    let bundle = manifest
        .workflow_execution_bundle
        .as_ref()
        .expect("bundle present");
    assert_eq!(bundle.inputs["candidat_nom"], "Alice Martin");
    assert!(
        bundle
            .verify_sanitized_page_bytes(att_id, 1, png_bytes)
            .is_ok()
    );
    // Tampered bytes or non-PNG rejected fail-closed!
    assert!(
        bundle
            .verify_sanitized_page_bytes(att_id, 1, b"%PDF-raw-unsanitized")
            .is_err()
    );
    assert!(
        bundle
            .verify_sanitized_page_bytes(att_id, 1, b"\x89PNG\r\n\x1a\nTAMPERED")
            .is_err()
    );
}

#[test]
fn rejects_unsanitized_untrusted_attachment_or_non_zero_secret_relay() {
    let wf_sha = "sha256:4a9c3b8e0d1274f9e2b65a1c8d7e9f0123456789abcdef0123456789abcdef01";
    let bad_unsanitized = sample_manifest_with_bundle(&json!({
        "schema_version": SCHEMA_WORKFLOW_EXECUTION_V1,
        "event_uid": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        "trigger_id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
        "trust_mode": "untrusted",
        "workflow_sha256": wf_sha,
        "inputs": {},
        "attachments": [{
            "attachment_id": "99999999-9999-4999-8999-999999999999",
            "filename": "cv.pdf",
            "detected_mime": "application/pdf",
            "trust_mode": "untrusted",
            "cdr_status": "DIRECT_TRUSTED",
            "sanitized_pages_count": 0,
            "sanitized_pages": []
        }],
        "c14_relay": { "endpoint": "/internal/v1/worker-missions/llm-relay", "zero_secret": true },
        "guardport": { "version": "v1.1", "require_approval_for_external_effects": true, "mfa_acr": "urn:ovpt:loa:2" }
    }));
    assert!(serde_json::from_value::<WorkerMissionManifest>(bad_unsanitized).is_err());

    let bad_zero_secret = sample_manifest_with_bundle(&json!({
        "schema_version": SCHEMA_WORKFLOW_EXECUTION_V1,
        "event_uid": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        "trigger_id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
        "trust_mode": "untrusted",
        "workflow_sha256": wf_sha,
        "inputs": {},
        "attachments": [],
        "c14_relay": { "endpoint": "/internal/v1/worker-missions/llm-relay", "zero_secret": false },
        "guardport": { "version": "v1.1", "require_approval_for_external_effects": true, "mfa_acr": "urn:ovpt:loa:2" }
    }));
    assert!(serde_json::from_value::<WorkerMissionManifest>(bad_zero_secret).is_err());
}

#[test]
fn decodes_and_verifies_webhook_attachment_page_wire_contract() {
    let png_bytes = b"\x89PNG\r\n\x1a\nCLEAN_RASTER_PAGE_BYTES";
    let page_sha = prefixed_sha256(png_bytes);
    let page_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png_bytes);
    let att_uuid = Uuid::parse_str("99999999-9999-4999-8999-999999999999").expect("uuid");
    let mission_uuid = Uuid::parse_str("11111111-1111-4111-8111-111111111111").expect("uuid");
    let attempt_uuid = Uuid::parse_str("55555555-5555-4555-8555-555555555555").expect("uuid");
    let wf_sha = "sha256:4a9c3b8e0d1274f9e2b65a1c8d7e9f0123456789abcdef0123456789abcdef01";

    let req = WorkerWebhookAttachmentPageRequest::new(mission_uuid, attempt_uuid, att_uuid, 1);
    assert_eq!(req.schema_version, SCHEMA_ATTACHMENT_PAGE_REQUEST_V1);

    let manifest: WorkerMissionManifest = serde_json::from_value(sample_manifest_with_bundle(&json!({
        "schema_version": SCHEMA_WORKFLOW_EXECUTION_V1,
        "event_uid": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        "trigger_id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
        "trust_mode": "untrusted",
        "workflow_sha256": wf_sha,
        "inputs": {},
        "attachments": [{
            "attachment_id": att_uuid.to_string(),
            "filename": "cv.pdf",
            "detected_mime": "application/pdf",
            "trust_mode": "untrusted",
            "cdr_status": "SANITIZED",
            "sanitized_pages_count": 1,
            "sanitized_pages": [{
                "page_number": 1,
                "mime": "image/png",
                "sha256": page_sha,
                "width": 640,
                "height": 820,
                "size_bytes": png_bytes.len()
            }]
        }],
        "c14_relay": { "endpoint": "/internal/v1/worker-missions/llm-relay", "zero_secret": true },
        "guardport": { "version": "v1.1", "require_approval_for_external_effects": true, "mfa_acr": "urn:ovpt:loa:2" }
    })))
    .expect("manifest");
    let bundle = manifest.workflow_execution_bundle.as_ref().expect("bundle");

    let wire_resp = json!({
        "schema_version": SCHEMA_ATTACHMENT_PAGE_RESPONSE_V1,
        "attachment_id": att_uuid.to_string(),
        "page_number": 1,
        "mime": "image/png",
        "sha256": page_sha,
        "width": 640,
        "height": 820,
        "content_base64": page_b64
    });
    let resp = decode_webhook_attachment_page_strict(wire_resp.to_string().as_bytes())
        .expect("decode page response");
    let verified = resp.decode_and_verify_png(bundle).expect("verified PNG");
    assert_eq!(verified, png_bytes);

    // Tampered base64 content MUST fail closed even with matching JSON structure
    let tampered_resp = json!({
        "schema_version": SCHEMA_ATTACHMENT_PAGE_RESPONSE_V1,
        "attachment_id": att_uuid.to_string(),
        "page_number": 1,
        "mime": "image/png",
        "sha256": page_sha,
        "width": 640,
        "height": 820,
        "content_base64": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"\x89PNG\r\n\x1a\nEVIL")
    });
    let decoded_bad = decode_webhook_attachment_page_strict(tampered_resp.to_string().as_bytes())
        .expect("wire syntax ok");
    assert!(decoded_bad.decode_and_verify_png(bundle).is_err());
}

fn spawn_mock_mtls_c12_page_server(
    response_body: Vec<u8>,
) -> (
    String,
    InstallationTrustConfig,
    LoadedTrustMaterial,
    tempfile::TempDir,
) {
    let dir = local_test_dir("webhook-bundle-mtls").expect("tempdir");
    let root = dir.path();
    let openssl = if Path::new("/usr/bin/openssl").is_file() {
        "/usr/bin/openssl"
    } else {
        "openssl"
    };
    let run_ssl = |args: &[&str]| {
        let out = Command::new(openssl)
            .args(args)
            .current_dir(root)
            .output()
            .expect("openssl");
        assert!(
            out.status.success(),
            "openssl {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    std::fs::write(
        root.join("ext.cnf"),
        "[req]\ndistinguished_name=dn\n[dn]\n\
         [ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n\
         [server]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n\
         [client]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=clientAuth\n",
    )
    .expect("ext.cnf");

    run_ssl(&[
        "ecparam",
        "-name",
        "prime256v1",
        "-genkey",
        "-noout",
        "-out",
        "ca.key",
    ]);
    run_ssl(&[
        "req",
        "-new",
        "-x509",
        "-key",
        "ca.key",
        "-out",
        "ca.crt",
        "-days",
        "1",
        "-subj",
        "/CN=WebhookBundleTestCA",
        "-config",
        "ext.cnf",
        "-extensions",
        "ca",
    ]);
    for (name, ext) in [("server", "server"), ("client", "client")] {
        let key = format!("{name}.key");
        let csr = format!("{name}.csr");
        let crt = format!("{name}.crt");
        run_ssl(&[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            &key,
        ]);
        run_ssl(&[
            "req",
            "-new",
            "-key",
            &key,
            "-out",
            &csr,
            "-subj",
            &format!("/CN={name}"),
            "-config",
            "ext.cnf",
        ]);
        run_ssl(&[
            "x509",
            "-req",
            "-in",
            &csr,
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            &crt,
            "-days",
            "1",
            "-sha256",
            "-extfile",
            "ext.cnf",
            "-extensions",
            ext,
        ]);
    }
    run_ssl(&[
        "x509",
        "-in",
        "server.crt",
        "-outform",
        "DER",
        "-out",
        "server.der",
    ]);
    run_ssl(&[
        "pkcs8",
        "-topk8",
        "-nocrypt",
        "-in",
        "server.key",
        "-outform",
        "DER",
        "-out",
        "server.pk8.der",
    ]);

    let server_cert =
        CertificateDer::from(std::fs::read(root.join("server.der")).expect("server.der"));
    let server_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        std::fs::read(root.join("server.pk8.der")).expect("server.pk8.der"),
    ));
    let _ = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().install_default();
    let srv_cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![server_cert], server_key)
        .expect("server tls cfg");
    let acceptor = TlsAcceptor::from(Arc::new(srv_cfg));

    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    std_listener.set_nonblocking(true).expect("nonblocking");
    let port = std_listener.local_addr().expect("addr").port();
    let listener = TcpListener::from_std(std_listener).expect("tokio listener");

    let body_digest = prefixed_sha256(&response_body);
    tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await
            && let Ok(mut tls) = acceptor.accept(stream).await
        {
            let mut buf = vec![0u8; 4096];
            let _ = tls.read(&mut buf).await;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nCache-Control: no-store\r\n{HEADER_RECEIPT_SHA256}: {body_digest}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response_body.len()
            );
            let _ = tls.write_all(header.as_bytes()).await;
            let _ = tls.write_all(&response_body).await;
            let _ = tls.shutdown().await;
        }
    });

    let origin = format!("https://127.0.0.1:{port}");
    let ca_pem = std::fs::read(root.join("ca.crt")).expect("ca.crt");
    let mut client_id = std::fs::read(root.join("client.crt")).expect("client.crt");
    client_id.push(b'\n');
    client_id.extend_from_slice(&std::fs::read(root.join("client.key")).expect("client.key"));

    let digest: Sha256Digest =
        "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            .parse()
            .expect("digest");
    let trust = InstallationTrustConfig {
        base_origin: origin.clone(),
        allowed_bootstrap_origins: BTreeSet::from([origin.clone()]),
        expected_installation_id: Uuid::from_u128(0x6666_6666_6666_4666_8666_6666_6666_6666),
        server_ca_pem_path: root.join("ca.crt"),
        client_cert_pem_path: root.join("client.crt"),
        client_key_pem_path: root.join("client.key"),
        bearer_token_path: None,
        expected_policy_digest: digest,
        expected_image_digest: digest,
        unleash_revision: String::from("0123456789abcdef0123456789abcdef01234567"),
        allow_external: false,
        model_policy: None,
        egress_profile: None,
        tool_proxy_url: None,
        pod_uid: None,
        checkpoint_digest: None,
        tenant_id: None,
        data_workspace_scope: None,
    };
    let material = LoadedTrustMaterial {
        server_ca_pem: ca_pem,
        client_identity_pem: Zeroizing::new(client_id),
        bearer_token: None,
    };
    (origin, trust, material, dir)
}

#[tokio::test]
async fn materializes_verified_sanitized_png_pages_over_mtls_and_never_loads_raw_originals() {
    let png_bytes = b"\x89PNG\r\n\x1a\nCLEAN_RASTER_CV_PAGE_1";
    let page_sha = prefixed_sha256(png_bytes);
    let page_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png_bytes);
    let att_uuid = Uuid::parse_str("99999999-9999-4999-8999-999999999999").expect("uuid");
    let mission_uuid = Uuid::parse_str("11111111-1111-4111-8111-111111111111").expect("uuid");
    let attempt_uuid = Uuid::parse_str("55555555-5555-4555-8555-555555555555").expect("uuid");
    let wf_sha = "sha256:4a9c3b8e0d1274f9e2b65a1c8d7e9f0123456789abcdef0123456789abcdef01";

    let resp_json = json!({
        "schema_version": SCHEMA_ATTACHMENT_PAGE_RESPONSE_V1,
        "attachment_id": att_uuid.to_string(),
        "page_number": 1,
        "mime": "image/png",
        "sha256": page_sha,
        "width": 800,
        "height": 1040,
        "content_base64": page_b64
    });
    let (_origin, trust, material, tmp) =
        spawn_mock_mtls_c12_page_server(resp_json.to_string().into_bytes());
    let client = AifmHttpClient::new(&trust, &material).expect("client");

    let manifest: WorkerMissionManifest = serde_json::from_value(sample_manifest_with_bundle(&json!({
        "schema_version": SCHEMA_WORKFLOW_EXECUTION_V1,
        "event_uid": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        "trigger_id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
        "trust_mode": "untrusted",
        "workflow_sha256": wf_sha,
        "inputs": { "candidat_nom": "Camille Laurent", "poste_ref": "ENG-RUST-01" },
        "attachments": [{
            "attachment_id": att_uuid.to_string(),
            "filename": "cv_camille.pdf",
            "detected_mime": "application/pdf",
            "trust_mode": "untrusted",
            "cdr_status": "SANITIZED",
            "sanitized_pages_count": 1,
            "sanitized_pages": [{
                "page_number": 1,
                "mime": "image/png",
                "sha256": page_sha,
                "width": 800,
                "height": 1040,
                "size_bytes": png_bytes.len()
            }],
            "sanitized_text": "Camille Laurent - Staff Rust Engineer"
        }],
        "c14_relay": { "endpoint": "/internal/v1/worker-missions/llm-relay", "zero_secret": true },
        "guardport": { "version": "v1.1", "require_approval_for_external_effects": true, "mfa_acr": "urn:ovpt:loa:2" }
    })))
    .expect("manifest");
    let bundle = manifest.workflow_execution_bundle.as_ref().expect("bundle");

    let out_root = tmp.path().join("sanitized-bundles");
    let mat = materialize_workflow_execution_bundle(
        &client,
        mission_uuid,
        attempt_uuid,
        bundle,
        &out_root,
    )
    .await
    .expect("materialize ok");

    assert_eq!(mat.attachments.len(), 1);
    assert_eq!(mat.attachments[0].pages.len(), 1);
    let png_path = &mat.attachments[0].pages[0].local_path;
    assert_eq!(std::fs::read(png_path).expect("png bytes"), png_bytes);
    assert_eq!(
        std::fs::metadata(png_path)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let txt_path = mat.attachments[0]
        .sanitized_text_path
        .as_ref()
        .expect("sanitized_text_path");
    assert_eq!(
        std::fs::read_to_string(txt_path).expect("txt"),
        "Camille Laurent - Staff Rust Engineer"
    );
    let inputs_path = mat.workspace_dir.join("inputs.json");
    let inputs_raw = std::fs::read_to_string(&inputs_path).expect("inputs.json");
    assert!(inputs_raw.contains("Camille Laurent"));
    assert!(!inputs_raw.contains("quarantine"));
}

#[tokio::test]
async fn materialization_fails_closed_on_tampered_png_or_raw_pdf_and_writes_zero_files() {
    let expected_png = b"\x89PNG\r\n\x1a\nEXPECTED_CLEAN_PAGE";
    let expected_sha = prefixed_sha256(expected_png);
    let att_uuid = Uuid::parse_str("99999999-9999-4999-8999-999999999999").expect("uuid");
    let mission_uuid = Uuid::parse_str("11111111-1111-4111-8111-111111111111").expect("uuid");
    let attempt_uuid = Uuid::parse_str("55555555-5555-4555-8555-555555555555").expect("uuid");
    let wf_sha = "sha256:4a9c3b8e0d1274f9e2b65a1c8d7e9f0123456789abcdef0123456789abcdef01";

    // Malicious/tampered server attempts to return raw PDF bytes instead of sanitized PNG
    let evil_resp = json!({
        "schema_version": SCHEMA_ATTACHMENT_PAGE_RESPONSE_V1,
        "attachment_id": att_uuid.to_string(),
        "page_number": 1,
        "mime": "image/png",
        "sha256": expected_sha,
        "width": 800,
        "height": 1040,
        "content_base64": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"%PDF-1.4 /OpenAction /JavaScript")
    });
    let (_origin, trust, material, tmp) =
        spawn_mock_mtls_c12_page_server(evil_resp.to_string().into_bytes());
    let client = AifmHttpClient::new(&trust, &material).expect("client");

    let manifest: WorkerMissionManifest = serde_json::from_value(sample_manifest_with_bundle(&json!({
        "schema_version": SCHEMA_WORKFLOW_EXECUTION_V1,
        "event_uid": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        "trigger_id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
        "trust_mode": "untrusted",
        "workflow_sha256": wf_sha,
        "inputs": {},
        "attachments": [{
            "attachment_id": att_uuid.to_string(),
            "filename": "cv.pdf",
            "detected_mime": "application/pdf",
            "trust_mode": "untrusted",
            "cdr_status": "SANITIZED",
            "sanitized_pages_count": 1,
            "sanitized_pages": [{
                "page_number": 1,
                "mime": "image/png",
                "sha256": expected_sha,
                "width": 800,
                "height": 1040,
                "size_bytes": expected_png.len()
            }]
        }],
        "c14_relay": { "endpoint": "/internal/v1/worker-missions/llm-relay", "zero_secret": true },
        "guardport": { "version": "v1.1", "require_approval_for_external_effects": true, "mfa_acr": "urn:ovpt:loa:2" }
    })))
    .expect("manifest");
    let bundle = manifest.workflow_execution_bundle.as_ref().expect("bundle");

    let out_root = tmp.path().join("sanitized-bundles-fail");
    let err = materialize_workflow_execution_bundle(
        &client,
        mission_uuid,
        attempt_uuid,
        bundle,
        &out_root,
    )
    .await
    .expect_err("tampered raw PDF must fail closed");
    assert!(
        matches!(err, BootstrapError::IntegrityViolation { .. }),
        "{err:?}"
    );
    assert!(
        !out_root.exists(),
        "zero files must be written on integrity failure"
    );

    // Bundle containing quarantine_s3_key MUST be rejected by deny_unknown_fields
    let bad_quarantine = sample_manifest_with_bundle(&json!({
        "schema_version": SCHEMA_WORKFLOW_EXECUTION_V1,
        "event_uid": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        "trigger_id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
        "trust_mode": "untrusted",
        "workflow_sha256": wf_sha,
        "inputs": {},
        "attachments": [{
            "attachment_id": att_uuid.to_string(),
            "filename": "cv.pdf",
            "detected_mime": "application/pdf",
            "trust_mode": "untrusted",
            "cdr_status": "SANITIZED",
            "quarantine_s3_key": "quarantine/webhooks/secret.enc",
            "sanitized_pages_count": 0,
            "sanitized_pages": []
        }],
        "c14_relay": { "endpoint": "/internal/v1/worker-missions/llm-relay", "zero_secret": true },
        "guardport": { "version": "v1.1", "require_approval_for_external_effects": true, "mfa_acr": "urn:ovpt:loa:2" }
    }));
    assert!(serde_json::from_value::<WorkerMissionManifest>(bad_quarantine).is_err());
}
