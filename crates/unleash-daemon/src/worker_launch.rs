// SPDX-License-Identifier: Apache-2.0
//! Preparation of an admitted worker, held on its private channel.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::pin::Pin;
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
use unleash_domain::{Sha256Digest, StreamId};
use unleash_harness::contract::{
    ActivationRef, AuthorityKind, CommandSpec, CompletionDecision, ContractClaim, ExactRef,
    ExpectedTestExecution, ObservationMetadata, ObservedExecutionResult, OnUnknown, ParseState,
    ParsedTestReport, PredicateRef, ProcessState, RuleParameters, RulePhase, RuleResult,
    RuleSeverity, SchemaCheck, SchemaRuleError, SchemaVerdict, SealedCursor,
    SealedExecutionBinding, SubjectRef, TestExecutionObservation, ValidatedContractRule,
    VerdictStatus, VersionedId, evaluate_claim_evidence_links, evaluate_claim_predicate,
    evaluate_completion, evaluate_schema_rule, evaluate_test_execution_matches, parse_claim_value,
    parse_test_report, validate_contract_definition_value, validate_contract_profile_value,
};
use unleash_platform::{
    OsProcessIdentity, ProcessVerification, effective_uid, inspect_process_identity,
    verify_process_identity,
};
use unleash_protocol::{
    EventCursor, MAX_FRAME_BYTES, ReasonCode, parse_json_value_strict, write_frame,
};
use unleash_store::{
    AdmissionCommit, StoreError, UnleashStore, WorkerLaunchPreparation, WorkerProcessObservation,
    WorkflowOutputVerdict, WorkflowValidationRegistryEntry, WorkflowValidationRegistryScope,
};

use crate::config::ExecutionVersionsAvailability;
use crate::workflow_validation_catalogue::{
    local_contract_rules_with_catalog, matches_local_contract_profile_with_availability,
};

mod sequence;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const CHANNEL_CLOSE_EXIT_GRACE: Duration = Duration::from_millis(200);

