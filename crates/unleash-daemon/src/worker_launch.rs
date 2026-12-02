//! Preparation of an admitted worker, held on its private channel.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use unleash_agent_worker::{
    WorkerActivationReply, WorkerBinding, WorkerBootstrap, WorkerEntrySkill, WorkerOutputFrame,
    WorkerPermit, WorkerReply, WorkerReplyKind, WorkerSkillDigests, WorkerSkillEntryKey,
    WorkerSkillPermit, WorkerSkillVersionKey, WorkerTask, WorkerTaskPermit, WorkerWireVersion,
};
use unleash_domain::{
    AuthorityGeneration, ProjectId, Revision, RunId, Sequence, Sha256Digest, StreamId, TimestampMs,
};
use unleash_harness::contract::{
    ActivationRef, CommandSpec, CompletionDecision, ContractClaim, ExactRef, ExpectedTestExecution,
    ObservationMetadata, ObservedExecutionResult, OnUnknown, ParseState, ParsedTestReport,
    PredicateRef, ProcessState, RuleParameters, RulePhase, RuleResult, RuleSeverity, SchemaCheck,
    SchemaRuleError, SchemaVerdict, SealedCursor, SealedExecutionBinding, SubjectRef,
    TestExecutionObservation, ValidatedContractRule, ValidatorCatalogVersion, VerdictStatus,
    VersionedId, evaluate_claim_evidence_links, evaluate_claim_predicate, evaluate_completion,
    evaluate_schema_rule, evaluate_test_execution_matches, parse_claim_value, parse_test_report,
    validate_contract_definition_value,
};
use unleash_platform::{
    OsProcessIdentity, ProcessVerification, effective_uid, inspect_process_identity,
    verify_process_identity,
};
use unleash_protocol::{
    EventCursor, MAX_FRAME_BYTES, ReasonCode, canonical_sha256, canonicalize_to_vec,
    parse_json_value_strict, write_frame,
};
use unleash_store::{
    AdmissionCommit, PrepareObjectRequest, PreparedObjectHandle, StoreError, UnleashStore,
    WorkerLaunchPreparation, WorkerProcessObservation, WorkflowOutputContractVerdict,
    WorkflowOutputVerdict, WorkflowValidationRegistryEntry, WorkflowValidationRegistryScope,
    WriteCriticality,
};
use uuid::Uuid;

use crate::workflow_validation_catalogue::{local_contract_rules, matches_local_contract_profile};

mod sequence;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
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
            let prepared_bindings = prepare_pre_dispatch_expectations(&start_store, &preparation)
                .map_err(WorkerLaunchError::OutputContractEvidence)?;
            let cursor = start_store
                .commit_invocation_worker_running(preparation.clone(), start_observation)?;
            if !prepared_bindings.is_empty() {
                seal_pre_dispatch_bindings(&start_store, &preparation, cursor, &prepared_bindings)
                    .map_err(WorkerLaunchError::OutputContractEvidence)?;
            }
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
        let completed = record_output_contract_verdict(
            &store,
            &self.pending.preparation,
            (self.start_cursor, identity),
            self.acknowledgement.wire_version,
            digest,
            self.event_sink.as_ref(),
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
        let Self {
            mut pending,
            start_cursor,
            store,
            event_sink,
            ..
        } = self;
        let identity = pending.process_observation();
        let store = store
            .upgrade()
            .ok_or(WorkerLaunchError::ContinuationNotRecorded { start_cursor })?;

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
                .await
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
                .await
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
) -> Result<(), WorkerLaunchError> {
    let preparation = pending.preparation;
    drop(pending.child.stdin.take());
    drop(pending.child.stdout.take());
    match tokio::time::timeout(CHANNEL_CLOSE_EXIT_GRACE, pending.child.wait()).await {
        Ok(Ok(_status)) => {
            drop(pending.child);
            record_worker_channel_reconciling(
                store,
                preparation,
                start_cursor,
                identity,
                true,
                event_sink,
            )
            .await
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
                event_sink,
            )
            .await;
            let _ = pending.child.start_kill();
            let reaped = tokio::time::timeout(STARTUP_TIMEOUT, pending.child.wait()).await;
            drop(pending.child);
            recorded?;
            if matches!(reaped, Ok(Ok(_))) {
                Ok(())
            } else {
                Err(WorkerLaunchError::ProcessExitUnconfirmed)
            }
        }
    }
}

