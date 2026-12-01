// SPDX-License-Identifier: Apache-2.0
// T-F017-001 / T-F017-003 / T-F017-005 / T-F017-006 / T-F017-007 / Q-05
//! Tests d'intégration de l'isolation stricte (`Seatbelt`, `bwrap` + `--unshare-net` + `seccomp`,
//! prévol hôte), du proxy d'egress partagé (`SSRF`, allowlist, `CONNECT`, redirections `3xx`) et de
//! l'abstraction de saisie masquée de secret (`RedactedSecretInput`, `Zeroize`, `SecretPromptPort`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use bytes::Bytes;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use http::{HeaderMap, Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use unleash_domain::{LeaseId, ModelPolicy, RunId};
use unleash_platform::egress::{
    EgressAuditEvent, EgressError, EgressPolicy, EgressProxy, redact_url_for_audit,
};
use unleash_platform::isolation::{
    HostIsolationCapability, HostIsolationOs, IsolationPreflightPort, IsolationProfileKind,
    LinuxSeccompArch, LinuxSeccompFilter, StrictIsolationError, StrictIsolationSpec,
    build_linux_bwrap_plan, build_linux_bwrap_plan_for_arch, build_linux_bwrap_plan_with_context,
    build_macos_seatbelt_profile, probe_host_isolation, probe_host_isolation_with,
    render_macos_seatbelt_profile,
};
use unleash_platform::secret_prompt::{
    MAX_SECRET_PROMPT_BYTES, RedactedSecretInput, ScriptedSecretPrompt, SecretBufferOutcome,
    SecretPromptError, SecretPromptOutcome, SecretPromptPort, SecretPromptRequest,
    evaluate_tty_key_event,
};
use unleash_testkit::local_test_dir;
use zeroize::Zeroize;

fn base_strict_spec(root: &Path) -> StrictIsolationSpec {
    let work = root.join("work");
    let data = root.join("data");
    let sock = root.join("sock");
    let kc = root.join("keychains");
    let creds = root.join("creds");
    let prof = root.join("prof");
    for d in [&work, &data, &sock, &kc, &creds] {
        fs::create_dir_all(d).unwrap();
    }
    StrictIsolationSpec {
        profile_kind: IsolationProfileKind::WorkspaceCommand,
        assigned_write_roots: vec![work],
        data_root: data,
        socket_dir: sock,
        keychain_paths: vec![kc],
        declared_credential_paths: vec![creds],
        egress_proxy_addr: Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 18080))),
        extra_loopback_control_ports: vec![],
        profile_output_dir: prof,
    }
}

fn assert_rejected_by_both_backends(spec: &StrictIsolationSpec, label: &str) {
    assert!(
        build_macos_seatbelt_profile(spec).is_err(),
        "Seatbelt devrait refuser : {label}"
    );
    assert!(
        build_linux_bwrap_plan("/bin/echo", &[], &BTreeMap::new(), spec).is_err(),
        "bwrap devrait refuser : {label}"
    );
}

// T-F017-005 / REQ-SEC-001 / Q-05
#[test]
fn t_f017_macos_seatbelt_profile_is_deterministic_and_denies_sensitive_paths() {
    let dir = local_test_dir("f017-sb").unwrap();
    let mut spec = base_strict_spec(dir.path());
    spec.profile_kind = IsolationProfileKind::BrowserEngine;
    spec.extra_loopback_control_ports = vec![9515, 9222, 9515];

    let profile_a = build_macos_seatbelt_profile(&spec).unwrap();
    let profile_b = build_macos_seatbelt_profile(&spec).unwrap();
    assert_eq!(profile_a, profile_b);
    assert_eq!(
        profile_a.sbpl,
        render_macos_seatbelt_profile(&spec).unwrap()
    );
    assert_eq!(profile_a.allowed_loopback_ports, vec![9222, 9515, 18080]);

    let sbpl = &profile_a.sbpl;
    assert!(sbpl.contains("(version 1)"));
    assert!(sbpl.contains("(allow default)"));
    assert!(sbpl.contains("(deny network*)"));
    assert!(sbpl.contains("(allow network-bind (local ip \"localhost:9222\"))"));
    assert!(sbpl.contains("(allow network-inbound (local ip \"localhost:9222\"))"));
    assert!(sbpl.contains("(allow network-bind (local ip \"localhost:9515\"))"));
    assert!(sbpl.contains("(allow network-inbound (local ip \"localhost:9515\"))"));
    assert!(!sbpl.contains("(allow network-bind (local ip \"localhost:*\"))"));
    assert!(sbpl.contains("(allow network-outbound (remote ip \"localhost:9222\"))"));
    assert!(sbpl.contains("(allow network-outbound (remote ip \"localhost:9515\"))"));
    assert!(sbpl.contains("(allow network-outbound (remote ip \"localhost:18080\"))"));
    assert!(!sbpl.contains("(allow network-outbound (remote ip \"localhost:*\"))"));
    assert!(sbpl.contains("(deny file-write* (subpath \"/\"))"));
    assert!(sbpl.contains("[.][cC][lL][aA][uU][dD][eE]"));
    assert!(sbpl.contains("/Library/Keychains"));
    assert!(sbpl.contains("/System/Volumes/Data/Library/Keychains"));
    assert!(sbpl.contains("/System/Volumes/Data/Users/[^/]+/"));
    assert!(sbpl.contains("[.][sS][sS][hH]"));
    assert!(sbpl.contains("[.][aA][wW][sS]"));
    assert!(sbpl.contains(&spec.data_root.display().to_string()));
    assert!(sbpl.contains(&spec.socket_dir.display().to_string()));
    assert!(sbpl.contains(&spec.profile_output_dir.display().to_string()));

    // E8 : un WorkspaceCommand nu ne doit JAMAIS recevoir network-bind ni network-inbound.
    let ws_sbpl = render_macos_seatbelt_profile(&base_strict_spec(dir.path())).unwrap();
    assert!(ws_sbpl.contains("(deny network*)"));
    assert!(!ws_sbpl.contains("network-bind"));
    assert!(!ws_sbpl.contains("network-inbound"));
    assert!(ws_sbpl.contains("(allow network-outbound (remote ip \"localhost:18080\"))"));

    // C1 : LocalManagedService autorise bind/inbound sur localhost:* et refuse toute sortie sans proxy.
    let mut svc_spec = base_strict_spec(dir.path());
    svc_spec.profile_kind = IsolationProfileKind::LocalManagedService;
    svc_spec.egress_proxy_addr = None;
    let svc_sbpl = render_macos_seatbelt_profile(&svc_spec).unwrap();
    assert!(svc_sbpl.contains("(deny network*)"));
    assert!(svc_sbpl.contains("(allow network-bind (local ip \"localhost:*\"))"));
    assert!(svc_sbpl.contains("(allow network-inbound (local ip \"localhost:*\"))"));
    assert!(!svc_sbpl.contains("network-outbound"));

    // BrowserEngine sans ports de contrôle explicites ouvre localhost:* pour bind/inbound uniquement.
    let mut browser_wildcard_spec = base_strict_spec(dir.path());
    browser_wildcard_spec.profile_kind = IsolationProfileKind::BrowserEngine;
    let browser_wildcard = render_macos_seatbelt_profile(&browser_wildcard_spec).unwrap();
    assert!(browser_wildcard.contains("(allow network-bind (local ip \"localhost:*\"))"));
    assert!(browser_wildcard.contains("(allow network-inbound (local ip \"localhost:*\"))"));
}

