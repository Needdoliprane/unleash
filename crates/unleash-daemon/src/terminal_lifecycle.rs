// SPDX-License-Identifier: Apache-2.0
//! Retire only the exact, completely stopped ephemeral terminal host.
//! Historical allocation, process rows and durable output are preserved.

use std::sync::Arc;
use std::time::{Duration, Instant};
use unleash_domain::{ProcessId, ProcessRunUuid};
use unleash_platform::{ProcessVerification, verify_process_identity, verify_process_termination};
use unleash_process_host::{
    CONTROL_SECRET_FILENAME, HOST_MANIFEST_FILENAME, HOST_SOCKET_FILENAME, HostClient,
    HostLaunchState, HostManifest, HostRequest, HostResponse, LogSpool, load_control_secret,
};
use unleash_store::TerminalAllocationRecord;
use unleash_store::terminal_allocations::terminal_lifecycle::TerminalHostExitObservation;

use crate::executors::RendezvousExecutorController;
use crate::ipc::DaemonRuntimeState;

type LifecycleError = Box<dyn std::error::Error + Send + Sync>;

/// Continue the cleanup already authorized by a fully observed `StopProcess`.
/// No process signal is replayed, and incomplete/unknown groups never qualify.
pub(crate) async fn retire_stopped_process(
    state: &Arc<DaemonRuntimeState>,
    process: Option<(ProcessId, ProcessRunUuid)>,
) {
    let store = state.store.clone();
    let candidates =
        tokio::task::spawn_blocking(move || store.stopped_terminal_host_candidates()).await;
    let Ok(Ok(candidates)) = candidates else {
        tracing::warn!("Could not inspect stopped terminal capacity");
        return;
    };
    for record in candidates {
        if process.is_some_and(|(id, run)| {
            id != record.context.process_id || run != record.context.process_run_uuid
        }) {
            continue;
        }
        let terminal = record.context.terminal_id;
        let runtime = state.clone();
        let result =
            tokio::task::spawn_blocking(move || retire_native_host(&runtime, &record)).await;
        match result {
            Ok(Ok(Some(cursor))) => {
                crate::ipc::publish_committed_events_ordered(
                    state,
                    cursor.stream_id,
                    cursor.sequence.as_u64(),
                    1,
                    &[],
                )
                .await;
            }
            Ok(Ok(None)) => {}
            Ok(Err(error)) => {
                tracing::warn!(%terminal, %error, "Stopped host retirement remains unconfirmed; capacity retained");
            }
            Err(error) => {
                tracing::warn!(%terminal, %error, "Stopped host retirement task interrupted; capacity retained");
            }
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Cohesive terminal lifecycle ownership and conservation witness"
)]
fn retire_native_host(
    state: &DaemonRuntimeState,
    record: &TerminalAllocationRecord,
) -> Result<Option<unleash_protocol::EventCursor>, LifecycleError> {
    let c = &record.context;
    let root = &state.store.config().data_root;
    let registration = RendezvousExecutorController::inspect_registration(
        &state.rendezvous_dir,
        &c.host_id.to_string(),
    )?
    .ok_or("registered terminal host identity missing")?;
    let identity = registration
        .os_identity
        .as_ref()
        .ok_or("host OS identity missing")?;
    if registration.data_root.canonicalize()? != root.canonicalize()?
        || registration.pid != Some(identity.pid)
        || registration.boot_identity.as_deref() != Some(identity.boot_identity.as_str())
        || registration.start_identity.as_deref() != Some(identity.start_identity.as_str())
        || c.authority_generation != state.authority_generation
    {
        return Err("registered host ownership or lineage differs".into());
    }
    let runtime = root.join("process-hosts").join(c.host_id.to_string());
    let manifest = HostManifest::load_private(&runtime.join(HOST_MANIFEST_FILENAME))?;
    validate_manifest(record, &manifest, &runtime)?;
    let _ = crate::terminal_service::try_wait_spawned_host(state, identity.pid)?;
    if !verify_process_termination(identity)? {
        // A live process must still match the immutable registered host. No
        // signal or shutdown is ever sent to a reused PID or guessed peer.
        if verify_process_identity(identity)? != ProcessVerification::Match {
            return Err("host identity changed before authenticated retirement".into());
        }
        let secret = load_control_secret(&runtime.join(CONTROL_SECRET_FILENAME))?;
        let mut client = HostClient::connect(
            &runtime.join(HOST_SOCKET_FILENAME),
            c.process_run_uuid,
            state.authority_generation,
            state.daemon_epoch,
            manifest.highest_fence,
        )?;
        client.verify_owned_peer(identity)?;
        let header = client.make_header(
            state.store.config().id_generator.new_command_id(),
            c.action_id,
            record.payload_digest(),
        );
        let response = client.call(&HostRequest::Handshake {
            header,
            current_secret: secret.expose_secret().into(),
            rotate_to_secret: None,
            require_higher_epoch: false,
        })?;
        match response {
            HostResponse::HandshakeAck {
                allocation_context_digest,
                process_run_uuid,
                os_identity,
                ..
            } if allocation_context_digest == record.context_digest
                && process_run_uuid == c.process_run_uuid
                && Some(os_identity.pid) == manifest.pid => {}
            _ => return Err("stopped host recovery handshake differs".into()),
        }
        client.verify_owned_peer(identity)?;
        let header = client.make_header(
            state.store.config().id_generator.new_command_id(),
            c.action_id,
            record.payload_digest(),
        );
        if !matches!(
            client.call(&HostRequest::Shutdown {
                header,
                secret: secret.expose_secret().into(),
            })?,
            HostResponse::ShutdownAck
        ) {
            return Err("stopped host shutdown was not acknowledged".into());
        }
        drop(client);
        let deadline = Instant::now() + Duration::from_secs(17);
        loop {
            let _ = crate::terminal_service::try_wait_spawned_host(state, identity.pid)?;
            if verify_process_termination(identity)? {
                break;
            }
            if Instant::now() >= deadline {
                return Err("host shutdown ACK did not prove OS termination".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    // Extinction is necessary but not sufficient: retain capacity if final
    // output cannot be verified. No file or historical receipt is removed.
    let final_manifest = HostManifest::load_private(&runtime.join(HOST_MANIFEST_FILENAME))?;
    validate_manifest(record, &final_manifest, &runtime)?;
    LogSpool::verify_durable_segments(runtime.join("spool"))?;
    RendezvousExecutorController::neutralize_terminated_registration(
        &state.rendezvous_dir,
        &registration,
    )?;
    state
        .store
        .record_terminal_host_exit(TerminalHostExitObservation {
            authority_generation: state.authority_generation,
            terminal_id: c.terminal_id,
            process_run_uuid: c.process_run_uuid,
            host_id: c.host_id,
            host_pid: identity.pid,
            host_boot_identity: identity.boot_identity.as_str().into(),
            host_start_identity: identity.start_identity.as_str().into(),
        })
        .map_err(Into::into)
}

fn validate_manifest(
    record: &TerminalAllocationRecord,
    manifest: &HostManifest,
    runtime: &std::path::Path,
) -> Result<(), LifecycleError> {
    let c = &record.context;
    if manifest.host_id != c.host_id
        || manifest.process_id != c.process_id
        || manifest.process_run_uuid != c.process_run_uuid
        || manifest.terminal_id != Some(c.terminal_id)
        || manifest.action_id != c.action_id
        || manifest.authority_generation != c.authority_generation
        || manifest.allocation_context_digest != record.context_digest
        || !matches!(manifest.launch_state, HostLaunchState::Exited { .. })
        || manifest.highest_fence.as_u64() == 0
        || manifest.spool_dir.canonicalize()? != runtime.join("spool").canonicalize()?
    {
        return Err("stopped host manifest binding differs".into());
    }
    Ok(())
}
