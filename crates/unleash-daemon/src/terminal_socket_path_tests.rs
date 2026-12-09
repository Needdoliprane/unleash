// SPDX-License-Identifier: Apache-2.0
//! REQ-TERM-003 byte-exact process-host address qualification through authenticated IPC.
use super::*;

struct CountHostLaunches(Arc<AtomicUsize>);
impl TerminalHostLauncher for CountHostLaunches {
    fn spawn(&self, _: &Path, _: &Path) -> std::io::Result<Child> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(std::io::Error::other(
            "test launcher must remain unreachable",
        ))
    }
}

#[tokio::test]
async fn t_f011_socket_104_bytes_ipc_refuses_before_allocation_or_host_dispatch() -> TestResult {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut fixture = LaunchFixture::start_with_socket_bytes(
        Arc::new(CountHostLaunches(Arc::clone(&calls))),
        Some(104),
    )
    .await?;
    let acquire = command(
        fixture.authority,
        0xf011_0090,
        TERMINAL,
        0,
        "AcquireTerminal",
        &serde_json::json!({"mission_id":MISSION, "invocation_id":null,
            "purpose_key":"socket-boundary", "reuse_policy":"reuse_compatible",
            "scope_id":PROJECT.to_string(), "scope_revision":2, "worktree_id":null,
            "cwd":".", "program":"/usr/bin/printf", "arguments":["not-launched"],
            "environment_profile_id":"terminal-test", "pty":{"rows":24,"cols":80},
            "readiness":{"kind":"process_started","timeout_ms":1000}}),
    )?;
    let result = fixture.client.send_command(&acquire).await;
    assert!(
        matches!(result, Err(unleash_client::ClientError::Remote(ref error))
        if error.code == unleash_protocol::ErrorCode::InvalidArgument
            && error.retry_class == unleash_protocol::RetryClass::Never),
        "impossible address receives a deterministic typed IPC refusal"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let store = Arc::clone(&fixture.runtime.store);
    let actor = fixture.session.actor_id.clone();
    tokio::task::spawn_blocking(move || {
        assert!(
            store
                .inspect_terminal_allocation_snapshot(TerminalId::from_uuid(TERMINAL))
                .unwrap()
                .value
                .is_none()
        );
        assert!(
            store
                .inspect_command_receipt(&actor, acquire.command_id)
                .is_err()
        );
        store
            .read_snapshot(|conn, _| {
                for table in [
                    "terminal_allocations",
                    "actions",
                    "terminal_sessions",
                    "processes",
                ] {
                    let count: i64 =
                        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                            row.get(0)
                        })?;
                    assert_eq!(count, 0, "refusal leaves {table} empty");
                }
                Ok(())
            })
            .unwrap();
    })
    .await?;
    assert!(
        !fixture
            .runtime
            .store
            .config()
            .data_root
            .join("process-hosts")
            .exists()
    );
    fixture.finish("socket address refusal").await?;
    Ok(())
}

#[tokio::test]
async fn t_f011_socket_103_bytes_allocation_is_admissible() -> TestResult {
    let calls = Arc::new(AtomicUsize::new(0));
    let fixture = LaunchFixture::start_with_socket_bytes(
        Arc::new(CountHostLaunches(Arc::clone(&calls))),
        Some(103),
    )
    .await?;
    let terminal = fixture.allocate(1000).await?;
    start_with(
        &fixture.runtime,
        terminal,
        Arc::new(UnavailableRandomSource),
    );
    let record = fixture.settled(terminal).await?;
    assert_eq!(record.action_state, Some(ActionState::ObservedFailure));
    assert!(record.dispatch_id.is_none());
    assert_eq!(
        fixture
            .host_runtime(&record)
            .join(unleash_process_host::HOST_SOCKET_FILENAME)
            .as_os_str()
            .as_encoded_bytes()
            .len(),
        103
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    fixture.finish("socket address accepted").await?;
    Ok(())
}