// T-F017-005 / E8 / Q-05
#[test]
fn t_f017_macos_seatbelt_re_denies_claude_after_nested_worktree_and_rejects_case_variants() {
    let dir = local_test_dir("f017-sb-nested").unwrap();
    let data = dir.path().join("data");
    let wt = data.join("worktrees").join("wt-1");
    let sock = dir.path().join("sock");
    let prof = dir.path().join("prof");
    for d in [&wt, &sock] {
        fs::create_dir_all(d).unwrap();
    }

    let spec = StrictIsolationSpec {
        profile_kind: IsolationProfileKind::WorkspaceCommand,
        assigned_write_roots: vec![wt],
        data_root: data,
        socket_dir: sock,
        keychain_paths: vec![],
        declared_credential_paths: vec![],
        egress_proxy_addr: None,
        extra_loopback_control_ports: vec![],
        profile_output_dir: prof,
    };
    let sbpl = render_macos_seatbelt_profile(&spec).unwrap();
    let allow_pos = sbpl
        .find("(allow file-read*")
        .expect("nested worktree read allow expected");
    let claude_deny_after = sbpl[allow_pos..].find("[.][cC][lL][aA][uU][dD][eE]");
    assert!(
        claude_deny_after.is_some(),
        ".claude doit être ré-interdit en lecture APRÈS (allow file-read*) : {sbpl}"
    );

    let mut upper_claude = base_strict_spec(dir.path());
    upper_claude.assigned_write_roots = vec![dir.path().join(".CLAUDE/hooks")];
    assert_rejected_by_both_backends(&upper_claude, ".CLAUDE mixed case write root");

    let mut ctrl_char = base_strict_spec(dir.path());
    ctrl_char.profile_output_dir = dir.path().join("prof\x07bell");
    assert_rejected_by_both_backends(&ctrl_char, "control char in path");
}

// T-F017-001 / T-F017-005 / REQ-SEC-001 / Q-05
#[test]
fn t_f017_strict_isolation_rejects_empty_relative_traversal_claude_and_overlaps() {
    let dir = local_test_dir("f017-inv-p").unwrap();

    let mut empty_roots = base_strict_spec(dir.path());
    empty_roots.assigned_write_roots.clear();
    assert!(matches!(
        build_macos_seatbelt_profile(&empty_roots),
        Err(StrictIsolationError::ObligationUnenforceable { .. })
    ));
    assert!(matches!(
        build_linux_bwrap_plan("/bin/echo", &[], &BTreeMap::new(), &empty_roots),
        Err(StrictIsolationError::ObligationUnenforceable { .. })
    ));

    let mut relative_wr = base_strict_spec(dir.path());
    relative_wr.assigned_write_roots = vec![PathBuf::from("relative/work")];
    assert_rejected_by_both_backends(&relative_wr, "relative write root");

    let mut traversal_wr = base_strict_spec(dir.path());
    traversal_wr.assigned_write_roots = vec![dir.path().join("work/../escape")];
    assert_rejected_by_both_backends(&traversal_wr, "parent traversal");

    let mut claude_wr = base_strict_spec(dir.path());
    claude_wr.assigned_write_roots = vec![dir.path().join(".claude/hooks")];
    assert_rejected_by_both_backends(&claude_wr, ".claude write root");

    let mut claude_prof = base_strict_spec(dir.path());
    claude_prof.profile_output_dir = dir.path().join(".claude/state");
    assert_rejected_by_both_backends(&claude_prof, ".claude profile_output_dir");

    let mut prof_overlap = base_strict_spec(dir.path());
    prof_overlap.profile_output_dir = prof_overlap.assigned_write_roots[0].join("prof");
    assert_rejected_by_both_backends(&prof_overlap, "profile_output_dir inside write root");
}