/// Issue de la surveillance du canal de sortie privé d'un worker actif (`FUN-007`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputCollection {
    /// Séquence native complète et vérifiée par contrat.
    CompletedSequence((EventCursor, Sha256Digest)),
    /// Le signal de drainage global du daemon a interrompu l'observation.
    Shutdown,
    /// Le canal stdout/contrôle du worker s'est fermé prématurément avant tout drainage global.
    ChannelClosed,
}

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
        self,
        store: Arc<UnleashStore>,
        shutdown: impl Future<Output = ()>,
    ) -> Result<RunningInvocationWorker, WorkerLaunchError> {
        self.activate_until_shutdown_with_versions(
            store,
            ExecutionVersionsAvailability::default(),
            shutdown,
        )
        .await
    }

    /// Commit the start and pre-dispatch seals while enforcing the exact pinned compiler,
    /// contract evaluator, and validator catalog availability (`REQ-ROLE-005`).
    pub(crate) async fn activate_until_shutdown_with_versions(
        mut self,
        store: Arc<UnleashStore>,
        supported_execution_versions: ExecutionVersionsAvailability,
        shutdown: impl Future<Output = ()>,
    ) -> Result<RunningInvocationWorker, WorkerLaunchError> {
        let identity = self.identity.clone();
        let preparation = self.preparation.clone();
        let binding = self.ready.binding.clone();
        let wire_version = self.ready.wire_version;
        let observation = self.process_observation();
        let start_observation = observation.clone();
        let start_store = Arc::clone(&store);
        let versions_for_start = supported_execution_versions.clone();
        let start = tokio::task::spawn_blocking(move || {
            let (permit, expected) = encode_worker_permit(&preparation, &binding, wire_version)?;
            if !matches!(
                verify_process_identity(&identity),
                Ok(ProcessVerification::Match)
            ) {
                return Err(WorkerLaunchError::Identity);
            }
            let prepared_seals = prepare_pre_dispatch_expectations_with_versions(
                &start_store,
                &preparation,
                &versions_for_start,
            )
            .map_err(WorkerLaunchError::OutputContractEvidence)?;
            let cursor = start_store.commit_invocation_worker_running_and_seal(
                preparation,
                start_observation,
                prepared_seals,
                build_pre_dispatch_sealed_binding,
            )?;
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
            event_sink: None,
            supported_execution_versions,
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

/// Puits léger de publication d'événements et de réveil ordonnanceur pour un worker détenu.
///
/// Ne retient aucune référence forte vers `DaemonRuntimeState` afin d'éviter tout cycle
/// empêchant la fermeture exclusive du Store lors du drainage.
#[derive(Clone)]
pub(crate) struct WorkerEventSink {
    subscriptions: Arc<crate::subscriptions::SubscriptionHub>,
    last_published_seq: Arc<tokio::sync::Mutex<Option<(StreamId, u64)>>>,
    wake_scheduler: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl WorkerEventSink {
    pub(crate) fn new(
        subscriptions: Arc<crate::subscriptions::SubscriptionHub>,
        last_published_seq: Arc<tokio::sync::Mutex<Option<(StreamId, u64)>>>,
        wake_scheduler: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            subscriptions,
            last_published_seq,
            wake_scheduler: Some(Arc::new(wake_scheduler)),
        }
    }

    pub(crate) async fn publish_cursor(
        &self,
        store: &Arc<UnleashStore>,
        cursor: EventCursor,
        num_events_hint: usize,
    ) {
        crate::ipc::publish_committed_events_ordered_with(
            store,
            &self.subscriptions,
            &self.last_published_seq,
            cursor.stream_id,
            cursor.sequence.as_u64(),
            num_events_hint,
            &[],
        )
        .await;
    }

    pub(crate) async fn publish_admitted_step(
        &self,
        store: &Arc<UnleashStore>,
        admission_cursor: EventCursor,
        start: Result<EventCursor, &WorkerLaunchError>,
    ) {
        let cursor = resolve_admitted_cursor(store, admission_cursor, start).await;
        self.publish_cursor(store, cursor, event_hint_span(admission_cursor, cursor))
            .await;
    }

    pub(crate) fn wake_scheduler(&self) {
        if let Some(wake) = &self.wake_scheduler {
            wake();
        }
    }
}

pub(crate) async fn resolve_admitted_cursor(
    store: &Arc<UnleashStore>,
    admission_cursor: EventCursor,
    start: Result<EventCursor, &WorkerLaunchError>,
) -> EventCursor {
    let min_cursor = match start {
        Ok(cursor) => cursor,
        Err(
            WorkerLaunchError::ContinuationUnknown { start_cursor }
            | WorkerLaunchError::ContinuationNotRecorded { start_cursor },
        ) => *start_cursor,
        Err(_) => admission_cursor,
    };
    if matches!(
        start,
        Ok(_)
            | Err(WorkerLaunchError::ContinuationUnknown { .. }
                | WorkerLaunchError::ContinuationNotRecorded { .. }
                | WorkerLaunchError::ProcessExitUnconfirmed)
    ) {
        latest_event_cursor_or(store, min_cursor).await
    } else {
        min_cursor
    }
}

pub(crate) async fn latest_event_cursor_or(
    store: &Arc<UnleashStore>,
    floor: EventCursor,
) -> EventCursor {
    let read_store = Arc::clone(store);
    let latest = tokio::task::spawn_blocking(move || read_store.latest_event_cursor())
        .await
        .ok()
        .and_then(Result::ok);
    match latest {
        Some(latest)
            if latest.stream_id == floor.stream_id && latest.sequence >= floor.sequence =>
        {
            latest
        }
        _ => floor,
    }
}

pub(crate) fn event_hint_span(from: EventCursor, to: EventCursor) -> usize {
    if from.stream_id == to.stream_id {
        usize::try_from(
            to.sequence
                .as_u64()
                .saturating_sub(from.sequence.as_u64())
                .saturating_add(1),
        )
        .unwrap_or(1)
    } else {
        1
    }
}

/// The owned child has acknowledged its permit after a durable start.
pub struct RunningInvocationWorker {
    pending: PendingInvocationWorker,
    acknowledgement: WorkerReply,
    start_cursor: EventCursor,
    store: Weak<UnleashStore>,
    event_sink: Option<WorkerEventSink>,
    supported_execution_versions: ExecutionVersionsAvailability,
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

    pub(crate) fn attach_event_sink(&mut self, sink: Option<WorkerEventSink>) {
        self.event_sink = sink;
    }

    /// Observe le canal privé du worker actif jusqu'à complétion de séquence native, drainage ou
    /// fermeture du canal (EOF sans résultat terminal).
    pub(crate) async fn collect_output_outcome_until_shutdown(
        &mut self,
        shutdown: impl Future<Output = ()>,
    ) -> Result<OutputCollection, WorkerLaunchError> {
        self.observe_output_until_shutdown(shutdown, true).await
    }

    /// Retain one candidate from the activated child and evaluate its pinned completion rules.
    /// Draining may cancel the read before a complete frame has been accepted.
    #[cfg(test)]
    pub(crate) async fn collect_output_until_shutdown(
        &mut self,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<(EventCursor, Sha256Digest)>, WorkerLaunchError> {
        match self.observe_output_until_shutdown(shutdown, false).await? {
            OutputCollection::CompletedSequence(seq) => Ok(Some(seq)),
            OutputCollection::Shutdown | OutputCollection::ChannelClosed => Ok(None),
        }
    }

    async fn observe_output_until_shutdown(
        &mut self,
        shutdown: impl Future<Output = ()>,
        await_non_sequence_eof_or_shutdown: bool,
    ) -> Result<OutputCollection, WorkerLaunchError> {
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
        tokio::pin!(shutdown);
        let digest = match collect_owned_invocation_output_outcome(
            stdout,
            &store,
            &self.pending.preparation,
            self.start_cursor,
            &identity,
            &self.acknowledgement,
            shutdown.as_mut(),
        )
        .await?
        {
            OutputFrameOutcome::Candidate(digest) => digest,
            OutputFrameOutcome::Shutdown => return Ok(OutputCollection::Shutdown),
            OutputFrameOutcome::ChannelClosed => return Ok(OutputCollection::ChannelClosed),
        };
        let completed = record_output_contract_verdict_with_versions(
            &store,
            &self.pending.preparation,
            (self.start_cursor, identity),
            self.acknowledgement.wire_version,
            digest,
            self.event_sink.as_ref(),
            &self.supported_execution_versions,
        )
        .await?;
        if let Some(seq) = completed {
            return Ok(OutputCollection::CompletedSequence(seq));
        }
        if !await_non_sequence_eof_or_shutdown {
            return Ok(OutputCollection::Shutdown);
        }
        let stdout = self
            .pending
            .child
            .stdout
            .as_mut()
            .ok_or(WorkerLaunchError::OutputFrame)?;
        tokio::select! {
            biased;
            () = shutdown.as_mut() => Ok(OutputCollection::Shutdown),
            frame = read_worker_frame::<WorkerOutputFrame>(stdout) => match frame {
                Ok(None | Some(_)) => Ok(OutputCollection::ChannelClosed),
                Err(_) => Err(WorkerLaunchError::OutputFrame),
            },
        }
    }

    /// Close the current worker's controller and journal reconciliation for the
    /// exact running attempt. The lease and capacity remain held.
    ///
    /// # Errors
    /// Returns an error if the exit or the reconciliation write cannot be established.
    pub async fn close(self) -> Result<(), WorkerLaunchError> {
        self.close_with_outcome(OutputCollection::Shutdown).await
    }

    /// A refused completion keeps its lease and slot in reconciliation. Once that write
    /// is durable, the supervisor can accept another worker after a confirmed normal exit.
    #[cfg(test)]
    pub(crate) async fn close_with_completion(
        self,
        completion: Option<(EventCursor, Sha256Digest)>,
    ) -> Result<(), WorkerLaunchError> {
        let outcome = completion.map_or(
            OutputCollection::Shutdown,
            OutputCollection::CompletedSequence,
        );
        self.close_with_outcome(outcome).await
    }

    /// Ferme le contrôleur selon l'issue d'observation : complétion native, arrêt global ou EOF
    /// immédiat du canal privé sans attendre un drainage global (`FUN-007`).
    pub(crate) async fn close_with_outcome(
        self,
        outcome: OutputCollection,
    ) -> Result<(), WorkerLaunchError> {
        self.close_with_outcome_signal(outcome).await.map(|_| ())
    }

    pub(crate) async fn close_with_outcome_signal(
        self,
        outcome: OutputCollection,
    ) -> Result<Option<i32>, WorkerLaunchError> {
        let Self {
            mut pending,
            start_cursor,
            store,
            event_sink,
            ..
        } = self;
        let identity = pending.process_observation();
        let Some(store) = store.upgrade() else {
            let _ = pending.reap().await;
            drop(pending.child);
            return Err(WorkerLaunchError::ContinuationNotRecorded { start_cursor });
        };

        match outcome {
            OutputCollection::CompletedSequence(completion) => {
                close_after_completed_sequence(
                    pending,
                    start_cursor,
                    &store,
                    identity,
                    completion,
                    event_sink.as_ref(),
                )
                .await?;
                Ok(None)
            }
            OutputCollection::Shutdown => {
                let exit = pending.reap().await;
                let preparation = pending.preparation;
                drop(pending.child);
                finalize_reaped_reconciliation(
                    &store,
                    preparation,
                    start_cursor,
                    identity,
                    exit,
                    event_sink.as_ref(),
                )
                .await?;
                Ok(None)
            }
            OutputCollection::ChannelClosed => {
                close_after_channel_closed(
                    pending,
                    start_cursor,
                    &store,
                    identity,
                    event_sink.as_ref(),
                )
                .await
            }
        }
    }
}

async fn close_after_completed_sequence(
    mut pending: PendingInvocationWorker,
    start_cursor: EventCursor,
    store: &Arc<UnleashStore>,
    identity: WorkerProcessObservation,
    completion: (EventCursor, Sha256Digest),
    event_sink: Option<&WorkerEventSink>,
) -> Result<(), WorkerLaunchError> {
    let exit = pending.reap().await;
    let preparation = pending.preparation;
    drop(pending.child);
    if let Ok(status) = &exit
        && status.success()
    {
        let exit_status = *status;
        let commit_store = Arc::clone(store);
        let prep_clone = preparation.clone();
        let attempt_id = prep_clone.attempt_id;
        let id_clone = identity.clone();
        let committed = tokio::task::spawn_blocking(move || {
            commit_store.finish_native_sequence(
                prep_clone,
                (start_cursor, id_clone),
                completion,
                exit_status,
                sequence::evaluate_done,
            )
        })
        .await;
        match committed {
            Ok(Ok(finish_cursor)) => {
                if let Some(sink) = event_sink {
                    sink.publish_cursor(store, finish_cursor, 3).await;
                    sink.wake_scheduler();
                }
                return Ok(());
            }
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
    finalize_reaped_reconciliation(store, preparation, start_cursor, identity, exit, event_sink)
        .await
}

async fn close_after_channel_closed(
    mut pending: PendingInvocationWorker,
    start_cursor: EventCursor,
    store: &Arc<UnleashStore>,
    identity: WorkerProcessObservation,
    event_sink: Option<&WorkerEventSink>,
) -> Result<Option<i32>, WorkerLaunchError> {
    let preparation = pending.preparation;
    drop(pending.child.stdin.take());
    drop(pending.child.stdout.take());
    match tokio::time::timeout(CHANNEL_CLOSE_EXIT_GRACE, pending.child.wait()).await {
        Ok(Ok(status)) => {
            drop(pending.child);
            let (_, exit_signal) = extract_exit_code_and_signal(status);
            record_worker_channel_reconciling(
                store,
                preparation,
                start_cursor,
                identity,
                true,
                Some(status),
                event_sink,
            )
            .await?;
            Ok(exit_signal)
        }
        Ok(Err(_)) => {
            let _ = pending.child.start_kill();
            drop(pending.child);
            record_worker_channel_reconciling(
                store,
                preparation,
                start_cursor,
                identity,
                false,
                None,
                event_sink,
            )
            .await?;
            Err(WorkerLaunchError::NativeProcess)
        }
        Err(_elapsed) => {
            // Rendre InvocationReconciling immédiatement observable pendant la
            // neutralisation OS de l'enfant qui retarde sa sortie après EOF.
            let recorded = record_worker_channel_reconciling(
                store,
                preparation,
                start_cursor,
                identity,
                false,
                None,
                event_sink,
            )
            .await;
            let _ = pending.child.start_kill();
            let reaped = tokio::time::timeout(STARTUP_TIMEOUT, pending.child.wait()).await;
            drop(pending.child);
            recorded?;
            if let Ok(Ok(status)) = reaped {
                let (_, exit_signal) = extract_exit_code_and_signal(status);
                Ok(exit_signal)
            } else {
                Err(WorkerLaunchError::ProcessExitUnconfirmed)
            }
        }
    }
}

fn extract_exit_code_and_signal(status: std::process::ExitStatus) -> (Option<i32>, Option<i32>) {
    let code = status.code();
    #[cfg(unix)]
    let signal = {
        use std::os::unix::process::ExitStatusExt as _;
        status.signal()
    };
    #[cfg(not(unix))]
    let signal = None;
    (code, signal)
}

async fn record_worker_channel_reconciling(
    store: &Arc<UnleashStore>,
    preparation: WorkerLaunchPreparation,
    start_cursor: EventCursor,
    identity: WorkerProcessObservation,
    process_exit_observed: bool,
    exit_status: Option<std::process::ExitStatus>,
    event_sink: Option<&WorkerEventSink>,
) -> Result<(), WorkerLaunchError> {
    let (exit_code, exit_signal) = exit_status.map_or((None, None), extract_exit_code_and_signal);
    let reconcile_store = Arc::clone(store);
    let written = tokio::task::spawn_blocking(move || {
        let result = reconcile_store.record_invocation_worker_channel_closed_with_exit(
            preparation,
            start_cursor,
            identity,
            process_exit_observed,
            exit_code,
            exit_signal,
        );
        if let Err(error) = &result {
            tracing::warn!(code = %error.error_code(), "Recording closed worker channel failed");
        }
        result
    })
    .await;
    let Ok(Ok(reconcile_cursor)) = written else {
        return Err(WorkerLaunchError::ContinuationNotRecorded { start_cursor });
    };
    if let Some(sink) = event_sink {
        sink.publish_cursor(store, reconcile_cursor, 1).await;
    }
    Ok(())
}

async fn finalize_reaped_reconciliation(
    store: &Arc<UnleashStore>,
    preparation: WorkerLaunchPreparation,
    start_cursor: EventCursor,
    identity: WorkerProcessObservation,
    exit: Result<std::process::ExitStatus, WorkerLaunchError>,
    event_sink: Option<&WorkerEventSink>,
) -> Result<(), WorkerLaunchError> {
    let process_exit_observed = exit.is_ok();
    let exit_status = exit.as_ref().ok().copied();
    record_worker_channel_reconciling(
        store,
        preparation,
        start_cursor,
        identity,
        process_exit_observed,
        exit_status,
        event_sink,
    )
    .await?;
    if exit?.success() {
        Ok(())
    } else {
        Err(WorkerLaunchError::NativeProcess)
    }
}

#[cfg(test)]
async fn record_output_contract_verdict(
    store: &Arc<UnleashStore>,
    preparation: &WorkerLaunchPreparation,
    start_identity: (EventCursor, WorkerProcessObservation),
    wire_version: WorkerWireVersion,
    digest: Sha256Digest,
    event_sink: Option<&WorkerEventSink>,
) -> Result<Option<(EventCursor, Sha256Digest)>, WorkerLaunchError> {
    record_output_contract_verdict_with_versions(
        store,
        preparation,
        start_identity,
        wire_version,
        digest,
        event_sink,
        &ExecutionVersionsAvailability::default(),
    )
    .await
}

async fn record_output_contract_verdict_with_versions(
    store: &Arc<UnleashStore>,
    preparation: &WorkerLaunchPreparation,
    (start, identity): (EventCursor, WorkerProcessObservation),
    wire_version: WorkerWireVersion,
    digest: Sha256Digest,
    event_sink: Option<&WorkerEventSink>,
    availability: &ExecutionVersionsAvailability,
) -> Result<Option<(EventCursor, Sha256Digest)>, WorkerLaunchError> {
    if !matches!(wire_version, WorkerWireVersion::V3 | WorkerWireVersion::V4) {
        return Ok(None);
    }
    let preparation = preparation.clone();
    let attempt_id = preparation.attempt_id;
    let sequence = wire_version == WorkerWireVersion::V4
        && preparation
            .workflow_task()
            .is_some_and(|task| task.native_sequence_definition().is_some());
    let verdict_store = Arc::clone(store);
    let eval_store = Arc::clone(store);
    let availability = availability.clone();
    let recorded = tokio::task::spawn_blocking(move || {
        let prep_for_closure = preparation.clone();
        verdict_store.record_invocation_completion_evaluation(
            &preparation,
            (start, identity),
            digest,
            |candidate, skill, pin, profile| {
                let evaluated = evaluate_worker_output_with_store_and_versions(
                    Some(&eval_store),
                    &prep_for_closure,
                    candidate,
                    skill,
                    pin,
                    profile,
                    &availability,
                )?;
                match evaluated.shape {
                    Ok(v) => tracing::info!(%attempt_id, ?v, "Worker output shape evaluated"),
                    Err(ref error) => {
                        tracing::warn!(%attempt_id, %error, "Worker output shape unavailable");
                    }
                }
                Ok(evaluated.completion_payload)
            },
        )
    })
    .await
    .map_err(|_| WorkerLaunchError::OutputPersistence)?
    .map_err(WorkerLaunchError::OutputContractEvidence)?;

    let Some((verdict_cursor, judgment_cursor)) = recorded else {
        return Ok(None);
    };
    if let Some(sink) = event_sink {
        sink.publish_cursor(store, verdict_cursor, 1).await;
        if let Some(j_cursor) = judgment_cursor {
            sink.publish_cursor(store, j_cursor, 1).await;
        }
    }
    if sequence {
        Ok(Some((verdict_cursor, digest)))
    } else {
        Ok(None)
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

pub(crate) fn prepare_frame(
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

enum OutputFrameOutcome {
    Candidate(Sha256Digest),
    Shutdown,
    ChannelClosed,
}

#[cfg(test)]
async fn collect_owned_invocation_output(
    reader: &mut (impl AsyncRead + Unpin),
    store: &Arc<UnleashStore>,
    preparation: &WorkerLaunchPreparation,
    start: EventCursor,
    identity: &WorkerProcessObservation,
    acknowledgement: &WorkerReply,
    shutdown: impl Future<Output = ()>,
) -> Result<Option<Sha256Digest>, WorkerLaunchError> {
    tokio::pin!(shutdown);
    match collect_owned_invocation_output_outcome(
        reader,
        store,
        preparation,
        start,
        identity,
        acknowledgement,
        shutdown.as_mut(),
    )
    .await?
    {
        OutputFrameOutcome::Candidate(digest) => Ok(Some(digest)),
        OutputFrameOutcome::Shutdown | OutputFrameOutcome::ChannelClosed => Ok(None),
    }
}

async fn collect_owned_invocation_output_outcome(
    reader: &mut (impl AsyncRead + Unpin),
    store: &Arc<UnleashStore>,
    preparation: &WorkerLaunchPreparation,
    start: EventCursor,
    identity: &WorkerProcessObservation,
    acknowledgement: &WorkerReply,
    mut shutdown: Pin<&mut impl Future<Output = ()>>,
) -> Result<OutputFrameOutcome, WorkerLaunchError> {
    let frame = tokio::select! {
        biased;
        () = shutdown.as_mut() => return Ok(OutputFrameOutcome::Shutdown),
        result = read_worker_frame(reader) => match result {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(OutputFrameOutcome::ChannelClosed),
            Err(_) => return Err(WorkerLaunchError::OutputFrame),
        },
    };
    let WorkerOutputFrame::OutputCandidate {
        wire_version,
        pid,
        binding,
        output_json,
    } = frame;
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
    .map(OutputFrameOutcome::Candidate)
    .map_err(WorkerLaunchError::OutputStore)
}

/// Évalue un candidat de sortie d'invocation avec vérification stricte des versions épinglées
/// de compilateur, d'évaluateur de contrats et de catalogue de validateurs (`REQ-ROLE-005`).
///
/// # Errors
/// Retourne [`StoreError::EvidenceUnavailable`] sans repli vers `latest` si une version épinglée
/// est absente de `availability`, ou une erreur de validation/persistance.
pub fn evaluate_pinned_invocation_output(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
    digest: Sha256Digest,
    availability: &ExecutionVersionsAvailability,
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
    evaluate_worker_output_with_store_and_versions(
        Some(store),
        preparation,
        &candidate,
        &skill,
        &pin,
        &profile,
        availability,
    )
    .map_err(WorkerLaunchError::OutputContractEvidence)?
    .shape
    .map_err(WorkerLaunchError::OutputSchema)
}

#[cfg(test)]
fn evaluate_owned_invocation_output(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
    digest: Sha256Digest,
) -> Result<SchemaVerdict, WorkerLaunchError> {
    evaluate_pinned_invocation_output(
        store,
        preparation,
        digest,
        &ExecutionVersionsAvailability::default(),
    )
}

struct WorkerOutputEvaluation {
    shape: Result<SchemaVerdict, SchemaRuleError>,
    completion_payload: Option<(WorkflowOutputVerdict, Vec<Value>, Option<Value>)>,
}

#[cfg(test)]
#[expect(
    dead_code,
    reason = "Conservé pour les tests unitaires synchrones sur règles json_schema sans store"
)]
fn evaluate_worker_output(
    preparation: &WorkerLaunchPreparation,
    candidate: &[u8],
    skill: &Value,
    pin: &WorkflowValidationRegistryEntry,
    profile: &Value,
) -> Result<WorkerOutputEvaluation, StoreError> {
    evaluate_worker_output_with_store_and_versions(
        None,
        preparation,
        candidate,
        skill,
        pin,
        profile,
        &ExecutionVersionsAvailability::default(),
    )
}

fn evaluate_worker_output_with_store_and_versions(
    store: Option<&UnleashStore>,
    preparation: &WorkerLaunchPreparation,
    candidate: &[u8],
    skill: &Value,
    pin: &WorkflowValidationRegistryEntry,
    profile: &Value,
    availability: &ExecutionVersionsAvailability,
) -> Result<WorkerOutputEvaluation, StoreError> {
    let task = preparation
        .workflow_task()
        .ok_or_else(output_contract_unavailable)?;
    let validated_profile =
        validate_contract_profile_value(profile).map_err(|_| output_contract_unavailable())?;
    let pinned_catalog = availability.validate_pinned(&validated_profile.execution_versions)?;
    let rules = local_contract_rules_with_catalog(
        skill,
        pin.entry_id.as_str(),
        pin.version,
        pinned_catalog,
    )
    .ok_or_else(output_contract_unavailable)?;
    if !matches_local_contract_profile_with_availability(
        profile,
        pin.entry_id.as_str(),
        pin.version,
        skill,
        rules,
        availability,
    )? {
        return Err(output_contract_unavailable());
    }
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
    let schema_status = match shape {
        Ok(SchemaVerdict::Pass) => VerdictStatus::Pass,
        Ok(SchemaVerdict::Fail) => VerdictStatus::Fail,
        Err(_) => VerdictStatus::Unknown,
    };

    let contract_val = skill
        .get("contract")
        .ok_or_else(output_contract_unavailable)?;
    let validated = validate_contract_definition_value(contract_val, pinned_catalog)
        .map_err(|_| output_contract_unavailable())?;
    let completion_rules: Vec<&ValidatedContractRule> = validated
        .rules
        .iter()
        .filter(|r| r.phase == RulePhase::Completion)
        .collect();
    if completion_rules.is_empty() {
        return Ok(WorkerOutputEvaluation {
            shape,
            completion_payload: None,
        });
    }

    let pure_schema = completion_rules
        .iter()
        .all(|r| matches!(r.parameters, RuleParameters::JsonSchema { .. }));
    if pure_schema {
        let payload = evaluate_pure_schema_completion_rules(
            &completion_rules,
            task.inputs(),
            input_schema,
            schema_status,
        );
        return Ok(WorkerOutputEvaluation {
            shape,
            completion_payload: Some(payload),
        });
    }

    let store = store.ok_or_else(output_contract_unavailable)?;
    let truth_payload = evaluate_truth_completion_rules(
        store,
        preparation,
        task,
        pin,
        &completion_rules,
        (&instance, input_schema, schema_status),
    )?;
    Ok(WorkerOutputEvaluation {
        shape,
        completion_payload: Some(truth_payload),
    })
}

fn evaluate_pure_schema_completion_rules(
    completion_rules: &[&ValidatedContractRule],
    inputs: &Value,
    input_schema: &Value,
    output_status: VerdictStatus,
) -> (WorkflowOutputVerdict, Vec<Value>, Option<Value>) {
    let mut rule_results = Vec::with_capacity(completion_rules.len());
    let mut agg_inputs = Vec::with_capacity(completion_rules.len());
    for rule in completion_rules {
        let status = match &rule.parameters {
            RuleParameters::JsonSchema {
                target: unleash_harness::contract::SchemaTarget::Output,
            } => output_status,
            RuleParameters::JsonSchema {
                target: unleash_harness::contract::SchemaTarget::Input,
            } => eval_completion_input_schema(input_schema, inputs),
            _ => VerdictStatus::Unknown,
        };
        rule_results.push(json!({
            "rule_id": rule.id,
            "rule_sha256": rule.digest,
            "validator": rule.validator.as_str(),
            "status": verdict_status_str(status),
        }));
        agg_inputs.push(RuleResult {
            severity: to_eval_severity(rule.severity),
            on_unknown: to_eval_on_unknown(rule.on_unknown),
            status,
        });
    }
    let agg = evaluate_completion(&agg_inputs);
    let verdict = map_completion_to_workflow_verdict(agg.status(), agg.completion());
    (verdict, rule_results, None)
}

const fn to_eval_severity(severity: unleash_harness::contract::RuleSeverity) -> RuleSeverity {
    match severity {
        unleash_harness::contract::RuleSeverity::Required => RuleSeverity::Required,
        unleash_harness::contract::RuleSeverity::Informational => RuleSeverity::Informational,
    }
}

const fn to_eval_on_unknown(on_unknown: unleash_harness::contract::OnUnknown) -> OnUnknown {
    match on_unknown {
        unleash_harness::contract::OnUnknown::Block => OnUnknown::Block,
        unleash_harness::contract::OnUnknown::Fail => OnUnknown::Fail,
    }
}

const fn map_completion_to_workflow_verdict(
    status: VerdictStatus,
    decision: CompletionDecision,
) -> WorkflowOutputVerdict {
    match status {
        VerdictStatus::Pass => WorkflowOutputVerdict::Pass,
        VerdictStatus::Fail => WorkflowOutputVerdict::Fail,
        VerdictStatus::Unknown if matches!(decision, CompletionDecision::Failed) => {
            WorkflowOutputVerdict::UnknownFailed
        }
        VerdictStatus::Unknown => WorkflowOutputVerdict::UnknownBlocked,
    }
}

const fn verdict_status_str(status: VerdictStatus) -> &'static str {
    match status {
        VerdictStatus::Pass => "pass",
        VerdictStatus::Fail => "fail",
        VerdictStatus::Unknown => "unknown",
    }
}

const fn completion_decision_str(decision: CompletionDecision) -> &'static str {
    match decision {
        CompletionDecision::Allowed => "allowed",
        CompletionDecision::NeedEvidence => "need_evidence",
        CompletionDecision::Failed => "failed",
    }
}

/// Format d'observation brute contenant la sortie `JUnit` XML ou Go `test -json`.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawTestObservationDoc {
    pub schema_version: String,
    pub observation_id: String,
    pub producer_ref: VersionedId,
    pub action_id: String,
    pub execution_binding_id: String,
    pub expectation_ref: ExactRef,
    pub subject: SubjectRef,
    pub observed_command: CommandSpec,
    pub process_state: ProcessState,
    pub exit_code: Option<i32>,
    pub parser_ref: VersionedId,
    pub raw_output: String,
}

/// Retourne le libellé JSON canonique d'un état de parsing [`ParseState`].
pub(crate) const fn parse_state_str(state: ParseState) -> &'static str {
    match state {
        ParseState::Complete => "complete",
        ParseState::Incomplete => "incomplete",
        ParseState::Unavailable => "unavailable",
    }
}

/// Sérialise un résumé déterministe de [`ParsedTestReport`] pour les événements et lectures.
pub(crate) fn parsed_report_summary_json(report: &ParsedTestReport) -> Value {
    json!({
        "parser_id": report.parser_id,
        "parser_version": report.parser_version,
        "parse_state": parse_state_str(report.parse_state),
        "counts": report.counts,
        "errored_count": report.errored_count,
        "has_package_failure": report.has_package_failure,
        "report_sha256": report.report_sha256.hex(),
        "diagnostic": report.diagnostic,
    })
}

/// Parse une observation brute `unleash.raw-test-observation.v1` via les parseurs bornés F008
/// et projette sa [`TestExecutionObservation`] validée.
pub(crate) fn parse_raw_test_observation_doc(
    doc: &Value,
) -> Result<
    (
        TestExecutionObservation,
        ObservationMetadata,
        ParsedTestReport,
    ),
    String,
> {
    let raw: RawTestObservationDoc = serde_json::from_value(doc.clone())
        .map_err(|e| format!("observation brute invalide : {e}"))?;
    if raw.schema_version != "unleash.raw-test-observation.v1" {
        return Err(String::from(
            "schema_version attendu : unleash.raw-test-observation.v1",
        ));
    }
    if raw.parser_ref != raw.observed_command.parser_ref {
        return Err(String::from(
            "parser_ref diverge de observed_command.parser_ref dans raw-test-observation",
        ));
    }
    let parsed = parse_test_report(
        &raw.parser_ref.id,
        raw.parser_ref.version,
        raw.raw_output.as_bytes(),
    );
    if parsed.parse_state == ParseState::Unavailable {
        return Err(parsed.diagnostic.unwrap_or_else(|| {
            String::from("rapport brut rejeté par le parseur versionné (Unavailable)")
        }));
    }
    let obs = TestExecutionObservation {
        schema_version: String::from("unleash.test-execution-observation.v1"),
        observation_id: raw.observation_id,
        producer_ref: raw.producer_ref,
        action_id: raw.action_id,
        execution_binding_id: raw.execution_binding_id,
        expectation_ref: raw.expectation_ref,
        subject: raw.subject,
        observed_command: raw.observed_command,
        result: ObservedExecutionResult {
            process_state: raw.process_state,
            exit_code: raw.exit_code,
            parse_state: parsed.parse_state,
            cases: parsed.counts,
        },
    };
    obs.validate()
        .map_err(|r| format!("invariants d'observation brute violés : {r:?}"))?;
    let meta = ObservationMetadata {
        report_sha256: Some(parsed.report_sha256),
        has_package_failure: parsed.has_package_failure,
        snapshot_coherent: true,
        observation_cursor: None,
        ..ObservationMetadata::default()
    };
    Ok((obs, meta, parsed))
}

struct SealAuthorityContext<'a> {
    contract_id: &'a str,
    contract_version: u64,
    contract_digest: Sha256Digest,
    profile_hash: Sha256Digest,
    bundle_hash: Sha256Digest,
    mission_id: &'a str,
    mission_manifest_hash: Option<Sha256Digest>,
    scope_id: &'a str,
    scope_revision: u64,
}

#[cfg(test)]
fn prepare_pre_dispatch_expectations(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
) -> Result<Vec<Value>, StoreError> {
    prepare_pre_dispatch_expectations_with_versions(
        store,
        preparation,
        &ExecutionVersionsAvailability::default(),
    )
}

fn prepare_pre_dispatch_expectations_with_versions(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
    availability: &ExecutionVersionsAvailability,
) -> Result<Vec<Value>, StoreError> {
    let Some(task) = preparation.workflow_task() else {
        return Ok(Vec::new());
    };
    let Some(entry_skill) = task.entry_skill() else {
        return Ok(Vec::new());
    };
    let skill_val = parse_worker_output_document(entry_skill.bytes())?;
    let Some(contract_val) = skill_val.get("contract") else {
        return Ok(Vec::new());
    };
    let context_val = read_optional_json_object(store, Some(preparation.context_manifest_digest));
    let inputs = task.inputs().clone();
    let scope_id = preparation.scope_id.clone();
    let scope_revision = preparation.scope_revision.as_u64();

    store.prepare_worker_pre_dispatch_seal(
        preparation,
        |profile_val, bundle_val, db_raw_expectations, seal_meta| {
            let validated_profile =
                validate_contract_profile_value(profile_val).map_err(|err| {
                    StoreError::ContractViolation {
                        reason: Some(ReasonCode::ContractRejected),
                        message: format!("profil contractuel invalide avant dispatch : {err}"),
                    }
                })?;
            let pinned_catalog =
                availability.validate_pinned(&validated_profile.execution_versions)?;
            let validated = validate_contract_definition_value(contract_val, pinned_catalog)
                .map_err(|err| StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message: format!("contrat d'entrée invalide avant dispatch : {err}"),
                })?;
            if validated.required_expectation_slots.is_empty() {
                return Ok(Vec::new());
            }
            let rules = local_contract_rules_with_catalog(
                &skill_val,
                &validated.contract_id,
                validated.version,
                pinned_catalog,
            )
            .ok_or_else(|| StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: String::from("règles contractuelles locales invalides avant dispatch"),
            })?;
            resolve_pre_dispatch_seals_in_snapshot(
                &validated,
                &skill_val,
                rules,
                (&inputs, context_val.as_ref(), &scope_id, scope_revision),
                profile_val,
                bundle_val,
                db_raw_expectations,
                seal_meta,
                availability,
            )
        },
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Résolution pure des scellements pré-dispatch sur le snapshot du store"
)]
fn resolve_pre_dispatch_seals_in_snapshot(
    validated: &unleash_harness::contract::ValidatedContractDefinition,
    skill_val: &Value,
    rules: &[Value],
    (inputs, context_val, scope_id, scope_revision): (&Value, Option<&Value>, &str, u64),
    profile_val: &Value,
    bundle_val: Option<&Value>,
    db_raw_expectations: &[Value],
    seal_meta: &Value,
    availability: &ExecutionVersionsAvailability,
) -> Result<Vec<Value>, StoreError> {
    if !matches_local_contract_profile_with_availability(
        profile_val,
        &validated.contract_id,
        validated.version,
        skill_val,
        rules,
        availability,
    )? {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from(
                "contrat de skill incompatible avec le profil épinglé avant dispatch",
            ),
        });
    }
    let profile_hash: Sha256Digest = seal_meta
        .get("profile_hash")
        .and_then(Value::as_str)
        .ok_or_else(output_contract_unavailable)?
        .parse()?;
    let bundle_hash: Sha256Digest = seal_meta
        .get("bundle_hash")
        .and_then(Value::as_str)
        .ok_or_else(output_contract_unavailable)?
        .parse()?;
    let mission_id = seal_meta
        .get("mission_id")
        .and_then(Value::as_str)
        .ok_or_else(output_contract_unavailable)?;
    let mission_manifest_hash = seal_meta
        .get("mission_manifest_hash")
        .and_then(Value::as_str)
        .map(str::parse::<Sha256Digest>)
        .transpose()?;
    let mut db_expectations = Vec::with_capacity(db_raw_expectations.len());
    for raw in db_raw_expectations {
        if let Ok(exp) = serde_json::from_value::<ExpectedTestExecution>(raw.clone())
            && exp.validate().is_ok()
        {
            db_expectations.push(exp);
        }
    }
    let auth_ctx = SealAuthorityContext {
        contract_id: &validated.contract_id,
        contract_version: validated.version,
        contract_digest: validated.digest,
        profile_hash,
        bundle_hash,
        mission_id,
        mission_manifest_hash,
        scope_id,
        scope_revision,
    };
    let mut prepared = Vec::with_capacity(validated.required_expectation_slots.len());
    for slot in &validated.required_expectation_slots {
        let expectation = resolve_expectation_for_slot(
            slot,
            &auth_ctx,
            inputs,
            context_val,
            bundle_val,
            &db_expectations,
        )?;
        let rule_ids: Vec<String> = validated
            .rules
            .iter()
            .filter_map(|r| match &r.parameters {
                RuleParameters::TestExecutionMatches {
                    expectation_slot, ..
                }
                | RuleParameters::ClaimPredicateMatches {
                    expectation_slot, ..
                } if expectation_slot == slot => Some(r.id.clone()),
                _ => None,
            })
            .collect();
        prepared.push(json!({
            "slot": slot,
            "expectation": expectation,
            "rule_ids": rule_ids,
            "contract_ref": {
                "id": validated.contract_id,
                "version": validated.version,
                "sha256": validated.digest.hex(),
            },
        }));
    }
    Ok(prepared)
}

