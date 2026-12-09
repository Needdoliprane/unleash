// SPDX-License-Identifier: Apache-2.0
//! REQ-TERM-003/010: exited ephemeral hosts release physical capacity, retain history.
use super::*;

fn ledger(fixture: &LiveFixture) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        fixture.data.path().join("unleash-authority.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Cohesive terminal lifecycle ownership and conservation witness"
)]
async fn t_f011_stop_three_sequential_ptys_releases_capacity_and_retains_logs() {
    let mut fixture = LiveFixture::new(true).await;
    for cycle in 0..3_u128 {
        let terminal = Uuid::from_u128(0xf011_f100 + cycle);
        let mut acquire = fixture.allocation(0xf011_f200 + cycle);
        acquire.aggregate_id = terminal;
        assert_eq!(
            fixture.client.send_command(&acquire).await.unwrap().state,
            ReceiptState::Accepted
        );
        let query = QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xf011_f300 + cycle),
            query_type: "ReadTerminalLog".into(),
            project_id: Some(fixture.project),
            payload: object(json!({"terminal_id":terminal,"after_offset":0,"max_bytes":65536})),
        };
        let deadline = Instant::now() + DEADLINE;
        loop {
            let page = fixture.client.query(&query).await;
            if page.as_ref().is_ok_and(|page| {
                page.result
                    .get("text")
                    .expect("terminal log text field is present")
                    .as_str()
                    .is_some_and(|text| text.contains("live-terminal-ready"))
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "native readiness: {page:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (process, run, revision): (String,String,i64) = ledger(&fixture).query_row(
            "SELECT p.process_id,p.process_run_uuid,a.revision FROM processes p JOIN actions a ON a.action_id=p.action_id JOIN terminal_sessions t ON t.process_id=p.process_id WHERE t.terminal_id=?1",
            [terminal.to_string()], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))
        ).unwrap();
        let host_id: String = ledger(&fixture)
            .query_row(
                "SELECT host_id FROM processes WHERE process_id=?1",
                [&process],
                |row| row.get(0),
            )
            .unwrap();
        let encoded = unleash_platform::read_private_file_to_string(
            &fixture.rendezvous.path().join("hosts.json"),
        )
        .unwrap()
        .unwrap();
        let registrations: Value = serde_json::from_str(&encoded).unwrap();
        let registered: unleash_daemon::ExecutorRegistration = serde_json::from_value(
            registrations
                .get("executors")
                .expect("host registry executors field is present")
                .as_array()
                .unwrap()
                .iter()
                .find(|item| {
                    item.get("executor_id")
                        .expect("host registration identifier is present")
                        .as_str()
                        .expect("host registration identifier is a string")
                        == host_id.as_str()
                })
                .unwrap()
                .clone(),
        )
        .unwrap();
        let host_identity = registered.os_identity.unwrap();
        assert!(!unleash_platform::verify_process_termination(&host_identity).unwrap());
        let stop = command(
            fixture.authority,
            0xf011_f400 + cycle,
            fixture.project,
            process.parse().unwrap(),
            u64::try_from(revision).unwrap(),
            "StopProcess",
            json!({"process_id":process,"terminal_id":terminal,"process_run_uuid":run,"grace_timeout_ms":0}),
        );
        assert_eq!(
            fixture.client.send_command(&stop).await.unwrap().state,
            ReceiptState::Completed
        );
        let deadline = Instant::now() + DEADLINE;
        loop {
            let held: i64=ledger(&fixture).query_row("SELECT COUNT(*) FROM capacity_reservations WHERE state IN ('held','reconciling')",[],|row|row.get(0)).unwrap();
            if held == 0 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "cycle {cycle}: exited native host still holds {held} capacity rows"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            unleash_platform::verify_process_termination(&host_identity).unwrap(),
            "capacity release requires true host termination"
        );
        let after = unleash_platform::read_private_file_to_string(
            &fixture.rendezvous.path().join("hosts.json"),
        )
        .unwrap()
        .unwrap();
        let after: Value = serde_json::from_str(&after).unwrap();
        assert_eq!(
            after
                .get("executors")
                .expect("retained host registry executors field is present")
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item
                    .get("executor_id")
                    .expect("host registration identifier is present")
                    .as_str()
                    .expect("host registration identifier is a string")
                    == host_id.as_str())
                .unwrap()
                .get("state")
                .expect("retired host registration state is present"),
            "neutralized"
        );
        let history = fixture
            .client
            .query(&query)
            .await
            .expect("stopped terminal history remains readable");
        assert!(
            history
                .result
                .get("text")
                .expect("historical terminal log text field is present")
                .as_str()
                .unwrap()
                .contains("live-terminal-ready")
        );
        if cycle == 0 {
            fixture.restart_daemon_only().await;
            let recovered = fixture
                .client
                .query(&query)
                .await
                .expect("retained stopped output after daemon restart");
            assert!(
                recovered
                    .result
                    .get("text")
                    .expect("recovered terminal log text field is present")
                    .as_str()
                    .unwrap()
                    .contains("live-terminal-ready")
            );
        }
        let count: i64 = ledger(&fixture)
            .query_row(
                "SELECT COUNT(*) FROM processes WHERE state='exited'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            count,
            i64::try_from(cycle + 1).unwrap(),
            "history is retained"
        );
    }
}

