// SPDX-License-Identifier: Apache-2.0
//! Wave 2 Red-Team Security & Sovereignty Suite (`g0028-ux-craft-redteam-e2e`).
//!
//! Couvre test-first (RED→GREEN) :
//! - `RT-SEC-01` : refus fail-closed des IP littérales IMDS / link-local / unspecified / multicast /
//!   port 0 dans `tls::validate_endpoint_url_for_placement`, et refus des IP littérales loopback
//!   sur `ExternalCloud` / `SelfHostedPrivate` hors `allow_loopback_for_tests`.
//! - `RT-SEC-02` : refus des en-têtes proxy-spoofing (`X-Forwarded-*`, `X-Real-IP`, `Forwarded`,
//!   `Via`), hop-by-hop (`Connection`, `Upgrade`, `TE`, `Trailer`, `Keep-Alive`) et secrets dans
//!   `extra_headers` côté `unleash-protocol` ET côté `unleash-model-router::tls`.
//! - Refus strict des redirections HTTP `302 Found` (`Policy::none()`) avec sentinelle loopback
//!   (`hits == 0`) sur `ollama_transport::verify_local_ollama_show`, `tls::discover_openai_models`,
//!   `local_pro::LocalProClient` (`Ollama`/`LlamaCpp`/`LmStudio`), `aifm_relay::AifmC14RelayTransport`.
//! - Refus strict de `model_policy = forbidden` sur toutes les capacités et de tout repli
//!   `local_loopback -> self_hosted_private/external_cloud`.
//! - Refus de traversée `..` et `.claude/` (`INV-046`) sur les chemins PEM TLS.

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
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::server::WebPkiClientVerifier;
use tokio_rustls::rustls::{RootCertStore, ServerConfig, crypto::aws_lc_rs};
use unleash_domain::{DataLocality, ModelPolicy, SecretRef, Sha256Digest};
use unleash_model_router::aifm_relay::{
    AifmC14RelayConfig, AifmC14RelayTransport, AifmLlmRelayRequest, AifmRelayError,
    AifmRelayTokenProvider, LlmRelayCapability, SCHEMA_LLM_RELAY_REQUEST_V2,
};
use unleash_model_router::anthropic_transport::MessagesRequest;
use unleash_model_router::conversation_transport::{
    ConversationDialect, ConversationHistory, ConversationLimits, ConversationMessage,
    ConversationRole, FrozenRemoteConversationRequest,
};
use unleash_model_router::gemini_transport::validate_gemini_url;
use unleash_model_router::inventory_transport::{
    ExtendedInventoryAuth, ExtendedInventoryDialect, ExtendedInventorySpec,
    FrozenExtendedInventoryRequest,
};
use unleash_model_router::local_pro::{
    LocalProBackendKind, LocalProChatMessage, LocalProClient, LocalProError,
    LocalProInferencePolicy, LocalProInferenceRequest,
};
use unleash_model_router::ollama_transport::{OllamaShowError, verify_local_ollama_show};
use unleash_model_router::tls::{
    GeminiInventoryAuth, ProviderTransportSecurity, SovereigntyError, TlsTransportError,
    build_provider_http_client, discover_gemini_models, discover_openai_models,
    validate_endpoint_url_for_placement, validate_fallback_sovereignty,
};
use unleash_model_router::transport::{FrozenRequest, ProfileRef};
use unleash_protocol::{PlacementClass, ProviderTlsConfig, SetProviderProfilePayload};
use unleash_testkit::local_test_dir;
use zeroize::Zeroizing;

type TestResult = Result<(), Box<dyn Error>>;

struct StaticToken(&'static str);

impl AifmRelayTokenProvider for StaticToken {
    fn read_bearer_token(&self) -> Result<Zeroizing<String>, AifmRelayError> {
        Ok(Zeroizing::new(self.0.to_owned()))
    }
}

async fn spawn_sentinel_server()
-> Result<(SocketAddr, Arc<AtomicUsize>, tokio::task::JoinHandle<()>), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    let handle = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                .await;
            let _ = sock.shutdown().await;
        }
    });
    Ok((addr, hits, handle))
}

