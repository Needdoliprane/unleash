// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration des ponts hôte `unleash-gui` :
//! - Pont updater (`update_bridge`: `check_release_update`, `apply_release_update`, commandes
//!   Tauri `gui_check_update` et `gui_apply_update`, `REQ-DIST-003`).
//! - Pont natif `BeginSecretImport` (`secret_bridge`: `NativeSecretImportSpec`,
//!   `NativeSecretImportOutcome`, `NativeSecretReader`, `PlatformSecretPromptReader`,
//!   commande Tauri `gui_complete_native_secret_import`, canari secret zéro-fuite, `REQ-SEC-003`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::HashMap;
use std::fs;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tauri::Manager;
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::webview::InvokeRequest;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use unleash_gui::{
    GuiAppState, GuiError, GuiUpdateApplyRequest, GuiUpdateApplyResponse, GuiUpdateApplyStatus,
    GuiUpdateCheckRequest, GuiUpdateCheckResponse, GuiUpdateCheckStatus, MAX_NATIVE_SECRET_BYTES,
    NativeSecretImportOutcome, NativeSecretImportSpec, NativeSecretImportState,
    NativeSecretReadResult, NativeSecretReader, PlatformSecretPromptReader, apply_release_update,
    check_release_update, complete_native_secret_import, complete_native_secret_import_with_sink,
    configure_builder, current_platform_triple,
};
use unleash_platform::ScriptedSecretPrompt;
use unleash_testkit::local_test_dir;
use unleash_update::{
    DetachedSignature, MANIFEST_SCHEMA_VERSION, RELEASE_MANIFEST_SIGNATURE_DOMAIN, ReleaseChannel,
    ReleaseManifest, SignedReleaseManifest,
};
use zeroize::Zeroizing;

fn test_url() -> tauri::Url {
    if cfg!(any(windows, target_os = "android")) {
        "http://tauri.localhost"
    } else {
        "tauri://localhost"
    }
    .parse()
    .expect("URL Tauri locale valide")
}