const CRASH_FIXTURE_ENTRY: &str =
    "reattach_scenarios::input_scenarios::c5_scenarios::terminal_c5_daemon_fixture";
const CRASH_DATA: &str = "UNLEASH_TERMINAL_RETIREMENT_FIXTURE_DATA";
const CRASH_RDV: &str = "UNLEASH_TERMINAL_RETIREMENT_FIXTURE_RDV";
const CRASH_READY: &str = "UNLEASH_TERMINAL_RETIREMENT_READY:";

struct RetireCrash {
    database: PathBuf,
}
impl unleash_store::CutpointObserver for RetireCrash {
    fn hit(&self, point: unleash_store::StoreCutpoint) -> Result<(), unleash_store::StoreError> {
        if point != unleash_store::StoreCutpoint::C1BeforeCommandCommit {
            return Ok(());
        }
        let connection = rusqlite::Connection::open_with_flags(
            &self.database,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(unleash_store::StoreError::from_rusqlite)?;
        let stopped: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM terminal_allocations t
             JOIN processes p ON p.process_id=t.process_id AND p.process_run_uuid=t.process_run_uuid
             JOIN events e ON e.aggregate_type='process' AND e.aggregate_id=p.process_id
             WHERE t.state='launch_resolved' AND p.state='exited'
             AND e.event_type='ProcessStopObserved'
             AND json_extract(e.payload_json,'$.process_run_uuid')=p.process_run_uuid
             AND json_extract(e.payload_json,'$.direct_exit_observed')=1
             AND json_extract(e.payload_json,'$.confirmed_group_clear')=1
             AND json_array_length(e.payload_json,'$.remaining_group_pids')=0
             AND json_array_length(e.payload_json,'$.detached_or_unknown_descendants')=0)",
                [],
                |row| row.get(0),
            )
            .map_err(unleash_store::StoreError::from_rusqlite)?;
        if stopped {
            // The product retirement calls C1 only after native termination.
            // Exit the owned fixture, leaving its SQLite transaction uncommitted.
            std::process::exit(86);
        }
        Ok(())
    }
}

struct ExactLifecycleHost;
impl unleash_daemon::terminal_host_launcher::TerminalHostLauncher for ExactLifecycleHost {
    fn spawn(&self, _packaged: &Path, bootstrap: &Path) -> std::io::Result<Child> {
        use unleash_daemon::terminal_host_launcher::PackagedTerminalHostLauncher;
        let exact = Path::new(env!("CARGO_BIN_EXE_unleashd"))
            .parent()
            .unwrap()
            .join("unleash-process-host");
        PackagedTerminalHostLauncher.spawn(&exact, bootstrap)
    }
}

#[expect(
    clippy::print_stdout,
    reason = "Exact stdout readiness handshake of the owned crash subprocess fixture"
)]
fn publish_crash_fixture_ready() {
    println!("{CRASH_READY}{}", json!({"status":"ready"}));
    std::io::Write::flush(&mut std::io::stdout()).unwrap();
}