async fn record_worker_channel_reconciling(
    store: &Arc<UnleashStore>,
    preparation: WorkerLaunchPreparation,
    start_cursor: EventCursor,
    identity: WorkerProcessObservation,
    process_exit_observed: bool,
    event_sink: Option<&WorkerEventSink>,
) -> Result<(), WorkerLaunchError> {
    let reconcile_store = Arc::clone(store);
    let written = tokio::task::spawn_blocking(move || {
        let result = reconcile_store.record_invocation_worker_channel_closed(
            preparation,
            start_cursor,
            identity,
            process_exit_observed,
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
    record_worker_channel_reconciling(
        store,
        preparation,
        start_cursor,
        identity,
        process_exit_observed,
        event_sink,
    )
    .await?;
    if exit?.success() {
        Ok(())
    } else {
        Err(WorkerLaunchError::NativeProcess)
    }
}

async fn record_output_contract_verdict(
    store: &Arc<UnleashStore>,
    preparation: &WorkerLaunchPreparation,
    (start, identity): (EventCursor, WorkerProcessObservation),
    wire_version: WorkerWireVersion,
    digest: Sha256Digest,
    event_sink: Option<&WorkerEventSink>,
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
    let truth_slot: Arc<Mutex<Option<WorkerOutputTruthReport>>> = Arc::new(Mutex::new(None));
    let truth_capture = Arc::clone(&truth_slot);
    let (verdict, judgment_cursor) = tokio::task::spawn_blocking(move || {
        let prep_for_closure = preparation.clone();
        let identity_for_eval = identity.clone();
        let verdict = verdict_store.record_invocation_output_contract_verdict(
            &preparation,
            (start, identity),
            digest,
            |candidate, skill, pin, profile| {
                let evaluated = evaluate_worker_output_with_store(
                    Some(&eval_store),
                    &prep_for_closure,
                    candidate,
                    skill,
                    pin,
                    profile,
                )?;
                match evaluated.shape {
                    Ok(v) => tracing::info!(%attempt_id, ?v, "Worker output shape evaluated"),
                    Err(ref error) => {
                        tracing::warn!(%attempt_id, %error, "Worker output shape unavailable");
                    }
                }
                if let Some(report) = evaluated.truth_report
                    && let Ok(mut guard) = truth_capture.lock()
                {
                    *guard = Some(report);
                }
                Ok(evaluated.completion)
            },
        )?;
        let report_opt = truth_slot.lock().ok().and_then(|mut g| g.take());
        let Some(report) = report_opt else {
            return Ok::<_, StoreError>((verdict, None));
        };
        if !report.has_truth_rules {
            return Ok((verdict, None));
        }
        let effective_verdict = match verdict {
            Some(c) => Some(c),
            None => Some(persist_non_schema_contract_evaluated(
                &verdict_store,
                &preparation,
                (start, &identity_for_eval),
                digest,
                &report,
            )?),
        };
        let judgment_cursor = persist_worker_truth_judgment(
            &verdict_store,
            &preparation,
            &report,
            effective_verdict,
        )?;
        Ok((effective_verdict, judgment_cursor))
    })
    .await
    .map_err(|_| WorkerLaunchError::OutputPersistence)?
    .map_err(WorkerLaunchError::OutputContractEvidence)?;
    if let Some(sink) = event_sink {
        if let Some(cursor) = verdict {
            sink.publish_cursor(store, cursor, 1).await;
        }
        if let Some(j_cursor) = judgment_cursor {
            sink.publish_cursor(store, j_cursor, 1).await;
        }
    }
    if sequence {
        Ok(verdict.map(|cursor| (cursor, digest)))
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
    evaluate_worker_output_with_store(Some(store), preparation, &candidate, &skill, &pin, &profile)
        .map_err(WorkerLaunchError::OutputContractEvidence)?
        .shape
        .map_err(WorkerLaunchError::OutputSchema)
}

#[derive(Clone, Debug)]
struct WorkerOutputTruthReport {
    has_truth_rules: bool,
    overall_status: VerdictStatus,
    completion_decision: CompletionDecision,
    verdict: WorkflowOutputVerdict,
    rule_results: Vec<Value>,
    sealed_binding_ids: Vec<String>,
    claim_ids: Vec<String>,
    observation_ids: Vec<String>,
    project_id: Option<ProjectId>,
    contract_ref: Value,
}

struct WorkerOutputEvaluation {
    shape: Result<SchemaVerdict, SchemaRuleError>,
    completion: Option<WorkflowOutputContractVerdict>,
    truth_report: Option<WorkerOutputTruthReport>,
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
    evaluate_worker_output_with_store(None, preparation, candidate, skill, pin, profile)
}

fn evaluate_worker_output_with_store(
    store: Option<&UnleashStore>,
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
    let validated = validate_contract_definition_value(contract_val, ValidatorCatalogVersion::V2)
        .map_err(|_| output_contract_unavailable())?;
    let has_non_schema_completion = validated.rules.iter().any(|r| {
        r.phase == RulePhase::Completion
            && !matches!(
                r.parameters,
                RuleParameters::JsonSchema {
                    target: unleash_harness::contract::SchemaTarget::Output
                }
            )
    });

    if !has_non_schema_completion {
        let completion = evaluate_output_completion_rules(rules, schema_status)?;
        return Ok(WorkerOutputEvaluation {
            shape,
            completion,
            truth_report: None,
        });
    }

    let store = store.ok_or_else(output_contract_unavailable)?;
    let truth = evaluate_truth_completion_rules(
        store,
        preparation,
        task,
        pin,
        &validated.rules,
        (&instance, input_schema, schema_status),
    )?;
    let qualified_schema_rules = pinned_schema_output_rules(rules)?;
    let completion = if qualified_schema_rules.is_empty() {
        None
    } else {
        Some(WorkflowOutputContractVerdict {
            verdict: truth.verdict,
            rules: qualified_schema_rules,
        })
    };
    Ok(WorkerOutputEvaluation {
        shape,
        completion,
        truth_report: Some(truth),
    })
}

fn pinned_schema_output_rules(rules: &[Value]) -> Result<Vec<(String, Sha256Digest)>, StoreError> {
    rules
        .iter()
        .filter(|rule| {
            rule.get("phase").and_then(Value::as_str) == Some("completion")
                && rule.pointer("/parameters/target").and_then(Value::as_str) == Some("output")
        })
        .map(|rule| {
            let id = rule
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(output_contract_unavailable)?;
            Ok((id.to_owned(), canonical_sha256(rule)?))
        })
        .collect()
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
    let verdict = map_completion_to_workflow_verdict(evaluated.status(), evaluated.completion());
    Ok(Some(WorkflowOutputContractVerdict {
        verdict,
        rules: qualified_rules,
    }))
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

/// Prépare un objet CAS et écrit son contenu de manière idempotente sous pin.
pub(crate) fn stage_cas_bytes(
    store: &UnleashStore,
    bytes: &[u8],
    media_type: &str,
    owner_kind: &str,
    owner_id: &str,
) -> Result<PreparedObjectHandle, StoreError> {
    let digest = Sha256Digest::from_bytes(bytes);
    let byte_length = u64::try_from(bytes.len()).map_err(|_| StoreError::InvalidArgument {
        reason: None,
        message: String::from("taille d'objet CAS hors bornes"),
    })?;
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash: digest,
        byte_length,
        media_type: media_type.to_owned(),
        owner_kind: owner_kind.to_owned(),
        owner_id: owner_id.to_owned(),
    })?;
    if !handle.already_live
        && handle.is_physical_writer
        && let Err(err) = store.write_prepared_object_bytes(&handle, bytes)
    {
        let _ = store.release_pin(&handle.pin_id);
        return Err(err);
    }
    Ok(handle)
}

/// Publie un objet CAS préparé et enregistre sa référence durable dans la transaction writer.
#[expect(
    clippy::too_many_arguments,
    reason = "Publication CAS atomique dans la même transaction writer que la mutation"
)]
pub(crate) fn tx_publish_cas_bytes(
    tx: &Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    now: TimestampMs,
    authority: AuthorityGeneration,
    handle: &PreparedObjectHandle,
    owner_kind: &str,
    owner_id: &str,
    source_field: &str,
) -> Result<Sha256Digest, StoreError> {
    let hash_str = handle.object_hash.as_prefixed_str();
    let pin_valid: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM object_pins
             WHERE pin_id = ?1 AND authority_generation = ?2
               AND object_hash = ?3 AND object_generation = ?4
               AND state IN ('held', 'reconciling')
         )",
        params![
            handle.pin_id,
            authority.to_string(),
            hash_str,
            handle.object_generation
        ],
        |r| r.get(0),
    )?;
    if !pin_valid {
        return Err(StoreError::InvariantViolation(String::from(
            "pin de préparation absent de la lignée active",
        )));
    }
    promote_cas_object_live_tx(tx, handle, &hash_str)?;
    tx.execute(
        "INSERT INTO object_references(
            reference_id, object_hash, owner_kind, owner_id, source_field, state, tombstone_reason
         ) VALUES(?1, ?2, ?3, ?4, ?5, 'live', NULL)
         ON CONFLICT(owner_kind, owner_id, source_field, object_hash) DO UPDATE SET
            state = 'live',
            tombstone_reason = NULL",
        params![
            id_gen.new_uuid().to_string(),
            hash_str,
            owner_kind,
            owner_id,
            source_field
        ],
    )?;
    tx.execute(
        "UPDATE object_pins SET state = 'released', released_at_ms = ?1
          WHERE pin_id = ?2 AND object_hash = ?3 AND object_generation = ?4
            AND state IN ('held', 'reconciling')",
        params![
            now.as_i64(),
            handle.pin_id,
            hash_str,
            handle.object_generation
        ],
    )?;
    Ok(handle.object_hash)
}