fn build_invoke_request(cmd: &str, body_json: Value) -> InvokeRequest {
    InvokeRequest {
        cmd: cmd.to_owned(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: test_url(),
        body: InvokeBody::Json(body_json),
        headers: tauri::http::HeaderMap::default(),
        invoke_key: tauri::test::INVOKE_KEY.to_owned(),
    }
}

fn build_test_app(state: GuiAppState) -> tauri::App<tauri::test::MockRuntime> {
    configure_builder(tauri::test::mock_builder(), state)
        .build(tauri::generate_context!())
        .expect("build Tauri MockRuntime")
}

fn generate_ed25519_keypair() -> (Ed25519KeyPair, String) {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("Ed25519 PKCS#8");
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("Ed25519 keypair");
    let pub_hex = hex::encode(pair.public_key().as_ref());
    (pair, pub_hex)
}

fn sign_manifest(
    manifest: &ReleaseManifest,
    key_id: &str,
    pair: &Ed25519KeyPair,
) -> SignedReleaseManifest {
    let canonical = serde_jcs::to_vec(manifest).expect("RFC 8785 canonical JSON");
    let mut payload = Vec::with_capacity(RELEASE_MANIFEST_SIGNATURE_DOMAIN.len() + canonical.len());
    payload.extend_from_slice(RELEASE_MANIFEST_SIGNATURE_DOMAIN);
    payload.extend_from_slice(&canonical);
    let sig = pair.sign(&payload);
    SignedReleaseManifest {
        manifest: manifest.clone(),
        signature: DetachedSignature {
            key_id: key_id.to_owned(),
            signature_base64: BASE64_STANDARD.encode(sig.as_ref()),
        },
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_m7_gui_update_bridge_direct_and_tauri_ipc_check_apply_and_rejections() {
    let (pair, pub_hex) = generate_ed25519_keypair();
    let artifact_bytes = b"gui-host-updated-binary-v0.2.0".to_vec();
    let expected_sha = hex::encode(Sha256::digest(&artifact_bytes));

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local HTTP");
    let addr = listener.local_addr().expect("local_addr");
    let base_url = format!("http://{addr}");
    let artifact_url = format!("{base_url}/unleash-gui-0.2.0.bin");

    let manifest = ReleaseManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        version: semver::Version::new(0, 2, 0),
        channel: ReleaseChannel::Stable,
        platform: current_platform_triple(),
        asset_url: artifact_url.clone(),
        sha256: expected_sha.clone(),
        size_bytes: u64::try_from(artifact_bytes.len()).expect("u64"),
        min_compatible_version: Some(semver::Version::new(0, 1, 0)),
    };
    let signed = sign_manifest(&manifest, "gui-key-2026-12", &pair);
    let manifest_json = serde_json::to_vec(&signed).expect("json");

    let mut bad_sig = signed.clone();
    let mut sig_raw = BASE64_STANDARD
        .decode(&bad_sig.signature.signature_base64)
        .expect("decode sig");
    sig_raw[0] ^= 0x55;
    bad_sig.signature.signature_base64 = BASE64_STANDARD.encode(&sig_raw);
    let bad_sig_json = serde_json::to_vec(&bad_sig).expect("json bad");

    let mut routes: HashMap<String, (&'static str, Vec<u8>)> = HashMap::new();
    routes.insert(
        String::from("/manifest.json"),
        ("application/json", manifest_json),
    );
    routes.insert(
        String::from("/bad-sig.json"),
        ("application/json", bad_sig_json),
    );
    routes.insert(
        String::from("/unleash-gui-0.2.0.bin"),
        ("application/octet-stream", artifact_bytes.clone()),
    );
    let routes = Arc::new(routes);

    let server_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let routes = Arc::clone(&routes);
            tokio::spawn(async move {
                let mut buf = vec![0_u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                if let Some((ct, body)) = routes.get(path) {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(body).await;
                } else {
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                }
                let _ = stream.shutdown().await;
            });
        }
    });

    let manifest_url = format!("{base_url}/manifest.json");
    let bad_sig_url = format!("{base_url}/bad-sig.json");

    // 1. Appel direct `check_release_update` (`update_available` et `up_to_date`)
    let check_resp = check_release_update(&GuiUpdateCheckRequest {
        manifest_url: manifest_url.clone(),
        public_key_hex: pub_hex.clone(),
        key_id: Some(String::from("gui-key-2026-12")),
        channel: Some(ReleaseChannel::Stable),
        current_version: Some(String::from("0.1.0")),
        platform: None,
        timeout_ms: Some(5_000),
    })
    .await
    .expect("check_release_update réussit");
    assert_eq!(check_resp.status, GuiUpdateCheckStatus::UpdateAvailable);
    assert_eq!(check_resp.target_version, "0.2.0");
    assert_eq!(check_resp.artifact_sha256, expected_sha);

    let up_to_date = check_release_update(&GuiUpdateCheckRequest {
        manifest_url: manifest_url.clone(),
        public_key_hex: pub_hex.clone(),
        key_id: None,
        channel: None,
        current_version: Some(String::from("0.2.0")),
        platform: None,
        timeout_ms: Some(5_000),
    })
    .await
    .expect("up_to_date réussit");
    assert_eq!(up_to_date.status, GuiUpdateCheckStatus::UpToDate);

    // Rejet signature invalide et downgrade SemVer
    assert!(
        check_release_update(&GuiUpdateCheckRequest {
            manifest_url: bad_sig_url,
            public_key_hex: pub_hex.clone(),
            key_id: None,
            channel: None,
            current_version: Some(String::from("0.1.0")),
            platform: None,
            timeout_ms: Some(5_000),
        })
        .await
        .is_err()
    );
    assert!(
        check_release_update(&GuiUpdateCheckRequest {
            manifest_url: manifest_url.clone(),
            public_key_hex: pub_hex.clone(),
            key_id: None,
            channel: None,
            current_version: Some(String::from("0.3.0")),
            platform: None,
            timeout_ms: Some(5_000),
        })
        .await
        .is_err()
    );

    // 2. Appel direct `apply_release_update` (`dry_run` puis réel)
    let sandbox = local_test_dir("gui-update-bridge").expect("temp dir");
    let target_bin = sandbox.path().join("unleash-desktop");
    let old_bytes = b"gui-host-old-v0.1.0".to_vec();
    fs::write(&target_bin, &old_bytes).expect("write target");

    let dry = apply_release_update(&GuiUpdateApplyRequest {
        manifest_url: manifest_url.clone(),
        public_key_hex: pub_hex.clone(),
        target_bin: target_bin.clone(),
        key_id: Some(String::from("gui-key-2026-12")),
        channel: Some(ReleaseChannel::Stable),
        current_version: Some(String::from("0.1.0")),
        platform: None,
        dry_run: true,
        timeout_ms: Some(5_000),
    })
    .await
    .expect("apply dry_run réussit");
    assert_eq!(dry.status, GuiUpdateApplyStatus::DryRun);
    assert!(dry.dry_run);
    assert_eq!(fs::read(&target_bin).expect("read"), old_bytes);

    // 3. Invocation via le vrai routeur Tauri `MockRuntime` (`gui_check_update` & `gui_apply_update`)
    let app = build_test_app(GuiAppState::new(None));
    let main_win = app.get_webview_window("main").unwrap_or_else(|| {
        tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
            .build()
            .expect("fenêtre main")
    });
    let untrusted_win =
        tauri::WebviewWindowBuilder::new(&app, "untrusted", tauri::WebviewUrl::default())
            .build()
            .expect("fenêtre untrusted");

    // Champ inconnu refusé (`#[serde(deny_unknown_fields)]`)
    let unknown_field = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_check_update",
            json!({
                "input": {
                    "manifest_url": manifest_url,
                    "public_key_hex": pub_hex,
                    "unexpected_field": true
                }
            }),
        ),
    );
    assert!(
        unknown_field.is_err(),
        "un champ inconnu dans GuiUpdateCheckRequest doit être rejeté"
    );

    // Fenêtre untrusted rejetée par ACL Tauri
    let untrusted_res = tauri::test::get_ipc_response(
        &untrusted_win,
        build_invoke_request(
            "gui_check_update",
            json!({
                "input": {
                    "manifest_url": manifest_url,
                    "public_key_hex": pub_hex
                }
            }),
        ),
    );
    assert!(untrusted_res.is_err());

    // `gui_check_update` nominal sur `main`
    let ipc_check = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_check_update",
            json!({
                "input": {
                    "manifest_url": manifest_url,
                    "public_key_hex": pub_hex,
                    "key_id": "gui-key-2026-12",
                    "current_version": "0.1.0"
                }
            }),
        ),
    )
    .expect("gui_check_update IPC réussit");
    let ipc_check_resp: GuiUpdateCheckResponse = ipc_check.deserialize().expect("deserialize");
    assert_eq!(ipc_check_resp.status, GuiUpdateCheckStatus::UpdateAvailable);
    assert_eq!(ipc_check_resp.artifact_sha256, expected_sha);

    // `gui_apply_update` nominal sur `main` -> remplace atomiquement `target_bin`
    let ipc_apply = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_apply_update",
            json!({
                "input": {
                    "manifest_url": manifest_url,
                    "public_key_hex": pub_hex,
                    "target_bin": target_bin,
                    "key_id": "gui-key-2026-12",
                    "current_version": "0.1.0",
                    "dry_run": false
                }
            }),
        ),
    )
    .expect("gui_apply_update IPC réussit");
    let ipc_apply_resp: GuiUpdateApplyResponse = ipc_apply.deserialize().expect("deserialize");
    assert_eq!(ipc_apply_resp.status, GuiUpdateApplyStatus::Applied);
    assert!(ipc_apply_resp.backup_cleaned);
    assert_eq!(fs::read(&target_bin).expect("read"), artifact_bytes);

    server_task.abort();
}