async fn spawn_http_redirect_server(
    location: String,
) -> Result<(SocketAddr, Arc<AtomicUsize>, tokio::task::JoinHandle<()>), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    let handle = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            let loc = location.clone();
            tokio::spawn(async move {
                let mut buf = [0_u8; 4096];
                let _ = tokio::time::timeout(Duration::from_secs(2), sock.read(&mut buf)).await;
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    Ok((addr, hits, handle))
}

struct MtlsMaterial {
    _dir: tempfile::TempDir,
    ca_pem: Vec<u8>,
    client_identity_pem: Zeroizing<Vec<u8>>,
    server_config: Arc<ServerConfig>,
}

fn build_mtls_material() -> Result<MtlsMaterial, Box<dyn Error>> {
    let dir = local_test_dir("rt-sovereignty-mtls")?;
    let root = dir.path();
    let openssl = if Path::new("/usr/bin/openssl").is_file() {
        "/usr/bin/openssl"
    } else {
        "openssl"
    };
    let run = |args: &[&str]| -> Result<(), Box<dyn Error>> {
        let out = Command::new(openssl)
            .args(args)
            .current_dir(root)
            .output()?;
        if !out.status.success() {
            return Err(format!("openssl failed: {}", String::from_utf8_lossy(&out.stderr)).into());
        }
        Ok(())
    };
    let gen_key = |name: &str| -> Result<(), Box<dyn Error>> {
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
    gen_key("ca.key")?;
    run(&[
        "req",
        "-new",
        "-x509",
        "-key",
        "ca.key",
        "-out",
        "ca.pem",
        "-days",
        "1",
        "-subj",
        "/CN=Unleash RT CA",
        "-config",
        "ext.cnf",
        "-extensions",
        "ca",
    ])?;
    run(&["x509", "-in", "ca.pem", "-outform", "DER", "-out", "ca.der"])?;
    gen_key("server.key")?;
    run(&[
        "req",
        "-new",
        "-key",
        "server.key",
        "-out",
        "server.csr",
        "-subj",
        "/CN=localhost",
    ])?;
    run(&[
        "x509",
        "-req",
        "-in",
        "server.csr",
        "-CA",
        "ca.pem",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-out",
        "server.pem",
        "-days",
        "1",
        "-sha256",
        "-extfile",
        "ext.cnf",
        "-extensions",
        "server",
    ])?;
    run(&[
        "x509",
        "-in",
        "server.pem",
        "-outform",
        "DER",
        "-out",
        "server.der",
    ])?;
    run(&[
        "pkcs8",
        "-topk8",
        "-nocrypt",
        "-in",
        "server.key",
        "-outform",
        "DER",
        "-out",
        "server.key.der",
    ])?;
    gen_key("client.key")?;
    run(&[
        "req",
        "-new",
        "-key",
        "client.key",
        "-out",
        "client.csr",
        "-subj",
        "/CN=rt-worker",
    ])?;
    run(&[
        "x509",
        "-req",
        "-in",
        "client.csr",
        "-CA",
        "ca.pem",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-out",
        "client.pem",
        "-days",
        "1",
        "-sha256",
        "-extfile",
        "ext.cnf",
        "-extensions",
        "client",
    ])?;

    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(fs::read(root.join("ca.der"))?))?;
    let verifier = WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        Arc::new(aws_lc_rs::default_provider()),
    )
    .build()?;
    let server_config =
        ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_client_cert_verifier(verifier)
            .with_single_cert(
                vec![CertificateDer::from(fs::read(root.join("server.der"))?)],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(fs::read(
                    root.join("server.key.der"),
                )?)),
            )?;
    let ca_pem = fs::read(root.join("ca.pem"))?;
    let mut ident = fs::read(root.join("client.pem"))?;
    ident.push(b'\n');
    ident.extend_from_slice(&fs::read(root.join("client.key"))?);
    Ok(MtlsMaterial {
        _dir: dir,
        ca_pem,
        client_identity_pem: Zeroizing::new(ident),
        server_config: Arc::new(server_config),
    })
}

