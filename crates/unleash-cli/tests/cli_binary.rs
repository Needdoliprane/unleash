// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration du binaire `unleash` (`--help`, sous-commande `tui` sans TTY).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "op_harness.rs"]
mod op_harness;

use std::process::{Command, Stdio};

use op_harness::{TestDaemon, run_unleash, run_unleash_timeout, single_document, v4};
use serde_json::{Value, json};

#[test]
fn t_v2_cli_conversation_show_reads_cursor_page() {
    let daemon = TestDaemon::start();
    let conversation_id = v4(0x102).to_string();
    let summary = json!({
        "conversation_id": conversation_id,
        "subject_kind": "global",
        "subject_id": conversation_id,
        "title": "Conversation paginée",
        "participants": [],
        "state": "open",
        "revision": 42,
        "created_at_ms": 1,
        "updated_at_ms": 42,
    });
    daemon.set_query_result(
        "GetConversation",
        json!({ "conversation": summary, "messages": [], "next_cursor": "page-suivante" }),
    );
    let show = [
        "conversation",
        "show",
        &conversation_id,
        "--page-size",
        "40",
    ];
    let first = run_unleash(daemon.socket_path(), &show);
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    let first = single_document(&first.stdout);
    let next = first
        .pointer("/result/next_cursor")
        .and_then(Value::as_str)
        .unwrap();
    daemon.set_query_result(
        "GetConversation",
        json!({
            "conversation": summary,
            "messages": [{
                "message_id": v4(0x103),
                "conversation_id": conversation_id,
                "author": "assistant",
                "audience": "project",
                "body": "Réponse récente du fil",
                "attachments": [],
                "visible_to_n2": false,
                "needs_processing": false,
                "created_at_ms": 42,
            }],
        }),
    );
    let later_args: Vec<_> = show.into_iter().chain(["--cursor", next]).collect();
    let later = run_unleash(daemon.socket_path(), &later_args);
    assert_eq!(later.code, Some(0), "{}", later.stderr);
    let later = single_document(&later.stdout);
    assert_eq!(
        later.pointer("/result/messages/0/body"),
        Some(&json!("Réponse récente du fil"))
    );
    assert!(later.get("watermark").is_some_and(Value::is_object));
    let queries = daemon.queries();
    let [first_query, second_query] = queries.as_slice() else {
        panic!("Deux requêtes de page attendues");
    };
    assert!(!first_query.payload.contains_key("opaque_cursor"));
    assert_eq!(
        second_query.payload.get("opaque_cursor"),
        Some(&json!("page-suivante"))
    );
    assert_eq!(second_query.payload.get("page_size"), Some(&json!(40)));
    assert!(daemon.commands().is_empty());
}

#[test]
fn t_v2_cli_conversation_binary_distinguishes_deadlines() {
    let daemon = TestDaemon::start();
    let help = run_unleash(daemon.socket_path(), &["conversation", "send", "--help"]);
    assert_eq!(help.code, Some(0), "{}", help.stderr);
    assert!(help.stdout.contains("--timeout-ms"));
    assert!(help.stdout.contains("--assistant-timeout-ms"));

    let conversation_id = v4(0x102).to_string();
    let profile_id = v4(0x103).to_string();
    let base = [
        "conversation",
        "send",
        "--conversation-id",
        &conversation_id,
        "--expected-revision",
        "0",
        "--body",
        "Question",
        "--profile-id",
        &profile_id,
        "--profile-version",
        "2",
    ];
    let valid: Vec<_> = base
        .into_iter()
        .chain([
            "--max-output-tokens",
            "4096",
            "--assistant-timeout-ms",
            "60000",
        ])
        .collect();
    let accepted = run_unleash_timeout(daemon.socket_path(), 80_000, &valid);
    assert_eq!(accepted.code, Some(0), "{}", accepted.stderr);
    let commands = daemon.commands();
    let [sent] = commands.as_slice() else {
        panic!("Une commande d’envoi attendue");
    };
    assert_eq!(sent.command_type, "SendHumanMessage");
    let request = sent.payload.get("assistant_request").unwrap();
    assert_eq!(request.get("max_output_tokens"), Some(&json!(4096)));
    assert_eq!(request.get("timeout_ms"), Some(&json!(60_000)));

    for (flag, value) in [
        ("--max-output-tokens", "4097"),
        ("--assistant-timeout-ms", "60001"),
    ] {
        let invalid: Vec<_> = base.into_iter().chain([flag, value]).collect();
        let refused = run_unleash_timeout(daemon.socket_path(), 80_000, &invalid);
        assert_eq!(refused.code, Some(2), "{}", refused.stderr);
        assert!(
            refused.stderr.contains("invalid value"),
            "{}",
            refused.stderr
        );
    }
    assert_eq!(daemon.commands().len(), 1);
}