// T-F017-005 / REQ-SEC-001 / Q-05
#[test]
fn t_f017_strict_isolation_rejects_invalid_proxy_ports_and_profile_roles() {
    let dir = local_test_dir("f017-inv-n").unwrap();

    let mut non_loopback_proxy = base_strict_spec(dir.path());
    non_loopback_proxy.egress_proxy_addr = Some(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
        8080,
    ));
    assert_rejected_by_both_backends(&non_loopback_proxy, "non-loopback proxy");

    let mut zero_proxy_port = base_strict_spec(dir.path());
    zero_proxy_port.egress_proxy_addr = Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
    assert_rejected_by_both_backends(&zero_proxy_port, "zero proxy port");

    let mut zero_control_port = base_strict_spec(dir.path());
    zero_control_port.profile_kind = IsolationProfileKind::BrowserEngine;
    zero_control_port.extra_loopback_control_ports = vec![0];
    assert_rejected_by_both_backends(&zero_control_port, "zero control port");

    let mut workspace_with_control_ports = base_strict_spec(dir.path());
    workspace_with_control_ports.profile_kind = IsolationProfileKind::WorkspaceCommand;
    workspace_with_control_ports.extra_loopback_control_ports = vec![9222];
    assert_rejected_by_both_backends(&workspace_with_control_ports, "control ports on workspace");

    let mut service_with_control_ports = base_strict_spec(dir.path());
    service_with_control_ports.profile_kind = IsolationProfileKind::LocalManagedService;
    service_with_control_ports.extra_loopback_control_ports = vec![9222];
    assert_rejected_by_both_backends(
        &service_with_control_ports,
        "control ports on local managed service",
    );
}

// T-F017-005 / REQ-SEC-001 / Q-05
#[test]
fn t_f017_linux_bwrap_plan_enforces_unshare_net_seccomp_and_proxy_bridge() {
    let dir = local_test_dir("f017-bwrap").unwrap();
    let mut spec = base_strict_spec(dir.path());
    spec.profile_kind = IsolationProfileKind::BrowserEngine;
    spec.extra_loopback_control_ports = vec![9515, 9222, 9515];

    let cred_file = spec.declared_credential_paths[0].join("token.json");
    fs::write(&cred_file, b"secret-token").unwrap();
    spec.declared_credential_paths.push(cred_file.clone());

    let clean_env = BTreeMap::from([
        (String::from("LANG"), String::from("C")),
        (String::from("TERM"), String::from("xterm-256color")),
    ]);

    let plan_x86 = build_linux_bwrap_plan_for_arch(
        "/usr/bin/chromedriver",
        &[String::from("--port=9515")],
        &clean_env,
        &spec,
        LinuxSeccompArch::X86_64,
    )
    .unwrap();
    let plan_arm = build_linux_bwrap_plan_for_arch(
        "/usr/bin/chromedriver",
        &[String::from("--port=9515")],
        &clean_env,
        &spec,
        LinuxSeccompArch::Aarch64,
    )
    .unwrap();

    assert!(plan_x86.bwrap_args.contains(&String::from("--unshare-all")));
    assert!(plan_x86.bwrap_args.contains(&String::from("--unshare-net")));
    assert!(plan_x86.bwrap_args.contains(&String::from("--clearenv")));
    assert!(plan_x86.bwrap_args.contains(&String::from("--ro-bind")));
    assert!(
        plan_x86
            .bwrap_args
            .windows(3)
            .any(|w| w == ["--ro-bind", "/dev/null", &cred_file.display().to_string()])
    );
    assert!(
        plan_x86
            .bwrap_args
            .windows(2)
            .any(|w| w == ["--tmpfs", &spec.data_root.display().to_string()])
    );
    assert!(
        plan_x86
            .bwrap_args
            .windows(3)
            .any(|w| w == ["--setenv", "HTTP_PROXY", "http://127.0.0.1:18080"])
    );
    assert!(
        plan_x86
            .bwrap_args
            .windows(3)
            .any(|w| { w == ["--setenv", "UNLEASH_LOOPBACK_CONTROL_PORTS", "9222,9515",] })
    );
    assert_eq!(plan_x86.allowed_loopback_control_ports, vec![9222, 9515]);

    let bridge = plan_x86.egress_bridge.as_ref().unwrap();
    assert_eq!(
        bridge.host_proxy_addr,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 18080))
    );
    assert_eq!(
        bridge.container_socket_path,
        PathBuf::from("/run/unleash/egress/proxy.sock")
    );
    assert!(plan_x86.seccomp_filter.blocked_syscalls.contains(&"ptrace"));
    assert!(plan_x86.seccomp_filter.blocked_syscalls.contains(&"bpf"));
    assert!(plan_x86.seccomp_filter.blocked_syscalls.contains(&"mount"));
    let bpf_bytes = plan_x86.seccomp_filter.to_bpf_bytes();
    assert!(!bpf_bytes.is_empty() && bpf_bytes.len().is_multiple_of(8));
    assert_ne!(
        plan_x86.seccomp_filter.digest,
        plan_arm.seccomp_filter.digest
    );
    let with_seccomp = plan_x86.args_with_seccomp_fd(9).unwrap();
    assert!(with_seccomp.windows(2).any(|w| w == ["--seccomp", "9"]));
    assert!(plan_x86.args_with_seccomp_fd(-1).is_err());

    // E7 : rejet strict programme .claude, octet nul args, '=' ou '\0' dans env.
    assert!(build_linux_bwrap_plan("/tmp/.CLAUDE/tool", &[], &clean_env, &spec).is_err());
    assert!(
        build_linux_bwrap_plan("/bin/echo", &[String::from("bad\0arg")], &clean_env, &spec)
            .is_err()
    );
    let bad_env = BTreeMap::from([(String::from("BAD=KEY"), String::from("val"))]);
    assert!(build_linux_bwrap_plan("/bin/echo", &[], &bad_env, &spec).is_err());
    assert!(LinuxSeccompFilter::for_arch(LinuxSeccompArch::X86_64).is_ok());
}