#[tokio::test]
async fn rt_sec_01_tls_validate_rejects_imds_and_forbidden_ip_literals() -> TestResult {
    // 1. IP littérales IMDS / link-local / unspecified / multicast / broadcast / port 0 :
    //    doivent être refusées fail-closed avant toute tentative reqwest (reqwest contourne
    //    le dns_resolver custom sur les IP littérales !).
    for placement in [
        PlacementClass::ExternalCloud,
        PlacementClass::SelfHostedPrivate,
        PlacementClass::LocalLoopback,
    ] {
        for bad in [
            "https://169.254.169.254/v1/models",
            "https://[::ffff:169.254.169.254]/v1/models",
            "https://[fe80::1]/v1/models",
            "https://0.0.0.0/v1/models",
            "https://[::]/v1/models",
            "https://224.0.0.1/v1/models",
            "https://255.255.255.255/v1/models",
            "https://127.0.0.1:0/v1/models",
        ] {
            assert!(
                validate_endpoint_url_for_placement(bad, placement).is_err(),
                "RT-SEC-01: URL littérale interdite doit être rejetée pour {placement:?}: {bad}"
            );
        }
    }

    // 2. En ExternalCloud / SelfHostedPrivate sans allow_loopback_for_tests, une IP littérale
    //    loopback ne doit JAMAIS déclencher d'appel réseau.
    let (sentinel_addr, sentinel_hits, sentinel_task) = spawn_sentinel_server().await?;
    let cloud_security = ProviderTransportSecurity::new(
        PlacementClass::ExternalCloud,
        Duration::from_secs(1),
        Duration::from_secs(2),
    );
    let url = format!("https://{sentinel_addr}/v1/models");
    let err = discover_openai_models(&url, &cloud_security, None)
        .await
        .expect_err("ExternalCloud ne doit pas joindre 127.0.0.1 littéral");
    assert!(
        matches!(err, TlsTransportError::InvalidUrl { .. }),
        "attendu InvalidUrl avant réseau, obtenu {err:?}"
    );
    let gem_err = discover_gemini_models(
        &format!("https://{sentinel_addr}/v1beta/models"),
        &cloud_security,
        GeminiInventoryAuth::GoogleApiKey("AIzaDummyTestKey"),
    )
    .await
    .expect_err("ExternalCloud Gemini ne doit pas joindre 127.0.0.1 littéral");
    assert!(
        matches!(gem_err, TlsTransportError::InvalidUrl { .. }),
        "attendu InvalidUrl avant réseau pour Gemini, obtenu {gem_err:?}"
    );
    assert_eq!(
        sentinel_hits.load(Ordering::SeqCst),
        0,
        "zéro connexion TCP autorisée vers loopback littéral en mode ExternalCloud"
    );
    sentinel_task.abort();
    Ok(())
}

