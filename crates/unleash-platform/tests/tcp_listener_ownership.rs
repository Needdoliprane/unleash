// SPDX-License-Identifier: Apache-2.0
//! Inspection OS multiplateforme (`macOS` et `Linux /proc`) des listeners et connexions TCP loopback.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::error::Error;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsFd;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use unleash_platform::{
    OsProcessIdentity, StartIdentity, TcpListenerError, effective_uid, inspect_process_executable,
    inspect_process_identity, observe_loopback_listener_owner, observe_owned_tcp_connection,
    observe_owned_tcp_listener, verify_owned_tcp_connection, verify_owned_tcp_listener,
};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
const CHILD_ENV: &str = "UNLEASH_TCP_OWNERSHIP_FIXTURE";
const PREFIX: &str = "tcp-ownership-fixture:";
const FIXTURE_TIMEOUT: Duration = Duration::from_secs(5);

struct FixtureChild {
    child: Child,
    input: ChildStdin,
    events: Receiver<String>,
    reader: Option<JoinHandle<()>>,
    endpoint: SocketAddr,
}

impl FixtureChild {
    fn start(ip: IpAddr) -> TestResult<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "ownership_listener_fixture_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env_clear()
            .env(CHILD_ENV, "1")
            .env("UNLEASH_TCP_OWNERSHIP_IP", ip.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let input = child.stdin.take().ok_or("child stdin unavailable")?;
        let output = child.stdout.take().ok_or("child stdout unavailable")?;
        let (sender, events) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else {
                    break;
                };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut fixture = Self {
            child,
            input,
            events,
            reader: Some(reader),
            endpoint: SocketAddr::new(ip, 0),
        };
        fixture.endpoint = fixture.event("ready")?.parse()?;
        assert!(fixture.endpoint.ip().is_loopback());
        assert_ne!(fixture.endpoint.port(), 0);
        Ok(fixture)
    }

    fn event(&self, kind: &str) -> TestResult<String> {
        let deadline = Instant::now() + FIXTURE_TIMEOUT;
        let prefix = format!("{PREFIX}{kind} ");
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or("fixture event deadline expired")?;
            let line = self.events.recv_timeout(remaining)?;
            if let Some(value) = line.split_once(&prefix).map(|(_, value)| value) {
                return Ok(value.to_owned());
            }
        }
    }

    fn command(&mut self, cmd: &str) -> TestResult<String> {
        writeln!(self.input, "{cmd}")?;
        self.input.flush()?;
        self.event(cmd)
    }

    fn identity(&self) -> TestResult<OsProcessIdentity> {
        Ok(inspect_process_identity(self.child.id())?)
    }

    fn accept(&mut self, client: &TcpStream) -> TestResult {
        let tuple = self.command("accept")?;
        let mut parts = tuple.split_whitespace();
        let local: SocketAddr = parts.next().ok_or("accepted local missing")?.parse()?;
        let peer: SocketAddr = parts.next().ok_or("accepted peer missing")?.parse()?;
        assert_eq!(local, client.peer_addr()?);
        assert_eq!(peer, client.local_addr()?);
        assert!(parts.next().is_none());
        Ok(())
    }

    fn assert_quiet(&mut self, accepted: usize) -> TestResult {
        assert_eq!(self.command("inspect")?, format!("{accepted} quiet"));
        Ok(())
    }
}

impl Drop for FixtureChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn announce(kind: &str, value: impl std::fmt::Display) -> TestResult {
    writeln!(std::io::stdout().lock(), "{PREFIX}{kind} {value}")?;
    std::io::stdout().flush()?;
    Ok(())
}

fn quiet(streams: &[TcpStream]) -> TestResult {
    for stream in streams {
        let mut byte = [0_u8; 1];
        match stream.peek(&mut byte) {
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            _ => return Err("unexpected application bytes".into()),
        }
    }
    Ok(())
}

