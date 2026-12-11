// SPDX-License-Identifier: Apache-2.0
//! Tests de qualification V1 réels pour `F011` (`REQ-TERM-007` et `REQ-TERM-009`).
//!
//! Exercices sur vrai `UnleashDaemon` + socket IPC + vrai `unleash-process-host` + vrais
//! binaires compilés localement via `rustc` (zero shell wrappers), sans mocks.

use std::error::Error;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as StdCommand, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::terminal_host_launcher::{PackagedTerminalHostLauncher, TerminalHostLauncher};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{
    AuthorityGeneration, CommandId, MissionId, ProcessId, ProjectId, RequestId, Revision,
};
use unleash_platform::{
    BootIdentity, OsProcessIdentity, PlatformError, StartIdentity, TcpListenerError, effective_uid,
    inspect_process_identity, observe_loopback_listener_owner, observe_owned_tcp_listener,
    verify_owned_tcp_listener, verify_process_termination,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, IpcError, ProtocolVersion, QueryEnvelope, ReasonCode,
    ReceiptState, RetryClass,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

const DEADLINE: Duration = Duration::from_secs(20);

struct SeqGen(AtomicU64);

impl SeqGen {
    const fn new(start: u64) -> Self {
        Self(AtomicU64::new(start))
    }

    fn next(&self) -> u128 {
        u128::from(self.0.fetch_add(1, Ordering::Relaxed))
    }
}

struct ChildKiller(Option<Child>);

impl ChildKiller {
    const fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn pid(&self) -> TestResult<u32> {
        self.0
            .as_ref()
            .map(Child::id)
            .ok_or_else(|| "child process missing".into())
    }

    fn try_wait(&mut self) -> TestResult<Option<std::process::ExitStatus>> {
        self.0
            .as_mut()
            .ok_or("child process missing")?
            .try_wait()
            .map_err(Into::into)
    }

    fn kill_and_reap(&mut self) -> TestResult {
        if let Some(mut child) = self.0.take() {
            if child.try_wait()?.is_none() {
                let _ = child.kill();
            }
            let _ = child.wait()?;
        }
        Ok(())
    }
}

impl Drop for ChildKiller {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            if let Ok(None) = child.try_wait() {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}

#[derive(Debug)]
struct SiblingHostLauncher;

impl TerminalHostLauncher for SiblingHostLauncher {
    fn spawn(&self, packaged: &Path, bootstrap: &Path) -> std::io::Result<Child> {
        let host_bin = if packaged.is_file() {
            packaged.to_path_buf()
        } else {
            Path::new(env!("CARGO_BIN_EXE_unleashd"))
                .parent()
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "répertoire parent unleashd introuvable",
                    )
                })?
                .join("unleash-process-host")
        };
        PackagedTerminalHostLauncher.spawn(&host_bin, bootstrap)
    }
}

fn json_obj(val: Value) -> TestResult<Map<String, Value>> {
    serde_json::from_value(val).map_err(Into::into)
}

fn cmd_env(
    auth: AuthorityGeneration,
    seq: &SeqGen,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> TestResult<CommandEnvelope> {
    let n = seq.next();
    Ok(CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xF011_0000_0000 + n),
        command_id: CommandId::from_u128(0xF011_0001_0000 + n),
        authority_generation: auth,
        actor_ref: None,
        project_id,
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload: json_obj(payload)?,
    })
}

fn query_env(
    seq: &SeqGen,
    project_id: Option<ProjectId>,
    query_type: &str,
    payload: Value,
) -> TestResult<QueryEnvelope> {
    Ok(QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(0xF011_0002_0000 + seq.next()),
        query_type: query_type.to_owned(),
        project_id,
        payload: json_obj(payload)?,
    })
}

fn remote_err<T: std::fmt::Debug>(res: Result<T, ClientError>) -> TestResult<IpcError> {
    match res {
        Err(ClientError::Remote(ipc)) => Ok(ipc),
        other => Err(format!("erreur IPC distante attendue, reçu {other:?}").into()),
    }
}

async fn start_daemon(
    data_root: &Path,
    rdv_dir: &Path,
) -> TestResult<(DaemonHandle, UnleashClient)> {
    std::fs::set_permissions(rdv_dir, std::fs::Permissions::from_mode(0o700))?;
    let outcome = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data_root.to_path_buf()),
        rendezvous_dir: Some(rdv_dir.to_path_buf()),
        terminal_host_launcher: Arc::new(SiblingHostLauncher),
        ..DaemonConfig::default()
    })
    .await?;
    let DaemonStartOutcome::Started(handle) = outcome else {
        return Err("daemon attendu dans l'état Started".into());
    };
    let client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "f011-qualif-cli",
    ))
    .await?;
    Ok((handle, client))
}

