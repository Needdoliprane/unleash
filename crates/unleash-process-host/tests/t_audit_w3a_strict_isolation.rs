// SPDX-License-Identifier: Apache-2.0
// SEC-002 / T-SEC-03 / T-SEC-04 / REQ-SEC-005 / Q-05
//! Tests dédiés SEC-002 pour `unleash-process-host` :
//! - Représentation, validation et routage des profils `WorkspaceCommand`, `BrowserEngine` et
//!   `LocalManagedService` (sous `ExplicitV1 + Strict` et `StrictServiceV1`) ;
//! - Déterminisme `$HOME` / `cwd` sous `.env_clear()`, parité d'empreinte avec `attest_strict_service_launch`
//!   et exécution du binaire `unleash-process-host` sous `.env_clear()` ;
//! - Refus fail-closed du PTY+strict sous Linux ou lorsque le backend manque (zéro repli Standard) ;
//! - Câblage réel `--seccomp <fd>`, pont UDS<->TCP (`SyncEgressUnixBridge`), arrêt de groupe avec
//!   descendant (`confirmed_group_clear == true`) et coupure immédiate sur `SyncEgressProxy::revoke()`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use unleash_domain::{
    ActionId, AuthorityGeneration, CommandId, DaemonEpoch, Fence, HostId, ProcessId,
    ProcessRunUuid, Sha256Digest, TerminalId,
};
use unleash_platform::{
    ensure_private_rendezvous_dir, inspect_process_identity, write_private_file_atomic,
};
use unleash_process_host::{
    CONTROL_SECRET_FILENAME, EnvironmentMode, FencingGate, HOST_MANIFEST_FILENAME,
    HOST_READY_PREFIX, HOST_SOCKET_FILENAME, HostBootstrapSpec, HostClient, HostControlSecret,
    HostRequest, IsolationMode, IsolationProfileKind, OsIsolationBackendProbe, OsProcessInspector,
    ProcessHostError, ProcessHostServer, ResourceKind, StrictIsolationSpec,
    attest_strict_service_launch, effective_environment_digest_v1, explicit_environment_v1,
    inspect_strict_service_launch_plan, probe_strict_service_confinement, store_control_secret,
};
use unleash_testkit::local_test_dir;

const SECRET: &str = "sec002-test-control-secret";

struct BootstrapDirs<'a> {
    runtime_dir: &'a Path,
    cwd: &'a Path,
    data_root: &'a Path,
    socket_dir: &'a Path,
}

struct LaunchSpecOpts {
    env_mode: EnvironmentMode,
    profile_kind: IsolationProfileKind,
    resource_kind: ResourceKind,
    egress_proxy_addr: Option<SocketAddr>,
    program: String,
    arguments: Vec<String>,
}

struct OwnedBinaryHost(Child, HostBootstrapSpec);

