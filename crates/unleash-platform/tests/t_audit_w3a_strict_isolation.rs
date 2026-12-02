// SPDX-License-Identifier: Apache-2.0
// SEC-002 / T-F017-005 / T-F017-006 / REQ-SEC-005 / REQ-SEC-006 / Q-05
//! Tests dédiés SEC-002 pour `unleash-platform` :
//! - Révocation immédiate des tunnels `CONNECT` et connexions keep-alive sur `EgressProxy::revoke()` ;
//! - Pont UDS<->TCP (`EgressUnixBridge` & `SyncEgressUnixBridge`) avec annulation immédiate et nettoyage ;
//! - Montage `--bind <host_bridge_dir> /run/unleash/egress`, env `UNLEASH_EGRESS_BRIDGE_SOCK`,
//!   transmission réelle du descripteur `--seccomp <fd>` et prévol `bwrap + --seccomp`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;
use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio::task::JoinSet;
use unleash_domain::{LeaseId, ModelPolicy, RunId};
use unleash_platform::egress::{EgressPolicy, EgressProxy, SyncEgressUnixBridge};
use unleash_platform::isolation::{
    HostIsolationOs, IsolationPreflightPort, IsolationProfileKind, LinuxSeccompArch,
    LinuxSeccompFilter, OsIsolationPreflight, SeccompBpfPipe, StrictIsolationError,
    StrictIsolationSpec, build_linux_bwrap_plan_for_arch, probe_host_isolation,
};
use unleash_platform::validate_socket_file;
use unleash_testkit::local_test_dir;

async fn start_hold_echo_server() -> (SocketAddr, JoinSet<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut set = JoinSet::new();
    set.spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0_u8; 64];
                loop {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if sock.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });
    (addr, set)
}

async fn start_ok_http_server() -> (SocketAddr, JoinSet<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut set = JoinSet::new();
    set.spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let svc = service_fn(|_req: Request<Incoming>| async move {
                    Ok::<_, std::convert::Infallible>(http::Response::new(Empty::<Bytes>::new()))
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    (addr, set)
}

async fn open_connect_tunnel<S>(
    io: S,
    target_addr: SocketAddr,
    tag: &[u8],
) -> TokioIo<hyper::upgrade::Upgraded>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.with_upgrades().await;
    });
    let connect_req = Request::builder()
        .method("CONNECT")
        .uri(target_addr.to_string())
        .header("host", target_addr.to_string())
        .body(Empty::<Bytes>::new())
        .unwrap();
    let connect_resp = sender.send_request(connect_req).await.unwrap();
    assert_eq!(connect_resp.status(), StatusCode::OK);
    let mut tunnel = TokioIo::new(hyper::upgrade::on(connect_resp).await.unwrap());
    tunnel.write_all(tag).await.unwrap();
    let mut pong = vec![0_u8; tag.len()];
    tunnel.read_exact(&mut pong).await.unwrap();
    assert_eq!(pong, tag);
    tunnel
}

async fn send_http_get<S>(io: S, uri: &str) -> (StatusCode, Option<String>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io))
        .await
        .unwrap();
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

