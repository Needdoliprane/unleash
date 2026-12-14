// SPDX-License-Identifier: Apache-2.0
//! ADR-28 Axe C & Sécurité — Tests exhaustifs sur serveur HTTPS/mTLS `rustls` éphémère,
//! inventaire passif `/v1/models` & `/v1beta/models`, locaux élargis (`mlx`, `vllm`, `sglang`,
//! `ramalama`, `localai`, `jan`) et contre-tests souveraineté / secrets / anti-faux-local.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::server::WebPkiClientVerifier;
use tokio_rustls::rustls::{RootCertStore, ServerConfig, crypto::aws_lc_rs};
use unleash_domain::ModelPolicy;
use unleash_model_router::aifm_relay::{
    AifmLlmRelayRequest, LlmRelayCapability, SCHEMA_LLM_RELAY_REQUEST_V2,
};
use unleash_model_router::local_pro::{
    LocalProBackendKind, LocalProChatMessage, LocalProClient, LocalProError,
    LocalProInferencePolicy, LocalProInferenceRequest,
};
use unleash_model_router::tls::{
    GeminiInventoryAuth, ProviderTransportSecurity, SovereigntyError, TlsTransportError,
    build_provider_http_client, discover_gemini_models, discover_openai_models,
    validate_endpoint_url_for_placement, validate_fallback_sovereignty,
};
use unleash_protocol::{PlacementClass, ProviderTlsConfig};
use unleash_testkit::local_test_dir;

type TestResult = Result<(), Box<dyn Error>>;

struct TestPki {
    _dir: tempfile::TempDir,
    ca_crt_path: PathBuf,
    wrong_ca_crt_path: PathBuf,
    client_crt_path: PathBuf,
    client_key_path: PathBuf,
    client_key_world_readable_path: PathBuf,
    https_server_config: Arc<ServerConfig>,
    mtls_server_config: Arc<ServerConfig>,
}

fn generate_test_pki() -> Result<TestPki, Box<dyn Error>> {
    let dir = local_test_dir("adr28-tls-mtls")?;
    let root = dir.path();
    let openssl_bin = if Path::new("/usr/bin/openssl").is_file() {
        "/usr/bin/openssl"
    } else {
        "openssl"
    };
    let run = |args: &[&str]| -> Result<(), Box<dyn Error>> {
        let out = Command::new(openssl_bin)
            .args(args)
            .current_dir(root)
            .output()?;
        if !out.status.success() {
            return Err(format!(
                "openssl {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            )
            .into());
        }
        Ok(())
    };
    let gen_pkcs8 = |name: &str| -> Result<(), Box<dyn Error>> {
        let ec = format!("{name}.ec");
        run(&[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            &ec,
        ])?;
        run(&["pkcs8", "-topk8", "-nocrypt", "-in", &ec, "-out", name])?;
        fs::remove_file(root.join(&ec))?;
        fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o600))?;
        Ok(())
    };

    fs::write(
        root.join("ext.cnf"),
        br"[req]
distinguished_name=dn
[dn]
[ca]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
[server]
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
[client]
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=clientAuth
",
    )?;

    gen_pkcs8("ca.key")?;
    run(&[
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
        "/CN=ADR28-Private-CA",
        "-config",
        "ext.cnf",
        "-extensions",
        "ca",
    ])?;
    run(&["x509", "-in", "ca.crt", "-outform", "DER", "-out", "ca.der"])?;

    // Unrelated second CA for negative untrusted-CA counter-test
    gen_pkcs8("wrong-ca.key")?;
    run(&[
        "req",
        "-new",
        "-x509",
        "-key",
        "wrong-ca.key",
        "-out",
        "wrong-ca.crt",
        "-days",
        "1",
        "-subj",
        "/CN=ADR28-Wrong-CA",
        "-config",
        "ext.cnf",
        "-extensions",
        "ca",
    ])?;

    for (name, ext) in [("server", "server"), ("client", "client")] {
        let key = format!("{name}.key");
        let csr = format!("{name}.csr");
        let crt = format!("{name}.crt");
        let der = format!("{name}.der");
        let key_der = format!("{name}-key.der");
        gen_pkcs8(&key)?;
        run(&[
            "req",
            "-new",
            "-key",
            &key,
            "-out",
            &csr,
            "-subj",
            &format!("/CN={name}.adr28.local"),
        ])?;
        run(&[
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
        ])?;
        run(&["x509", "-in", &crt, "-outform", "DER", "-out", &der])?;
        run(&[
            "pkcs8", "-topk8", "-nocrypt", "-in", &key, "-outform", "DER", "-out", &key_der,
        ])?;
    }

    // Copy client key with insecure 0644 permissions for negative permission check
    let bad_key = root.join("client-insecure.key");
    fs::copy(root.join("client.key"), &bad_key)?;
    fs::set_permissions(&bad_key, fs::Permissions::from_mode(0o644))?;

    let provider = Arc::new(aws_lc_rs::default_provider());
    let ca_der = CertificateDer::from(fs::read(root.join("ca.der"))?);
    let server_der = CertificateDer::from(fs::read(root.join("server.der"))?);
    let server_key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(fs::read(
        root.join("server-key.der"),
    )?));

    let https_cfg = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![server_der.clone()], server_key_der.clone_key())?;

    let mut roots = RootCertStore::empty();
    roots.add(ca_der)?;
    let verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone()).build()?;
    let mtls_cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![server_der], server_key_der)?;

    Ok(TestPki {
        ca_crt_path: root.join("ca.crt"),
        wrong_ca_crt_path: root.join("wrong-ca.crt"),
        client_crt_path: root.join("client.crt"),
        client_key_path: root.join("client.key"),
        client_key_world_readable_path: bad_key,
        https_server_config: Arc::new(https_cfg),
        mtls_server_config: Arc::new(mtls_cfg),
        _dir: dir,
    })
}

