// SPDX-License-Identifier: Apache-2.0
//! Orchestrate one brokered fast-forward candidate on the authenticated IPC.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use unleash_action_broker::{
    ActionBroker, ActionBrokerError, ActionExecutionFailure, ActionExecutionResult,
    ActionExecutorPort, ActionIntent, ActionProvenance, ActionSubject, AuthorityLayer,
    AuthorizationDecision, AuthorizationOutcome, BoxFuture, BrokerConfig, EffectiveAuthority,
    EffectsClass, GuardMode, HostIsolationProbe, InitialEffectivePolicy, IsolationMode,
    IsolationRequirements, LocalAuthorityFallbackPolicy, NormalizedResourceRef,
    PlatformKeyringSecretStore, ResolvedSecret, ScopeKind, StrictNoneAcceptedObligationChecker,
    SystemClockAndTimer, compute_effective_authority,
};
use unleash_domain::{ActionState, DataLocality, DispatchId, ModelPolicy, ReconcileStrategy};
use unleash_harness::contract::{SchemaCheck, SchemaVerdict, evaluate_schema_rule};
use unleash_platform::UnavailableOsKeyring;
use unleash_protocol::{CommandEnvelope, ErrorCode, IpcError, ReasonCode, RetryClass};
use unleash_store::{
    CallerAuthority, CallerRole, CommitOutcome, IntegrationPreparationDraft,
    IntegrationWorktreeReservation, PREPARE_INTEGRATION_WORKTREE_VERB, PrepareIntegrationOutcome,
    StoreError, UnleashStore,
};

use crate::{
    auth::AuthenticatedSession, broker_activity::BrokerActivityGuard,
    broker_journal::SqliteBrokerJournal, error::store_error_to_ipc_error,
    git_inspector::preparation as git, ipc::DaemonRuntimeState,
};

pub(crate) async fn commit(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<CommitOutcome, IpcError> {
    let command_id = command.command_id;
    prepare(state, session, command)
        .await
        .map_err(|error| error.with_command_id(command_id))
}

async fn prepare(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<CommitOutcome, IpcError> {
    let caller = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::HumanOperator,
    };
    let store = Arc::clone(&state.store);
    let inspected =
        tokio::task::spawn_blocking(move || store.inspect_integration_preparation(command, caller))
            .await
            .map_err(|_| interrupted())?
            .map_err(|error| map_preparation_error(&error))?;
    let draft = match inspected {
        PrepareIntegrationOutcome::Replay(receipt) => {
            return Ok(CommitOutcome::IdempotentReplay(receipt));
        }
        PrepareIntegrationOutcome::Proceed(draft) => *draft,
    };
    let activity = Arc::new(state.broker_activity.admit().ok_or_else(|| {
        IpcError::from_reason(ReasonCode::RecoveryInProgress, "Le broker est en drainage")
    })?);
    let draft = tokio::task::spawn_blocking(move || {
        check_inputs(&draft)?;
        Ok::<_, IpcError>(draft)
    })
    .await
    .map_err(|_| interrupted())??;
    let evidence = git::inspect(draft.repository(), draft.payload()).await?;
    let store = Arc::clone(&state.store);
    let reserve_activity = Arc::clone(&activity);
    let reservation = tokio::task::spawn_blocking(move || {
        let _activity = reserve_activity;
        store.reserve_integration_worktree(draft, evidence)
    })
    .await
    .map_err(|_| interrupted())?
    .map_err(|error| map_preparation_error(&error))?;
    let reservation = match reservation {
        PrepareIntegrationOutcome::Replay(receipt) => {
            return Ok(CommitOutcome::IdempotentReplay(receipt));
        }
        PrepareIntegrationOutcome::Proceed(reservation) => *reservation,
    };
    let dispatch = dispatch(state, &reservation, Arc::clone(&activity)).await?;
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || {
        let _activity = activity;
        store.complete_integration_preparation(reservation, dispatch)
    })
    .await
    .map_err(|_| unknown_outcome())?
    .map_err(|error| {
        tracing::warn!(
            code = %error.error_code(),
            reason = ?error.reason_code(),
            "Préparation Git observée, engagement en attente"
        );
        unknown_outcome()
    })
}

fn map_preparation_error(error: &StoreError) -> IpcError {
    if let StoreError::ActionOutcomeUnknown { .. } = error {
        unknown_outcome()
    } else {
        store_error_to_ipc_error(error, None)
    }
}