fn build_pre_dispatch_sealed_binding(
    item: &Value,
    action_id: &str,
    stream_id: &str,
    sequence: u64,
) -> Result<Value, StoreError> {
    let slot = item
        .get("slot")
        .and_then(Value::as_str)
        .ok_or_else(output_contract_unavailable)?
        .to_owned();
    let contract_ref: ExactRef = item
        .get("contract_ref")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or_else(output_contract_unavailable)?;
    let rule_ids: Vec<String> = item
        .get("rule_ids")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or_else(output_contract_unavailable)?;
    let expectation: ExpectedTestExecution = item
        .get("expectation")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or_else(output_contract_unavailable)?;
    let inv_id = item
        .get("invocation_id")
        .and_then(Value::as_str)
        .ok_or_else(output_contract_unavailable)?;
    let attempt_id = item
        .get("attempt_id")
        .and_then(Value::as_str)
        .ok_or_else(output_contract_unavailable)?;
    let prepared_rev = item
        .get("prepared_revision")
        .and_then(Value::as_u64)
        .ok_or_else(output_contract_unavailable)?;
    let binding_id = format!("bind-{attempt_id}-{slot}");
    let activation = ActivationRef {
        id: inv_id.to_owned(),
        revision: prepared_rev.saturating_add(1),
    };
    let sealed_cursor = SealedCursor {
        stream_id: stream_id.to_owned(),
        sequence,
    };
    let binding = SealedExecutionBinding::seal(
        binding_id,
        contract_ref,
        rule_ids,
        slot,
        &expectation,
        activation,
        action_id.to_owned(),
        sealed_cursor,
    )
    .map_err(|err| StoreError::ContractViolation {
        reason: Some(ReasonCode::EvidenceProjectionInvalid),
        message: err.to_string(),
    })?;
    Ok(serde_json::to_value(binding)?)
}

fn read_optional_json_object(store: &UnleashStore, digest: Option<Sha256Digest>) -> Option<Value> {
    let d = digest?;
    let bytes = store.read_verified_object_bytes(d).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    parse_json_value_strict(text).ok()
}

fn verify_expectation_authority_and_scope(
    slot: &str,
    ctx: &SealAuthorityContext<'_>,
    exp: &ExpectedTestExecution,
) -> Result<(), StoreError> {
    let reject = |reason: ReasonCode, message: String| StoreError::ContractViolation {
        reason: Some(reason),
        message,
    };
    exp.validate()
        .map_err(|e| reject(ReasonCode::EvidenceProjectionInvalid, e.to_string()))?;
    if exp.expectation_id != slot {
        return Err(reject(
            ReasonCode::ExpectedExecutionMissing,
            format!(
                "expectation_id '{}' ne correspond pas au slot '{slot}'",
                exp.expectation_id
            ),
        ));
    }
    if exp.subject.scope_id != ctx.scope_id || exp.subject.scope_revision != ctx.scope_revision {
        return Err(reject(
            ReasonCode::EvidenceExecutionMismatch,
            format!(
                "sujet d'attente hors périmètre pour '{slot}' : scope {}@{} != {}@{}",
                exp.subject.scope_id, exp.subject.scope_revision, ctx.scope_id, ctx.scope_revision
            ),
        ));
    }
    let auth_ok = match exp.authority_ref.kind {
        AuthorityKind::Contract => {
            exp.authority_ref.id == ctx.contract_id
                && exp.authority_ref.version == ctx.contract_version
                && (exp.authority_ref.sha256 == ctx.contract_digest
                    || exp.authority_ref.sha256 == ctx.profile_hash)
        }
        AuthorityKind::ExecutionPlan => {
            !exp.authority_ref.id.trim().is_empty() && exp.authority_ref.sha256 == ctx.bundle_hash
        }
        AuthorityKind::MissionMandate => {
            exp.authority_ref.id == ctx.mission_id
                && ctx
                    .mission_manifest_hash
                    .is_some_and(|mh| exp.authority_ref.sha256 == mh)
        }
    };
    if !auth_ok {
        return Err(reject(
            ReasonCode::ContractRejected,
            format!("authority_ref invalide ou non autorisée pour le slot '{slot}'"),
        ));
    }
    Ok(())
}

fn resolve_expectation_for_slot(
    slot: &str,
    ctx: &SealAuthorityContext<'_>,
    inputs: &Value,
    context: Option<&Value>,
    bundle: Option<&Value>,
    db_expectations: &[ExpectedTestExecution],
) -> Result<ExpectedTestExecution, StoreError> {
    let missing_err = || StoreError::ContractViolation {
        reason: Some(ReasonCode::ExpectedExecutionMissing),
        message: format!("attendu d'exécution manquant ou invalide pour le slot '{slot}'"),
    };
    let pointer_a = format!("/expected_executions/{slot}");
    let pointer_b = format!("/expectations/{slot}");
    let mut candidates: Vec<ExpectedTestExecution> = Vec::new();
    for source in [bundle, context, Some(inputs)].into_iter().flatten() {
        for ptr in [&pointer_a, &pointer_b] {
            if let Some(val) = source.pointer(ptr) {
                let exp: ExpectedTestExecution =
                    serde_json::from_value(val.clone()).map_err(|_| missing_err())?;
                verify_expectation_authority_and_scope(slot, ctx, &exp)?;
                candidates.push(exp);
            }
        }
    }
    for exp in db_expectations {
        if exp.expectation_id == slot {
            verify_expectation_authority_and_scope(slot, ctx, exp)?;
            candidates.push(exp.clone());
        }
    }
    let Some(first) = candidates.first().cloned() else {
        return Err(missing_err());
    };
    let Ok(first_ref) = first.exact_ref() else {
        return Err(missing_err());
    };
    for other in candidates.iter().skip(1) {
        if other.exact_ref().ok().as_ref() != Some(&first_ref) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceAmbiguous),
                message: format!("attendus d'exécution divergents pour le slot '{slot}'"),
            });
        }
    }
    Ok(first)
}

struct LoadedTestObservation {
    evidence_id: String,
    obs: TestExecutionObservation,
    meta: ObservationMetadata,
}

struct LoadedClaimItem {
    evidence_id: String,
    doc: Value,
    claim: Option<ContractClaim>,
    parse_error: Option<String>,
    subject_snap_sha256: Option<String>,
}

struct LoadedRunTruthEvidence {
    bindings_by_slot:
        BTreeMap<String, Vec<(SealedExecutionBinding, Option<ExpectedTestExecution>)>>,
    observations: Vec<LoadedTestObservation>,
    claims: Vec<LoadedClaimItem>,
    context_doc: Value,
    projection_errors: Vec<String>,
}