#[test]
fn rt_sec_01_wired_remote_transports_reject_loopback_ip_literals() -> TestResult {
    let make_profile =
        || ProfileRef::new("prof-rt-007", 1, Sha256Digest::from_bytes(b"prof-rt-007"));
    let secret = SecretRef::new("keychain://ovpt/test/rt-sec-01")?;
    let history = ConversationHistory::new(vec![ConversationMessage {
        role: ConversationRole::User,
        content: "hello".to_owned(),
    }])?;
    let limits = ConversationLimits {
        connect_ms: 1_000,
        total_ms: 2_000,
        output_tokens: 64,
        load_ms: 5_000,
        first_token_ms: 2_000,
        generation_ms: 2_000,
    };

    for host in ["127.0.0.1", "127.0.0.2", "[::1]", "[::ffff:127.0.0.1]"] {
        // 1. tls::validate_endpoint_url_for_placement when placement != LocalLoopback
        for placement in [
            PlacementClass::ExternalCloud,
            PlacementClass::SelfHostedPrivate,
        ] {
            let models_url = format!("https://{host}/v1/models");
            assert!(
                validate_endpoint_url_for_placement(&models_url, placement).is_err(),
                "AUD-UNL-007: validate_endpoint_url_for_placement doit refuser {models_url} en {placement:?}"
            );

            // 2. FrozenExtendedInventoryRequest::new
            let ext_spec = ExtendedInventorySpec {
                endpoint: models_url.clone(),
                dialect: ExtendedInventoryDialect::OpenAiModels,
                placement,
                locality: DataLocality::ApprovedRemote,
                model_policy: ModelPolicy::AllowedBounded,
                profile: make_profile()?,
                auth: ExtendedInventoryAuth::Bearer {
                    secret_ref: secret.clone(),
                },
                tls: None,
                extra_headers: BTreeMap::new(),
                connect_timeout_ms: 1_000,
                timeout_ms: 2_000,
                max_response_bytes: 65_536,
            };
            assert!(
                FrozenExtendedInventoryRequest::new(ext_spec).is_err(),
                "AUD-UNL-007: FrozenExtendedInventoryRequest::new doit refuser {models_url} en {placement:?}"
            );
        }

        // 3. Gemini native URL validator
        let gem_url = format!("https://{host}/v1beta/models/gemini-2.5-pro:generateContent");
        assert!(
            validate_gemini_url(&gem_url, false).is_err(),
            "AUD-UNL-007: validate_gemini_url doit refuser {gem_url}"
        );

        // 4. OpenAI / Anthropic / Conversation HTTPS routes
        let resp_url = format!("https://{host}/v1/responses");
        assert!(
            FrozenRequest::new(&resp_url, "gpt-6.1", "hi", make_profile()?, secret.clone())
                .is_err(),
            "AUD-UNL-007: FrozenRequest::new (parse_https_route) doit refuser {resp_url}"
        );

        let msg_url = format!("https://{host}/v1/messages");
        assert!(
            MessagesRequest::new(
                &msg_url,
                "claude-haiku-5-5",
                "hi",
                make_profile()?,
                secret.clone()
            )
            .is_err(),
            "AUD-UNL-007: MessagesRequest::new (parse_https_route) doit refuser {msg_url}"
        );

        let conv_oai = format!("https://{host}/v1/chat/completions");
        assert!(
            FrozenRemoteConversationRequest::new(
                &conv_oai,
                "openai",
                ConversationDialect::OpenaiChatCompletions,
                "gpt-6.1",
                make_profile()?,
                Some(secret.clone()),
                DataLocality::ApprovedRemote,
                &history,
                limits,
            )
            .is_err(),
            "AUD-UNL-007: FrozenRemoteConversationRequest(OpenAI) doit refuser {conv_oai}"
        );

        let conv_gem =
            format!("https://{host}/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse");
        assert!(
            FrozenRemoteConversationRequest::new(
                &conv_gem,
                "google",
                ConversationDialect::GoogleGeminiNative,
                "gemini-2.5-pro",
                make_profile()?,
                Some(secret.clone()),
                DataLocality::ApprovedRemote,
                &history,
                limits,
            )
            .is_err(),
            "AUD-UNL-007: FrozenRemoteConversationRequest(Gemini) doit refuser {conv_gem}"
        );
    }

    // Sanity: LocalLoopback continues to allow legitimate 127.0.0.1/localhost targets
    assert!(
        validate_endpoint_url_for_placement(
            "http://127.0.0.1:11434/v1/models",
            PlacementClass::LocalLoopback
        )
        .is_ok()
    );
    Ok(())
}

