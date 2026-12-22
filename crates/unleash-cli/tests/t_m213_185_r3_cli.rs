// SPDX-License-Identifier: Apache-2.0
//! Jalon M213 (185-R3) — Témoins CLI (`FIAB-668`, `FIAB-669`, `FIAB-670`, `FIAB-671`).

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "Tests d'intégration CLI déterministes sans daemon"
)]

use std::process::{Command, Stdio};

use clap::Parser;
use serde_json::{Value, json};
use unleash_cli::{Cli, Commands, provider::render_provider_human};

fn unleash_bin() -> &'static str {
    env!("CARGO_BIN_EXE_unleash")
}

// FIAB-668: Truncated stdout write (RLIMIT_FSIZE) must exit with code 8 (Busy) and diagnostic.
#[test]
fn fiab_668_truncated_cli_output_returns_busy_with_diagnostic() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
import json, resource, signal, subprocess, sys
from pathlib import Path

bin_path, out_file = sys.argv[1], Path(sys.argv[2])
args = sys.argv[3:]

def limit_fsize():
    signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
    _, hard = resource.getrlimit(resource.RLIMIT_FSIZE)
    resource.setrlimit(resource.RLIMIT_FSIZE, (256, hard))

baseline = subprocess.run([bin_path, *args], capture_output=True, stdin=subprocess.DEVNULL, timeout=15)
assert baseline.returncode == 0 and len(baseline.stdout) > 256, baseline
with out_file.open("wb") as handle:
    limited = subprocess.run(
        [bin_path, *args],
        stdout=handle,
        stderr=subprocess.PIPE,
        stdin=subprocess.DEVNULL,
        preexec_fn=limit_fsize,
        timeout=15,
    )
written = len(out_file.read_bytes())
assert written < len(baseline.stdout), f"expected truncation, got {written} vs {len(baseline.stdout)}"
print(json.dumps({
    "rc": limited.returncode,
    "stderr": limited.stderr.decode("utf-8", errors="replace"),
}))
"#;

    for (idx, args) in [
        vec!["provider", "presets"],
        vec!["provider", "presets", "--json"],
    ]
    .into_iter()
    .enumerate()
    {
        let out_file = dir.path().join(format!("limit-{idx}.txt"));
        let mut cmd = Command::new("python3");
        cmd.arg("-c")
            .arg(script)
            .arg(unleash_bin())
            .arg(&out_file)
            .args(&args)
            .stdin(Stdio::null());
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "python harness failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            parsed["rc"].as_i64(),
            Some(8),
            "args={args:?} parsed={parsed}"
        );
        let stderr = parsed["stderr"].as_str().unwrap().trim();
        assert!(
            !stderr.is_empty(),
            "stderr should not be empty for {args:?}"
        );
        if args.contains(&"--json") {
            let diag: Value = serde_json::from_str(stderr).unwrap();
            assert_eq!(diag["code"], "InternalFailure");
            assert_eq!(diag["exit_code"], 8);
            assert_eq!(diag["retry_class"], "never");
        }
    }
}