fn evaluate_truth_completion_rules(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
    task: &unleash_store::WorkerWorkflowTask,
    pin: &WorkflowValidationRegistryEntry,
    completion_rules: &[&ValidatedContractRule],
    (output_val, input_schema, schema_status): (&Value, &Value, VerdictStatus),
) -> Result<(WorkflowOutputVerdict, Vec<Value>, Option<Value>), StoreError> {
    let loaded = load_run_truth_evidence(store, preparation, task)?;
    let root_doc = json!({
        "input": task.inputs(),
        "output": output_val,
        "context": loaded.context_doc,
    });
    let mut rule_results = Vec::with_capacity(completion_rules.len());
    let mut aggregate_inputs = Vec::with_capacity(completion_rules.len());
    let mut used_bindings = BTreeSet::new();
    let mut used_claims = BTreeSet::new();
    let mut used_observations = BTreeSet::new();

    for rule in completion_rules {
        let status = evaluate_single_completion_rule(
            rule,
            &loaded,
            &root_doc,
            (task.inputs(), input_schema, schema_status),
            (
                &mut rule_results,
                &mut used_bindings,
                &mut used_claims,
                &mut used_observations,
            ),
        );
        aggregate_inputs.push(RuleResult {
            severity: to_eval_severity(rule.severity),
            on_unknown: to_eval_on_unknown(rule.on_unknown),
            status,
        });
    }

    let agg = evaluate_completion(&aggregate_inputs);
    let overall_status = agg.status();
    let completion_decision = agg.completion();
    let verdict = map_completion_to_workflow_verdict(overall_status, completion_decision);
    let scope = match pin.scope {
        WorkflowValidationRegistryScope::Global => json!({"kind": "global"}),
        WorkflowValidationRegistryScope::Project(project) => {
            json!({"kind": "project", "owner_id": project})
        }
    };
    let contract_ref = json!({
        "registry_version_id": pin.registry_version_id.as_str(),
        "content_hash": pin.content_hash,
        "scope": scope,
    });
    let judgment_verdict_str = match overall_status {
        VerdictStatus::Pass => "satisfied",
        VerdictStatus::Fail => "violated",
        VerdictStatus::Unknown => "unknown",
    };
    let claim_ids: Vec<String> = used_claims.into_iter().collect();
    let observation_ids: Vec<String> = used_observations.into_iter().collect();
    let sealed_binding_ids: Vec<String> = used_bindings.into_iter().collect();
    let snapshot_ref =
        resolve_truth_snapshot_ref(&loaded, &sealed_binding_ids, &observation_ids, &claim_ids);
    let judgment_spec = json!({
        "snapshot_ref": snapshot_ref,
        "doc": {
            "contract_ref": contract_ref,
            "verdict": judgment_verdict_str,
            "claim_ids": claim_ids,
            "observation_ids": observation_ids,
            "sealed_binding_ids": sealed_binding_ids,
            "truth_evaluation": {
                "overall_status": verdict_status_str(overall_status),
                "completion_decision": completion_decision_str(completion_decision),
                "rules": rule_results,
            },
        },
    });
    Ok((verdict, rule_results, Some(judgment_spec)))
}

fn resolve_truth_snapshot_ref(
    loaded: &LoadedRunTruthEvidence,
    sealed_binding_ids: &[String],
    observation_ids: &[String],
    claim_ids: &[String],
) -> Option<String> {
    let mut snapshots: BTreeSet<(String, String)> = BTreeSet::new();
    for bindings in loaded.bindings_by_slot.values() {
        for (binding, exp_opt) in bindings {
            if sealed_binding_ids.is_empty() || sealed_binding_ids.contains(&binding.binding_id) {
                let _ = snapshots.insert((
                    binding.subject.snapshot_ref.id.clone(),
                    binding.subject.snapshot_ref.sha256.hex(),
                ));
                if let Some(exp) = exp_opt {
                    let _ = snapshots.insert((
                        exp.subject.snapshot_ref.id.clone(),
                        exp.subject.snapshot_ref.sha256.hex(),
                    ));
                }
            }
        }
    }
    for obs in &loaded.observations {
        if observation_ids.contains(&obs.evidence_id) {
            let _ = snapshots.insert((
                obs.obs.subject.snapshot_ref.id.clone(),
                obs.obs.subject.snapshot_ref.sha256.hex(),
            ));
        }
    }
    for claim_item in &loaded.claims {
        if claim_ids.contains(&claim_item.evidence_id)
            && let Some(claim) = &claim_item.claim
        {
            let _ = snapshots.insert((
                claim.subject.snapshot_ref.id.clone(),
                claim.subject.snapshot_ref.sha256.hex(),
            ));
        }
    }
    if snapshots.len() == 1 {
        snapshots
            .into_iter()
            .next()
            .map(|(id, _)| id)
            .filter(|id| !id.trim().is_empty())
    } else {
        None
    }
}

fn eval_completion_input_schema(input_schema: &Value, inputs: &Value) -> VerdictStatus {
    match evaluate_schema_rule(
        "json_schema",
        &json!({"target": "input"}),
        SchemaCheck {
            schema: input_schema,
            instance: inputs,
        },
        SchemaCheck {
            schema: &Value::Null,
            instance: &Value::Null,
        },
    ) {
        Ok(SchemaVerdict::Pass) => VerdictStatus::Pass,
        Ok(SchemaVerdict::Fail) => VerdictStatus::Fail,
        Err(_) => VerdictStatus::Unknown,
    }
}

fn evaluate_single_completion_rule(
    rule: &ValidatedContractRule,
    loaded: &LoadedRunTruthEvidence,
    root_doc: &Value,
    (inputs, input_schema, schema_status): (&Value, &Value, VerdictStatus),
    acc: (
        &mut Vec<Value>,
        &mut BTreeSet<String>,
        &mut BTreeSet<String>,
        &mut BTreeSet<String>,
    ),
) -> VerdictStatus {
    let (rule_results, used_bindings, used_claims, used_observations) = acc;
    let mut detail = String::from("règle évaluée");
    let status = match &rule.parameters {
        RuleParameters::JsonSchema { target } => match target {
            unleash_harness::contract::SchemaTarget::Output => schema_status,
            unleash_harness::contract::SchemaTarget::Input => {
                eval_completion_input_schema(input_schema, inputs)
            }
        },
        RuleParameters::TestExecutionMatches {
            observation_pointer,
            expectation_slot,
        } => {
            let (st, msg, b_id, obs_ids) =
                eval_test_execution_rule(loaded, root_doc, observation_pointer, expectation_slot);
            detail = msg;
            if let Some(b) = b_id {
                let _ = used_bindings.insert(b);
            }
            used_observations.extend(obs_ids);
            st
        }
        RuleParameters::ClaimPredicateMatches {
            claim_pointer,
            expectation_slot,
            predicate_ref,
        } => {
            let (st, msg, b_id, c_id, obs_ids) = eval_claim_truth_rule(
                loaded,
                root_doc,
                claim_pointer,
                expectation_slot,
                *predicate_ref,
            );
            detail = msg;
            if let Some(b) = b_id {
                let _ = used_bindings.insert(b);
            }
            if let Some(c) = c_id {
                let _ = used_claims.insert(c);
            }
            used_observations.extend(obs_ids);
            st
        }
        RuleParameters::ObservedProcessExit {
            expected_exit_code, ..
        } => {
            let st = eval_legacy_process_exit(loaded, *expected_exit_code);
            detail = format!("observed_process_exit={}", verdict_status_str(st));
            st
        }
        RuleParameters::TestObservationMatches {
            parser_id,
            parser_version,
            min_cases,
            require_all_passed,
            ..
        } => {
            let st = eval_legacy_test_observation(
                loaded,
                parser_id,
                *parser_version,
                *min_cases,
                *require_all_passed,
            );
            detail = format!("test_observation_matches={}", verdict_status_str(st));
            st
        }
        RuleParameters::ClaimEvidenceLinks {
            claim_pointer,
            require_snapshot_match,
        } => {
            let st =
                eval_legacy_claim_links(loaded, root_doc, claim_pointer, *require_snapshot_match);
            detail = format!("claim_evidence_links={}", verdict_status_str(st));
            st
        }
        _ => {
            detail = format!(
                "validateur '{}' sans preuve d'observation vérifiable",
                rule.validator.as_str()
            );
            VerdictStatus::Unknown
        }
    };
    rule_results.push(json!({
        "rule_id": rule.id,
        "rule_sha256": rule.digest,
        "validator": rule.validator.as_str(),
        "status": verdict_status_str(status),
        "detail": detail,
    }));
    status
}

fn load_run_truth_evidence(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
    task: &unleash_store::WorkerWorkflowTask,
) -> Result<LoadedRunTruthEvidence, StoreError> {
    let raw_pool = store.read_worker_truth_evidence(preparation)?;
    let context_doc = raw_pool.get("context").cloned().unwrap_or(Value::Null);
    let mut projection_errors = Vec::new();
    let expected_list = decode_run_expectations(&raw_pool, &mut projection_errors);
    let bindings_by_slot = decode_run_bindings(
        &raw_pool,
        &expected_list,
        &context_doc,
        task.inputs(),
        &mut projection_errors,
    );
    let observations = decode_run_observations(&raw_pool, &mut projection_errors);
    let claims = decode_run_claims(&raw_pool, &mut projection_errors);

    Ok(LoadedRunTruthEvidence {
        bindings_by_slot,
        observations,
        claims,
        context_doc,
        projection_errors,
    })
}

fn decode_run_expectations(
    raw_pool: &Value,
    projection_errors: &mut Vec<String>,
) -> Vec<ExpectedTestExecution> {
    let mut expected_list = Vec::new();
    if let Some(raw_exps) = raw_pool.get("expectations").and_then(Value::as_array) {
        for raw_exp in raw_exps {
            match serde_json::from_value::<ExpectedTestExecution>(raw_exp.clone()) {
                Ok(exp) => match exp.validate() {
                    Ok(()) => expected_list.push(exp),
                    Err(e) => projection_errors
                        .push(format!("expected-test-execution invalide en base : {e}")),
                },
                Err(e) => projection_errors
                    .push(format!("expected-test-execution malformé en base : {e}")),
            }
        }
    }
    expected_list
}

fn decode_run_bindings(
    raw_pool: &Value,
    expected_list: &[ExpectedTestExecution],
    context_doc: &Value,
    inputs: &Value,
    projection_errors: &mut Vec<String>,
) -> BTreeMap<String, Vec<(SealedExecutionBinding, Option<ExpectedTestExecution>)>> {
    let mut bindings_by_slot: BTreeMap<
        String,
        Vec<(SealedExecutionBinding, Option<ExpectedTestExecution>)>,
    > = BTreeMap::new();
    let Some(raw_bindings) = raw_pool.get("bindings").and_then(Value::as_array) else {
        return bindings_by_slot;
    };
    for item in raw_bindings {
        if let Some(err) = item.get("corrupt_error").and_then(Value::as_str) {
            projection_errors.push(err.to_owned());
            continue;
        }
        let Some(b_val) = item.get("binding") else {
            projection_errors.push(String::from("binding manquant dans l'instantané F008"));
            continue;
        };
        let binding = match serde_json::from_value::<SealedExecutionBinding>(b_val.clone()) {
            Ok(b) => b,
            Err(e) => {
                projection_errors.push(format!("binding scellé malformé : {e}"));
                continue;
            }
        };
        if let Err(e) = binding.validate() {
            projection_errors.push(format!("invariants de binding scellé violés : {e}"));
            continue;
        }
        let exp = find_matching_expectation(&binding, expected_list, context_doc, inputs);
        bindings_by_slot
            .entry(binding.expectation_slot.clone())
            .or_default()
            .push((binding, exp));
    }
    bindings_by_slot
}

fn decode_run_observations(
    raw_pool: &Value,
    projection_errors: &mut Vec<String>,
) -> Vec<LoadedTestObservation> {
    let mut observations = Vec::new();
    let Some(raw_obs) = raw_pool.get("observations").and_then(Value::as_array) else {
        return observations;
    };
    for item in raw_obs {
        if let Some(err) = item.get("corrupt_error").and_then(Value::as_str) {
            projection_errors.push(err.to_owned());
            continue;
        }
        let Some(ev_id) = item.get("evidence_id").and_then(Value::as_str) else {
            projection_errors.push(String::from("observation sans evidence_id"));
            continue;
        };
        let Some(doc) = item.get("doc") else {
            projection_errors.push(format!("observation {ev_id} sans document CAS"));
            continue;
        };
        let obs_cursor = match (
            item.get("stream_id").and_then(Value::as_str),
            item.get("sequence").and_then(Value::as_u64),
        ) {
            (Some(s), Some(seq)) => Some(SealedCursor {
                stream_id: s.to_owned(),
                sequence: seq,
            }),
            _ => None,
        };
        decode_run_observation_item(ev_id, doc, obs_cursor, &mut observations, projection_errors);
    }
    observations
}

fn decode_run_claims(
    raw_pool: &Value,
    projection_errors: &mut Vec<String>,
) -> Vec<LoadedClaimItem> {
    let mut claims = Vec::new();
    let Some(raw_claims) = raw_pool.get("claims").and_then(Value::as_array) else {
        return claims;
    };
    for item in raw_claims {
        if let Some(err) = item.get("corrupt_error").and_then(Value::as_str) {
            projection_errors.push(err.to_owned());
            continue;
        }
        let Some(ev_id) = item.get("evidence_id").and_then(Value::as_str) else {
            projection_errors.push(String::from("claim sans evidence_id"));
            continue;
        };
        let Some(doc) = item.get("doc").cloned() else {
            projection_errors.push(format!("claim {ev_id} sans document CAS"));
            continue;
        };
        let snap_sha = doc
            .pointer("/subject/snapshot_ref/sha256")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let (claim, parse_error) = match parse_claim_value(&doc) {
            Ok(c) => (Some(c), None),
            Err(e) => (None, Some(e.to_string())),
        };
        claims.push(LoadedClaimItem {
            evidence_id: ev_id.to_owned(),
            doc,
            claim,
            parse_error,
            subject_snap_sha256: snap_sha,
        });
    }
    claims
}

fn decode_run_observation_item(
    ev_id: &str,
    doc: &Value,
    obs_cursor: Option<SealedCursor>,
    observations: &mut Vec<LoadedTestObservation>,
    projection_errors: &mut Vec<String>,
) {
    match doc.get("schema_version").and_then(Value::as_str) {
        Some("unleash.test-execution-observation.v1") => {
            match serde_json::from_value::<TestExecutionObservation>(doc.clone()) {
                Ok(obs) => match obs.validate() {
                    Ok(()) => observations.push(LoadedTestObservation {
                        evidence_id: ev_id.to_owned(),
                        obs,
                        meta: ObservationMetadata {
                            observation_cursor: obs_cursor,
                            available: true,
                            snapshot_coherent: true,
                            require_observation_cursor: true,
                            ..ObservationMetadata::default()
                        },
                    }),
                    Err(reason) => projection_errors.push(format!(
                        "observation {ev_id} viole test-execution-observation : {reason:?}"
                    )),
                },
                Err(err) => projection_errors.push(format!(
                    "observation {ev_id} JSON test-execution-observation malformé : {err}"
                )),
            }
        }
        Some("unleash.raw-test-observation.v1") => match parse_raw_test_observation_doc(doc) {
            Ok((obs, mut meta, _)) => {
                meta.observation_cursor = obs_cursor;
                meta.available = true;
                meta.snapshot_coherent = true;
                meta.require_observation_cursor = true;
                observations.push(LoadedTestObservation {
                    evidence_id: ev_id.to_owned(),
                    obs,
                    meta,
                });
            }
            Err(err) => {
                projection_errors.push(format!("observation brute {ev_id} invalide : {err}"));
            }
        },
        _ => {}
    }
}

fn find_matching_expectation(
    binding: &SealedExecutionBinding,
    db_list: &[ExpectedTestExecution],
    context_doc: &Value,
    inputs: &Value,
) -> Option<ExpectedTestExecution> {
    if let Some(found) = db_list
        .iter()
        .find(|e| e.exact_ref().ok().as_ref() == Some(&binding.expectation_ref))
    {
        return Some(found.clone());
    }
    let slot = &binding.expectation_slot;
    for src in [inputs, context_doc] {
        for ptr in [
            format!("/expected_executions/{slot}"),
            format!("/expectations/{slot}"),
        ] {
            if let Some(val) = src.pointer(&ptr)
                && let Ok(exp) = serde_json::from_value::<ExpectedTestExecution>(val.clone())
                && exp.exact_ref().ok().as_ref() == Some(&binding.expectation_ref)
            {
                return Some(exp);
            }
        }
    }
    None
}