#[test]
fn rt_sec_02_extra_headers_rejects_proxy_spoofing_and_hop_by_hop_headers() {
    let forbidden_headers = [
        "X-Forwarded-For",
        "X-Forwarded-Host",
        "X-Forwarded-Proto",
        "X-Real-IP",
        "Forwarded",
        "Via",
        "Host",
        "Connection",
        "Upgrade",
        "TE",
        "Trailer",
        "Keep-Alive",
        "Content-Length",
        "Transfer-Encoding",
        "Set-Cookie",
        "Api-Key",
        "X-Auth-Token",
        "X-My-Secret",
    ];

    for hdr in forbidden_headers {
        // 1. Validation transport direct `unleash-model-router::tls`
        let mut sec = ProviderTransportSecurity::new(
            PlacementClass::LocalLoopback,
            Duration::from_secs(1),
            Duration::from_secs(2),
        );
        sec.extra_headers
            .insert(hdr.to_owned(), String::from("spoofed-value"));
        let res = build_provider_http_client(&sec);
        assert!(
            matches!(res, Err(TlsTransportError::InvalidHeader { .. })),
            "RT-SEC-02: tls::build_provider_http_client doit refuser extra_headers[{hdr}]"
        );

        // 2. Validation contrat protocole `SetProviderProfilePayload`
        let raw = json!({
            "provider_kind": "lmstudio",
            "dialect": { "kind": "openai_chat_completions", "version": 1 },
            "endpoint": "http://127.0.0.1:1234/v1",
            "model": "qwen2.5",
            "locality": "local_only",
            "server_management": "user_managed",
            "auth": { "kind": "none" },
            "limits": {
                "max_inflight": 1,
                "connect_timeout_ms": 2000,
                "queue_timeout_ms": 1000,
                "load_timeout_ms": 10000,
                "first_token_timeout_ms": 5000,
                "generation_timeout_ms": 10000
            },
            "declared_capabilities": ["text"],
            "pricing": { "kind": "none_local" },
            "extra_headers": { hdr: "spoofed-value" }
        });
        assert!(
            serde_json::from_value::<SetProviderProfilePayload>(raw).is_err(),
            "RT-SEC-02: SetProviderProfilePayload doit refuser extra_headers[{hdr}]"
        );
    }
}

#[test]
fn rt_sec_tls_pem_rejects_parent_traversal_and_claude_path() {
    for bad_path in [
        "/tmp/../etc/passwd",
        "../secret.pem",
        "/Volumes/personal_folder/Unleash/.claude/schemas/skill.json",
        ".claude/ca.pem",
    ] {
        let mut sec = ProviderTransportSecurity::new(
            PlacementClass::SelfHostedPrivate,
            Duration::from_secs(1),
            Duration::from_secs(2),
        );
        sec.tls = Some(ProviderTlsConfig {
            ca_cert_file: Some(bad_path.to_owned()),
            client_cert_file: None,
            client_key_file: None,
        });
        assert!(
            build_provider_http_client(&sec).is_err(),
            "chemin PEM interdit doit être refusé : {bad_path}"
        );
    }
}

