// SPDX-License-Identifier: Apache-2.0
// SEC-002 / T-SEC-03 / T-SEC-04 / REQ-SEC-005 / Q-05
//! Tests dédiés SEC-002 pour `unleash-process-host` :
//! - Représentation, validation et routage des profils `WorkspaceCommand`, `BrowserEngine` et
//!   `LocalManagedService` (sous `ExplicitV1 + Strict` et `StrictServiceV1`) ;
//! - Refus fail-closed du PTY+strict sous Linux ou lorsque le backend manque (zéro repli Standard) ;
//! - Câblage réel du descripteur `--seccomp <fd>` et du pont UDS<->TCP (`egress-bridge/proxy.sock`)
//!   avec vérification de sa fermeture et suppression à l'arrêt.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use unleash_domain::{
    ActionId, AuthorityGeneration, CommandId, DaemonEpoch, Fence, HostId, ProcessId,
    ProcessRunUuid, Sha256Digest, TerminalId,
};
use unleash_platform::ensure_private_rendezvous_dir;
use unleash_process_host::{
    CONTROL_SECRET_FILENAME, EnvironmentMode, FencingGate, HOST_MANIFEST_FILENAME,
    HostBootstrapSpec, HostControlSecret, IsolationMode, IsolationProfileKind,
    OsIsolationBackendProbe, OsProcessInspector, ProcessHostError, ProcessHostServer, ResourceKind,
    StrictIsolationSpec, attest_strict_service_launch, effective_environment_digest_v1,
    explicit_environment_v1, inspect_strict_service_launch_plan, probe_strict_service_confinement,
    store_control_secret,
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
    let http_path = fixture_setting("http_path").unwrap_or_else(|| String::from("/w3a-ok"));
    let target_host = fixture_setting("target_host").unwrap_or_default();

    let mut proxy_reply = String::new();
    if let Some(sock) = host_sock {
        let mut stream = UnixStream::connect(sock).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let req =
            format!("GET {http_path} HTTP/1.1\r\nHost: {target_host}\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).unwrap();
        stream.read_to_string(&mut proxy_reply).unwrap();
    }

    let report = serde_json::json!({
        "bridge_sock_env": bridge_sock_env,
        "proxy_reply": proxy_reply,
        "lang": std::env::var("LANG").unwrap_or_default(),
    });
    fs::write(report_path, serde_json::to_vec(&report).unwrap()).unwrap();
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

#[cfg(target_os = "linux")]
mod linux_strict_e2e {
    use super::*;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use std::thread;
    use std::time::Instant;

    use unleash_platform::isolation::{LinuxSeccompArch, LinuxSeccompFilter};
    use unleash_process_host::{
        HostClient, HostLaunchState, HostManifest, HostRequest, HostResponse,
        IsolationBackendProbe, SandboxProbeOutcome,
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

        let wrapper_body = format!(
            "#!/bin/bash\nset -eu\nprintf '%s\\n' \"$@\" > \"{}\"\nseccomp_fd=''\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    --seccomp) seccomp_fd=\"$2\"; shift 2 ;;\n    --setenv) export \"$2=$3\"; shift 3 ;;\n    --) shift; break ;;\n    *) shift ;;\n  esac\ndone\n[ -n \"$seccomp_fd\" ]\n/bin/cat <&\"$seccomp_fd\" > \"{}\"\nexec \"$@\"\n",
            captured_args.display(),
            captured_bpf.display(),
        );
        fs::write(&wrapper, wrapper_body).unwrap();
        fs::set_permissions(&wrapper, PermissionsExt::from_mode(0o700)).unwrap();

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
            String::from("@unleash-w3a:http_path=http://example.invalid/test"),
            String::from("--skip"),
            String::from("@unleash-w3a:target_host=example.invalid"),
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

        let deadline = Instant::now() + Duration::from_secs(10);
        while !report_path.exists() {
            assert!(
                Instant::now() < deadline,
                "child fixture report timeout ({kind:?})"
            );
            thread::sleep(Duration::from_millis(10));
        }

        let expected_bpf = LinuxSeccompFilter::for_arch(LinuxSeccompArch::for_host())
            .unwrap()
            .to_bpf_bytes();
        assert_eq!(fs::read(&captured_bpf).unwrap(), expected_bpf);

        let raw_args = fs::read_to_string(&captured_args).unwrap();
        assert!(raw_args.contains("--seccomp\n"));
        assert!(raw_args.contains("/run/unleash/egress\n"));
        assert!(raw_args.contains("--unshare-net\n"));

        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
        assert_eq!(
            report["bridge_sock_env"].as_str(),
            Some("/run/unleash/egress/proxy.sock")
        );
        assert!(report["proxy_reply"].as_str().unwrap().contains("BRIDGED"));

        let mf = HostManifest::load_private(&rt.join(HOST_MANIFEST_FILENAME)).unwrap();
        assert_eq!(mf.isolation_mode, IsolationMode::Strict);
        assert_eq!(mf.isolation_backend.as_deref(), Some("linux-bubblewrap"));
        assert!(mf.isolation_profile_digest.is_some());
        assert_eq!(mf.launch_state, HostLaunchState::Running);

        stop_and_shutdown(&server, &spec);
        srv_thread.join().unwrap().unwrap();
        assert!(
            !host_bridge_sock.exists(),
            "host bridge socket must be unlinked after Stop/Shutdown"
        );
    }

    fn stop_and_shutdown(server: &ProcessHostServer, spec: &HostBootstrapSpec) {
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
                known_descendant_pids: vec![],
            })
            .unwrap();
        assert!(matches!(stop_resp, HostResponse::StopObserved { .. }));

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
    }

    #[test]
    fn t_sec_002_linux_strict_launch_wires_seccomp_fd_and_egress_bridge_end_to_end() {
        let proxy_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let proxy_thread = thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = proxy_listener.accept() else {
                    break;
                };
                let mut req_buf = [0_u8; 512];
                let _ = stream.read(&mut req_buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nBRIDGED",
                );
            }
        });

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
            verify_profile_e2e(dir.path(), &shared, idx, env_mode, kind, proxy_addr);
        }

        // Contrôle avec le vrai OsIsolationBackendProbe sur ce conteneur/hôte.
        let rt_real = private_dir(&dir.path().join("rt-real"));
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
                egress_proxy_addr: None,
                program: String::from("/bin/true"),
                arguments: vec![],
            },
        );
        let real_res = ProcessHostServer::start(
            &real_spec,
            &OsIsolationBackendProbe::new(),
            Box::new(OsProcessInspector),
            None,
        );
        if unleash_platform::isolation::probe_host_isolation().is_ok() {
            let srv = real_res.unwrap();
            srv.request_shutdown();
            let _ = srv.serve_until_shutdown();
        } else {
            assert!(matches!(
                real_res,
                Err(ProcessHostError::IsolationBackendMissing { .. }
                    | ProcessHostError::IsolationObligationUnenforceable { .. })
            ));
            assert!(!rt_real.join(HOST_MANIFEST_FILENAME).exists());
        }

        let _ = proxy_thread.join();
    }
}
