//! Vérification OS du pair loopback et contrôle passif `/api/show` pour un profil Ollama
//! `user_managed + local_only` (`Q09` / `REQ-MODEL-015`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use unleash_domain::Sha256Digest;
use unleash_model_router::connect_transport::OwnedLoopbackPeer;
use unleash_model_router::ollama_transport::verify_local_ollama_show;
use unleash_platform::{
    BootIdentity, IdentityBackend, OsProcessIdentity, StartIdentity, effective_uid,
    inspect_process_executable, observe_loopback_listener_owner,
};
use unleash_protocol::CommandEnvelope;
use unleash_store::{
    BrokerEvaluation, CallerAuthority, PendingUserManagedLocalDecision,
    PendingUserManagedLocalTarget, ProviderServiceProcessIdentity, StoreError,
    UserManagedLocalPeerObservation, UserManagedLocalShowEvidence,
    is_allowlisted_ollama_executable_basename,
};
use uuid::Uuid;

use super::{GenerationActivity, GenerationRoute, GenerationTransport, decision, unavailable};
use crate::ipc::DaemonRuntimeState;

/// Pair loopback observé côté OS avant l'adoption durable du placement.
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "Champs inspectés selon le cas d'attestation")
)]
pub(crate) struct ObservedLoopbackPeer {
    pub(crate) endpoint: SocketAddr,
    pub(crate) identity: OsProcessIdentity,
    pub(crate) executable_basename: String,
    pub(crate) executable_digest: Option<Sha256Digest>,
}

/// Port d'observation OS du listener loopback d'un serveur Ollama géré par l'utilisateur.
pub(crate) trait LoopbackPeerObserver: Send + Sync {
    /// Observe le propriétaire OS unique de la boucle locale parmi `candidates`.
    fn observe_loopback_peer(
        &self,
        candidates: &[SocketAddr],
    ) -> Result<ObservedLoopbackPeer, &'static str>;
}

/// Implémentation système fail-closed fondée sur `unleash-platform`.
pub(crate) struct SystemLoopbackPeerObserver;

impl LoopbackPeerObserver for SystemLoopbackPeerObserver {
    fn observe_loopback_peer(
        &self,
        candidates: &[SocketAddr],
    ) -> Result<ObservedLoopbackPeer, &'static str> {
        let my_uid = effective_uid();
        let mut observed: Option<(SocketAddr, OsProcessIdentity)> = None;
        for &addr in candidates {
            let Ok(identity) = observe_loopback_listener_owner(addr) else {
                continue;
            };
            if identity.owner_uid != my_uid {
                return Err("inference_locality_unknown");
            }
            if let Some((_, ref prior)) = observed {
                if prior.pid != identity.pid
                    || prior.boot_identity != identity.boot_identity
                    || prior.start_identity != identity.start_identity
                    || prior.owner_uid != identity.owner_uid
                {
                    return Err("inference_locality_unknown");
                }
            } else {
                observed = Some((addr, identity));
            }
        }
        let (endpoint, identity) = observed.ok_or("inference_locality_unknown")?;
        let exe_path =
            inspect_process_executable(&identity).map_err(|_| "inference_locality_unknown")?;
        let basename = exe_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("inference_locality_unknown")?;
        if !is_allowlisted_ollama_executable_basename(basename) {
            return Err("inference_locality_unknown");
        }
        Ok(ObservedLoopbackPeer {
            endpoint,
            identity,
            executable_basename: basename.to_owned(),
            executable_digest: None,
        })
    }
}

fn identity_backend_str(backend: IdentityBackend) -> Option<&'static str> {
    match backend {
        IdentityBackend::LinuxProcfs => Some("linux_procfs"),
        IdentityBackend::MacosProcPidinfo => Some("macos_proc_pidinfo"),
        _ => None,
    }
}

fn parse_os_identity(
    process: &ProviderServiceProcessIdentity,
    identity_backend: &str,
) -> Result<OsProcessIdentity, StoreError> {
    let backend = match identity_backend {
        "linux_procfs" => IdentityBackend::LinuxProcfs,
        "macos_proc_pidinfo" => IdentityBackend::MacosProcPidinfo,
        _ => return Err(unavailable()),
    };
    Ok(OsProcessIdentity {
        pid: process.pid,
        pgid: process.pgid,
        owner_uid: process.owner_uid,
        boot_identity: BootIdentity::new(process.boot_identity.clone())
            .map_err(|_| unavailable())?,
        start_identity: StartIdentity::new(process.start_identity.clone())
            .map_err(|_| unavailable())?,
        backend,
    })
}

fn candidate_loopback_addrs(target: &PendingUserManagedLocalTarget) -> Result<Vec<SocketAddr>, ()> {
    if target.host == "localhost" {
        return Ok(vec![
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), target.port),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), target.port),
        ]);
    }
    let ip: IpAddr = target.host.parse().map_err(|_| ())?;
    if !ip.is_loopback() || target.port == 0 {
        return Err(());
    }
    Ok(vec![SocketAddr::new(ip, target.port)])
}

