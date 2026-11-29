//! Preparation of an admitted worker, held on its private channel.

use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use unleash_agent_worker::{
    WorkerActivationReply, WorkerBinding, WorkerBootstrap, WorkerEntrySkill, WorkerOutputFrame,
    WorkerPermit, WorkerReply, WorkerReplyKind, WorkerSkillDigests, WorkerSkillEntryKey,
    WorkerSkillPermit, WorkerSkillVersionKey, WorkerTask, WorkerTaskPermit, WorkerWireVersion,
};
use unleash_domain::Sha256Digest;
use unleash_harness::contract::{
    CompletionDecision, OnUnknown, RuleResult, RuleSeverity, SchemaCheck, SchemaRuleError,
    SchemaVerdict, VerdictStatus, evaluate_completion, evaluate_schema_rule,
};
use unleash_platform::{
    OsProcessIdentity, ProcessVerification, effective_uid, inspect_process_identity,
    verify_process_identity,
};
use unleash_protocol::{
    EventCursor, MAX_FRAME_BYTES, canonical_sha256, parse_json_value_strict, write_frame,
};
use unleash_store::{
    AdmissionCommit, StoreError, UnleashStore, WorkerLaunchPreparation, WorkerProcessObservation,
    WorkflowOutputContractVerdict, WorkflowOutputVerdict, WorkflowValidationRegistryEntry,
    WorkflowValidationRegistryScope,
};

use crate::workflow_validation_catalogue::{local_contract_rules, matches_local_contract_profile};

mod sequence;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Result of one invocation-worker scheduling turn.
#[derive(Debug)]
pub enum InvocationWorkerStep {
    /// The policy did not admit an invocation. Its proposal remains observable.
    Deferred(unleash_scheduler::Decision),
    /// The writer committed the invocation before the native start was attempted.
    Admitted {
        /// Durable attempt, lease and reservation.
        admission: Box<AdmissionCommit>,
        /// Durable start cursor and native identity on success. On error the
        /// admission remains engaged.
        start: Result<(EventCursor, OsProcessIdentity), WorkerLaunchError>,
    },
}

