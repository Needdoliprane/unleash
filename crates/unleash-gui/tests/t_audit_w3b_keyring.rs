// SPDX-License-Identifier: Apache-2.0
//! Audit W3B / SEC-001 : câblage `OsNativeKeyring::detect_default()` dans `GuiAppState`
//! et liaison stricte `import_session_id` <-> `secret_ref_id` dans `secret_bridge.rs`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tauri::Manager as _;
use tauri::ipc::InvokeBody;
use tauri::webview::InvokeRequest;
use unleash_domain::SecretRef;
use unleash_gui::{
    GuiAppState, NativeSecretImportOutcome, NativeSecretImportSpec, NativeSecretImportState,
    PlatformSecretPromptReader, configure_builder,
};
use unleash_platform::ScriptedSecretPrompt;
use unleash_platform::keyring::{KeyringCommandOutput, KeyringCommandRunner, OsNativeKeyring};
use zeroize::Zeroizing;

#[derive(Default)]
struct InMemorySecurityRunner {
    entries: Mutex<BTreeMap<String, String>>,
    argv_log: Mutex<Vec<Vec<String>>>,
}

impl KeyringCommandRunner for InMemorySecurityRunner {
    fn run_command(
        &self,
        program: &str,
        args: &[&str],
        stdin_bytes: Option<&[u8]>,
        _required_env: &[(&str, &str)],
    ) -> Result<KeyringCommandOutput, std::io::Error> {
        self.argv_log
            .lock()
            .unwrap()
            .push(args.iter().map(|s| (*s).to_owned()).collect());
        let stdin_text =
            stdin_bytes.map_or_else(String::new, |b| String::from_utf8_lossy(b).into_owned());
        assert_eq!(program, "/usr/bin/security");
        let tokens: Vec<&str> = stdin_text.split_whitespace().collect();
        let account = tokens
            .windows(2)
            .find(|w| w[0] == "-a")
            .map_or_else(String::new, |w| w[1].to_owned());
        let service = tokens
            .windows(2)
            .find(|w| w[0] == "-s")
            .map_or_else(String::new, |w| w[1].to_owned());
        let key = format!("{service}::{account}");
        match tokens.first().copied().unwrap_or("") {
            "add-generic-password" => {
                let hex_pw = tokens.windows(2).find(|w| w[0] == "-X").unwrap()[1];
                let pw = String::from_utf8(hex::decode(hex_pw).unwrap()).unwrap();
                self.entries.lock().unwrap().insert(key, pw);
                Ok(KeyringCommandOutput {
                    exit_code: Some(0),
                    stdout: Zeroizing::new(Vec::new()),
                    stderr: Vec::new(),
                })
            }
            "find-generic-password" => {
                if let Some(val) = self.entries.lock().unwrap().get(&key).cloned() {
                    let out = if tokens.contains(&"-w") {
                        format!("{val}\n").into_bytes()
                    } else {
                        b"class: \"genp\"\n".to_vec()
                    };
                    Ok(KeyringCommandOutput {
                        exit_code: Some(0),
                        stdout: Zeroizing::new(out),
                        stderr: Vec::new(),
                    })
                } else {
                    Ok(KeyringCommandOutput {
                        exit_code: Some(44),
                        stdout: Zeroizing::new(Vec::new()),
                        stderr: b"not found".to_vec(),
                    })
                }
            }
            _ => unreachable!("unexpected security command"),
        }
    }
}

fn build_test_app(state: GuiAppState) -> tauri::App<tauri::test::MockRuntime> {
    configure_builder(tauri::test::mock_builder(), state)
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("app Tauri mock")
}

