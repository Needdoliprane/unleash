// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration des ponts hôte `unleash-gui` :
//! - Pont updater (`update_bridge`: `GuiUpdaterPolicy` épinglée côté hôte, `check_release_update`,
//!   `apply_release_update`, commandes Tauri `gui_check_update` et `gui_apply_update`,
//!   `ADR-14`, `Q-16`, `EXT-DIST`, `REQ-UI-014`).
//! - Pont natif `BeginSecretImport` (`secret_bridge`: `NativeSecretImportSpec`,
//!   `NativeSecretImportOutcome`, `NativeSecretReader`, `PlatformSecretPromptReader`,
//!   persistance réelle dans `KeyringPort`, commande Tauri `gui_complete_native_secret_import`,
//!   canari secret zéro-fuite, `REQ-SEC-003`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::HashMap;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use secrecy::ExposeSecret as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tauri::Manager;
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::webview::InvokeRequest;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use unleash_domain::SecretRef;
use unleash_gui::{
    GuiAppState, GuiError, GuiUpdateApplyRequest, GuiUpdateApplyResponse, GuiUpdateApplyStatus,
    GuiUpdateCheckRequest, GuiUpdateCheckResponse, GuiUpdateCheckStatus, GuiUpdaterPolicy,
    MAX_NATIVE_SECRET_BYTES, MAX_SECRET_IDENTIFIER_BYTES, MAX_SECRET_PROMPT_LABEL_BYTES,
    MAX_SECRET_PURPOSE_BYTES, NativeSecretImportOutcome, NativeSecretImportSpec,
    NativeSecretImportState, NativeSecretReadResult, NativeSecretReader,
    PlatformSecretPromptReader, apply_release_update, check_release_update,
    complete_native_secret_import, configure_builder, current_platform_triple,
};
use unleash_platform::{
    KeyringPort, LocalSecureKeyring, ScriptedSecretPrompt, UnavailableOsKeyring,
};
use unleash_testkit::local_test_dir;
use unleash_update::{
    DetachedSignature, MANIFEST_SCHEMA_VERSION, RELEASE_MANIFEST_SIGNATURE_DOMAIN, ReleaseChannel,
    ReleaseManifest, SignedReleaseManifest, TrustedPublicKey,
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

struct FixtureHttpServer {
    base_url: String,
    task: JoinHandle<()>,
}

impl FixtureHttpServer {
    async fn start_with<F>(build_routes: F) -> Self
    where
        F: FnOnce(&str) -> HashMap<String, (&'static str, Vec<u8>)>,
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local HTTP");
        let addr = listener.local_addr().expect("local_addr");
        let base_url = format!("http://{addr}");
        let routes = Arc::new(build_routes(&base_url));
        let task = tokio::spawn(async move {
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
        Self { base_url, task }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }
}

impl Drop for FixtureHttpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn generate_trusted_keypair(key_id: &str) -> (Ed25519KeyPair, TrustedPublicKey) {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("Ed25519 PKCS#8");
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("Ed25519 keypair");
    let pub_bytes: [u8; 32] = pair
        .public_key()
        .as_ref()
        .try_into()
        .expect("32 bytes Ed25519");
    let trusted = TrustedPublicKey::from_bytes(key_id, pub_bytes).expect("trusted key");
    (pair, trusted)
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
async fn t_m7_gui_update_bridge_host_pinned_policy_fail_closed_and_tauri_ipc() {
    let (pair, trusted_key) = generate_trusted_keypair("gui-key-2026-12");
    let artifact_bytes = b"#!/bin/sh\necho gui-host-updated-v0.2.0\n".to_vec();
    let expected_sha = hex::encode(Sha256::digest(&artifact_bytes));

    let artifact_clone = artifact_bytes.clone();
    let sha_clone = expected_sha.clone();
    let server = FixtureHttpServer::start_with(move |base_url| {
        let artifact_url = format!("{base_url}/unleash-gui-0.2.0.bin");
        let manifest = ReleaseManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            version: semver::Version::new(0, 2, 0),
            channel: ReleaseChannel::Stable,
            platform: current_platform_triple(),
            asset_url: artifact_url,
            sha256: sha_clone,
            size_bytes: u64::try_from(artifact_clone.len()).expect("u64"),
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

        let mut routes = HashMap::new();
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
            ("application/octet-stream", artifact_clone),
        );
        routes
    })
    .await;

    let manifest_url = server.url("/manifest.json");
    let bad_sig_url = server.url("/bad-sig.json");

    // 1. Fail-closed quand aucune GuiUpdaterPolicy n'est configurée sur l'hôte (pré-EXT-DIST)
    {
        let unconfigured_app = build_test_app(GuiAppState::new(None));
        let main_win = unconfigured_app
            .get_webview_window("main")
            .unwrap_or_else(|| {
                tauri::WebviewWindowBuilder::new(
                    &unconfigured_app,
                    "main",
                    tauri::WebviewUrl::default(),
                )
                .build()
                .expect("fenêtre main")
            });

        let check_err = tauri::test::get_ipc_response(
            &main_win,
            build_invoke_request("gui_check_update", json!({ "input": {} })),
        )
        .expect_err("gui_check_update doit échouer fail-closed sans politique hôte");
        assert!(
            check_err.to_string().contains("EXT-DIST"),
            "erreur fail-closed attendue : {check_err}"
        );

        let apply_err = tauri::test::get_ipc_response(
            &main_win,
            build_invoke_request("gui_apply_update", json!({ "input": { "dry_run": true } })),
        )
        .expect_err("gui_apply_update doit échouer fail-closed sans politique hôte");
        assert!(apply_err.to_string().contains("EXT-DIST"));
    }

    // Préparer la cible épinglée côté hôte (exécutable 0o755 sur Unix)
    let sandbox = local_test_dir("gui-update-bridge").expect("temp dir");
    let target_bin = sandbox.path().join("unleash-desktop");
    let old_bytes = b"#!/bin/sh\necho gui-host-old-v0.1.0\n".to_vec();
    fs::write(&target_bin, &old_bytes).expect("write target");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    // 2. Politique stricte sans opt-in loopback refuse `http://127.0.0.1` par défaut (M3)
    let strict_policy = GuiUpdaterPolicy::new(
        manifest_url.clone(),
        vec![trusted_key.clone()],
        target_bin.clone(),
    )
    .expect("policy");
    assert!(
        check_release_update(&strict_policy, &GuiUpdateCheckRequest::default())
            .await
            .is_err(),
        "loopback HTTP doit être refusé sans with_loopback_http_for_tests(true)"
    );

    // 3. Politique hôte valide avec opt-in loopback de test
    let host_policy = strict_policy
        .with_current_version(semver::Version::new(0, 1, 0))
        .with_loopback_http_for_tests(true)
        .with_timeout(Duration::from_secs(5));

    // Appels directs `check_release_update` (`update_available`, `up_to_date`, signature invalide, downgrade)
    let check_resp = check_release_update(&host_policy, &GuiUpdateCheckRequest::default())
        .await
        .expect("check_release_update réussit");
    assert_eq!(check_resp.status, GuiUpdateCheckStatus::UpdateAvailable);
    assert_eq!(check_resp.target_version, "0.2.0");
    assert_eq!(check_resp.artifact_sha256, expected_sha);

    let same_version_policy = host_policy
        .clone()
        .with_current_version(semver::Version::new(0, 2, 0));
    let up_to_date = check_release_update(&same_version_policy, &GuiUpdateCheckRequest::default())
        .await
        .expect("up_to_date réussit");
    assert_eq!(up_to_date.status, GuiUpdateCheckStatus::UpToDate);

    let mut bad_sig_policy = host_policy.clone();
    bad_sig_policy.manifest_url = bad_sig_url;
    assert!(
        check_release_update(&bad_sig_policy, &GuiUpdateCheckRequest::default())
            .await
            .is_err()
    );

    let downgrade_policy = host_policy
        .clone()
        .with_current_version(semver::Version::new(0, 3, 0));
    assert!(
        check_release_update(&downgrade_policy, &GuiUpdateCheckRequest::default())
            .await
            .is_err()
    );

    // `apply_release_update` en `dry_run` ne mute pas la cible
    let dry = apply_release_update(
        &host_policy,
        &GuiUpdateApplyRequest {
            channel: Some(String::from("stable")),
            dry_run: true,
            expected_target_version: Some(String::from("0.2.0")),
        },
    )
    .await
    .expect("apply dry_run réussit");
    assert_eq!(dry.status, GuiUpdateApplyStatus::DryRun);
    assert!(dry.dry_run);
    assert_eq!(fs::read(&target_bin).expect("read"), old_bytes);

    // `expected_target_version` divergent rejeté avant téléchargement
    assert!(
        apply_release_update(
            &host_policy,
            &GuiUpdateApplyRequest {
                channel: None,
                dry_run: true,
                expected_target_version: Some(String::from("9.9.9")),
            },
        )
        .await
        .is_err()
    );

    // 4. Invocation via vrai routeur Tauri `MockRuntime` avec politique hôte épinglée
    let app = build_test_app(GuiAppState::new(None).with_updater_policy(host_policy));
    let main_win = app.get_webview_window("main").unwrap_or_else(|| {
        tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
            .build()
            .expect("fenêtre main")
    });
    let untrusted_win =
        tauri::WebviewWindowBuilder::new(&app, "untrusted", tauri::WebviewUrl::default())
            .build()
            .expect("fenêtre untrusted");

    // Rejet par `deny_unknown_fields` si la WebView tente d'injecter un paramètre critique (E2)
    for forged_payload in [
        json!({ "target_bin": "/etc/passwd", "dry_run": false }),
        json!({ "public_key_hex": "aa".repeat(32), "dry_run": false }),
        json!({ "manifest_url": "https://evil.example/m.json", "dry_run": false }),
        json!({ "current_version": "0.0.1", "dry_run": false }),
    ] {
        let forged_apply = tauri::test::get_ipc_response(
            &main_win,
            build_invoke_request("gui_apply_update", json!({ "input": forged_payload })),
        );
        assert!(
            forged_apply.is_err(),
            "la WebView ne doit jamais pouvoir fournir de paramètre critique sur gui_apply_update"
        );
    }
    for forged_check_payload in [
        json!({ "manifest_url": "https://evil.example/m.json" }),
        json!({ "public_key_hex": "aa".repeat(32) }),
        json!({ "current_version": "0.0.1" }),
    ] {
        let forged_check = tauri::test::get_ipc_response(
            &main_win,
            build_invoke_request("gui_check_update", json!({ "input": forged_check_payload })),
        );
        assert!(
            forged_check.is_err(),
            "la WebView ne doit jamais pouvoir fournir de paramètre critique sur gui_check_update"
        );
    }

    // Fenêtre `untrusted` rejetée par ACL Tauri
    assert!(
        tauri::test::get_ipc_response(
            &untrusted_win,
            build_invoke_request("gui_check_update", json!({ "input": {} })),
        )
        .is_err()
    );

    // `gui_check_update` nominal sur `main`
    let ipc_check = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_check_update",
            json!({ "input": { "channel": "stable" } }),
        ),
    )
    .expect("gui_check_update IPC réussit");
    let ipc_check_resp: GuiUpdateCheckResponse = ipc_check.deserialize().expect("deserialize");
    assert_eq!(ipc_check_resp.status, GuiUpdateCheckStatus::UpdateAvailable);
    assert_eq!(ipc_check_resp.artifact_sha256, expected_sha);

    // `gui_apply_update` nominal sur `main` -> remplace atomiquement la cible épinglée par l'hôte
    let ipc_apply = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_apply_update",
            json!({
                "input": {
                    "channel": "stable",
                    "dry_run": false,
                    "expected_target_version": "0.2.0"
                }
            }),
        ),
    )
    .expect("gui_apply_update IPC réussit");
    let ipc_apply_resp: GuiUpdateApplyResponse = ipc_apply.deserialize().expect("deserialize");
    assert_eq!(ipc_apply_resp.status, GuiUpdateApplyStatus::Applied);
    assert!(ipc_apply_resp.backup_cleaned);
    assert_eq!(fs::read(&target_bin).expect("read"), artifact_bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&target_bin)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755);
    }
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
async fn t_m7_gui_native_secret_import_persists_in_keyring_zero_canary_leakage_and_bounds() {
    const CANARY: &str = "sk-CANARY-SECRET-NEVER-WEBVIEW-9f8e7d6c5b4a";

    // 1. Par défaut (sans backend OS configuré), fail-closed : JAMAIS `Completed` factice (E1)
    {
        let scripted_default = ScriptedSecretPrompt::new();
        scripted_default.push_secret(CANARY);
        let default_state = GuiAppState::new(None)
            .with_secret_reader(Arc::new(PlatformSecretPromptReader::new(scripted_default)))
            .with_secret_keyring(Arc::new(UnavailableOsKeyring::new(
                "Trousseau OS par défaut indisponible (EXT-DIST)",
            )));
        default_state
            .register_secret_import_session(
                "sis-default-fail-closed",
                "sec-fail-closed",
                "BeginSecretImport:default",
            )
            .expect("register test session");
        let app = build_test_app(default_state);
        let main_win = app.get_webview_window("main").unwrap_or_else(|| {
            tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
                .build()
                .expect("fenêtre main")
        });
        let err = tauri::test::get_ipc_response(
            &main_win,
            build_invoke_request(
                "gui_complete_native_secret_import",
                json!({
                    "input": {
                        "import_session_id": "sis-default-fail-closed",
                        "secret_ref_id": "sec-fail-closed",
                        "prompt_label": "Clé API",
                        "purpose": "BeginSecretImport:default"
                    }
                }),
            ),
        )
        .expect_err("le coffre UnavailableOsKeyring par défaut doit échouer fail-closed");
        let err_text = err.to_string();
        assert!(
            !err_text.contains(CANARY),
            "fuite canari erreur : {err_text}"
        );
        assert!(err_text.contains("EXT-DIST") || err_text.contains("indisponible"));
    }

    // 2. Vérification directe `complete_native_secret_import` avec `LocalSecureKeyring`
    let keyring = Arc::new(LocalSecureKeyring::new());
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

    let outcome =
        complete_native_secret_import(&spec, &reader, keyring.as_ref()).expect("capture réussit");
    assert_eq!(outcome.import_session_id, "sis-m7-001");
    assert_eq!(outcome.secret_ref_id, "sec-openai-prod");
    assert_eq!(outcome.state, NativeSecretImportState::Completed);
    assert_eq!(outcome.byte_length_accepted, CANARY.len());

    // Preuve de persistance réelle dans le coffre sous `secret_ref_id`
    let stored = keyring
        .load(&SecretRef::new("sec-openai-prod").expect("ref"))
        .expect("secret effectivement persisté dans KeyringPort");
    assert_eq!(stored.expose_secret(), CANARY);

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

    // 3. Plafond strict `<= 64 KiB` et bornes des champs `NativeSecretImportSpec` (M5)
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
    let too_long = complete_native_secret_import(&max_spec, &bad_reader, keyring.as_ref())
        .expect("outcome TooLong");
    assert_eq!(too_long.state, NativeSecretImportState::TooLong);
    assert_eq!(too_long.byte_length_accepted, 0);
    assert!(!serde_json::to_string(&too_long).unwrap().contains(CANARY));

    for invalid_spec in [
        NativeSecretImportSpec {
            max_bytes: Some(MAX_NATIVE_SECRET_BYTES + 1),
            ..max_spec.clone()
        },
        NativeSecretImportSpec {
            max_bytes: Some(0),
            ..max_spec.clone()
        },
        NativeSecretImportSpec {
            import_session_id: "a".repeat(MAX_SECRET_IDENTIFIER_BYTES + 1),
            ..max_spec.clone()
        },
        NativeSecretImportSpec {
            secret_ref_id: "b".repeat(MAX_SECRET_IDENTIFIER_BYTES + 1),
            ..max_spec.clone()
        },
        NativeSecretImportSpec {
            prompt_label: "c".repeat(MAX_SECRET_PROMPT_LABEL_BYTES + 1),
            ..max_spec.clone()
        },
        NativeSecretImportSpec {
            purpose: "d".repeat(MAX_SECRET_PURPOSE_BYTES + 1),
            ..max_spec
        },
    ] {
        assert!(
            complete_native_secret_import(&invalid_spec, &bad_reader, keyring.as_ref()).is_err(),
            "spec hors bornes doit être rejetée : {invalid_spec:?}"
        );
    }

    // 4. Invocation réelle via Tauri `MockRuntime` avec `LocalSecureKeyring` injecté
    let ipc_keyring = Arc::new(LocalSecureKeyring::new());
    let scripted_ipc = ScriptedSecretPrompt::new();
    scripted_ipc.push_secret(CANARY);
    scripted_ipc.push_secret(CANARY); // pour le test coffre verrouillé
    scripted_ipc.push_cancelled();
    scripted_ipc.push_no_tty();
    scripted_ipc.push_io_error("terminal indisponible");

    let state = GuiAppState::new(None)
        .with_secret_reader(Arc::new(PlatformSecretPromptReader::new(scripted_ipc)))
        .with_secret_keyring(Arc::clone(&ipc_keyring) as Arc<dyn KeyringPort>);
    for (sid, sref, purpose) in [
        ("sis-ipc-001", "sec-ipc-001", "BeginSecretImport:ipc"),
        (
            "sis-ipc-locked",
            "sec-ipc-locked",
            "BeginSecretImport:locked",
        ),
        ("sis-ipc-002", "sec-ipc-002", "BeginSecretImport:ipc"),
        ("sis-ipc-003", "sec-ipc-003", "BeginSecretImport:ipc"),
        ("sis-ipc-004", "sec-ipc-004", "BeginSecretImport:ipc"),
    ] {
        state
            .register_secret_import_session(sid, sref, purpose)
            .expect("enregistrement session import de test");
    }
    assert!(
        !format!("{state:?}").contains(CANARY),
        "GuiAppState::Debug ne doit jamais révéler le coffre"
    );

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
    assert!(
        tauri::test::get_ipc_response(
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
        )
        .is_err()
    );

    // Fenêtre `untrusted` refusée par ACL Tauri
    assert!(
        tauri::test::get_ipc_response(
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
        )
        .is_err()
    );

    // Appel nominal sur `main` : retourne exactement 4 clés, zéro fuite du canari, ET persisté dans `ipc_keyring`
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

    let ipc_stored = ipc_keyring
        .load(&SecretRef::new("sec-ipc-001").expect("ref"))
        .expect("secret canari effectivement persisté dans le coffre via MockRuntime");
    assert_eq!(ipc_stored.expose_secret(), CANARY);

    // Coffre verrouillé -> erreur typée sans canari et jamais `Completed`
    ipc_keyring.lock();
    let locked_err = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_complete_native_secret_import",
            json!({
                "input": {
                    "import_session_id": "sis-ipc-locked",
                    "secret_ref_id": "sec-ipc-locked",
                    "prompt_label": "Clé API",
                    "purpose": "BeginSecretImport:locked"
                }
            }),
        ),
    )
    .expect_err("un coffre verrouillé ne doit jamais retourner Completed");
    assert!(!locked_err.to_string().contains(CANARY));
    ipc_keyring.unlock();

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