fn promote_cas_object_live_tx(
    tx: &Transaction<'_>,
    handle: &PreparedObjectHandle,
    hash_str: &str,
) -> Result<(), StoreError> {
    let rec: Option<(i64, String)> = tx
        .query_row(
            "SELECT object_generation, state FROM object_records WHERE object_hash = ?1",
            [hash_str],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((cur_gen, state_str)) = rec else {
        return Err(StoreError::NotFound(String::from("objet CAS introuvable")));
    };
    match state_str.as_str() {
        "prepared" => {
            if cur_gen != handle.object_generation {
                return Err(StoreError::InvariantViolation(String::from(
                    "génération d'objet CAS divergente",
                )));
            }
            tx.execute(
                "UPDATE object_records SET state = 'live'
                  WHERE object_hash = ?1 AND object_generation = ?2 AND state = 'prepared'",
                params![hash_str, handle.object_generation],
            )?;
        }
        "live" if cur_gen != handle.object_generation => {
            return Err(StoreError::InvariantViolation(String::from(
                "génération d'objet CAS divergente",
            )));
        }
        "live" => {}
        "deleting" => {
            return Err(StoreError::ObjectDeleting {
                object_hash: handle.object_hash,
            });
        }
        "quarantined" => {
            return Err(StoreError::StorageCorrupt(String::from(
                "objet CAS en quarantaine",
            )));
        }
        other => {
            return Err(StoreError::InvariantViolation(format!(
                "état CAS non publiable : {other}"
            )));
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct PreparedExpectedExecution {
    slot: String,
    expectation: ExpectedTestExecution,
    rule_ids: Vec<String>,
    contract_ref: ExactRef,
}

fn prepare_pre_dispatch_expectations(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
) -> Result<Vec<PreparedExpectedExecution>, StoreError> {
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
    let Ok(validated) =
        validate_contract_definition_value(contract_val, ValidatorCatalogVersion::V2)
    else {
        return Ok(Vec::new());
    };
    if validated.required_expectation_slots.is_empty() {
        return Ok(Vec::new());
    }

    let profile_hash = verify_pinned_contract_profile(store, task, &skill_val, &validated)?;
    let _ = profile_hash;
    let context_val = read_optional_json_object(store, Some(preparation.context_manifest_digest));
    let bundle_val = load_effective_bundle_json(store, preparation.invocation_id)?;
    let db_expectations = load_run_expected_executions(store, task.run_id())?;

    let mut prepared = Vec::with_capacity(validated.required_expectation_slots.len());
    for slot in &validated.required_expectation_slots {
        let expectation = resolve_expectation_for_slot(
            slot,
            task.inputs(),
            context_val.as_ref(),
            bundle_val.as_ref(),
            &db_expectations,
        )?;
        let rule_ids = validated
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
        prepared.push(PreparedExpectedExecution {
            slot: slot.clone(),
            expectation,
            rule_ids,
            contract_ref: ExactRef {
                id: validated.contract_id.clone(),
                version: validated.version,
                sha256: validated.digest,
            },
        });
    }
    Ok(prepared)
}

fn verify_pinned_contract_profile(
    store: &UnleashStore,
    task: &unleash_store::WorkerWorkflowTask,
    skill_val: &Value,
    validated: &unleash_harness::contract::ValidatedContractDefinition,
) -> Result<Sha256Digest, StoreError> {
    let hash_opt: Option<(String, String)> = store.read_snapshot(|conn, _| {
        Ok(conn
            .query_row(
                "SELECT content_hash, publication_state FROM registry_versions
                  WHERE registry_version_id = ?1
                    AND entry_kind IN ('contract', 'contract_profile')",
                [task.contract_version_id()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    })?;
    let Some((hash_str, pub_state)) = hash_opt else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("profil de contrat introuvable avant dispatch"),
        });
    };
    if pub_state == "revoked" {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::DefinitionRevoked,
            message: String::from("profil de contrat révoqué avant dispatch"),
        });
    }
    let profile_hash: Sha256Digest = hash_str.parse()?;
    let profile_bytes = store.read_verified_object_bytes(profile_hash)?;
    let profile_val = parse_worker_output_document(&profile_bytes)?;
    let rules = local_contract_rules(skill_val, &validated.contract_id, validated.version)
        .ok_or_else(|| StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("règles contractuelles locales invalides"),
        })?;
    if !matches_local_contract_profile(
        &profile_val,
        &validated.contract_id,
        validated.version,
        skill_val,
        rules,
    )? {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("contrat de skill incompatible avec le profil épinglé"),
        });
    }
    Ok(profile_hash)
}

fn read_optional_json_object(store: &UnleashStore, digest: Option<Sha256Digest>) -> Option<Value> {
    let d = digest?;
    let bytes = store.read_verified_object_bytes(d).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    parse_json_value_strict(text).ok()
}

fn load_effective_bundle_json(
    store: &UnleashStore,
    invocation_id: unleash_domain::InvocationId,
) -> Result<Option<Value>, StoreError> {
    let hash_raw: Option<String> = store.read_snapshot(|conn, _| {
        Ok(conn
            .query_row(
                "SELECT b.content_object_hash
                   FROM invocations i
                   JOIN effective_bundles b ON b.bundle_hash = i.effective_bundle_hash
                  WHERE i.invocation_id = ?1",
                [invocation_id.to_string()],
                |r| r.get(0),
            )
            .optional()?)
    })?;
    let Some(raw) = hash_raw else {
        return Ok(None);
    };
    let digest: Sha256Digest = raw.parse()?;
    Ok(read_optional_json_object(store, Some(digest)))
}