// FIAB-669: Clap parse errors in structured mode (--json or `op`) must emit single-line JSON InvalidArgument.
#[test]
fn fiab_669_structured_cli_parse_errors_emit_valid_json_invalid_argument() {
    let cases = [
        vec!["op", "query"],
        vec!["--json", "op", "query", "GetProject", "--payload"],
        vec!["op", "watch", "--json", "--after"],
        vec!["--json", "provider", "list", "--limit", "101"],
    ];
    for args in cases {
        let out = Command::new(unleash_bin())
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "args={args:?}");
        assert!(out.stdout.is_empty(), "args={args:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        let lines: Vec<&str> = stderr.lines().collect();
        assert_eq!(lines.len(), 1, "expected 1 JSON line, got {stderr:?}");
        let diag: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(diag["code"], "InvalidArgument");
        assert_eq!(diag["exit_code"], 2);
        assert!(diag["error"].as_str().is_some_and(|s| !s.is_empty()));
    }

    let help = Command::new(unleash_bin())
        .args(["op", "query", "--help"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage:"));

    let plain = Command::new(unleash_bin())
        .args(["provider", "list", "--limit", "101"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(plain.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&plain.stderr).contains("invalid value"));
}

// FIAB-670: Local read errors in `unleash op` must retain the parsed operation name in JSON diagnostics.
#[test]
fn fiab_670_local_op_read_errors_preserve_operation_name() {
    let dir = tempfile::tempdir().unwrap();
    let payload_file = dir.path().join("tableau.json");
    std::fs::write(&payload_file, "[]").unwrap();
    let payload_arg = format!("@{}", payload_file.display());

    let cases: Vec<(Vec<String>, &str)> = vec![
        (
            vec![
                "op".into(),
                "command".into(),
                "PauseMission".into(),
                "--aggregate".into(),
                "11111111-1111-4111-8111-111111111111".into(),
                "--expected-revision".into(),
                "1".into(),
                "--payload".into(),
                payload_arg.clone(),
            ],
            "PauseMission",
        ),
        (
            vec![
                "op".into(),
                "query".into(),
                "GetProject".into(),
                "--payload".into(),
                payload_arg.clone(),
            ],
            "GetProject",
        ),
        (
            vec![
                "op".into(),
                "query".into(),
                "ListReports".into(),
                "--payload".into(),
                payload_arg,
            ],
            "ListReports",
        ),
        (
            vec!["op".into(), "watch".into(), "--after".into(), "{}".into()],
            "SubscribeEvents",
        ),
    ];

    for (args, expected_op) in cases {
        let out = Command::new(unleash_bin())
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "args={args:?}");
        assert!(out.stdout.is_empty());
        let diag: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(diag["code"], "InvalidArgument");
        assert_eq!(diag["exit_code"], 2);
        assert_eq!(
            diag["operation"].as_str(),
            Some(expected_op),
            "args={args:?} diag={diag}"
        );
    }
}

fn display_width(text: &str) -> usize {
    text.chars()
        .map(|ch| match ch {
            '\u{0300}'..='\u{036f}' => 0,
            '\u{3000}'..='\u{9fff}' => 2,
            _ => 1,
        })
        .sum()
}

// FIAB-671: Provider table columns stay aligned for CJK, combining marks, and long model names.
#[test]
fn fiab_671_provider_list_human_aligns_columns_with_unicode_width() {
    let args = Cli::try_parse_from(["unleash", "provider", "list"]).unwrap();
    let Commands::Provider { action } = args.command else {
        panic!("expected provider command");
    };

    for models in [
        vec!["modele", "simple"],
        vec!["modele", "東京モデル", "e\u{0301}quipe"],
        vec!["court", "meta-llama/Llama-3.3-70B-Instruct"],
    ] {
        let profiles: Vec<Value> = models
            .iter()
            .enumerate()
            .map(|(i, m)| {
                json!({
                    "profile_id": format!("11111111-1111-4111-8111-{:012}", i + 1),
                    "profile_version": 1,
                    "profile_version_ref": "profil-de-test",
                    "provider_kind": "ollama",
                    "model": m,
                    "data_locality": "local_only",
                    "placement_class": "local_loopback",
                    "qualification": "required"
                })
            })
            .collect();
        let result = json!({
            "result": {
                "profiles": profiles,
                "next_after_profile_id": "11111111-1111-4111-8111-000000000003"
            }
        });
        let rendered = render_provider_human(&action, &result).unwrap();
        let rows: Vec<&str> = rendered.lines().collect();
        let header_pos = display_width(&rows[0][..rows[0].find("PLACEMENT").unwrap()]);
        let row_positions: Vec<usize> = rows
            .iter()
            .filter(|line| line.contains("local_loopback"))
            .map(|line| display_width(&line[..line.find("local_loopback").unwrap()]))
            .collect();
        assert_eq!(row_positions.len(), models.len());
        assert_eq!(
            row_positions,
            vec![header_pos; models.len()],
            "misaligned columns for models={models:?}:\n{rendered}"
        );
        assert!(rows.last().unwrap().ends_with("000000000003"));
    }
}