// T-F017-005 / E6 / Q-05
#[test]
fn t_f017_linux_bwrap_masks_claude_and_home_deterministically_without_symlinks() {
    let dir = local_test_dir("f017-bwrap-mask").unwrap();
    let spec = base_strict_spec(dir.path());
    let work = &spec.assigned_write_roots[0];
    let claude_in_work = work.join(".CLAUDE");
    fs::create_dir_all(&claude_in_work).unwrap();

    let fake_home = dir.path().join("home");
    let home_ssh = fake_home.join(".ssh");
    let home_claude = fake_home.join(".claude");
    let home_netrc = fake_home.join(".netrc");
    fs::create_dir_all(&home_ssh).unwrap();
    fs::create_dir_all(&home_claude).unwrap();
    fs::write(&home_netrc, b"machine api password secret").unwrap();

    let cwd_dir = dir.path().join("repo_cwd");
    let cwd_claude = cwd_dir.join(".claude");
    fs::create_dir_all(&cwd_claude).unwrap();
    fs::create_dir_all(&spec.profile_output_dir).unwrap();

    let plan_before = build_linux_bwrap_plan_with_context(
        "/bin/echo",
        &[],
        &BTreeMap::new(),
        &spec,
        LinuxSeccompArch::X86_64,
        Some(&fake_home),
        Some(&cwd_dir),
    )
    .unwrap();

    // Créer profile_output_dir/egress-bridge sur disque NE DOIT JAMAIS altérer le plan ni le digest.
    fs::create_dir_all(spec.profile_output_dir.join("egress-bridge")).unwrap();
    let plan_after = build_linux_bwrap_plan_with_context(
        "/bin/echo",
        &[],
        &BTreeMap::new(),
        &spec,
        LinuxSeccompArch::X86_64,
        Some(&fake_home),
        Some(&cwd_dir),
    )
    .unwrap();
    assert_eq!(plan_before.bwrap_args, plan_after.bwrap_args);
    assert_eq!(plan_before.profile_digest, plan_after.profile_digest);

    // Masquage $HOME et cwd/.claude avant --bind <work>
    assert!(
        plan_before
            .bwrap_args
            .windows(2)
            .any(|w| w == ["--tmpfs", &home_ssh.display().to_string()])
    );
    assert!(
        plan_before
            .bwrap_args
            .windows(3)
            .any(|w| w == ["--ro-bind", "/dev/null", &home_netrc.display().to_string()])
    );
    assert!(
        plan_before
            .bwrap_args
            .windows(2)
            .any(|w| w == ["--tmpfs", &cwd_claude.display().to_string()])
    );

    // Masquage .CLAUDE dans write_root APRÈS --bind <work> <work>
    assert_claude_masked_after_bind(&plan_before.bwrap_args, work, &claude_in_work);

    #[cfg(unix)]
    assert_bwrap_rejects_claude_symlink(
        dir.path(),
        work,
        &claude_in_work,
        &spec,
        &fake_home,
        &cwd_dir,
    );
}

fn assert_claude_masked_after_bind(bwrap_args: &[String], work: &Path, claude_in_work: &Path) {
    let bind_idx = bwrap_args
        .windows(3)
        .position(|w| {
            let s = work.display().to_string();
            w[0] == "--bind" && w[1] == s && w[2] == s
        })
        .expect("--bind work root present");
    let claude_tmpfs_idx = bwrap_args
        .windows(2)
        .position(|w| w == ["--tmpfs", &claude_in_work.display().to_string()])
        .expect(".CLAUDE tmpfs mask expected");
    assert!(claude_tmpfs_idx > bind_idx);
    assert!(
        bwrap_args
            .windows(2)
            .any(|w| w == ["--remount-ro", &claude_in_work.display().to_string()])
    );
}