fn load_run_expected_executions(
    store: &UnleashStore,
    run_id: RunId,
) -> Result<Vec<ExpectedTestExecution>, StoreError> {
    let hashes: Vec<String> = store.read_snapshot(|conn, _| {
        let mut stmt = conn.prepare(
            "SELECT e.object_hash
               FROM evidence e
               LEFT JOIN principals p ON p.principal_id = e.producer_id
               LEFT JOIN object_records o ON o.object_hash = e.object_hash
              WHERE e.kind = 'observation'
                AND e.run_id = ?1
                AND e.availability = 'available'
                AND o.state = 'live'
                AND COALESCE(p.principal_kind, CASE WHEN e.producer_id = 'system:harness' THEN 'system' ELSE '' END) IN ('service', 'system')
                AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
              ORDER BY e.observed_at_ms ASC",
        )?;
        let rows = stmt
            .query_map([run_id.to_string()], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;
    let mut out = Vec::new();
    for h in hashes {
        if let Ok(d) = h.parse::<Sha256Digest>()
            && let Some(val) = read_optional_json_object(store, Some(d))
            && val.get("schema_version").and_then(Value::as_str)
                == Some("unleash.expected-test-execution.v1")
            && let Ok(exp) = serde_json::from_value::<ExpectedTestExecution>(val)
            && exp.validate().is_ok()
        {
            out.push(exp);
        }
    }
    Ok(out)
}

fn resolve_expectation_for_slot(
    slot: &str,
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
    for source in [Some(inputs), context, bundle].into_iter().flatten() {
        for ptr in [&pointer_a, &pointer_b] {
            if let Some(val) = source.pointer(ptr) {
                let exp: ExpectedTestExecution =
                    serde_json::from_value(val.clone()).map_err(|_| missing_err())?;
                exp.validate().map_err(|_| missing_err())?;
                if exp.expectation_id != slot {
                    return Err(missing_err());
                }
                return Ok(exp);
            }
        }
    }
    db_expectations
        .iter()
        .find(|exp| exp.expectation_id == slot)
        .cloned()
        .ok_or_else(missing_err)
}

struct StagedSealEntry {
    slot: String,
    bind_ev_id: Uuid,
    expectation: ExpectedTestExecution,
    binding: SealedExecutionBinding,
    exp_handle: PreparedObjectHandle,
    bind_handle: PreparedObjectHandle,
}

fn stage_sealed_bindings(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
    start_cursor: EventCursor,
    items: &[PreparedExpectedExecution],
) -> Result<Vec<StagedSealEntry>, StoreError> {
    let attempt_str = preparation.attempt_id.to_string();
    let activation = ActivationRef {
        id: preparation.invocation_id.to_string(),
        revision: preparation.prepared_revision.as_u64().saturating_add(1),
    };
    let sealed_cursor = SealedCursor {
        stream_id: start_cursor.stream_id.to_string(),
        sequence: start_cursor.sequence.as_u64(),
    };
    let id_gen = Arc::clone(&store.config().id_generator);
    let mut staged: Vec<StagedSealEntry> = Vec::with_capacity(items.len());
    for item in items {
        let binding_id = format!("bind-{attempt_str}-{}", item.slot);
        let action_id = format!("attempt:{attempt_str}:{}", item.slot);
        let binding = SealedExecutionBinding::seal(
            binding_id,
            item.contract_ref.clone(),
            item.rule_ids.clone(),
            item.slot.clone(),
            &item.expectation,
            activation.clone(),
            action_id,
            sealed_cursor.clone(),
        )
        .map_err(|err| StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceProjectionInvalid),
            message: err.to_string(),
        })?;
        let exp_bytes = canonicalize_to_vec(&item.expectation)?;
        let bind_bytes = canonicalize_to_vec(&binding)?;
        let exp_handle = stage_cas_bytes(
            store,
            &exp_bytes,
            "application/json",
            "invocation_attempt",
            &attempt_str,
        )?;
        let bind_handle = match stage_cas_bytes(
            store,
            &bind_bytes,
            "application/json",
            "invocation_attempt",
            &attempt_str,
        ) {
            Ok(h) => h,
            Err(err) => {
                let _ = store.release_pin(&exp_handle.pin_id);
                for prev in &staged {
                    let _ = store.release_pin(&prev.exp_handle.pin_id);
                    let _ = store.release_pin(&prev.bind_handle.pin_id);
                }
                return Err(err);
            }
        };
        staged.push(StagedSealEntry {
            slot: item.slot.clone(),
            bind_ev_id: id_gen.new_uuid(),
            expectation: item.expectation.clone(),
            binding,
            exp_handle,
            bind_handle,
        });
    }
    Ok(staged)
}

fn seal_pre_dispatch_bindings(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
    start_cursor: EventCursor,
    items: &[PreparedExpectedExecution],
) -> Result<(), StoreError> {
    let task = preparation
        .workflow_task()
        .ok_or_else(output_contract_unavailable)?;
    let attempt_str = preparation.attempt_id.to_string();
    let staged = stage_sealed_bindings(store, preparation, start_cursor, items)?;
    let pin_pairs: Vec<(String, String)> = staged
        .iter()
        .map(|e| (e.exp_handle.pin_id.clone(), e.bind_handle.pin_id.clone()))
        .collect();
    let config = store.config().clone();
    let run_id = task.run_id();
    let inv_id = preparation.invocation_id;
    let attempt_id = preparation.attempt_id;
    let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        ensure_harness_system_principal_tx(tx, now)?;
        let (auth_raw, stream_raw): (String, String) = tx.query_row(
            "SELECT authority_generation, stream_id FROM daemon_state WHERE singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let authority: AuthorityGeneration = auth_raw.parse()?;
        let stream_id: StreamId = stream_raw.parse()?;
        if stream_id != start_cursor.stream_id {
            return Err(output_contract_unavailable());
        }
        let seq_i64 = i64::try_from(start_cursor.sequence.as_u64())
            .map_err(|_| output_contract_unavailable())?;
        let (start_ev_id, correlation_id, project_raw): (String, String, Option<String>) = tx
            .query_row(
                "SELECT event_id, correlation_id, project_id FROM events
                  WHERE stream_id = ?1 AND sequence = ?2",
                params![stream_raw, seq_i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
        let project_id = project_raw
            .as_deref()
            .map(str::parse::<ProjectId>)
            .transpose()?;
        for entry in &staged {
            commit_one_sealed_binding_tx(
                tx,
                &config,
                authority,
                stream_id,
                now,
                (run_id, inv_id, attempt_id, project_id),
                (&attempt_str, &start_ev_id, &correlation_id),
                entry,
            )?;
        }
        Ok(())
    });
    if tx_res.is_err() {
        for (exp_pin, bind_pin) in &pin_pairs {
            let _ = store.release_pin(exp_pin);
            let _ = store.release_pin(bind_pin);
        }
    }
    tx_res
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture atomique d'une entrée binding scellé + CAS + evidence + événement"
)]
fn commit_one_sealed_binding_tx(
    tx: &Transaction<'_>,
    config: &unleash_store::StoreConfig,
    authority: AuthorityGeneration,
    stream_id: StreamId,
    now: TimestampMs,
    ids: (
        RunId,
        unleash_domain::InvocationId,
        unleash_domain::AttemptId,
        Option<ProjectId>,
    ),
    meta: (&str, &str, &str),
    entry: &StagedSealEntry,
) -> Result<(), StoreError> {
    let (run_id, inv_id, attempt_id, project_id) = ids;
    let (attempt_str, start_ev_id, correlation_id) = meta;
    let _ = tx_publish_cas_bytes(
        tx,
        config.id_generator.as_ref(),
        now,
        authority,
        &entry.exp_handle,
        "invocation_attempt",
        attempt_str,
        &format!("expected_execution.{}", entry.slot),
    )?;
    let bind_hash = tx_publish_cas_bytes(
        tx,
        config.id_generator.as_ref(),
        now,
        authority,
        &entry.bind_handle,
        "invocation_attempt",
        attempt_str,
        &format!("sealed_execution_binding.{}", entry.slot),
    )?;
    tx.execute(
        "INSERT INTO evidence(
            evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
            producer_id, observed_at_ms, schema_version, supersedes_id, availability
         ) VALUES(?1, 'observation', NULL, ?2, ?3, ?4, 'system:harness', ?5, 1, NULL, 'available')",
        params![
            entry.bind_ev_id.to_string(),
            run_id.to_string(),
            entry.binding.subject.snapshot_ref.id,
            bind_hash.as_prefixed_str(),
            now.as_i64(),
        ],
    )?;
    let ev_payload = json!({
        "evidence_id": entry.bind_ev_id,
        "binding_id": entry.binding.binding_id,
        "expectation_slot": entry.slot,
        "expectation_ref": entry.binding.expectation_ref,
        "contract_ref": entry.binding.contract_ref,
        "rule_ids": entry.binding.rule_ids,
        "subject": entry.binding.subject,
        "command": entry.expectation.command,
        "result_policy": entry.expectation.result_policy,
        "sealed_cursor": entry.binding.sealed_cursor,
        "run_id": run_id,
        "invocation_id": inv_id,
        "attempt_id": attempt_id,
        "action_id": entry.binding.action_id,
        "binding_sha256": bind_hash.as_prefixed_str(),
        "binding": entry.binding,
    });
    let _ = insert_harness_event_and_outbox_tx(
        tx,
        config,
        authority,
        stream_id,
        now,
        HarnessEventSpec {
            aggregate_type: "evidence",
            aggregate_id: &entry.bind_ev_id.to_string(),
            aggregate_revision: Revision::new(1),
            event_type: "ExecutionBindingSealed",
            project_id,
            sensitivity: "project",
            causation_event_id: start_ev_id,
            correlation_id,
            payload: &ev_payload,
        },
    )?;
    Ok(())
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
    subject_snap_sha256: Option<String>,
}

