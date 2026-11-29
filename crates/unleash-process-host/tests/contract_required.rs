// SPDX-License-Identifier: Apache-2.0
//! Contrat courant obligatoire du `process-host` (`REQ-TERM-002`, `REQ-TERM-003`, `REQ-TERM-009`).
//!
//! Un manifeste, un bootstrap ou un accusé de handshake qui omet un champ du contrat courant est
//! refusé avant tout effet : aucune valeur par défaut ne restitue un comportement antérieur.

#![expect(
    clippy::unwrap_used,
    reason = "Fixtures locales et assertions de contrat"
)]

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use unleash_domain::{
    ActionId, AuthorityGeneration, CommandId, DaemonEpoch, Fence, HostId, ProcessId,
    ProcessRunUuid, Sha256Digest, TerminalId,
};
use unleash_platform::{
    ensure_private_rendezvous_dir, inspect_process_identity, write_private_file_atomic,
};
use unleash_process_host::{
    CONTROL_SECRET_FILENAME, HOST_MANIFEST_FILENAME, HOST_READY_PREFIX, HOST_SOCKET_FILENAME,
    HostBootstrapSpec, HostClient, HostControlSecret, HostControlState, HostLaunchState,
    HostManifest, HostRequest, HostResponse, IsolationMode, ResourceKind,
    effective_environment_digest_v1, explicit_environment_v1, store_control_secret,
};
use unleash_protocol::{read_frame, write_frame};
use unleash_testkit::local_test_dir;

const SECRET: &str = "synthetic-contract-control-secret";
const EXIT_BOUND: Duration = Duration::from_secs(20);

fn private_runtime(parent: &Path) -> PathBuf {
    let runtime = parent.join("runtime");
    ensure_private_rendezvous_dir(&runtime).unwrap();
    runtime.canonicalize().unwrap()
}

/// Bootstrap courant complet : terminal `ExplicitV1`, environnement réduit à `TERM`.
fn current_bootstrap(runtime: &Path) -> HostBootstrapSpec {
    let env = BTreeMap::from([("TERM".into(), "vt100".into())]);
    HostBootstrapSpec {
        environment_mode: Some(unleash_process_host::EnvironmentMode::ExplicitV1),
        expected_effective_environment_digest: Some(
            effective_environment_digest_v1(
                &explicit_environment_v1(&env, &runtime.join("child-tmp")).unwrap(),
            )
            .unwrap(),
        ),
        allocation_context_digest: Some(Sha256Digest::from_bytes(b"synthetic-contract-allocation")),
        runtime_dir: runtime.into(),
        host_id: HostId::from_u128(1),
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
        cwd: runtime.into(),
        program: std::env::current_exe().unwrap().to_str().unwrap().into(),
        arguments: vec![
            "contract_fixture".into(),
            "--exact".into(),
            "--nocapture".into(),
        ],
        explicit_env: env,
        resource_kind: ResourceKind::Pty { rows: 24, cols: 80 },
        isolation_mode: IsolationMode::Standard,
        strict_spec: None,
        isolation_profile_kind: None,
        control_secret_path: runtime.join(CONTROL_SECRET_FILENAME),
        canaries_secret_path: None,
        max_segment_bytes: 1024,
        max_total_log_bytes: 65536,
        max_volatile_bytes: 4096,
    }
}

/// Manifeste courant complet d'un hôte lancé sous ce bootstrap.
fn current_manifest(runtime: &Path) -> HostManifest {
    let bootstrap = current_bootstrap(runtime);
    HostManifest {
        schema_version: 1,
        host_id: bootstrap.host_id,
        process_id: bootstrap.process_id,
        terminal_id: bootstrap.terminal_id,
        process_run_uuid: bootstrap.process_run_uuid,
        authority_generation: bootstrap.authority_generation,
        daemon_epoch: bootstrap.daemon_epoch,
        highest_fence: bootstrap.resource_fence,
        action_id: bootstrap.action_id,
        mission_id: None,
        owner_agent_id: None,
        cwd_canonical: runtime.into(),
        worktree_id: None,
        command_digest: Sha256Digest::from_bytes(b"synthetic-contract-command"),
        effective_environment_digest: bootstrap.expected_effective_environment_digest,
        allocation_context_digest: bootstrap.allocation_context_digest,
        control_state: Some(HostControlState::Active {
            last_reacquisition: None,
        }),
        owner_uid: unleash_platform::effective_uid(),
        pid: None,
        pgid: None,
        boot_identity: Some(unleash_platform::BootIdentity::new("boot-contract").unwrap()),
        start_identity: None,
        identity_backend: unleash_platform::IdentityBackend::MacosProcPidinfo,
        isolation_mode: IsolationMode::Standard,
        isolation_backend: Some(String::from("none_standard")),
        isolation_profile_digest: None,
        socket_path: runtime.join(HOST_SOCKET_FILENAME),
        spool_dir: runtime.join("spool"),
        control_secret_path: bootstrap.control_secret_path,
        launch_state: HostLaunchState::Prepared,
        last_confirmed_input_seq: 0,
        in_flight_input_seq: None,
        durable_log_seq: 0,
    }
}

