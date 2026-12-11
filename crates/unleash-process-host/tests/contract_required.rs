// SPDX-License-Identifier: Apache-2.0
//! Contrat courant obligatoire du `process-host` (`REQ-TERM-002`, `REQ-TERM-003`, `REQ-TERM-009`).
//!
//! Un manifeste, un bootstrap ou un accord de handshake qui omet un champ du contrat courant, ou
//! qui porte une autre version du protocole privé, est refusé avant tout effet, avec une erreur
//! typée : aucune valeur par défaut ne restitue un comportement antérieur. L'en-tête d'une
//! commande d'une autre révision est refusé avant traitement par la même erreur, et aucun
//! diagnostic de refus ne recopie le contenu du document.

#![expect(
    clippy::unwrap_used,
    reason = "Fixtures locales et assertions de contrat"
)]

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use unleash_domain::{
    ActionId, AuthorityGeneration, CommandId, DaemonEpoch, Fence, HostId, ProcessId,
    ProcessRunUuid, Sha256Digest, TerminalId, TimestampMs,
};
use unleash_platform::{
    ensure_private_rendezvous_dir, inspect_process_identity, write_private_file_atomic,
};
use unleash_process_host::{
    CONTROL_SECRET_FILENAME, EnvironmentMode, FencingGate, HOST_MANIFEST_FILENAME,
    HOST_SOCKET_FILENAME, HostBootstrapSpec, HostClient, HostCommandHeader, HostControlSecret,
    HostControlState, HostLaunchState, HostManifest, HostRequest, HostResponse, IsolationMode,
    OsIsolationBackendProbe, OsProcessInspector, ProcessHostError, ProcessHostServer, ResourceKind,
    effective_environment_digest_v1, explicit_environment_v1, store_control_secret,
};
use unleash_protocol::{ErrorCode, RetryClass, read_frame, write_frame};
use unleash_testkit::local_test_dir;

const SECRET: &str = "synthetic-contract-control-secret";
const EXIT_BOUND: Duration = Duration::from_secs(20);

/// Hôte réel servi dans ce processus ; arrêté proprement au relâchement.
struct ServedHost {
    server: Arc<ProcessHostServer>,
    thread: Option<std::thread::JoinHandle<Result<(), ProcessHostError>>>,
}

impl ServedHost {
    fn start(spec: &HostBootstrapSpec) -> Self {
        let server = Arc::new(
            ProcessHostServer::start(
                spec,
                &OsIsolationBackendProbe::new(),
                Box::new(OsProcessInspector),
                None,
            )
            .unwrap(),
        );
        let bg_host = Arc::clone(&server);
        let thread = std::thread::spawn(move || bg_host.serve_until_shutdown());
        Self {
            server,
            thread: Some(thread),
        }
    }
}

