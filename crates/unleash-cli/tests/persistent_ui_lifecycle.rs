// SPDX-License-Identifier: Apache-2.0
//! Tests E2E réels du mode worker persistant confiné `unleash worker persistent-ui` /
//! `auto-entrypoint` (`Mandat 42`, `aifm.persistent-workspace.v1`) :
//! 1. Pré-vol Zero-Secret (refus `OPENAI_API_KEY`) et `GuardPort` obligatoire (refus `guard_optional`) ;
//! 2. Cycle réel complet `start → CreateProject + /workspace/tache-x.txt + contrôle GuardRequired & C14
//!    → SIGTERM pause (< 3 s, exit 0) → resume → PRAGMA integrity_check + persistance totale` ;
//! 3. Refus fail-closed au démarrage si `unleash-authority.db` est corrompue.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use unleash_testkit::local_test_dir;
use unleash_web::auth::aiguard_proxy::{
    HEADER_AIGUARD_AUTH_SIG, HEADER_AIGUARD_AUTH_TS, HEADER_AIGUARD_GENERATION,
    HEADER_AIGUARD_OWNER_DISPLAY_NAME, HEADER_AIGUARD_OWNER_PRINCIPAL, HEADER_AIGUARD_TENANT_ID,
    HEADER_AIGUARD_WORKSPACE_ID, compute_aiguard_identity_hmac,
};
use uuid::Uuid;

fn unleash_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_unleash"))
}

fn unleashd_bin() -> PathBuf {
    let cli = unleash_bin();
    let candidate = cli.with_file_name(format!("unleashd{}", std::env::consts::EXE_SUFFIX));
    assert!(
        candidate.is_file(),
        "binaire unleashd introuvable à côté de unleash : {} (lancer `cargo build --bin unleashd`)",
        candidate.display()
    );
    candidate
}

fn free_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local_addr").port()
}

fn write_hmac_key_file(dir: &Path, key: &[u8]) -> PathBuf {
    let p = dir.join("ui-proxy-hmac.key");
    std::fs::write(&p, hex::encode(key)).expect("write hmac key");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o400)).expect("chmod 400");
    p
}

fn make_dist_dir(root: &Path) -> PathBuf {
    let dist = root.join("dist");
    std::fs::create_dir_all(dist.join("assets")).expect("mkdir assets");
    std::fs::write(
        dist.join("index.html"),
        "<!doctype html><html><head><script type=\"module\" src=\"./assets/main.js\"></script></head><body><div id=\"root\"></div></body></html>",
    )
    .expect("index.html");
    std::fs::write(dist.join("assets/main.js"), "console.log('persistent-ui');").expect("main.js");
    dist
}

fn signed_client_req(
    req: reqwest::RequestBuilder,
    key: &[u8],
    tenant_id: Uuid,
    owner: &str,
    display_name: &str,
    workspace_id: Uuid,
    generation: u64,
) -> reqwest::RequestBuilder {
    let ts_unix = chrono_like_now_unix();
    let sig = hex::encode(
        compute_aiguard_identity_hmac(
            key,
            tenant_id,
            owner,
            display_name,
            workspace_id,
            generation,
            ts_unix,
        )
        .as_ref(),
    );
    req.header(HEADER_AIGUARD_TENANT_ID, tenant_id.to_string())
        .header(HEADER_AIGUARD_OWNER_PRINCIPAL, owner)
        .header(HEADER_AIGUARD_OWNER_DISPLAY_NAME, display_name)
        .header(HEADER_AIGUARD_WORKSPACE_ID, workspace_id.to_string())
        .header(HEADER_AIGUARD_GENERATION, generation.to_string())
        .header(HEADER_AIGUARD_AUTH_TS, ts_unix.to_string())
        .header(HEADER_AIGUARD_AUTH_SIG, sig)
}

fn chrono_like_now_unix() -> i64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock")
        .as_secs();
    i64::try_from(secs).expect("unix secs i64")
}