fn check_inputs(draft: &IntegrationPreparationDraft) -> Result<(), IpcError> {
    let (schema, instance) = draft.schema_and_inputs();
    let check = SchemaCheck { schema, instance };
    if evaluate_schema_rule("json_schema", &json!({"target": "input"}), check, check)
        == Ok(SchemaVerdict::Pass)
    {
        return Ok(());
    }
    Err(IpcError::from_reason(
        ReasonCode::PolicyRefused,
        "Les entrées de la tâche d’intégration ne satisfont pas son contrat épinglé",
    ))
}

fn broker_authority(
    reservation: &IntegrationWorktreeReservation,
) -> Result<EffectiveAuthority, IpcError> {
    let (project, scope_revision, policy_revision) = reservation.authority();
    let (repository, worktree) = reservation.paths();
    let managed_parent = worktree.parent().ok_or_else(interrupted)?;
    Ok(compute_effective_authority(
        Some(project),
        policy_revision,
        scope_revision,
        &[AuthorityLayer {
            layer_name: "integration_preparation".to_owned(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::GitLocalWrite])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([
                PREPARE_INTEGRATION_WORKTREE_VERB.to_owned()
            ])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![repository.to_owned(), managed_parent.to_owned()]),
            allowed_network_hosts: Some(BTreeSet::new()),
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::Forbidden,
            data_locality: DataLocality::LocalOnly,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Repository,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    ))
}

async fn dispatch(
    state: &Arc<DaemonRuntimeState>,
    reservation: &IntegrationWorktreeReservation,
    activity: Arc<BrokerActivityGuard>,
) -> Result<DispatchId, IpcError> {
    let (project, scope_revision, policy_revision) = reservation.authority();
    let (repository, worktree) = reservation.paths();
    let fence = reservation.fence();
    let authority = broker_authority(reservation)?;
    let subject = ActionSubject::new_control_plane(
        reservation.principal().clone(),
        format!("event:{}", reservation.cause()),
    )
    .map_err(|error| error.to_ipc_error(None))?;
    let payload_digest = reservation
        .payload_digest()
        .map_err(|error| store_error_to_ipc_error(&error, None))?;
    let intent = ActionIntent {
        action_id: reservation.action_id(),
        subject,
        project_id: Some(project),
        verb: PREPARE_INTEGRATION_WORKTREE_VERB.to_owned(),
        resource_refs: vec![
            NormalizedResourceRef::Path(repository.to_owned()),
            NormalizedResourceRef::Path(worktree.to_owned()),
        ],
        payload_digest,
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::GitLocalWrite,
        scope_revision,
        policy_revision,
        lineage_fence: fence,
        action_deadline: reservation.deadline(),
        isolation_requirements: IsolationRequirements::from_authority(&authority),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };
    let broker = action_broker(state, reservation)?;
    let AuthorizationOutcome::Authorized(decision) = broker
        .authorize_action(intent, &authority)
        .await
        .map_err(|error| error.to_ipc_error(None))?
    else {
        return Err(IpcError::from_reason(
            ReasonCode::GuardApprovalRequired,
            "La préparation requiert une approbation",
        ));
    };
    let executor = WorktreeExecutor {
        store: Arc::clone(&state.store),
        reservation: reservation.clone(),
        activity,
        payload_digest,
    };
    let secrets = PlatformKeyringSecretStore::new(Arc::new(UnavailableOsKeyring::new(
        "La préparation Git n'utilise aucun secret",
    )));
    let receipt = broker
        .execute_authorized(
            reservation.action_id(),
            &decision.decision_ref,
            fence,
            &authority,
            &executor,
            &secrets,
        )
        .await
        .map_err(|error| map_dispatch_error(&error))?;
    if receipt.state != ActionState::ObservedSuccess {
        return Err(unknown_outcome());
    }
    Ok(receipt.dispatch_id)
}