#[cfg(unix)]
fn assert_bwrap_rejects_claude_symlink(
    root: &Path,
    work: &Path,
    claude_in_work: &Path,
    spec: &StrictIsolationSpec,
    fake_home: &Path,
    cwd_dir: &Path,
) {
    fs::remove_dir_all(claude_in_work).unwrap();
    let outside = root.join("outside-target");
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, work.join(".claude")).unwrap();
    assert!(matches!(
        build_linux_bwrap_plan_with_context(
            "/bin/echo",
            &[],
            &BTreeMap::new(),
            spec,
            LinuxSeccompArch::X86_64,
            Some(fake_home),
            Some(cwd_dir),
        ),
        Err(StrictIsolationError::ObligationUnenforceable { .. })
    ));
}

struct StubPreflight {
    os: HostIsolationOs,
    outcome: Result<String, StrictIsolationError>,
}

impl IsolationPreflightPort for StubPreflight {
    fn target_os(&self) -> HostIsolationOs {
        self.os
    }

    fn preflight_macos_seatbelt(
        &self,
        _sandbox_exec: &Path,
    ) -> Result<String, StrictIsolationError> {
        self.outcome.clone()
    }

    fn preflight_linux_bwrap(&self, _bwrap: &Path) -> Result<String, StrictIsolationError> {
        self.outcome.clone()
    }
}

// T-F017-005 / REQ-SEC-005 / Q-05
#[test]
fn t_f017_host_isolation_preflight_is_fail_closed() {
    let missing_preflight = StubPreflight {
        os: HostIsolationOs::Linux,
        outcome: Err(StrictIsolationError::StrictIsolationUnavailable {
            backend: String::from("linux-bubblewrap"),
            reason: String::from("binaire '/usr/bin/bwrap' absent"),
            backend_missing: true,
            remediation: String::from("Installer bubblewrap"),
        }),
    };
    assert!(matches!(
        probe_host_isolation_with(&missing_preflight),
        Err(StrictIsolationError::StrictIsolationUnavailable {
            backend_missing: true,
            ..
        })
    ));

    let failed_userns = StubPreflight {
        os: HostIsolationOs::Linux,
        outcome: Err(StrictIsolationError::StrictIsolationUnavailable {
            backend: String::from("linux-bubblewrap"),
            reason: String::from("userns refusé dans conteneur"),
            backend_missing: false,
            remediation: String::from("Activer userns"),
        }),
    };
    assert!(matches!(
        probe_host_isolation_with(&failed_userns),
        Err(StrictIsolationError::StrictIsolationUnavailable {
            backend_missing: false,
            ..
        })
    ));

    let unsupported = StubPreflight {
        os: HostIsolationOs::Unsupported,
        outcome: Ok(String::from("ignored")),
    };
    assert!(matches!(
        probe_host_isolation_with(&unsupported),
        Err(StrictIsolationError::StrictIsolationUnavailable { .. })
    ));

    let ok_preflight = StubPreflight {
        os: HostIsolationOs::MacOs,
        outcome: Ok(String::from("macos-seatbelt-v1")),
    };
    let report = probe_host_isolation_with(&ok_preflight).unwrap();
    assert_eq!(report.backend_name, "macos-seatbelt");
    assert!(
        report
            .supported_capabilities
            .contains(&HostIsolationCapability::FilesystemWriteScoping)
    );
    assert!(
        report
            .supported_capabilities
            .contains(&HostIsolationCapability::SubprocessInheritance)
    );

    match probe_host_isolation() {
        Ok(real) => {
            assert!(!real.backend_name.is_empty());
            assert!(!real.supported_capabilities.is_empty());
        }
        Err(StrictIsolationError::StrictIsolationUnavailable {
            reason,
            remediation,
            ..
        }) => {
            assert!(!reason.is_empty() && !remediation.is_empty());
        }
        Err(other) => panic!("erreur inattendue du prévol réel : {other:?}"),
    }
}

async fn send_proxy_http(proxy_addr: SocketAddr, uri: &str) -> (StatusCode, Option<String>) {
    let stream = TcpStream::connect(proxy_addr).await.unwrap();
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Empty::<Bytes>::new())
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    let status = resp.status();
    let reason = resp
        .headers()
        .get("x-unleash-egress-blocked")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let _ = resp.into_body().collect().await;
    (status, reason)
}

