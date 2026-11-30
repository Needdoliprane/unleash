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
use std::path::{Path, PathBuf};

use bytes::Bytes;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use unleash_domain::{LeaseId, ModelPolicy, RunId};
use unleash_platform::egress::{EgressError, EgressPolicy, EgressProxy};
use unleash_platform::isolation::{
    HostIsolationCapability, HostIsolationOs, IsolationPreflightPort, IsolationProfileKind,
    LinuxSeccompArch, StrictIsolationError, StrictIsolationSpec, build_linux_bwrap_plan,
    build_linux_bwrap_plan_for_arch, build_macos_seatbelt_profile, probe_host_isolation,
    probe_host_isolation_with, render_macos_seatbelt_profile,
};
use unleash_platform::secret_prompt::{
    RedactedSecretInput, ScriptedSecretPrompt, SecretBufferOutcome, SecretPromptOutcome,
    SecretPromptPort, SecretPromptRequest, evaluate_tty_key_event,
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
    assert_eq!(profile_a.sbpl, render_macos_seatbelt_profile(&spec).unwrap());
    assert_eq!(profile_a.allowed_loopback_ports, vec![9222, 9515, 18080]);

    let sbpl = &profile_a.sbpl;
    assert!(sbpl.contains("(version 1)"));
    assert!(sbpl.contains("(allow default)"));
    assert!(sbpl.contains("(deny network*)"));
    assert!(sbpl.contains("(allow network-bind (local ip \"localhost:*\"))"));
    assert!(sbpl.contains("(allow network-inbound (local ip \"localhost:*\"))"));
    assert!(sbpl.contains("(allow network-outbound (remote ip \"localhost:9222\"))"));
    assert!(sbpl.contains("(allow network-outbound (remote ip \"localhost:9515\"))"));
    assert!(sbpl.contains("(allow network-outbound (remote ip \"localhost:18080\"))"));
    assert!(!sbpl.contains("(allow network-outbound (remote ip \"localhost:*\"))"));
    assert!(sbpl.contains("(deny file-write* (subpath \"/\"))"));
    assert!(sbpl.contains("/.claude"));
    assert!(sbpl.contains("/Library/Keychains"));
    assert!(sbpl.contains("Library/Keychains"));
    assert!(sbpl.contains(".ssh"));
    assert!(sbpl.contains(".aws"));
    assert!(sbpl.contains(&spec.data_root.display().to_string()));
    assert!(sbpl.contains(&spec.socket_dir.display().to_string()));
    assert!(sbpl.contains(&spec.profile_output_dir.display().to_string()));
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
    non_loopback_proxy.egress_proxy_addr =
        Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), 8080));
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
    assert!(plan_x86.bwrap_args.windows(3).any(|w| {
        w == [
            "--setenv",
            "UNLEASH_LOOPBACK_CONTROL_PORTS",
            "9222,9515",
        ]
    }));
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
    assert!(!bpf_bytes.is_empty() && bpf_bytes.len() % 8 == 0);
    assert_ne!(
        plan_x86.seccomp_filter.digest,
        plan_arm.seccomp_filter.digest
    );
    let with_seccomp = plan_x86.args_with_seccomp_fd(9);
    assert!(with_seccomp.windows(2).any(|w| w == ["--seccomp", "9"]));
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
}

// T-F017-006 / T-F017-007 / REQ-SEC-006 / REQ-SEC-007 / Q-05
#[tokio::test]
async fn t_f017_egress_proxy_blocks_ssrf_redirects_and_revoked_mandate() {
    let (evil_addr, evil_tasks) = start_dummy_http_server(None).await;
    let evil_url = format!("http://{evil_addr}/steal");
    let (allowed_addr, allowed_tasks) = start_dummy_http_server(Some(evil_url.clone())).await;
    let allowed_origin = format!("http://{allowed_addr}");

    let mut policy = EgressPolicy::from_urls_allowing_loopback(&[&allowed_origin]).unwrap();
    policy.add_model_canary_url("https://api.openai.com").unwrap();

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
    let ok_connect = Request::builder()
        .method("CONNECT")
        .uri(echo_addr.to_string())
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

    // CONNECT vers hôte SSRF ou hors mandat -> 403
    let denied_connect = Request::builder()
        .method("CONNECT")
        .uri("169.254.169.254:443")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let denied_resp = sender.send_request(denied_connect).await.unwrap();
    assert_eq!(denied_resp.status(), StatusCode::FORBIDDEN);
    let _ = denied_resp.into_body().collect().await;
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
}
