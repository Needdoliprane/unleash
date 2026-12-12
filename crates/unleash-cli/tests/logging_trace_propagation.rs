// SPDX-License-Identifier: Apache-2.0
//! Test E2E réel Mandat 45 (`g0037-ovpt-json-logging-trace`) :
//! - Format NDJSON canonique OVPT (`timestamp`, `level`, `service`, `message`) à 100 % sur `stdout`
//!   des vrais binaires `unleashd` et `unleash web serve` (`UNLEASH_LOG_FORMAT=json`) ;
//! - Propagation bout-en-bout `X-Request-ID` + W3C `traceparent` depuis la requête HTTP entrante
//!   jusqu'au daemon `unleashd` sur le socket Unix (`trace_context_v1`), avec lien parent/enfant
//!   `unleashd.parent_span_id == unleash_web.span_id` ;
//! - Rédaction Zero-Secret (`INV-052`) + suppression stricte des query strings sur `http_path` ;
//! - Réduction du bruit des sondes `kube-probe/*` sur `GET /api/v1/healthz` (filtrées à `debug`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]

use std::fs::File;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use unleash_testkit::local_test_dir;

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

fn send_sigterm(child: &Child) {
    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    assert!(
        status.is_ok_and(|s| s.success()),
        "échec envoi SIGTERM au pid {}",
        child.id()
    );
}

fn wait_exit(child: &mut Child, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            assert!(
                status.success(),
                "{label} s'est arrêté avec un statut d'erreur : {status}"
            );
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("{label} ne s'est pas arrêté sous 10 s après SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn parse_and_validate_ndjson(
    raw: &str,
    expected_service: &str,
    secret_canaries: &[&str],
) -> Vec<Value> {
    let mut parsed = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        assert!(
            !line.contains('\x1b'),
            "{expected_service} ligne {idx} contient des séquences ANSI : {line}"
        );
        for secret in secret_canaries {
            assert!(
                !line.contains(secret),
                "{expected_service} ligne {idx} fuit le secret canari '{secret}' : {line}"
            );
        }
        let val: Value = serde_json::from_str(line).unwrap_or_else(|err| {
            panic!("{expected_service} ligne {idx} n'est pas du NDJSON valide ({err}) : {line}")
        });
        let obj = val
            .as_object()
            .unwrap_or_else(|| panic!("{expected_service} ligne {idx} n'est pas un objet JSON"));
        let ts = obj
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{expected_service} ligne {idx} sans timestamp : {line}"));
        assert!(
            ts.ends_with('Z') && ts.contains('T'),
            "{expected_service} ligne {idx} timestamp non RFC 3339 UTC : {ts}"
        );
        let level = obj
            .get("level")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{expected_service} ligne {idx} sans level : {line}"));
        assert!(
            matches!(level, "debug" | "info" | "warn" | "error"),
            "{expected_service} ligne {idx} level invalide : {level}"
        );
        assert_eq!(
            obj.get("service").and_then(Value::as_str),
            Some(expected_service),
            "{expected_service} ligne {idx} service inattendu : {line}"
        );
        let message = obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{expected_service} ligne {idx} sans message : {line}"));
        assert!(
            !message.trim().is_empty(),
            "{expected_service} ligne {idx} message vide : {line}"
        );
        parsed.push(val);
    }
    assert!(
        !parsed.is_empty(),
        "{expected_service} n'a émis aucune ligne NDJSON sur stdout"
    );
    parsed
}

fn make_dist_dir(root: &Path) -> PathBuf {
    let dist = root.join("dist");
    std::fs::create_dir_all(&dist).expect("mkdir dist");
    std::fs::write(dist.join("index.html"), "<!doctype html><html></html>").expect("index.html");
    dist
}