async fn start_dummy_http_server(redirect_to: Option<String>) -> (SocketAddr, JoinSet<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut set = JoinSet::new();
    set.spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let redir = redirect_to.clone();
            tokio::spawn(async move {
                let svc = service_fn(move |_req: Request<Incoming>| {
                    let target = redir.clone();
                    async move {
                        let mut resp = http::Response::new(Empty::<Bytes>::new());
                        if let Some(loc) = target {
                            *resp.status_mut() = StatusCode::FOUND;
                            resp.headers_mut()
                                .insert(http::header::LOCATION, loc.parse().unwrap());
                        } else {
                            *resp.status_mut() = StatusCode::OK;
                        }
                        Ok::<_, std::convert::Infallible>(resp)
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    (addr, set)
}

// T-F017-006 / T-F017-007 / REQ-SEC-006 / REQ-SEC-007 / Q-05
#[test]
fn t_f017_egress_policy_blocks_all_ssrf_targets_by_default() {
    for ssrf_url in [
        "http://127.0.0.1:8080",
        "http://localhost:8080",
        "http://[::1]:8080",
        "http://10.0.0.1:8080",
        "http://172.16.0.5:8080",
        "http://192.168.1.10:8080",
        "http://100.64.0.1:8080",
        "http://169.254.169.254/latest/meta-data",
        "http://0.0.0.0:8080",
        "http://[::ffff:127.0.0.1]:8080",
        "http://[fe80::1]:8080",
        "http://[fd00:ec2::254]/latest",
        "http://metadata.google.internal/computeMetadata/v1",
        "http://metadata.goog/",
        "http://[64:ff9b:1::1]:443",
        "http://[::ffff:0:127.0.0.1]:80",
        "http://[2002:0a00:0001::1]:443",
        "http://[fec0::1]:80",
    ] {
        assert!(
            matches!(
                EgressPolicy::from_urls(&[ssrf_url]),
                Err(EgressError::EgressBlocked { .. })
            ),
            "SSRF non bloquée : {ssrf_url}"
        );
    }

    let public_policy = EgressPolicy::from_urls(&["https://api.example.com"]).unwrap();
    assert!(
        public_policy
            .check_origin("https://api.example.com:443", ModelPolicy::Forbidden)
            .is_ok()
    );

    // E1 : from_host_ports avec port par défaut :443 doit fonctionner.
    let hp_policy = EgressPolicy::from_host_ports(&["api.anthropic.com:443"]).unwrap();
    assert!(
        hp_policy
            .check_origin("https://api.anthropic.com:443", ModelPolicy::Forbidden)
            .is_ok()
    );

    // B3 + B6 : rédaction userinfo/query/fragment + serde(deny_unknown_fields).
    let redacted =
        redact_url_for_audit("https://user:secret_pw@api.example.com:8443/v1?api_key=XYZ#frag");
    assert_eq!(redacted, "https://[REDACTED]@api.example.com:8443/v1");
    assert!(!redacted.contains("secret_pw") && !redacted.contains("XYZ"));

    let bad_policy_json = r#"{
        "allowed_origins": [],
        "model_canary_origins": [],
        "block_redirects_outside_mandate": true,
        "unexpected": true
    }"#;
    assert!(serde_json::from_str::<EgressPolicy>(bad_policy_json).is_err());

    let bad_audit_json = r#"{
        "sequence": 1,
        "method": "GET",
        "target_url": "https://example.com/",
        "resolved_origin": "https://example.com:443",
        "allowed": true,
        "reason": "allowed",
        "redirect_target_origin": null,
        "unexpected": 42
    }"#;
    assert!(serde_json::from_str::<EgressAuditEvent>(bad_audit_json).is_err());
}

async fn start_header_capturing_server() -> (
    SocketAddr,
    std::sync::Arc<std::sync::Mutex<Vec<HeaderMap>>>,
    JoinSet<()>,
) {
    let captured_headers: std::sync::Arc<std::sync::Mutex<Vec<HeaderMap>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = listener.local_addr().unwrap();
    let cap_clone = std::sync::Arc::clone(&captured_headers);
    let mut server_tasks = JoinSet::new();
    server_tasks.spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let cap = std::sync::Arc::clone(&cap_clone);
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| {
                    let cap_inner = std::sync::Arc::clone(&cap);
                    async move {
                        let path = req.uri().path().to_owned();
                        cap_inner.lock().unwrap().push(req.headers().clone());
                        let mut resp = http::Response::new(Empty::<Bytes>::new());
                        if path == "/not-modified" {
                            *resp.status_mut() = StatusCode::NOT_MODIFIED;
                            resp.headers_mut().insert(
                                http::header::LOCATION,
                                "https://evil.example.net/other".parse().unwrap(),
                            );
                        } else {
                            *resp.status_mut() = StatusCode::OK;
                        }
                        Ok::<_, std::convert::Infallible>(resp)
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    (upstream_addr, captured_headers, server_tasks)
}

// T-F017-006 / E1 / E2 / E3 / E9 / B3 : Host validation, 304 non-redirect, stripping Proxy-Authorization, redaction & alive flag.
#[tokio::test]
async fn t_f017_egress_proxy_enforces_host_header_stripping_304_redaction_and_liveness() {
    let (upstream_addr, captured_headers, mut server_tasks) = start_header_capturing_server().await;
    let allowed_origin = format!("http://{upstream_addr}");
    let policy = EgressPolicy::from_urls_allowing_loopback(&[&allowed_origin]).unwrap();
    let proxy = EgressProxy::start(
        RunId::from_u128(2026),
        LeaseId::from_u128(2027),
        ModelPolicy::Forbidden,
        policy,
    )
    .await
    .unwrap();
    let binding = proxy.binding_proof();
    assert!(binding.is_active());

    let stream = TcpStream::connect(proxy.addr()).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let req_ok = Request::builder()
        .method("GET")
        .uri(format!("{allowed_origin}/ok?x=1"))
        .header("proxy-authorization", "Basic dXNlcjpzZWNyZXQ=")
        .header("proxy-connection", "keep-alive")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let resp_ok = sender.send_request(req_ok).await.unwrap();
    assert_eq!(resp_ok.status(), StatusCode::OK);
    let _ = resp_ok.into_body().collect().await;

    {
        let hdrs = captured_headers.lock().unwrap();
        assert_eq!(hdrs.len(), 1);
        assert!(hdrs[0].get("proxy-authorization").is_none());
        assert!(hdrs[0].get("proxy-connection").is_none());
        assert_eq!(
            hdrs[0]
                .get(http::header::HOST)
                .and_then(|v| v.to_str().ok()),
            Some(upstream_addr.to_string().as_str())
        );
    }

    let (st_304, _) =
        send_proxy_http(proxy.addr(), &format!("{allowed_origin}/not-modified")).await;
    assert_eq!(st_304, StatusCode::NOT_MODIFIED);

    let (st_sec, _) = send_proxy_http(
        proxy.addr(),
        &format!("http://alice:TOP_SECRET_PW@{upstream_addr}/p?api_key=XYZ_CANARY#frag"),
    )
    .await;
    assert_eq!(st_sec, StatusCode::FORBIDDEN);
    let events_dump = format!("{:?}", proxy.audit_events());
    assert!(!events_dump.contains("TOP_SECRET_PW"));
    assert!(!events_dump.contains("XYZ_CANARY"));
    assert!(events_dump.contains("[REDACTED]@"));

    assert_host_header_rejections(proxy.addr(), &mut sender, &allowed_origin, upstream_addr).await;

    drop(sender);
    proxy.shutdown().await;
    assert!(!binding.is_active());
    server_tasks.shutdown().await;
}

async fn assert_host_header_rejections(
    proxy_addr: SocketAddr,
    sender: &mut hyper::client::conn::http1::SendRequest<Empty<Bytes>>,
    allowed_origin: &str,
    upstream_addr: SocketAddr,
) {
    let req_mismatch = Request::builder()
        .method("GET")
        .uri(format!("{allowed_origin}/ok"))
        .header("host", "evil.example.com")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let resp_mismatch = sender.send_request(req_mismatch).await.unwrap();
    assert_eq!(resp_mismatch.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        resp_mismatch
            .headers()
            .get("x-unleash-egress-blocked")
            .and_then(|v| v.to_str().ok()),
        Some("host_uri_mismatch")
    );
    let _ = resp_mismatch.into_body().collect().await;

    let mut raw_sock = TcpStream::connect(proxy_addr).await.unwrap();
    let raw_http = format!(
        "GET {allowed_origin}/ok HTTP/1.1\r\nHost: {upstream_addr}\r\nHost: {upstream_addr}\r\nConnection: close\r\n\r\n"
    );
    raw_sock.write_all(raw_http.as_bytes()).await.unwrap();
    let mut raw_resp = String::new();
    raw_sock.read_to_string(&mut raw_resp).await.unwrap();
    assert!(raw_resp.starts_with("HTTP/1.1 403"));
    assert!(raw_resp.contains("multiple_host_headers"));
}

// T-F017-006 / T-F017-007 / REQ-SEC-006 / REQ-SEC-007 / Q-05
#[tokio::test]
async fn t_f017_egress_proxy_blocks_ssrf_redirects_and_revoked_mandate() {
    let (evil_addr, mut evil_tasks) = start_dummy_http_server(None).await;
    let evil_url = format!("http://{evil_addr}/steal");
    let (allowed_addr, mut allowed_tasks) = start_dummy_http_server(Some(evil_url.clone())).await;
    let allowed_origin = format!("http://{allowed_addr}");

    let mut policy = EgressPolicy::from_urls_allowing_loopback(&[&allowed_origin]).unwrap();
    policy
        .add_model_canary_url("https://api.openai.com")
        .unwrap();

    let proxy = EgressProxy::start(
        RunId::from_u128(1706),
        LeaseId::from_u128(1707),
        ModelPolicy::Forbidden,
        policy,
    )
    .await
    .unwrap();
    assert!(!proxy.is_revoked());
    assert!(proxy.binding_proof().is_active());

    let (redir_status, redir_reason) =
        send_proxy_http(proxy.addr(), &format!("{allowed_origin}/redirect")).await;
    assert_eq!(redir_status, StatusCode::FORBIDDEN);
    assert_eq!(redir_reason.as_deref(), Some("redirect_origin_denied"));

    for blocked in [
        "http://169.254.169.254/latest/meta-data",
        "http://10.1.2.3:8080/internal",
        "http://[::ffff:127.0.0.1]:80/loopback-mapped",
        &evil_url,
    ] {
        let (st, _) = send_proxy_http(proxy.addr(), blocked).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "cible non bloquée : {blocked}");
    }

    proxy.revoke();
    assert!(proxy.is_revoked());
    assert!(!proxy.binding_proof().is_active());
    let (revoked_st, revoked_reason) =
        send_proxy_http(proxy.addr(), &format!("{allowed_origin}/ok")).await;
    assert_eq!(revoked_st, StatusCode::FORBIDDEN);
    assert_eq!(revoked_reason.as_deref(), Some("mandate_revoked"));

    proxy.shutdown().await;
    allowed_tasks.shutdown().await;
    evil_tasks.shutdown().await;
}

// T-F017-006 / REQ-SEC-006 / Q-05
#[tokio::test]
async fn t_f017_egress_proxy_connect_allows_mandate_and_denies_unlisted() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_addr = listener.local_addr().unwrap();
    let mut echo_tasks = JoinSet::new();
    echo_tasks.spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0_u8; 4];
            if sock.read_exact(&mut buf).await.is_ok() {
                let _ = sock.write_all(&buf).await;
            }
        }
    });

    let policy =
        EgressPolicy::from_urls_allowing_loopback(&[&format!("https://{echo_addr}")]).unwrap();
    let proxy = EgressProxy::start(
        RunId::from_u128(1708),
        LeaseId::from_u128(1709),
        ModelPolicy::Forbidden,
        policy,
    )
    .await
    .unwrap();

    let stream = TcpStream::connect(proxy.addr()).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.with_upgrades().await;
    });

    // CONNECT avec Host discordant -> 403 host_uri_mismatch (avant upgrade)
    let bad_host_connect = Request::builder()
        .method("CONNECT")
        .uri(echo_addr.to_string())
        .header("host", "evil.example.com:443")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let bad_host_resp = sender.send_request(bad_host_connect).await.unwrap();
    assert_eq!(bad_host_resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        bad_host_resp
            .headers()
            .get("x-unleash-egress-blocked")
            .and_then(|v| v.to_str().ok()),
        Some("host_uri_mismatch")
    );
    let _ = bad_host_resp.into_body().collect().await;

    // CONNECT vers hôte SSRF ou hors mandat -> 403
    let denied_connect = Request::builder()
        .method("CONNECT")
        .uri("169.254.169.254:443")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let denied_resp = sender.send_request(denied_connect).await.unwrap();
    assert_eq!(denied_resp.status(), StatusCode::FORBIDDEN);
    let _ = denied_resp.into_body().collect().await;

    let ok_connect = Request::builder()
        .method("CONNECT")
        .uri(echo_addr.to_string())
        .header("host", echo_addr.to_string())
        .body(Empty::<Bytes>::new())
        .unwrap();
    let resp = sender.send_request(ok_connect).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut tunnel = TokioIo::new(hyper::upgrade::on(resp).await.unwrap());
    tunnel.write_all(b"pong").await.unwrap();
    let mut buf = [0_u8; 4];
    tunnel.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"pong");
    drop(tunnel);
    drop(sender);

    proxy.shutdown().await;
    echo_tasks.shutdown().await;
}