async fn provision_project_and_terminal_runtime(
    client: &mut UnleashClient,
    seq: &SeqGen,
    project_id: ProjectId,
    mission_id: MissionId,
    project_root: &Path,
    profiles: Value,
) -> TestResult<Revision> {
    let auth = client.hello().authority_generation;
    let canonical_root = project_root.canonicalize()?;
    let root_str = canonical_root
        .to_str()
        .ok_or("chemin canonique projet non UTF-8")?
        .to_owned();

    let create = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            project_id.as_uuid(),
            Revision::INITIAL,
            "CreateProject",
            json!({"name": "F011 Qualif Project", "weight": 1}),
        )?)
        .await?;
    assert_eq!(create.state, ReceiptState::Completed);

    let revise = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            project_id.as_uuid(),
            Revision::new(1),
            "ReviseProject",
            json!({
                "name": "F011 Qualif Project",
                "description": "Projet de qualification F011",
                "weight": 1,
                "primary_root_path": root_str,
                "sources": [{"kind": "directory", "path_or_uri": root_str, "label": "root", "read_only": false}],
                "repositories": [],
                "settings_json": {}
            }),
        )?)
        .await?;
    assert_eq!(revise.new_revision, Revision::new(2));

    let mission_rcpt = client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            mission_id.as_uuid(),
            Revision::INITIAL,
            "AssignMission",
            json!({}),
        )?)
        .await?;
    assert!(matches!(
        mission_rcpt.state,
        ReceiptState::Accepted | ReceiptState::Completed
    ));

    let mut cfg = cmd_env(
        auth,
        seq,
        None,
        auth.as_uuid(),
        Revision::INITIAL,
        "SetSettings",
        json!({
            "scope_kind": "user",
            "scope_id": "default",
            "patch": {
                "terminal_runtime": {
                    "schema_version": 1,
                    "profiles": profiles,
                    "max_hosts": 16,
                    "max_processes": 16,
                    "max_ptys": 16,
                    "lease_ttl_ms": 60_000
                }
            }
        }),
    )?;
    cfg.project_id = None;
    let cfg_rcpt = client.send_command(&cfg).await?;
    assert_eq!(cfg_rcpt.state, ReceiptState::Accepted);

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let p = client
                .query(&query_env(seq, Some(project_id), "GetProject", json!({}))?)
                .await?
                .result;
            if p.get("revision") == Some(&json!(revise.new_revision))
                && p.get("primary_root_path") == Some(&json!(root_str))
            {
                return Ok::<(), Box<dyn Error + Send + Sync>>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;

    Ok(revise.new_revision)
}

fn find_program(name: &str, extra_env_key: Option<&str>) -> Option<PathBuf> {
    if let Some(key) = extra_env_key
        && let Ok(explicit) = std::env::var(key)
        && !explicit.is_empty()
    {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let path_os = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_os) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn find_real_rustc() -> TestResult<PathBuf> {
    if let Ok(explicit) = std::env::var("RUSTC")
        && !explicit.is_empty()
    {
        let p = PathBuf::from(&explicit);
        if p.is_file() {
            let canon = p.canonicalize().unwrap_or_else(|_| p.clone());
            if canon.file_name().and_then(|n| n.to_str()) != Some("rustup") {
                return Ok(canon);
            }
        }
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let cand = dir.join("rustc");
            if cand.is_file() {
                let canon = cand.canonicalize().unwrap_or_else(|_| cand.clone());
                if canon.file_name().and_then(|n| n.to_str()) != Some("rustup") {
                    return Ok(canon);
                }
            }
        }
    }
    for args in [&["+1.94.1", "which", "rustc"][..], &["which", "rustc"][..]] {
        if let Ok(out) = StdCommand::new("rustup").args(args).output()
            && out.status.success()
        {
            let resolved = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !resolved.is_empty() && Path::new(&resolved).is_file() {
                return Ok(PathBuf::from(resolved));
            }
        }
    }
    Err("binaire rustc réel introuvable (ni direct dans PATH ni via rustup which rustc)".into())
}