struct OversizedNativeReader {
    payload: Vec<u8>,
}

impl NativeSecretReader for OversizedNativeReader {
    fn read_native_secret(
        &self,
        _spec: &NativeSecretImportSpec,
    ) -> Result<NativeSecretReadResult, GuiError> {
        Ok(NativeSecretReadResult::Captured(Zeroizing::new(
            self.payload.clone(),
        )))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_m7_gui_native_secret_import_zero_canary_leakage_and_bounds() {
    const CANARY: &str = "sk-CANARY-SECRET-NEVER-WEBVIEW-9f8e7d6c5b4a";

    // 1. Vérification avec `PlatformSecretPromptReader<ScriptedSecretPrompt>` et sink coffre
    let prompt = ScriptedSecretPrompt::new();
    prompt.push_secret(CANARY);
    let reader = PlatformSecretPromptReader::new(prompt);

    let spec = NativeSecretImportSpec {
        import_session_id: String::from("sis-m7-001"),
        secret_ref_id: String::from("sec-openai-prod"),
        prompt_label: String::from("Clé API OpenAI"),
        purpose: String::from("BeginSecretImport:openai"),
        max_bytes: Some(4096),
    };

    let captured_in_vault: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let sink_ref = Arc::clone(&captured_in_vault);
    let outcome = complete_native_secret_import_with_sink(&spec, &reader, |_s, buf| {
        *sink_ref.lock().expect("lock") = Some(buf.to_vec());
        Ok(())
    })
    .expect("capture native réussit");

    assert_eq!(outcome.import_session_id, "sis-m7-001");
    assert_eq!(outcome.secret_ref_id, "sec-openai-prod");
    assert_eq!(outcome.state, NativeSecretImportState::Completed);
    assert_eq!(outcome.byte_length_accepted, CANARY.len());
    assert_eq!(
        captured_in_vault.lock().expect("lock").as_deref(),
        Some(CANARY.as_bytes()),
        "le coffre côté hôte reçoit les octets dans Zeroizing<Vec<u8>>"
    );

    // Zéro fuite du canari dans JSON, Debug du résultat, Debug du lecteur et Debug de NativeSecretReadResult
    let serialized = serde_json::to_string(&outcome).expect("serialize outcome");
    assert!(
        !serialized.contains(CANARY),
        "fuite canari JSON : {serialized}"
    );
    let debug_outcome = format!("{outcome:?}");
    assert!(
        !debug_outcome.contains(CANARY),
        "fuite canari Debug : {debug_outcome}"
    );
    let debug_reader = format!("{reader:?}");
    assert!(
        !debug_reader.contains(CANARY),
        "fuite canari reader : {debug_reader}"
    );
    let debug_captured = format!(
        "{:?}",
        NativeSecretReadResult::Captured(Zeroizing::new(CANARY.as_bytes().to_vec()))
    );
    assert!(
        !debug_captured.contains(CANARY) && debug_captured.contains("REDACTED"),
        "NativeSecretReadResult::Debug doit masquer le secret : {debug_captured}"
    );

    // 2. Plafond strict `<= 64 KiB` (même si un lecteur natif retourne trop d'octets avec canari)
    let mut oversized = CANARY.as_bytes().to_vec();
    oversized.resize(MAX_NATIVE_SECRET_BYTES + 1, b'X');
    let bad_reader = OversizedNativeReader { payload: oversized };
    let max_spec = NativeSecretImportSpec {
        import_session_id: String::from("sis-m7-002"),
        secret_ref_id: String::from("sec-oversized"),
        prompt_label: String::from("Clé trop grande"),
        purpose: String::from("BeginSecretImport:oversized"),
        max_bytes: Some(MAX_NATIVE_SECRET_BYTES),
    };
    let too_long = complete_native_secret_import(&max_spec, &bad_reader).expect("outcome TooLong");
    assert_eq!(too_long.state, NativeSecretImportState::TooLong);
    assert_eq!(too_long.byte_length_accepted, 0);
    assert!(!serde_json::to_string(&too_long).unwrap().contains(CANARY));

    // Rejet spec demandant > 64 KiB ou 0
    let invalid_max = NativeSecretImportSpec {
        max_bytes: Some(MAX_NATIVE_SECRET_BYTES + 1),
        ..max_spec.clone()
    };
    assert!(complete_native_secret_import(&invalid_max, &bad_reader).is_err());

    let zero_max = NativeSecretImportSpec {
        max_bytes: Some(0),
        ..max_spec
    };
    assert!(complete_native_secret_import(&zero_max, &bad_reader).is_err());

    // 3. Invocation réelle via Tauri `MockRuntime` (`gui_complete_native_secret_import`)
    let scripted_ipc = ScriptedSecretPrompt::new();
    scripted_ipc.push_secret(CANARY);
    scripted_ipc.push_cancelled();
    scripted_ipc.push_no_tty();
    scripted_ipc.push_io_error("terminal indisponible");

    let state = GuiAppState::new(None)
        .with_secret_reader(Arc::new(PlatformSecretPromptReader::new(scripted_ipc)));
    let app = build_test_app(state);
    let main_win = app.get_webview_window("main").unwrap_or_else(|| {
        tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
            .build()
            .expect("fenêtre main")
    });
    let untrusted_win =
        tauri::WebviewWindowBuilder::new(&app, "untrusted", tauri::WebviewUrl::default())
            .build()
            .expect("fenêtre untrusted");

    // Tentative d'envoi d'un champ secret depuis la WebView -> rejeté par `deny_unknown_fields`
    let webview_secret_attempt = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_complete_native_secret_import",
            json!({
                "input": {
                    "import_session_id": "sis-ipc-001",
                    "secret_ref_id": "sec-ipc-001",
                    "prompt_label": "Clé API",
                    "purpose": "BeginSecretImport:ipc",
                    "secret_value": CANARY
                }
            }),
        ),
    );
    assert!(
        webview_secret_attempt.is_err(),
        "la WebView ne doit jamais pouvoir injecter un champ secret"
    );