impl Drop for ServedHost {
    fn drop(&mut self) {
        self.server.request_shutdown();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn private_runtime(parent: &Path) -> PathBuf {
    let runtime = parent.join("runtime");
    ensure_private_rendezvous_dir(&runtime).unwrap();
    runtime.canonicalize().unwrap()
}

/// Bootstrap courant complet : terminal `ExplicitV1`, environnement réduit à `TERM`.
fn current_bootstrap(runtime: &Path) -> HostBootstrapSpec {
    let env = BTreeMap::from([("TERM".into(), "vt100".into())]);
    let host_id = HostId::from_u128(1);
    HostBootstrapSpec {
        protocol_version: unleash_process_host::FencingGate::PROTOCOL_VERSION,
        environment_mode: EnvironmentMode::ExplicitV1,
        expected_effective_environment_digest: effective_environment_digest_v1(
            &explicit_environment_v1(
                &env,
                &unleash_process_host::isolated_child_tmp_dir(runtime, &host_id),
            )
            .unwrap(),
        )
        .unwrap(),
        allocation_context_digest: Sha256Digest::from_bytes(b"synthetic-contract-allocation"),
        runtime_dir: runtime.into(),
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
        schema_version: unleash_process_host::FencingGate::PROTOCOL_VERSION,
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
        control_state: HostControlState::Active {
            last_reacquisition: None,
        },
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

/// Champs du lancement dont l'absence signifiait l'ancien comportement.
const ENVIRONMENT_FIELDS: [&str; 3] = [
    "environment_mode",
    "expected_effective_environment_digest",
    "allocation_context_digest",
];

/// Champs du manifeste et de l'accusé dont l'absence signifiait l'ancien comportement.
const ATTESTATION_FIELDS: [&str; 2] = ["effective_environment_digest", "allocation_context_digest"];

/// Le refus attendu : une violation typée du contrat de `artifact`, jamais un accord amputé.
fn assert_contract_violation<T: std::fmt::Debug>(
    outcome: &Result<T, ProcessHostError>,
    artifact: &'static str,
) {
    assert!(
        matches!(
            outcome,
            Err(ProcessHostError::ContractViolation {
                artifact: refused,
                ..
            }) if *refused == artifact
        ),
        "contrat {artifact} : refus typé attendu, obtenu {outcome:?}"
    );
}

// T-F011-002 / REQ-TERM-002 : le manifeste privé porte l'état de contrôle natif qualifié et les
// empreintes du lancement ; un manifeste amputé est refusé avant toute lecture.
#[test]
fn t_f011_002_manifest_without_control_state_is_refused() {
    let directory = local_test_dir("ph-contract-manifest").unwrap();
    let runtime = private_runtime(directory.path());
    for omitted in [
        vec!["control_state"],
        vec!["effective_environment_digest"],
        vec!["allocation_context_digest"],
        vec![
            "control_state",
            "effective_environment_digest",
            "allocation_context_digest",
        ],
    ] {
        let path = runtime.join(HOST_MANIFEST_FILENAME);
        let document = without(
            serde_json::to_value(current_manifest(&runtime)).unwrap(),
            &omitted,
        );
        write_private_file_atomic(&path, &serde_json::to_vec_pretty(&document).unwrap()).unwrap();
        assert_contract_violation(&HostManifest::load_private(&path), "manifeste host");
    }
}

// T-F011-003 / REQ-TERM-009 : le bootstrap déclare le mode d'environnement et ses empreintes.
#[test]
fn t_f011_003_bootstrap_without_environment_mode_is_refused() {
    let directory = local_test_dir("ph-contract-bootstrap-decode").unwrap();
    let runtime = private_runtime(directory.path());
    for omitted in [
        vec!["environment_mode"],
        vec!["expected_effective_environment_digest"],
        vec!["allocation_context_digest"],
    ] {
        let document = without(
            serde_json::to_value(current_bootstrap(&runtime)).unwrap(),
            &omitted,
        );
        assert_contract_violation(
            &HostBootstrapSpec::decode(&serde_json::to_vec(&document).unwrap()),
            "bootstrap",
        );
    }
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

// T-F011-003 / REQ-TERM-009 : l'hôte réel refuse avant tout manifeste, socket, spool ou enfant.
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
        diagnostic.contains("Contrat bootstrap non respecté")
            && diagnostic.contains("PROTOCOL_INCOMPATIBLE"),
        "diagnostic inattendu : {diagnostic}"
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

/// Pose un champ du document sans indexation.
fn set(document: &mut Value, field: &str, value: Value) {
    document
        .as_object_mut()
        .unwrap()
        .insert(field.to_owned(), value);
}

/// Un pair factice répond au handshake par l'accusé courant complet, modifié par `alter`.
fn handshake_ack_answer(
    alter: impl FnOnce(&mut Value) + Send + 'static,
) -> Result<HostResponse, ProcessHostError> {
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
        assert_eq!(request.get("op"), Some(&json!("handshake")));
        let complete = HostResponse::HandshakeAck {
            protocol_version: FencingGate::PROTOCOL_VERSION,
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
        let mut answered = serde_json::to_value(&complete).unwrap();
        alter(&mut answered);
        write_frame(&mut stream, &serde_json::to_vec(&answered).unwrap()).unwrap();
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
    peer.join().unwrap();
    acknowledged
}

// T-F011-003 / REQ-TERM-003 : l'accusé de handshake porte les empreintes du lancement ; un accord
// amputé n'est jamais interprété par le client.
#[test]
fn t_f011_003_handshake_ack_without_environment_digests_is_refused() {
    assert_contract_violation(
        &handshake_ack_answer(|answered| {
            *answered = without(std::mem::take(answered), &ATTESTATION_FIELDS);
        }),
        "réponse host",
    );
}

/// Version du protocole privé de la révision précédente : un document qui la porte, complet par
/// ailleurs, est refusé avant tout effet.
const PREVIOUS_PROTOCOL_VERSION: u32 = FencingGate::PROTOCOL_VERSION - 1;

// T-F011-002 / REQ-TERM-002 : un manifeste de la révision précédente n'est pas relu.
#[test]
fn t_f011_002_manifest_at_previous_protocol_version_is_refused() {
    let directory = local_test_dir("ph-contract-manifest-version").unwrap();
    let runtime = private_runtime(directory.path());
    let mut manifest = current_manifest(&runtime);
    manifest.schema_version = PREVIOUS_PROTOCOL_VERSION;
    let path = runtime.join(HOST_MANIFEST_FILENAME);
    write_private_file_atomic(&path, &serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    assert_contract_violation(&HostManifest::load_private(&path), "manifeste host");
}

// T-F011-003 / REQ-TERM-009 : un bootstrap de la révision précédente n'est pas décodé.
#[test]
fn t_f011_003_bootstrap_at_previous_protocol_version_is_refused() {
    let directory = local_test_dir("ph-contract-bootstrap-version").unwrap();
    let runtime = private_runtime(directory.path());
    let mut bootstrap = current_bootstrap(&runtime);
    bootstrap.protocol_version = PREVIOUS_PROTOCOL_VERSION;
    assert_contract_violation(
        &HostBootstrapSpec::decode(&serde_json::to_vec(&bootstrap).unwrap()),
        "bootstrap",
    );
}

// T-F011-003 / REQ-TERM-009 : le binaire réel refuse un bootstrap d'une autre révision du
// protocole privé avant tout manifeste, socket, spool ou répertoire enfant.
#[test]
fn t_f011_003_real_host_refuses_bootstrap_at_previous_protocol_version_before_any_effect() {
    let directory = local_test_dir("ph-contract-bootstrap-version-real").unwrap();
    let runtime = private_runtime(directory.path());
    let mut bootstrap = current_bootstrap(&runtime);
    store_control_secret(
        &bootstrap.control_secret_path,
        &HostControlSecret::new(SECRET).unwrap(),
    )
    .unwrap();
    bootstrap.protocol_version = PREVIOUS_PROTOCOL_VERSION;
    let bootstrap_path = runtime.join("bootstrap.json");
    write_private_file_atomic(&bootstrap_path, &serde_json::to_vec(&bootstrap).unwrap()).unwrap();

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
        "l'hôte réel a accepté un bootstrap d'une autre version : {status:?} — {diagnostic}"
    );
    assert!(
        diagnostic.contains("Contrat bootstrap non respecté")
            && diagnostic.contains("PROTOCOL_INCOMPATIBLE")
            && diagnostic.contains("version du protocole privé"),
        "diagnostic inattendu : {diagnostic}"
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

// T-F011-003 / REQ-TERM-003 : un accord de la révision précédente n'est jamais interprété.
#[test]
fn t_f011_003_handshake_ack_at_previous_protocol_version_is_refused() {
    assert_contract_violation(
        &handshake_ack_answer(|answered| {
            set(
                answered,
                "protocol_version",
                json!(PREVIOUS_PROTOCOL_VERSION),
            );
        }),
        "accord de handshake",
    );
}

// T-F011-003 / REQ-TERM-003 : l'en-tête d'une commande d'une autre révision du protocole privé est
// refusé avant traitement, par la même erreur que le manifeste, le bootstrap et l'accusé.
#[test]
fn t_f011_003_command_header_at_previous_protocol_version_is_refused_before_processing() {
    let directory = local_test_dir("ph-contract-command-version").unwrap();
    let runtime = private_runtime(directory.path());
    let bootstrap = current_bootstrap(&runtime);
    store_control_secret(
        &bootstrap.control_secret_path,
        &HostControlSecret::new(SECRET).unwrap(),
    )
    .unwrap();
    let host = ServedHost::start(&bootstrap);
    let mut client = HostClient::connect(
        host.server.socket_path(),
        bootstrap.process_run_uuid,
        bootstrap.authority_generation,
        bootstrap.daemon_epoch,
        bootstrap.resource_fence,
    )
    .unwrap();

    // Un en-tête d'une autre révision, portant un fence supérieur : traité, il avancerait le
    // fence de l'hôte et écrirait l'entrée.
    let previous = HostCommandHeader {
        protocol_version: PREVIOUS_PROTOCOL_VERSION,
        resource_fence: Fence::new(7),
        ..client.make_header(
            CommandId::from_u128(0xcc10),
            ActionId::from_u128(6),
            Sha256Digest::from_bytes(b"synthetic-command-version"),
        )
    };
    let HostResponse::Error { error } = client
        .call(&HostRequest::SendInput {
            header: previous,
            secret: SECRET.into(),
            input_seq: 1,
            payload_bytes: b"must-not-be-written".to_vec(),
            now_ms: TimestampMs::new(1),
        })
        .unwrap()
    else {
        panic!("une commande d'une autre révision a été traitée");
    };
    assert_eq!(error.code, ErrorCode::ProtocolIncompatible, "{error:?}");
    assert_eq!(error.retry_class, RetryClass::Never);
    assert_eq!(error.command_id, Some(CommandId::from_u128(0xcc10)));

    // Rien n'a été traité : le fence n'a pas avancé et aucune entrée n'est engagée.
    let HostResponse::HandshakeAck { highest_fence, .. } = client
        .call(&HostRequest::Handshake {
            header: client.make_header(
                CommandId::from_u128(0xcc11),
                ActionId::from_u128(6),
                Sha256Digest::from_bytes(b"synthetic-command-version-check"),
            ),
            current_secret: SECRET.into(),
            rotate_to_secret: None,
            require_higher_epoch: false,
        })
        .unwrap()
    else {
        panic!("le handshake à la version courante doit passer");
    };
    assert_eq!(highest_fence, bootstrap.resource_fence);
    let HostResponse::ReconcileState {
        last_confirmed_input_seq,
        unknown_input_seqs,
        ..
    } = client
        .call(&HostRequest::Reconcile {
            header: client.make_header(
                CommandId::from_u128(0xcc12),
                ActionId::from_u128(6),
                Sha256Digest::from_bytes(b"synthetic-command-reconcile"),
            ),
            secret: SECRET.into(),
        })
        .unwrap()
    else {
        panic!("état de réconciliation attendu");
    };
    assert_eq!((last_confirmed_input_seq, unknown_input_seqs), (0, vec![]));
}

// Valeur et nom de champ qui ne doivent jamais paraître dans un diagnostic de refus.
const DOCUMENT_CANARY: &str = "UN-MONTRE-PAS-CETTE-VALEUR";

// REQ-TERM-002 : un refus typé ne recopie aucun contenu du document, ni dans son détail, ni dans
// son affichage, ni dans sa projection filaire.
#[test]
fn t_f011_003_contract_violation_detail_carries_no_document_content() {
    let directory = local_test_dir("ph-contract-detail").unwrap();
    let runtime = private_runtime(directory.path());
    let complete = serde_json::to_value(current_bootstrap(&runtime)).unwrap();
    for (label, document) in [
        (
            "valeur d'un type inattendu",
            set_cloned(
                complete.clone(),
                "max_segment_bytes",
                json!(DOCUMENT_CANARY),
            ),
        ),
        (
            "variante inconnue",
            set_cloned(complete.clone(), "environment_mode", json!(DOCUMENT_CANARY)),
        ),
        (
            "champ inconnu",
            set_cloned(complete.clone(), DOCUMENT_CANARY, json!(1)),
        ),
    ] {
        let refused = HostBootstrapSpec::decode(&serde_json::to_vec(&document).unwrap());
        let Err(error) = &refused else {
            panic!("{label} : refus typé attendu, obtenu {refused:?}");
        };
        let ProcessHostError::ContractViolation { detail, .. } = error else {
            panic!("{label} : violation de contrat attendue, obtenue {error:?}");
        };
        assert!(
            !detail.contains(DOCUMENT_CANARY),
            "{label} : le détail recopie le document : {detail}"
        );
        assert!(
            !error.to_string().contains(DOCUMENT_CANARY),
            "{label} : l'affichage recopie le document"
        );
        assert!(
            !error.to_ipc_error(None).message.contains(DOCUMENT_CANARY),
            "{label} : la projection filaire recopie le document"
        );
    }
}

/// Copie du document avec un champ posé, sans le modifier.
fn set_cloned(mut document: Value, field: &str, value: Value) -> Value {
    set(&mut document, field, value);
    document
}

// T-F011-003 / REQ-TERM-002 / REQ-TERM-003 : une commande amputée de `protocol_version`, portant
// un type inattendu ou un champ inconnu sur la socket privée est refusée avant traitement par
// `ProtocolIncompatible` / `Never`, sans jamais recopier de contenu ni de secret.
#[test]
fn t_f011_003_command_without_protocol_version_is_refused_without_leaking_content() {
    let directory = local_test_dir("ph-contract-command-decode").unwrap();
    let runtime = private_runtime(directory.path());
    let bootstrap = current_bootstrap(&runtime);
    store_control_secret(
        &bootstrap.control_secret_path,
        &HostControlSecret::new(SECRET).unwrap(),
    )
    .unwrap();
    let host = ServedHost::start(&bootstrap);
    let mut client = HostClient::connect(
        host.server.socket_path(),
        bootstrap.process_run_uuid,
        bootstrap.authority_generation,
        bootstrap.daemon_epoch,
        bootstrap.resource_fence,
    )
    .unwrap();
    let header = client.make_header(
        CommandId::from_u128(0xcc20),
        ActionId::from_u128(6),
        Sha256Digest::from_bytes(b"synthetic-command-decode"),
    );
    let base = serde_json::to_value(HostRequest::SendInput {
        header,
        secret: SECRET.into(),
        input_seq: 1,
        payload_bytes: b"must-not-be-written".to_vec(),
        now_ms: TimestampMs::new(1),
    })
    .unwrap();

    let mut missing_version = base.clone();
    let header_node = missing_version.get_mut("header").unwrap();
    let fields = header_node.as_object_mut().unwrap();
    assert!(fields.remove("protocol_version").is_some());
    let bad_type = set_cloned(base.clone(), "input_seq", json!(DOCUMENT_CANARY));
    let unknown_field = set_cloned(base, DOCUMENT_CANARY, json!(1));

    let mut stream = UnixStream::connect(host.server.socket_path()).unwrap();
    for (label, frame) in [
        ("en-tête amputé de protocol_version", missing_version),
        ("valeur canari de type inattendu", bad_type),
        ("champ canari inconnu", unknown_field),
    ] {
        let raw = serde_json::to_vec(&frame).unwrap();
        write_frame(&mut stream, &raw).unwrap();
        let reply = read_frame(&mut stream).unwrap().unwrap();
        let HostResponse::Error { error } = serde_json::from_slice(&reply).unwrap() else {
            panic!("{label} : refus typé attendu");
        };
        assert_eq!(
            error.code,
            ErrorCode::ProtocolIncompatible,
            "{label} : {error:?}"
        );
        assert_eq!(error.retry_class, RetryClass::Never, "{label}");
        let message = &error.message;
        assert!(
            !message.contains(DOCUMENT_CANARY),
            "{label} : la réponse recopie le contenu : {message}"
        );
        assert!(
            !message.contains(SECRET),
            "{label} : la réponse recopie le secret"
        );
    }

    let reconcile_header = client.make_header(
        CommandId::from_u128(0xcc21),
        ActionId::from_u128(6),
        Sha256Digest::from_bytes(b"synthetic-command-decode-check"),
    );
    let HostResponse::ReconcileState {
        last_confirmed_input_seq,
        unknown_input_seqs,
        ..
    } = client
        .call(&HostRequest::Reconcile {
            header: reconcile_header,
            secret: SECRET.into(),
        })
        .unwrap()
    else {
        panic!("état de réconciliation attendu");
    };
    assert_eq!((last_confirmed_input_seq, unknown_input_seqs), (0, vec![]));
}

// Garde-fou des témoins : les documents complets sont acceptés par les trois points d'entrée et
// un document illisible reste une erreur de décodage, pas une violation de contrat.
#[test]
fn contract_fixture_complete_documents_are_accepted_and_unreadable_ones_stay_decode_errors() {
    let directory = local_test_dir("ph-contract-complete").unwrap();
    let runtime = private_runtime(directory.path());
    let bootstrap: HostBootstrapSpec =
        HostBootstrapSpec::decode(&serde_json::to_vec(&current_bootstrap(&runtime)).unwrap())
            .unwrap();
    assert_eq!(bootstrap.environment_mode, EnvironmentMode::ExplicitV1);
    let path = runtime.join(HOST_MANIFEST_FILENAME);
    write_private_file_atomic(
        &path,
        &serde_json::to_vec_pretty(&serde_json::to_value(current_manifest(&runtime)).unwrap())
            .unwrap(),
    )
    .unwrap();
    let manifest = HostManifest::load_private(&path).unwrap();
    assert_eq!(
        manifest.control_state,
        HostControlState::Active {
            last_reacquisition: None
        }
    );
    assert_eq!(
        manifest.allocation_context_digest,
        bootstrap.allocation_context_digest
    );
    assert!(matches!(
        HostBootstrapSpec::decode(b"{not json"),
        Err(ProcessHostError::Json(_))
    ));
}