pub(super) enum LocalOllamaPlacementOutcome {
    NotApplicable,
    Ready((Uuid, BrokerEvaluation, GenerationTransport)),
    RefusedLocalityUnknown,
}

pub(super) async fn resolve_or_verify(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: &GenerationActivity,
    observer: &Arc<dyn LoopbackPeerObserver>,
) -> Result<LocalOllamaPlacementOutcome, StoreError> {
    let store = Arc::clone(&state.store);
    let req = command.clone();
    let actor = caller.clone();
    let guard = activity.clone();
    let pending = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        store.read_pending_user_managed_local_ollama(&req, &actor)
    })
    .await
    .map_err(|_| StoreError::StorageUnavailable("lecture placement local interrompue".into()))?;
    let decision = match pending {
        Ok(Some(decision)) => decision,
        Ok(None) => return Ok(LocalOllamaPlacementOutcome::NotApplicable),
        Err(
            error @ (StoreError::StorageBusy(_)
            | StoreError::Backpressure { .. }
            | StoreError::ReadTimeout { .. }
            | StoreError::StorageUnavailable(_)),
        ) => return Err(error),
        Err(_) => return Ok(LocalOllamaPlacementOutcome::RefusedLocalityUnknown),
    };
    match decision {
        PendingUserManagedLocalDecision::AlreadyVerified {
            evidence_id,
            endpoint,
            process,
            identity_backend,
            evaluation,
            ..
        } => {
            let os_id = parse_os_identity(&process, &identity_backend)?;
            let peer = OwnedLoopbackPeer::new(endpoint, os_id).map_err(|_| unavailable())?;
            Ok(LocalOllamaPlacementOutcome::Ready((
                evidence_id,
                evaluation,
                GenerationTransport {
                    peer: Some(peer),
                    route: GenerationRoute::UserManagedLocal,
                },
            )))
        }
        PendingUserManagedLocalDecision::NeedsVerification(target) => {
            match verify_and_adopt(state, command, caller, activity, &target, observer).await {
                Ok(ready) => Ok(LocalOllamaPlacementOutcome::Ready(ready)),
                Err(reason) => {
                    tracing::warn!(
                        reason = %reason,
                        "Placement local Ollama user_managed refusé (fail-closed)"
                    );
                    Ok(LocalOllamaPlacementOutcome::RefusedLocalityUnknown)
                }
            }
        }
    }
}

async fn verify_and_adopt(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: &GenerationActivity,
    target: &PendingUserManagedLocalTarget,
    observer: &Arc<dyn LoopbackPeerObserver>,
) -> Result<(Uuid, BrokerEvaluation, GenerationTransport), String> {
    let candidates =
        candidate_loopback_addrs(target).map_err(|()| "candidate_loopback_addrs".to_owned())?;
    let obs = Arc::clone(observer);
    let peer_match = tokio::task::spawn_blocking(move || obs.observe_loopback_peer(&candidates))
        .await
        .map_err(|e| format!("observer join: {e}"))?
        .map_err(|e| format!("observer: {e}"))?;
    if peer_match.identity.owner_uid != effective_uid()
        || !is_allowlisted_ollama_executable_basename(&peer_match.executable_basename)
    {
        return Err("uid or allowlist mismatch".to_owned());
    }
    let backend = identity_backend_str(peer_match.identity.backend)
        .ok_or_else(|| "unsupported identity backend".to_owned())?;
    let peer = OwnedLoopbackPeer::new(peer_match.endpoint, peer_match.identity.clone())
        .map_err(|e| format!("OwnedLoopbackPeer::new: {e}"))?;
    let now_ms = state.store.config().clock.now_ms();
    let remaining_ms = target
        .deadline
        .as_i64()
        .checked_sub(now_ms.as_i64())
        .and_then(|d| u64::try_from(d).ok())
        .filter(|&d| d > 0)
        .ok_or_else(|| "probe deadline expired before show".to_owned())?;
    let show_timeout = Duration::from_millis(
        remaining_ms
            .min(target.connect_timeout_ms.saturating_add(2_000))
            .min(target.generation_timeout_ms)
            .max(1),
    );
    let show_ok = verify_local_ollama_show(
        &target.show_endpoint,
        peer_match.endpoint,
        &target.resolved_model_id,
        show_timeout,
    )
    .await
    .map_err(|e| format!("verify_local_ollama_show: {e}"))?;
    adopt_observed_local_ollama(
        state,
        command,
        caller,
        activity,
        peer_match,
        backend,
        show_ok.show_endpoint,
        show_ok.response_digest,
        peer,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "Assemble la preuve OS, l'empreinte /api/show et le transport figé en une seule adoption"
)]
async fn adopt_observed_local_ollama(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: &GenerationActivity,
    observed: ObservedLoopbackPeer,
    backend: &'static str,
    show_endpoint: String,
    response_digest: Sha256Digest,
    peer: OwnedLoopbackPeer,
) -> Result<(Uuid, BrokerEvaluation, GenerationTransport), String> {
    let observed_at_ms = state.store.config().clock.now_ms();
    let peer_obs = UserManagedLocalPeerObservation {
        endpoint: observed.endpoint,
        process: ProviderServiceProcessIdentity {
            pid: observed.identity.pid,
            pgid: observed.identity.pgid,
            owner_uid: observed.identity.owner_uid,
            boot_identity: observed.identity.boot_identity.as_str().to_owned(),
            start_identity: observed.identity.start_identity.as_str().to_owned(),
        },
        identity_backend: backend.to_owned(),
        executable_basename: observed.executable_basename,
        executable_digest: observed.executable_digest,
        observed_at_ms,
    };
    let show_obs = UserManagedLocalShowEvidence {
        show_endpoint,
        response_digest,
    };
    let store = Arc::clone(&state.store);
    let req = command.clone();
    let actor = caller.clone();
    let guard = activity.clone();
    let _evidence_id = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        store.adopt_user_managed_local_generation_placement(&req, &actor, peer_obs, show_obs)
    })
    .await
    .map_err(|e| format!("adopt join: {e}"))?
    .map_err(|e| format!("adopt_user_managed_local_generation_placement: {e}"))?;

    let store = Arc::clone(&state.store);
    let req = command.clone();
    let actor = caller.clone();
    let guard = activity.clone();
    let decision = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        store.read_pending_user_managed_local_ollama(&req, &actor)
    })
    .await
    .map_err(|e| format!("read pending join: {e}"))?
    .map_err(|e| format!("read_pending_user_managed_local_ollama: {e}"))?;
    let Some(PendingUserManagedLocalDecision::AlreadyVerified {
        evidence_id,
        evaluation,
        ..
    }) = decision
    else {
        return Err("not AlreadyVerified after adoption".to_owned());
    };
    Ok((
        evidence_id,
        evaluation,
        GenerationTransport {
            peer: Some(peer),
            route: GenerationRoute::UserManagedLocal,
        },
    ))
}