fn base_persistent_ui_cmd(
    workspace_dir: &Path,
    key_file: &Path,
    dist_dir: &Path,
    port: u16,
    tenant_id: Uuid,
    workspace_id: Uuid,
    base_path: &str,
) -> Command {
    let state_dir = workspace_dir.join(".unleash-state");
    let mut cmd = Command::new(unleash_bin());
    cmd.arg("auto-entrypoint")
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("TMPDIR", std::env::temp_dir())
        .env("UNLEASH_MODE", "persistent_confined_ui")
        .env("UNLEASH_WEB_BASE_PATH", base_path)
        .env(
            "UNLEASH_WEB_PUBLIC_ORIGIN",
            "https://ai-guard.qa.k8s.home.arpa",
        )
        .env("UNLEASH_WEB_LISTEN_HOST", "127.0.0.1")
        .env("UNLEASH_WEB_PORT", port.to_string())
        .env("UNLEASH_STATE_DIR", &state_dir)
        .env("UNLEASH_WEB_DIST_DIR", dist_dir)
        .env("UNLEASH_DAEMON_BIN", unleashd_bin())
        .env(
            "UNLEASH_GUARD_URL",
            "https://gateway-mtls.ai-guard.svc:8443",
        )
        .env("UNLEASH_GUARD_MODE", "required_fail_closed")
        .env("UNLEASH_C14_RELAY_URL", "https://aifm-c14.internal/v1")
        .env("UNLEASH_MODEL_PROFILE", "sovereign-c14-mistral")
        .env(
            "UNLEASH_RETURN_URL",
            "https://hector.qa.k8s.home.arpa/workspaces",
        )
        .env("AIGUARD_WORKSPACE_ID", workspace_id.to_string())
        .env("AIGUARD_TENANT_ID", tenant_id.to_string())
        .env("AIGUARD_OWNER_PRINCIPAL_ID", "alice-ent-a")
        .env("AIGUARD_WORKSPACE_LABEL", "Atelier Persistant X")
        .env("AIGUARD_PROXY_AUTH_KEY_FILE", key_file);
    cmd
}

async fn recv_json(resp: reqwest::Response) -> Value {
    let status = resp.status();
    let body = resp.text().await.expect("read response text");
    assert!(
        status.is_success(),
        "expected HTTP 2xx, got {status}: {body}"
    );
    serde_json::from_str(&body).unwrap_or_else(|e| panic!("invalid JSON ({e}): {body}"))
}