async fn spawn_tls_fixture(
    server_config: Arc<ServerConfig>,
    status_line: &'static str,
    body: &'static str,
    extra_response_headers: &'static str,
) -> (
    SocketAddr,
    Arc<Mutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let acceptor = TlsAcceptor::from(server_config);
    let observed = Arc::new(Mutex::new(Vec::new()));
    let observed_clone = observed.clone();
    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let observed = observed_clone.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(stream).await else {
                    return;
                };
                let mut buf = vec![0_u8; 8192];
                let Ok(n) = tls.read(&mut buf).await else {
                    return;
                };
                let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                if let Ok(mut guard) = observed.lock() {
                    guard.push(req_str);
                }
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra_response_headers}Connection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = tls.write_all(resp.as_bytes()).await;
                let _ = tls.shutdown().await;
            });
        }
    });
    (addr, observed, handle)
}

#[tokio::test]
async fn t_adr28_selfhosted_https_private_ca_and_mtls_fail_closed() -> TestResult {
    let pki = generate_test_pki()?;
    let models_body = r#"{"object":"list","data":[{"id":"Qwen/Qwen3-32B","owned_by":"vllm"},{"id":"custom-lora-v2","owned_by":"internal"}]}"#;

    // 1. Server with private CA (no client cert required)
    let (https_addr, observed_https, h1) =
        spawn_tls_fixture(pki.https_server_config.clone(), "200 OK", models_body, "").await;

    // Valid private CA + extra non-secret header -> succeeds
    let mut sec_ok = ProviderTransportSecurity::new(
        PlacementClass::SelfHostedPrivate,
        Duration::from_secs(2),
        Duration::from_secs(5),
    );
    sec_ok.allow_loopback_for_tests = true;
    sec_ok.tls = Some(ProviderTlsConfig {
        ca_cert_file: Some(pki.ca_crt_path.to_string_lossy().into_owned()),
        client_cert_file: None,
        client_key_file: None,
    });
    sec_ok
        .extra_headers
        .insert("X-Title".to_owned(), "OVPT-Unleash-Test".to_owned());

    let inv = discover_openai_models(
        &format!("https://127.0.0.1:{}/v1/models", https_addr.port()),
        &sec_ok,
        Some("vllm-internal-token"),
    )
    .await?;
    assert_eq!(inv.data.len(), 2);
    assert_eq!(inv.data[0].id, "Qwen/Qwen3-32B");
    assert_eq!(inv.data[1].id, "custom-lora-v2");
    let raw_req = observed_https.lock().unwrap().join("\n");
    assert!(
        raw_req
            .to_ascii_lowercase()
            .contains("x-title: ovpt-unleash-test")
    );

    // Wrong CA -> MUST fail closed (never danger_accept_invalid_certs)
    let mut sec_wrong_ca = sec_ok.clone();
    sec_wrong_ca.tls = Some(ProviderTlsConfig {
        ca_cert_file: Some(pki.wrong_ca_crt_path.to_string_lossy().into_owned()),
        client_cert_file: None,
        client_key_file: None,
    });
    let err_wrong = discover_openai_models(
        &format!("https://127.0.0.1:{}/v1/models", https_addr.port()),
        &sec_wrong_ca,
        None,
    )
    .await
    .expect_err("wrong CA must fail closed");
    assert!(matches!(err_wrong, TlsTransportError::NetworkFailed));

    // Missing custom CA against self-signed private CA -> MUST fail closed
    let mut sec_no_ca = sec_ok.clone();
    sec_no_ca.tls = None;
    let err_no_ca = discover_openai_models(
        &format!("https://127.0.0.1:{}/v1/models", https_addr.port()),
        &sec_no_ca,
        None,
    )
    .await
    .expect_err("untrusted self-signed CA must fail closed");
    assert!(matches!(err_no_ca, TlsTransportError::NetworkFailed));

    // 2. Server requiring strict mTLS client cert
    let (mtls_addr, _, h2) =
        spawn_tls_fixture(pki.mtls_server_config.clone(), "200 OK", models_body, "").await;

    // Missing client cert -> handshake rejected fail-closed
    let err_no_client = discover_openai_models(
        &format!("https://127.0.0.1:{}/v1/models", mtls_addr.port()),
        &sec_ok,
        None,
    )
    .await
    .expect_err("mTLS server must reject client without certificate");
    assert!(matches!(err_no_client, TlsTransportError::NetworkFailed));

    // Valid mTLS client cert + 0600 private key -> succeeds
    let mut sec_mtls = sec_ok.clone();
    sec_mtls.tls = Some(ProviderTlsConfig {
        ca_cert_file: Some(pki.ca_crt_path.to_string_lossy().into_owned()),
        client_cert_file: Some(pki.client_crt_path.to_string_lossy().into_owned()),
        client_key_file: Some(pki.client_key_path.to_string_lossy().into_owned()),
    });
    let inv_mtls = discover_openai_models(
        &format!("https://127.0.0.1:{}/v1/models", mtls_addr.port()),
        &sec_mtls,
        None,
    )
    .await?;
    assert_eq!(inv_mtls.data.len(), 2);

    // Overly permissive 0644 client key -> rejected BEFORE any socket/network I/O!
    let mut sec_bad_perm = sec_ok.clone();
    sec_bad_perm.tls = Some(ProviderTlsConfig {
        ca_cert_file: Some(pki.ca_crt_path.to_string_lossy().into_owned()),
        client_cert_file: Some(pki.client_crt_path.to_string_lossy().into_owned()),
        client_key_file: Some(
            pki.client_key_world_readable_path
                .to_string_lossy()
                .into_owned(),
        ),
    });
    let err_perm = build_provider_http_client(&sec_bad_perm)
        .expect_err("0644 private key must be rejected fail-closed");
    assert!(matches!(
        err_perm,
        TlsTransportError::InsecureKeyPermissions
    ));

    // 3. Gemini passive inventory `GET /v1beta/models` uses `x-goog-api-key` and rejects `?key=`
    let gemini_body = r#"{"models":[{"name":"models/gemini-neon","displayName":"Gemini Neon","supportedGenerationMethods":["generateContent","streamGenerateContent"]}]}"#;
    let (gem_addr, gem_obs, h3) =
        spawn_tls_fixture(pki.https_server_config.clone(), "200 OK", gemini_body, "").await;
    let canary = "AIzaSy-CANARY-NEVER-IN-URL-998877";
    let gem_inv = discover_gemini_models(
        &format!("https://127.0.0.1:{}/v1beta/models", gem_addr.port()),
        &sec_ok,
        GeminiInventoryAuth::GoogleApiKey(canary),
    )
    .await?;
    assert_eq!(gem_inv.models.len(), 1);
    assert_eq!(gem_inv.models[0].short_id(), "gemini-neon");
    let gem_req = gem_obs.lock().unwrap().join("\n");
    assert!(gem_req.starts_with("GET /v1beta/models HTTP/"));
    assert!(!gem_req.contains("?key="));
    assert!(gem_req.to_ascii_lowercase().contains("x-goog-api-key:"));

    // Counter-test: URL containing `?key=` MUST be rejected before opening any socket
    let err_key_url = discover_gemini_models(
        &format!(
            "https://127.0.0.1:{}/v1beta/models?key={canary}",
            gem_addr.port()
        ),
        &sec_ok,
        GeminiInventoryAuth::GoogleApiKey(canary),
    )
    .await
    .expect_err("?key= in URL must be rejected fail-closed");
    assert!(matches!(err_key_url, TlsTransportError::InvalidUrl { .. }));
    assert!(!err_key_url.to_string().contains(canary));

    h1.abort();
    h2.abort();
    h3.abort();
    Ok(())
}