impl Drop for OwnedBinaryHost {
    fn drop(&mut self) {
        let spec = &self.1;
        if let Ok(mut client) = HostClient::connect(
            &spec.runtime_dir.join(HOST_SOCKET_FILENAME),
            spec.process_run_uuid,
            spec.authority_generation,
            spec.daemon_epoch,
            spec.resource_fence,
        ) {
            let stop_hdr = client.make_header(
                CommandId::from_u128(0xFEED_0001),
                spec.action_id,
                Sha256Digest::from_bytes(b"drop-stop"),
            );
            let _ = client.call(&HostRequest::Stop {
                header: stop_hdr,
                secret: SECRET.to_owned(),
                escalate_to_sigkill: true,
                known_descendant_pids: vec![],
            });
            let sd_hdr = client.make_header(
                CommandId::from_u128(0xFEED_0002),
                spec.action_id,
                Sha256Digest::from_bytes(b"drop-sd"),
            );
            let _ = client.call(&HostRequest::Shutdown {
                header: sd_hdr,
                secret: SECRET.to_owned(),
            });
        }
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn private_dir(path: &Path) -> PathBuf {
    ensure_private_rendezvous_dir(path).unwrap();
    path.canonicalize().unwrap()
}

fn fixture_setting(key: &str) -> Option<String> {
    let prefix = format!("@unleash-w3a:{key}=");
    std::env::args_os().find_map(|arg| {
        arg.to_str()
            .and_then(|s| s.strip_prefix(&prefix))
            .map(str::to_owned)
    })
}

fn make_strict_bootstrap(dirs: &BootstrapDirs<'_>, opts: LaunchSpecOpts) -> HostBootstrapSpec {
    let explicit_env = BTreeMap::from([(String::from("LANG"), String::from("C"))]);
    let child_tmp = dirs.cwd.join("child-tmp");
    let effective = explicit_environment_v1(&explicit_env, &child_tmp).unwrap();
    let effective_digest = effective_environment_digest_v1(&effective).unwrap();
    let secret_path = dirs.runtime_dir.join(CONTROL_SECRET_FILENAME);
    store_control_secret(&secret_path, &HostControlSecret::new(SECRET).unwrap()).unwrap();

    HostBootstrapSpec {
        protocol_version: FencingGate::PROTOCOL_VERSION,
        environment_mode: opts.env_mode,
        expected_effective_environment_digest: effective_digest,
        allocation_context_digest: Sha256Digest::from_bytes(b"sec002-alloc-ctx"),
        runtime_dir: dirs.runtime_dir.to_path_buf(),
        host_id: HostId::from_u128(0x5EC0_0001),
        process_id: ProcessId::from_u128(0x5EC0_0002),
        terminal_id: match opts.resource_kind {
            ResourceKind::Pty { .. } => Some(TerminalId::from_u128(0x5EC0_0003)),
            ResourceKind::Service => None,
        },
        process_run_uuid: ProcessRunUuid::from_u128(0x5EC0_0004),
        authority_generation: AuthorityGeneration::from_u128(0x5EC0_0005),
        daemon_epoch: DaemonEpoch::new(1),
        resource_fence: Fence::new(1),
        action_id: ActionId::from_u128(0x5EC0_0006),
        mission_id: None,
        owner_agent_id: None,
        worktree_id: None,
        cwd: dirs.cwd.to_path_buf(),
        program: opts.program,
        arguments: opts.arguments,
        explicit_env,
        resource_kind: opts.resource_kind,
        isolation_mode: IsolationMode::Strict,
        strict_spec: Some(StrictIsolationSpec {
            profile_kind: opts.profile_kind,
            assigned_write_roots: vec![dirs.cwd.to_path_buf()],
            data_root: dirs.data_root.to_path_buf(),
            socket_dir: dirs.socket_dir.to_path_buf(),
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: opts.egress_proxy_addr,
            extra_loopback_control_ports: if opts.profile_kind
                == IsolationProfileKind::BrowserEngine
            {
                vec![9222]
            } else {
                vec![]
            },
            profile_output_dir: dirs.runtime_dir.to_path_buf(),
        }),
        isolation_profile_kind: Some(opts.profile_kind),
        control_secret_path: secret_path,
        canaries_secret_path: None,
        max_segment_bytes: 4096,
        max_total_log_bytes: 65536,
        max_volatile_bytes: 4096,
    }
}

fn send_uds_http_get(sock: &Path, uri: &str, host_hdr: &str) -> String {
    let mut stream = UnixStream::connect(sock).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let req = format!("GET {uri} HTTP/1.1\r\nHost: {host_hdr}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}

fn open_raw_uds_connect(sock: &Path, target: &str) -> UnixStream {
    let mut stream = UnixStream::connect(sock).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    stream.flush().unwrap();

    let mut hdr = Vec::new();
    let mut byte = [0_u8; 1];
    while !hdr.ends_with(b"\r\n\r\n") {
        let n = stream.read(&mut byte).unwrap();
        assert!(n > 0, "EOF avant réponse CONNECT 200");
        hdr.push(byte[0]);
        assert!(hdr.len() <= 4096, "en-tête CONNECT trop grand");
    }
    let hdr_text = String::from_utf8_lossy(&hdr);
    assert!(hdr_text.starts_with("HTTP/1.1 200"), "hdr={hdr_text}");
    stream
}

fn run_child_proxy_suite(
    sock: &Path,
    http_origin: &str,
    echo_origin: &str,
    tunnel_ready_path: &Path,
) -> serde_json::Value {
    let ok_reply = send_uds_http_get(sock, &format!("http://{http_origin}/ok"), http_origin);
    let ssrf_reply = send_uds_http_get(
        sock,
        "http://169.254.169.254/latest/meta-data",
        "169.254.169.254",
    );

    let mut tunnel = open_raw_uds_connect(sock, echo_origin);
    tunnel.write_all(b"sync-echo").unwrap();
    tunnel.flush().unwrap();
    let mut pong = [0_u8; 9];
    tunnel.read_exact(&mut pong).unwrap();
    assert_eq!(&pong, b"sync-echo");

    fs::write(tunnel_ready_path, b"ready").unwrap();

    let t0 = Instant::now();
    let mut eof_buf = [0_u8; 16];
    let read_res = tunnel.read(&mut eof_buf);
    let read_aborted_fast =
        matches!(read_res, Ok(0) | Err(_)) && t0.elapsed() < Duration::from_secs(2);
    let t_write = Instant::now();
    let write_res = tunnel
        .write_all(b"after-revoke")
        .and_then(|()| tunnel.flush());
    let write_failed_fast = write_res.is_err() && t_write.elapsed() < Duration::from_secs(2);

    let post_reply = send_uds_http_get(
        sock,
        &format!("http://{http_origin}/after-revoke"),
        http_origin,
    );

    serde_json::json!({
        "http_ok": ok_reply.contains("200 OK") && ok_reply.contains("SYNC_OK"),
        "ssrf_blocked": ssrf_reply.contains("403") && ssrf_reply.contains("ssrf"),
        "connect_echo": &pong == b"sync-echo",
        "read_aborted_fast": read_aborted_fast,
        "write_failed_fast": write_failed_fast,
        "post_revoke_blocked": post_reply.contains("403") && post_reply.contains("mandate_revoked"),
        "aborted_ms": u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

fn inspect_plan_with_env_clear(spec_path: &Path, out_path: &Path) -> (Sha256Digest, Sha256Digest) {
    let prog = std::env::current_exe().unwrap().canonicalize().unwrap();
    let output = Command::new(prog)
        .args([
            String::from("w3a_inspect_plan_child"),
            String::from("--exact"),
            String::from("--nocapture"),
            String::from("--skip"),
            format!("@unleash-w3a:spec={}", spec_path.display()),
            String::from("--skip"),
            format!("@unleash-w3a:out={}", out_path.display()),
        ])
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "env_clear inspect child failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&fs::read(out_path).unwrap()).unwrap();
    let conf = parsed["confinement_digest"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let env = parsed["environment_digest"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    (conf, env)
}

// Entrée de fixture enfant calculant `inspect_strict_service_launch_plan` sous `.env_clear()`.
#[test]
fn w3a_inspect_plan_child() {
    if !std::env::args().any(|a| a == "--exact") {
        return;
    }
    let Some(spec_path) = fixture_setting("spec") else {
        return;
    };
    let out_path = fixture_setting("out").expect("out setting required");
    let raw = fs::read(spec_path).unwrap();
    let spec = HostBootstrapSpec::decode(&raw).unwrap();
    let digests = inspect_strict_service_launch_plan(&spec).unwrap();
    let payload = serde_json::json!({
        "confinement_digest": digests.confinement_digest.to_string(),
        "environment_digest": digests.environment_digest.to_string(),
    });
    fs::write(out_path, serde_json::to_vec(&payload).unwrap()).unwrap();
}

// Entrée de fixture enfant lancée par les tests via current_exe() + --exact (jamais #[ignore]).
#[test]
fn w3a_strict_child_fixture() {
    if !std::env::args().any(|a| a == "--exact") {
        return;
    }
    let Some(report_path) = fixture_setting("report") else {
        return;
    };
    let bridge_sock_env = std::env::var("UNLEASH_EGRESS_BRIDGE_SOCK").unwrap_or_default();
    let host_sock = fixture_setting("host_bridge_sock");
    let proxy_suite = fixture_setting("proxy_suite").as_deref() == Some("1");

    let proxy_suite_json = if proxy_suite {
        let sock_str = if !bridge_sock_env.is_empty() && Path::new(&bridge_sock_env).exists() {
            bridge_sock_env.clone()
        } else {
            host_sock.clone().expect("bridge socket required")
        };
        let http_origin = fixture_setting("http_origin").expect("http_origin required");
        let echo_origin = fixture_setting("echo_origin").expect("echo_origin required");
        let ready = PathBuf::from(fixture_setting("tunnel_ready").expect("tunnel_ready required"));
        Some(run_child_proxy_suite(
            Path::new(&sock_str),
            &http_origin,
            &echo_origin,
            &ready,
        ))
    } else {
        None
    };

    let mut proxy_reply = String::new();
    if !proxy_suite && let Some(sock) = host_sock {
        let http_path = fixture_setting("http_path").unwrap_or_else(|| String::from("/w3a-ok"));
        let target_host = fixture_setting("target_host").unwrap_or_default();
        proxy_reply = send_uds_http_get(Path::new(&sock), &http_path, &target_host);
    }

    let claude_secret_denied =
        fixture_setting("claude_secret").is_some_and(|p| fs::read(p).is_err());
    let direct_net_denied = fixture_setting("direct_addr").is_some_and(|addr| {
        let parsed: SocketAddr = addr.parse().unwrap();
        TcpStream::connect_timeout(&parsed, Duration::from_secs(1)).is_err()
    });

    let report = serde_json::json!({
        "bridge_sock_env": bridge_sock_env,
        "proxy_reply": proxy_reply,
        "proxy_suite": proxy_suite_json,
        "claude_secret_denied": claude_secret_denied,
        "direct_net_denied": direct_net_denied,
        "lang": std::env::var("LANG").unwrap_or_default(),
    });
    fs::write(report_path, serde_json::to_vec(&report).unwrap()).unwrap();

    if fixture_setting("hold").as_deref() == Some("1") {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn t_sec_002_strict_profiles_validation_and_fail_closed_without_downgrade() {
    let dir = local_test_dir("w3a-prof-val").unwrap();
    let runtime = private_dir(&dir.path().join("rt"));
    let cwd = private_dir(&dir.path().join("cwd"));
    let data = private_dir(&dir.path().join("data"));
    let sock = private_dir(&dir.path().join("sock"));
    let prog = std::env::current_exe().unwrap().canonicalize().unwrap();

    // 1. LocalManagedService interdit sous ExplicitV1 (exige StrictServiceV1).
    let bad_lms = make_strict_bootstrap(
        &BootstrapDirs {
            runtime_dir: &runtime,
            cwd: &cwd,
            data_root: &data,
            socket_dir: &sock,
        },
        LaunchSpecOpts {
            env_mode: EnvironmentMode::ExplicitV1,
            profile_kind: IsolationProfileKind::LocalManagedService,
            resource_kind: ResourceKind::Service,
            egress_proxy_addr: None,
            program: prog.display().to_string(),
            arguments: vec![],
        },
    );
    assert!(matches!(
        ProcessHostServer::start(
            &bad_lms,
            &OsIsolationBackendProbe::new(),
            Box::new(OsProcessInspector),
            None
        ),
        Err(ProcessHostError::InvalidArgument { .. })
    ));
    assert!(!runtime.join(HOST_MANIFEST_FILENAME).exists());

    // 2. Backend absent -> IsolationBackendMissing sans repli Standard, pour les 3 profils.
    let missing_probe = OsIsolationBackendProbe::with_paths(
        PathBuf::from("/nonexistent/sandbox-exec"),
        PathBuf::from("/nonexistent/bwrap"),
    );
    for (idx, (env_mode, kind)) in [
        (
            EnvironmentMode::ExplicitV1,
            IsolationProfileKind::WorkspaceCommand,
        ),
        (
            EnvironmentMode::ExplicitV1,
            IsolationProfileKind::BrowserEngine,
        ),
        (
            EnvironmentMode::StrictServiceV1,
            IsolationProfileKind::LocalManagedService,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let rt = private_dir(&dir.path().join(format!("rt-miss-{idx}")));
        let spec = make_strict_bootstrap(
            &BootstrapDirs {
                runtime_dir: &rt,
                cwd: &cwd,
                data_root: &data,
                socket_dir: &sock,
            },
            LaunchSpecOpts {
                env_mode,
                profile_kind: kind,
                resource_kind: ResourceKind::Service,
                egress_proxy_addr: None,
                program: prog.display().to_string(),
                arguments: vec![],
            },
        );
        let err =
            ProcessHostServer::start(&spec, &missing_probe, Box::new(OsProcessInspector), None)
                .unwrap_err();
        assert!(
            matches!(err, ProcessHostError::IsolationBackendMissing { .. }),
            "expected IsolationBackendMissing for {kind:?}, got {err:?}"
        );
        assert!(!rt.join(HOST_MANIFEST_FILENAME).exists());
    }
}

#[test]
fn t_sec_002_strict_service_v1_inspect_and_probe_respect_real_host_capability() {
    let dir = local_test_dir("w3a-strict-svc").unwrap();
    let rt = private_dir(&dir.path().join("rt"));
    let cwd = private_dir(&dir.path().join("cwd"));
    let data = private_dir(&dir.path().join("data"));
    let sock = private_dir(&dir.path().join("sock"));
    let prog = std::env::current_exe().unwrap().canonicalize().unwrap();

    let spec = make_strict_bootstrap(
        &BootstrapDirs {
            runtime_dir: &rt,
            cwd: &cwd,
            data_root: &data,
            socket_dir: &sock,
        },
        LaunchSpecOpts {
            env_mode: EnvironmentMode::StrictServiceV1,
            profile_kind: IsolationProfileKind::LocalManagedService,
            resource_kind: ResourceKind::Service,
            egress_proxy_addr: None,
            program: prog.display().to_string(),
            arguments: vec![],
        },
    );

    let digests = inspect_strict_service_launch_plan(&spec).unwrap();
    let probe_res = probe_strict_service_confinement(&spec, digests.confinement_digest);
    if unleash_platform::isolation::probe_host_isolation().is_ok() {
        probe_res.unwrap();
    } else {
        assert!(
            matches!(
                probe_res,
                Err(ProcessHostError::IsolationBackendMissing { .. }
                    | ProcessHostError::IsolationObligationUnenforceable { .. })
            ),
            "expected fail-closed refusal when host OS strict backend is unavailable, got {probe_res:?}"
        );
    }

    assert!(matches!(
        probe_strict_service_confinement(&spec, Sha256Digest::from_bytes(b"divergent")),
        Err(ProcessHostError::InvalidArgument { .. })
    ));

    let host_id = unleash_platform::inspect_process_identity(std::process::id()).unwrap();
    assert!(
        attest_strict_service_launch(
            &spec,
            &host_id,
            &HostControlSecret::new(SECRET).unwrap(),
            CommandId::from_u128(99)
        )
        .is_err()
    );
}

#[test]
fn t_sec_002_env_clear_determinism_and_binary_strict_service_attestation() {
    let dir = local_test_dir("w3a-envclear-bin").unwrap();
    let rt = private_dir(&dir.path().join("rt"));
    let cwd = private_dir(&dir.path().join("cwd"));
    let data = private_dir(&dir.path().join("data"));
    let sock = private_dir(&dir.path().join("sock"));
    fs::create_dir_all(cwd.join(".claude")).unwrap();
    fs::write(cwd.join(".claude/secret.txt"), b"must-be-masked").unwrap();

    let prog = std::env::current_exe().unwrap().canonicalize().unwrap();
    let report_path = cwd.join("bin-report.json");
    let spec = make_strict_bootstrap(
        &BootstrapDirs {
            runtime_dir: &rt,
            cwd: &cwd,
            data_root: &data,
            socket_dir: &sock,
        },
        LaunchSpecOpts {
            env_mode: EnvironmentMode::StrictServiceV1,
            profile_kind: IsolationProfileKind::LocalManagedService,
            resource_kind: ResourceKind::Service,
            egress_proxy_addr: None,
            program: prog.display().to_string(),
            arguments: vec![
                String::from("w3a_strict_child_fixture"),
                String::from("--exact"),
                String::from("--nocapture"),
                String::from("--skip"),
                format!("@unleash-w3a:report={}", report_path.display()),
                String::from("--skip"),
                String::from("@unleash-w3a:hold=1"),
            ],
        },
    );

    let parent_digests = inspect_strict_service_launch_plan(&spec).unwrap();
    let spec_copy = dir.path().join("spec-copy.json");
    let child_out = dir.path().join("child-inspect.json");
    fs::write(&spec_copy, serde_json::to_vec(&spec).unwrap()).unwrap();
    let (clean_conf, clean_env) = inspect_plan_with_env_clear(&spec_copy, &child_out);
    assert_eq!(clean_conf, parent_digests.confinement_digest);
    assert_eq!(clean_env, parent_digests.environment_digest);

    let bootstrap_path = rt.join("bootstrap.json");
    write_private_file_atomic(&bootstrap_path, &serde_json::to_vec(&spec).unwrap()).unwrap();
    let mut bin_cmd = Command::new(env!("CARGO_BIN_EXE_unleash-process-host"));
    bin_cmd
        .arg("--bootstrap")
        .arg(&bootstrap_path)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if unleash_platform::isolation::probe_host_isolation().is_ok() {
        let mut owned = OwnedBinaryHost(bin_cmd.spawn().unwrap(), spec.clone());
        let stdout = owned.0.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut line = String::new();
            let res = BufReader::new(stdout).read_line(&mut line).map(|_| line);
            let _ = tx.send(res);
        });
        let ready = rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert!(ready.starts_with(HOST_READY_PREFIX), "ready={ready}");

        let host_id = inspect_process_identity(owned.0.id()).unwrap();
        let secret = HostControlSecret::new(SECRET).unwrap();
        let obs = attest_strict_service_launch(
            &spec,
            &host_id,
            &secret,
            CommandId::from_u128(0x5EC0_0301),
        )
        .unwrap();
        assert_eq!(obs.isolation_profile_digest(), clean_conf);
        assert_eq!(obs.environment_digest(), clean_env);
    } else {
        let out = bin_cmd.output().unwrap();
        assert!(
            !out.status.success(),
            "env_clear unleash-process-host must fail closed when backend probe fails"
        );
        assert!(!rt.join(HOST_MANIFEST_FILENAME).exists());
    }
}

#[cfg(target_os = "linux")]
mod linux_strict_e2e {
    use super::*;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use unleash_platform::egress::SyncEgressProxy;
    use unleash_platform::isolation::{LinuxSeccompArch, LinuxSeccompFilter, resolve_os_home_dir};
    use unleash_platform::{OsProcessIdentity, ProcessVerification, verify_process_identity};
    use unleash_process_host::{
        HostLaunchState, HostManifest, HostResponse, IsolationBackendProbe, SandboxProbeOutcome,
    };

    struct ScriptedBwrapProbe {
        bwrap_path: PathBuf,
        outcome: SandboxProbeOutcome,
    }

    impl IsolationBackendProbe for ScriptedBwrapProbe {
        fn macos_sandbox_exec_path(&self) -> &Path {
            Path::new("/nonexistent/sandbox-exec")
        }

        fn probe_macos_seatbelt(&self, _: &Path, _: &Path) -> SandboxProbeOutcome {
            SandboxProbeOutcome::MissingBackend {
                detail: String::from("not macOS"),
            }
        }

        fn linux_bwrap_path(&self) -> &Path {
            &self.bwrap_path
        }

        fn probe_linux_bwrap(&self, _: &Path) -> SandboxProbeOutcome {
            self.outcome.clone()
        }
    }

    struct HttpStub {
        addr: SocketAddr,
        stop: Arc<AtomicBool>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl HttpStub {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let thread = thread::spawn(move || {
                loop {
                    let Ok((mut stream, _)) = listener.accept() else {
                        break;
                    };
                    if stop_bg.load(Ordering::SeqCst) {
                        break;
                    }
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                    let mut req = Vec::new();
                    let mut chunk = [0_u8; 256];
                    while !req.ends_with(b"\r\n\r\n") && req.len() < 8192 {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => req.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nSYNC_OK",
                    );
                }
            });
            Self {
                addr,
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for HttpStub {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(self.addr);
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    struct EchoStub {
        addr: SocketAddr,
        stop: Arc<AtomicBool>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl EchoStub {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let thread = thread::spawn(move || {
                while !stop_bg.load(Ordering::SeqCst) {
                    let Ok((mut sock, _)) = listener.accept() else {
                        break;
                    };
                    if stop_bg.load(Ordering::SeqCst) {
                        break;
                    }
                    let mut buf = [0_u8; 128];
                    loop {
                        match sock.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if sock.write_all(&buf[..n]).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            });
            Self {
                addr,
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for EchoStub {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(self.addr);
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    fn write_bwrap_wrapper(wrapper: &Path, captured_args: &Path, captured_bpf: &Path) {
        let body = format!(
            "#!/bin/bash\nset -eu\nprintf '%s\\n' \"$@\" > \"{}\"\nseccomp_fd=''\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    --seccomp) seccomp_fd=\"$2\"; shift 2 ;;\n    --setenv) export \"$2=$3\"; shift 3 ;;\n    --) shift; break ;;\n    *) shift ;;\n  esac\ndone\n[ -n \"$seccomp_fd\" ]\n/bin/cat <&\"$seccomp_fd\" > \"{}\"\nexec \"$@\"\n",
            captured_args.display(),
            captured_bpf.display(),
        );
        fs::write(wrapper, body).unwrap();
        fs::set_permissions(wrapper, PermissionsExt::from_mode(0o700)).unwrap();
    }

    fn wait_for_json_file(path: &Path, label: &str) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(bytes) = fs::read(path)
                && let Ok(val) = serde_json::from_slice(&bytes)
            {
                return val;
            }
            assert!(Instant::now() < deadline, "timeout waiting for {label}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_file(path: &Path, label: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !path.exists() {
            assert!(Instant::now() < deadline, "timeout waiting for {label}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn stop_and_shutdown(
        server: &ProcessHostServer,
        spec: &HostBootstrapSpec,
        known_descendant_pids: Vec<u32>,
    ) -> unleash_process_host::StopObservation {
        let mut client = HostClient::connect(
            server.socket_path(),
            spec.process_run_uuid,
            spec.authority_generation,
            spec.daemon_epoch,
            spec.resource_fence,
        )
        .unwrap();
        let stop_resp = client
            .call(&HostRequest::Stop {
                header: client.make_header(
                    CommandId::from_u128(1),
                    spec.action_id,
                    Sha256Digest::from_bytes(b"stop"),
                ),
                secret: SECRET.to_owned(),
                escalate_to_sigkill: true,
                known_descendant_pids,
            })
            .unwrap();
        let HostResponse::StopObserved { observation } = stop_resp else {
            panic!("expected StopObserved, got {stop_resp:?}");
        };

        let sd_resp = client
            .call(&HostRequest::Shutdown {
                header: client.make_header(
                    CommandId::from_u128(2),
                    spec.action_id,
                    Sha256Digest::from_bytes(b"sd"),
                ),
                secret: SECRET.to_owned(),
            })
            .unwrap();
        assert!(matches!(sd_resp, HostResponse::ShutdownAck));
        observation
    }

    #[test]
    fn t_sec_002_linux_pty_strict_fails_closed_without_manifest() {
        let dir = local_test_dir("w3a-pty-linux").unwrap();
        let pty_rt = private_dir(&dir.path().join("rt-pty"));
        let cwd = private_dir(&dir.path().join("cwd"));
        let data = private_dir(&dir.path().join("data"));
        let sock = private_dir(&dir.path().join("sock"));
        let prog = std::env::current_exe().unwrap().canonicalize().unwrap();
        let fake_bwrap = dir.path().join("fake-bwrap-pty.sh");
        fs::write(&fake_bwrap, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&fake_bwrap, PermissionsExt::from_mode(0o700)).unwrap();

        let probe_ok = ScriptedBwrapProbe {
            bwrap_path: fake_bwrap,
            outcome: SandboxProbeOutcome::Supported,
        };
        let pty_strict = make_strict_bootstrap(
            &BootstrapDirs {
                runtime_dir: &pty_rt,
                cwd: &cwd,
                data_root: &data,
                socket_dir: &sock,
            },
            LaunchSpecOpts {
                env_mode: EnvironmentMode::ExplicitV1,
                profile_kind: IsolationProfileKind::WorkspaceCommand,
                resource_kind: ResourceKind::Pty { rows: 24, cols: 80 },
                egress_proxy_addr: None,
                program: prog.display().to_string(),
                arguments: vec![],
            },
        );
        let err =
            ProcessHostServer::start(&pty_strict, &probe_ok, Box::new(OsProcessInspector), None)
                .unwrap_err();
        assert!(
            matches!(
                err,
                ProcessHostError::IsolationObligationUnenforceable { .. }
            ),
            "expected IsolationObligationUnenforceable for Linux PTY+strict, got {err:?}"
        );
        assert!(!pty_rt.join(HOST_MANIFEST_FILENAME).exists());
    }

    fn verify_profile_e2e(
        base: &Path,
        dirs_shared: &(&Path, &Path, &Path),
        idx: usize,
        env_mode: EnvironmentMode,
        kind: IsolationProfileKind,
        proxy_addr: SocketAddr,
    ) {
        let (cwd, data, sock) = *dirs_shared;
        let prog = std::env::current_exe().unwrap().canonicalize().unwrap();
        let rt = private_dir(&base.join(format!("rt-{idx}")));
        let captured_bpf = base.join(format!("captured-{idx}.bpf"));
        let captured_args = base.join(format!("captured-{idx}.args"));
        let report_path = cwd.join(format!("report-{idx}.json"));
        let wrapper = base.join(format!("bwrap-wrapper-{idx}.sh"));
        write_bwrap_wrapper(&wrapper, &captured_args, &captured_bpf);

        let host_bridge_sock = rt.join("egress-bridge/proxy.sock");
        let args = vec![
            String::from("w3a_strict_child_fixture"),
            String::from("--exact"),
            String::from("--skip"),
            format!("@unleash-w3a:report={}", report_path.display()),
            String::from("--skip"),
            format!(
                "@unleash-w3a:host_bridge_sock={}",
                host_bridge_sock.display()
            ),
            String::from("--skip"),
            format!("@unleash-w3a:http_path=http://{proxy_addr}/ok"),
            String::from("--skip"),
            format!("@unleash-w3a:target_host={proxy_addr}"),
        ];

        let spec = make_strict_bootstrap(
            &BootstrapDirs {
                runtime_dir: &rt,
                cwd,
                data_root: data,
                socket_dir: sock,
            },
            LaunchSpecOpts {
                env_mode,
                profile_kind: kind,
                resource_kind: ResourceKind::Service,
                egress_proxy_addr: Some(proxy_addr),
                program: prog.display().to_string(),
                arguments: args,
            },
        );
        let probe = ScriptedBwrapProbe {
            bwrap_path: wrapper,
            outcome: SandboxProbeOutcome::Supported,
        };
        let server = Arc::new(
            ProcessHostServer::start(&spec, &probe, Box::new(OsProcessInspector), None).unwrap(),
        );
        let srv_bg = Arc::clone(&server);
        let srv_thread = thread::spawn(move || srv_bg.serve_until_shutdown());

        let report = wait_for_json_file(&report_path, "child fixture report");
        let expected_bpf = LinuxSeccompFilter::for_arch(LinuxSeccompArch::for_host())
            .unwrap()
            .to_bpf_bytes();
        assert_eq!(fs::read(&captured_bpf).unwrap(), expected_bpf);

        let raw_args = fs::read_to_string(&captured_args).unwrap();
        assert!(raw_args.contains("--seccomp\n"));
        assert!(raw_args.contains("/run/unleash/egress\n"));
        assert!(raw_args.contains("--unshare-net\n"));

        assert_eq!(
            report["bridge_sock_env"].as_str(),
            Some("/run/unleash/egress/proxy.sock")
        );
        assert!(report["proxy_reply"].as_str().unwrap().contains("SYNC_OK"));

        let mf = HostManifest::load_private(&rt.join(HOST_MANIFEST_FILENAME)).unwrap();
        assert_eq!(mf.isolation_mode, IsolationMode::Strict);
        assert_eq!(mf.isolation_backend.as_deref(), Some("linux-bubblewrap"));
        assert!(mf.isolation_profile_digest.is_some());
        assert_eq!(mf.launch_state, HostLaunchState::Running);

        let _ = stop_and_shutdown(&server, &spec, vec![]);
        srv_thread.join().unwrap().unwrap();
        assert!(
            !host_bridge_sock.exists(),
            "host bridge socket must be unlinked after Stop/Shutdown"
        );
    }

    #[test]
    fn t_sec_002_linux_strict_launch_wires_seccomp_fd_and_egress_bridge_end_to_end() {
        let stub = HttpStub::start();
        let dir = local_test_dir("w3a-linux-e2e").unwrap();
        let cwd = private_dir(&dir.path().join("cwd"));
        let data = private_dir(&dir.path().join("data"));
        let sock = private_dir(&dir.path().join("sock"));
        let shared = (cwd.as_path(), data.as_path(), sock.as_path());

        for (idx, (env_mode, kind)) in [
            (
                EnvironmentMode::ExplicitV1,
                IsolationProfileKind::WorkspaceCommand,
            ),
            (
                EnvironmentMode::ExplicitV1,
                IsolationProfileKind::BrowserEngine,
            ),
            (
                EnvironmentMode::StrictServiceV1,
                IsolationProfileKind::LocalManagedService,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            verify_profile_e2e(dir.path(), &shared, idx, env_mode, kind, stub.addr);
        }
    }

    fn assert_home_and_claude_masks(captured_args: &Path, claude_dir: &Path) {
        let raw_args = fs::read_to_string(captured_args).unwrap();
        let claude_canon = claude_dir.canonicalize().unwrap();
        let claude_mask = format!(
            "--tmpfs\n{}\n--remount-ro\n{}",
            claude_canon.display(),
            claude_canon.display()
        );
        assert!(
            raw_args.contains(&claude_mask),
            "cwd/.claude mask missing from bwrap args:\n{raw_args}"
        );
        if let Some(home) = resolve_os_home_dir() {
            for sub in [
                ".claude",
                ".ssh",
                ".aws",
                ".gnupg",
                ".config",
                ".local/share",
            ] {
                let target = home.join(sub);
                if target.exists() && !target.is_symlink() {
                    let s = target.display().to_string();
                    assert!(
                        raw_args.contains(&s),
                        "sensitive OS home path '{s}' must be masked regardless of env_clear()"
                    );
                }
            }
        }
    }

    fn assert_eventually_exited(identity: &OsProcessIdentity, label: &str) {
        use ProcessVerification as PV;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match verify_process_identity(identity) {
                Ok(PV::Exited | PV::IdentityMismatch { .. }) => return,
                Ok(PV::Match) => {
                    assert!(
                        Instant::now() < deadline,
                        "{label} pid={} still alive after Stop",
                        identity.pid
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                other => {
                    panic!(
                        "unexpected identity verification for {label} pid={}: {other:?}",
                        identity.pid
                    );
                }
            }
        }
    }

    fn assert_proxy_suite_report(report: &serde_json::Value) {
        let suite = &report["proxy_suite"];
        for field in [
            "http_ok",
            "ssrf_blocked",
            "connect_echo",
            "read_aborted_fast",
            "write_failed_fast",
            "post_revoke_blocked",
        ] {
            assert_eq!(
                suite[field].as_bool(),
                Some(true),
                "expected {field}=true in suite={suite}"
            );
        }
    }

    #[test]
    fn t_sec_002_linux_service_env_clear_attestation_and_descendant_group_stop() {
        let dir = local_test_dir("w3a-svc-grp").unwrap();
        let rt = private_dir(&dir.path().join("rt"));
        let cwd = private_dir(&dir.path().join("cwd"));
        let data = private_dir(&dir.path().join("data"));
        let sock = private_dir(&dir.path().join("sock"));
        let claude_dir = cwd.join(".claude");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::write(claude_dir.join("secret.txt"), b"must-be-masked").unwrap();

        let bash_bin = fs::canonicalize("/bin/bash").unwrap();
        let sleep_bin = fs::canonicalize("/bin/sleep").unwrap();
        let report_path = cwd.join("desc-report.json");
        let hold_fifo = cwd.join("hold.fifo");
        assert!(
            Command::new("mkfifo")
                .arg(&hold_fifo)
                .status()
                .unwrap()
                .success()
        );

        let script = format!(
            "\"{}\" 60 &\ndesc=$!\ntrap '' TERM\nexec 3<>\"{}\"\nprintf '{{\"descendant_pid\":%s}}\\n' \"$desc\" > \"{}\"\nwait \"$desc\" || true\nread -r -u 3 || true\n",
            sleep_bin.display(),
            hold_fifo.display(),
            report_path.display(),
        );
        let spec = make_strict_bootstrap(
            &BootstrapDirs {
                runtime_dir: &rt,
                cwd: &cwd,
                data_root: &data,
                socket_dir: &sock,
            },
            LaunchSpecOpts {
                env_mode: EnvironmentMode::StrictServiceV1,
                profile_kind: IsolationProfileKind::LocalManagedService,
                resource_kind: ResourceKind::Service,
                egress_proxy_addr: None,
                program: bash_bin.display().to_string(),
                arguments: vec![String::from("-c"), script],
            },
        );

        let spec_copy = dir.path().join("svc-spec.json");
        let child_out = dir.path().join("svc-inspect.json");
        fs::write(&spec_copy, serde_json::to_vec(&spec).unwrap()).unwrap();
        let (clean_conf, _) = inspect_plan_with_env_clear(&spec_copy, &child_out);

        let wrapper = dir.path().join("bwrap-wrap-svc.sh");
        let captured_args = dir.path().join("svc.args");
        let captured_bpf = dir.path().join("svc.bpf");
        write_bwrap_wrapper(&wrapper, &captured_args, &captured_bpf);
        let probe = ScriptedBwrapProbe {
            bwrap_path: wrapper,
            outcome: SandboxProbeOutcome::Supported,
        };
        let server = Arc::new(
            ProcessHostServer::start(&spec, &probe, Box::new(OsProcessInspector), None).unwrap(),
        );
        let srv_bg = Arc::clone(&server);
        let srv_thread = thread::spawn(move || srv_bg.serve_until_shutdown());

        let report = wait_for_json_file(&report_path, "descendant pid report");
        let desc_pid = u32::try_from(report["descendant_pid"].as_u64().unwrap()).unwrap();
        let mf = HostManifest::load_private(&rt.join(HOST_MANIFEST_FILENAME)).unwrap();
        let child_pid = mf.pid.unwrap();
        let child_identity = inspect_process_identity(child_pid).unwrap();
        let desc_identity = inspect_process_identity(desc_pid).unwrap();

        let self_id = inspect_process_identity(std::process::id()).unwrap();
        let obs = attest_strict_service_launch(
            &spec,
            &self_id,
            &HostControlSecret::new(SECRET).unwrap(),
            CommandId::from_u128(0x5EC0_0401),
        )
        .unwrap();
        assert_eq!(obs.isolation_profile_digest(), clean_conf);
        assert_home_and_claude_masks(&captured_args, &claude_dir);

        let stop_obs = stop_and_shutdown(&server, &spec, vec![desc_pid]);
        srv_thread.join().unwrap().unwrap();
        assert!(stop_obs.direct_exit.is_some());
        assert!(stop_obs.group_signaled);
        assert!(stop_obs.remaining_group_pids.is_empty());
        assert!(stop_obs.detached_or_unknown_descendants.is_empty());
        assert!(stop_obs.confirmed_group_clear, "stop_obs={stop_obs:?}");
        assert_eventually_exited(&child_identity, "child");
        assert_eventually_exited(&desc_identity, "descendant");
    }

    #[test]
    fn t_sec_002_linux_sync_egress_proxy_revoke_through_process_host_bridge() {
        let http_stub = HttpStub::start();
        let echo_stub = EchoStub::start();
        let policy = unleash_platform::egress::EgressPolicy::from_urls_allowing_loopback(&[
            &format!("http://{}", http_stub.addr),
            &format!("https://{}", echo_stub.addr),
        ])
        .unwrap();
        let proxy = SyncEgressProxy::start(
            unleash_domain::RunId::from_u128(0x5EC0_0230),
            unleash_domain::LeaseId::from_u128(0x5EC0_0231),
            unleash_domain::ModelPolicy::Forbidden,
            policy,
        )
        .unwrap();

        let dir = local_test_dir("w3a-sync-proxy").unwrap();
        let rt = private_dir(&dir.path().join("rt"));
        let cwd = private_dir(&dir.path().join("cwd"));
        let data = private_dir(&dir.path().join("data"));
        let sock = private_dir(&dir.path().join("sock"));
        let prog = std::env::current_exe().unwrap().canonicalize().unwrap();

        let wrapper = dir.path().join("bwrap-wrap-sync.sh");
        let captured_args = dir.path().join("sync.args");
        let captured_bpf = dir.path().join("sync.bpf");
        write_bwrap_wrapper(&wrapper, &captured_args, &captured_bpf);

        let host_bridge_sock = rt.join("egress-bridge/proxy.sock");
        let tunnel_ready = cwd.join("tunnel.ready");
        let report_path = cwd.join("sync-report.json");
        let spec = make_strict_bootstrap(
            &BootstrapDirs {
                runtime_dir: &rt,
                cwd: &cwd,
                data_root: &data,
                socket_dir: &sock,
            },
            LaunchSpecOpts {
                env_mode: EnvironmentMode::ExplicitV1,
                profile_kind: IsolationProfileKind::WorkspaceCommand,
                resource_kind: ResourceKind::Service,
                egress_proxy_addr: Some(proxy.addr()),
                program: prog.display().to_string(),
                arguments: vec![
                    String::from("w3a_strict_child_fixture"),
                    String::from("--exact"),
                    String::from("--skip"),
                    format!("@unleash-w3a:report={}", report_path.display()),
                    String::from("--skip"),
                    format!(
                        "@unleash-w3a:host_bridge_sock={}",
                        host_bridge_sock.display()
                    ),
                    String::from("--skip"),
                    String::from("@unleash-w3a:proxy_suite=1"),
                    String::from("--skip"),
                    format!("@unleash-w3a:http_origin={}", http_stub.addr),
                    String::from("--skip"),
                    format!("@unleash-w3a:echo_origin={}", echo_stub.addr),
                    String::from("--skip"),
                    format!("@unleash-w3a:tunnel_ready={}", tunnel_ready.display()),
                ],
            },
        );

        let probe = ScriptedBwrapProbe {
            bwrap_path: wrapper,
            outcome: SandboxProbeOutcome::Supported,
        };
        let server = Arc::new(
            ProcessHostServer::start(&spec, &probe, Box::new(OsProcessInspector), None).unwrap(),
        );
        let srv_bg = Arc::clone(&server);
        let srv_thread = thread::spawn(move || srv_bg.serve_until_shutdown());

        wait_for_file(
            &tunnel_ready,
            "active CONNECT tunnel over ProcessHost bridge",
        );
        proxy.revoke();
        assert!(proxy.is_revoked());

        let report = wait_for_json_file(&report_path, "sync proxy suite report");
        assert_proxy_suite_report(&report);

        let _ = stop_and_shutdown(&server, &spec, vec![]);
        srv_thread.join().unwrap().unwrap();
        assert!(!host_bridge_sock.exists());
        proxy.shutdown();
    }

    #[test]
    fn t_sec_002_linux_real_os_backend_enforces_or_fails_closed() {
        let http_stub = HttpStub::start();
        let policy =
            unleash_platform::egress::EgressPolicy::from_urls_allowing_loopback(&[&format!(
                "http://{}",
                http_stub.addr
            )])
            .unwrap();
        let proxy = SyncEgressProxy::start(
            unleash_domain::RunId::from_u128(0x5EC0_0240),
            unleash_domain::LeaseId::from_u128(0x5EC0_0241),
            unleash_domain::ModelPolicy::Forbidden,
            policy,
        )
        .unwrap();

        let dir = local_test_dir("w3a-linux-real-os").unwrap();
        let rt_real = private_dir(&dir.path().join("rt-real"));
        let cwd = private_dir(&dir.path().join("cwd"));
        let data = private_dir(&dir.path().join("data"));
        let sock = private_dir(&dir.path().join("sock"));
        let claude_secret = cwd.join(".claude/secret.txt");
        fs::create_dir_all(claude_secret.parent().unwrap()).unwrap();
        fs::write(&claude_secret, b"blocked-by-bwrap").unwrap();

        let prog = std::env::current_exe().unwrap().canonicalize().unwrap();
        let report_path = cwd.join("real-os-report.json");
        let real_spec = make_strict_bootstrap(
            &BootstrapDirs {
                runtime_dir: &rt_real,
                cwd: &cwd,
                data_root: &data,
                socket_dir: &sock,
            },
            LaunchSpecOpts {
                env_mode: EnvironmentMode::ExplicitV1,
                profile_kind: IsolationProfileKind::WorkspaceCommand,
                resource_kind: ResourceKind::Service,
                egress_proxy_addr: Some(proxy.addr()),
                program: prog.display().to_string(),
                arguments: vec![
                    String::from("w3a_strict_child_fixture"),
                    String::from("--exact"),
                    String::from("--skip"),
                    format!("@unleash-w3a:report={}", report_path.display()),
                    String::from("--skip"),
                    String::from("@unleash-w3a:host_bridge_sock=/run/unleash/egress/proxy.sock"),
                    String::from("--skip"),
                    format!("@unleash-w3a:http_path=http://{}/real", http_stub.addr),
                    String::from("--skip"),
                    format!("@unleash-w3a:target_host={}", http_stub.addr),
                    String::from("--skip"),
                    format!("@unleash-w3a:claude_secret={}", claude_secret.display()),
                    String::from("--skip"),
                    format!("@unleash-w3a:direct_addr={}", http_stub.addr),
                ],
            },
        );
        let real_res = ProcessHostServer::start(
            &real_spec,
            &OsIsolationBackendProbe::new(),
            Box::new(OsProcessInspector),
            None,
        );
        if unleash_platform::isolation::probe_host_isolation().is_ok() {
            let server = Arc::new(real_res.unwrap());
            let srv_bg = Arc::clone(&server);
            let srv_thread = thread::spawn(move || srv_bg.serve_until_shutdown());

            let report = wait_for_json_file(&report_path, "real bwrap child report");
            assert_eq!(
                report["bridge_sock_env"].as_str(),
                Some("/run/unleash/egress/proxy.sock")
            );
            assert!(report["proxy_reply"].as_str().unwrap().contains("SYNC_OK"));
            assert_eq!(report["claude_secret_denied"].as_bool(), Some(true));
            assert_eq!(report["direct_net_denied"].as_bool(), Some(true));

            let _ = stop_and_shutdown(&server, &real_spec, vec![]);
            srv_thread.join().unwrap().unwrap();
            assert!(!rt_real.join("egress-bridge/proxy.sock").exists());
        } else {
            assert!(matches!(
                real_res,
                Err(ProcessHostError::IsolationBackendMissing { .. }
                    | ProcessHostError::IsolationObligationUnenforceable { .. })
            ));
            assert!(!rt_real.join(HOST_MANIFEST_FILENAME).exists());
        }
        proxy.shutdown();
    }
}

#[test]
fn t_audit_track_b_malformed_bootstrap_is_scrubbed_and_removed() {
    let dir = local_test_dir("w3a-malformed-bootstrap").unwrap();
    let runtime = dir.path().join("rt");
    ensure_private_rendezvous_dir(&runtime).unwrap();
    let bootstrap_path = runtime.join("bootstrap.json");
    let malformed =
        br#"{"protocol_version":"corrupt","arguments":["--token=CANARY-A02-001-MALFORMED"]"#;
    write_private_file_atomic(&bootstrap_path, malformed).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_unleash-process-host"))
        .arg("--bootstrap")
        .arg(&bootstrap_path)
        .stdin(Stdio::null())
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "malformed bootstrap.json must be rejected cleanly"
    );
    assert!(
        !bootstrap_path.exists(),
        "A02-001 violated: malformed bootstrap.json was left on disk after decode failure"
    );
}