fn action_broker(
    state: &Arc<DaemonRuntimeState>,
    reservation: &IntegrationWorktreeReservation,
) -> Result<ActionBroker, IpcError> {
    let (project, scope_revision, policy_revision) = reservation.authority();
    let fence = reservation.fence();
    let timer = Arc::new(SystemClockAndTimer::new());
    ActionBroker::new_with_policy_snapshot(
        Arc::clone(&state.store.config().clock),
        timer.clone(),
        timer,
        Arc::clone(&state.store.config().id_generator),
        Arc::new(HostIsolationProbe),
        Arc::new(StrictNoneAcceptedObligationChecker),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        BrokerConfig {
            current_fence: fence,
            evaluate_timeout: Duration::from_secs(2),
            health_check_interval: Duration::from_secs(30),
            cache_max_entries: 1,
            cache_ttl: Duration::ZERO,
            canaries_to_redact: Vec::new(),
        },
        Arc::new(SqliteBrokerJournal::new(state)),
        InitialEffectivePolicy {
            project_id: Some(project),
            policy_revision,
            scope_revision,
            policy_digest: reservation.policy_digest(),
            isolation_mode: IsolationMode::Standard,
            guard_mode: GuardMode::BrokerOnly,
            lineage_fence: fence,
        },
    )
    .map_err(|error| error.to_ipc_error(None))
}

fn map_dispatch_error(error: &ActionBrokerError) -> IpcError {
    match error {
        ActionBrokerError::OutcomeUnknown { .. } => unknown_outcome(),
        ActionBrokerError::ContractViolation {
            reason,
            terminal_immutable: false,
        } if reason == ReasonCode::PolicyRefused.as_str() => IpcError::from_reason(
            ReasonCode::PolicyRefused,
            "Préconditions de préparation révoquées",
        ),
        _ => error.to_ipc_error(None),
    }
}

fn unknown_outcome() -> IpcError {
    IpcError::from_reason(
        ReasonCode::GitOutcomeUnknown,
        "Issue de la préparation Git à réconcilier",
    )
}

fn interrupted() -> IpcError {
    IpcError::new(
        ErrorCode::InternalFailure,
        None,
        "Préparation Git interrompue",
        RetryClass::AfterReconciliation,
    )
}

struct WorktreeExecutor {
    store: Arc<UnleashStore>,
    reservation: IntegrationWorktreeReservation,
    activity: Arc<BrokerActivityGuard>,
    payload_digest: unleash_domain::Sha256Digest,
}

impl ActionExecutorPort for WorktreeExecutor {
    fn execute_action<'a>(
        &'a self,
        dispatch_id: DispatchId,
        intent: &'a ActionIntent,
        decision: &'a AuthorizationDecision,
        secrets: &'a [ResolvedSecret],
    ) -> BoxFuture<'a, Result<ActionExecutionResult, ActionExecutionFailure>> {
        Box::pin(async move {
            let refused = || ActionExecutionFailure::ConfirmedFailureNoEffect {
                dispatch_id,
                reason: ReasonCode::PolicyRefused.as_str().to_owned(),
            };
            let unknown = || ActionExecutionFailure::OutcomeUnknown {
                dispatch_id,
                reason: "La préparation Git requiert une réconciliation".to_owned(),
            };
            if intent.action_id != self.reservation.action_id()
                || intent.payload_digest != self.payload_digest
                || decision.action_id != intent.action_id
                || !secrets.is_empty()
            {
                return Err(refused());
            }
            let (repository, worktree) = self.reservation.paths();
            let payload = self.reservation.payload();
            let reobserved = git::inspect(repository, payload)
                .await
                .map_err(|_| refused())?;
            if &reobserved != self.reservation.git_evidence() {
                return Err(refused());
            }
            let store = Arc::clone(&self.store);
            let reservation = self.reservation.clone();
            let activity = Arc::clone(&self.activity);
            tokio::task::spawn_blocking(move || {
                let _activity = activity;
                store.verify_integration_worktree_dispatch(reservation, dispatch_id)
            })
            .await
            .map_err(|_| refused())?
            .map_err(|_| refused())?;
            match git::allocate(repository, worktree, payload).await {
                Ok(()) => {}
                Err(git::AllocationError::Refused(error)) => {
                    tracing::debug!(
                        reason = ?error.reason_code,
                        "Préparation Git refusée avant lancement"
                    );
                    return Err(refused());
                }
                Err(git::AllocationError::Unknown) => return Err(unknown()),
            }
            let output_digest = self
                .reservation
                .observation_digest(dispatch_id)
                .map_err(|_| unknown())?;
            Ok(ActionExecutionResult {
                dispatch_id,
                provider_request_id: None,
                output_digest,
                observed_at_ms: self.store.config().clock.now_ms(),
            })
        })
    }
}