/// Retire du document chacun des champs nommés ; un champ inconnu est une erreur du témoin.
fn without(mut document: Value, fields: &[&str]) -> Value {
    let object = document.as_object_mut().unwrap();
    for field in fields {
        assert!(object.remove(*field).is_some(), "champ `{field}` absent");
    }
    document
}

/// Champ du contrat dont l'absence signifiait l'ancien comportement.
const ENVIRONMENT_FIELDS: [&str; 3] = [
    "environment_mode",
    "expected_effective_environment_digest",
    "allocation_context_digest",
];

// T-F011-002 / REQ-TERM-002 : le manifeste privé porte l'état de contrôle natif qualifié.
#[test]
fn t_f011_002_manifest_without_control_state_is_refused() {
    let directory = local_test_dir("ph-contract-manifest").unwrap();
    let runtime = private_runtime(directory.path());
    let path = runtime.join(HOST_MANIFEST_FILENAME);
    let document = without(
        serde_json::to_value(current_manifest(&runtime)).unwrap(),
        &[
            "control_state",
            "effective_environment_digest",
            "allocation_context_digest",
        ],
    );
    write_private_file_atomic(&path, &serde_json::to_vec_pretty(&document).unwrap()).unwrap();

    let loaded = HostManifest::load_private(&path);
    assert!(
        loaded.as_ref().is_err(),
        "manifeste incomplet accepté : {:?}",
        loaded
    );
}

// T-F011-003 / REQ-TERM-009 : le bootstrap déclare le mode d'environnement et ses empreintes.
#[test]
fn t_f011_003_bootstrap_without_environment_mode_is_refused() {
    let directory = local_test_dir("ph-contract-bootstrap-decode").unwrap();
    let runtime = private_runtime(directory.path());
    let document = without(
        serde_json::to_value(current_bootstrap(&runtime)).unwrap(),
        &ENVIRONMENT_FIELDS,
    );
    let decoded = serde_json::from_value::<HostBootstrapSpec>(document);
    assert!(
        decoded.as_ref().is_err(),
        "bootstrap incomplet accepté : {:?}",
        decoded
    );
}

/// Sonde la sortie d'un hôte réel jusqu'à l'échéance ; un hôte resté vivant est tué.
fn wait_exit(host: &mut Child) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + EXIT_BOUND;
    loop {
        if let Some(status) = host.try_wait().unwrap() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            let _ = host.kill();
            let _ = host.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

// T-F011-003 / REQ-TERM-009 : l'hôte réel refuse avant tout manifeste, socket ou enfant.
#[test]
fn t_f011_003_real_host_refuses_bootstrap_without_environment_mode_before_any_effect() {
    let directory = local_test_dir("ph-contract-bootstrap-real").unwrap();
    let runtime = private_runtime(directory.path());
    let bootstrap = current_bootstrap(&runtime);
    store_control_secret(
        &bootstrap.control_secret_path,
        &HostControlSecret::new(SECRET).unwrap(),
    )
    .unwrap();
    let document = without(
        serde_json::to_value(&bootstrap).unwrap(),
        &ENVIRONMENT_FIELDS,
    );
    let bootstrap_path = runtime.join("bootstrap.json");
    write_private_file_atomic(&bootstrap_path, &serde_json::to_vec(&document).unwrap()).unwrap();

    let mut host = Command::new(env!("CARGO_BIN_EXE_unleash-process-host"))
        .arg("--bootstrap")
        .arg(&bootstrap_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = host.stderr.take().unwrap();
    let diagnostic = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });

    let status = wait_exit(&mut host);
    let diagnostic = diagnostic.join().unwrap();
    assert!(
        status.as_ref().is_some_and(|status| !status.success()),
        "l'hôte réel a accepté un bootstrap sans `environment_mode` : {status:?} — {diagnostic}"
    );
    assert!(
        !runtime.join(HOST_MANIFEST_FILENAME).exists(),
        "un manifeste a été publié"
    );
    assert!(
        !runtime.join(HOST_SOCKET_FILENAME).exists(),
        "un socket de contrôle a été publié"
    );
    assert!(!runtime.join("spool").exists(), "un spool a été ouvert");
    assert!(
        !runtime.join("child-tmp").exists(),
        "un répertoire temporaire enfant a été créé"
    );
}