fn compile_std_rust_binary(dir: &Path, name: &str, source: &str) -> TestResult<PathBuf> {
    let rustc = find_real_rustc()?;
    let src_path = dir.join(format!("{name}.rs"));
    let out_path = dir.join(name);
    std::fs::write(&src_path, source)?;
    let out = StdCommand::new(&rustc)
        .args(["--edition", "2024", "-O", "-o"])
        .arg(&out_path)
        .arg(&src_path)
        .output()?;
    if !out.status.success() {
        return Err(format!(
            "compilation fixture rustc ({}) {name} échouée ({:?}): stdout={} stderr={}",
            rustc.display(),
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    std::fs::set_permissions(&out_path, std::fs::Permissions::from_mode(0o755))?;
    Ok(out_path.canonicalize()?)
}

async fn try_read_terminal_log(
    client: &mut UnleashClient,
    seq: &SeqGen,
    project_id: ProjectId,
    terminal_id: Uuid,
) -> TestResult<Option<Value>> {
    match client
        .query(&query_env(
            seq,
            Some(project_id),
            "ReadTerminalLog",
            json!({"terminal_id": terminal_id, "after_offset": 0, "max_bytes": 65536}),
        )?)
        .await
    {
        Ok(resp) => Ok(Some(resp.result)),
        Err(ClientError::Remote(err))
            if err.code == ErrorCode::ResourceBusy
                && err.retry_class == RetryClass::AfterRefresh =>
        {
            Ok(None)
        }
        Err(other) => Err(format!("ReadTerminalLog échoué: {other:?}").into()),
    }
}

async fn probe_terminal_termination(
    client: &mut UnleashClient,
    seq: &SeqGen,
    project_id: ProjectId,
    terminal_id: Uuid,
    cached_identity: &mut Option<OsProcessIdentity>,
) -> TestResult<(Option<Value>, bool)> {
    let proc_opt = match client
        .query(&query_env(
            seq,
            Some(project_id),
            "GetProcess",
            json!({"terminal_id": terminal_id}),
        )?)
        .await
    {
        Ok(resp) => Some(resp.result),
        Err(ClientError::Remote(err))
            if matches!(
                err.code,
                ErrorCode::NotFoundOrHidden | ErrorCode::ResourceBusy
            ) =>
        {
            None
        }
        Err(other) => return Err(format!("GetProcess échoué: {other:?}").into()),
    };
    let Some(ref proc_val) = proc_opt else {
        return Ok((None, false));
    };
    if proc_val.get("state").and_then(Value::as_str) == Some("exited") {
        return Ok((proc_opt, true));
    }
    let Some(pid) = proc_val
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
    else {
        return Ok((proc_opt, false));
    };
    if cached_identity.is_none() {
        match inspect_process_identity(pid) {
            Ok(id) => *cached_identity = Some(id),
            Err(PlatformError::ProcessNotFound { .. }) => return Ok((proc_opt, true)),
            Err(other) => return Err(format!("inspect_process_identity({pid}): {other}").into()),
        }
    }
    let terminated = match cached_identity.as_ref() {
        Some(id) => verify_process_termination(id)?,
        None => false,
    };
    Ok((proc_opt, terminated))
}

async fn poll_terminal_text_until(
    client: &mut UnleashClient,
    seq: &SeqGen,
    project_id: ProjectId,
    terminal_id: Uuid,
    predicate: impl Fn(&str) -> bool,
) -> TestResult<Value> {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if let Some(log_val) = try_read_terminal_log(client, seq, project_id, terminal_id).await? {
            let text = log_val.get("text").and_then(Value::as_str).unwrap_or("");
            if predicate(text) {
                return Ok(log_val);
            }
        }
        if Instant::now() >= deadline {
            return Err(
                format!("timeout en attendant la sortie texte du terminal {terminal_id}").into(),
            );
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

async fn wait_terminal_exit_and_stop(
    client: &mut UnleashClient,
    seq: &SeqGen,
    project_id: ProjectId,
    data_root: &Path,
    terminal_id: Uuid,
    predicate: impl Fn(&str) -> bool,
    expected_exit_code: i32,
) -> TestResult<(Value, Value)> {
    let deadline = Instant::now() + DEADLINE;
    let mut cached_identity: Option<OsProcessIdentity> = None;
    let (log_res, mut already_exited_proc) = loop {
        let (proc_opt, os_terminated) =
            probe_terminal_termination(client, seq, project_id, terminal_id, &mut cached_identity)
                .await?;
        let log_opt = try_read_terminal_log(client, seq, project_id, terminal_id).await?;
        if let (true, Some(log_val)) = (os_terminated, log_opt) {
            let text = log_val.get("text").and_then(Value::as_str).unwrap_or("");
            if predicate(text) {
                let exited_proc =
                    proc_opt.filter(|v| v.get("state").and_then(Value::as_str) == Some("exited"));
                break (log_val, exited_proc);
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timeout en attendant la fin du terminal {terminal_id} (os_terminated={os_terminated})"
            )
            .into());
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    };

    if already_exited_proc.is_none() {
        stop_terminal_process_if_live(client, seq, project_id, data_root, terminal_id).await?;
    }

    let proc_proj = if let Some(p) = already_exited_proc.take() {
        p
    } else {
        client
            .query(&query_env(
                seq,
                Some(project_id),
                "GetProcess",
                json!({"terminal_id": terminal_id}),
            )?)
            .await?
            .result
    };
    assert_eq!(
        proc_proj.get("state"),
        Some(&json!("exited")),
        "process state inattendu pour {terminal_id}, log={:?}",
        log_res.get("text")
    );
    assert_eq!(
        proc_proj.get("exit_code"),
        Some(&json!(expected_exit_code)),
        "exit_code inattendu pour {terminal_id}, log={:?}",
        log_res.get("text")
    );
    Ok((log_res, proc_proj))
}

async fn stop_terminal_process_if_live(
    client: &mut UnleashClient,
    seq: &SeqGen,
    project_id: ProjectId,
    data_root: &Path,
    terminal_id: Uuid,
) -> TestResult {
    let auth = client.hello().authority_generation;
    let ro = Connection::open_with_flags(
        data_root.join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (proc_id_str, run_uuid_str, act_rev): (String, String, i64) = ro.query_row(
        "SELECT p.process_id, p.process_run_uuid, a.revision
         FROM processes p
         JOIN actions a ON a.action_id = p.action_id
         JOIN terminal_sessions s ON s.process_id = p.process_id
         WHERE s.terminal_id = ?1",
        [terminal_id.to_string()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    drop(ro);
    let proc_id: ProcessId = proc_id_str.parse()?;
    match client
        .send_command(&cmd_env(
            auth,
            seq,
            Some(project_id),
            proc_id.as_uuid(),
            Revision::new(u64::try_from(act_rev)?),
            "StopProcess",
            json!({
                "process_id": proc_id,
                "terminal_id": terminal_id,
                "process_run_uuid": run_uuid_str,
                "grace_timeout_ms": 500
            }),
        )?)
        .await
    {
        Ok(rcpt) => assert_eq!(rcpt.state, ReceiptState::Completed),
        Err(ClientError::Remote(err))
            if err.code == ErrorCode::ContractViolation
                && err.reason_code == Some(ReasonCode::TerminalImmutable) => {}
        Err(other) => return Err(format!("StopProcess échoué: {other:?}").into()),
    }
    Ok(())
}

const PORT_SERVICE_SRC: &str = r#"
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    match mode.as_str() {
        "--hold" => {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind 0");
            let port = listener.local_addr().expect("local_addr").port();
            println!("BOUND:{port}");
            let _ = std::io::stdout().flush();
            let _ = listener.set_nonblocking(true);
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                if let Ok((mut stream, _)) = listener.accept() {
                    let _ = stream.write_all(b"EXTERNAL_HOLDER\n");
                    let _ = stream.flush();
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        "--try-bind" => {
            let port: u16 = args
                .next()
                .expect("port")
                .parse()
                .expect("valid port");
            match TcpListener::bind(("127.0.0.1", port)) {
                Ok(listener) => {
                    println!("BIND_OK:{port}");
                    let _ = std::io::stdout().flush();
                    drop(listener);
                }
                Err(err) => {
                    eprintln!("BIND_FAILED:{:?}:{err}", err.kind());
                    std::process::exit(2);
                }
            }
        }
        "--bind-and-serve-once" => {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind free");
            let port = listener.local_addr().expect("local_addr").port();
            println!("LISTENING:{port}");
            let _ = std::io::stdout().flush();
            let deadline = Instant::now() + Duration::from_secs(15);
            let _ = listener.set_nonblocking(true);
            while Instant::now() < deadline {
                if let Ok((mut stream, _)) = listener.accept() {
                    let _ = stream.set_nonblocking(false);
                    let mut buf = [0u8; 16];
                    let _ = stream.read(&mut buf);
                    let _ = stream.write_all(b"OWNED_SERVICE_OK\n");
                    let _ = stream.flush();
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            println!("SERVED_DONE:{port}");
            let _ = std::io::stdout().flush();
        }
        other => {
            eprintln!("unknown mode: {other}");
            std::process::exit(64);
        }
    }
}
"#;

const POLYGLOT_PROBE_SRC: &str = r#"
use std::io::Write;

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn opt_json(v: Option<String>) -> String {
    match v {
        Some(s) => json_escape(&s),
        None => "null".to_owned(),
    }
}

fn main() {
    let cwd = std::env::current_dir()
        .expect("cwd")
        .canonicalize()
        .expect("canonicalize cwd")
        .to_string_lossy()
        .into_owned();
    let argv: Vec<String> = std::env::args().skip(1).map(|a| json_escape(&a)).collect();
    let lang = std::env::var("LANG").ok();
    let term = std::env::var("TERM").ok();
    let tz = std::env::var("TZ").ok();
    let tmpdir = std::env::var("TMPDIR").ok();
    let leak_home = std::env::var("HOME").ok();
    let leak_path = std::env::var("PATH").ok();
    let leak_cargo = std::env::var("CARGO_TARGET_DIR").ok();
    println!(
        "PROBE_JSON={{\"cwd\":{},\"argv\":[{}],\"lang\":{},\"term\":{},\"tz\":{},\"tmpdir\":{},\"leak_home\":{},\"leak_path\":{},\"leak_cargo\":{}}}",
        json_escape(&cwd),
        argv.join(","),
        opt_json(lang),
        opt_json(term),
        opt_json(tz),
        opt_json(tmpdir),
        opt_json(leak_home),
        opt_json(leak_path),
        opt_json(leak_cargo),
    );
    let _ = std::io::stdout().flush();
}
"#;

// ============================================================================
// T-F011-007 / REQ-TERM-007 / EV-F011-007
// ============================================================================

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet collision TCP loopback avec détenteur inconnu intact, refus readiness et succès sur port libre"
)]
async fn t_f011_007_concurrent_port_bind_preserves_unknown_holder_and_fails_readiness() -> TestResult
{
    let data = local_test_dir("f011-007-data")?;
    let rdv = local_test_dir("f011-007-rdv")?;
    let proj_root = local_test_dir("f011-007-proj")?;
    let tools_dir = local_test_dir("f011-007-tools")?;
    let seq = SeqGen::new(1);

    let probe_bin =
        compile_std_rust_binary(tools_dir.path(), "port_service_probe", PORT_SERVICE_SRC)?;
    let probe_bin_str = probe_bin
        .to_str()
        .ok_or("chemin port_service_probe non UTF-8")?
        .to_owned();

    // 1. Détenteur externe inconnu du daemon s'emparant d'un port loopback avant le lancement géré
    let mut holder = StdCommand::new(&probe_bin)
        .arg("--hold")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = holder.stdout.take().ok_or("stdout holder manquant")?;
    let (tx_port, rx_port) = mpsc::sync_channel::<u16>(1);
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(port_s) = line.strip_prefix("BOUND:")
                && let Ok(port) = port_s.trim().parse::<u16>()
            {
                let _ = tx_port.send(port);
                break;
            }
        }
    });
    let mut holder_guard = ChildKiller::new(holder);
    let busy_port = rx_port.recv_timeout(Duration::from_secs(10))?;
    let busy_addr: SocketAddr = format!("127.0.0.1:{busy_port}").parse()?;

    // Observer réel noyau : confirmer le vrai détenteur OS externe (`holder_pid`)
    let holder_os = observe_loopback_listener_owner(busy_addr)?;
    assert_eq!(holder_os.pid, holder_guard.pid()?);
    assert_eq!(holder_os.owner_uid, effective_uid());

    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;
    let proj = ProjectId::from_u128(0xF011_0701);
    let mission = MissionId::from_u128(0xF011_0702);
    let scope_rev = provision_project_and_terminal_runtime(
        &mut cli,
        &seq,
        proj,
        mission,
        proj_root.path(),
        json!([{
            "profile_id": "svc-prof",
            "version": 1,
            "variables": {"LANG": "C.UTF-8", "TERM": "dumb", "TZ": "UTC"}
        }]),
    )
    .await?;
    let auth = cli.hello().authority_generation;

    // 2. Frontière contrat fermée : `readiness.kind = "listening_port"` refusé en V1 sans création fantôme
    let err_unsupported_readiness = remote_err(
        cli.send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            Uuid::from_u128(0xF011_0710),
            Revision::INITIAL,
            "AcquireTerminal",
            json!({
                "mission_id": mission,
                "invocation_id": null,
                "purpose_key": "svc-listening-port",
                "reuse_policy": "reuse_compatible",
                "scope_id": proj.to_string(),
                "scope_revision": scope_rev,
                "worktree_id": null,
                "cwd": ".",
                "program": probe_bin_str,
                "arguments": ["--try-bind", busy_port.to_string()],
                "environment_profile_id": "svc-prof",
                "pty": {"rows": 24, "cols": 80},
                "readiness": {"kind": "listening_port", "timeout_ms": 5_000}
            }),
        )?)
        .await,
    )?;
    assert_eq!(err_unsupported_readiness.code, ErrorCode::InvalidArgument);

    // 3. Lancement réel du service géré ciblant le port occupé par l'externe
    let term_conflict = Uuid::from_u128(0xF011_0711);
    let acq_conflict = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            term_conflict,
            Revision::INITIAL,
            "AcquireTerminal",
            json!({
                "mission_id": mission,
                "invocation_id": null,
                "purpose_key": "svc-conflict-bind",
                "reuse_policy": "reuse_compatible",
                "scope_id": proj.to_string(),
                "scope_revision": scope_rev,
                "worktree_id": null,
                "cwd": ".",
                "program": probe_bin_str,
                "arguments": ["--try-bind", busy_port.to_string()],
                "environment_profile_id": "svc-prof",
                "pty": {"rows": 24, "cols": 80},
                "readiness": {"kind": "process_started", "timeout_ms": 10_000}
            }),
        )?)
        .await?;
    assert_eq!(acq_conflict.state, ReceiptState::Accepted);

    let (conflict_log, conflict_proc) = wait_terminal_exit_and_stop(
        &mut cli,
        &seq,
        proj,
        data.path(),
        term_conflict,
        |text| text.contains("BIND_FAILED:"),
        2,
    )
    .await?;
    let conflict_text = conflict_log
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(conflict_text.contains("AddrInUse"));
    assert_eq!(conflict_proc.get("exit_code"), Some(&json!(2)));

    // 4. Vérifier que le détenteur inconnu n'a PAS été tué, n'a PAS été attribué à une fausse identité,
    //    et répond toujours réellement sur 127.0.0.1:busy_port
    assert_eq!(holder_guard.try_wait()?, None);
    assert!(!verify_process_termination(&holder_os)?);
    let still_owner = observe_loopback_listener_owner(busy_addr)?;
    assert_eq!(still_owner, holder_os);

    let wrong_expected = OsProcessIdentity {
        pid: std::process::id(),
        pgid: holder_os.pgid,
        owner_uid: effective_uid(),
        boot_identity: BootIdentity::new(holder_os.boot_identity.as_str().to_owned())?,
        start_identity: StartIdentity::new(format!(
            "{}-mismatch",
            holder_os.start_identity.as_str()
        ))?,
        backend: holder_os.backend,
    };
    let ownership_refusal = observe_owned_tcp_listener(&wrong_expected, busy_addr).unwrap_err();
    assert!(matches!(
        ownership_refusal,
        TcpListenerError::IdentityChanged
            | TcpListenerError::ListenerNotFound
            | TcpListenerError::AccessDenied
    ));

    let mut ext_conn = TcpStream::connect(busy_addr)?;
    let mut ext_buf = String::new();
    std::io::Read::read_to_string(&mut ext_conn, &mut ext_buf)?;
    assert_eq!(ext_buf.trim(), "EXTERNAL_HOLDER");

    holder_guard.kill_and_reap()?;

    // 5. Réessayer avec attribution d'un port libre réel -> démarrage + observation noyau propriétaire
    let term_free = Uuid::from_u128(0xF011_0712);
    let acq_free = cli
        .send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            term_free,
            Revision::INITIAL,
            "AcquireTerminal",
            json!({
                "mission_id": mission,
                "invocation_id": null,
                "purpose_key": "svc-free-port",
                "reuse_policy": "reuse_compatible",
                "scope_id": proj.to_string(),
                "scope_revision": scope_rev,
                "worktree_id": null,
                "cwd": ".",
                "program": probe_bin_str,
                "arguments": ["--bind-and-serve-once"],
                "environment_profile_id": "svc-prof",
                "pty": {"rows": 24, "cols": 80},
                "readiness": {"kind": "process_started", "timeout_ms": 10_000}
            }),
        )?)
        .await?;
    assert_eq!(acq_free.state, ReceiptState::Accepted);

    let free_log = poll_terminal_text_until(&mut cli, &seq, proj, term_free, |text| {
        text.contains("LISTENING:")
    })
    .await?;
    let free_text = free_log.get("text").and_then(Value::as_str).unwrap_or("");
    let free_port: u16 = free_text
        .lines()
        .find_map(|line| line.strip_prefix("LISTENING:"))
        .map(str::trim)
        .ok_or("ligne LISTENING:<port> absente")?
        .parse()?;
    let owned_addr: SocketAddr = format!("127.0.0.1:{free_port}").parse()?;

    let child_pid = free_log
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .ok_or("PID enfant manquant dans ReadTerminalLog")?;
    let child_identity = inspect_process_identity(child_pid)?;
    let obs = observe_owned_tcp_listener(&child_identity, owned_addr)?;
    assert_eq!(obs.endpoint(), owned_addr);
    assert_eq!(obs.process_identity().pid, child_pid);
    verify_owned_tcp_listener(&obs)?;

    let mut owned_conn = TcpStream::connect(owned_addr)?;
    owned_conn.write_all(b"PING\n")?;
    owned_conn.flush()?;
    let mut owned_reply = String::new();
    std::io::Read::read_to_string(&mut owned_conn, &mut owned_reply)?;
    assert_eq!(owned_reply.trim(), "OWNED_SERVICE_OK");

    let (final_log, final_proc) = wait_terminal_exit_and_stop(
        &mut cli,
        &seq,
        proj,
        data.path(),
        term_free,
        |text| text.contains("SERVED_DONE:"),
        0,
    )
    .await?;
    assert!(
        final_log
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains("SERVED_DONE:")
    );
    assert_eq!(final_proc.get("exit_code"), Some(&json!(0)));

    drop(cli);
    daemon.shutdown_graceful("F011-007 terminé").await?;
    Ok(())
}

