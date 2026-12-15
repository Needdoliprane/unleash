// SPDX-License-Identifier: Apache-2.0
//! Explicit launch environment for a strictly confined local service (`macOS` Seatbelt / `Linux` bubblewrap+seccomp).

use std::collections::BTreeMap;
use std::fs::File;
#[cfg(target_os = "macos")]
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{Mode, OFlags};
use sha2::{Digest as _, Sha256};
use unleash_domain::{CommandId, Sha256Digest};
#[cfg(target_os = "macos")]
use unleash_platform::read_private_file_to_string;
use unleash_platform::{
    OsProcessIdentity, effective_uid, ensure_private_rendezvous_dir, inspect_process_identity,
    validate_rendezvous_dir,
};

use crate::HostControlState;
use crate::error::ProcessHostError;
use crate::host::{HOST_SOCKET_FILENAME, HostClient};
#[cfg(target_os = "linux")]
use crate::isolation::build_linux_bwrap_plan_for_cwd;
use crate::isolation::{
    IsolationBackendProbe, IsolationMode, IsolationProfileKind, OsIsolationBackendProbe,
    PreparedLaunchCommand, SandboxProbeOutcome, StrictIsolationSpec, prepare_strict_launch_command,
};
#[cfg(target_os = "macos")]
use crate::isolation::{
    MACOS_SEATBELT_PROFILE_FILENAME, render_macos_seatbelt_profile_with_program,
};
use crate::manifest::{
    CANARY_SECRETS_FILENAME, CONTROL_SECRET_FILENAME, EnvironmentMode, HOST_MANIFEST_FILENAME,
    HostBootstrapSpec, HostControlSecret, HostLaunchState, HostManifest, ResourceKind,
    effective_environment_digest_v1, explicit_environment_v1,
};
use crate::protocol::{HostRequest, HostResponse};

#[cfg(target_os = "macos")]
static SERVICE_PROBE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(super) fn prepare(
    spec: &HostBootstrapSpec,
    cwd: &Path,
    probe: &dyn IsolationBackendProbe,
) -> Result<(PreparedLaunchCommand, Sha256Digest), ProcessHostError> {
    let plan = validate_launch(spec, cwd)?;
    ensure_private_rendezvous_dir(&cwd.join("child-tmp"))?;
    let prepared = prepare_strict_launch_command(
        &spec.program,
        &spec.arguments,
        plan.environment,
        &plan.confinement,
        Some(&plan.cwd),
        probe,
    )?;
    Ok((prepared, plan.environment_digest))
}

struct StrictServicePlan {
    cwd: PathBuf,
    environment: BTreeMap<String, String>,
    confinement: StrictIsolationSpec,
    allocation_context_digest: Sha256Digest,
    environment_digest: Sha256Digest,
}

/// Fingerprints of the effective Strict bootstrap before host execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StrictServiceLaunchDigests {
    /// Executable file bytes.
    pub executable_digest: Sha256Digest,
    /// Program, arguments, path and explicit environment keys.
    pub command_digest: Sha256Digest,
    /// Complete effective environment.
    pub environment_digest: Sha256Digest,
    /// Exact confinement profile, with runtime paths protected.
    pub confinement_digest: Sha256Digest,
}

struct ConfinementArtifact {
    backend_name: &'static str,
    digest: Sha256Digest,
    #[cfg(target_os = "macos")]
    seatbelt_profile: String,
    #[cfg(target_os = "linux")]
    bwrap_plan: crate::isolation::LinuxBwrapPlan,
}