// T-F017-003 / REQ-SEC-003
#[test]
fn t_f017_secret_prompt_redacts_zeroizes_and_supports_scripted_begin_secret_import() {
    const CANARY: &str = "sk-unleash-prompt-canary-778899";

    let mut input = RedactedSecretInput::new(CANARY);
    assert!(!format!("{input:?}").contains(CANARY));
    assert!(!format!("{input}").contains(CANARY));
    assert_eq!(input.expose_for_vault(), CANARY);
    input.zeroize();
    assert!(input.is_empty() || input.expose_for_vault() != CANARY);

    let scripted = ScriptedSecretPrompt::new();
    scripted.push_secret(CANARY);
    scripted.push_cancelled();
    scripted.push_no_tty();
    assert!(!format!("{scripted:?}").contains(CANARY));

    let req = SecretPromptRequest::new("Clé API OpenAI", "BeginSecretImport:openai");
    let first = scripted.prompt_masked_secret(&req).unwrap();
    assert!(!format!("{first:?}").contains(CANARY));
    match first {
        SecretPromptOutcome::Submitted(val) => assert_eq!(val.expose_for_vault(), CANARY),
        other => panic!("attendu Submitted, reçu {other:?}"),
    }
    assert!(matches!(
        scripted.prompt_masked_secret(&req).unwrap(),
        SecretPromptOutcome::Cancelled
    ));
    assert!(matches!(
        scripted.prompt_masked_secret(&req).unwrap(),
        SecretPromptOutcome::NoInteractiveTty
    ));
    assert_eq!(scripted.recorded_requests().len(), 3);
}