// ============================================================================
// T-F011-009 / REQ-TERM-009 / EV-F011-009
// ============================================================================

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Matrice complète Python/TS/Java/Go/Rust/polyglotte, arguments sans shell, CWD, profils env et refus ToolUnavailable"
)]
async fn t_f011_009_polyglot_argv_cwd_env_no_shell_and_tool_unavailable() -> TestResult {
    let data = local_test_dir("f011-009-data")?;
    let rdv = local_test_dir("f011-009-rdv")?;
    let proj_root_dir = local_test_dir("f011-009-proj")?;
    let seq = SeqGen::new(200);

    let proj_root = proj_root_dir.path().canonicalize()?;
    let tools_dir = proj_root.join(".tools");
    tokio::fs::create_dir_all(&tools_dir).await?;

    // Compiler la sonde native pure std Rust puis l'installer sous les noms des 6 écosystèmes
    let base_probe =
        compile_std_rust_binary(&tools_dir, "polyglot-base-probe", POLYGLOT_PROBE_SRC)?;
    let tool_names = ["python3", "tsc", "javac", "go", "cargo", "polyglot-runner"];
    let mut tool_paths = Vec::with_capacity(tool_names.len());
    for tool in tool_names {
        let dest = tools_dir.join(tool);
        tokio::fs::copy(&base_probe, &dest).await?;
        tokio::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755)).await?;
        tool_paths.push((tool, dest.canonicalize()?));
    }

    // Créer 6 sous-répertoires de projets représentatifs + un source Rust réel
    let subdirs = [
        "python-app",
        "ts-app",
        "java-app",
        "go-app",
        "rust-app",
        "polyglot-app",
    ];
    for sub in subdirs {
        tokio::fs::create_dir_all(proj_root.join(sub)).await?;
    }
    tokio::fs::write(
        proj_root.join("rust-app/probe_lib.rs"),
        b"pub fn check(a: u32, b: u32) -> u32 { a + b }\n",
    )
    .await?;
    let compiled_bin = compile_std_rust_binary(
        &proj_root.join("rust-app"),
        "rust_real_bin",
        "fn main() { println!(\"RUSTC_REAL_OK:{}\", std::env::args().nth(1).unwrap_or_default()); }\n",
    )?;

    // Fichier non exécutable pour vérifier ToolUnavailable (vs fichier absent)
    let nonexec_tool = tools_dir.join("nonexec-javac");
    tokio::fs::write(&nonexec_tool, b"not executable").await?;
    tokio::fs::set_permissions(&nonexec_tool, std::fs::Permissions::from_mode(0o644)).await?;
    let missing_tool = tools_dir.join("missing-go");

    let (daemon, mut cli) = start_daemon(data.path(), rdv.path()).await?;
    let proj = ProjectId::from_u128(0xF011_0901);
    let mission = MissionId::from_u128(0xF011_0902);
    let scope_rev = provision_project_and_terminal_runtime(
        &mut cli,
        &seq,
        proj,
        mission,
        &proj_root,
        json!([
            {
                "profile_id": "poly-utf8",
                "version": 1,
                "variables": {"LANG": "C.UTF-8", "TERM": "xterm-256color", "TZ": "UTC"}
            },
            {
                "profile_id": "poly-c",
                "version": 1,
                "variables": {"LANG": "C", "TERM": "vt100", "TZ": "UTC"}
            }
        ]),
    )
    .await?;
    let auth = cli.hello().authority_generation;

    // 1. Rejeter une configuration contenant une variable d'environnement arbitraire hors profil fermé
    let mut bad_cfg = cmd_env(
        auth,
        &seq,
        None,
        auth.as_uuid(),
        Revision::new(1),
        "SetSettings",
        json!({
            "scope_kind": "user",
            "scope_id": "default",
            "patch": {
                "terminal_runtime": {
                    "schema_version": 1,
                    "profiles": [{
                        "profile_id": "bad-env",
                        "version": 1,
                        "variables": {"LANG": "C", "UNLEASH_ARBITRARY_LEAK": "bad"}
                    }],
                    "max_hosts": 4,
                    "max_processes": 4,
                    "max_ptys": 4,
                    "lease_ttl_ms": 60_000
                }
            }
        }),
    )?;
    bad_cfg.project_id = None;
    let err_bad_cfg = remote_err(cli.send_command(&bad_cfg).await)?;
    assert_eq!(err_bad_cfg.code, ErrorCode::InvalidArgument);

    // 2. Matrice 6 écosystèmes : Python, TS, Java, Go, Rust, Polyglotte
    let adversarial_args = [
        "--flag=a b",
        "; touch SHOULD_NOT_EXIST",
        "$(echo PWN)",
        "`id`",
        "$HOME",
        "a&&b|c",
        "café_λ",
    ];
    let data_canon = data.path().canonicalize()?;
    let hosts_prefix = data_canon.join("process-hosts");
    let hosts_prefix_str = hosts_prefix
        .to_str()
        .ok_or("hosts_prefix non UTF-8")?
        .to_owned();
    let child_tmp_prefix = data_canon.join("child-tmp");
    let child_tmp_prefix_str = child_tmp_prefix
        .to_str()
        .ok_or("child_tmp_prefix non UTF-8")?
        .to_owned();

    for (idx, ((_, prog_path), sub)) in tool_paths.iter().zip(subdirs.iter()).enumerate() {
        let term_id = Uuid::from_u128(0xF011_0910 + u128::try_from(idx)?);
        let (profile_id, exp_lang, exp_term) = if idx % 2 == 0 {
            ("poly-utf8", "C.UTF-8", "xterm-256color")
        } else {
            ("poly-c", "C", "vt100")
        };
        let mut args: Vec<String> = vec![(*sub).to_owned()];
        args.extend(adversarial_args.iter().map(|s| (*s).to_owned()));

        let rcpt = cli
            .send_command(&cmd_env(
                auth,
                &seq,
                Some(proj),
                term_id,
                Revision::INITIAL,
                "AcquireTerminal",
                json!({
                    "mission_id": mission,
                    "invocation_id": null,
                    "purpose_key": format!("matrix-{sub}"),
                    "reuse_policy": "reuse_compatible",
                    "scope_id": proj.to_string(),
                    "scope_revision": scope_rev,
                    "worktree_id": null,
                    "cwd": sub,
                    "program": prog_path,
                    "arguments": args,
                    "environment_profile_id": profile_id,
                    "pty": {"rows": 24, "cols": 120},
                    "readiness": {"kind": "process_started", "timeout_ms": 10_000}
                }),
            )?)
            .await?;
        assert_eq!(rcpt.state, ReceiptState::Accepted);

        let (log_res, _) = wait_terminal_exit_and_stop(
            &mut cli,
            &seq,
            proj,
            data.path(),
            term_id,
            |text| text.contains("PROBE_JSON="),
            0,
        )
        .await?;
        let text = log_res.get("text").and_then(Value::as_str).unwrap_or("");
        let payload_line = text
            .lines()
            .find_map(|line| line.strip_prefix("PROBE_JSON="))
            .ok_or("PROBE_JSON absent du log terminal")?
            .trim();
        let observed: Value = serde_json::from_str(payload_line)?;

        let expected_cwd = proj_root.join(sub).canonicalize()?;
        assert_eq!(
            observed.get("cwd").and_then(Value::as_str),
            expected_cwd.to_str()
        );
        assert_eq!(observed.get("argv"), Some(&json!(args)));
        assert_eq!(observed.get("lang").and_then(Value::as_str), Some(exp_lang));
        assert_eq!(observed.get("term").and_then(Value::as_str), Some(exp_term));
        assert_eq!(observed.get("tz").and_then(Value::as_str), Some("UTC"));
        assert_eq!(observed.get("leak_home"), Some(&Value::Null));
        assert_eq!(observed.get("leak_path"), Some(&Value::Null));
        assert_eq!(observed.get("leak_cargo"), Some(&Value::Null));
        let obs_tmp = observed
            .get("tmpdir")
            .and_then(Value::as_str)
            .ok_or("TMPDIR manquant")?;
        assert!(
            !obs_tmp.starts_with(&hosts_prefix_str) && obs_tmp.starts_with(&child_tmp_prefix_str),
            "TMPDIR attendu isolé sous child-tmp/<host_id> hors process-hosts, reçu: {obs_tmp}"
        );
        assert!(!expected_cwd.join("SHOULD_NOT_EXIST").exists());
    }

    // 3. Compilation réelle sans `PATH` (rlib sans linker) & exécution binaire réelle sur `rust-app`
    let rustc_bin = find_real_rustc()?;
    let term_rustc = Uuid::from_u128(0xF011_0930);
    let compiled_rlib = proj_root.join("rust-app/libprobe.rlib");
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj),
        term_rustc,
        Revision::INITIAL,
        "AcquireTerminal",
        json!({
            "mission_id": mission,
            "invocation_id": null,
            "purpose_key": "real-rustc-compile",
            "reuse_policy": "reuse_compatible",
            "scope_id": proj.to_string(),
            "scope_revision": scope_rev,
            "worktree_id": null,
            "cwd": "rust-app",
            "program": rustc_bin,
            "arguments": ["--crate-type", "lib", "--edition", "2024", "-o", "libprobe.rlib", "probe_lib.rs"],
            "environment_profile_id": "poly-utf8",
            "pty": {"rows": 24, "cols": 120},
            "readiness": {"kind": "process_started", "timeout_ms": 15_000}
        }),
    )?)
    .await?;
    let (_, compile_proc) =
        wait_terminal_exit_and_stop(&mut cli, &seq, proj, data.path(), term_rustc, |_| true, 0)
            .await?;
    assert_eq!(compile_proc.get("exit_code"), Some(&json!(0)));
    assert!(compiled_rlib.is_file());

    let term_run_bin = Uuid::from_u128(0xF011_0931);
    cli.send_command(&cmd_env(
        auth,
        &seq,
        Some(proj),
        term_run_bin,
        Revision::INITIAL,
        "AcquireTerminal",
        json!({
            "mission_id": mission,
            "invocation_id": null,
            "purpose_key": "real-rustc-run",
            "reuse_policy": "reuse_compatible",
            "scope_id": proj.to_string(),
            "scope_revision": scope_rev,
            "worktree_id": null,
            "cwd": "rust-app",
            "program": compiled_bin,
            "arguments": ["semi;colon$arg"],
            "environment_profile_id": "poly-c",
            "pty": {"rows": 24, "cols": 120},
            "readiness": {"kind": "process_started", "timeout_ms": 10_000}
        }),
    )?)
    .await?;
    let (_, run_proc) = wait_terminal_exit_and_stop(
        &mut cli,
        &seq,
        proj,
        data.path(),
        term_run_bin,
        |text| text.contains("RUSTC_REAL_OK:semi;colon$arg"),
        0,
    )
    .await?;
    assert_eq!(run_proc.get("exit_code"), Some(&json!(0)));

    // Si python3 réel présent localement, exécuter également un vrai script Python sans interpréteur shell
    if let Some(real_py) = find_program("python3", None) {
        let term_py = Uuid::from_u128(0xF011_0932);
        cli.send_command(&cmd_env(
            auth,
            &seq,
            Some(proj),
            term_py,
            Revision::INITIAL,
            "AcquireTerminal",
            json!({
                "mission_id": mission,
                "invocation_id": null,
                "purpose_key": "real-python3",
                "reuse_policy": "reuse_compatible",
                "scope_id": proj.to_string(),
                "scope_revision": scope_rev,
                "worktree_id": null,
                "cwd": "python-app",
                "program": real_py,
                "arguments": ["-c", "import os,sys; print('PY_CWD=' + os.path.realpath('.')); print('PY_ARG=' + sys.argv[1])", "no;shell$(expand)"],
                "environment_profile_id": "poly-utf8",
                "pty": {"rows": 24, "cols": 120},
                "readiness": {"kind": "process_started", "timeout_ms": 10_000}
            }),
        )?)
        .await?;
        let (_, py_proc) = wait_terminal_exit_and_stop(
            &mut cli,
            &seq,
            proj,
            data.path(),
            term_py,
            |text| text.contains("PY_ARG=no;shell$(expand)"),
            0,
        )
        .await?;
        assert_eq!(py_proc.get("exit_code"), Some(&json!(0)));
    }

    // 4. Vérifier `ToolUnavailable` explicite si outil absent ou non exécutable (sans aucune allocation fantôme)
    let before_allocs: i64 = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?
    .query_row("SELECT COUNT(*) FROM terminal_allocations", [], |r| {
        r.get(0)
    })?;

    for (idx, (bad_prog, label)) in [
        (&missing_tool, "absent-go"),
        (&nonexec_tool, "nonexec-javac"),
    ]
    .into_iter()
    .enumerate()
    {
        let err = remote_err(
            cli.send_command(&cmd_env(
                auth,
                &seq,
                Some(proj),
                Uuid::from_u128(0xF011_0980 + u128::try_from(idx)?),
                Revision::INITIAL,
                "AcquireTerminal",
                json!({
                    "mission_id": mission,
                    "invocation_id": null,
                    "purpose_key": format!("unavailable-{label}"),
                    "reuse_policy": "reuse_compatible",
                    "scope_id": proj.to_string(),
                    "scope_revision": scope_rev,
                    "worktree_id": null,
                    "cwd": "go-app",
                    "program": bad_prog,
                    "arguments": ["version"],
                    "environment_profile_id": "poly-utf8",
                    "pty": {"rows": 24, "cols": 80},
                    "readiness": {"kind": "process_started", "timeout_ms": 5_000}
                }),
            )?)
            .await,
        )?;
        assert_eq!(err.code, ErrorCode::CapabilityDenied);
        assert_eq!(err.reason_code, Some(ReasonCode::ToolUnavailable));
        assert_eq!(err.retry_class, RetryClass::AfterHumanDecision);
    }

    // Programme non absolu et évasion CWD -> InvalidArgument (contrat fermé distinct de ToolUnavailable)
    for (bad_cwd, bad_prog) in [
        (".", "cargo"),
        ("../escape", prog_path_str(&tool_paths)?),
        (".", "/nonexistent/../rel-traversal"),
    ] {
        let err = remote_err(
            cli.send_command(&cmd_env(
                auth,
                &seq,
                Some(proj),
                Uuid::new_v4(),
                Revision::INITIAL,
                "AcquireTerminal",
                json!({
                    "mission_id": mission,
                    "invocation_id": null,
                    "purpose_key": "invalid-shape",
                    "reuse_policy": "reuse_compatible",
                    "scope_id": proj.to_string(),
                    "scope_revision": scope_rev,
                    "worktree_id": null,
                    "cwd": bad_cwd,
                    "program": bad_prog,
                    "arguments": [],
                    "environment_profile_id": "poly-utf8",
                    "pty": {"rows": 24, "cols": 80},
                    "readiness": {"kind": "process_started", "timeout_ms": 5_000}
                }),
            )?)
            .await,
        )?;
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        assert_eq!(err.reason_code, None);
    }

    let after_allocs: i64 = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?
    .query_row("SELECT COUNT(*) FROM terminal_allocations", [], |r| {
        r.get(0)
    })?;
    assert_eq!(after_allocs, before_allocs);

    drop(cli);
    daemon.shutdown_graceful("F011-009 terminé").await?;
    Ok(())
}

fn prog_path_str<'a>(paths: &'a [(&str, PathBuf)]) -> TestResult<&'a str> {
    paths
        .first()
        .and_then(|(_, p)| p.to_str())
        .ok_or_else(|| "premier chemin outil manquant".into())
}