pub(super) async fn dispose_local_commit_pre_dispatch(
    state: &Arc<DaemonRuntimeState>,
    activity: &GenerationActivity,
    commit: &unleash_store::AdmissionCommit,
    reason: unleash_store::RemoteGenerationPreDispatchRefusalReason,
) {
    let store = Arc::clone(&state.store);
    let guard = activity.clone();
    let commit = commit.clone();
    let res = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        store.dispose_local_generation_admission_without_dispatch(&commit, reason)
    })
    .await;
    match res {
        Ok(Ok(cursor)) => decision::publish_cursor(state, cursor).await,
        Ok(Err(error)) => tracing::warn!(
            code = %error.error_code(),
            reason = ?error.reason_code(),
            "Libération pré-dispatch d'une admission locale refusée",
        ),
        Err(_) => tracing::warn!("Issue de la libération pré-dispatch locale indéterminée"),
    }
}

pub(super) async fn wait_and_admit_local_ollama(
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    activity: &mut GenerationActivity,
) -> Result<Option<unleash_store::ManagedGenerationAdmission>, decision::GenerationDecisionError> {
    let mut changes = state.subscriptions.observe_internal();
    let mut draining = state.drain_started_tx.subscribe();
    let probe_id = unleash_domain::ProviderProbeId::from_uuid(command.aggregate_id);
    let Some(deadline) = decision::compute_wait_deadline(state, probe_id, activity).await? else {
        return Ok(None);
    };
    let mut consecutive_conflicts = 0_u8;
    loop {
        if *state.drain_started_tx.borrow() || tokio::time::Instant::now() >= deadline {
            decision::fail_queued_probe_on_timeout_or_drain(
                state,
                probe_id,
                "provider_probe_queue_deadline_expired",
                activity,
            )
            .await;
            return Ok(None);
        }
        let store = Arc::clone(&state.store);
        let cmd = command.clone();
        let actor = caller.clone();
        let guard = activity.broker_activity.clone();
        let step = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let _ = store.read_pending_user_managed_local_ollama(&cmd, &actor)?;
            crate::execution_scheduler::schedule_user_managed_local_generation(&store, &cmd, &actor)
        })
        .await?;
        match step {
            Ok((Some(admitted), _)) => return Ok(Some(admitted)),
            Ok((None, _)) | Err(unleash_store::StoreError::CapacityBlocked(_)) => {
                consecutive_conflicts = 0;
                if !decision::wait_for_admission_wakeup(
                    state,
                    &mut draining,
                    &mut changes,
                    deadline,
                    activity,
                )
                .await
                {
                    return Ok(None);
                }
            }
            Err(unleash_store::StoreError::RevisionConflict { .. }) => {
                consecutive_conflicts = consecutive_conflicts.saturating_add(1);
                if consecutive_conflicts <= 4 {
                    tokio::task::yield_now().await;
                } else if !decision::wait_for_retry_backoff_or_drain(&mut draining, activity).await
                {
                    return Ok(None);
                }
            }
            Err(
                unleash_store::StoreError::StorageBusy(_)
                | unleash_store::StoreError::Backpressure { .. }
                | unleash_store::StoreError::ReadTimeout { .. },
            ) => {
                if !decision::wait_for_retry_backoff_or_drain(&mut draining, activity).await {
                    return Ok(None);
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
}