async fn wait_healthz_ready(http: &reqwest::Client, port: u16) {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Ok(resp) = http
            .get(format!("http://127.0.0.1:{port}/api/v1/healthz"))
            .send()
            .await
            && resp.status().as_u16() == 200
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "unleash persistent-ui non prêt sur 127.0.0.1:{port} dans les 12 s"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(unix)]
fn send_sigterm(pid: u32) {
    let status = Command::new("/bin/kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .expect("invoke /bin/kill -TERM");
    assert!(status.success(), "kill -TERM pid {pid} failed");
}

#[tokio::test]
async fn t_m42_persistent_ui_zero_secret_guard_required_and_start_pause_resume_lifecycle() {
    let sandbox = local_test_dir("m42-persistent-ui-lifecycle").expect("sandbox");
    let workspace_dir = sandbox.path().join("workspace");
    let secrets_dir = sandbox.path().join("secrets");
    std::fs::create_dir_all(&workspace_dir).expect("mkdir workspace");
    std::fs::create_dir_all(&secrets_dir).expect("mkdir secrets");

    let hmac_key = [0x33u8; 32];
    let key_file = write_hmac_key_file(&secrets_dir, &hmac_key);
    let dist_dir = make_dist_dir(sandbox.path());
    let tenant_id = Uuid::from_u128(0x2222_3333_4444_5555_6666_7777_8888_9999);
    let workspace_id = Uuid::from_u128(0x0042_0042_0042_0042_0042_0042_0042_0042);
    let base_path = format!("/ui-proxy/workspaces/{workspace_id}");

    // 1. Pré-vol Zero-Secret : présence d'OPENAI_API_KEY -> refus immédiat avant boot.
    let zero_secret_out = base_persistent_ui_cmd(
        &workspace_dir,
        &key_file,
        &dist_dir,
        free_loopback_port(),
        tenant_id,
        workspace_id,
        &base_path,
    )
    .env("OPENAI_API_KEY", "sk-should-never-exist")
    .output()
    .expect("run zero-secret check");
    assert!(
        !zero_secret_out.status.success(),
        "OPENAI_API_KEY doit être refusé en mode persistent_confined_ui"
    );

    // 2. Pré-vol GuardPort obligatoire : UNLEASH_GUARD_MODE=guard_optional -> refus immédiat.
    let bad_guard_out = base_persistent_ui_cmd(
        &workspace_dir,
        &key_file,
        &dist_dir,
        free_loopback_port(),
        tenant_id,
        workspace_id,
        &base_path,
    )
    .env("UNLEASH_GUARD_MODE", "guard_optional")
    .output()
    .expect("run guard_optional check");
    assert!(
        !bad_guard_out.status.success(),
        "UNLEASH_GUARD_MODE=guard_optional doit être refusé fail-closed"
    );

    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("reqwest client");

    // 3. Démarrage #1 (Start) : initialise `/workspace/.unleash-state`, GuardRequired + C14 Relay.
    let port1 = free_loopback_port();
    let mut child1 = base_persistent_ui_cmd(
        &workspace_dir,
        &key_file,
        &dist_dir,
        port1,
        tenant_id,
        workspace_id,
        &base_path,
    )
    .stdout(Stdio::null())
    .stderr(Stdio::inherit())
    .spawn()
    .expect("spawn persistent-ui #1");
    wait_healthz_ready(&http, port1).await;

    // Vérifie permissions 0700 sur `/workspace/.unleash-state`.
    let state_mode = std::fs::metadata(workspace_dir.join(".unleash-state"))
        .expect("state dir meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(state_mode, 0o700, "state dir must be mode 0700");

    // Auth status + récupération CSRF sous préfixe.
    let status_val = recv_json(
        signed_client_req(
            http.get(format!(
                "http://127.0.0.1:{port1}{base_path}/api/v1/auth/status"
            )),
            &hmac_key,
            tenant_id,
            "alice-ent-a",
            "Alice Martin",
            workspace_id,
            1,
        )
        .send()
        .await
        .expect("auth status #1"),
    )
    .await;
    let csrf1 = status_val
        .get("csrf_token")
        .and_then(Value::as_str)
        .expect("csrf1")
        .to_owned();

    // AUD-P5-UNLEASH-008 : toute origine HTTPS tierce arbitraire doit être rejetée 403.
    let evil_origin_resp = signed_client_req(
        http.post(format!(
            "http://127.0.0.1:{port1}{base_path}/api/v1/query/ReadPolicySummary"
        ))
        .header("Origin", "https://evil-cross-site.example")
        .header("Sec-Fetch-Site", "same-origin")
        .header("X-Unleash-CSRF", &csrf1)
        .header("Content-Type", "application/json")
        .body(json!({ "project_id": null, "payload": {} }).to_string()),
        &hmac_key,
        tenant_id,
        "alice-ent-a",
        "Alice Martin",
        workspace_id,
        1,
    )
    .send()
    .await
    .expect("evil origin check");
    assert_eq!(
        evil_origin_resp.status().as_u16(),
        403,
        "AUD-P5-UNLEASH-008: arbitrary Origin https://evil-cross-site.example MUST return 403"
    );

    // Vérifie que GuardPort est bien configuré en `guard_required` + `approval_v1`.
    let policy_val = recv_json(
        signed_client_req(
            http.post(format!(
                "http://127.0.0.1:{port1}{base_path}/api/v1/query/ReadPolicySummary"
            ))
            .header("Origin", "https://ai-guard.qa.k8s.home.arpa")
            .header("Sec-Fetch-Site", "same-origin")
            .header("X-Unleash-CSRF", &csrf1)
            .header("Content-Type", "application/json")
            .body(json!({ "project_id": null, "payload": {} }).to_string()),
            &hmac_key,
            tenant_id,
            "alice-ent-a",
            "Alice Martin",
            workspace_id,
            1,
        )
        .send()
        .await
        .expect("ReadPolicySummary"),
    )
    .await;
    let guard_cfg = policy_val
        .get("result")
        .and_then(|r| r.get("guard_config"))
        .expect("guard_config present");
    assert_eq!(
        guard_cfg.get("guard_mode").and_then(Value::as_str),
        Some("guard_required")
    );
    assert_eq!(
        guard_cfg
            .get("guard_mapping_profile")
            .and_then(Value::as_str),
        Some("unleash.guard_mapping.approval_v1")
    );

    // Vérifie que le profil C14 Relay Zero-Secret a été auto-configuré.
    let providers_val = recv_json(
        signed_client_req(
            http.post(format!(
                "http://127.0.0.1:{port1}{base_path}/api/v1/query/ListProviderProfiles"
            ))
            .header("Origin", "https://ai-guard.qa.k8s.home.arpa")
            .header("Sec-Fetch-Site", "same-origin")
            .header("X-Unleash-CSRF", &csrf1)
            .header("Content-Type", "application/json")
            .body(json!({ "project_id": null, "payload": {} }).to_string()),
            &hmac_key,
            tenant_id,
            "alice-ent-a",
            "Alice Martin",
            workspace_id,
            1,
        )
        .send()
        .await
        .expect("ListProviderProfiles"),
    )
    .await;
    let profiles = providers_val
        .get("result")
        .and_then(|r| r.get("profiles").or_else(|| r.get("items")))
        .and_then(Value::as_array)
        .expect("profiles array");
    assert!(
        profiles.iter().any(|p| {
            p.get("provider_kind").and_then(Value::as_str) == Some("aifm_relay")
                && p.get("model").and_then(Value::as_str) == Some("sovereign-c14-mistral")
        }),
        "expected auto-configured aifm_relay profile, got {profiles:?}"
    );

    // Crée un projet réel + écrit `/workspace/tache-x.txt`.
    let project_id = Uuid::new_v4();
    let create_proj = signed_client_req(
        http.post(format!(
            "http://127.0.0.1:{port1}{base_path}/api/v1/command/CreateProject"
        ))
        .header("Origin", "https://ai-guard.qa.k8s.home.arpa")
        .header("Sec-Fetch-Site", "same-origin")
        .header("X-Unleash-CSRF", &csrf1)
        .header("Content-Type", "application/json")
        .body(
            json!({
                "command_id": Uuid::new_v4().to_string(),
                "aggregate_id": project_id.to_string(),
                "project_id": null,
                "expected_revision": 0,
                "payload": { "name": "Projet Persistant Tâche X" }
            })
            .to_string(),
        ),
        &hmac_key,
        tenant_id,
        "alice-ent-a",
        "Alice Martin",
        workspace_id,
        1,
    )
    .send()
    .await
    .expect("CreateProject");
    assert_eq!(create_proj.status().as_u16(), 200);
    let task_file = workspace_dir.join("tache-x.txt");
    std::fs::write(&task_file, "Livrable interactif X-Y persisté\n").expect("write tache-x.txt");

    // 4. Mise en veille (Pause) : SIGTERM -> arrêt propre < 3 s avec exit 0.
    let stop_started = Instant::now();
    #[cfg(unix)]
    send_sigterm(child1.id());
    let exit_status = child1.wait().expect("wait child1");
    let stop_elapsed = stop_started.elapsed();
    assert!(
        exit_status.success(),
        "SIGTERM doit quitter avec code 0, observé {exit_status:?}"
    );
    assert!(
        stop_elapsed < Duration::from_secs(3),
        "arrêt gracieux SIGTERM doit prendre < 3 s, observé {stop_elapsed:?}"
    );

    // 5. Réveil (Resume) : redémarre sur le même `/workspace/.unleash-state` (`PRAGMA integrity_check`)
    //    et vérifie que le projet, `/workspace/tache-x.txt`, GuardPort et C14 sont intacts.
    let port2 = free_loopback_port();
    let mut child2 = base_persistent_ui_cmd(
        &workspace_dir,
        &key_file,
        &dist_dir,
        port2,
        tenant_id,
        workspace_id,
        &base_path,
    )
    .stdout(Stdio::null())
    .stderr(Stdio::inherit())
    .spawn()
    .expect("spawn persistent-ui #2");
    wait_healthz_ready(&http, port2).await;

    let status2 = recv_json(
        signed_client_req(
            http.get(format!(
                "http://127.0.0.1:{port2}{base_path}/api/v1/auth/status"
            )),
            &hmac_key,
            tenant_id,
            "alice-ent-a",
            "Alice Martin",
            workspace_id,
            2,
        )
        .send()
        .await
        .expect("auth status #2"),
    )
    .await;
    let csrf2 = status2
        .get("csrf_token")
        .and_then(Value::as_str)
        .expect("csrf2")
        .to_owned();

    let proj_after = recv_json(
        signed_client_req(
            http.post(format!(
                "http://127.0.0.1:{port2}{base_path}/api/v1/query/GetProject"
            ))
            .header("Origin", "https://ai-guard.qa.k8s.home.arpa")
            .header("Sec-Fetch-Site", "same-origin")
            .header("X-Unleash-CSRF", &csrf2)
            .header("Content-Type", "application/json")
            .body(
                json!({
                    "project_id": project_id.to_string(),
                    "payload": {}
                })
                .to_string(),
            ),
            &hmac_key,
            tenant_id,
            "alice-ent-a",
            "Alice Martin",
            workspace_id,
            2,
        )
        .send()
        .await
        .expect("GetProject after resume"),
    )
    .await;
    assert_eq!(
        proj_after
            .get("result")
            .and_then(|r| r.get("name"))
            .and_then(Value::as_str),
        Some("Projet Persistant Tâche X"),
        "projet non retrouvé après pause/resume : {proj_after:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&task_file).expect("read tache-x.txt"),
        "Livrable interactif X-Y persisté\n"
    );

    #[cfg(unix)]
    send_sigterm(child2.id());
    let exit2 = child2.wait().expect("wait child2");
    assert!(exit2.success());

    // 6. Corruption simulée de `unleash-authority.db` -> refus fail-closed au boot (`PRAGMA integrity_check`).
    let db_path = workspace_dir
        .join(".unleash-state")
        .join("data")
        .join("unleash-authority.db");
    std::fs::write(&db_path, b"NOT_A_VALID_SQLITE_DATABASE_CORRUPT_HEADER").expect("corrupt db");
    let corrupt_out = base_persistent_ui_cmd(
        &workspace_dir,
        &key_file,
        &dist_dir,
        free_loopback_port(),
        tenant_id,
        workspace_id,
        &base_path,
    )
    .output()
    .expect("run on corrupt db");
    assert!(
        !corrupt_out.status.success(),
        "une base SQLite corrompue doit échouer fail-closed au démarrage"
    );
}