#[test]
#[ignore = "subprocess fixture entry; invoked only by ownership tests"]
fn ownership_listener_fixture_child() -> TestResult {
    if std::env::var(CHILD_ENV).as_deref() != Ok("1") {
        return Err("explicit fixture env required".into());
    }
    let ip: IpAddr = std::env::var("UNLEASH_TCP_OWNERSHIP_IP")?.parse()?;
    if !ip.is_loopback() {
        return Err("fixture binds only loopback".into());
    }
    let mut listener = Some(TcpListener::bind(SocketAddr::new(ip, 0))?);
    let endpoint = listener.as_ref().ok_or("listener missing")?.local_addr()?;
    let mut streams = Vec::new();
    announce("ready", endpoint)?;
    for command in std::io::stdin().lock().lines() {
        match command?.as_str() {
            "accept" => {
                let (stream, peer) = listener.as_ref().ok_or("listener missing")?.accept()?;
                let local = stream.local_addr()?;
                stream.set_nonblocking(true)?;
                streams.push(stream);
                announce("accept", format!("{local} {peer}"))?;
            }
            "replace" => {
                drop(listener.take());
                listener = Some(TcpListener::bind(endpoint)?);
                announce("replace", endpoint)?;
            }
            "inspect" => {
                quiet(&streams)?;
                announce("inspect", format!("{} quiet", streams.len()))?;
            }
            _ => return Err("unexpected fixture command".into()),
        }
    }
    Ok(())
}

#[test]
fn t_q09_loopback_listener_owner_identifies_ipv4_and_ipv6_children_and_executable() -> TestResult {
    let expected_exe = std::env::current_exe()?.canonicalize()?;
    for ip in [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ] {
        let child = FixtureChild::start(ip)?;
        let expected_id = child.identity()?;
        let observed = observe_loopback_listener_owner(child.endpoint)?;
        assert_eq!(observed, expected_id);
        assert_eq!(observed.owner_uid, effective_uid());
        let exe = inspect_process_executable(&observed)?;
        assert_eq!(exe, expected_exe);
    }
    Ok(())
}

#[test]
fn t_q09_loopback_listener_owner_rejects_closed_or_invalid_endpoints() -> TestResult {
    let unused_port = {
        let sock = TcpListener::bind("127.0.0.1:0")?;
        sock.local_addr()?.port()
    };
    let closed = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), unused_port);
    assert_eq!(
        observe_loopback_listener_owner(closed),
        Err(TcpListenerError::ListenerNotFound)
    );

    for invalid in [
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 11434),
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 11434),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 11434),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        SocketAddr::V6(std::net::SocketAddrV6::new(
            Ipv6Addr::LOCALHOST,
            11434,
            0,
            1,
        )),
    ] {
        assert_eq!(
            observe_loopback_listener_owner(invalid),
            Err(TcpListenerError::InvalidEndpoint)
        );
    }
    Ok(())
}

#[test]
fn t_q09_cross_platform_owned_listener_and_connection_checks() -> TestResult {
    for ip in [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ] {
        let mut child = FixtureChild::start(ip)?;
        let identity = child.identity()?;
        let other = FixtureChild::start(ip)?;
        assert_eq!(
            observe_owned_tcp_listener(&other.identity()?, child.endpoint),
            Err(TcpListenerError::ListenerNotFound)
        );

        let listener = observe_owned_tcp_listener(&identity, child.endpoint)?;
        assert_eq!(listener.process_identity(), &identity);
        assert_ne!(listener.socket_generation(), 0);
        verify_owned_tcp_listener(&listener)?;

        let mut wrong_identity = identity.clone();
        wrong_identity.start_identity = StartIdentity::new("synthetic-wrong-start")?;
        assert_eq!(
            observe_owned_tcp_listener(&wrong_identity, child.endpoint),
            Err(TcpListenerError::IdentityChanged)
        );

        let client = TcpStream::connect_timeout(&child.endpoint, FIXTURE_TIMEOUT)?;
        assert_eq!(
            observe_owned_tcp_connection(&identity, &listener, client.as_fd()),
            Err(TcpListenerError::ConnectionNotFound)
        );
        child.accept(&client)?;
        child.assert_quiet(1)?;
        let conn = observe_owned_tcp_connection(&identity, &listener, client.as_fd())?;
        assert_eq!(conn.client_local_addr(), client.local_addr()?);
        assert_eq!(conn.client_peer_addr(), client.peer_addr()?);
        verify_owned_tcp_connection(&conn, client.as_fd())?;
        child.assert_quiet(1)?;

        assert_eq!(
            child.command("replace")?.parse::<SocketAddr>()?,
            child.endpoint
        );
        assert_eq!(
            verify_owned_tcp_listener(&listener),
            Err(TcpListenerError::ListenerChanged)
        );
    }
    Ok(())
}