struct LoadedRunTruthEvidence {
    bindings_by_slot:
        BTreeMap<String, Vec<(SealedExecutionBinding, Option<ExpectedTestExecution>)>>,
    observations: Vec<LoadedTestObservation>,
    claims: Vec<LoadedClaimItem>,
    context_doc: Value,
}

fn evaluate_truth_completion_rules(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
    task: &unleash_store::WorkerWorkflowTask,
    pin: &WorkflowValidationRegistryEntry,
    rules: &[ValidatedContractRule],
    (output_val, input_schema, schema_status): (&Value, &Value, VerdictStatus),
) -> Result<WorkerOutputTruthReport, StoreError> {
    let loaded = load_run_truth_evidence(store, preparation, task)?;
    let root_doc = json!({
        "input": task.inputs(),
        "output": output_val,
        "context": loaded.context_doc,
    });
    let mut rule_results = Vec::new();
    let mut aggregate_inputs = Vec::new();
    let mut used_bindings = BTreeSet::new();
    let mut used_claims = BTreeSet::new();
    let mut used_observations = BTreeSet::new();

    for rule in rules.iter().filter(|r| r.phase == RulePhase::Completion) {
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
            severity: match rule.severity {
                unleash_harness::contract::RuleSeverity::Required => RuleSeverity::Required,
                unleash_harness::contract::RuleSeverity::Informational => {
                    RuleSeverity::Informational
                }
            },
            on_unknown: match rule.on_unknown {
                unleash_harness::contract::OnUnknown::Block => OnUnknown::Block,
                unleash_harness::contract::OnUnknown::Fail => OnUnknown::Fail,
            },
            status,
        });
    }

    let agg = evaluate_completion(&aggregate_inputs);
    let overall_status = agg.status();
    let completion_decision = agg.completion();
    let verdict = map_completion_to_workflow_verdict(overall_status, completion_decision);
    let project_id = match pin.scope {
        WorkflowValidationRegistryScope::Global => None,
        WorkflowValidationRegistryScope::Project(p) => Some(p),
    };
    let scope = match pin.scope {
        WorkflowValidationRegistryScope::Global => json!({"kind": "global"}),
        WorkflowValidationRegistryScope::Project(project) => {
            json!({"kind": "project", "owner_id": project})
        }
    };
    Ok(WorkerOutputTruthReport {
        has_truth_rules: true,
        overall_status,
        completion_decision,
        verdict,
        rule_results,
        sealed_binding_ids: used_bindings.into_iter().collect(),
        claim_ids: used_claims.into_iter().collect(),
        observation_ids: used_observations.into_iter().collect(),
        project_id,
        contract_ref: json!({
            "registry_version_id": pin.registry_version_id.as_str(),
            "content_hash": pin.content_hash,
            "scope": scope,
        }),
    })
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
            let st = eval_legacy_process_exit(&loaded.observations, *expected_exit_code);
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
                &loaded.observations,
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
        "rule_sha256": rule.digest.as_prefixed_str(),
        "validator": rule.validator.as_str(),
        "status": verdict_status_str(status),
        "detail": detail,
    }));
    status
}

type RunEvidenceQueryResult = (
    Vec<(String, String, Option<String>, Option<i64>)>,
    Vec<String>,
    Vec<(String, String)>,
);