#[test]
fn cli_binary_exposes_explicit_binary_terminal_input() {
    let output = Command::new(env!("CARGO_BIN_EXE_unleash"))
        .args(["process", "input", "--help"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "process input must exist: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8(output.stdout).unwrap();
    for flag in [
        "--project-id",
        "--terminal-id",
        "--process-run-uuid",
        "--lease-id",
        "--fence",
        "--input-seq",
        "--control-revision",
        "--file",
        "--command-id",
        "--authority-generation",
    ] {
        assert!(
            help.contains(flag),
            "explicit input identity and byte source: missing {flag}"
        );
    }
}

#[test]
fn cli_binary_exposes_terminal_release() {
    let output = Command::new(env!("CARGO_BIN_EXE_unleash"))
        .args(["process", "release", "--help"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "process release must exist: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8(output.stdout).unwrap();
    for flag in [
        "--project-id",
        "--terminal-id",
        "--process-run-uuid",
        "--lease-id",
        "--fence",
        "--control-revision",
        "--command-id",
        "--authority-generation",
    ] {
        assert!(help.contains(flag), "missing release option {flag}");
    }
}

#[test]
fn cli_binary_exposes_provider_presets_json_and_human_table() {
    let bin = env!("CARGO_BIN_EXE_unleash");

    let json_out = Command::new(bin)
        .args(["--json", "provider", "presets"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        json_out.status.success(),
        "provider presets --json failed: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let doc: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(doc.get("count"), Some(&json!(20)));
    assert_eq!(doc.get("allows_custom_model_id"), Some(&json!(true)));
    let presets = doc.get("presets").and_then(Value::as_array).unwrap();
    assert_eq!(presets.len(), 20);
    assert!(
        presets
            .iter()
            .any(|p| p.get("provider_kind") == Some(&json!("google_gemini"))
                && p.get("default_dialect") == Some(&json!("google_gemini_native")))
    );
    assert!(
        presets
            .iter()
            .any(|p| p.get("provider_kind") == Some(&json!("mlx"))
                && p.get("default_placement") == Some(&json!("local_loopback")))
    );
    assert!(
        presets
            .iter()
            .any(|p| p.get("provider_kind") == Some(&json!("vllm"))
                && p.get("default_placement") == Some(&json!("self_hosted_private")))
    );

    let table_out = Command::new(bin)
        .args(["provider", "presets"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        table_out.status.success(),
        "provider presets table failed: {}",
        String::from_utf8_lossy(&table_out.stderr)
    );
    let table = String::from_utf8(table_out.stdout).unwrap();
    for expected in [
        "google_gemini",
        "google_vertex",
        "mlx",
        "vllm",
        "sglang",
        "local_loopback",
        "self_hosted_private",
        "external_cloud",
    ] {
        assert!(table.contains(expected), "missing {expected} in:\n{table}");
    }
}

#[test]
fn cli_binary_exposes_provider_show() {
    let output = Command::new(env!("CARGO_BIN_EXE_unleash"))
        .args(["provider", "show", "--help"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "provider show help: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8(output.stdout).unwrap();
    for flag in ["--profile-id", "--profile-version", "--project-id"] {
        assert!(help.contains(flag), "missing provider option {flag}");
    }
}

// T-F012-018 / REQ-MODEL-018 — aide de l'inspection des profils.
#[test]
fn cli_binary_exposes_provider_list() {
    let output = Command::new(env!("CARGO_BIN_EXE_unleash"))
        .args(["provider", "list", "--help"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "provider list help: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8(output.stdout).unwrap();
    for flag in ["--project-id", "--after-profile-id", "--limit"] {
        assert!(help.contains(flag), "missing provider list option {flag}");
    }
}

#[test]
fn cli_binary_exposes_provider_set() {
    let output = Command::new(env!("CARGO_BIN_EXE_unleash"))
        .args(["provider", "set", "--help"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "provider set help: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8(output.stdout).unwrap();
    for flag in [
        "--profile-id",
        "--project-id",
        "--file",
        "--expected-revision",
        "--command-id",
        "--authority-generation",
    ] {
        assert!(help.contains(flag), "missing provider set option {flag}");
    }
}

// T-F012-018 / REQ-MODEL-018 — aide du contrôle de configuration.
#[test]
fn cli_binary_exposes_provider_validate() {
    let output = Command::new(env!("CARGO_BIN_EXE_unleash"))
        .args(["provider", "validate", "--help"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "provider validate help: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8(output.stdout).unwrap();
    for flag in [
        "--profile-id",
        "--profile-version",
        "--project-id",
        "--probe-id",
        "--configuration-receipt-id",
        "--command-id",
        "--authority-generation",
    ] {
        assert!(
            help.contains(flag),
            "missing provider validate option {flag}"
        );
    }
}

#[test]
fn cli_binary_help_lists_tui_and_non_tty_tui_refuses_raw_mode() {
    let bin = env!("CARGO_BIN_EXE_unleash");

    let help = Command::new(bin)
        .arg("--help")
        .stdin(Stdio::null())
        .output()
        .expect("exécution `unleash --help`");
    assert!(
        help.status.success(),
        "`unleash --help` doit réussir : stderr={}",
        String::from_utf8_lossy(&help.stderr)
    );
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_stdout.contains("tui"),
        "`unleash --help` doit lister la sous-commande `tui`"
    );

    let tui = Command::new(bin)
        .args(["--socket", "/tmp/nonexistent-unleash.sock", "--json", "tui"])
        .stdin(Stdio::null())
        .output()
        .expect("exécution `unleash tui`");
    assert_eq!(
        tui.status.code(),
        Some(2),
        "`unleash tui` hors TTY doit sortir avec le code 2 (F015)"
    );
    let err_json: Value =
        serde_json::from_slice(&tui.stderr).expect("sortie JSON structurée attendue sur stderr");
    assert!(err_json.get("code").is_none());
    assert!(err_json.get("reason_code").is_none());
    assert!(err_json.get("retry_class").is_none());
    let err_msg = err_json
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        err_msg.contains("Terminal interactif requis"),
        "Message d'erreur inattendu : {err_msg}"
    );
}

#[test]
fn cli_binary_returns_exit_5_when_daemon_socket_is_absent() {
    let dir = unleash_testkit::local_test_dir("cli-missing-sock").unwrap();
    let missing_socket = dir.path().join("daemon.sock");
    let output = Command::new(env!("CARGO_BIN_EXE_unleash"))
        .arg("--socket")
        .arg(&missing_socket)
        .args(["--json", "status"])
        .stdin(Stdio::null())
        .output()
        .expect("exécution `unleash status` sans daemon");
    assert_eq!(
        output.status.code(),
        Some(5),
        "daemon absent doit sortir avec le code 5 (F015) : stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    let err_json: Value =
        serde_json::from_slice(&output.stderr).expect("diagnostic JSON attendu sur stderr");
    assert!(err_json.get("error").and_then(Value::as_str).is_some());
}

#[test]
fn cli_binary_exposes_worker_bootstrap_and_rejects_missing_or_claude_config() {
    let bin = env!("CARGO_BIN_EXE_unleash");

    let help = Command::new(bin)
        .args(["worker", "bootstrap", "--help"])
        .stdin(Stdio::null())
        .output()
        .expect("exécution `unleash worker bootstrap --help`");
    assert!(
        help.status.success(),
        "worker bootstrap --help doit réussir : stderr={}",
        String::from_utf8_lossy(&help.stderr)
    );
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(help_stdout.contains("--aifm-config"));

    let missing_flag = Command::new(bin)
        .args(["worker", "bootstrap"])
        .stdin(Stdio::null())
        .output()
        .expect("exécution `unleash worker bootstrap` sans flag");
    assert!(!missing_flag.status.success());

    let claude_path = Command::new(bin)
        .args([
            "--json",
            "worker",
            "bootstrap",
            "--aifm-config",
            "/tmp/test/.claude/aifm.json",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("exécution `unleash worker bootstrap` sous .claude/");
    assert_eq!(claude_path.status.code(), Some(2));
    let err_json: Value =
        serde_json::from_slice(&claude_path.stderr).expect("diagnostic JSON attendu");
    assert!(
        err_json
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains(".claude"))
    );

    let claim_help = Command::new(bin)
        .args(["worker", "claim-start", "--help"])
        .stdin(Stdio::null())
        .output()
        .expect("exécution `unleash worker claim-start --help`");
    assert!(claim_help.status.success());
    assert!(String::from_utf8_lossy(&claim_help.stdout).contains("--aifm-config"));
    assert!(String::from_utf8_lossy(&claim_help.stdout).contains("--run-observe-timeout-ms"));

    let run_help = Command::new(bin)
        .args(["worker", "run", "--help"])
        .stdin(Stdio::null())
        .output()
        .expect("exécution `unleash worker run --help`");
    assert!(run_help.status.success());
    let run_help_str = String::from_utf8_lossy(&run_help.stdout);
    for flag in [
        "--aifm-config",
        "--review-journal",
        "--review-report-file",
        "--artifact-file",
        "--artifact-content-type",
        "--artifact-step-id",
        "--step-action-file",
        "--checkpoint-journal",
        "--examined-commit",
        "--resume-review",
        "--requires-external-llm",
        "--run-observe-timeout-ms",
    ] {
        assert!(
            run_help_str.contains(flag),
            "missing worker run flag {flag}"
        );
    }

    let missing_report = Command::new(bin)
        .args(["worker", "run", "--aifm-config", "/tmp/nonexistent.json"])
        .stdin(Stdio::null())
        .output()
        .expect("`unleash worker run` exige --review-report-file ou --resume-review");
    assert!(!missing_report.status.success());

    let claude_report = Command::new(bin)
        .args([
            "--json",
            "worker",
            "claim-start",
            "--aifm-config",
            "/tmp/test/.claude/aifm.json",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("`unleash worker claim-start` doit rejeter .claude/");
    assert_eq!(claude_report.status.code(), Some(2));
}

#[test]
fn cli_binary_validates_run_observe_timeout_ms_bounds() {
    let bin = env!("CARGO_BIN_EXE_unleash");
    for invalid in ["0", "600001"] {
        let bad_timeout = Command::new(bin)
            .args([
                "--json",
                "worker",
                "claim-start",
                "--aifm-config",
                "/tmp/nonexistent.json",
                "--run-observe-timeout-ms",
                invalid,
            ])
            .stdin(Stdio::null())
            .output()
            .expect("`--run-observe-timeout-ms` hors plage doit échouer en CliExit::Usage");
        assert_eq!(
            bad_timeout.status.code(),
            Some(2),
            "timeout invalid={invalid} stderr={}",
            String::from_utf8_lossy(&bad_timeout.stderr)
        );
    }
}

fn assert_worker_subcmd_help_flags(
    bin: &str,
    subcmd: &str,
    required_flags: &[&str],
    forbidden_substring: Option<&str>,
) {
    let help = Command::new(bin)
        .args(["worker", subcmd, "--help"])
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("exécution `unleash worker {subcmd} --help`: {e}"));
    assert!(help.status.success());
    let help_str = String::from_utf8_lossy(&help.stdout);
    for flag in required_flags {
        assert!(
            help_str.contains(flag),
            "missing worker {subcmd} flag {flag}"
        );
    }
    if let Some(forbidden) = forbidden_substring {
        assert!(
            !help_str.contains(forbidden),
            "l'option `{forbidden}` ne doit pas figurer dans `unleash worker {subcmd} --help`"
        );
    }
}

fn spawn_worker_pair_with_stdin(
    bin: &str,
    extra_args: &[&str],
    endpoint: &str,
    state_dir: &std::path::Path,
    stdin_bytes: &[u8],
) -> std::process::Output {
    use std::io::Write as _;

    let mut child = Command::new(bin)
        .args(["--json", "worker", "pair"])
        .args(extra_args)
        .args(["--endpoint", endpoint, "--state-dir"])
        .arg(state_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `unleash worker pair`");
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(stdin_bytes)
            .expect("write pairing token on stdin");
    }
    child
        .wait_with_output()
        .expect("wait `unleash worker pair`")
}

#[test]
fn cli_binary_exposes_worker_v2_resume_and_pair_and_rejects_bad_targets() {
    let bin = env!("CARGO_BIN_EXE_unleash");

    assert_worker_subcmd_help_flags(
        bin,
        "resume",
        &[
            "--aifm-config",
            "--tool-proxy-endpoint",
            "--resume-journal",
            "--checkpoint-journal",
        ],
        None,
    );
    assert_worker_subcmd_help_flags(
        bin,
        "pair",
        &[
            "--hector-intent-file",
            "--hector-intent-stdin",
            "--endpoint",
            "--state-dir",
            "--ca-pem",
        ],
        Some("--hector-intent "),
    );

    let pair_claude = Command::new(bin)
        .args([
            "--json",
            "worker",
            "pair",
            "--hector-intent-stdin",
            "--endpoint",
            "https://127.0.0.1:8443",
            "--state-dir",
            "/tmp/test/.claude/pair",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("`unleash worker pair` doit rejeter .claude/");
    assert_eq!(pair_claude.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&pair_claude.stderr).contains("pair-tok-test"));

    let pair_http = spawn_worker_pair_with_stdin(
        bin,
        &["--hector-intent-stdin"],
        "http://127.0.0.1:8080",
        std::path::Path::new("/tmp/pair-http-test"),
        b"pair-tok-http\n",
    );
    assert_eq!(pair_http.status.code(), Some(2));

    let pair_with_socket = Command::new(bin)
        .args([
            "--socket",
            "/tmp/unused.sock",
            "worker",
            "pair",
            "--hector-intent-stdin",
            "--endpoint",
            "https://127.0.0.1:8443",
            "--state-dir",
            "/tmp/pair-sock-test",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("`unleash worker pair` doit rejeter --socket");
    assert_eq!(pair_with_socket.status.code(), Some(2));
}

#[test]
fn t_aud_unl_012_worker_pair_rejects_hector_intent_argv_and_broad_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let bin = env!("CARGO_BIN_EXE_unleash");
    let dir = unleash_testkit::local_test_dir("aud-unl-012-pair").unwrap();
    let rejected_argv = Command::new(bin)
        .args([
            "worker",
            "pair",
            "--hector-intent",
            "secret-tok-leaked-in-ps",
            "--endpoint",
            "https://127.0.0.1:8443",
            "--state-dir",
            "/tmp/pair-argv-rejected",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("exécution `unleash worker pair --hector-intent`");
    assert!(
        !rejected_argv.status.success(),
        "--hector-intent en argv doit être rejeté par clap"
    );
    let stderr = String::from_utf8_lossy(&rejected_argv.stderr);
    assert!(
        stderr.contains("unexpected argument") || stderr.contains("--hector-intent"),
        "clap doit rejeter explicitement --hector-intent: {stderr}"
    );

    let intent_path = dir.path().join("intent.txt");
    std::fs::write(&intent_path, b"pair-intent-canary-012\n").unwrap();
    for bad_mode in [0o644, 0o640] {
        std::fs::set_permissions(&intent_path, std::fs::Permissions::from_mode(bad_mode)).unwrap();
        let bad_perm_out = Command::new(bin)
            .args(["--json", "worker", "pair", "--hector-intent-file"])
            .arg(&intent_path)
            .args(["--endpoint", "https://127.0.0.1:8443", "--state-dir"])
            .arg(dir.path().join("state-bad"))
            .stdin(Stdio::null())
            .output()
            .expect("exécution `--hector-intent-file` permissions larges");
        assert_eq!(bad_perm_out.status.code(), Some(2));
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&bad_perm_out.stdout),
            String::from_utf8_lossy(&bad_perm_out.stderr)
        );
        assert!(
            combined.contains("permissions"),
            "motif attendu: {combined}"
        );
        assert!(!combined.contains("pair-intent-canary-012"));
    }

    let unused_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let endpoint = format!("https://127.0.0.1:{unused_port}");
    for ok_mode in [0o600, 0o400] {
        std::fs::set_permissions(&intent_path, std::fs::Permissions::from_mode(ok_mode)).unwrap();
        let ok_file_out = Command::new(bin)
            .args(["--json", "worker", "pair", "--hector-intent-file"])
            .arg(&intent_path)
            .args(["--endpoint", &endpoint, "--state-dir"])
            .arg(dir.path().join("state-file-ok"))
            .stdin(Stdio::null())
            .output()
            .expect("exécution `--hector-intent-file`");
        assert_ne!(ok_file_out.status.code(), Some(2));
        assert!(!String::from_utf8_lossy(&ok_file_out.stderr).contains("pair-intent-canary-012"));
    }

    for flag in [
        &["--hector-intent-stdin"][..],
        &["--hector-intent-file", "-"][..],
    ] {
        let out = spawn_worker_pair_with_stdin(
            bin,
            flag,
            &endpoint,
            &dir.path().join("state-stdin-ok"),
            b"pair-intent-stdin-canary-012\n",
        );
        assert_ne!(
            out.status.code(),
            Some(2),
            "stdin {flag:?} doit passer la validation CLI/format: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!String::from_utf8_lossy(&out.stderr).contains("pair-intent-stdin-canary-012"));
    }
}
