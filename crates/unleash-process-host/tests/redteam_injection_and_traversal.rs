// SPDX-License-Identifier: Apache-2.0
//! Wave 2 Red-Team Security (`g0028-ux-craft-redteam-e2e`):
//! - Vérifie que `unleash-process-host` passe les arguments strictement par `argv` sans jamais
//!   interpoler de shell (`$(touch ...)`, `; touch ...`, `` `id` ``, `| cat /etc/passwd`).
//! - Vérifie le confinement `cwd` : rejet `.claude/` (`INV-046`) et traversée inexistante.

#![expect(clippy::unwrap_used, reason = "Assertions de test de sécurité locales")]

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use unleash_domain::{
    ActionId, AuthorityGeneration, CommandId, DaemonEpoch, Fence, HostId, ProcessId,
    ProcessRunUuid, Sha256Digest,
};
use unleash_process_host::{
    CONTROL_SECRET_FILENAME, EnvironmentMode, HOST_SOCKET_FILENAME, HostBootstrapSpec, HostClient,
    HostControlSecret, HostRequest, HostResponse, IsolationMode, OsIsolationBackendProbe,
    OsProcessInspector, ProcessHostError, ProcessHostServer, ResourceKind,
    effective_environment_digest_v1, explicit_environment_v1, store_control_secret,
};
use unleash_testkit::local_test_dir;

const SECRET: &str = "redteam-process-host-secret";

fn build_spec(runtime: &Path, cwd: &Path, program: &str, args: Vec<String>) -> HostBootstrapSpec {
    let env = BTreeMap::from([("TERM".into(), "vt100".into())]);
    let host_id = HostId::from_u128(0x9901);
    let digest = effective_environment_digest_v1(
        &explicit_environment_v1(
            &env,
            &unleash_process_host::isolated_child_tmp_dir(runtime, &host_id),
        )
        .unwrap(),
    )
    .unwrap();
    let secret_path = runtime.join(CONTROL_SECRET_FILENAME);
    store_control_secret(
        &secret_path,
        &HostControlSecret::new(SECRET.to_owned()).unwrap(),
    )
    .unwrap();
    HostBootstrapSpec {
        protocol_version: unleash_process_host::FencingGate::PROTOCOL_VERSION,
        environment_mode: EnvironmentMode::ExplicitV1,
        expected_effective_environment_digest: digest,
        allocation_context_digest: Sha256Digest::from_bytes(b"rt-process-host-allocation"),
        runtime_dir: runtime.to_path_buf(),
        host_id,
        process_id: ProcessId::from_u128(0x9902),
        terminal_id: None,
        process_run_uuid: ProcessRunUuid::from_u128(0x9903),
        authority_generation: AuthorityGeneration::from_u128(0x9904),
        daemon_epoch: DaemonEpoch::new(1),
        resource_fence: Fence::new(1),
        action_id: ActionId::from_u128(0x9905),
        mission_id: None,
        owner_agent_id: None,
        worktree_id: None,
        resource_kind: ResourceKind::Service,
        program: program.to_owned(),
        arguments: args,
        cwd: cwd.to_path_buf(),
        explicit_env: env,
        isolation_mode: IsolationMode::Standard,
        strict_spec: None,
        isolation_profile_kind: None,
        control_secret_path: secret_path,
        canaries_secret_path: None,
        max_segment_bytes: 65_536,
        max_total_log_bytes: 262_144,
        max_volatile_bytes: 65_536,
    }
}