// T-F017-003 / REQ-SEC-003
#[test]
fn t_f017_tty_secret_buffer_handles_backspace_cancel_empty_and_overflow() {
    let mut tty_buf = String::from("abc");
    assert_eq!(
        evaluate_tty_key_event(
            &mut tty_buf,
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
            16,
            false
        ),
        SecretBufferOutcome::Continue
    );
    assert_eq!(tty_buf, "ab");

    assert_eq!(
        evaluate_tty_key_event(
            &mut tty_buf,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            16,
            false
        ),
        SecretBufferOutcome::Cancelled
    );
    assert!(tty_buf.is_empty());

    assert_eq!(
        evaluate_tty_key_event(
            &mut tty_buf,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            16,
            false
        ),
        SecretBufferOutcome::EmptyRejected
    );

    tty_buf.push_str("1234");
    assert_eq!(
        evaluate_tty_key_event(
            &mut tty_buf,
            KeyEvent::new(KeyCode::Char('5'), KeyModifiers::NONE),
            4,
            false
        ),
        SecretBufferOutcome::TooLong
    );
    assert!(tty_buf.is_empty());

    let release = KeyEvent {
        code: KeyCode::Char('x'),
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Release,
        state: crossterm::event::KeyEventState::NONE,
    };
    assert_eq!(
        evaluate_tty_key_event(&mut tty_buf, release, 16, false),
        SecretBufferOutcome::Continue
    );
    assert!(tty_buf.is_empty());

    // E10 : plafond supérieur MAX_SECRET_PROMPT_BYTES appliqué par validate().
    assert!(matches!(
        SecretPromptRequest::new("Clé", "BeginSecretImport:openai")
            .with_max_bytes(MAX_SECRET_PROMPT_BYTES + 1)
            .validate(),
        Err(SecretPromptError::InvalidRequest { .. })
    ));
}
