// SPDX-License-Identifier: Apache-2.0
//! Run an opt-in inventory probe through the real CLI and daemon, against local Ollama.
//! `UNLEASH_TEST_CLI_BIN` must be a same-source CLI. An offline bench may forward
//! the local service to `UNLEASH_TEST_OLLAMA_PORT` on its own loopback interface.
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs::File;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unleash_testkit::OwnedChild;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn wait_for<T>(label: &str, mut sample: impl FnMut() -> TestResult<Option<T>>) -> TestResult<T> {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(value) = sample()? {
            return Ok(value);
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {label}").into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

struct Operator {
    cli: PathBuf,
    socket: PathBuf,
    payload: PathBuf,
}

impl Operator {
    fn op(
        &self,
        verb: &str,
        operation: &str,
        payload: &Value,
        options: &[&str],
    ) -> TestResult<Value> {
        std::fs::write(&self.payload, serde_json::to_vec(payload)?)?;
        let stdout = self.payload.with_extension("stdout");
        let mut child = OwnedChild::new(
            Command::new(&self.cli)
                .arg("--socket")
                .arg(&self.socket)
                .args(["--timeout-ms", "5000", "--json", "op", verb, operation])
                .args(options)
                .args(["--payload", &format!("@{}", self.payload.display())])
                .stdout(File::create(&stdout)?)
                .spawn()?,
        );
        let status = wait_for(operation, || Ok(child.try_wait()?))?;
        if !status.success() {
            return Err(format!("{operation} refused: {status}").into());
        }
        Ok(serde_json::from_slice(&std::fs::read(stdout)?)?)
    }

    fn create(&self, operation: &str, aggregate: &str, body: &Value) -> TestResult<Value> {
        let response = self.op(
            "command",
            operation,
            body,
            &["--aggregate", aggregate, "--expected-revision", "0"],
        )?;
        Ok(response
            .get("receipt")
            .ok_or("command has no receipt")?
            .clone())
    }
}

fn start_daemon(data: &Path, rendezvous: &Path) -> TestResult<(OwnedChild, Value)> {
    let binary = std::env::var_os("UNLEASH_TEST_DAEMON_BIN")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_unleashd").into());
    let log = rendezvous.join("startup.json");
    let mut child = OwnedChild::new(
        Command::new(binary)
            .arg("--data-root")
            .arg(data)
            .arg("--rendezvous-dir")
            .arg(rendezvous)
            .args(["--foreground", "--ready-json"])
            .stdout(File::create(&log)?)
            .spawn()?,
    );
    let ready = wait_for("daemon readiness", || {
        if let Some(status) = child.try_wait()? {
            return Err(format!("daemon exited: {status}").into());
        }
        let bytes = std::fs::read(&log)?;
        if bytes.ends_with(b"\n") {
            Ok(Some(serde_json::from_slice(&bytes)?))
        } else {
            Ok(None)
        }
    })?;
    Ok((child, ready))
}

#[test]
#[ignore = "requiert Ollama local sur 127.0.0.1:11434"]
fn local_ollama_e2e_daemon_persists_installed_inventory() -> TestResult {
    let root = tempfile::Builder::new().prefix("ol-").tempdir()?;
    let data = root.path().join("d");
    let rdv = root.path().join("r");
    std::fs::create_dir(&rdv)?;
    std::fs::set_permissions(&rdv, std::fs::Permissions::from_mode(0o700))?;
    let cli = std::env::var_os("UNLEASH_TEST_CLI_BIN")
        .ok_or("missing same-source CLI")?
        .into();
    let operator = Operator {
        cli,
        socket: rdv.join("daemon.sock"),
        payload: root.path().join("payload.json"),
    };
    let (_daemon, ready) = start_daemon(&data, &rdv)?;
    let port: u16 = std::env::var("UNLEASH_TEST_OLLAMA_PORT")
        .unwrap_or_else(|_| "11434".into())
        .parse()?;
    let profile = Uuid::new_v4().to_string();
    let settings = json!({
        "provider_kind":"ollama","dialect":{"kind":"ollama_chat","version":1},
        "endpoint":format!("http://127.0.0.1:{port}/"),"model":"smollm2:135m","locality":"local_only",
        "server_management":"user_managed","auth":{"kind":"none"},"declared_capabilities":["text"],
        "limits":{"max_inflight":1,"connect_timeout_ms":2000,"queue_timeout_ms":1000,
        "load_timeout_ms":180_000,"first_token_timeout_ms":60_000,"generation_timeout_ms":60_000},
        "pricing":{"kind":"none_local"}
    });
    let _configured = operator.create("SetProviderProfile", &profile, &settings)?;
    let db = Connection::open_with_flags(
        data.join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let principal: String = db.query_row(
        "SELECT principal_id FROM provider_profiles WHERE profile_id=?1",
        [&profile],
        |row| row.get(0),
    )?;
    let limits =
        json!({"timeout_ms":2000,"max_calls":0,"max_output_tokens":0,"max_cost_usd_micros":0});
    let expires =
        u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())? + 60_000;
    let grant = operator.create("SetPolicy", ready.get("authority_generation").and_then(Value::as_str).ok_or("missing authority")?, &json!({
        "scope_kind":"global","scope_id":"global","isolation_mode":"standard","policy_version":"inventory-test-v1",
        "reason":"local inventory qualification","provider_probe_mandate":{"kind":"issue","principal_id":principal,
        "profile_id":profile,"profile_version":1,"phase":"inventory","locality":"local_only","capability_set":[],
        "limits":limits,"expires_at_ms":expires}
    }))?;
    let probe = Uuid::new_v4().to_string();
    operator.create(
        "TestProviderProfile",
        &probe,
        &json!({
            "profile_id":profile,"profile_version":1,"phase":"inventory","locality":"local_only",
            "capability_set":[],"limits":limits,"mandate_ref":grant.get("receipt_id").ok_or("missing receipt ID")?
        }),
    )?;
    let start = Instant::now();
    loop {
        let state: String = db.query_row(
            "SELECT state FROM provider_probes WHERE probe_id=?1",
            [&probe],
            |row| row.get(0),
        )?;
        if state == "ended" {
            break;
        }
        if matches!(state.as_str(), "failed" | "reconciling" | "cancelled")
            || start.elapsed() > Duration::from_secs(8)
        {
            return Err(format!("expected ended inventory, observed {state}").into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let view = operator.op(
        "query",
        "GetProviderProfile",
        &json!({"profile_id":profile,"profile_version":1}),
        &[],
    )?;
    let models = view
        .pointer("/result/observations/0/inventory/models")
        .and_then(Value::as_array)
        .ok_or("missing observed model list")?;
    assert!(models.iter().any(|m| m["name"] == "smollm2:135m"));
    Ok(())
}
