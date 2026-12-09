// SPDX-License-Identifier: Apache-2.0
//! Bound control addresses must not turn a Prepared service into an attested service.
use super::*;
use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
use unleash_domain::{
    ActionId, AuthorityGeneration, CommandId, DaemonEpoch, Fence, HostId, ProcessId,
    ProcessRunUuid, Sha256Digest,
};
use unleash_process_host::{
    EnvironmentMode, FencingGate, HOST_MANIFEST_FILENAME, HostControlSecret, HostLaunchState,
    HostManifest, IsolationMode, ResourceKind,
};

fn bootstrap(runtime: &Path) -> HostBootstrapSpec {
    HostBootstrapSpec {
        protocol_version: FencingGate::PROTOCOL_VERSION,
        environment_mode: EnvironmentMode::ExplicitV1,
        expected_effective_environment_digest: Sha256Digest::from_bytes(b"fixture environment"),
        allocation_context_digest: Sha256Digest::from_bytes(b"fixture allocation"),
        runtime_dir: runtime.to_path_buf(),
        host_id: HostId::from_u128(1),
        process_id: ProcessId::from_u128(2),
        terminal_id: None,
        process_run_uuid: ProcessRunUuid::from_u128(3),
        authority_generation: AuthorityGeneration::from_u128(4),
        daemon_epoch: DaemonEpoch::new(1),
        resource_fence: Fence::new(1),
        action_id: ActionId::from_u128(5),
        mission_id: None,
        owner_agent_id: None,
        worktree_id: None,
        cwd: runtime.to_path_buf(),
        program: "/bin/true".into(),
        arguments: vec![],
        explicit_env: BTreeMap::new(),
        resource_kind: ResourceKind::Service,
        isolation_mode: IsolationMode::Standard,
        strict_spec: None,
        isolation_profile_kind: None,
        control_secret_path: runtime.join(unleash_process_host::CONTROL_SECRET_FILENAME),
        canaries_secret_path: None,
        max_segment_bytes: 1024,
        max_total_log_bytes: 65536,
        max_volatile_bytes: 4096,
    }
}

fn save_prepared(bootstrap: &HostBootstrapSpec, host: &OsProcessIdentity) {
    HostManifest {
        schema_version: FencingGate::PROTOCOL_VERSION,
        host_id: bootstrap.host_id,
        process_id: bootstrap.process_id,
        terminal_id: None,
        process_run_uuid: bootstrap.process_run_uuid,
        authority_generation: bootstrap.authority_generation,
        daemon_epoch: bootstrap.daemon_epoch,
        highest_fence: bootstrap.resource_fence,
        action_id: bootstrap.action_id,
        mission_id: None,
        owner_agent_id: None,
        cwd_canonical: bootstrap.cwd.clone(),
        worktree_id: None,
        command_digest: bootstrap.compute_command_digest().unwrap(),
        effective_environment_digest: bootstrap.expected_effective_environment_digest,
        allocation_context_digest: bootstrap.allocation_context_digest,
        control_state: unleash_process_host::HostControlState::Active {
            last_reacquisition: None,
        },
        owner_uid: unleash_platform::effective_uid(),
        pid: None,
        pgid: None,
        boot_identity: Some(host.boot_identity.clone()),
        start_identity: None,
        identity_backend: host.backend,
        isolation_mode: IsolationMode::Standard,
        isolation_backend: None,
        isolation_profile_digest: None,
        socket_path: bootstrap.runtime_dir.join(HOST_SOCKET_FILENAME),
        spool_dir: bootstrap.runtime_dir.join("spool"),
        control_secret_path: bootstrap.control_secret_path.clone(),
        launch_state: HostLaunchState::Prepared,
        last_confirmed_input_seq: 0,
        in_flight_input_seq: None,
        durable_log_seq: 0,
    }
    .save_atomic(&bootstrap.runtime_dir.join(HOST_MANIFEST_FILENAME))
    .unwrap();
}

#[test]
fn t_f011_socket_bound_during_prepared_waits_and_host_exit_is_prompt() {
    // Exercise the production waiting loop with a real private listener and an owned native
    // child held on stdin. The barrier is always released before assertions, even on red.
    for prepared in [false, true] {
        let directory = unleash_testkit::local_test_dir("svc-ready").unwrap();
        let runtime = directory.path().canonicalize().unwrap().join("rt");
        unleash_platform::ensure_private_rendezvous_dir(&runtime).unwrap();
        let _listener =
            unleash_platform::bind_private_unix_listener(&runtime.join(HOST_SOCKET_FILENAME))
                .unwrap();
        let bootstrap = bootstrap(&runtime);
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "printf 'ready\n'; IFS= read -r gate"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        unleash_process_host::configure_setsid_pre_exec(&mut command);
        let mut child = command.spawn().unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "ready");
        let mut release = child.stdin.take().unwrap();
        let identity = unleash_platform::inspect_process_identity(child.id()).unwrap();
        if prepared {
            save_prepared(&bootstrap, &identity);
        }
        let mut host = OwnedProviderServiceHost {
            child,
            host_identity: Some(identity),
            bootstrap,
            secret: HostControlSecret::new(
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            )
            .unwrap(),
            command_id: CommandId::from_u128(6),
            dispatch_id: DispatchId::from_u128(7),
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = wait_for_attestation(&mut host);
            sender
                .send((result.is_err(), host.try_wait().unwrap().is_some()))
                .unwrap();
            host.child.wait().unwrap();
        });
        let early = receiver.recv_timeout(Duration::from_millis(100));
        let released = Instant::now();
        release.write_all(b"exit\n").unwrap();
        drop(release);
        let observed = match early {
            Ok(value) => value,
            Err(_) => receiver.recv_timeout(Duration::from_secs(2)).unwrap(),
        };
        worker.join().unwrap();
        assert!(
            early.is_err(),
            "socket alone must not trigger service attestation, prepared={prepared}"
        );
        assert_eq!(
            observed,
            (true, true),
            "owned host exit is observed and reaped"
        );
        assert!(
            released.elapsed() < Duration::from_secs(1),
            "exit bypasses the full readiness timeout"
        );
    }
}