#[tokio::test]
async fn t_adr28_sovereignty_fallback_http_guard_and_extended_local_engines() -> TestResult {
    // 1. Plaintext HTTP strictly refused outside qualified loopback
    for placement in [
        PlacementClass::SelfHostedPrivate,
        PlacementClass::ExternalCloud,
    ] {
        let err = validate_endpoint_url_for_placement("http://vllm.internal:8000/v1", placement)
            .expect_err("HTTP non-loopback must fail closed");
        assert!(matches!(err, TlsTransportError::HttpsRequired { .. }));
    }
    assert!(
        validate_endpoint_url_for_placement(
            "http://127.0.0.1:8080/v1",
            PlacementClass::LocalLoopback
        )
        .is_ok()
    );
    assert!(
        validate_endpoint_url_for_placement(
            "https://api.evil.example/v1",
            PlacementClass::LocalLoopback
        )
        .is_err(),
        "local_loopback must reject non-loopback host even over HTTPS"
    );

    // 2. Sovereignty fallback matrix & model_policy=forbidden
    assert_eq!(
        validate_fallback_sovereignty(
            PlacementClass::LocalLoopback,
            PlacementClass::SelfHostedPrivate,
            ModelPolicy::AllowedBounded,
        ),
        Err(SovereigntyError::ForbiddenPlacementFallback {
            primary: "local_loopback",
            target: "self_hosted_private",
        })
    );
    assert_eq!(
        validate_fallback_sovereignty(
            PlacementClass::LocalLoopback,
            PlacementClass::ExternalCloud,
            ModelPolicy::AllowedBounded,
        ),
        Err(SovereigntyError::ForbiddenPlacementFallback {
            primary: "local_loopback",
            target: "external_cloud",
        })
    );
    assert_eq!(
        validate_fallback_sovereignty(
            PlacementClass::SelfHostedPrivate,
            PlacementClass::ExternalCloud,
            ModelPolicy::AllowedBounded,
        ),
        Err(SovereigntyError::ForbiddenPlacementFallback {
            primary: "self_hosted_private",
            target: "external_cloud",
        })
    );
    assert!(
        validate_fallback_sovereignty(
            PlacementClass::LocalLoopback,
            PlacementClass::LocalLoopback,
            ModelPolicy::AllowedBounded,
        )
        .is_ok()
    );
    assert!(
        validate_fallback_sovereignty(
            PlacementClass::SelfHostedPrivate,
            PlacementClass::SelfHostedPrivate,
            ModelPolicy::AllowedBounded,
        )
        .is_ok()
    );
    for (primary, target) in [
        (PlacementClass::LocalLoopback, PlacementClass::LocalLoopback),
        (
            PlacementClass::SelfHostedPrivate,
            PlacementClass::SelfHostedPrivate,
        ),
        (PlacementClass::ExternalCloud, PlacementClass::ExternalCloud),
    ] {
        assert_eq!(
            validate_fallback_sovereignty(primary, target, ModelPolicy::Forbidden),
            Err(SovereigntyError::ModelPolicyForbidden)
        );
    }

    // 3. Anti-secret extra_headers guard
    let mut bad_headers_sec = ProviderTransportSecurity::new(
        PlacementClass::SelfHostedPrivate,
        Duration::from_secs(2),
        Duration::from_secs(5),
    );
    bad_headers_sec.extra_headers =
        BTreeMap::from([("Authorization".to_owned(), "Bearer leak".to_owned())]);
    assert!(matches!(
        build_provider_http_client(&bad_headers_sec),
        Err(TlsTransportError::InvalidHeader { .. })
    ));

    // 4. Extended Local Pro backends (MLX, vLLM local, SGLang local, RamaLama, LocalAI, Jan)
    // run cleanly on loopback and strictly forbid redirects / non-loopback / cloud fallback!
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let srv = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0_u8; 4096];
                let _ = stream.read(&mut buf).await;
                let body = r#"{"id":"chatcmpl-local","model":"mlx-community/Qwen3-8B-4bit","choices":[{"index":0,"message":{"role":"assistant","content":"local-ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":4,"total_tokens":14}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let client = LocalProClient::new(LocalProInferencePolicy::strict_local_pro())?;
    for backend in [
        LocalProBackendKind::Mlx,
        LocalProBackendKind::VllmLocal,
        LocalProBackendKind::SglangLocal,
        LocalProBackendKind::Ramalama,
        LocalProBackendKind::Localai,
        LocalProBackendKind::Jan,
    ] {
        let req = LocalProInferenceRequest {
            backend,
            endpoint: format!("http://127.0.0.1:{}/v1", addr.port()),
            model: "mlx-community/Qwen3-8B-4bit".to_owned(),
            messages: vec![LocalProChatMessage {
                role: "user".to_owned(),
                content: "ping".to_owned(),
            }],
            max_output_tokens: 32,
        };
        let resp = client.infer(&req).await?;
        assert_eq!(resp.backend, backend);
        assert_eq!(resp.assistant_text, "local-ok");

        // Non-loopback host rejected before socket open (anti-false-local)
        let bad_req = LocalProInferenceRequest {
            endpoint: "https://remote-lan-or-cloud.example/v1".to_owned(),
            ..req
        };
        assert!(matches!(
            client.infer(&bad_req).await,
            Err(LocalProError::LocalOnlyViolation { .. })
        ));
    }

    // Cloud/C14 relay fallback strictly forbidden under LocalProInferencePolicy
    let relay_req = AifmLlmRelayRequest {
        schema_version: String::from(SCHEMA_LLM_RELAY_REQUEST_V2),
        mission_id: "11111111-1111-4111-8111-111111111111".to_owned(),
        attempt_id: "22222222-2222-4222-8222-222222222222".to_owned(),
        step_id: "s1".to_owned(),
        capability: LlmRelayCapability::Generate,
        prompt: "ping".to_owned(),
        documents: None,
        max_output_tokens: Some(16),
        provider_id: Some("gemini-2.5-flash".to_owned()),
        workspace_id: None,
        allow_external: false,
    };
    assert!(matches!(
        LocalProInferencePolicy::strict_local_pro().guard_aifm_c14_relay(&relay_req),
        Err(LocalProError::CloudFallbackForbidden)
    ));

    srv.abort();
    Ok(())
}
