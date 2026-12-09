// SPDX-License-Identifier: Apache-2.0
//! Régression `F-FUNC-04b` : `unleashd` initialise le subscriber `tracing` sur `stderr` uniquement,
//! préserve `--ready-json` sur `stdout` et ne divulgue aucun secret (`INV-052`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

use serde_json::{Map, Value};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_domain::{CommandId, RequestId, Revision};
use unleash_protocol::{ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope};
use unleash_testkit::{OwnedChild, local_test_dir};

#[tokio::test]
async fn t_f_func_04b_unleashd_emits_clean_zero_secret_logs_on_stderr_only() {
    let rdv = local_test_dir("f04b-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("f04b-data").unwrap();

    let canary_openai = "sk-canary-f04b-never-log-openai-9999";
    let canary_gemini = "AIzaCanaryF04bNeverLogGemini8888";
    let canary_oidc = "oidc-client-secret-f04b-canary-7777";

    let mut child = OwnedChild::new(
        Command::new(env!("CARGO_BIN_EXE_unleashd"))
            .arg("--data-root")
            .arg(data.path())
            .arg("--rendezvous-dir")
            .arg(rdv.path())
            .arg("--foreground")
            .arg("--ready-json")
            .env_remove("RUST_LOG")
            .env("OPENAI_API_KEY", canary_openai)
            .env("GEMINI_API_KEY", canary_gemini)
            .env("UNLEASH_OIDC_CLIENT_SECRET", canary_oidc)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("démarrage unleashd"),
    );

    let stdout_pipe = child.stdout.take().expect("stdout pipe");
    let stderr_pipe = child.stderr.take().expect("stderr pipe");
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let mut reader = BufReader::new(stderr_pipe);
        let _ = reader.read_to_string(&mut buf);
        buf
    });

    let mut stdout_reader = BufReader::new(stdout_pipe);
    let mut ready_line = String::new();
    let n = stdout_reader
        .read_line(&mut ready_line)
        .expect("lecture --ready-json");
    assert!(n > 0, "ligne --ready-json attendue sur stdout");
    let ready: Value = serde_json::from_str(ready_line.trim())
        .expect("stdout doit contenir uniquement du JSON pur");
    assert_eq!(ready.get("status").and_then(Value::as_str), Some("ready"));

    let socket_path = rdv.path().join("daemon.sock");
    let mut client =
        UnleashClient::connect(ClientConfig::new(socket_path, ClientKind::Cli, "f04b-test"))
            .await
            .expect("connexion client IPC");
    let auth = client.hello().authority_generation;
    let status_resp = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x000f_04b1),
            project_id: None,
            query_type: "GetDaemonStatus".to_owned(),
            payload: Map::new(),
        })
        .await
        .expect("requête GetDaemonStatus");
    let daemon_rev = status_resp
        .result
        .get("revision")
        .and_then(Value::as_u64)
        .expect("revision daemon présente");
    let mut stop_payload = Map::new();
    stop_payload.insert(
        "reason".to_owned(),
        Value::String("f04b_test_shutdown".to_owned()),
    );
    let _ = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x000f_04b2),
            command_id: CommandId::from_u128(0x000f_04b2),
            authority_generation: auth,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth.as_uuid(),
            expected_revision: Revision::new(daemon_rev),
            command_type: "StopDaemon".to_owned(),
            payload: stop_payload,
        })
        .await
        .expect("StopDaemon accepté");
    drop(client);

    let status = child.wait().expect("attente arrêt unleashd");
    assert!(status.success(), "arrêt propre attendu : {status}");

    let mut remaining_stdout = String::new();
    let _ = stdout_reader.read_to_string(&mut remaining_stdout);
    assert!(
        remaining_stdout.trim().is_empty(),
        "aucun log ne doit polluer stdout : `{remaining_stdout}`"
    );

    let stderr_text = stderr_reader.join().expect("lecture stderr");
    assert!(
        stderr_text.contains("INFO ") && stderr_text.contains("Démarrage du daemon OVPT Unleash"),
        "log INFO de démarrage attendu sur stderr : `{stderr_text}`"
    );
    assert!(
        stderr_text.contains("Daemon OVPT Unleash prêt"),
        "log INFO prêt attendu sur stderr : `{stderr_text}`"
    );
    assert!(
        stderr_text.contains("Daemon OVPT Unleash arrêté proprement"),
        "log INFO d'arrêt attendu sur stderr : `{stderr_text}`"
    );

    for forbidden in [canary_openai, canary_gemini, canary_oidc] {
        assert!(
            !stderr_text.contains(forbidden) && !ready_line.contains(forbidden),
            "fuite de secret interdite (`INV-052`) : `{forbidden}`"
        );
    }
}