/// Preparation could not establish an owned, waiting worker.
#[derive(Debug, thiserror::Error)]
pub enum WorkerLaunchError {
    /// The daemon has closed worker admission for shutdown.
    #[error("daemon is draining invocation workers")]
    Draining,
    /// The exact durable admission could not be claimed.
    #[error("worker admission unavailable")]
    Admission(#[from] StoreError),
    /// The configured packaged worker or its native process was unavailable.
    #[error("owned worker process unavailable")]
    NativeProcess,
    /// Native identity differs from the current daemon incarnation or UID.
    #[error("owned worker identity differs from its admission")]
    Identity,
    /// The stored manifest cannot be passed on the closed bootstrap channel.
    #[error("worker context manifest unavailable")]
    Manifest,
    /// A readiness frame did not describe this owned child.
    #[error("worker readiness unavailable")]
    Readiness,
    /// The candidate frame could not be read or decoded.
    #[error("worker output frame unavailable")]
    OutputFrame,
    /// The Store or its retention task was unavailable.
    #[error("worker output persistence unavailable")]
    OutputPersistence,
    /// The Store refused to retain the candidate for this attempt.
    #[error("worker output retention refused")]
    OutputStore(#[source] StoreError),
    /// The retained output or its pinned contract could not be verified.
    #[error("worker output contract evidence unavailable")]
    OutputContractEvidence(#[source] StoreError),
    /// The pinned output rule could not be evaluated.
    #[error("worker output schema unavailable")]
    OutputSchema(#[source] SchemaRuleError),
    /// Startup or closure did not finish inside the controller's deadline.
    #[error("worker deadline exceeded")]
    Deadline,
    /// The owned child's exit could not be confirmed.
    #[error("owned worker exit unconfirmed")]
    ProcessExitUnconfirmed,
    /// Start was committed, but permit consumption was not established.
    #[error("worker start committed with unconfirmed continuation")]
    ContinuationUnknown {
        /// Exact durable start event to reconcile.
        start_cursor: EventCursor,
    },
    /// The start committed and recording reconciliation itself failed.
    #[error("worker start committed but reconciliation could not be recorded")]
    ContinuationNotRecorded {
        /// Exact durable start event to reconcile after the writer is available.
        start_cursor: EventCursor,
    },
}

/// A child waiting for the separate running transition.
pub struct PendingInvocationWorker {
    child: Child,
    identity: OsProcessIdentity,
    ready: WorkerReply,
    preparation: WorkerLaunchPreparation,
}

impl PendingInvocationWorker {
    /// Identity observed independently from the child's reply.
    pub const fn identity(&self) -> &OsProcessIdentity {
        &self.identity
    }

    /// Exact readiness observation.
    pub const fn ready(&self) -> &WorkerReply {
        &self.ready
    }

    /// Durable revision and event preceding native launch.
    pub const fn preparation(&self) -> &WorkerLaunchPreparation {
        &self.preparation
    }

    /// Engage the running transition and send the permit to this owned child.
    ///
    /// # Errors
    /// Returns an error if the transition or permit cannot be established.
    pub async fn activate(
        self,
        store: Arc<UnleashStore>,
    ) -> Result<RunningInvocationWorker, WorkerLaunchError> {
        self.activate_until_shutdown(store, std::future::pending())
            .await
    }

    /// Commit the start, then observe controller shutdown during permit exchange.
    /// A ready shutdown signal is polled before the permit exchange.
    /// On an interrupted exchange the reservation stays held for reconciliation.
    ///
    /// # Errors
    /// Returns the exact durable start cursor if the continuation was not established.
    pub async fn activate_until_shutdown(
        mut self,
        store: Arc<UnleashStore>,
        shutdown: impl Future<Output = ()>,
    ) -> Result<RunningInvocationWorker, WorkerLaunchError> {
        let identity = self.identity.clone();
        let preparation = self.preparation.clone();
        let binding = self.ready.binding.clone();
        let wire_version = self.ready.wire_version;
        let observation = self.process_observation();
        let start_observation = observation.clone();
        let start_store = Arc::clone(&store);
        let start = tokio::task::spawn_blocking(move || {
            let (permit, expected) = encode_worker_permit(&preparation, &binding, wire_version)?;
            if !matches!(
                verify_process_identity(&identity),
                Ok(ProcessVerification::Match)
            ) {
                return Err(WorkerLaunchError::Identity);
            }
            let cursor =
                start_store.commit_invocation_worker_running(preparation, start_observation)?;
            Ok((cursor, permit, expected))
        })
        .await
        .unwrap_or(Err(WorkerLaunchError::NativeProcess));
        let (start_cursor, permit, expected) = match start {
            Ok(started) => started,
            Err(error) => return Err(self.close_and_report_failure(error).await),
        };

        let reply = if matches!(self.child.try_wait(), Ok(None)) {
            tokio::select! {
                biased;
                () = shutdown => None,
                result = tokio::time::timeout(
                    STARTUP_TIMEOUT,
                    exchange_worker::<WorkerActivationReply>(&mut self.child, &permit),
                ) => result.ok().and_then(Result::ok),
            }
        } else {
            None
        };
        let Some(acknowledgement) = reply.and_then(|reply| expected.confirm(reply, &self.ready))
        else {
            let preparation = self.preparation.clone();
            let process_exit_observed = self.close_after_failed_activation().await;
            let written = tokio::task::spawn_blocking(move || {
                let result = store.record_invocation_worker_continuation_lost(
                    preparation, start_cursor, observation, process_exit_observed,
                );
                if let Err(error) = &result {
                    tracing::warn!(code=%error.error_code(), "Recording worker reconciliation failed");
                }
                result
            }).await;
            if !matches!(written, Ok(Ok(_))) {
                return Err(WorkerLaunchError::ContinuationNotRecorded { start_cursor });
            }
            if !process_exit_observed {
                return Err(WorkerLaunchError::ProcessExitUnconfirmed);
            }
            return Err(WorkerLaunchError::ContinuationUnknown { start_cursor });
        };
        Ok(RunningInvocationWorker {
            pending: self,
            acknowledgement,
            start_cursor,
            store: Arc::downgrade(&store),
        })
    }

    fn process_observation(&self) -> WorkerProcessObservation {
        WorkerProcessObservation {
            pid: self.identity.pid,
            owner_uid: self.identity.owner_uid,
            boot_identity: self.identity.boot_identity.as_str().to_owned(),
            start_identity: self.identity.start_identity.as_str().to_owned(),
        }
    }

    async fn close_after_failed_activation(mut self) -> bool {
        match self.reap().await {
            Ok(status) => {
                if !status.success() {
                    tracing::warn!(%status, "Worker exited abnormally during activation");
                }
                true
            }
            Err(error) => {
                tracing::warn!(%error, "Worker activation cleanup did not finish normally");
                false
            }
        }
    }

    async fn close_and_report_failure(self, error: WorkerLaunchError) -> WorkerLaunchError {
        if self.close_after_failed_activation().await {
            error
        } else {
            WorkerLaunchError::ProcessExitUnconfirmed
        }
    }

    /// Close the controller and reap the still-gated worker.
    ///
    /// # Errors
    /// Returns an error if the exit cannot be established.
    pub async fn close(mut self) -> Result<(), WorkerLaunchError> {
        if self.reap().await?.success() {
            Ok(())
        } else {
            Err(WorkerLaunchError::NativeProcess)
        }
    }

    async fn reap(&mut self) -> Result<std::process::ExitStatus, WorkerLaunchError> {
        reap_child(&mut self.child).await
    }
}

/// The owned child has acknowledged its permit after a durable start.
pub struct RunningInvocationWorker {
    pending: PendingInvocationWorker,
    acknowledgement: WorkerReply,
    start_cursor: EventCursor,
    store: Weak<UnleashStore>,
}

impl RunningInvocationWorker {
    /// Reply from the exact child on the private channel.
    pub const fn acknowledgement(&self) -> &WorkerReply {
        &self.acknowledgement
    }

    /// Durable start event, before the permit was sent.
    pub const fn start_cursor(&self) -> EventCursor {
        self.start_cursor
    }

    /// Retain one candidate from the activated child and evaluate its pinned completion rules.
    /// Draining may cancel the read before a complete frame has been accepted.
    pub(crate) async fn collect_output_until_shutdown(
        &mut self,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<(EventCursor, Sha256Digest)>, WorkerLaunchError> {
        let store = self
            .store
            .upgrade()
            .ok_or(WorkerLaunchError::OutputPersistence)?;
        let identity = self.pending.process_observation();
        let stdout = self
            .pending
            .child
            .stdout
            .as_mut()
            .ok_or(WorkerLaunchError::OutputFrame)?;
        let candidate = collect_owned_invocation_output(
            stdout,
            &store,
            &self.pending.preparation,
            self.start_cursor,
            &identity,
            &self.acknowledgement,
            shutdown,
        )
        .await?;
        if let Some(digest) = candidate
            && matches!(
                self.acknowledgement.wire_version,
                WorkerWireVersion::V3 | WorkerWireVersion::V4
            )
        {
            let preparation = self.pending.preparation.clone();
            let attempt_id = preparation.attempt_id;
            let start = self.start_cursor;
            let sequence = self.acknowledgement.wire_version == WorkerWireVersion::V4
                && preparation
                    .workflow_task()
                    .is_some_and(|task| task.native_sequence_definition().is_some());
            let verdict = tokio::task::spawn_blocking(move || {
                store.record_invocation_output_contract_verdict(
                    &preparation,
                    (start, identity),
                    digest,
                    |candidate, skill, pin, profile| {
                        let evaluated =
                            evaluate_worker_output(&preparation, candidate, skill, pin, profile)?;
                        match evaluated.shape {
                            Ok(verdict) => {
                                tracing::info!(%attempt_id, ?verdict, "Worker output shape evaluated");
                            }
                            Err(error) => {
                                tracing::warn!(%attempt_id, %error, "Worker output shape unavailable");
                            }
                        }
                        Ok(evaluated.completion)
                    },
                )
            })
            .await
            .map_err(|_| WorkerLaunchError::OutputPersistence)?
            .map_err(WorkerLaunchError::OutputContractEvidence)?;
            if sequence {
                return Ok(verdict.map(|cursor| (cursor, digest)));
            }
        }
        Ok(None)
    }

    /// Close the current worker's controller and journal reconciliation for the
    /// exact running attempt. The lease and capacity remain held.
    ///
    /// # Errors
    /// Returns an error if the exit or the reconciliation write cannot be established.
    pub async fn close(self) -> Result<(), WorkerLaunchError> {
        self.close_with_completion(None).await
    }

    /// A refused completion keeps its lease and slot in reconciliation. Once that write
    /// is durable, the supervisor can accept another worker after a confirmed normal exit.
    pub(crate) async fn close_with_completion(
        self,
        completion: Option<(EventCursor, Sha256Digest)>,
    ) -> Result<(), WorkerLaunchError> {
        let Self {
            mut pending,
            start_cursor,
            store,
            ..
        } = self;
        let identity = pending.process_observation();
        let exit = pending.reap().await;
        let preparation = pending.preparation;
        drop(pending.child);

        let store = store
            .upgrade()
            .ok_or(WorkerLaunchError::ContinuationNotRecorded { start_cursor })?;
        if let Some(completion) = completion
            && let Ok(status) = &exit
            && status.success()
        {
            let exit = *status;
            let store = Arc::clone(&store);
            let preparation = preparation.clone();
            let attempt_id = preparation.attempt_id;
            let identity = identity.clone();
            let committed = tokio::task::spawn_blocking(move || {
                store.finish_native_sequence(
                    preparation,
                    (start_cursor, identity),
                    completion,
                    exit,
                    sequence::evaluate_done,
                )
            })
            .await;
            match committed {
                Ok(Ok(_)) => return Ok(()),
                Ok(Err(error)) => tracing::warn!(
                    %attempt_id,
                    code = %error.error_code(),
                    reason = ?error.reason_code(),
                    "Native sequence completion refused, reconciling the attempt"
                ),
                Err(error) => tracing::warn!(
                    %attempt_id,
                    cancelled = error.is_cancelled(),
                    "Native sequence completion task did not return, reconciling the attempt"
                ),
            }
        }
        let process_exit_observed = exit.is_ok();
        let written = tokio::task::spawn_blocking(move || {
            let result = store.record_invocation_worker_channel_closed(
                preparation,
                start_cursor,
                identity,
                process_exit_observed,
            );
            if let Err(error) = &result {
                tracing::warn!(code=%error.error_code(), "Recording closed worker channel failed");
            }
            result
        })
        .await;
        if !matches!(written, Ok(Ok(_))) {
            return Err(WorkerLaunchError::ContinuationNotRecorded { start_cursor });
        }
        if exit?.success() {
            Ok(())
        } else {
            Err(WorkerLaunchError::NativeProcess)
        }
    }
}

/// Claim one admission and start a worker without granting continuation.
/// The executable is selected by the host packaging, outside the worker's request.
/// An error preserves the reservation and the exclusive claim for reconciliation.
///
/// # Errors
/// Refuses absent or obsolete admission, unavailable manifest and native startup failure.
pub async fn prepare_invocation_worker(
    store: Arc<UnleashStore>,
    admission: AdmissionCommit,
    executable: &Path,
) -> Result<PendingInvocationWorker, WorkerLaunchError> {
    if !executable.is_absolute()
        || !tokio::fs::metadata(executable)
            .await
            .is_ok_and(|metadata| metadata.is_file())
    {
        return Err(WorkerLaunchError::NativeProcess);
    }
    let boot = admission.lease.boot_identity.clone();
    let (
        preparation,
        WorkerBootstrap {
            wire_version: version,
            binding,
            ..
        },
        frame,
    ) = tokio::task::spawn_blocking(move || prepare_frame(&store, admission))
        .await
        .map_err(|_| WorkerLaunchError::NativeProcess)??;
    let mut child = Command::new(executable)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| WorkerLaunchError::NativeProcess)?;
    let (identity, ready) = match observe_ready(&mut child, &frame, &binding, &boot, version).await
    {
        Ok(observation) => observation,
        Err(error) => {
            // This is the child we own; close it before releasing the preparation task.
            let _ = child.start_kill();
            return Err(if reap_child(&mut child).await.is_ok() {
                error
            } else {
                WorkerLaunchError::ProcessExitUnconfirmed
            });
        }
    };
    Ok(PendingInvocationWorker {
        child,
        identity,
        ready,
        preparation,
    })
}

async fn observe_ready(
    child: &mut Child,
    frame: &[u8],
    binding: &WorkerBinding,
    boot: &str,
    version: WorkerWireVersion,
) -> Result<(OsProcessIdentity, WorkerReply), WorkerLaunchError> {
    let pid = child.id().ok_or(WorkerLaunchError::NativeProcess)?;
    let ready: WorkerReply = tokio::time::timeout(STARTUP_TIMEOUT, exchange_worker(child, frame))
        .await
        .map_err(|_| WorkerLaunchError::Deadline)??;
    if ready.wire_version != version
        || ready.kind != WorkerReplyKind::Ready
        || ready.pid != pid
        || &ready.binding != binding
    {
        return Err(WorkerLaunchError::Readiness);
    }
    let identity = inspect_process_identity(pid).map_err(|_| WorkerLaunchError::NativeProcess)?;
    if identity.owner_uid != effective_uid()
        || identity.boot_identity.as_str() != boot
        || child
            .try_wait()
            .map_err(|_| WorkerLaunchError::NativeProcess)?
            .is_some()
    {
        return Err(WorkerLaunchError::Identity);
    }
    Ok((identity, ready))
}

async fn reap_child(child: &mut Child) -> Result<std::process::ExitStatus, WorkerLaunchError> {
    drop(child.stdin.take());
    // A cancelled output read can leave the child blocked in a pipe write.
    drop(child.stdout.take());
    tokio::time::timeout(STARTUP_TIMEOUT, child.wait())
        .await
        .map_err(|_| WorkerLaunchError::Deadline)?
        .map_err(|_| WorkerLaunchError::NativeProcess)
}

fn prepare_frame(
    store: &UnleashStore,
    admission: AdmissionCommit,
) -> Result<(WorkerLaunchPreparation, WorkerBootstrap, Vec<u8>), WorkerLaunchError> {
    let lease = admission.lease.clone();
    let reservation = admission.reservation_id;
    let (preparation, manifest) = store.claim_invocation_worker(admission)?;
    let digest = preparation.context_manifest_digest;
    let manifest_json = String::from_utf8(manifest).map_err(|_| WorkerLaunchError::Manifest)?;
    let binding = WorkerBinding {
        invocation_id: preparation.invocation_id,
        attempt_id: preparation.attempt_id,
        agent_id: preparation.agent_id,
        session_id: preparation.session_id,
        reservation_id: reservation,
        lease_id: lease.lease_id,
        authority_generation: lease.authority_generation,
        daemon_epoch: lease.daemon_epoch,
        fence: lease.fence,
        context_manifest_id: preparation.context_manifest_id,
        context_manifest_digest: digest,
        scope_id: preparation.scope_id.clone(),
        scope_revision: preparation.scope_revision,
    };
    let bootstrap = WorkerBootstrap {
        wire_version: worker_wire_version(&preparation)?,
        binding,
        manifest_json,
    };
    bootstrap
        .verify()
        .map_err(|_| WorkerLaunchError::Manifest)?;
    let frame = encode_frame(&bootstrap).map_err(|_| WorkerLaunchError::Manifest)?;
    Ok((preparation, bootstrap, frame))
}

fn worker_wire_version(
    preparation: &WorkerLaunchPreparation,
) -> Result<WorkerWireVersion, WorkerLaunchError> {
    let Some(task) = preparation.workflow_task() else {
        return Ok(WorkerWireVersion::V1);
    };
    let Some(skill) = task.entry_skill() else {
        return Ok(WorkerWireVersion::V2);
    };
    WorkerWireVersion::for_pinned_skill(skill.bytes()).map_err(|_| WorkerLaunchError::Readiness)
}

#[derive(Clone, Copy)]
enum WorkerPermitExpectation {
    Legacy(Option<Sha256Digest>),
    Skill(WorkerSkillDigests),
}

impl WorkerPermitExpectation {
    fn confirm(self, reply: WorkerActivationReply, ready: &WorkerReply) -> Option<WorkerReply> {
        match self {
            Self::Legacy(task_digest) => reply.confirm(ready, task_digest),
            Self::Skill(digests) => reply.confirm_skill(ready, digests),
        }
    }
}

fn encode_worker_permit(
    preparation: &WorkerLaunchPreparation,
    binding: &WorkerBinding,
    wire_version: WorkerWireVersion,
) -> Result<(Vec<u8>, WorkerPermitExpectation), WorkerLaunchError> {
    let Some(task) = preparation.workflow_task() else {
        let permit = WorkerPermit {
            wire_version,
            binding: binding.clone(),
        };
        let frame = encode_frame(&permit)?;
        return Ok((frame, WorkerPermitExpectation::Legacy(None)));
    };
    let inputs = task
        .inputs()
        .as_object()
        .cloned()
        .ok_or(WorkerLaunchError::Readiness)?;
    let workflow_task = WorkerTask::new(
        task.run_id(),
        task.step_id(),
        task.task_id(),
        task.workflow_version_id(),
        task.definition_hash(),
        task.contract_version_id(),
        inputs,
    );
    if let Some(skill) = task.entry_skill() {
        let pin = skill.pin();
        if pin.entry_kind != "skill" {
            return Err(WorkerLaunchError::Readiness);
        }
        let project = match pin.scope {
            WorkflowValidationRegistryScope::Global => None,
            WorkflowValidationRegistryScope::Project(project) => Some(project),
        };
        let text = std::str::from_utf8(skill.bytes()).map_err(|_| WorkerLaunchError::Readiness)?;
        let entry_skill = WorkerEntrySkill::new(
            WorkerSkillEntryKey::try_from(pin.entry_id.as_str().to_owned())
                .map_err(|_| WorkerLaunchError::Readiness)?,
            WorkerSkillVersionKey::try_from(pin.registry_version_id.as_str().to_owned())
                .map_err(|_| WorkerLaunchError::Readiness)?,
            pin.version,
            project,
            pin.content_hash,
            text,
        );
        let (permit, digests) = WorkerSkillPermit::for_wire_version(
            wire_version,
            binding.clone(),
            workflow_task,
            entry_skill,
        )
        .map_err(|_| WorkerLaunchError::Readiness)?;
        let frame = encode_frame(&permit)?;
        return Ok((frame, WorkerPermitExpectation::Skill(digests)));
    }
    let digest = workflow_task
        .digest()
        .map_err(|_| WorkerLaunchError::Readiness)?;
    let permit = WorkerTaskPermit {
        wire_version,
        binding: binding.clone(),
        workflow_task,
    };
    Ok((
        encode_frame(&permit)?,
        WorkerPermitExpectation::Legacy(Some(digest)),
    ))
}

fn encode_frame(message: &impl serde::Serialize) -> Result<Vec<u8>, WorkerLaunchError> {
    let payload = serde_json::to_vec(message).map_err(|_| WorkerLaunchError::Readiness)?;
    let mut frame = Vec::new();
    write_frame(&mut frame, &payload).map_err(|_| WorkerLaunchError::Readiness)?;
    Ok(frame)
}

async fn exchange_worker<T: DeserializeOwned>(
    child: &mut Child,
    frame: &[u8],
) -> Result<T, WorkerLaunchError> {
    let stdin = child.stdin.as_mut().ok_or(WorkerLaunchError::Readiness)?;
    stdin
        .write_all(frame)
        .await
        .map_err(|_| WorkerLaunchError::Readiness)?;
    stdin
        .flush()
        .await
        .map_err(|_| WorkerLaunchError::Readiness)?;
    let stdout = child.stdout.as_mut().ok_or(WorkerLaunchError::Readiness)?;
    read_worker_frame(stdout)
        .await
        .map_err(|_| WorkerLaunchError::Readiness)?
        .ok_or(WorkerLaunchError::Readiness)
}

async fn read_worker_frame<T: DeserializeOwned>(
    reader: &mut (impl AsyncRead + Unpin),
) -> io::Result<Option<T>> {
    let mut header = [0; 4];
    if reader.read(&mut header[..1]).await? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut header[1..]).await?;
    let length =
        usize::try_from(u32::from_be_bytes(header)).map_err(|_| io::ErrorKind::InvalidData)?;
    if length > MAX_FRAME_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut payload = vec![0; length];
    reader.read_exact(&mut payload).await?;
    serde_json::from_slice(&payload)
        .map(Some)
        .map_err(|_| io::ErrorKind::InvalidData.into())
}

async fn collect_owned_invocation_output(
    reader: &mut (impl AsyncRead + Unpin),
    store: &Arc<UnleashStore>,
    preparation: &WorkerLaunchPreparation,
    start: EventCursor,
    identity: &WorkerProcessObservation,
    acknowledgement: &WorkerReply,
    shutdown: impl Future<Output = ()>,
) -> Result<Option<Sha256Digest>, WorkerLaunchError> {
    let frame = tokio::select! {
        biased;
        () = shutdown => return Ok(None),
        result = read_worker_frame(reader) => result.map_err(|_| WorkerLaunchError::OutputFrame)?,
    };
    let Some(WorkerOutputFrame::OutputCandidate {
        wire_version,
        pid,
        binding,
        output_json,
    }) = frame
    else {
        return Ok(None);
    };
    if acknowledgement.kind != WorkerReplyKind::Activated
        || wire_version != acknowledgement.wire_version
        || pid != acknowledgement.pid
        || binding != acknowledgement.binding
    {
        return Err(WorkerLaunchError::Identity);
    }
    let store = Arc::clone(store);
    let preparation = preparation.clone();
    let identity = identity.clone();
    // The owned worker task joins this write before closing the channel.
    tokio::task::spawn_blocking(move || {
        store.record_invocation_output_candidate(
            preparation,
            start,
            identity,
            output_json.as_bytes(),
        )
    })
    .await
    .map_err(|_| WorkerLaunchError::OutputPersistence)?
    .map(Some)
    .map_err(WorkerLaunchError::OutputStore)
}

#[cfg(test)]
fn evaluate_owned_invocation_output(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
    digest: Sha256Digest,
) -> Result<SchemaVerdict, WorkerLaunchError> {
    let (candidate, pin, profile) = store
        .read_invocation_output_contract_evidence(preparation, digest)
        .map_err(WorkerLaunchError::OutputContractEvidence)?;
    let skill = preparation
        .workflow_task()
        .and_then(unleash_store::WorkerWorkflowTask::entry_skill)
        .ok_or_else(|| WorkerLaunchError::OutputContractEvidence(output_contract_unavailable()))?;
    let skill = parse_worker_output_document(skill.bytes())
        .map_err(WorkerLaunchError::OutputContractEvidence)?;
    evaluate_worker_output(preparation, &candidate, &skill, &pin, &profile)
        .map_err(WorkerLaunchError::OutputContractEvidence)?
        .shape
        .map_err(WorkerLaunchError::OutputSchema)
}

struct WorkerOutputEvaluation {
    shape: Result<SchemaVerdict, SchemaRuleError>,
    completion: Option<WorkflowOutputContractVerdict>,
}

fn evaluate_worker_output(
    preparation: &WorkerLaunchPreparation,
    candidate: &[u8],
    skill: &Value,
    pin: &WorkflowValidationRegistryEntry,
    profile: &Value,
) -> Result<WorkerOutputEvaluation, StoreError> {
    let task = preparation
        .workflow_task()
        .ok_or_else(output_contract_unavailable)?;
    let rules = local_contract_rules(skill, pin.entry_id.as_str(), pin.version)
        .ok_or_else(output_contract_unavailable)?;
    if !matches_local_contract_profile(profile, pin.entry_id.as_str(), pin.version, skill, rules)? {
        return Err(output_contract_unavailable());
    }
    // Every qualified completion rule uses this exact local schema and target.
    // Keep the structural diagnostic even when there is no completion rule.
    let input_schema = skill
        .get("input_schema")
        .ok_or_else(output_contract_unavailable)?;
    let output_schema = skill
        .get("output_schema")
        .ok_or_else(output_contract_unavailable)?;
    let instance = parse_worker_output_document(candidate)?;
    let shape = evaluate_schema_rule(
        "json_schema",
        &json!({"target": "output"}),
        SchemaCheck {
            schema: input_schema,
            instance: task.inputs(),
        },
        SchemaCheck {
            schema: output_schema,
            instance: &instance,
        },
    );
    let status = match shape {
        Ok(SchemaVerdict::Pass) => VerdictStatus::Pass,
        Ok(SchemaVerdict::Fail) => VerdictStatus::Fail,
        Err(_) => VerdictStatus::Unknown,
    };
    let completion = evaluate_output_completion_rules(rules, status)?;
    Ok(WorkerOutputEvaluation { shape, completion })
}

fn evaluate_output_completion_rules(
    rules: &[Value],
    status: VerdictStatus,
) -> Result<Option<WorkflowOutputContractVerdict>, StoreError> {
    let mut qualified_rules = Vec::new();
    let mut results = Vec::new();
    for rule in rules
        .iter()
        .filter(|rule| rule.get("phase").and_then(Value::as_str) == Some("completion"))
    {
        let id = rule
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(output_contract_unavailable)?;
        let on_unknown = match rule.get("on_unknown").and_then(Value::as_str) {
            Some("block") => OnUnknown::Block,
            Some("fail") => OnUnknown::Fail,
            _ => return Err(output_contract_unavailable()),
        };
        qualified_rules.push((id.to_owned(), canonical_sha256(rule)?));
        results.push(RuleResult {
            severity: RuleSeverity::Required,
            on_unknown,
            status,
        });
    }
    if results.is_empty() {
        return Ok(None);
    }
    let evaluated = evaluate_completion(&results);
    let verdict = match evaluated.status() {
        VerdictStatus::Pass => WorkflowOutputVerdict::Pass,
        VerdictStatus::Fail => WorkflowOutputVerdict::Fail,
        VerdictStatus::Unknown if evaluated.completion() == CompletionDecision::Failed => {
            WorkflowOutputVerdict::UnknownFailed
        }
        VerdictStatus::Unknown => WorkflowOutputVerdict::UnknownBlocked,
    };
    Ok(Some(WorkflowOutputContractVerdict {
        verdict,
        rules: qualified_rules,
    }))
}

fn parse_worker_output_document(bytes: &[u8]) -> Result<Value, StoreError> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| parse_json_value_strict(text).ok())
        .ok_or_else(output_contract_unavailable)
}

fn output_contract_unavailable() -> StoreError {
    StoreError::EvidenceUnavailable("pinned worker output contract unavailable".into())
}

#[cfg(test)]
pub(crate) use tests::prepare_native_sequence_admission;
#[cfg(test)]
mod tests;