fn collect_slot_observations<'a>(
    loaded: &'a LoadedRunTruthEvidence,
    binding: &SealedExecutionBinding,
) -> (
    Vec<String>,
    Vec<(&'a TestExecutionObservation, ObservationMetadata)>,
) {
    let mut ids = Vec::new();
    let mut pairs = Vec::new();
    for item in &loaded.observations {
        if item.obs.execution_binding_id == binding.binding_id
            || item.obs.action_id == binding.action_id
        {
            ids.push(item.evidence_id.clone());
            pairs.push((&item.obs, item.meta.clone()));
        }
    }
    (ids, pairs)
}

enum SlotBindingPick<'a> {
    Single(
        &'a SealedExecutionBinding,
        Option<&'a ExpectedTestExecution>,
    ),
    Missing(String),
    Ambiguous(String),
}

fn select_unique_slot_binding<'a>(
    loaded: &'a LoadedRunTruthEvidence,
    expectation_slot: &str,
) -> SlotBindingPick<'a> {
    let Some(slot_bindings) = loaded.bindings_by_slot.get(expectation_slot) else {
        return SlotBindingPick::Missing(format!(
            "binding scellé absent pour le slot '{expectation_slot}'"
        ));
    };
    let Some((first_b, first_exp)) = slot_bindings.first() else {
        return SlotBindingPick::Missing(format!(
            "binding scellé absent pour le slot '{expectation_slot}'"
        ));
    };
    let first_digest = first_b.digest().ok();
    for (other_b, _) in slot_bindings.iter().skip(1) {
        if first_digest.is_none() || other_b.digest().ok() != first_digest {
            return SlotBindingPick::Ambiguous(format!(
                "bindings scellés multiples ambigus pour le slot '{expectation_slot}'"
            ));
        }
    }
    SlotBindingPick::Single(first_b, first_exp.as_ref())
}

fn eval_test_execution_rule(
    loaded: &LoadedRunTruthEvidence,
    root_doc: &Value,
    observation_pointer: &str,
    expectation_slot: &str,
) -> (VerdictStatus, String, Option<String>, Vec<String>) {
    if let Some(err) = loaded.projection_errors.first() {
        return (
            VerdictStatus::Fail,
            format!("EvidenceProjectionInvalid: {err}"),
            None,
            Vec::new(),
        );
    }
    let (binding, exp_opt) = match select_unique_slot_binding(loaded, expectation_slot) {
        SlotBindingPick::Single(b, e) => (b, e),
        SlotBindingPick::Missing(msg) | SlotBindingPick::Ambiguous(msg) => {
            return (VerdictStatus::Unknown, msg, None, Vec::new());
        }
    };
    let (obs_ids, matching) = collect_slot_observations(loaded, binding);
    let eval = evaluate_test_execution_matches(Some(binding), exp_opt, &matching);
    let mut status = eval.status;
    let mut detail = eval.detail;
    if let Some(pointed_val) = root_doc.pointer(observation_pointer) {
        match pointed_val {
            Value::String(pointed_id) => {
                let pointed_known = loaded.observations.iter().any(|o| {
                    (o.evidence_id == *pointed_id || o.obs.observation_id == *pointed_id)
                        && (o.obs.execution_binding_id == binding.binding_id
                            || o.obs.action_id == binding.action_id)
                });
                if !pointed_known && status == VerdictStatus::Pass {
                    status = VerdictStatus::Fail;
                    detail =
                        format!("observation pointée '{pointed_id}' non liée au binding scellé");
                }
            }
            Value::Null => {}
            _ => {
                status = VerdictStatus::Fail;
                detail = format!(
                    "référence d'observation invalide (objet/type non autorisé) au pointeur '{observation_pointer}'"
                );
            }
        }
    }
    (status, detail, Some(binding.binding_id.clone()), obs_ids)
}

fn eval_claim_truth_rule(
    loaded: &LoadedRunTruthEvidence,
    root_doc: &Value,
    claim_pointer: &str,
    expectation_slot: &str,
    predicate_ref: PredicateRef,
) -> (
    VerdictStatus,
    String,
    Option<String>,
    Option<String>,
    Vec<String>,
) {
    if let Some(err) = loaded.projection_errors.first() {
        return (
            VerdictStatus::Fail,
            format!("EvidenceProjectionInvalid: {err}"),
            None,
            None,
            Vec::new(),
        );
    }
    let (binding, exp_opt) = match select_unique_slot_binding(loaded, expectation_slot) {
        SlotBindingPick::Single(b, e) => (b, e),
        SlotBindingPick::Missing(msg) | SlotBindingPick::Ambiguous(msg) => {
            return (VerdictStatus::Unknown, msg, None, None, Vec::new());
        }
    };
    let pointed = root_doc.pointer(claim_pointer);
    let matched_item = match pointed {
        Some(Value::Object(_)) => {
            return (
                VerdictStatus::Fail,
                format!(
                    "EvidenceProjectionInvalid: claim inline refusé au pointeur '{claim_pointer}'"
                ),
                Some(binding.binding_id.clone()),
                None,
                Vec::new(),
            );
        }
        Some(Value::String(id)) => {
            if id.trim().is_empty() {
                return (
                    VerdictStatus::Fail,
                    format!("identifiant claim vide au pointeur '{claim_pointer}'"),
                    Some(binding.binding_id.clone()),
                    None,
                    Vec::new(),
                );
            }
            loaded.claims.iter().find(|c| {
                c.evidence_id == *id
                    || c.doc.get("claim_id").and_then(Value::as_str) == Some(id.as_str())
            })
        }
        None | Some(Value::Null) => None,
        Some(_) => {
            return (
                VerdictStatus::Fail,
                format!("type de référence claim invalide au pointeur '{claim_pointer}'"),
                Some(binding.binding_id.clone()),
                None,
                Vec::new(),
            );
        }
    };
    let Some(item) = matched_item else {
        return (
            VerdictStatus::Unknown,
            format!("claim absent ou introuvable au pointeur '{claim_pointer}'"),
            Some(binding.binding_id.clone()),
            None,
            Vec::new(),
        );
    };
    let Some(ref claim) = item.claim else {
        return (
            VerdictStatus::Fail,
            format!(
                "EvidenceProjectionInvalid: claim {} malformé ({})",
                item.evidence_id,
                item.parse_error.as_deref().unwrap_or("invalide")
            ),
            Some(binding.binding_id.clone()),
            Some(item.evidence_id.clone()),
            Vec::new(),
        );
    };
    let (obs_ids, matching) = collect_slot_observations(loaded, binding);
    let eval = evaluate_claim_predicate(predicate_ref, Some(binding), exp_opt, claim, &matching);
    (
        eval.status,
        eval.detail,
        Some(binding.binding_id.clone()),
        Some(item.evidence_id.clone()),
        obs_ids,
    )
}

fn eval_legacy_process_exit(loaded: &LoadedRunTruthEvidence, expected: i32) -> VerdictStatus {
    if !loaded.projection_errors.is_empty() {
        return VerdictStatus::Fail;
    }
    if loaded.observations.is_empty() {
        return VerdictStatus::Unknown;
    }
    let mut saw_unknown = false;
    for item in &loaded.observations {
        match (item.obs.result.process_state, item.obs.result.exit_code) {
            (ProcessState::Exited, Some(code)) if code == expected => {}
            (ProcessState::Exited | ProcessState::Terminated, _) => return VerdictStatus::Fail,
            (ProcessState::Unknown, _) => saw_unknown = true,
        }
    }
    if saw_unknown {
        VerdictStatus::Unknown
    } else {
        VerdictStatus::Pass
    }
}

fn eval_legacy_test_observation(
    loaded: &LoadedRunTruthEvidence,
    parser_id: &str,
    parser_version: u64,
    min_cases: u32,
    require_all_passed: bool,
) -> VerdictStatus {
    if !loaded.projection_errors.is_empty() {
        return VerdictStatus::Fail;
    }
    if loaded.observations.is_empty() {
        return VerdictStatus::Unknown;
    }
    let mut saw_unknown = false;
    let mut summary_counts = BTreeSet::new();
    for item in &loaded.observations {
        if item.obs.observed_command.parser_ref.id != parser_id
            || item.obs.observed_command.parser_ref.version != parser_version
        {
            return VerdictStatus::Fail;
        }
        match (item.obs.result.parse_state, item.obs.result.cases) {
            (ParseState::Complete, Some(c)) => {
                if item.meta.has_package_failure
                    || c.total < min_cases
                    || (require_all_passed
                        && (c.passed != c.total || c.failed != 0 || c.skipped != 0))
                {
                    return VerdictStatus::Fail;
                }
                let _ = summary_counts.insert((c.total, c.passed, c.failed, c.skipped));
            }
            _ => saw_unknown = true,
        }
    }
    if saw_unknown || summary_counts.len() > 1 {
        VerdictStatus::Unknown
    } else {
        VerdictStatus::Pass
    }
}

fn eval_legacy_claim_links(
    loaded: &LoadedRunTruthEvidence,
    root_doc: &Value,
    claim_pointer: &str,
    require_snapshot_match: bool,
) -> VerdictStatus {
    if !loaded.projection_errors.is_empty() {
        return VerdictStatus::Fail;
    }
    let claim_item = match root_doc.pointer(claim_pointer) {
        Some(Value::Object(_)) => return VerdictStatus::Fail,
        Some(Value::String(id)) => loaded.claims.iter().find(|c| {
            c.evidence_id == *id
                || c.doc.get("claim_id").and_then(Value::as_str) == Some(id.as_str())
        }),
        _ => None,
    };
    let Some(item) = claim_item else {
        return VerdictStatus::Unknown;
    };
    let Some(claim) = item.claim.as_ref() else {
        return VerdictStatus::Fail;
    };
    if require_snapshot_match {
        let Some(ref claim_snap) = item.subject_snap_sha256 else {
            return VerdictStatus::Fail;
        };
        if loaded
            .observations
            .iter()
            .any(|o| o.obs.subject.snapshot_ref.sha256.hex() != *claim_snap)
        {
            return VerdictStatus::Fail;
        }
    }
    let obs_refs: Vec<(&TestExecutionObservation, ObservationMetadata)> = loaded
        .observations
        .iter()
        .map(|o| (&o.obs, o.meta.clone()))
        .collect();
    let res = evaluate_claim_evidence_links(claim, &obs_refs, require_snapshot_match);
    if res.links_valid {
        // Liens structurels valides -> jamais de vérité auto-attestée ici.
        VerdictStatus::Pass
    } else {
        VerdictStatus::Fail
    }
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
pub(crate) fn spawn_paused_shell_pending_worker(
    preparation: WorkerLaunchPreparation,
    bootstrap: WorkerBootstrap,
) -> Result<PendingInvocationWorker, WorkerLaunchError> {
    let child = Command::new("/bin/sh")
        .arg("-c")
        .arg("read _unused; exit 0")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| WorkerLaunchError::NativeProcess)?;
    let pid = child.id().ok_or(WorkerLaunchError::NativeProcess)?;
    let identity = inspect_process_identity(pid).map_err(|_| WorkerLaunchError::NativeProcess)?;
    let ready = WorkerReply {
        wire_version: bootstrap.wire_version,
        kind: WorkerReplyKind::Ready,
        pid,
        binding: bootstrap.binding,
    };
    Ok(PendingInvocationWorker {
        child,
        identity,
        ready,
        preparation,
    })
}

#[cfg(test)]
pub(crate) fn running_worker_from_pending(
    pending: PendingInvocationWorker,
    start_cursor: EventCursor,
    store: &Arc<UnleashStore>,
    event_sink: Option<WorkerEventSink>,
) -> RunningInvocationWorker {
    let acknowledgement = WorkerReply {
        kind: WorkerReplyKind::Activated,
        ..pending.ready.clone()
    };
    RunningInvocationWorker {
        pending,
        acknowledgement,
        start_cursor,
        store: Arc::downgrade(store),
        event_sink,
        supported_execution_versions: ExecutionVersionsAvailability::default(),
    }
}