fn build_invoke_request(cmd: &str, body: Value) -> InvokeRequest {
    InvokeRequest {
        cmd: cmd.to_owned(),
        callback: tauri::ipc::CallbackFn(1),
        error: tauri::ipc::CallbackFn(2),
        url: "tauri://localhost".parse().expect("url tauri valide"),
        body: InvokeBody::Json(body),
        headers: tauri::http::HeaderMap::new(),
        invoke_key: tauri::test::INVOKE_KEY.to_owned(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_audit_w3b_gui_os_native_keyring_and_session_binding_enforced() {
    const CANARY: &str = "sk-CANARY-GUI-OS-KEYRING-012345";
    let runner = Arc::new(InMemorySecurityRunner::default());
    let native_keyring: Arc<dyn unleash_platform::KeyringPort> = Arc::new(
        OsNativeKeyring::for_macos_with_runner(Arc::clone(&runner) as Arc<_>),
    );

    let prompt = ScriptedSecretPrompt::new();
    prompt.push_secret(CANARY);

    let state = GuiAppState::new(None)
        .with_secret_reader(Arc::new(PlatformSecretPromptReader::new(prompt)))
        .with_secret_keyring(Arc::clone(&native_keyring));

    // Pre-register bound session from BeginSecretImport (both secret_ref_id and expected_purpose)
    state
        .register_secret_import_session(
            "sis-bound-001",
            "sec-expected-001",
            "BeginSecretImport:openai",
        )
        .expect("binding valid");

    let app = build_test_app(state);
    let main_win = app.get_webview_window("main").unwrap_or_else(|| {
        tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
            .build()
            .expect("fenêtre main")
    });

    // 0. Unknown / unregistered import_session_id -> refused fail-closed without prompting or storing
    let unknown_err = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_complete_native_secret_import",
            json!({
                "input": {
                    "import_session_id": "sis-unregistered-invented-999",
                    "secret_ref_id": "sec-tampered-999",
                    "prompt_label": "API Key",
                    "purpose": "BeginSecretImport:openai"
                }
            }),
        ),
    )
    .expect_err("unregistered import_session_id must be rejected fail-closed");
    assert!(!unknown_err.to_string().contains(CANARY));

    // 1. Mismatched secret_ref_id or purpose for a bound import_session_id -> refused WITHOUT consuming prompt/storing
    let mismatched_purpose = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_complete_native_secret_import",
            json!({
                "input": {
                    "import_session_id": "sis-bound-001",
                    "secret_ref_id": "sec-expected-001",
                    "prompt_label": "API Key",
                    "purpose": "BeginSecretImport:wrong_purpose"
                }
            }),
        ),
    )
    .expect_err("mismatched purpose must be rejected");
    assert!(!mismatched_purpose.to_string().contains(CANARY));
    let mismatched = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_complete_native_secret_import",
            json!({
                "input": {
                    "import_session_id": "sis-bound-001",
                    "secret_ref_id": "sec-tampered-999",
                    "prompt_label": "API Key",
                    "purpose": "BeginSecretImport:openai"
                }
            }),
        ),
    )
    .expect_err("tampered secret_ref_id must be rejected");
    assert!(!mismatched.to_string().contains(CANARY));
    assert!(matches!(
        native_keyring.load(&SecretRef::new("sec-tampered-999").unwrap()),
        Err(unleash_platform::KeyringError::NotFound)
    ));

    // 2. Raw secret embedded inside import_session_id or secret_ref_id -> rejected fail-closed
    assert!(
        NativeSecretImportSpec {
            import_session_id: "sk-live-secret-in-id".to_owned(),
            secret_ref_id: "sec-ok".to_owned(),
            prompt_label: "Key".to_owned(),
            purpose: "BeginSecretImport:openai".to_owned(),
            max_bytes: None,
        }
        .validate()
        .is_err()
    );
    assert!(
        NativeSecretImportSpec {
            import_session_id: "sis-ok".to_owned(),
            secret_ref_id: "sec/../escape".to_owned(),
            prompt_label: "Key".to_owned(),
            purpose: "BeginSecretImport:openai".to_owned(),
            max_bytes: None,
        }
        .validate()
        .is_err()
    );

    // 3. Matching bound session + secret_ref_id -> stores cleanly via native runner (zero argv secrets)
    let ok_resp = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_complete_native_secret_import",
            json!({
                "input": {
                    "import_session_id": "sis-bound-001",
                    "secret_ref_id": "sec-expected-001",
                    "prompt_label": "API Key",
                    "purpose": "BeginSecretImport:openai"
                }
            }),
        ),
    )
    .expect("bound import succeeds");
    let outcome: NativeSecretImportOutcome = ok_resp.deserialize().unwrap();
    assert_eq!(outcome.state, NativeSecretImportState::Completed);
    assert_eq!(outcome.byte_length_accepted, CANARY.len());

    let loaded = native_keyring
        .load(&SecretRef::new("sec-expected-001").unwrap())
        .unwrap();
    assert_eq!(secrecy::ExposeSecret::expose_secret(&loaded), CANARY);
    for argv in runner.argv_log.lock().unwrap().iter() {
        assert_eq!(argv, &vec!["-i".to_owned()]);
    }

    // 4. Replaying an already-completed import_session_id -> refused
    let replay_err = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_complete_native_secret_import",
            json!({
                "input": {
                    "import_session_id": "sis-bound-001",
                    "secret_ref_id": "sec-expected-001",
                    "prompt_label": "API Key",
                    "purpose": "BeginSecretImport:openai"
                }
            }),
        ),
    )
    .expect_err("replaying completed import_session_id must be rejected");
    assert!(!replay_err.to_string().contains(CANARY));

    // 5. Registering >256 other sessions (and rejecting above active cap) MUST NOT evict `sis-bound-001` tombstone
    let app_state = app.state::<GuiAppState>();
    for idx in 0..256 {
        app_state
            .register_secret_import_session(
                format!("sis-cap-{idx:03}"),
                format!("sec-cap-{idx:03}"),
                "BeginSecretImport:cap",
            )
            .expect("within active session cap");
    }
    let overflow_err = app_state
        .register_secret_import_session(
            "sis-cap-overflow",
            "sec-cap-overflow",
            "BeginSecretImport:cap",
        )
        .expect_err("exceeding MAX_TRACKED_IMPORT_SESSIONS must fail closed instead of evicting");
    assert!(!overflow_err.to_string().contains(CANARY));

    let post_flood_replay = tauri::test::get_ipc_response(
        &main_win,
        build_invoke_request(
            "gui_complete_native_secret_import",
            json!({
                "input": {
                    "import_session_id": "sis-bound-001",
                    "secret_ref_id": "sec-expected-001",
                    "prompt_label": "API Key",
                    "purpose": "BeginSecretImport:openai"
                }
            }),
        ),
    )
    .expect_err("completed tombstone must survive 256-session flood and stay rejected");
    assert!(!post_flood_replay.to_string().contains(CANARY));
}