#[tokio::test]
async fn t_sec_002_egress_revoke_immediately_aborts_open_connect_tunnel_and_keepalive() {
    let (echo_addr, mut echo_tasks) = start_hold_echo_server().await;
    let (http_addr, mut http_tasks) = start_ok_http_server().await;
    let policy = EgressPolicy::from_urls_allowing_loopback(&[
        &format!("https://{echo_addr}"),
        &format!("http://{http_addr}"),
    ])
    .unwrap();
    let proxy = EgressProxy::start(
        RunId::from_u128(0x5EC0_0201),
        LeaseId::from_u128(0x5EC0_0202),
        ModelPolicy::Forbidden,
        policy,
    )
    .await
    .unwrap();

    // 1. Tunnel CONNECT actif.
    let stream_connect = TcpStream::connect(proxy.addr()).await.unwrap();
    let mut tunnel = open_connect_tunnel(stream_connect, echo_addr, b"ping").await;

    // 2. Connexion HTTP keep-alive ouverte après une première requête OK.
    let stream_http = TcpStream::connect(proxy.addr()).await.unwrap();
    let (mut sender_http, conn_http) =
        hyper::client::conn::http1::handshake(TokioIo::new(stream_http))
            .await
            .unwrap();
    let conn_http_handle = tokio::spawn(conn_http);
    let ok_req = Request::builder()
        .method("GET")
        .uri(format!("http://{http_addr}/ok"))
        .body(Empty::<Bytes>::new())
        .unwrap();
    let ok_resp = sender_http.send_request(ok_req).await.unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let _ = ok_resp.into_body().collect().await;

    // 3. Révocation : tunnel CONNECT et keep-alive doivent couper immédiatement (< 2 s).
    proxy.revoke();
    assert!(proxy.is_revoked());
    assert!(!proxy.binding_proof().is_active());

    let mut eof_buf = [0_u8; 8];
    let tunnel_closed = tokio::time::timeout(Duration::from_secs(2), tunnel.read(&mut eof_buf))
        .await
        .expect("CONNECT tunnel must terminate immediately on revoke()");
    assert!(matches!(tunnel_closed, Ok(0) | Err(_)));
    let keepalive_closed = tokio::time::timeout(Duration::from_secs(2), conn_http_handle)
        .await
        .expect("keep-alive connection must terminate immediately on revoke()");
    assert!(keepalive_closed.is_ok());

    // 4. Nouvelle requête après revoke() -> 403 mandate_revoked.
    let fresh = TcpStream::connect(proxy.addr()).await.unwrap();
    let (status, reason) = send_http_get(fresh, &format!("http://{http_addr}/after-revoke")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(reason.as_deref(), Some("mandate_revoked"));

    proxy.shutdown().await;
    echo_tasks.shutdown().await;
    http_tasks.shutdown().await;
}

#[tokio::test]
async fn t_sec_002_egress_unix_bridge_relays_http_and_connect_and_aborts_on_revoke() {
    let dir = local_test_dir("w3a-uds").unwrap();
    let sock_path = dir.path().join("egress-bridge/proxy.sock");

    let (echo_addr, mut echo_tasks) = start_hold_echo_server().await;
    let (http_addr, mut http_tasks) = start_ok_http_server().await;
    let policy = EgressPolicy::from_urls_allowing_loopback(&[
        &format!("https://{echo_addr}"),
        &format!("http://{http_addr}"),
    ])
    .unwrap();
    let proxy = EgressProxy::start(
        RunId::from_u128(0x5EC0_0203),
        LeaseId::from_u128(0x5EC0_0204),
        ModelPolicy::Forbidden,
        policy,
    )
    .await
    .unwrap();

    let bridge = proxy.start_unix_bridge(&sock_path).unwrap();
    validate_socket_file(&sock_path).unwrap();

    // 1. Requête HTTP autorisée + blocage SSRF via UDS.
    let uds_ok = UnixStream::connect(&sock_path).await.unwrap();
    let (status_ok, _) = send_http_get(uds_ok, &format!("http://{http_addr}/via-uds")).await;
    assert_eq!(status_ok, StatusCode::OK);
    let uds_ssrf = UnixStream::connect(&sock_path).await.unwrap();
    let (status_ssrf, _) = send_http_get(uds_ssrf, "http://169.254.169.254/latest/meta-data").await;
    assert_eq!(status_ssrf, StatusCode::FORBIDDEN);

    // 2. Tunnel CONNECT actif via UDS, puis coupure bidirectionnelle immédiate sur proxy.revoke().
    let uds_connect = UnixStream::connect(&sock_path).await.unwrap();
    let mut uds_tunnel = open_connect_tunnel(uds_connect, echo_addr, b"udsp").await;
    proxy.revoke();
    let mut eof = [0_u8; 8];
    let closed = tokio::time::timeout(Duration::from_secs(2), uds_tunnel.read(&mut eof))
        .await
        .expect("UDS-relayed CONNECT tunnel must abort immediately on revoke()");
    assert!(matches!(closed, Ok(0) | Err(_)));
    let write_after_revoke = tokio::time::timeout(Duration::from_secs(2), async {
        uds_tunnel.write_all(b"after-revoke").await?;
        uds_tunnel.flush().await
    })
    .await
    .expect("write after revoke on UDS tunnel must fail immediately without hang");
    assert!(
        write_after_revoke.is_err(),
        "expected EPIPE/closed after bidirectional teardown on revoke()"
    );

    // 3. Nouvelle requête via UDS après revoke() -> 403 mandate_revoked.
    let uds_after = UnixStream::connect(&sock_path).await.unwrap();
    let (status_after, reason_after) =
        send_http_get(uds_after, &format!("http://{http_addr}/after")).await;
    assert_eq!(status_after, StatusCode::FORBIDDEN);
    assert_eq!(reason_after.as_deref(), Some("mandate_revoked"));

    bridge.shutdown().await;
    assert!(!sock_path.exists(), "socket must be unlinked on shutdown");

    // 4. Drop d'un pont actif supprime également le socket pendant que le proxy reste vivant.
    let sock2 = dir.path().join("egress-bridge-2/proxy.sock");
    verify_drop_cleanup_while_proxy_alive(&sock2).await;

    proxy.shutdown().await;
    echo_tasks.shutdown().await;
    http_tasks.shutdown().await;
}

async fn verify_drop_cleanup_while_proxy_alive(sock: &Path) {
    let proxy2 = EgressProxy::start(
        RunId::from_u128(0x5EC0_0205),
        LeaseId::from_u128(0x5EC0_0206),
        ModelPolicy::Forbidden,
        EgressPolicy::default(),
    )
    .await
    .unwrap();
    let bridge2 = proxy2.start_unix_bridge(sock).unwrap();
    assert!(sock.exists());
    drop(bridge2);
    assert!(!sock.exists(), "socket must be unlinked on Drop");
    proxy2.shutdown().await;
}

#[tokio::test]
async fn t_sec_002_sync_egress_unix_bridge_relays_and_aborts_connect_on_revoke_without_hang() {
    let dir = local_test_dir("w3a-sync-uds").unwrap();
    let sock_path = dir.path().join("sync-bridge/proxy.sock");

    let (echo_addr, mut echo_tasks) = start_hold_echo_server().await;
    let (http_addr, mut http_tasks) = start_ok_http_server().await;
    let policy = EgressPolicy::from_urls_allowing_loopback(&[
        &format!("https://{echo_addr}"),
        &format!("http://{http_addr}"),
    ])
    .unwrap();
    let proxy = EgressProxy::start(
        RunId::from_u128(0x5EC0_0207),
        LeaseId::from_u128(0x5EC0_0208),
        ModelPolicy::Forbidden,
        policy,
    )
    .await
    .unwrap();
    let proxy_addr = proxy.addr();

    let sock_for_start = sock_path.clone();
    let bridge = tokio::task::spawn_blocking(move || {
        SyncEgressUnixBridge::start(&sock_for_start, proxy_addr)
    })
    .await
    .unwrap()
    .unwrap();
    validate_socket_file(&sock_path).unwrap();

    // 1. Requête HTTP autorisée + tunnel CONNECT actif via SyncEgressUnixBridge.
    let uds = UnixStream::connect(&sock_path).await.unwrap();
    let (status, _) = send_http_get(uds, &format!("http://{http_addr}/sync-bridge")).await;
    assert_eq!(status, StatusCode::OK);

    let uds_connect = UnixStream::connect(&sock_path).await.unwrap();
    let mut uds_tunnel = open_connect_tunnel(uds_connect, echo_addr, b"sync-tunnel").await;

    // 2. Révocation : SyncEgressUnixBridge doit rompre lecture ET écriture < 2 s (zéro 300 s hang).
    proxy.revoke();
    let mut eof = [0_u8; 8];
    let read_res = tokio::time::timeout(Duration::from_secs(2), uds_tunnel.read(&mut eof))
        .await
        .expect("SyncEgressUnixBridge read must abort immediately on revoke()");
    assert!(matches!(read_res, Ok(0) | Err(_)));
    let write_res = tokio::time::timeout(Duration::from_secs(2), async {
        uds_tunnel.write_all(b"post-revoke").await?;
        uds_tunnel.flush().await
    })
    .await
    .expect("SyncEgressUnixBridge write must abort immediately on revoke()");
    assert!(
        write_res.is_err(),
        "SyncEgressUnixBridge must close unix write half immediately on revoke()"
    );

    // 3. Requête suivante via SyncEgressUnixBridge encore actif -> 403 mandate_revoked.
    let uds_after = UnixStream::connect(&sock_path).await.unwrap();
    let (status_after, reason_after) = tokio::time::timeout(
        Duration::from_secs(2),
        send_http_get(uds_after, &format!("http://{http_addr}/sync-after-revoke")),
    )
    .await
    .expect("post-revoke HTTP through SyncEgressUnixBridge must return promptly");
    assert_eq!(status_after, StatusCode::FORBIDDEN);
    assert_eq!(reason_after.as_deref(), Some("mandate_revoked"));

    tokio::task::spawn_blocking(move || drop(bridge))
        .await
        .unwrap();
    assert!(
        !sock_path.exists(),
        "SyncEgressUnixBridge Drop must unlink socket"
    );

    proxy.shutdown().await;
    echo_tasks.shutdown().await;
    http_tasks.shutdown().await;
}

#[test]
fn t_sec_002_linux_bwrap_plan_binds_egress_bridge_and_seccomp_pipe_delivers_exact_bpf() {
    let dir = local_test_dir("w3a-bwrap-plan").unwrap();
    let work = dir.path().join("work");
    let data = dir.path().join("data");
    let sock = dir.path().join("sock");
    let prof = dir.path().join("prof");
    for d in [&work, &data, &sock] {
        fs::create_dir_all(d).unwrap();
    }

    for kind in [
        IsolationProfileKind::WorkspaceCommand,
        IsolationProfileKind::LocalManagedService,
        IsolationProfileKind::BrowserEngine,
    ] {
        let spec = StrictIsolationSpec {
            profile_kind: kind,
            assigned_write_roots: vec![work.clone()],
            data_root: data.clone(),
            socket_dir: sock.clone(),
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 18080))),
            extra_loopback_control_ports: if kind == IsolationProfileKind::BrowserEngine {
                vec![9222]
            } else {
                vec![]
            },
            profile_output_dir: prof.clone(),
        };

        let plan = build_linux_bwrap_plan_for_arch(
            "/bin/echo",
            &[String::from("ok")],
            &BTreeMap::new(),
            &spec,
            LinuxSeccompArch::for_host(),
        )
        .unwrap();

        let bridge = plan.egress_bridge.as_ref().unwrap();
        let host_bridge_str = bridge.host_bridge_dir.display().to_string();
        let tmpfs_run_pos = plan
            .bwrap_args
            .windows(2)
            .position(|w| w == ["--tmpfs", "/run"])
            .expect("plan must mount --tmpfs /run before egress bridge bind");
        let bind_egress_pos = plan
            .bwrap_args
            .windows(3)
            .position(|w| w == ["--bind", &host_bridge_str, "/run/unleash/egress"])
            .expect("plan must bind-mount host_bridge_dir onto /run/unleash/egress");
        assert!(
            tmpfs_run_pos < bind_egress_pos,
            "--tmpfs /run ({tmpfs_run_pos}) must precede --bind bridge ({bind_egress_pos}): {:?}",
            plan.bwrap_args
        );
        assert!(plan.bwrap_args.windows(3).any(|w| {
            w == [
                "--setenv",
                "UNLEASH_EGRESS_BRIDGE_SOCK",
                "/run/unleash/egress/proxy.sock",
            ]
        }));

        let expected_bpf = plan.seccomp_filter.to_bpf_bytes();
        let pipe = SeccompBpfPipe::from_bpf_bytes(&expected_bpf).unwrap();
        assert!(pipe.raw_fd() >= 3);
        let fd_args = plan.args_with_seccomp_fd(pipe.raw_fd()).unwrap();
        assert!(
            fd_args
                .windows(2)
                .any(|w| w == ["--seccomp", &pipe.raw_fd().to_string()])
        );

        let mut cmd = Command::new("/bin/bash");
        cmd.arg("-c")
            .arg(format!("exec /bin/cat <&{}", pipe.raw_fd()))
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        pipe.configure_child_inherit(&mut cmd);
        let child = cmd.spawn().unwrap();
        drop(pipe);
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, expected_bpf);
    }
}

