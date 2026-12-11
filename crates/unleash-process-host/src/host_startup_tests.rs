// SPDX-License-Identifier: Apache-2.0
//! REQ-TERM-003 process-host address validation precedes all child effects.
use super::*;
use crate::{EnvironmentMode, OsIsolationBackendProbe, OsProcessInspector};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use unleash_domain::{ActionId, HostId, ProcessId, Sha256Digest, TerminalId};

fn spec(runtime: &Path) -> HostBootstrapSpec {
    ensure_private_rendezvous_dir(runtime).unwrap();
    let host_id = HostId::from_u128(1);
    let environment = BTreeMap::from([("LANG".into(), "C".into())]);
    let expected = crate::effective_environment_digest_v1(
        &crate::explicit_environment_v1(
            &environment,
            &crate::isolated_child_tmp_dir(runtime, &host_id),
        )
        .unwrap(),
    )
    .unwrap();
    let secret_path = runtime.join(CONTROL_SECRET_FILENAME);
    store_control_secret(
        &secret_path,
        &HostControlSecret::new("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
            .unwrap(),
    )
    .unwrap();
    HostBootstrapSpec {
        protocol_version: FencingGate::PROTOCOL_VERSION,
        environment_mode: EnvironmentMode::ExplicitV1,
        expected_effective_environment_digest: expected,
        allocation_context_digest: Sha256Digest::from_bytes(b"socket preflight"),
        runtime_dir: runtime.to_path_buf(),
        host_id,
        process_id: ProcessId::from_u128(2),
        terminal_id: Some(TerminalId::from_u128(3)),
        process_run_uuid: ProcessRunUuid::from_u128(4),
        authority_generation: AuthorityGeneration::from_u128(5),
        daemon_epoch: DaemonEpoch::new(1),
        resource_fence: Fence::new(1),
        action_id: ActionId::from_u128(6),
        mission_id: None,
        owner_agent_id: None,
        worktree_id: None,
        cwd: runtime.to_path_buf(),
        program: "/bin/cat".into(),
        arguments: vec![],
        explicit_env: environment,
        resource_kind: ResourceKind::Pty { rows: 24, cols: 80 },
        isolation_mode: IsolationMode::Standard,
        strict_spec: None,
        isolation_profile_kind: None,
        control_secret_path: secret_path,
        canaries_secret_path: None,
        max_segment_bytes: 1024,
        max_total_log_bytes: 65536,
        max_volatile_bytes: 4096,
    }
}

fn runtime_at_socket_bytes(root: &Path, bytes: usize) -> PathBuf {
    let root = root.canonicalize().unwrap();
    let padding =
        bytes - root.as_os_str().as_encoded_bytes().len() - HOST_SOCKET_FILENAME.len() - 2;
    let name = format!("{}{}", "Ж".repeat(padding / 2), "a".repeat(padding % 2));
    let runtime = root.join(name);
    assert_eq!(
        runtime
            .join(HOST_SOCKET_FILENAME)
            .as_os_str()
            .as_encoded_bytes()
            .len(),
        bytes
    );
    runtime
}

#[test]
fn t_f011_socket_104_bytes_is_typed_and_precedes_manifest_or_child() {
    let directory = unleash_testkit::local_test_dir("host-path").unwrap();
    let runtime = runtime_at_socket_bytes(directory.path(), 104);
    let mut spec = spec(&runtime);
    let marker = directory.path().join("child-effect");
    // On the red implementation the launched child exits by itself and leaves a marker.
    spec.program = "/bin/sh".into();
    spec.arguments = vec![
        "-c".into(),
        "printf launched > \"$1\"; /bin/sleep 0.1".into(),
        "sh".into(),
        marker.to_str().unwrap().into(),
    ];
    spec.resource_kind = ResourceKind::Service;
    let error = ProcessHostServer::start(
        &spec,
        &OsIsolationBackendProbe::new(),
        Box::new(OsProcessInspector),
        None,
    )
    .unwrap_err();
    assert!(matches!(
        error,
        ProcessHostError::Platform(PlatformError::SocketPathTooLong {
            len: 104,
            max: 103,
            ..
        })
    ));
    assert_eq!(
        error.to_ipc_error(None).code,
        unleash_protocol::ErrorCode::InvalidArgument
    );
    assert_eq!(
        error.to_ipc_error(None).retry_class,
        unleash_protocol::RetryClass::Never
    );
    assert!(
        !runtime.join(HOST_MANIFEST_FILENAME).exists(),
        "no durable launch manifest before address qualification"
    );
    assert!(!runtime.join("spool").exists());
    assert!(!marker.exists(), "no configured child effect");
}

#[test]
fn t_f011_socket_103_bytes_binds_with_private_permissions_and_runs() {
    let directory = unleash_testkit::local_test_dir("host-path").unwrap();
    let runtime = runtime_at_socket_bytes(directory.path(), 103);
    let spec = spec(&runtime);
    let server = ProcessHostServer::start(
        &spec,
        &OsIsolationBackendProbe::new(),
        Box::new(OsProcessInspector),
        None,
    )
    .unwrap();
    let path = server.socket_path();
    assert_eq!(path, runtime.join(HOST_SOCKET_FILENAME));
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let manifest = HostManifest::load_private(server.manifest_path()).unwrap();
    assert_eq!(manifest.socket_path, path);
    assert_eq!(manifest.process_run_uuid, spec.process_run_uuid);
    let _ = server.shared.anchor.stop_and_observe(true, &[]);
    server.request_shutdown();
}

#[test]
fn t_f011_occupied_socket_is_preserved_and_precedes_child() {
    let directory = unleash_testkit::local_test_dir("host-path").unwrap();
    let runtime = directory.path().canonicalize().unwrap().join("rt");
    let spec = spec(&runtime);
    let path = runtime.join(HOST_SOCKET_FILENAME);
    std::fs::write(&path, b"existing address must survive").unwrap();
    let result = ProcessHostServer::start(
        &spec,
        &OsIsolationBackendProbe::new(),
        Box::new(OsProcessInspector),
        None,
    );
    if let Ok(server) = &result {
        let _ = server.shared.anchor.stop_and_observe(true, &[]);
        server.request_shutdown();
    }
    assert!(
        result.is_err(),
        "occupied address refuses before child launch"
    );
    assert_eq!(
        std::fs::read(path).unwrap(),
        b"existing address must survive"
    );
    assert!(!runtime.join(HOST_MANIFEST_FILENAME).exists());
}

#[test]
fn t_f011_socket_startup_failure_removes_only_its_new_socket() {
    let directory = unleash_testkit::local_test_dir("host-path").unwrap();
    let runtime = directory.path().canonicalize().unwrap().join("rt");
    let spec = spec(&runtime);
    std::fs::remove_file(&spec.control_secret_path).unwrap();
    let result = ProcessHostServer::start(
        &spec,
        &OsIsolationBackendProbe::new(),
        Box::new(OsProcessInspector),
        None,
    );
    assert!(result.is_err());
    assert!(!runtime.join(HOST_SOCKET_FILENAME).exists());
    assert!(!runtime.join(HOST_MANIFEST_FILENAME).exists());
    store_control_secret(
        &spec.control_secret_path,
        &HostControlSecret::new("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
            .unwrap(),
    )
    .unwrap();
    let server = ProcessHostServer::start(
        &spec,
        &OsIsolationBackendProbe::new(),
        Box::new(OsProcessInspector),
        None,
    )
    .unwrap();
    let _ = server.shared.anchor.stop_and_observe(true, &[]);
    server.request_shutdown();
}