pub(super) async fn run_retirement_crash_fixture_if_requested() -> bool {
    let Some(data) = std::env::var_os(CRASH_DATA) else {
        return false;
    };
    let data = PathBuf::from(data);
    let rendezvous = PathBuf::from(std::env::var_os(CRASH_RDV).unwrap());
    let config = unleash_daemon::DaemonConfig {
        data_root: Some(data.clone()),
        rendezvous_dir: Some(rendezvous),
        terminal_host_launcher: std::sync::Arc::new(ExactLifecycleHost),
        store_overrides: unleash_daemon::StoreOverrides {
            cutpoints: Some(std::sync::Arc::new(RetireCrash {
                database: data.join("unleash-authority.db"),
            })),
            ..unleash_daemon::StoreOverrides::default()
        },
        ..unleash_daemon::DaemonConfig::default()
    };
    let unleash_daemon::DaemonStartOutcome::Started(handle) =
        unleash_daemon::UnleashDaemon::start(config).await.unwrap()
    else {
        panic!("owned lifecycle daemon did not start");
    };
    handle.wait_ready().await.unwrap();
    publish_crash_fixture_ready();
    let _ = handle.wait_stopped().await;
    true
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Actual IPC crash boundary and successor conservation witness"
)]
async fn t_f011_stop_recovers_after_native_exit_before_retirement_commit() {
    let mut fixture = LiveFixture::empty_with(|data, rdv| {
        FixtureDaemon::spawn_driver(
            CRASH_FIXTURE_ENTRY,
            data,
            &[(CRASH_DATA, data), (CRASH_RDV, rdv)],
            CRASH_READY,
        )
    })
    .await;
    fixture.provision(true).await;
    let output = fixture.start_terminal().await;
    let manifest = fixture.host_manifest();
    let host_identity = fixture.host_registration(&manifest).await;
    let (process, run, revision): (String, String, i64) = ledger(&fixture)
        .query_row(
            "SELECT p.process_id,p.process_run_uuid,a.revision FROM processes p
         JOIN actions a ON a.action_id=p.action_id WHERE p.process_id=?1",
            [manifest.process_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let stop = command(
        fixture.authority,
        0xf011_f901,
        fixture.project,
        manifest.process_id.as_uuid(),
        u64::try_from(revision).unwrap(),
        "StopProcess",
        json!({
            "process_id":process,"process_run_uuid":run,"terminal_id":manifest.terminal_id,"grace_timeout_ms":0,
        }),
    );
    assert!(
        fixture.client.send_command(&stop).await.is_err(),
        "connection loss remains uncertain to the caller"
    );
    let deadline = Instant::now() + DEADLINE;
    loop {
        if let Some(status) = fixture.daemon.child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(86), "exact owned retirement C1 crash");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "owned daemon did not reach retirement C1"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        unleash_platform::verify_process_termination(&host_identity).unwrap(),
        "host ended before retirement commit"
    );
    let held =
        |fixture: &LiveFixture| {
            ledger(fixture).query_row(
        "SELECT COUNT(*) FROM capacity_reservations WHERE state IN ('held','reconciling')",
        [],|row|row.get::<_,i64>(0)).unwrap()
        };
    let pins = |fixture: &LiveFixture| {
        ledger(fixture).query_row(
        "SELECT COUNT(*) FROM object_pins WHERE owner_kind='terminal_disposition_observation'
         AND state IN ('held','reconciling')",[],|row|row.get::<_,i64>(0)).unwrap()
    };
    assert_eq!(
        held(&fixture),
        3,
        "crash did not fabricate a committed release"
    );
    assert_eq!(
        pins(&fixture),
        1,
        "actual interrupted proof preparation retained for recovery"
    );
    fixture.daemon.cleanup_hosts = false;
    fixture.start_successor().await;
    assert_eq!(
        held(&fixture),
        0,
        "successor observed exact native extinction and released only owned holds"
    );
    assert_eq!(
        pins(&fixture),
        0,
        "successor released the interrupted preparation for its published proof"
    );
    let page = fixture
        .client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xf011_f902),
            query_type: "ReadTerminalLog".into(),
            project_id: Some(fixture.project),
            payload: object(
                json!({"terminal_id":output.get("terminal_id").expect("native acquisition output contains terminal identifier"),"after_offset":0,"max_bytes":65536}),
            ),
        })
        .await
        .unwrap();
    assert!(
        page.result
            .get("text")
            .expect("terminal log text field is present")
            .as_str()
            .unwrap()
            .contains("live-terminal-ready")
    );
    assert_eq!(
        fixture
            .client
            .get_command_receipt(RequestId::from_u128(0xf011_f903), stop.command_id,)
            .await
            .unwrap()
            .receipt
            .state,
        ReceiptState::Completed,
        "the original durable Stop receipt was retained"
    );
}