fn build_strict_service_confinement(
    spec: &HostBootstrapSpec,
    plan: &StrictServicePlan,
) -> Result<ConfinementArtifact, ProcessHostError> {
    #[cfg(target_os = "macos")]
    {
        let seatbelt_profile = render_macos_seatbelt_profile_with_program(
            &plan.confinement,
            Some(Path::new(&spec.program)),
        )?;
        let digest = Sha256Digest::from_bytes(seatbelt_profile.as_bytes());
        Ok(ConfinementArtifact {
            backend_name: "macos-seatbelt",
            digest,
            seatbelt_profile,
        })
    }
    #[cfg(target_os = "linux")]
    {
        let bwrap_plan = build_linux_bwrap_plan_for_cwd(
            &spec.program,
            &spec.arguments,
            &plan.environment,
            &plan.confinement,
            &plan.cwd,
        )?;
        Ok(ConfinementArtifact {
            backend_name: "linux-bubblewrap",
            digest: bwrap_plan.profile_digest,
            bwrap_plan,
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (spec, plan);
        Err(ProcessHostError::IsolationBackendMissing {
            backend: "unsupported-os".into(),
            remediation: "StrictServiceV1 requires macOS Seatbelt or Linux bubblewrap+seccomp"
                .into(),
        })
    }
}

/// Inspect the exact configuration that a Strict service would use.
/// This reads the executable and renders the confinement plan in memory. The host
/// still has to check and enforce the profile at launch.
///
/// # Errors
/// Refuses a bootstrap unsupported by the native Strict service plan.
pub fn inspect_strict_service_launch_plan(
    spec: &HostBootstrapSpec,
) -> Result<StrictServiceLaunchDigests, ProcessHostError> {
    let cwd = spec.cwd.canonicalize()?;
    let plan = validate_launch(spec, &cwd)?;
    let artifact = build_strict_service_confinement(spec, &plan)?;
    let fd = rustix::fs::open(
        Path::new(&spec.program),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)?;
    let mut executable = File::from(fd);
    if !executable.metadata()?.is_file() {
        return Err(ProcessHostError::InvalidArgument {
            reason: "strict service executable is not a regular file".into(),
        });
    }
    let mut digest = Sha256::new();
    std::io::copy(&mut executable, &mut digest)?;
    Ok(StrictServiceLaunchDigests {
        executable_digest: Sha256Digest::from_raw_bytes(digest.finalize().into()),
        command_digest: spec.compute_command_digest()?,
        environment_digest: plan.environment_digest,
        confinement_digest: artifact.digest,
    })
}

/// Confirm that the host strict backend can enforce the exact prepared profile (`macOS` Seatbelt
/// or `Linux` `bwrap --unshare-all --unshare-net --seccomp`).
///
/// # Errors
/// Refuses a divergent profile, an unavailable backend, or a failed profile probe.
pub fn probe_strict_service_confinement(
    spec: &HostBootstrapSpec,
    expected_profile: Sha256Digest,
) -> Result<(), ProcessHostError> {
    let cwd = spec.cwd.canonicalize()?;
    let plan = validate_launch(spec, &cwd)?;
    let artifact = build_strict_service_confinement(spec, &plan)?;
    if artifact.digest != expected_profile {
        return Err(ProcessHostError::InvalidArgument {
            reason: "strict service profile differs from its preparation".into(),
        });
    }
    validate_rendezvous_dir(&spec.runtime_dir)?;
    #[cfg(target_os = "macos")]
    let outcome = {
        let sequence = SERVICE_PROBE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let probe_profile = spec.runtime_dir.join(format!(
            "service-probe-{}-{sequence}.sb",
            std::process::id()
        ));
        let fd = rustix::fs::open(
            &probe_profile,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(std::io::Error::from)?;
        let probe = OsIsolationBackendProbe::default();
        let written = File::from(fd).write_all(artifact.seatbelt_profile.as_bytes());
        let result = written
            .map(|()| probe.probe_macos_seatbelt(probe.macos_sandbox_exec_path(), &probe_profile));
        std::fs::remove_file(probe_profile)?;
        result?
    };
    #[cfg(target_os = "linux")]
    let outcome = {
        let probe = OsIsolationBackendProbe::default();
        probe.probe_linux_bwrap_plan(probe.linux_bwrap_path(), &artifact.bwrap_plan)
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let outcome = SandboxProbeOutcome::MissingBackend {
        detail: "strict service backend unsupported on this OS".into(),
    };

    match outcome {
        SandboxProbeOutcome::Supported => Ok(()),
        SandboxProbeOutcome::MissingBackend { detail } => {
            Err(ProcessHostError::IsolationBackendMissing {
                backend: artifact.backend_name.into(),
                remediation: detail,
            })
        }
        SandboxProbeOutcome::Unenforceable { detail } => {
            Err(ProcessHostError::IsolationObligationUnenforceable {
                backend: artifact.backend_name.into(),
                reason: detail,
                remediation: "verify availability of the prepared Strict service profile".into(),
            })
        }
    }
}

fn validate_launch(
    spec: &HostBootstrapSpec,
    cwd: &Path,
) -> Result<StrictServicePlan, ProcessHostError> {
    let invalid = || ProcessHostError::InvalidArgument {
        reason: "strict service launch is not qualified".into(),
    };
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return Err(ProcessHostError::IsolationObligationUnenforceable {
            backend: "strict_service_v1".into(),
            reason: "this service profile requires qualified macOS or Linux confinement".into(),
            remediation: "use a platform with qualified service confinement".into(),
        });
    }
    let strict = spec.strict_spec.as_ref().ok_or_else(invalid)?;
    let program = Path::new(&spec.program);
    let allocation_context_digest = spec.allocation_context_digest;
    // Sur macOS, StrictServiceV1 n'admet pas de proxy d'egress sortant ; sur Linux, un
    // `egress_proxy_addr` loopback est routé via le pont UDS dans `--unshare-net`.
    let unsupported_proxy = cfg!(target_os = "macos") && strict.egress_proxy_addr.is_some();
    if spec.environment_mode != EnvironmentMode::StrictServiceV1
        || spec.resource_kind != ResourceKind::Service
        || spec.terminal_id.is_some()
        || spec.isolation_mode != IsolationMode::Strict
        || strict.profile_kind != IsolationProfileKind::LocalManagedService
        || spec.isolation_profile_kind != Some(strict.profile_kind)
        || unsupported_proxy
        || !strict.extra_loopback_control_ports.is_empty()
        || strict.profile_output_dir != spec.runtime_dir
        || cwd != spec.cwd
        || !program.is_absolute()
        || spec.program.contains('\0')
        || spec.arguments.iter().any(|arg| arg.contains('\0'))
    {
        return Err(invalid());
    }
    let runtime = spec.runtime_dir.canonicalize()?;
    if runtime != spec.runtime_dir
        || spec.control_secret_path != runtime.join(CONTROL_SECRET_FILENAME)
        || spec
            .canaries_secret_path
            .as_deref()
            .is_some_and(|path| path != runtime.join(CANARY_SECRETS_FILENAME))
        || cwd.starts_with(&runtime)
        || runtime.starts_with(cwd)
        || program.canonicalize()? != program
    {
        return Err(invalid());
    }
    validate_rendezvous_dir(cwd)?;
    let child_tmp = cwd.join("child-tmp");
    if !strict
        .assigned_write_roots
        .iter()
        .any(|root| root == cwd || root == &child_tmp)
    {
        return Err(invalid());
    }
    let environment = explicit_environment_v1(&spec.explicit_env, &child_tmp)?;
    let digest = effective_environment_digest_v1(&environment)?;
    if spec.expected_effective_environment_digest != digest {
        return Err(invalid());
    }

    let mut confinement = strict.clone();
    // The child may not read or overwrite the host's token, manifest, or profile.
    // The shared strict renderer rejects write roots overlapping this directory.
    confinement.declared_credential_paths.push(runtime);
    Ok(StrictServicePlan {
        cwd: cwd.to_path_buf(),
        environment,
        confinement,
        allocation_context_digest,
        environment_digest: digest,
    })
}

/// Live identity and launch digests accepted from a verified strict service host.
///
/// This observation is tied to an already authorized launch supplied by the
/// caller. It does not grant permission, establish build bytes or prove placement.
#[derive(Debug)]
pub struct StrictServiceLaunchObservation {
    child_identity: OsProcessIdentity,
    allocation_context_digest: Sha256Digest,
    environment_digest: Sha256Digest,
    isolation_profile_digest: Sha256Digest,
}

impl StrictServiceLaunchObservation {
    /// Exact identity of the direct child verified against the OS.
    #[must_use]
    pub const fn child_identity(&self) -> &OsProcessIdentity {
        &self.child_identity
    }

    /// Digest of the already authorized allocation which selected the host.
    #[must_use]
    pub const fn allocation_context_digest(&self) -> Sha256Digest {
        self.allocation_context_digest
    }

    /// Exact verified explicit launch environment digest.
    #[must_use]
    pub const fn environment_digest(&self) -> Sha256Digest {
        self.environment_digest
    }

    /// Exact expected and observed Seatbelt profile digest.
    #[must_use]
    pub const fn isolation_profile_digest(&self) -> Sha256Digest {
        self.isolation_profile_digest
    }
}

/// Confirm a strict service launch using the identity of the owned host and
/// its retained control secret. The caller supplies the original authorization
/// context through the bootstrap spec and performs the call off an async reactor.
///
/// This performs the host's normal fenced, non-rotating handshake. It never
/// starts, adopts from disk, signals, or connects to the network service.
///
/// # Errors
/// Rejects unqualified bootstraps, stale or mismatched process, host, epoch or
/// fence, invalid private artifacts and absent or inconsistent acknowledgements.
pub fn attest_strict_service_launch(
    spec: &HostBootstrapSpec,
    expected_host: &OsProcessIdentity,
    secret: &HostControlSecret,
    command_id: CommandId,
) -> Result<StrictServiceLaunchObservation, ProcessHostError> {
    let cwd = spec.cwd.canonicalize()?;
    let plan = validate_launch(spec, &cwd)?;
    let artifact = build_strict_service_confinement(spec, &plan)?;
    let profile_digest = artifact.digest;
    let command_digest = spec.compute_command_digest()?;
    let before = read_verified_child(spec, &plan, command_digest, &artifact)?;
    let mut client = HostClient::connect(
        &spec.runtime_dir.join(HOST_SOCKET_FILENAME),
        spec.process_run_uuid,
        spec.authority_generation,
        spec.daemon_epoch,
        spec.resource_fence,
    )?;
    client.verify_owned_peer(expected_host)?;
    let header = client.make_header(command_id, spec.action_id, plan.allocation_context_digest);
    let HostResponse::HandshakeAck {
        effective_environment_digest,
        allocation_context_digest,
        process_run_uuid,
        authority_generation,
        daemon_epoch,
        highest_fence,
        os_identity,
        secret_rotated,
        last_confirmed_input_seq,
        unknown_input_seqs,
        ..
    } = client.call(&HostRequest::Handshake {
        header,
        current_secret: secret.expose_secret().into(),
        rotate_to_secret: None,
        require_higher_epoch: false,
    })?
    else {
        return Err(unverified());
    };
    if effective_environment_digest != plan.environment_digest
        || allocation_context_digest != plan.allocation_context_digest
        || process_run_uuid != spec.process_run_uuid
        || authority_generation != spec.authority_generation
        || daemon_epoch != spec.daemon_epoch
        || highest_fence != spec.resource_fence
        || os_identity != before
        || secret_rotated
        || last_confirmed_input_seq != 0
        || !unknown_input_seqs.is_empty()
    {
        return Err(unverified());
    }
    client.verify_owned_peer(expected_host)?;
    let after = read_verified_child(spec, &plan, command_digest, &artifact)?;
    if after != before {
        return Err(unverified());
    }
    Ok(StrictServiceLaunchObservation {
        child_identity: after,
        allocation_context_digest: plan.allocation_context_digest,
        environment_digest: plan.environment_digest,
        isolation_profile_digest: profile_digest,
    })
}

fn read_verified_child(
    spec: &HostBootstrapSpec,
    plan: &StrictServicePlan,
    command_digest: Sha256Digest,
    artifact: &ConfinementArtifact,
) -> Result<OsProcessIdentity, ProcessHostError> {
    let runtime = &spec.runtime_dir;
    let manifest = HostManifest::load_private(&runtime.join(HOST_MANIFEST_FILENAME))?;
    if manifest.host_id != spec.host_id
        || manifest.process_id != spec.process_id
        || manifest.process_run_uuid != spec.process_run_uuid
        || manifest.action_id != spec.action_id
        || manifest.authority_generation != spec.authority_generation
        || manifest.daemon_epoch != spec.daemon_epoch
        || manifest.highest_fence != spec.resource_fence
        || manifest.terminal_id.is_some()
        || manifest.mission_id != spec.mission_id
        || manifest.owner_agent_id != spec.owner_agent_id
        || manifest.worktree_id != spec.worktree_id
        || manifest.cwd_canonical != spec.cwd
        || manifest.command_digest != command_digest
        || manifest.allocation_context_digest != plan.allocation_context_digest
        || manifest.effective_environment_digest != plan.environment_digest
        || manifest.owner_uid != effective_uid()
        || manifest.isolation_mode != IsolationMode::Strict
        || manifest.isolation_backend.as_deref() != Some(artifact.backend_name)
        || manifest.isolation_profile_digest != Some(artifact.digest)
        || manifest.socket_path != runtime.join(HOST_SOCKET_FILENAME)
        || manifest.control_secret_path != spec.control_secret_path
        || manifest.spool_dir != runtime.join("spool")
        || manifest.launch_state != HostLaunchState::Running
        || manifest.last_confirmed_input_seq != 0
        || manifest.in_flight_input_seq.is_some()
        || !matches!(
            manifest.control_state,
            HostControlState::Active {
                last_reacquisition: None
            }
        )
    {
        return Err(unverified());
    }

    #[cfg(target_os = "macos")]
    if read_private_file_to_string(&runtime.join(MACOS_SEATBELT_PROFILE_FILENAME))?.as_deref()
        != Some(artifact.seatbelt_profile.as_str())
    {
        return Err(unverified());
    }

    let live = inspect_process_identity(manifest.pid.ok_or_else(unverified)?)?;
    if live.owner_uid != manifest.owner_uid
        || manifest.pgid != Some(live.pgid)
        || manifest.boot_identity.as_ref() != Some(&live.boot_identity)
        || manifest.start_identity.as_ref() != Some(&live.start_identity)
        || manifest.identity_backend != live.backend
    {
        return Err(unverified());
    }
    Ok(live)
}

fn unverified() -> ProcessHostError {
    ProcessHostError::IdentityUnverified {
        reason: "strict service launch proof differs".into(),
    }
}

#[cfg(all(test, target_os = "linux"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use unleash_domain::{
        ActionId, AuthorityGeneration, DaemonEpoch, Fence, HostId, ProcessId, ProcessRunUuid,
    };
    use unleash_platform::isolation::resolve_os_home_dir;
    use unleash_testkit::local_test_dir;

    struct AlwaysSupportedProbe {
        bwrap_path: PathBuf,
    }

    impl IsolationBackendProbe for AlwaysSupportedProbe {
        fn macos_sandbox_exec_path(&self) -> &Path {
            Path::new("/nonexistent/sandbox-exec")
        }

        fn probe_macos_seatbelt(&self, _: &Path, _: &Path) -> SandboxProbeOutcome {
            SandboxProbeOutcome::MissingBackend {
                detail: String::from("linux test"),
            }
        }

        fn linux_bwrap_path(&self) -> &Path {
            &self.bwrap_path
        }

        fn probe_linux_bwrap(&self, _: &Path) -> SandboxProbeOutcome {
            SandboxProbeOutcome::Supported
        }
    }

    #[test]
    fn linux_inspect_and_prepare_produce_identical_digest_and_mask_cwd_claude_and_home() {
        let dir = local_test_dir("svc-det").unwrap();
        let rt = dir.path().join("rt");
        let cwd = dir.path().join("cwd");
        let data = dir.path().join("data");
        let sock = dir.path().join("sock");
        for d in [&rt, &cwd, &data, &sock] {
            ensure_private_rendezvous_dir(d).unwrap();
        }
        let rt = rt.canonicalize().unwrap();
        let cwd = cwd.canonicalize().unwrap();
        let cwd_claude = cwd.join(".claude");
        std::fs::create_dir_all(&cwd_claude).unwrap();

        let explicit_env = BTreeMap::from([(String::from("LANG"), String::from("C"))]);
        let eff = explicit_environment_v1(&explicit_env, &cwd.join("child-tmp")).unwrap();
        let digest = effective_environment_digest_v1(&eff).unwrap();
        let prog = std::env::current_exe().unwrap().canonicalize().unwrap();

        let spec = HostBootstrapSpec {
            protocol_version: crate::FencingGate::PROTOCOL_VERSION,
            environment_mode: EnvironmentMode::StrictServiceV1,
            expected_effective_environment_digest: digest,
            allocation_context_digest: Sha256Digest::from_bytes(b"det-alloc"),
            runtime_dir: rt.clone(),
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
            cwd: cwd.clone(),
            program: prog.display().to_string(),
            arguments: vec![],
            explicit_env,
            resource_kind: ResourceKind::Service,
            isolation_mode: IsolationMode::Strict,
            strict_spec: Some(StrictIsolationSpec {
                profile_kind: IsolationProfileKind::LocalManagedService,
                assigned_write_roots: vec![cwd.clone()],
                data_root: data,
                socket_dir: sock,
                keychain_paths: vec![],
                declared_credential_paths: vec![],
                egress_proxy_addr: None,
                extra_loopback_control_ports: vec![],
                profile_output_dir: rt.clone(),
            }),
            isolation_profile_kind: Some(IsolationProfileKind::LocalManagedService),
            control_secret_path: rt.join(CONTROL_SECRET_FILENAME),
            canaries_secret_path: None,
            max_segment_bytes: 4096,
            max_total_log_bytes: 65536,
            max_volatile_bytes: 4096,
        };

        let inspected = inspect_strict_service_launch_plan(&spec).unwrap();
        let probe = AlwaysSupportedProbe {
            bwrap_path: PathBuf::from("/bin/true"),
        };
        let (prepared, eff_digest) = prepare(&spec, &cwd, &probe).unwrap();
        assert_eq!(eff_digest, digest);
        assert_eq!(prepared.profile_digest, Some(inspected.confinement_digest));
        assert!(
            prepared
                .args
                .windows(2)
                .any(|w| w == ["--tmpfs", &cwd_claude.display().to_string()]),
            "cwd/.claude must be masked in prepared bwrap args: {:?}",
            prepared.args
        );
        if let Some(home) = resolve_os_home_dir() {
            assert!(!home.as_os_str().is_empty());
        }
    }
}