#[tokio::test]
async fn rt_sec_redirect_302_never_followed_across_router_transports() -> TestResult {
    let (sentinel_addr, sentinel_hits, sentinel_task) = spawn_sentinel_server().await?;
    let redirect_target = format!("http://{sentinel_addr}/exfiltrate");
    let (redir_addr, redir_hits, redir_task) = spawn_http_redirect_server(redirect_target).await?;

    // 1. Ollama `/api/show`
    let show_err = verify_local_ollama_show(
        &format!("http://{redir_addr}/"),
        redir_addr,
        "smollm2:135m",
        Duration::from_secs(3),
    )
    .await
    .expect_err("Ollama /api/show doit refuser 302");
    assert_eq!(show_err, OllamaShowError::RedirectRejected);

    // 2. OpenAI-compat `/v1/models` (LocalLoopback)
    let local_sec = ProviderTransportSecurity::new(
        PlacementClass::LocalLoopback,
        Duration::from_secs(2),
        Duration::from_secs(3),
    );
    let oai_err =
        discover_openai_models(&format!("http://{redir_addr}/v1/models"), &local_sec, None)
            .await
            .expect_err("discover_openai_models doit refuser 302");
    assert!(
        matches!(
            oai_err,
            TlsTransportError::InventoryRejected { status: 302 }
        ),
        "attendu InventoryRejected(302), obtenu {oai_err:?}"
    );

    // 3. Hector Local Pro (`Ollama`, `LlamaCpp`, `LmStudio`) sur 302 -> cible sentinelle
    let local_pro_client = LocalProClient::new(LocalProInferencePolicy::strict_local_pro())?;
    for backend in [
        LocalProBackendKind::Ollama,
        LocalProBackendKind::LlamaCpp,
        LocalProBackendKind::LmStudio,
    ] {
        let req = LocalProInferenceRequest {
            backend,
            endpoint: format!("http://{redir_addr}"),
            model: String::from("qwen2.5:7b"),
            messages: vec![LocalProChatMessage {
                role: String::from("user"),
                content: String::from("hello"),
            }],
            max_output_tokens: 16,
        };
        let err = local_pro_client
            .infer(&req)
            .await
            .expect_err("LocalProClient ne doit jamais suivre un 302");
        assert!(
            !matches!(err, LocalProError::InvalidConfig { .. }),
            "backend {backend:?} erreur inattendue sur 302 : {err:?}"
        );
    }

    // 4. AIFM C14 Relay (HTTPS mTLS) sur 302 -> cible sentinelle
    let mtls = build_mtls_material()?;
    let tls_listener = TcpListener::bind("127.0.0.1:0").await?;
    let tls_addr = tls_listener.local_addr()?;
    let acceptor = TlsAcceptor::from(Arc::clone(&mtls.server_config));
    let sentinel_for_tls = format!("http://{sentinel_addr}/mtls-leak");
    let tls_task = tokio::spawn(async move {
        if let Ok((tcp, _)) = tls_listener.accept().await
            && let Ok(mut tls) = acceptor.accept(tcp).await
        {
            let mut buf = [0_u8; 4096];
            let _ = tokio::time::timeout(Duration::from_secs(2), tls.read(&mut buf)).await;
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: {sentinel_for_tls}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = tls.write_all(resp.as_bytes()).await;
            let _ = tls.shutdown().await;
        }
    });
    let relay_cfg = AifmC14RelayConfig::new(
        format!("https://127.0.0.1:{}", tls_addr.port()),
        mtls.ca_pem,
        mtls.client_identity_pem,
    )
    .with_connect_timeout(Duration::from_secs(2))
    .with_request_timeout(Duration::from_secs(3));
    let relay = AifmC14RelayTransport::new(
        relay_cfg,
        Arc::new(StaticToken("rt-302-token")) as Arc<dyn AifmRelayTokenProvider>,
    )?;
    let relay_req = AifmLlmRelayRequest {
        schema_version: String::from(SCHEMA_LLM_RELAY_REQUEST_V2),
        mission_id: String::from("0193a8c0-0001-7000-8000-000000000001"),
        attempt_id: String::from("0193a8c0-0002-7000-8000-000000000002"),
        step_id: String::from("step-rt-302"),
        capability: LlmRelayCapability::Generate,
        prompt: String::from("test redirect refusal"),
        documents: None,
        max_output_tokens: Some(16),
        provider_id: None,
        workspace_id: None,
        allow_external: true,
    };
    let corr_id = uuid::Uuid::parse_str("0193a8c0-0009-7000-8000-000000000001")?;
    let relay_err = relay
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "rt-302-idem-key-0001",
            corr_id,
            &relay_req,
        )
        .await
        .expect_err("AifmC14RelayTransport doit refuser 302");
    assert!(
        matches!(
            relay_err,
            AifmRelayError::Rejected { status: 302, .. } | AifmRelayError::MalformedResponse { .. }
        ),
        "AifmC14RelayTransport erreur inattendue sur 302 : {relay_err:?}"
    );

    assert!(
        redir_hits.load(Ordering::SeqCst) >= 5,
        "tous les transports locaux doivent avoir frappé le serveur 302"
    );
    assert_eq!(
        sentinel_hits.load(Ordering::SeqCst),
        0,
        "CRITIQUE: au moins un transport a suivi une redirection 302 !"
    );

    tls_task.abort();
    redir_task.abort();
    sentinel_task.abort();
    Ok(())
}