#[test]
fn t_sec_002_linux_bwrap_preflight_proves_seccomp_or_fails_closed() {
    let dir = local_test_dir("w3a-preflight").unwrap();
    let captured_bpf = dir.path().join("captured.bpf");
    let fake_bwrap_ok = dir.path().join("fake-bwrap-ok.sh");
    let script_ok = format!(
        "#!/bin/bash\nset -eu\nseccomp_fd=''\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    --seccomp) seccomp_fd=\"$2\"; shift 2 ;;\n    *) shift ;;\n  esac\ndone\n[ -n \"$seccomp_fd\" ]\n/bin/cat <&\"$seccomp_fd\" > \"{}\"\n",
        captured_bpf.display()
    );
    fs::write(&fake_bwrap_ok, script_ok).unwrap();
    fs::set_permissions(&fake_bwrap_ok, PermissionsExt::from_mode(0o700)).unwrap();

    let fake_bwrap_fail = dir.path().join("fake-bwrap-fail.sh");
    fs::write(
        &fake_bwrap_fail,
        "#!/bin/sh\necho 'seccomp rejected by kernel' >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&fake_bwrap_fail, PermissionsExt::from_mode(0o700)).unwrap();

    let preflight_ok = OsIsolationPreflight::with_paths(
        PathBuf::from("/nonexistent/sandbox-exec"),
        fake_bwrap_ok.clone(),
    );
    let abi = preflight_ok.preflight_linux_bwrap(&fake_bwrap_ok).unwrap();
    assert_eq!(abi, "linux-bwrap-unshare-net-seccomp-v1");
    let expected_bpf = LinuxSeccompFilter::for_arch(LinuxSeccompArch::for_host())
        .unwrap()
        .to_bpf_bytes();
    assert_eq!(fs::read(&captured_bpf).unwrap(), expected_bpf);

    let preflight_fail = OsIsolationPreflight::with_paths(
        PathBuf::from("/nonexistent/sandbox-exec"),
        fake_bwrap_fail.clone(),
    );
    let err = preflight_fail
        .preflight_linux_bwrap(&fake_bwrap_fail)
        .unwrap_err();
    assert!(matches!(
        err,
        StrictIsolationError::StrictIsolationUnavailable {
            backend_missing: false,
            ref reason,
            ..
        } if reason.contains("seccomp")
    ));

    // Réel hôte (sans faux positif) : soit seccomp+bwrap passe, soit refus explicite fail-closed.
    match probe_host_isolation() {
        Ok(report) if report.os == HostIsolationOs::Linux => {
            assert_eq!(report.abi_version, "linux-bwrap-unshare-net-seccomp-v1");
        }
        Ok(_) => {}
        Err(StrictIsolationError::StrictIsolationUnavailable {
            reason,
            remediation,
            ..
        }) => {
            assert!(!reason.is_empty() && !remediation.is_empty());
        }
        Err(other) => panic!("unexpected real preflight error: {other:?}"),
    }
}

#[test]
fn t_sec_002_linux_bwrap_plan_preflight_validates_prepared_plan_and_cleans_bridge_dir() {
    let dir = local_test_dir("w3a-plan-preflight").unwrap();
    let work = dir.path().join("work");
    let data = dir.path().join("data");
    let sock = dir.path().join("sock");
    let prof = dir.path().join("prof");
    for d in [&work, &data, &sock, &prof] {
        fs::create_dir_all(d).unwrap();
    }

    let spec = StrictIsolationSpec {
        profile_kind: IsolationProfileKind::LocalManagedService,
        assigned_write_roots: vec![work],
        data_root: data,
        socket_dir: sock,
        keychain_paths: vec![],
        declared_credential_paths: vec![],
        egress_proxy_addr: Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 18080))),
        extra_loopback_control_ports: vec![],
        profile_output_dir: prof,
    };
    let plan = build_linux_bwrap_plan_for_arch(
        "/bin/echo",
        &[String::from("service-arg")],
        &BTreeMap::new(),
        &spec,
        LinuxSeccompArch::for_host(),
    )
    .unwrap();
    let bridge = plan.egress_bridge.as_ref().unwrap();
    assert!(!bridge.host_bridge_dir.exists());

    let captured_args = dir.path().join("plan-preflight.args");
    let captured_bpf = dir.path().join("plan-preflight.bpf");
    let fake_bwrap = dir.path().join("fake-plan-bwrap.sh");
    let script = format!(
        "#!/bin/bash\nset -eu\ntest -d \"{}\"\nprintf '%s\\n' \"$@\" > \"{}\"\nseccomp_fd=''\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    --seccomp) seccomp_fd=\"$2\"; shift 2 ;;\n    *) shift ;;\n  esac\ndone\n[ -n \"$seccomp_fd\" ]\n/bin/cat <&\"$seccomp_fd\" > \"{}\"\n",
        bridge.host_bridge_dir.display(),
        captured_args.display(),
        captured_bpf.display(),
    );
    fs::write(&fake_bwrap, script).unwrap();
    fs::set_permissions(&fake_bwrap, PermissionsExt::from_mode(0o700)).unwrap();

    let preflight = OsIsolationPreflight::with_paths(
        PathBuf::from("/nonexistent/sandbox-exec"),
        fake_bwrap.clone(),
    );
    let abi = preflight
        .preflight_linux_bwrap_plan(&fake_bwrap, &plan)
        .unwrap();
    assert_eq!(abi, "linux-bwrap-unshare-net-seccomp-v1");
    assert!(
        !bridge.host_bridge_dir.exists(),
        "temporary egress-bridge probe dir must be removed on guard drop"
    );

    let args_text = fs::read_to_string(&captured_args).unwrap();
    assert!(args_text.contains("--clearenv\n"));
    assert!(args_text.contains("/run/unleash/egress\n"));
    assert!(args_text.contains("--seccomp\n"));
    assert!(args_text.ends_with("/bin/true\n") || args_text.ends_with("/usr/bin/true\n"));
    assert!(!args_text.contains("/bin/echo\n"));
    assert!(!args_text.contains("service-arg\n"));
    assert_eq!(
        fs::read(&captured_bpf).unwrap(),
        plan.seccomp_filter.to_bpf_bytes()
    );
}