    // Fenêtre `untrusted` refusée par ACL Tauri
    let untrusted = tauri::test::get_ipc_response(
        &untrusted_win,
        build_invoke_request(
            "gui_complete_native_secret_import",
            json!({
                "input": {
                    "import_session_id": "sis-ipc-001",
                    "secret_ref_id": "sec-ipc-001",
                    "prompt_label": "Clé API",
                    "purpose": "BeginSecretImport:ipc"
                }
            }),
        ),
    );
    assert!(untrusted.is_err());

    // Appel nominal sur `main` : retourne exactement 4 clés, zéro fuite du canari
    let ok_ipc = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_complete_native_secret_import",
            json!({
                "input": {
                    "import_session_id": "sis-ipc-001",
                    "secret_ref_id": "sec-ipc-001",
                    "prompt_label": "Clé API",
                    "purpose": "BeginSecretImport:ipc"
                }
            }),
        ),
    )
    .expect("gui_complete_native_secret_import nominal");
    let raw_val: Value = ok_ipc.deserialize().expect("Value");
    let obj = raw_val.as_object().expect("objet JSON");
    assert_eq!(obj.len(), 4, "exactement 4 clés non secrètes : {raw_val}");
    assert_eq!(obj.get("import_session_id"), Some(&json!("sis-ipc-001")));
    assert_eq!(obj.get("secret_ref_id"), Some(&json!("sec-ipc-001")));
    assert_eq!(obj.get("state"), Some(&json!("completed")));
    assert_eq!(obj.get("byte_length_accepted"), Some(&json!(CANARY.len())));
    assert!(!raw_val.to_string().contains(CANARY));

    // Annulation utilisateur -> state=cancelled, byte_length_accepted=0
    let cancelled: NativeSecretImportOutcome = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_complete_native_secret_import",
            json!({
                "input": {
                    "import_session_id": "sis-ipc-002",
                    "secret_ref_id": "sec-ipc-002",
                    "prompt_label": "Clé API",
                    "purpose": "BeginSecretImport:ipc"
                }
            }),
        ),
    )
    .expect("cancelled")
    .deserialize()
    .expect("deserialize cancelled");
    assert_eq!(cancelled.state, NativeSecretImportState::Cancelled);
    assert_eq!(cancelled.byte_length_accepted, 0);

    // Absence de TTY -> state=no_interactive_channel, byte_length_accepted=0
    let no_tty: NativeSecretImportOutcome = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_complete_native_secret_import",
            json!({
                "input": {
                    "import_session_id": "sis-ipc-003",
                    "secret_ref_id": "sec-ipc-003",
                    "prompt_label": "Clé API",
                    "purpose": "BeginSecretImport:ipc"
                }
            }),
        ),
    )
    .expect("no_tty")
    .deserialize()
    .expect("deserialize no_tty");
    assert_eq!(no_tty.state, NativeSecretImportState::NoInteractiveChannel);
    assert_eq!(no_tty.byte_length_accepted, 0);

    // Erreur IO -> erreur structurée sans secret
    let io_err = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_complete_native_secret_import",
            json!({
                "input": {
                    "import_session_id": "sis-ipc-004",
                    "secret_ref_id": "sec-ipc-004",
                    "prompt_label": "Clé API",
                    "purpose": "BeginSecretImport:ipc"
                }
            }),
        ),
    )
    .expect_err("IO error must propagate");
    let err_str = io_err.to_string();
    assert!(!err_str.contains(CANARY));
    assert!(err_str.contains("terminal indisponible"));
}