fn query_run_evidence_rows_conn(
    conn: &Connection,
    run_id: RunId,
) -> Result<RunEvidenceQueryResult, StoreError> {
    let mut obs_stmt = conn.prepare(
        "SELECT e.evidence_id, e.object_hash, ev.stream_id, ev.sequence
           FROM evidence e
           LEFT JOIN principals p ON p.principal_id = e.producer_id
           LEFT JOIN object_records o ON o.object_hash = e.object_hash
           LEFT JOIN events ev ON ev.aggregate_type = 'evidence'
                AND ev.aggregate_id = e.evidence_id
                AND ev.event_type = 'ObservationRecorded'
          WHERE e.kind = 'observation'
            AND e.run_id = ?1
            AND e.availability = 'available'
            AND o.state = 'live'
            AND COALESCE(p.principal_kind, CASE WHEN e.producer_id = 'system:harness' THEN 'system' ELSE '' END) IN ('service', 'system')
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
          ORDER BY COALESCE(ev.sequence, 0) ASC, e.observed_at_ms ASC",
    )?;
    let obs_rows = obs_stmt
        .query_map([run_id.to_string()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut bind_stmt = conn.prepare(
        "SELECT payload_json FROM events
          WHERE event_type = 'ExecutionBindingSealed'
            AND json_extract(payload_json, '$.run_id') = ?1
          ORDER BY sequence ASC",
    )?;
    let binding_events = bind_stmt
        .query_map([run_id.to_string()], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut claim_stmt = conn.prepare(
        "SELECT e.evidence_id, e.object_hash
           FROM evidence e
           LEFT JOIN object_records o ON o.object_hash = e.object_hash
          WHERE e.kind = 'claim'
            AND e.run_id = ?1
            AND e.availability = 'available'
            AND o.state = 'live'
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
          ORDER BY e.observed_at_ms ASC",
    )?;
    let claim_rows = claim_stmt
        .query_map([run_id.to_string()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok((obs_rows, binding_events, claim_rows))
}

fn load_run_truth_evidence(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
    task: &unleash_store::WorkerWorkflowTask,
) -> Result<LoadedRunTruthEvidence, StoreError> {
    let context_doc = read_optional_json_object(store, Some(preparation.context_manifest_digest))
        .unwrap_or(Value::Null);
    let expected_list = load_run_expected_executions(store, task.run_id())?;
    let mut bindings_by_slot: BTreeMap<
        String,
        Vec<(SealedExecutionBinding, Option<ExpectedTestExecution>)>,
    > = BTreeMap::new();
    let mut observations = Vec::new();
    let mut claims = Vec::new();

    let (obs_rows, binding_events, claim_rows) =
        store.read_snapshot(|conn, _| query_run_evidence_rows_conn(conn, task.run_id()))?;

    for ev_json in binding_events {
        if let Ok(val) = parse_json_value_strict(&ev_json)
            && let Some(b_val) = val.get("binding")
            && let Ok(binding) = serde_json::from_value::<SealedExecutionBinding>(b_val.clone())
        {
            let exp =
                find_matching_expectation(&binding, &expected_list, &context_doc, task.inputs());
            bindings_by_slot
                .entry(binding.expectation_slot.clone())
                .or_default()
                .push((binding, exp));
        }
    }

    for (ev_id, hash_str, stream_opt, seq_opt) in obs_rows {
        let Ok(digest) = hash_str.parse::<Sha256Digest>() else {
            continue;
        };
        let Some(doc) = read_optional_json_object(store, Some(digest)) else {
            continue;
        };
        let schema_ver = doc.get("schema_version").and_then(Value::as_str);
        if schema_ver == Some("unleash.expected-execution-binding.v1")
            && let Ok(binding) = serde_json::from_value::<SealedExecutionBinding>(doc.clone())
        {
            let list = bindings_by_slot
                .entry(binding.expectation_slot.clone())
                .or_default();
            if !list.iter().any(|(b, _)| b.binding_id == binding.binding_id) {
                let exp = find_matching_expectation(
                    &binding,
                    &expected_list,
                    &context_doc,
                    task.inputs(),
                );
                list.push((binding, exp));
            }
            continue;
        }
        decode_run_observation_item(&ev_id, &doc, stream_opt, seq_opt, &mut observations);
    }

    for (ev_id, hash_str) in claim_rows {
        if let Ok(digest) = hash_str.parse::<Sha256Digest>()
            && let Some(doc) = read_optional_json_object(store, Some(digest))
        {
            let snap_sha = doc
                .pointer("/subject/snapshot_ref/sha256")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let claim = parse_claim_value(&doc).ok();
            claims.push(LoadedClaimItem {
                evidence_id: ev_id,
                doc,
                claim,
                subject_snap_sha256: snap_sha,
            });
        }
    }

    Ok(LoadedRunTruthEvidence {
        bindings_by_slot,
        observations,
        claims,
        context_doc,
    })
}

fn decode_run_observation_item(
    ev_id: &str,
    doc: &Value,
    stream_opt: Option<String>,
    seq_opt: Option<i64>,
    observations: &mut Vec<LoadedTestObservation>,
) {
    let obs_cursor = match (stream_opt, seq_opt.and_then(|v| u64::try_from(v).ok())) {
        (Some(s), Some(seq)) => Some(SealedCursor {
            stream_id: s,
            sequence: seq,
        }),
        _ => None,
    };
    let schema_ver = doc.get("schema_version").and_then(Value::as_str);
    if schema_ver == Some("unleash.test-execution-observation.v1")
        && let Ok(obs) = serde_json::from_value::<TestExecutionObservation>(doc.clone())
    {
        observations.push(LoadedTestObservation {
            evidence_id: ev_id.to_owned(),
            obs,
            meta: ObservationMetadata {
                observation_cursor: obs_cursor,
                ..ObservationMetadata::default()
            },
        });
    } else if schema_ver == Some("unleash.raw-test-observation.v1")
        && let Ok((obs, mut meta, _)) = parse_raw_test_observation_doc(doc)
    {
        meta.observation_cursor = obs_cursor;
        observations.push(LoadedTestObservation {
            evidence_id: ev_id.to_owned(),
            obs,
            meta,
        });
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

fn eval_test_execution_rule(
    loaded: &LoadedRunTruthEvidence,
    root_doc: &Value,
    observation_pointer: &str,
    expectation_slot: &str,
) -> (VerdictStatus, String, Option<String>, Vec<String>) {
    let Some(slot_bindings) = loaded.bindings_by_slot.get(expectation_slot) else {
        return (
            VerdictStatus::Unknown,
            format!("binding scellé absent pour le slot '{expectation_slot}'"),
            None,
            Vec::new(),
        );
    };
    let Some((binding, exp_opt)) = slot_bindings.last() else {
        return (
            VerdictStatus::Unknown,
            format!("binding scellé absent pour le slot '{expectation_slot}'"),
            None,
            Vec::new(),
        );
    };
    let (obs_ids, matching) = collect_slot_observations(loaded, binding);
    let eval = evaluate_test_execution_matches(Some(binding), exp_opt.as_ref(), &matching);
    let mut status = eval.status;
    let mut detail = eval.detail;
    if let Some(pointed_id) = root_doc
        .pointer(observation_pointer)
        .and_then(Value::as_str)
    {
        let pointed_known = loaded.observations.iter().any(|o| {
            (o.evidence_id == pointed_id || o.obs.observation_id == pointed_id)
                && (o.obs.execution_binding_id == binding.binding_id
                    || o.obs.action_id == binding.action_id)
        });
        if !pointed_known && status == VerdictStatus::Pass {
            status = VerdictStatus::Fail;
            detail = format!("observation pointée '{pointed_id}' non liée au binding scellé");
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
    let Some((binding, exp_opt)) = loaded
        .bindings_by_slot
        .get(expectation_slot)
        .and_then(|v| v.last())
    else {
        return (
            VerdictStatus::Unknown,
            format!("binding scellé absent pour le slot '{expectation_slot}'"),
            None,
            None,
            Vec::new(),
        );
    };
    let (claim_ev_id, claim_opt) = match root_doc.pointer(claim_pointer) {
        Some(Value::String(id)) => loaded
            .claims
            .iter()
            .find(|c| {
                c.evidence_id == *id
                    || c.doc.get("claim_id").and_then(Value::as_str) == Some(id.as_str())
            })
            .map_or((None, None), |c| {
                (Some(c.evidence_id.clone()), c.claim.clone())
            }),
        Some(obj @ Value::Object(_)) => (None, parse_claim_value(obj).ok()),
        _ => (None, None),
    };
    let Some(claim) = claim_opt else {
        return (
            VerdictStatus::Unknown,
            format!("claim absent ou invalide au pointeur '{claim_pointer}'"),
            Some(binding.binding_id.clone()),
            claim_ev_id,
            Vec::new(),
        );
    };
    let (obs_ids, matching) = collect_slot_observations(loaded, binding);
    let eval = evaluate_claim_predicate(
        predicate_ref,
        Some(binding),
        exp_opt.as_ref(),
        &claim,
        &matching,
    );
    (
        eval.status,
        eval.detail,
        Some(binding.binding_id.clone()),
        claim_ev_id,
        obs_ids,
    )
}

fn eval_legacy_process_exit(
    observations: &[LoadedTestObservation],
    expected: i32,
) -> VerdictStatus {
    let Some(first) = observations.last() else {
        return VerdictStatus::Unknown;
    };
    match (first.obs.result.process_state, first.obs.result.exit_code) {
        (ProcessState::Exited, Some(code)) if code == expected => VerdictStatus::Pass,
        (ProcessState::Exited | ProcessState::Terminated, _) => VerdictStatus::Fail,
        (ProcessState::Unknown, _) => VerdictStatus::Unknown,
    }
}

fn eval_legacy_test_observation(
    observations: &[LoadedTestObservation],
    parser_id: &str,
    parser_version: u64,
    min_cases: u32,
    require_all_passed: bool,
) -> VerdictStatus {
    let Some(first) = observations.last() else {
        return VerdictStatus::Unknown;
    };
    if first.obs.observed_command.parser_ref.id != parser_id
        || first.obs.observed_command.parser_ref.version != parser_version
    {
        return VerdictStatus::Fail;
    }
    match (first.obs.result.parse_state, first.obs.result.cases) {
        (ParseState::Complete, Some(c)) => {
            if first.meta.has_package_failure
                || c.total < min_cases
                || (require_all_passed && (c.passed != c.total || c.failed != 0 || c.skipped != 0))
            {
                VerdictStatus::Fail
            } else {
                VerdictStatus::Pass
            }
        }
        _ => VerdictStatus::Unknown,
    }
}

fn eval_legacy_claim_links(
    loaded: &LoadedRunTruthEvidence,
    root_doc: &Value,
    claim_pointer: &str,
    require_snapshot_match: bool,
) -> VerdictStatus {
    let claim_item = match root_doc.pointer(claim_pointer).and_then(Value::as_str) {
        Some(id) => loaded.claims.iter().find(|c| {
            c.evidence_id == id || c.doc.get("claim_id").and_then(Value::as_str) == Some(id)
        }),
        None => None,
    };
    let Some(item) = claim_item else {
        return VerdictStatus::Unknown;
    };
    let Some(claim) = item.claim.as_ref() else {
        return VerdictStatus::Fail;
    };
    let _ = &item.subject_snap_sha256;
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

fn persist_non_schema_contract_evaluated(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
    (start, _identity): (EventCursor, &WorkerProcessObservation),
    digest: Sha256Digest,
    report: &WorkerOutputTruthReport,
) -> Result<EventCursor, StoreError> {
    let task = preparation
        .workflow_task()
        .ok_or_else(output_contract_unavailable)?;
    let run_id = task.run_id();
    let workflow_version_id = task.workflow_version_id().to_owned();
    let definition_hash = task.definition_hash();
    let task_id = task.task_id();
    let def_node_id = task
        .native_sequence_definition()
        .and_then(|d| d.pointer("/body/steps/0/id").and_then(Value::as_str))
        .unwrap_or("task")
        .to_owned();
    let prep = preparation.clone();
    let report = report.clone();
    let config = store.config().clone();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let daemon = tx.query_row(
            "SELECT authority_generation, stream_id FROM daemon_state WHERE singleton = 1",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )?;
        let authority: AuthorityGeneration = daemon.0.parse()?;
        let stream_id: StreamId = daemon.1.parse()?;
        if stream_id != start.stream_id {
            return Err(output_contract_unavailable());
        }
        let seq_i64 =
            i64::try_from(start.sequence.as_u64()).map_err(|_| output_contract_unavailable())?;
        let (start_ev_id, correlation_id): (String, String) = tx.query_row(
            "SELECT event_id, correlation_id FROM events WHERE stream_id = ?1 AND sequence = ?2",
            params![daemon.1, seq_i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let run_rev_raw: Option<i64> = tx
            .query_row(
                "SELECT revision FROM workflow_runs WHERE run_id = ?1 AND state = 'running'",
                [run_id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let run_revision = run_rev_raw
            .and_then(|v| u64::try_from(v).ok())
            .map(Revision::new)
            .ok_or_else(output_contract_unavailable)?;
        let plan_hash: String = tx.query_row(
            "SELECT effective_bundle_hash FROM invocations WHERE invocation_id = ?1",
            [prep.invocation_id.to_string()],
            |r| r.get(0),
        )?;
        let source_rev = prep.prepared_revision.next();
        let verdict_str = verdict_status_str(report.overall_status);
        let decision_str = completion_decision_str(report.completion_decision);
        let payload = json!({
            "run_id": run_id,
            "workflow_version_id": workflow_version_id,
            "definition_hash": definition_hash,
            "effective_bundle_hash": plan_hash,
            "definition_node_id": def_node_id,
            "task_id": task_id,
            "invocation_id": prep.invocation_id,
            "attempt_id": prep.attempt_id,
            "evaluated_subject_revision": source_rev,
            "phase": "completion",
            "contract_ref": report.contract_ref,
            "output_sha256": digest,
            "rule_results": report.rule_results,
            "verdict": verdict_str,
            "completion_decision": decision_str,
        });
        insert_harness_event_and_outbox_tx(
            tx,
            &config,
            authority,
            stream_id,
            now,
            HarnessEventSpec {
                aggregate_type: "workflow_run",
                aggregate_id: &run_id.to_string(),
                aggregate_revision: run_revision,
                event_type: "ContractEvaluated",
                project_id: report.project_id,
                sensitivity: "project",
                causation_event_id: &start_ev_id,
                correlation_id: &correlation_id,
                payload: &payload,
            },
        )
    })
}

fn persist_worker_truth_judgment(
    store: &UnleashStore,
    preparation: &WorkerLaunchPreparation,
    report: &WorkerOutputTruthReport,
    cause_cursor: Option<EventCursor>,
) -> Result<Option<EventCursor>, StoreError> {
    let Some(task) = preparation.workflow_task() else {
        return Ok(None);
    };
    let Some(cause) = cause_cursor else {
        return Ok(None);
    };
    let judgment_uuid = store.config().id_generator.new_uuid();
    let verdict_str = match report.overall_status {
        VerdictStatus::Pass => "satisfied",
        VerdictStatus::Fail => "violated",
        VerdictStatus::Unknown => "unknown",
    };
    let doc = json!({
        "judgment_id": judgment_uuid.to_string(),
        "run_id": task.run_id(),
        "invocation_id": preparation.invocation_id,
        "attempt_id": preparation.attempt_id,
        "contract_ref": report.contract_ref,
        "verdict": verdict_str,
        "claim_ids": report.claim_ids,
        "observation_ids": report.observation_ids,
        "sealed_binding_ids": report.sealed_binding_ids,
        "truth_evaluation": {
            "overall_status": verdict_status_str(report.overall_status),
            "completion_decision": completion_decision_str(report.completion_decision),
            "rules": report.rule_results,
        },
        "authority_ref": "system:harness",
    });
    let bytes = canonicalize_to_vec(&doc)?;
    let handle = stage_cas_bytes(
        store,
        &bytes,
        "application/json",
        "evidence",
        &judgment_uuid.to_string(),
    )?;
    let res = commit_worker_truth_judgment_tx(
        store,
        run_id_str_args(task.run_id(), judgment_uuid, cause),
        report,
        verdict_str,
        &handle,
    );
    if res.is_err() {
        let _ = store.release_pin(&handle.pin_id);
    }
    res
}

fn run_id_str_args(
    run_id: RunId,
    judgment_uuid: Uuid,
    cause: EventCursor,
) -> (RunId, Uuid, EventCursor) {
    (run_id, judgment_uuid, cause)
}

fn commit_worker_truth_judgment_tx(
    store: &UnleashStore,
    (run_id, judgment_uuid, cause): (RunId, Uuid, EventCursor),
    report: &WorkerOutputTruthReport,
    verdict_str: &'static str,
    handle: &PreparedObjectHandle,
) -> Result<Option<EventCursor>, StoreError> {
    let config = store.config().clone();
    let report = report.clone();
    let handle_tx = handle.clone();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        ensure_harness_system_principal_tx(tx, now)?;
        let (auth_raw, stream_raw): (String, String) = tx.query_row(
            "SELECT authority_generation, stream_id FROM daemon_state WHERE singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let authority: AuthorityGeneration = auth_raw.parse()?;
        let stream_id: StreamId = stream_raw.parse()?;
        if stream_id != cause.stream_id {
            return Err(output_contract_unavailable());
        }
        let seq_i64 =
            i64::try_from(cause.sequence.as_u64()).map_err(|_| output_contract_unavailable())?;
        let (cause_ev_id, corr_id): (String, String) = tx.query_row(
            "SELECT event_id, correlation_id FROM events WHERE stream_id = ?1 AND sequence = ?2",
            params![stream_raw, seq_i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let obj_hash = tx_publish_cas_bytes(
            tx,
            config.id_generator.as_ref(),
            now,
            authority,
            &handle_tx,
            "evidence",
            &judgment_uuid.to_string(),
            "object_hash",
        )?;
        tx.execute(
            "INSERT INTO evidence(
                evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                producer_id, observed_at_ms, schema_version, supersedes_id, availability
             ) VALUES(?1, 'judgment', NULL, ?2, ?3, ?4, 'system:harness', ?5, 1, NULL, 'available')",
            params![
                judgment_uuid.to_string(),
                run_id.to_string(),
                format!("hash:{}", obj_hash.hex()),
                obj_hash.as_prefixed_str(),
                now.as_i64(),
            ],
        )?;
        let ev_payload = json!({
            "judgment_evidence_id": judgment_uuid,
            "verdict": verdict_str,
            "claim_ids": report.claim_ids,
            "observation_ids": report.observation_ids,
            "sealed_binding_ids": report.sealed_binding_ids,
            "overall_status": verdict_status_str(report.overall_status),
            "completion_decision": completion_decision_str(report.completion_decision),
        });
        let cursor = insert_harness_event_and_outbox_tx(
            tx,
            &config,
            authority,
            stream_id,
            now,
            HarnessEventSpec {
                aggregate_type: "evidence",
                aggregate_id: &judgment_uuid.to_string(),
                aggregate_revision: Revision::new(1),
                event_type: "ContractualJudgmentRecorded",
                project_id: report.project_id,
                sensitivity: "restricted",
                causation_event_id: &cause_ev_id,
                correlation_id: &corr_id,
                payload: &ev_payload,
            },
        )?;
        Ok(Some(cursor))
    })
}

fn ensure_harness_system_principal_tx(
    tx: &Transaction<'_>,
    now: TimestampMs,
) -> Result<(), StoreError> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM principals WHERE principal_id = 'system:harness')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        tx.execute(
            "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES('system:harness', 'system', 'system:harness', 'active', ?1)",
            [now.as_i64()],
        )?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct HarnessEventSpec<'a> {
    aggregate_type: &'a str,
    aggregate_id: &'a str,
    aggregate_revision: Revision,
    event_type: &'a str,
    project_id: Option<ProjectId>,
    sensitivity: &'a str,
    causation_event_id: &'a str,
    correlation_id: &'a str,
    payload: &'a Value,
}

fn insert_harness_event_and_outbox_tx(
    tx: &Transaction<'_>,
    config: &unleash_store::StoreConfig,
    authority: AuthorityGeneration,
    stream_id: StreamId,
    now: TimestampMs,
    spec: HarnessEventSpec<'_>,
) -> Result<EventCursor, StoreError> {
    let event_uuid = config.id_generator.new_uuid();
    let event_str = event_uuid.to_string();
    let stream_str = stream_id.to_string();
    let rev_i64 = i64::try_from(spec.aggregate_revision.as_u64()).map_err(|_| {
        StoreError::InvariantViolation(String::from("aggregate_revision hors bornes i64"))
    })?;
    let payload_json = serde_json::to_string(spec.payload)?;
    let payload_hash = canonical_sha256(spec.payload)?.as_prefixed_str();
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
            event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
            recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
            causation_kind, causation_id, correlation_id
         ) VALUES(
            ?1, ?2, ?3, ?4, ?5,
            (SELECT COALESCE(MAX(event_ordinal) + 1, 0) FROM events
              WHERE aggregate_type = ?3 AND aggregate_id = ?4 AND aggregate_revision = ?5),
            ?6, 1, ?7, 'system:harness', 'system:harness', ?8, ?8,
            ?9, 'full', ?10, ?11, 'event', ?12, ?13
         )",
        params![
            event_str,
            stream_str,
            spec.aggregate_type,
            spec.aggregate_id,
            rev_i64,
            spec.event_type,
            spec.project_id.map(|p| p.to_string()),
            now.as_i64(),
            payload_json,
            payload_hash,
            spec.sensitivity,
            spec.causation_event_id,
            spec.correlation_id,
        ],
    )?;
    let inserted_rowid = tx.last_insert_rowid();
    let event_seq = u64::try_from(inserted_rowid).map_err(|_| {
        StoreError::StorageCorrupt(String::from("events.sequence négative après insertion"))
    })?;
    let auth_str = authority.to_string();
    for destination in ["clients", "harness"] {
        tx.execute(
            "INSERT INTO outbox(
                event_id, destination, state, delivery_attempt, next_attempt_at_ms,
                authority_generation, consumer_version, delivery_key, rearm_count
             ) VALUES(?1, ?2, 'pending', 0, ?3, ?4, ?5, ?6, 0)",
            params![
                event_str,
                destination,
                now.as_i64(),
                auth_str,
                config.consumer_version,
                format!("{event_str}:{destination}"),
            ],
        )?;
    }
    Ok(EventCursor::new(stream_id, Sequence::new(event_seq)))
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
    }
}

#[cfg(test)]
pub(crate) use tests::prepare_native_sequence_admission;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod w2c_contract_unit_tests {
    use serde_json::{Value, json};
    use unleash_domain::Sha256Digest;
    use unleash_protocol::ReasonCode;
    use unleash_store::StoreError;

    use super::{parse_raw_test_observation_doc, resolve_expectation_for_slot};
    use unleash_harness::contract::ParseState;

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
    }

    #[test]
    fn t_worker_launch_missing_expectation_returns_expected_execution_missing() {
        let err = resolve_expectation_for_slot("workspace-tests", &json!({}), None, None, &[])
            .unwrap_err();
        assert!(matches!(
            err,
            StoreError::ContractViolation {
                reason: Some(ReasonCode::ExpectedExecutionMissing),
                ..
            }
        ));
    }
}