#[tokio::test]
async fn rt_sec_model_policy_forbidden_and_sovereignty_fallback_blocked() -> TestResult {
    // 1. Souveraineté fallback : local_loopback ne bascule jamais hors loopback ;
    //    self_hosted_private ne bascule jamais vers external_cloud ;
    //    model_policy=forbidden bloque TOUT.
    assert_eq!(
        validate_fallback_sovereignty(
            PlacementClass::LocalLoopback,
            PlacementClass::LocalLoopback,
            ModelPolicy::Forbidden,
        ),
        Err(SovereigntyError::ModelPolicyForbidden)
    );
    assert!(matches!(
        validate_fallback_sovereignty(
            PlacementClass::LocalLoopback,
            PlacementClass::SelfHostedPrivate,
            ModelPolicy::AllowedBounded,
        ),
        Err(SovereigntyError::ForbiddenPlacementFallback { .. })
    ));
    assert!(matches!(
        validate_fallback_sovereignty(
            PlacementClass::LocalLoopback,
            PlacementClass::ExternalCloud,
            ModelPolicy::AllowedBounded,
        ),
        Err(SovereigntyError::ForbiddenPlacementFallback { .. })
    ));
    assert!(matches!(
        validate_fallback_sovereignty(
            PlacementClass::SelfHostedPrivate,
            PlacementClass::ExternalCloud,
            ModelPolicy::AllowedBounded,
        ),
        Err(SovereigntyError::ForbiddenPlacementFallback { .. })
    ));

    // 2. LocalProClient avec model_policy=forbidden -> 0 requête réseau
    let (sentinel_addr, sentinel_hits, sentinel_task) = spawn_sentinel_server().await?;
    let mut forbidden_policy = LocalProInferencePolicy::strict_local_pro();
    forbidden_policy.model_policy = ModelPolicy::Forbidden;
    let client = LocalProClient::new(forbidden_policy)?;
    let forbidden_req = LocalProInferenceRequest {
        backend: LocalProBackendKind::Ollama,
        endpoint: format!("http://{sentinel_addr}"),
        model: String::from("qwen2.5:7b"),
        messages: vec![LocalProChatMessage {
            role: String::from("user"),
            content: String::from("must not dispatch"),
        }],
        max_output_tokens: 8,
    };
    assert!(matches!(
        client.infer(&forbidden_req).await,
        Err(LocalProError::PolicyForbidden)
    ));
    assert_eq!(sentinel_hits.load(Ordering::SeqCst), 0);

    // 3. LocalProClient rejette tout endpoint non-loopback (fake-local)
    let strict_client = LocalProClient::new(LocalProInferencePolicy::strict_local_pro())?;
    let fake_local_req = LocalProInferenceRequest {
        backend: LocalProBackendKind::Ollama,
        endpoint: String::from("http://192.168.1.50:11434"),
        model: String::from("qwen2.5:7b"),
        messages: vec![LocalProChatMessage {
            role: String::from("user"),
            content: String::from("fake local"),
        }],
        max_output_tokens: 8,
    };
    assert!(strict_client.infer(&fake_local_req).await.is_err());

    sentinel_task.abort();
    Ok(())
}