#[cfg(test)]
pub(crate) use tests::prepare_native_sequence_admission;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod w2c_contract_unit_tests {
    use serde_json::{Value, json};
    use std::{collections::BTreeMap, sync::Arc};
    use unleash_domain::{ActorId, AgentLevel, InvocationId, Revision, RunState, Sha256Digest};
    use unleash_harness::contract::{AuthorityKind, ParseState, VerdictStatus};
    use unleash_platform::effective_uid;
    use unleash_protocol::{ReasonCode, ReceiptState, canonical_sha256, canonicalize_to_vec};
    use unleash_store::{
        AggregateKind, CallerAuthority, CommandMutation, CommitCommandRequest, CommitOutcome,
        ConfiguredProviderProfile, PreparedTaskAssignment, ProviderProfileConfiguration,
        ProviderProfilePreparation, ReadEventsOutcome, StoreConfig, StoreError, UnleashStore,
        WriteCriticality,
    };
    use unleash_testkit::local_test_dir;
    use uuid::Uuid;

    use super::{
        LoadedClaimItem, LoadedRunTruthEvidence, OutputCollection, SealAuthorityContext,
        WorkerLaunchError, build_pre_dispatch_sealed_binding, eval_claim_truth_rule,
        load_run_truth_evidence, parse_raw_test_observation_doc, prepare_frame,
        prepare_pre_dispatch_expectations, record_output_contract_verdict,
        resolve_expectation_for_slot, running_worker_from_pending,
        spawn_paused_shell_pending_worker,
    };
    use crate::worker_launch::w2c_contract_unit_tests::helpers::sample_binding;
    use crate::workflow_run::{
        self,
        workflow_task::{Fixture, initial_context_fixture, zero_call_limits},
    };

    mod helpers {
        use super::*;
        use unleash_harness::contract::{
            ActivationRef, CommandSpec, ExactRef, SealedCursor, SealedExecutionBinding,
            SnapshotKind, SnapshotRef, SubjectRef, VersionedId,
        };

        pub(super) fn sample_binding() -> SealedExecutionBinding {
            let h = Sha256Digest::from_bytes(b"sample");
            SealedExecutionBinding {
                schema_version: String::from("unleash.expected-execution-binding.v1"),
                binding_id: String::from("bind-unit-1"),
                contract_ref: ExactRef {
                    id: String::from("contract.fixture"),
                    version: 1,
                    sha256: h,
                },
                rule_ids: vec![String::from("claim-truth")],
                expectation_slot: String::from("workspace-tests"),
                expectation_ref: ExactRef {
                    id: String::from("workspace-tests"),
                    version: 1,
                    sha256: h,
                },
                subject: SubjectRef {
                    subject_id: String::from("cand-1"),
                    subject_revision: 1,
                    scope_id: String::from("proj-1"),
                    scope_revision: 1,
                    snapshot_ref: SnapshotRef {
                        kind: SnapshotKind::GitTree,
                        id: String::from("snap-1"),
                        sha256: h,
                    },
                },
                activation_ref: ActivationRef {
                    id: String::from("00000000-0000-0000-0000-000000000001"),
                    revision: 1,
                },
                action_id: String::from("00000000-0000-0000-0000-000000000002"),
                sealed_cursor: SealedCursor {
                    stream_id: String::from("00000000-0000-0000-0000-000000000003"),
                    sequence: 1,
                },
            }
        }

        pub(super) fn sample_expectation(
            slot: &str,
            scope_id: &str,
            scope_revision: u64,
            auth_kind: AuthorityKind,
            auth_id: &str,
            auth_sha: Sha256Digest,
        ) -> Value {
            let h = Sha256Digest::from_bytes(b"sample");
            let spec = CommandSpec {
                tool_ref: VersionedId {
                    id: String::from("tool.cargo"),
                    version: 1,
                },
                argv_sha256: h,
                cwd_resource_id: String::from("workspace.root"),
                environment_profile_ref: ExactRef {
                    id: String::from("env.ci"),
                    version: 1,
                    sha256: h,
                },
                environment_sha256: h,
                suite_ref: ExactRef {
                    id: String::from("suite.unit"),
                    version: 1,
                    sha256: h,
                },
                parser_ref: VersionedId {
                    id: String::from("parser.junit-xml"),
                    version: 1,
                },
            };
            json!({
                "schema_version": "unleash.expected-test-execution.v1",
                "expectation_id": slot,
                "version": 1,
                "authority_ref": {
                    "kind": auth_kind,
                    "id": auth_id,
                    "version": 1,
                    "sha256": auth_sha.hex()
                },
                "subject": {
                    "subject_id": "cand-1",
                    "subject_revision": 1,
                    "scope_id": scope_id,
                    "scope_revision": scope_revision,
                    "snapshot_ref": {"kind": "git_tree", "id": "snap-1", "sha256": h.hex()}
                },
                "command": spec,
                "result_policy": {
                    "expected_exit_code": 0,
                    "min_cases": 1,
                    "require_all_passed": true
                }
            })
        }
    }

    fn sample_raw_obs(parser_id: &str, raw_output: &str) -> Value {
        let h = Sha256Digest::from_bytes(b"sample").hex();
        json!({
            "schema_version": "unleash.raw-test-observation.v1",
            "observation_id": "obs-unit-1",
            "producer_ref": {"id": "harness.runner", "version": 1},
            "action_id": "act-unit-1",
            "execution_binding_id": "bind-unit-1",
            "expectation_ref": {"id": "workspace-tests", "version": 1, "sha256": h},
            "subject": {
                "subject_id": "cand-1",
                "subject_revision": 1,
                "scope_id": "proj-1",
                "scope_revision": 1,
                "snapshot_ref": {"kind": "git_tree", "id": "snap-1", "sha256": h}
            },
            "observed_command": {
                "tool_ref": {"id": "tool.cargo", "version": 1},
                "argv_sha256": h,
                "cwd_resource_id": "workspace.root",
                "environment_profile_ref": {"id": "env.ci", "version": 1, "sha256": h},
                "environment_sha256": h,
                "suite_ref": {"id": "suite.unit", "version": 1, "sha256": h},
                "parser_ref": {"id": parser_id, "version": 1}
            },
            "process_state": "exited",
            "exit_code": 0,
            "parser_ref": {"id": parser_id, "version": 1},
            "raw_output": raw_output
        })
    }

    #[test]
    fn t_worker_launch_parses_raw_junit_go_and_rejects_xxe() {
        let junit_ok = r#"<testsuite tests="1"><testcase name="ok"/></testsuite>"#;
        let (obs, _, parsed) =
            parse_raw_test_observation_doc(&sample_raw_obs("parser.junit-xml", junit_ok)).unwrap();
        assert_eq!(obs.result.parse_state, ParseState::Complete);
        assert_eq!(parsed.counts.unwrap().passed, 1);

        let go_trunc = r#"{"Action":"run","Package":"p","Test":"T1"}"#;
        let (obs_go, _, _) =
            parse_raw_test_observation_doc(&sample_raw_obs("parser.go-test-json", go_trunc))
                .unwrap();
        assert_eq!(obs_go.result.parse_state, ParseState::Incomplete);
        assert!(obs_go.result.cases.is_none());

        let xxe = r#"<!DOCTYPE a [<!ENTITY x SYSTEM "file:///etc/passwd">]><testsuite/>"#;
        assert!(parse_raw_test_observation_doc(&sample_raw_obs("parser.junit-xml", xxe)).is_err());

        let mut mismatch = sample_raw_obs("parser.junit-xml", junit_ok);
        *mismatch
            .pointer_mut("/observed_command/parser_ref")
            .unwrap() = json!({"id": "parser.go-test-json", "version": 1});
        assert!(
            parse_raw_test_observation_doc(&mismatch).is_err(),
            "raw.parser_ref != observed_command.parser_ref doit être refusé"
        );
    }

    #[test]
    fn t_worker_launch_missing_or_unauthorized_expectation_rejected() {
        let h = Sha256Digest::from_bytes(b"contract-def");
        let prof_h = Sha256Digest::from_bytes(b"profile-def");
        let bnd_h = Sha256Digest::from_bytes(b"bundle-def");
        let ctx = SealAuthorityContext {
            contract_id: "contract.fixture",
            contract_version: 1,
            contract_digest: h,
            profile_hash: prof_h,
            bundle_hash: bnd_h,
            mission_id: "mission-1",
            mission_manifest_hash: None,
            scope_id: "proj-1",
            scope_revision: 1,
        };
        let err =
            resolve_expectation_for_slot("workspace-tests", &ctx, &json!({}), None, None, &[])
                .unwrap_err();
        assert!(matches!(
            err,
            StoreError::ContractViolation {
                reason: Some(ReasonCode::ExpectedExecutionMissing),
                ..
            }
        ));

        let wrong_scope = helpers::sample_expectation(
            "workspace-tests",
            "other-project",
            1,
            AuthorityKind::Contract,
            "contract.fixture",
            h,
        );
        let scope_err = resolve_expectation_for_slot(
            "workspace-tests",
            &ctx,
            &json!({"expected_executions": {"workspace-tests": wrong_scope}}),
            None,
            None,
            &[],
        )
        .unwrap_err();
        assert!(matches!(
            scope_err,
            StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceExecutionMismatch),
                ..
            }
        ));

        let wrong_auth = helpers::sample_expectation(
            "workspace-tests",
            "proj-1",
            1,
            AuthorityKind::Contract,
            "rogue.contract",
            h,
        );
        let auth_err = resolve_expectation_for_slot(
            "workspace-tests",
            &ctx,
            &json!({"expected_executions": {"workspace-tests": wrong_auth}}),
            None,
            None,
            &[],
        )
        .unwrap_err();
        assert!(matches!(
            auth_err,
            StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                ..
            }
        ));

        let valid_exp = helpers::sample_expectation(
            "workspace-tests",
            "proj-1",
            1,
            AuthorityKind::Contract,
            "contract.fixture",
            prof_h,
        );
        assert!(
            resolve_expectation_for_slot(
                "workspace-tests",
                &ctx,
                &json!({"expected_executions": {"workspace-tests": valid_exp}}),
                None,
                None,
                &[],
            )
            .is_ok()
        );
    }

    #[test]
    fn t_worker_launch_rejects_inline_claim_and_corrupt_projection() {
        let mut loaded = LoadedRunTruthEvidence {
            bindings_by_slot: BTreeMap::default(),
            observations: Vec::new(),
            claims: vec![LoadedClaimItem {
                evidence_id: String::from("ev-bad"),
                doc: json!({"broken": true}),
                claim: None,
                parse_error: Some(String::from("schema invalide")),
                subject_snap_sha256: None,
            }],
            context_doc: Value::Null,
            projection_errors: Vec::new(),
        };
        loaded.bindings_by_slot.insert(
            String::from("workspace-tests"),
            vec![(sample_binding(), None)],
        );
        let pred = unleash_harness::contract::PredicateRef {
            id: unleash_harness::contract::ClosedPredicateId::TestExpectationSatisfied,
            version: 1,
        };
        let inline_root =
            json!({"output": {"claim_id": {"schema_version": "unleash.contract-claim.v1"}}});
        let (st_inline, msg_inline, _, _, _) = eval_claim_truth_rule(
            &loaded,
            &inline_root,
            "/output/claim_id",
            "workspace-tests",
            pred,
        );
        assert_eq!(st_inline, VerdictStatus::Fail, "{msg_inline}");

        loaded.projection_errors.push(String::from("CAS corrompu"));
        let ref_root = json!({"output": {"claim_id": "ev-bad"}});
        let (st_corrupt, _, _, _, _) = eval_claim_truth_rule(
            &loaded,
            &ref_root,
            "/output/claim_id",
            "workspace-tests",
            pred,
        );
        assert_eq!(st_corrupt, VerdictStatus::Fail);
        let _ = load_run_truth_evidence as fn(&_, &_, &_) -> _;
    }

    mod w2c_seq_helpers {
        use super::*;
        use unleash_harness::contract::{
            ExactRef, ObservedExecutionResult, ProcessState, SealedExecutionBinding,
            TestExecutionObservation, VersionedId,
        };
        use unleash_store::WorkflowEntryRulePass;

        fn truth_contract_val(on_unknown: &str) -> Value {
            let input_rule = json!({
                "id": "input-shape",
                "validator": "json_schema",
                "phase": "input",
                "severity": "required",
                "on_unknown": "fail",
                "parameters": {"target": "input"}
            });
            let output_rule = json!({
                "id": "output-shape",
                "validator": "json_schema",
                "phase": "completion",
                "severity": "required",
                "on_unknown": "block",
                "parameters": {"target": "output"}
            });
            let tests_rule = json!({
                "id": "tests-required",
                "validator": "test_execution_matches",
                "phase": "completion",
                "severity": "required",
                "on_unknown": on_unknown,
                "parameters": {
                    "observation_pointer": "/output/observation_id",
                    "expectation_slot": "workspace-tests"
                }
            });
            let truth_rule = json!({
                "id": "claim-truth",
                "validator": "claim_predicate_matches",
                "phase": "completion",
                "severity": "required",
                "on_unknown": on_unknown,
                "parameters": {
                    "claim_pointer": "/output/claim_id",
                    "expectation_slot": "workspace-tests",
                    "predicate_ref": {
                        "id": "test.expectation_satisfied",
                        "version": 1
                    }
                }
            });
            json!({
                "contract_id": "contract.fixture",
                "version": 1,
                "rules": [input_rule, output_rule, tests_rule, truth_rule]
            })
        }

        pub(super) fn configure_truth_native_skill(
            skill: &mut Value,
            profile: &mut Value,
            on_unknown: &str,
        ) -> Sha256Digest {
            let mut native: Value = serde_json::from_str(include_str!(
                "../../../.claude/examples/native-json-sha256-skill.json"
            ))
            .unwrap();
            *native.get_mut("skill_id").unwrap() = json!("skill.fixture");
            *native.get_mut("version").unwrap() = json!(1);
            *native.get_mut("scope").unwrap() = skill.get("scope").unwrap().clone();
            *native.get_mut("output_schema").unwrap() = json!({
                "type": "object",
                "required": ["sha256"],
                "properties": {
                    "sha256": {"type": "string"},
                    "observation_id": {"type": "string"},
                    "claim_id": {"type": "string"}
                }
            });
            let contract_val = truth_contract_val(on_unknown);
            let contract_digest = canonical_sha256(&contract_val).unwrap();
            let rules_arr = contract_val.get("rules").and_then(Value::as_array).unwrap();
            let required_rules: Vec<Value> = rules_arr
                .iter()
                .map(|rule| {
                    json!({
                        "id": rule.get("id").unwrap(),
                        "sha256": canonical_sha256(rule).unwrap().hex()
                    })
                })
                .collect();
            *native.get_mut("contract").unwrap() = contract_val;
            let input_schema = native.get("input_schema").unwrap().clone();
            let output_schema = native.get("output_schema").unwrap().clone();
            *profile = json!({
                "schema_version": "unleash.contract-profile.v1",
                "profile_id": "contract.fixture",
                "version": 1,
                "canonicalization": "RFC8785",
                "input_schema_sha256": canonical_sha256(&input_schema).unwrap().hex(),
                "output_schema_sha256": canonical_sha256(&output_schema).unwrap().hex(),
                "required_rules": required_rules,
                "allowed_extension_validators": [
                    "test_execution_matches",
                    "claim_predicate_matches"
                ],
                "execution_versions": {
                    "compiler": {"id": "workflow-compiler", "version": 2},
                    "evaluator": {"id": "contract-evaluator", "version": 2},
                    "validator_catalog": {"id": "validator-catalog", "version": 2}
                }
            });
            *skill = native;
            contract_digest
        }

        pub(super) fn expected_exec_value(
            project: unleash_domain::ProjectId,
            contract_digest: Sha256Digest,
            snap_sha: Sha256Digest,
        ) -> Value {
            let h = Sha256Digest::from_bytes(b"cmd-part");
            json!({
                "schema_version": "unleash.expected-test-execution.v1",
                "expectation_id": "workspace-tests",
                "version": 1,
                "authority_ref": {
                    "kind": "contract",
                    "id": "contract.fixture",
                    "version": 1,
                    "sha256": contract_digest.hex()
                },
                "subject": {
                    "subject_id": "cand-seq-1",
                    "subject_revision": 1,
                    "scope_id": project.to_string(),
                    "scope_revision": 1,
                    "snapshot_ref": {
                        "kind": "git_tree",
                        "id": "snap-w2c-real-1",
                        "sha256": snap_sha.hex()
                    }
                },
                "command": {
                    "tool_ref": {"id": "tool.cargo-nextest", "version": 1},
                    "argv_sha256": h.hex(),
                    "cwd_resource_id": "workspace.repo-root",
                    "environment_profile_ref": {"id": "env.ci", "version": 1, "sha256": h.hex()},
                    "environment_sha256": h.hex(),
                    "suite_ref": {"id": "suite.unit", "version": 1, "sha256": h.hex()},
                    "parser_ref": {"id": "parser.junit-xml", "version": 1}
                },
                "result_policy": {
                    "expected_exit_code": 0,
                    "min_cases": 1,
                    "require_all_passed": true
                }
            })
        }

        pub(super) fn setup_truth_native_admission(
            label: &str,
            include_expectation: bool,
            on_unknown: &str,
        ) -> (
            tempfile::TempDir,
            Arc<UnleashStore>,
            unleash_store::AdmissionCommit,
            Sha256Digest,
        ) {
            let dir = local_test_dir(label).unwrap();
            let boot = unleash_platform::current_boot_identity().unwrap();
            let mut config = StoreConfig::new(dir.path());
            config.owner_uid = effective_uid();
            config.min_free_space_bytes = 64 * 1024 * 1024;
            boot.as_str().clone_into(&mut config.boot_identity);

            let fresh = UnleashStore::open(config.clone()).unwrap();
            fresh.initialize_daemon_principals().unwrap();
            let instance =
                unleash_domain::DaemonInstanceId::from_uuid(config.id_generator.new_uuid());
            let (_, previous, started) = fresh
                .enter_daemon_recovery(boot.as_str(), instance)
                .unwrap();
            crate::recovery::classify_and_finish_recovery(&fresh, previous, started.event_id)
                .unwrap();
            fresh.shutdown().unwrap();

            let snap_sha = Sha256Digest::from_bytes(b"snap-w2c-real-1");
            let expected_digest = canonical_sha256(&truth_contract_val(on_unknown)).unwrap();
            let mut contract_digest = expected_digest;

            let (fixture, create, caller) = workflow_run::prepare_with_role_and_entry_documents(
                config,
                ActorId::new("user:w2c-seq-fixture").unwrap(),
                AgentLevel::N,
                |wf, scopes, project| {
                    *scopes.pointer_mut("/scopes/implementation").unwrap() =
                        json!({"scope_id": project, "scope_revision": 1});
                    let mut task = wf.get_mut("body").unwrap().take();
                    if include_expectation {
                        let exp_val = expected_exec_value(project, expected_digest, snap_sha);
                        task.get_mut("inputs")
                            .and_then(Value::as_object_mut)
                            .unwrap()
                            .insert(
                                String::from("expected_executions"),
                                json!({"workspace-tests": exp_val}),
                            );
                    }
                    let expected_sha = canonical_sha256(task.get("inputs").unwrap()).unwrap();
                    let developer = wf.pointer("/bindings/developer").unwrap().clone();
                    *wf.get_mut("bindings").unwrap() = json!({"developer": developer});
                    *wf.get_mut("body").unwrap() = json!({
                        "id": "delivery",
                        "kind": "sequence",
                        "steps": [task]
                    });
                    *wf.pointer_mut("/body/steps/0/max_attempts").unwrap() = json!(1);
                    *wf.pointer_mut("/budget/max_step_activations").unwrap() = json!(2);
                    *wf.pointer_mut("/completion/success_when").unwrap() = json!({
                        "op": "eq",
                        "path": "/results/delivery/outputs/sha256",
                        "value": expected_sha
                    });
                },
                |role| {
                    assert!(workflow_run::without_worktree(role));
                },
                |skill, profile| {
                    contract_digest = configure_truth_native_skill(skill, profile, on_unknown);
                },
            );
            let project_out = create.project_id.unwrap();
            start_truth_workflow_run(&fixture, create, &caller);
            let assign = assign_truth_task(&fixture, &caller, project_out);
            let assigned = fixture.store.assign_published_task(assign, caller).unwrap();
            let CommitOutcome::Committed(_) = assigned else {
                panic!("assign expected");
            };
            let inv: InvocationId = assigned
                .receipt()
                .result_ref
                .as_deref()
                .unwrap()
                .strip_prefix("invocation:")
                .unwrap()
                .parse()
                .unwrap();
            let admission = admit_truth_fixture_invocation(&fixture, project_out, inv);
            (dir, Arc::new(fixture.store), admission, contract_digest)
        }

        // `invocation_eligibility::skill_and_contract_are_local` limite encore l'auto-admission
        // F003/F005 sans budget aux contrats `json_schema` purs : on engage ici l'admission
        // authentique du fixture après `AssignTask` pour exercer la pile `worker_launch` réelle.
        fn admit_truth_fixture_invocation(
            fixture: &Fixture,
            project: unleash_domain::ProjectId,
            inv: InvocationId,
        ) -> unleash_store::AdmissionCommit {
            use unleash_domain::{AttemptId, DaemonEpoch, Fence, LeaseId, ReservationId, Sequence};
            use unleash_store::{
                AdmissionCommit, AdmissionUnit, ExecutionPoolParams, LeaseState,
                ResourceLeaseRecord,
            };

            let store = &fixture.store;
            store.initialize_daemon_principals().unwrap();
            store
                .configure_execution_pool(ExecutionPoolParams::default())
                .unwrap();
            let attested = store
                .observe_invocation_admission_eligibility(inv)
                .unwrap()
                .expect("eligibility observation expected");
            let lease_uuid = Uuid::from_u128(0x5210_0001);
            let attempt_uuid = Uuid::from_u128(0x5210_0002);
            let res_uuid = Uuid::from_u128(0x5210_0003);
            let ev_uuid = Uuid::from_u128(0x5210_0004);
            let consumer_ver = store.config().consumer_version.clone();

            store
                .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
                    let (auth_str, epoch_i64, boot_id, stream_str): (String, i64, String, String) =
                        tx.query_row(
                            "SELECT authority_generation, daemon_epoch, boot_identity, stream_id
                               FROM daemon_state WHERE singleton = 1",
                            [],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                        )?;
                    let expires_at = insert_truth_admission_rows_tx(
                        tx,
                        now.as_i64(),
                        (&auth_str, epoch_i64, &boot_id),
                        (inv, lease_uuid, attempt_uuid, res_uuid),
                    )?;
                    let seq = insert_truth_admission_event_tx(
                        tx,
                        now.as_i64(),
                        &consumer_ver,
                        (&auth_str, &stream_str),
                        project,
                        (inv, lease_uuid, attempt_uuid, res_uuid, ev_uuid, attested),
                    )?;
                    Ok(AdmissionCommit {
                        unit: AdmissionUnit::Invocation(inv),
                        revision: Revision::new(2),
                        reservation_id: ReservationId::from_uuid(res_uuid),
                        attempt_id: Some(AttemptId::from_uuid(attempt_uuid)),
                        lease: ResourceLeaseRecord {
                            lease_id: LeaseId::from_uuid(lease_uuid),
                            authority_generation: auth_str.parse()?,
                            resource_kind: String::from("execution"),
                            resource_key: format!("agent_invocation:{inv}"),
                            owner_type: String::from("agent_invocation"),
                            owner_id: inv.to_string(),
                            daemon_epoch: DaemonEpoch::new(u64::try_from(epoch_i64).unwrap_or(1)),
                            fence: Fence::new(1),
                            boot_identity: boot_id,
                            expires_at_ms: unleash_domain::TimestampMs::new(expires_at),
                            state: LeaseState::Held,
                        },
                        event_cursor: unleash_protocol::EventCursor::new(
                            stream_str.parse()?,
                            Sequence::new(seq),
                        ),
                    })
                })
                .unwrap()
        }

        fn insert_truth_admission_rows_tx(
            tx: &rusqlite::Transaction<'_>,
            now_ms: i64,
            (auth_str, epoch_i64, boot_id): (&str, i64, &str),
            (inv, lease_uuid, attempt_uuid, res_uuid): (InvocationId, Uuid, Uuid, Uuid),
        ) -> Result<i64, StoreError> {
            let pool_id: String = tx.query_row(
                "SELECT pool_id FROM capacity_pools
                  WHERE pool_kind = 'execution' AND scope_key = 'global' AND unit = 'slot'",
                [],
                |r| r.get(0),
            )?;
            let resource_key = format!("agent_invocation:{inv}");
            tx.execute(
                "INSERT INTO resource_fences(authority_generation, resource_kind, resource_key, last_fence)
                 VALUES(?1, 'execution', ?2, 1)",
                rusqlite::params![auth_str, &resource_key],
            )?;
            let expires_at = now_ms.saturating_add(60_000);
            tx.execute(
                "INSERT INTO resource_leases(
                    lease_id, authority_generation, resource_kind, resource_key, owner_type,
                    owner_id, daemon_epoch, fence, boot_identity, ttl_ms, last_heartbeat_seq,
                    expires_at_ms, state
                 ) VALUES(?1, ?2, 'execution', ?3, 'agent_invocation', ?4, ?5, 1, ?6, 60000, 0, ?7, 'held')",
                rusqlite::params![
                    lease_uuid.to_string(),
                    auth_str,
                    &resource_key,
                    inv.to_string(),
                    epoch_i64,
                    boot_id,
                    expires_at,
                ],
            )?;
            tx.execute(
                "INSERT INTO invocation_attempts(
                    attempt_id, invocation_id, ordinal, authority_generation, daemon_epoch,
                    fence, state, started_at_ms
                 ) VALUES(?1, ?2, 1, ?3, ?4, 1, 'admitted', ?5)",
                rusqlite::params![
                    attempt_uuid.to_string(),
                    inv.to_string(),
                    auth_str,
                    epoch_i64,
                    now_ms,
                ],
            )?;
            let changed = tx.execute(
                "UPDATE invocations SET state = 'admitted', revision = 2
                  WHERE invocation_id = ?1 AND revision = 1 AND state = 'queued'",
                [inv.to_string()],
            )?;
            assert_eq!(changed, 1);
            tx.execute(
                "INSERT INTO capacity_reservations(
                    reservation_id, pool_id, owner_type, owner_id, admission_class, amount,
                    state, authority_generation, daemon_epoch, created_at_ms, released_at_ms
                 ) VALUES(?1, ?2, 'agent_invocation', ?3, 'work', 1, 'held', ?4, ?5, ?6, NULL)",
                rusqlite::params![
                    res_uuid.to_string(),
                    pool_id,
                    inv.to_string(),
                    auth_str,
                    epoch_i64,
                    now_ms,
                ],
            )?;
            tx.execute(
                "INSERT INTO execution_reservation_owners(
                    reservation_id, invocation_id, attempt_id, replay_worker_id, provider_probe_id
                 ) VALUES(?1, ?2, ?3, NULL, NULL)",
                rusqlite::params![
                    res_uuid.to_string(),
                    inv.to_string(),
                    attempt_uuid.to_string(),
                ],
            )?;
            Ok(expires_at)
        }

        fn insert_truth_admission_event_tx(
            tx: &rusqlite::Transaction<'_>,
            now_ms: i64,
            consumer_ver: &str,
            (auth_str, stream_str): (&str, &str),
            project: unleash_domain::ProjectId,
            (inv, lease_uuid, attempt_uuid, res_uuid, ev_uuid, attested): (
                InvocationId,
                Uuid,
                Uuid,
                Uuid,
                Uuid,
                Uuid,
            ),
        ) -> Result<u64, StoreError> {
            let payload = json!({
                "reservation_id": res_uuid,
                "attempt_id": attempt_uuid,
                "lease_id": lease_uuid,
                "fence": 1,
                "eligibility_evidence_id": attested,
            });
            tx.execute(
                "INSERT INTO events(
                    event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision,
                    event_ordinal, event_type, schema_version, project_id, actor_ref, actor_id,
                    occurred_at_ms, recorded_at_ms, payload_json, payload_state, payload_hash,
                    sensitivity, causation_kind, causation_id, correlation_id
                 ) VALUES(
                    ?1, ?2, 'invocation', ?3, 2, 0, 'InvocationAdmitted', 1, ?4,
                    'system:scheduler', 'system:scheduler', ?5, ?5, ?6, 'full', ?7,
                    'restricted', 'external', ?3, ?1
                 )",
                rusqlite::params![
                    ev_uuid.to_string(),
                    stream_str,
                    inv.to_string(),
                    project.to_string(),
                    now_ms,
                    serde_json::to_string(&payload)?,
                    canonical_sha256(&payload)?.to_string(),
                ],
            )?;
            let seq = u64::try_from(tx.last_insert_rowid())
                .map_err(|e| StoreError::InvariantViolation(e.to_string()))?;
            for dest in ["clients", "harness"] {
                tx.execute(
                    "INSERT INTO outbox(
                        event_id, destination, state, next_attempt_at_ms, authority_generation,
                        consumer_version, delivery_key
                     ) VALUES(?1, ?2, 'pending', ?3, ?4, ?5, ?6)",
                    rusqlite::params![
                        ev_uuid.to_string(),
                        dest,
                        now_ms,
                        auth_str,
                        consumer_ver,
                        format!("{ev_uuid}:{dest}"),
                    ],
                )?;
            }
            Ok(seq)
        }

        fn start_truth_workflow_run(
            fixture: &Fixture,
            create: unleash_protocol::CommandEnvelope,
            caller: &CallerAuthority,
        ) {
            fixture
                .store
                .create_prepared_workflow_run(create, caller.clone())
                .unwrap();
            let _ = fixture
                .store
                .start_prepared_workflow_run_with_contract(
                    fixture.envelope(
                        23,
                        workflow_run::RUN.as_uuid(),
                        Revision::new(1),
                        "StartRun",
                    ),
                    caller.clone(),
                    |ev| {
                        let rules = ev
                            .skill
                            .pointer("/contract/rules")
                            .and_then(Value::as_array)
                            .unwrap();
                        let input_rule = rules
                            .iter()
                            .find(|r| r.get("phase").and_then(Value::as_str) == Some("input"))
                            .unwrap();
                        Ok(vec![WorkflowEntryRulePass {
                            rule_id: String::from("input-shape"),
                            rule_sha256: canonical_sha256(input_rule)?,
                            validator: String::from("json_schema"),
                        }])
                    },
                )
                .unwrap();
        }

        fn create_truth_provider_profile(
            fixture: &Fixture,
            caller: &CallerAuthority,
        ) -> ConfiguredProviderProfile {
            let prof_id = Uuid::from_u128(0x5204);
            let mut p_env = fixture.envelope(25, prof_id, Revision::INITIAL, "SetProviderProfile");
            p_env.actor_ref = Some(caller.actor_id.to_string());
            p_env.payload = serde_json::from_value(json!({
                "provider_kind": "lmstudio",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": "http://127.0.0.1:9/v1", "model": "entry-task-fixture",
                "locality": "local_only", "server_management": "user_managed", "auth": {"kind": "none"},
                "pricing": {"kind": "none_local"}, "declared_capabilities": ["text"],
                "limits": {"max_inflight": 1, "connect_timeout_ms": 2000, "queue_timeout_ms": 1000,
                           "load_timeout_ms": 180_000, "first_token_timeout_ms": 60_000,
                           "generation_timeout_ms": 300_000}
            })).unwrap();
            let cfg = ProviderProfileConfiguration {
                schema_version: 1,
                profile_id: prof_id,
                profile_version: 1,
                project_id: p_env.project_id,
                payload: serde_json::from_value(Value::Object(p_env.payload.clone())).unwrap(),
                secret_binding: None,
                catalog_binding: None,
            };
            let bytes = canonicalize_to_vec(&cfg).unwrap();
            let hash = Sha256Digest::from_bytes(&bytes);
            fixture.retain_object(
                &bytes,
                "entry_task_fixture",
                &prof_id.to_string(),
                "configuration",
            );
            fixture
                .store
                .commit_command(CommitCommandRequest {
                    actor_id: caller.actor_id.clone(),
                    envelope: p_env,
                    target_aggregate: AggregateKind::ProviderProfile,
                    operation_id: None,
                    receipt_state: ReceiptState::Completed,
                    result_ref: None,
                    retention_days_override: None,
                    fence_assertion: None,
                    mutation: CommandMutation::SetProviderProfile {
                        caller: caller.clone(),
                        preparation: Box::new(ProviderProfilePreparation {
                            configuration: cfg,
                            content_object_hash: hash,
                        }),
                    },
                    events: vec![],
                    capacity_reservations: vec![],
                    budget_reservations: vec![],
                })
                .unwrap();
            fixture
                .store
                .resolve_provider_profile_snapshot(prof_id, 1)
                .unwrap()
                .value
                .unwrap()
        }

        fn assign_truth_task(
            fixture: &Fixture,
            caller: &CallerAuthority,
            project: unleash_domain::ProjectId,
        ) -> unleash_protocol::CommandEnvelope {
            let store = &fixture.store;
            let run = workflow_run::RUN;
            let (task, step, scope, trigger): (String, String, String, String) = store
                .read_snapshot(|conn, _| {
                    Ok(conn.query_row(
                        "SELECT t.task_id,t.step_id,t.scope_id,e.event_id
                           FROM tasks t JOIN events e ON e.aggregate_id=t.run_id
                            AND e.event_type='NodeActivated'
                            AND json_extract(e.payload_json,'$.task_id')=t.task_id
                          WHERE t.run_id=?1",
                        [run.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )?)
                })
                .unwrap();
            let agent = Uuid::from_u128(0x5202);
            let task_id = task.parse().unwrap();
            let mut create = fixture.envelope(24, agent, Revision::INITIAL, "CreateAgent");
            create.payload = serde_json::from_value(json!({
                "mission_id": fixture.mission,
                "mission_revision": 1,
                "task_id": task_id,
                "task_revision": 1,
            }))
            .unwrap();
            store
                .create_agent_from_task(create, caller.clone())
                .unwrap();
            let (assignment, session): (String, String) = store
                .read_snapshot(|conn, _| {
                    Ok(conn.query_row(
                        "SELECT a.assignment_id,s.session_id
                           FROM mission_assignments a JOIN sessions s ON s.agent_id=a.agent_id
                          WHERE a.mission_id=?1 AND a.agent_id=?2 AND a.role_version_id='role-v1'",
                        rusqlite::params![fixture.mission.to_string(), agent.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?)
                })
                .unwrap();
            let prof = create_truth_provider_profile(fixture, caller);
            let policy = fixture.publish_role_policy(caller, &prof, &zero_call_limits(), 0x5230);
            let (ctx_plan, ctx) = initial_context_fixture(store, &session, &[]);
            store
                .publish_initial_context(ctx_plan, &ctx, vec![])
                .unwrap();
            let mut assign = fixture.envelope(26, task_id, Revision::new(1), "AssignTask");
            let bundle = json!({
                "schema_version": 1, "agent_id": agent, "session_id": session, "trigger_event_id": trigger,
                "mission_id": fixture.mission, "run_id": run, "step_id": step, "task_id": task_id,
                "role_version_id": "role-v1", "workflow_version_id": workflow_run::PUBLISHED,
                "contract_version_ids": ["contract-v1"],
                "requested_model_profile_version_id": prof.profile_version_ref,
                "requested_model_profile_digest": prof.configuration_digest,
                "allowed_model_policy_hash": canonical_sha256(&policy).unwrap(),
                "limits": policy.get("limits").unwrap(),
                "role_model_policy": policy.get("role_model_policy").unwrap(),
                "effective_model_policy": policy,
                "model_selection_binding": {
                    "skill_ref": {"skill_id": "skill.fixture", "skill_version": 1,
                        "skill_scope": {"kind": "project", "owner_id": project}}
                },
                "scope_id": scope, "scope_revision": 1, "initial_context_manifest_id": ctx_plan.manifest_id,
            });
            let prep = PreparedTaskAssignment {
                daemon_epoch: ctx_plan.daemon_epoch,
                assignment_id: assignment.parse().unwrap(),
                assignment_epoch: 1,
                assignment_revision: Revision::new(1),
                trigger_event_id: trigger.parse().unwrap(),
                effective_bundle_hash: canonical_sha256(&bundle).unwrap(),
                invocation_id: InvocationId::from_u128(0x5203),
            };
            assign.payload.insert("agent_id".to_owned(), json!(agent));
            store
                .publish_effective_task_bundle(assign.clone(), caller.clone(), prep, &bundle)
                .unwrap();
            assign
        }

        fn build_truth_obs_doc(binding: &SealedExecutionBinding, passed: bool) -> Value {
            if passed {
                let raw = r#"<testsuite tests="1" failures="0"><testcase name="ok"/></testsuite>"#;
                let h = Sha256Digest::from_bytes(b"cmd-part").hex();
                return json!({
                    "schema_version": "unleash.raw-test-observation.v1",
                    "observation_id": "obs-real-1",
                    "producer_ref": {"id": "harness.runner", "version": 1},
                    "action_id": binding.action_id,
                    "execution_binding_id": binding.binding_id,
                    "expectation_ref": binding.expectation_ref,
                    "subject": binding.subject,
                    "observed_command": {
                        "tool_ref": {"id": "tool.cargo-nextest", "version": 1},
                        "argv_sha256": h,
                        "cwd_resource_id": "workspace.repo-root",
                        "environment_profile_ref": {"id": "env.ci", "version": 1, "sha256": h},
                        "environment_sha256": h,
                        "suite_ref": {"id": "suite.unit", "version": 1, "sha256": h},
                        "parser_ref": {"id": "parser.junit-xml", "version": 1}
                    },
                    "process_state": "exited",
                    "exit_code": 0,
                    "parser_ref": {"id": "parser.junit-xml", "version": 1},
                    "raw_output": raw
                });
            }
            let obs = TestExecutionObservation {
                schema_version: String::from("unleash.test-execution-observation.v1"),
                observation_id: String::from("obs-real-fail"),
                producer_ref: VersionedId {
                    id: String::from("harness.runner"),
                    version: 1,
                },
                action_id: binding.action_id.clone(),
                execution_binding_id: binding.binding_id.clone(),
                expectation_ref: binding.expectation_ref.clone(),
                subject: binding.subject.clone(),
                observed_command: unleash_harness::contract::CommandSpec {
                    tool_ref: VersionedId {
                        id: String::from("tool.cargo-nextest"),
                        version: 1,
                    },
                    argv_sha256: Sha256Digest::from_bytes(b"cmd-part"),
                    cwd_resource_id: String::from("workspace.repo-root"),
                    environment_profile_ref: ExactRef {
                        id: String::from("env.ci"),
                        version: 1,
                        sha256: Sha256Digest::from_bytes(b"cmd-part"),
                    },
                    environment_sha256: Sha256Digest::from_bytes(b"cmd-part"),
                    suite_ref: ExactRef {
                        id: String::from("suite.unit"),
                        version: 1,
                        sha256: Sha256Digest::from_bytes(b"cmd-part"),
                    },
                    parser_ref: VersionedId {
                        id: String::from("parser.junit-xml"),
                        version: 1,
                    },
                },
                result: ObservedExecutionResult {
                    process_state: ProcessState::Exited,
                    exit_code: Some(1),
                    parse_state: ParseState::Complete,
                    cases: Some(unleash_harness::contract::CaseCounts {
                        total: 1,
                        passed: 0,
                        failed: 1,
                        skipped: 0,
                    }),
                },
            };
            serde_json::to_value(obs).unwrap()
        }

        fn publish_evidence_json_cas(
            store: &UnleashStore,
            ev_id: &str,
            doc: &Value,
        ) -> Sha256Digest {
            let bytes = canonicalize_to_vec(doc).unwrap();
            let hash = Sha256Digest::from_bytes(&bytes);
            let prep = store
                .prepare_object(unleash_store::PrepareObjectRequest {
                    object_hash: hash,
                    byte_length: u64::try_from(bytes.len()).unwrap(),
                    media_type: String::from("application/json"),
                    owner_kind: String::from("evidence"),
                    owner_id: ev_id.to_owned(),
                })
                .unwrap();
            if !prep.already_live && prep.is_physical_writer {
                store.write_prepared_object_bytes(&prep, &bytes).unwrap();
            }
            store
                .publish_object_reference(unleash_store::PublishObjectReferenceRequest {
                    pin_id: prep.pin_id,
                    object_hash: hash,
                    object_generation: prep.object_generation,
                    owner_kind: String::from("evidence"),
                    owner_id: ev_id.to_owned(),
                    source_field: String::from("object_hash"),
                })
                .unwrap();
            hash
        }

        pub(super) fn seed_truth_evidence_for_run(
            store: &UnleashStore,
            binding: &SealedExecutionBinding,
            passed: bool,
            include_obs: bool,
            asserted_value: bool,
        ) -> (Option<String>, String) {
            let obs_ev = Uuid::from_u128(0x9901_0001 + u128::from(passed)).to_string();
            let claim_ev = Uuid::from_u128(0x9902_0001 + u128::from(asserted_value)).to_string();
            let obs_doc = build_truth_obs_doc(binding, passed);
            let obs_hash = if include_obs {
                publish_evidence_json_cas(store, &obs_ev, &obs_doc)
            } else {
                Sha256Digest::from_bytes(b"unused")
            };
            let obs_ids = if include_obs {
                vec![obs_doc.get("observation_id").unwrap().as_str().unwrap()]
            } else {
                vec![]
            };
            let claim_doc = json!({
                "claim_id": claim_ev,
                "author_ref": "worker:agent:w2c",
                "schema_version": "unleash.contract-claim.v1",
                "subject": binding.subject,
                "statement": "worker assertion",
                "proposition": {
                    "kind": "observable",
                    "predicate_ref": {"id": "test.expectation_satisfied", "version": 1},
                    "expectation_ref": binding.expectation_ref,
                    "execution_binding_id": binding.binding_id,
                    "asserted_value": asserted_value
                },
                "observation_ids": obs_ids
            });
            let claim_hash = publish_evidence_json_cas(store, &claim_ev, &claim_doc);
            let daemon = store.daemon_state().unwrap();
            let obs_ev_c = obs_ev.clone();
            let claim_ev_c = claim_ev.clone();
            let snap_id = binding.subject.snapshot_ref.id.clone();
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let (run_str, proj_str, cause_id, corr_id): (String, String, String, String) =
                        tx.query_row(
                            "SELECT wr.run_id, m.project_id, e.event_id, e.correlation_id
                               FROM workflow_runs wr
                               JOIN missions m ON m.mission_id = wr.mission_id
                               JOIN events e ON e.stream_id = ?2
                              WHERE wr.run_id = ?1
                              ORDER BY e.sequence DESC LIMIT 1",
                            rusqlite::params![
                                workflow_run::RUN.to_string(),
                                daemon.stream_id.to_string()
                            ],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                        )?;
                    if include_obs {
                        tx.execute(
                            "INSERT INTO evidence(evidence_id, kind, action_id, run_id, snapshot_ref, object_hash, producer_id, observed_at_ms, schema_version, supersedes_id, availability)
                             VALUES(?1, 'observation', NULL, ?2, ?3, ?4, 'system:harness', ?5, 1, NULL, 'available')",
                            rusqlite::params![obs_ev_c, run_str, snap_id, obs_hash.as_prefixed_str(), now.as_i64()],
                        )?;
                        let ev_uuid = Uuid::from_u128(0x9911_0001 + u128::from(passed)).to_string();
                        tx.execute(
                            "INSERT INTO events(event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
                                event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms, recorded_at_ms,
                                payload_json, payload_state, payload_hash, sensitivity, causation_kind, causation_id, correlation_id)
                             VALUES(?1, ?2, 'evidence', ?3, 1, 0, 'ObservationRecorded', 1, ?4, 'system:harness', 'system:harness',
                                ?5, ?5, '{}', 'full', ?6, 'project', 'event', ?7, ?8)",
                            rusqlite::params![
                                ev_uuid,
                                daemon.stream_id.to_string(),
                                obs_ev_c,
                                proj_str,
                                now.as_i64(),
                                Sha256Digest::from_bytes(b"{}").as_prefixed_str(),
                                cause_id,
                                corr_id,
                            ],
                        )?;
                    }
                    tx.execute(
                        "INSERT INTO evidence(evidence_id, kind, action_id, run_id, snapshot_ref, object_hash, producer_id, observed_at_ms, schema_version, supersedes_id, availability)
                         VALUES(?1, 'claim', NULL, ?2, ?3, ?4, 'worker:agent:w2c', ?5, 1, NULL, 'available')",
                        rusqlite::params![claim_ev_c, run_str, snap_id, claim_hash.as_prefixed_str(), now.as_i64()],
                    )?;
                    Ok(())
                })
                .unwrap();
            (if include_obs { Some(obs_ev) } else { None }, claim_ev)
        }

        fn verify_pre_dispatch_seal_events(
            store: &UnleashStore,
            start: unleash_protocol::EventCursor,
        ) -> SealedExecutionBinding {
            let ReadEventsOutcome::Events { events, .. } = store
                .read_events(start.stream_id, start.sequence, 16, None)
                .unwrap()
            else {
                panic!("events attendus");
            };
            let seal_ev = events
                .iter()
                .find(|ev| ev.event_type == "ExecutionBindingSealed")
                .expect("ExecutionBindingSealed atomique attendu");
            let binding: SealedExecutionBinding =
                serde_json::from_value(seal_ev.payload.get("binding").unwrap().clone()).unwrap();
            assert_eq!(binding.sealed_cursor.sequence, seal_ev.sequence.as_u64());
            assert_eq!(
                binding.sealed_cursor.stream_id,
                seal_ev.stream_id.to_string()
            );
            let action_uuid = Uuid::parse_str(&binding.action_id).expect("action_id UUID valide");
            let in_actions: bool = store
                .read_snapshot(|conn, _| {
                    Ok(conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM actions WHERE action_id = ?1)",
                        [action_uuid.to_string()],
                        |r| r.get(0),
                    )?)
                })
                .unwrap();
            assert!(!in_actions);
            binding
        }

        fn verify_final_truth_events(
            store: &UnleashStore,
            start: unleash_protocol::EventCursor,
            proj_id: unleash_domain::ProjectId,
            expected_run_state: RunState,
        ) {
            let snap = store
                .get_run_snapshot(workflow_run::RUN, proj_id, None)
                .unwrap();
            assert_eq!(snap.value.state, expected_run_state.to_string());
            let ReadEventsOutcome::Events {
                events: all_evs, ..
            } = store
                .read_events(start.stream_id, start.sequence, 32, None)
                .unwrap()
            else {
                panic!("events finaux attendus");
            };
            assert!(all_evs.iter().any(|e| e.event_type == "ContractEvaluated"));
            let judg_ev = all_evs
                .iter()
                .find(|e| e.event_type == "ContractualJudgmentRecorded")
                .expect("ContractualJudgmentRecorded attendu");
            let j_id = judg_ev.aggregate_id.to_string();
            let stored_snap: Option<String> = store
                .read_snapshot(|conn, _| {
                    Ok(conn.query_row(
                        "SELECT snapshot_ref FROM evidence WHERE evidence_id = ?1",
                        [&j_id],
                        |r| r.get(0),
                    )?)
                })
                .unwrap();
            assert!(
                stored_snap
                    .as_deref()
                    .is_none_or(|s| !s.starts_with("hash:")),
                "evidence.snapshot_ref ne doit jamais contenir un pseudo hash:..."
            );
            if expected_run_state == RunState::Succeeded {
                assert_eq!(stored_snap.as_deref(), Some("snap-w2c-real-1"));
            }
        }

        pub(super) fn run_one_truth_sequence_case(
            rt: &tokio::runtime::Runtime,
            idx: u8,
            passed: bool,
            include_obs: bool,
            asserted_val: bool,
            expected_run_state: RunState,
        ) {
            let label = format!("w2c-real-truth-{idx}");
            let (_dir, store, adm, _) = setup_truth_native_admission(&label, true, "block");
            let (prep, hdr, _) = prepare_frame(&store, adm).unwrap();
            let pending = {
                let _guard = rt.enter();
                spawn_paused_shell_pending_worker(prep, hdr).unwrap()
            };
            let preparation = pending.preparation().clone();
            let wire_ver = pending.ready().wire_version;
            let obs_id = pending.process_observation();
            let proj_id: unleash_domain::ProjectId = store
                .read_snapshot(|conn, _| {
                    let s: String = conn.query_row(
                        "SELECT m.project_id FROM workflow_runs wr JOIN missions m ON m.mission_id = wr.mission_id WHERE wr.run_id = ?1",
                        [workflow_run::RUN.to_string()],
                        |r| r.get(0),
                    )?;
                    Ok(s.parse::<unleash_domain::ProjectId>()?)
                })
                .unwrap();

            let seals = prepare_pre_dispatch_expectations(&store, &preparation).unwrap();
            assert_eq!(seals.len(), 1);
            let start = store
                .commit_invocation_worker_running_and_seal(
                    preparation.clone(),
                    obs_id.clone(),
                    seals,
                    build_pre_dispatch_sealed_binding,
                )
                .unwrap();
            let binding = verify_pre_dispatch_seal_events(&store, start);

            let (obs_opt, claim_ev_id) =
                seed_truth_evidence_for_run(&store, &binding, passed, include_obs, asserted_val);
            let expected_sha =
                canonical_sha256(preparation.workflow_task().unwrap().inputs()).unwrap();
            let mut out_obj = json!({
                "sha256": expected_sha,
                "claim_id": claim_ev_id,
            });
            if let Some(oid) = obs_opt {
                out_obj
                    .as_object_mut()
                    .unwrap()
                    .insert(String::from("observation_id"), json!(oid));
            }
            let out_bytes = canonicalize_to_vec(&out_obj).unwrap();
            let out_digest = store
                .record_invocation_output_candidate(
                    preparation.clone(),
                    start,
                    obs_id.clone(),
                    &out_bytes,
                )
                .unwrap();
            let completion = rt
                .block_on(record_output_contract_verdict(
                    &store,
                    &preparation,
                    (start, obs_id),
                    wire_ver,
                    out_digest,
                    None,
                ))
                .unwrap()
                .expect("verdict de séquence attendu");

            let worker = running_worker_from_pending(pending, start, &store, None);
            rt.block_on(worker.close_with_outcome(OutputCollection::CompletedSequence(completion)))
                .unwrap();
            verify_final_truth_events(&store, start, proj_id, expected_run_state);
            Arc::into_inner(store).unwrap().shutdown().unwrap();
        }
    }

    #[test]
    fn t_w2c_real_worker_pre_dispatch_seal_and_completion_truth() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let (_dir_m, store_missing, adm_missing, _) =
            w2c_seq_helpers::setup_truth_native_admission("w2c-real-missing", false, "block");
        let (prep_m, hdr_m, _) = prepare_frame(&store_missing, adm_missing).unwrap();
        let pending_m = {
            let _guard = rt.enter();
            spawn_paused_shell_pending_worker(prep_m, hdr_m).unwrap()
        };
        let inv_m = pending_m.preparation().invocation_id;
        let act_err = rt
            .block_on(pending_m.activate(Arc::clone(&store_missing)))
            .err()
            .expect("activate sans expectation doit refuser");
        assert!(matches!(
            act_err,
            WorkerLaunchError::OutputContractEvidence(StoreError::ContractViolation {
                reason: Some(ReasonCode::ExpectedExecutionMissing),
                ..
            })
        ));
        let state_after: String = store_missing
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT state FROM invocations WHERE invocation_id = ?1",
                    [inv_m.to_string()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(state_after, "admitted");
        Arc::into_inner(store_missing).unwrap().shutdown().unwrap();

        for (idx, passed, include_obs, asserted_val, expected_run_state) in [
            (0_u8, true, true, true, RunState::Succeeded),
            (1_u8, false, true, true, RunState::Failed),
            (2_u8, true, false, true, RunState::Blocked),
        ] {
            w2c_seq_helpers::run_one_truth_sequence_case(
                &rt,
                idx,
                passed,
                include_obs,
                asserted_val,
                expected_run_state,
            );
        }
    }
}