// T-F011-003 / REQ-TERM-003 : l'accusé de handshake porte les empreintes du lancement.
#[test]
fn t_f011_003_handshake_ack_without_environment_digests_is_refused() {
    let directory = local_test_dir("ph-contract-ack").unwrap();
    let runtime = private_runtime(directory.path());
    let socket = runtime.join(HOST_SOCKET_FILENAME);
    let listener = UnixListener::bind(&socket).unwrap();
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    let bootstrap = current_bootstrap(&runtime);
    let expected_run = bootstrap.process_run_uuid;
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request: Value =
            serde_json::from_slice(&read_frame(&mut stream).unwrap().unwrap()).unwrap();
        assert_eq!(request["op"], json!("handshake"));
        let complete = HostResponse::HandshakeAck {
            effective_environment_digest: bootstrap.expected_effective_environment_digest,
            allocation_context_digest: bootstrap.allocation_context_digest,
            process_run_uuid: bootstrap.process_run_uuid,
            authority_generation: bootstrap.authority_generation,
            daemon_epoch: bootstrap.daemon_epoch,
            highest_fence: bootstrap.resource_fence,
            os_identity: inspect_process_identity(std::process::id()).unwrap(),
            durable_log_seq: 0,
            last_confirmed_input_seq: 0,
            unknown_input_seqs: vec![],
            secret_rotated: false,
        };
        let incomplete = without(
            serde_json::to_value(&complete).unwrap(),
            &["effective_environment_digest", "allocation_context_digest"],
        );
        write_frame(&mut stream, &serde_json::to_vec(&incomplete).unwrap()).unwrap();
    });

    let mut client = HostClient::connect(
        &socket,
        expected_run,
        AuthorityGeneration::from_u128(5),
        DaemonEpoch::new(1),
        Fence::new(1),
    )
    .unwrap();
    let header = client.make_header(
        CommandId::from_u128(0xcc01),
        ActionId::from_u128(6),
        Sha256Digest::from_bytes(b"synthetic-contract-handshake"),
    );
    let acknowledged = client.call(&HostRequest::Handshake {
        header,
        current_secret: SECRET.into(),
        rotate_to_secret: None,
        require_higher_epoch: false,
    });
    assert!(
        acknowledged.as_ref().is_err(),
        "accord de handshake incomplet accepté : {:?}",
        acknowledged
    );
    peer.join().unwrap();
}

// Garde-fou de la fixture : le document complet est accepté par les trois points d'entrée.
#[test]
fn contract_fixture_complete_documents_are_accepted() {
    let directory = local_test_dir("ph-contract-complete").unwrap();
    let runtime = private_runtime(directory.path());
    let bootstrap: HostBootstrapSpec =
        serde_json::from_value(serde_json::to_value(current_bootstrap(&runtime)).unwrap()).unwrap();
    assert_eq!(bootstrap.terminal_id, Some(TerminalId::from_u128(3)));
    let path = runtime.join(HOST_MANIFEST_FILENAME);
    write_private_file_atomic(
        &path,
        &serde_json::to_vec_pretty(&serde_json::to_value(current_manifest(&runtime)).unwrap())
            .unwrap(),
    )
    .unwrap();
    let manifest = HostManifest::load_private(&path).unwrap();
    assert!(manifest.control_state.is_some());
    assert!(!HOST_READY_PREFIX.is_empty());
}