#[tokio::test]
async fn t_m45_e2e_ndjson_and_trace_propagation_across_web_and_daemon() {
    let sandbox = local_test_dir("m45-e2e-logging-trace").expect("sandbox");
    let data_root = sandbox.path().join("data");
    let rdv_dir = sandbox.path().join("rdv");
    let dist_dir = make_dist_dir(sandbox.path());
    std::fs::create_dir_all(&data_root).expect("mkdir data");
    unleash_platform::ensure_private_rendezvous_dir(&rdv_dir).expect("rdv 0700");

    let daemon_stdout_path = sandbox.path().join("unleashd.stdout.log");
    let daemon_stderr_path = sandbox.path().join("unleashd.stderr.log");
    let web_stdout_path = sandbox.path().join("unleash-web.stdout.log");
    let web_stderr_path = sandbox.path().join("unleash-web.stderr.log");

    let mut daemon_child = Command::new(unleashd_bin())
        .args([
            "--data-root",
            data_root.to_str().expect("data_root utf8"),
            "--rendezvous-dir",
            rdv_dir.to_str().expect("rdv utf8"),
            "--foreground",
        ])
        .env("UNLEASH_LOG_FORMAT", "json")
        .env("UNLEASH_LOG_SERVICE", "unleashd")
        .env("UNLEASH_LIVE_TESTS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            File::create(&daemon_stdout_path).expect("daemon stdout"),
        ))
        .stderr(Stdio::from(
            File::create(&daemon_stderr_path).expect("daemon stderr"),
        ))
        .spawn()
        .expect("spawn unleashd");

    let socket_path = rdv_dir.join("daemon.sock");
    let sock_deadline = Instant::now() + Duration::from_secs(10);
    while !socket_path.exists() {
        assert!(
            Instant::now() < sock_deadline,
            "daemon.sock non créé sous 10 s"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let port = free_loopback_port();
    let listen = format!("127.0.0.1:{port}");
    let mut web_child = Command::new(unleash_bin())
        .args([
            "--socket",
            socket_path.to_str().expect("socket utf8"),
            "web",
            "serve",
            "--listen",
            &listen,
            "--auth-mode",
            "none",
            "--dist-dir",
            dist_dir.to_str().expect("dist utf8"),
        ])
        .env("UNLEASH_LOG_FORMAT", "json")
        .env("UNLEASH_LOG_SERVICE", "unleash-web")
        .env("UNLEASH_LIVE_TESTS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            File::create(&web_stdout_path).expect("web stdout"),
        ))
        .stderr(Stdio::from(
            File::create(&web_stderr_path).expect("web stderr"),
        ))
        .spawn()
        .expect("spawn unleash web serve");

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("reqwest client");

    // Attente de disponibilité via sonde kube-probe (doit passer en 200 sans polluer les logs `info`).
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    let probe_resp = loop {
        match http
            .get(format!("http://{listen}/api/v1/healthz"))
            .header(reqwest::header::USER_AGENT, "kube-probe/1.31")
            .send()
            .await
        {
            Ok(resp) if resp.status().as_u16() == 200 => break resp,
            _ => {
                assert!(
                    Instant::now() < ready_deadline,
                    "unleash-web non prêt sur {listen} sous 10 s"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    let probe_req_id = probe_resp
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .expect("kube-probe response must include generated X-Request-ID")
        .to_owned();
    assert!(
        probe_resp.headers().get("traceparent").is_some(),
        "kube-probe response must include generated traceparent"
    );

    // Requête tracée bout-en-bout avec en-têtes sensibles & query string secrète.
    let trace_req_id = "req-m45-e2e-trace-001";
    let trace_id = "4bf92f3577b34da6a3ce929d0e0e4736";
    let upstream_parent_span = "00f067aa0ba902b7";
    let incoming_traceparent = format!("00-{trace_id}-{upstream_parent_span}-01");
    let secret_canaries = [
        "secretquerytok999",
        "oauthsecretcode123",
        "sk-super-secret-canary-42",
        "super-secret-cookie-canary-99",
    ];

    let resp = http
        .get(format!(
            "http://{listen}/api/v1/healthz?token={}&code={}",
            secret_canaries[0], secret_canaries[1]
        ))
        .header("x-request-id", trace_req_id)
        .header("traceparent", &incoming_traceparent)
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", secret_canaries[2]),
        )
        .header(
            reqwest::header::COOKIE,
            format!("__Host-unleash_session={}", secret_canaries[3]),
        )
        .send()
        .await
        .expect("GET /api/v1/healthz traced");
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(
        resp.headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok()),
        Some(trace_req_id),
        "X-Request-ID doit être renvoyé à l'identique"
    );
    let resp_traceparent = resp
        .headers()
        .get("traceparent")
        .and_then(|v| v.to_str().ok())
        .expect("traceparent réponse attendu")
        .to_owned();
    let tp_parts: Vec<&str> = resp_traceparent.split('-').collect();
    assert_eq!(
        tp_parts.len(),
        4,
        "traceparent invalide : {resp_traceparent}"
    );
    assert_eq!(tp_parts[0], "00");
    assert_eq!(tp_parts[1], trace_id);
    let web_span_id = tp_parts[2].to_owned();
    assert_eq!(web_span_id.len(), 16);
    assert_ne!(web_span_id, upstream_parent_span);
    assert_eq!(tp_parts[3], "01");

    // Arrêt propre des deux processus pour flusher leurs sorties stdout/stderr.
    send_sigterm(&web_child);
    wait_exit(&mut web_child, "unleash-web");
    send_sigterm(&daemon_child);
    wait_exit(&mut daemon_child, "unleashd");

    let web_stdout = std::fs::read_to_string(&web_stdout_path).expect("read web stdout");
    let web_stderr = std::fs::read_to_string(&web_stderr_path).expect("read web stderr");
    let daemon_stdout = std::fs::read_to_string(&daemon_stdout_path).expect("read daemon stdout");
    let daemon_stderr = std::fs::read_to_string(&daemon_stderr_path).expect("read daemon stderr");

    assert!(
        web_stderr.trim().is_empty(),
        "unleash-web ne doit pas écrire de texte brut sur stderr en mode JSON : {web_stderr}"
    );
    assert!(
        daemon_stderr.trim().is_empty(),
        "unleashd ne doit pas écrire de texte brut sur stderr en mode JSON : {daemon_stderr}"
    );

    let web_logs = parse_and_validate_ndjson(&web_stdout, "unleash-web", &secret_canaries);
    let daemon_logs = parse_and_validate_ndjson(&daemon_stdout, "unleashd", &secret_canaries);

    // 1. La sonde kube-probe 200 OK sans X-Request-ID entrant ne doit pas polluer les logs `info`.
    assert!(
        !web_logs
            .iter()
            .any(|row| row.get("request_id").and_then(Value::as_str) == Some(probe_req_id.as_str())),
        "sonde kube-probe 200 OK ne doit pas être journalisée à info"
    );

    // 2. Log HTTP de `unleash-web` corrélé, query string strippée, span parent amont conservé.
    let web_entry = web_logs
        .iter()
        .find(|row| {
            row.get("request_id").and_then(Value::as_str) == Some(trace_req_id)
                && row.get("message").and_then(Value::as_str) == Some("http.request.completed")
        })
        .unwrap_or_else(|| {
            panic!("entrée http.request.completed introuvable dans unleash-web : {web_stdout}")
        });
    assert_eq!(
        web_entry.get("trace_id").and_then(Value::as_str),
        Some(trace_id)
    );
    assert_eq!(
        web_entry.get("span_id").and_then(Value::as_str),
        Some(web_span_id.as_str())
    );
    assert_eq!(
        web_entry.get("parent_span_id").and_then(Value::as_str),
        Some(upstream_parent_span)
    );
    assert_eq!(
        web_entry.get("http_method").and_then(Value::as_str),
        Some("GET")
    );
    assert_eq!(
        web_entry.get("http_path").and_then(Value::as_str),
        Some("/api/v1/healthz"),
        "http_path ne doit jamais contenir de query string"
    );
    assert_eq!(
        web_entry.get("http_status").and_then(Value::as_u64),
        Some(200)
    );
    assert!(
        web_entry
            .get("duration_ms")
            .and_then(Value::as_u64)
            .is_some()
    );

    // 3. Log IPC de `unleashd` corrélé sur le même `request_id` + `trace_id` avec `parent_span_id == web_span_id`.
    let daemon_entry = daemon_logs
        .iter()
        .find(|row| {
            row.get("request_id").and_then(Value::as_str) == Some(trace_req_id)
                && row.get("message").and_then(Value::as_str) == Some("ipc.query.completed")
        })
        .unwrap_or_else(|| {
            panic!(
                "entrée ipc.query.completed corrélée introuvable dans unleashd : {daemon_stdout}"
            )
        });
    assert_eq!(
        daemon_entry.get("trace_id").and_then(Value::as_str),
        Some(trace_id)
    );
    assert_eq!(
        daemon_entry.get("parent_span_id").and_then(Value::as_str),
        Some(web_span_id.as_str()),
        "le span unleashd doit pointer vers le span_id d'unleash-web"
    );
    let daemon_span_id = daemon_entry
        .get("span_id")
        .and_then(Value::as_str)
        .expect("daemon span_id");
    assert_eq!(daemon_span_id.len(), 16);
    assert_ne!(daemon_span_id, web_span_id);
    assert_eq!(
        daemon_entry.get("operation").and_then(Value::as_str),
        Some("GetDaemonStatus")
    );
    assert!(
        daemon_entry
            .get("duration_ms")
            .and_then(Value::as_u64)
            .is_some()
    );
}