#[test]
fn rt_sec_process_host_args_are_strictly_argv_never_shell_interpolated() {
    let root = local_test_dir("rt-proc-argv").unwrap();
    let runtime = root.path().join("rt");
    let workspace = root.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    unleash_platform::ensure_private_rendezvous_dir(&runtime).unwrap();
    // macOS symlinke `/var` → `/private/var` : `ExplicitV1` exige des chemins canoniques.
    let runtime = runtime.canonicalize().unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let marker = root.path().join("PWNED_MARKER");

    let evil_args = vec![
        format!("$(touch {})", marker.display()),
        format!("; touch {}", marker.display()),
        format!("`touch {}`", marker.display()),
        String::from("| cat /etc/passwd"),
    ];
    let spec = build_spec(&runtime, &workspace, "/bin/echo", evil_args.clone());
    let server = ProcessHostServer::start(
        &spec,
        &OsIsolationBackendProbe::new(),
        Box::new(OsProcessInspector),
        None,
    )
    .unwrap();
    let server_thread = std::thread::spawn(move || server.serve_until_shutdown());

    let mut client = HostClient::connect(
        &runtime.join(HOST_SOCKET_FILENAME),
        spec.process_run_uuid,
        spec.authority_generation,
        spec.daemon_epoch,
        spec.resource_fence,
    )
    .unwrap();
    let h1 = client.make_header(
        CommandId::from_u128(1),
        spec.action_id,
        Sha256Digest::from_bytes(b"hs"),
    );
    let _ = client
        .call(&HostRequest::Handshake {
            header: h1,
            current_secret: SECRET.into(),
            rotate_to_secret: None,
            require_higher_epoch: false,
        })
        .unwrap();

    // Attendre la fin du processus /bin/echo et lire sa sortie.
    let mut output = String::new();
    for step in 2_u128..40 {
        let h = client.make_header(
            CommandId::from_u128(step),
            spec.action_id,
            Sha256Digest::from_bytes(b"log"),
        );
        if let Ok(HostResponse::LogChunk { result }) = client.call(&HostRequest::ReadLog {
            header: h,
            secret: SECRET.into(),
            after_offset: 0,
            max_bytes: 4096,
            strict_cursor: false,
        }) {
            let mut all = Vec::new();
            for seg in &result.segments {
                all.extend_from_slice(&seg.bytes);
            }
            output = String::from_utf8_lossy(&all).into_owned();
            if output.contains("| cat /etc/passwd") {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    let h_shut = client.make_header(
        CommandId::from_u128(99),
        spec.action_id,
        Sha256Digest::from_bytes(b"shut"),
    );
    let _ = client.call(&HostRequest::Shutdown {
        header: h_shut,
        secret: SECRET.into(),
    });
    let _ = server_thread.join();

    assert!(
        !marker.exists(),
        "CRITIQUE: une métacaractère shell a été exécuté !"
    );
    for expected in &evil_args {
        assert!(
            output.contains(expected),
            "argument littéral manquant dans la sortie echo ({expected:?}) : {output:?}"
        );
    }
}

#[test]
fn rt_sec_process_host_rejects_claude_and_traversal_cwd() {
    let root = local_test_dir("rt-proc-cwd").unwrap();
    let claude_dir = root.path().join(".claude").join("secret");
    std::fs::create_dir_all(&claude_dir).unwrap();
    let claude_dir = claude_dir.canonicalize().unwrap();

    // 1. Rejet absolu `.claude/` (`INV-046`)
    let runtime1 = root.path().join("rt1");
    unleash_platform::ensure_private_rendezvous_dir(&runtime1).unwrap();
    let runtime1 = runtime1.canonicalize().unwrap();
    let spec1 = build_spec(&runtime1, &claude_dir, "/bin/echo", vec!["hi".into()]);
    let err1 = ProcessHostServer::start(
        &spec1,
        &OsIsolationBackendProbe::new(),
        Box::new(OsProcessInspector),
        None,
    )
    .expect_err("cwd sous .claude/ doit être refusé (INV-046)");
    assert!(
        matches!(err1, ProcessHostError::Platform(_)),
        "erreur inattendue pour .claude/ cwd (attendu PlatformError::ForbiddenDocumentationPath) : {err1:?}"
    );

    // 2. Rejet traversée vers chemin inexistant
    let runtime2 = root.path().join("rt2");
    unleash_platform::ensure_private_rendezvous_dir(&runtime2).unwrap();
    let runtime2 = runtime2.canonicalize().unwrap();
    let bad_cwd = root
        .path()
        .join("ws")
        .join("../../definitely-missing-redteam-escape");
    let spec2 = build_spec(&runtime2, &bad_cwd, "/bin/echo", vec!["hi".into()]);
    let err2 = ProcessHostServer::start(
        &spec2,
        &OsIsolationBackendProbe::new(),
        Box::new(OsProcessInspector),
        None,
    )
    .expect_err("traversée cwd invalide doit échouer");
    assert!(
        matches!(err2, ProcessHostError::InvalidArgument { .. }),
        "erreur inattendue pour traversée cwd : {err2:?}"
    );
}
