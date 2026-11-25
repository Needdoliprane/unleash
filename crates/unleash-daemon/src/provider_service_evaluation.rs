//! Broker evaluation for a prepared managed provider service.

use std::{
    collections::BTreeSet,
    path::Path,
    process::{Child, ExitStatus},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use unleash_action_broker::{
    ActionBroker, ActionBrokerError, ActionIntent, AuthorityLayer, AuthorizationDecision,
    AuthorizationOutcome, BoxFuture, BrokerConfig, BrokerJournalEntry, BrokerJournalError,
    BrokerJournalPort, EffectsClass, GuardMode, InitialEffectivePolicy, IsolationBackendStatus,
    IsolationMode, IsolationProbePort, IsolationRequirements, LocalAuthorityFallbackPolicy,
    NONE_ACCEPTED_PROFILE_ID, ScopeKind, StrictNoneAcceptedObligationChecker, SystemClockAndTimer,
    compute_effective_authority,
};
use unleash_domain::{CommandId, DataLocality, DispatchId, Fence, ModelPolicy, Revision};
use unleash_platform::{OsProcessIdentity, PlatformError, validate_rendezvous_dir};
use unleash_process_host::{
    HostBootstrapSpec, HostControlSecret, ProcessHostError, StrictServiceLaunchObservation,
    attest_strict_service_launch, inspect_strict_service_launch_plan,
    probe_strict_service_confinement, store_control_secret,
};
use unleash_protocol::{CommandEnvelope, canonical_sha256};
use unleash_store::{
    BrokerEvaluation, BrokerPhase, BrokerPhaseRequest, CallerAuthority, GuardPolicyMode,
    GuardTransport, PolicyIsolationMode, PolicySummary, ProviderServiceLaunchContext,
    ProviderServiceLaunchFingerprint, ProviderServiceLaunchPermit, StoreError, UnleashStore,
};

use crate::terminal_host_launcher::{PackagedTerminalHostLauncher, TerminalHostLauncher as _};

mod controller;
pub(crate) use controller::ManagedProviderServiceHosts;
pub use controller::{ManagedProviderServiceLaunch, ProviderServiceLaunchDisposition};

/// Failure while binding or evaluating a prepared launch.
#[derive(Debug, thiserror::Error)]
pub enum ProviderServiceEvaluationError {
    /// The durable preparation or writer was unavailable.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The broker refused or could not evaluate the preparation.
    #[error(transparent)]
    Broker(#[from] ActionBrokerError),
    /// An internal evaluation task could not be joined.
    #[error(transparent)]
    Task(#[from] tokio::task::JoinError),
    /// The durable intent could not be decoded by the broker.
    #[error(transparent)]
    Intent(#[from] serde_json::Error),
    /// The process host rejected the prepared bootstrap.
    #[error(transparent)]
    Bootstrap(#[from] ProcessHostError),
}

/// Evaluate one new preparation through the durable service journal.
/// This operation does not issue a process launch permit.
///
/// # Cancellation
/// Cancelling the caller stops the broker evaluation; no process is launched here. Each broker
/// phase the journal already committed (`Authorizing`, then `Authorization`) stays durable. An
/// evaluation cancelled after `Authorizing` leaves its action in `authorizing`: this port then
/// refuses to evaluate it again, and no permit can be claimed without an `Authorized` action.
///
/// # Errors
/// Returns the failure reported by the writer or broker.
pub async fn evaluate_provider_service_launch(
    store: Arc<UnleashStore>,
    envelope: CommandEnvelope,
    caller: CallerAuthority,
    bootstrap: HostBootstrapSpec,
) -> Result<AuthorizationOutcome, ProviderServiceEvaluationError> {
    evaluate_with_probe(store, envelope, caller, bootstrap, None).await
}

/// Obtain the exclusive durable permit for this evaluated service launch.
///
/// # Cancellation
/// The dispatch marker is committed by one writer transaction, which a cancelled caller cannot
/// stop. If the caller is dropped before the permit is returned, the marker stays committed
/// without a permit: it then imposes reconciliation and forbids any second permit. This
/// operation starts no process.
///
/// # Errors
/// Refuses stale or divergent launch material and any already marked dispatch.
pub async fn claim_prepared_provider_service_launch(
    store: Arc<UnleashStore>,
    envelope: CommandEnvelope,
    caller: CallerAuthority,
    bootstrap: HostBootstrapSpec,
    decision: AuthorizationDecision,
) -> Result<ProviderServiceLaunchPermit, ProviderServiceEvaluationError> {
    tokio::task::spawn_blocking(move || {
        let context = store.read_provider_service_launch_for_authorization(&envelope, &caller)?;
        let fingerprint = verify_bootstrap(&context, &bootstrap)?;
        let decision = crate::broker_journal::decision(&decision).map_err(|_| {
            StoreError::EvidenceUnavailable("service decision cannot be persisted".into())
        })?;
        let request = BrokerPhaseRequest {
            authority_generation: context.lineage_fence.authority_generation,
            expected_revision: Revision::new(2),
            evaluation: BrokerEvaluation {
                evaluation_id: decision.evaluation_id,
                previous_evaluation_id: None,
            },
            phase: BrokerPhase::Dispatch {
                action_id: decision.action_id,
                intent_digest: context.broker_intent()?.intent_digest,
                decision,
                dispatch_id: DispatchId::from_uuid(store.config().id_generator.new_uuid()),
                fence: context.lineage_fence,
            },
        };
        store
            .commit_provider_service_launch_dispatch(&envelope, &caller, request, fingerprint)
            .map_err(ProviderServiceEvaluationError::from)
    })
    .await?
}

/// Failure while observing a managed provider service, or of the daemon's ability to launch.
///
/// A refusal that is certain to precede any child process is typed apart, as
/// [`ProviderServiceLaunchRefused`]: it never leaves an unknown outcome.
#[derive(Debug, thiserror::Error)]
pub enum ProviderServiceLaunchError {
    /// The retained bootstrap differs from the broker's preparation.
    #[error(transparent)]
    Bootstrap(#[from] ProviderServiceEvaluationError),
    /// The writer refused the last pre-launch check.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The runtime can no longer admit a launch operation.
    #[error("daemon is not accepting provider service launches")]
    Draining,
    /// The owned process-host cannot be authenticated.
    #[error("service host identity unavailable")]
    HostUnverified,
    /// The daemon could not verify the exact child listener.
    #[error("managed service listener unavailable")]
    ListenerUnverified,
    /// Preparing or launching the packaged host failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The runtime path was rejected.
    #[error(transparent)]
    Platform(#[from] PlatformError),
    /// The bootstrap could not be encoded.
    #[error(transparent)]
    Encoding(#[from] serde_json::Error),
    /// A host secret or attestation was rejected.
    #[error(transparent)]
    ProcessHost(#[from] ProcessHostError),
    /// The launch or ordered publication task became unavailable.
    #[error(transparent)]
    Task(#[from] tokio::task::JoinError),
}

impl ProviderServiceLaunchError {
    /// Code de diagnostic sans secret ni message sous-jacent : le code IPC exact pour le store,
    /// la famille fermée sinon.
    #[must_use]
    pub fn diagnostic_code(&self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Store(error) => std::borrow::Cow::Owned(format!("store:{}", error.error_code())),
            _ => std::borrow::Cow::Borrowed(ProviderServiceLaunchRefused::kind_of(self)),
        }
    }
}

/// Lancement refusé avant tout processus fils : échec certain, sans effet à réconcilier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("managed provider service launch refused before any process: {code} ({kind})")]
pub struct ProviderServiceLaunchRefused {
    /// Cause fermée, engagée par le writer avec la disposition du lancement.
    pub cause: unleash_store::ProviderServiceLaunchRefusal,
    /// Code de diagnostic statique, sans secret.
    pub code: &'static str,
    /// Famille fermée de l'erreur source, sans message ni secret.
    pub kind: &'static str,
}

impl ProviderServiceLaunchRefused {
    /// Classe une erreur de préparation survenue avant tout processus fils.
    const fn from_kind(
        cause: unleash_store::ProviderServiceLaunchRefusal,
        code: &'static str,
        kind: &'static str,
    ) -> Self {
        Self { cause, code, kind }
    }

    /// Famille fermée d'une erreur de lancement ou d'observation.
    const fn kind_of(error: &ProviderServiceLaunchError) -> &'static str {
        match error {
            ProviderServiceLaunchError::Bootstrap(_) => "bootstrap",
            ProviderServiceLaunchError::Store(_) => "store",
            ProviderServiceLaunchError::Draining => "daemon_draining",
            ProviderServiceLaunchError::HostUnverified => "host_unverified",
            ProviderServiceLaunchError::ListenerUnverified => "listener_unverified",
            ProviderServiceLaunchError::Io(_) => "io",
            ProviderServiceLaunchError::Platform(_) => "platform",
            ProviderServiceLaunchError::Encoding(_) => "encoding",
            ProviderServiceLaunchError::ProcessHost(_) => "process_host",
            ProviderServiceLaunchError::Task(_) => "task",
        }
    }
}

/// Retains the directly spawned host even when its identity or attestation is uncertain.
#[must_use = "retain the launched host for observation and process ownership"]
struct OwnedProviderServiceHost {
    child: Child,
    host_identity: Option<OsProcessIdentity>,
    bootstrap: HostBootstrapSpec,
    secret: HostControlSecret,
    command_id: CommandId,
    dispatch_id: DispatchId,
}

impl OwnedProviderServiceHost {
    /// The durable dispatch for this owned host.
    #[must_use]
    const fn dispatch_id(&self) -> DispatchId {
        self.dispatch_id
    }

    /// Poll and reap the owned host after exit.
    ///
    /// # Errors
    /// Propagates an OS failure to check the child.
    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Observe the ready service through its private authenticated control socket.
    ///
    /// # Errors
    /// An absent, exited or inconsistent host leaves the handle in the caller's ownership.
    fn attest(&mut self) -> Result<StrictServiceLaunchObservation, ProviderServiceLaunchError> {
        if self.try_wait()?.is_some() {
            return Err(ProviderServiceLaunchError::HostUnverified);
        }
        let host = self
            .host_identity
            .as_ref()
            .ok_or(ProviderServiceLaunchError::HostUnverified)?;
        Ok(attest_strict_service_launch(
            &self.bootstrap,
            host,
            &self.secret,
            self.command_id,
        )?)
    }
}

/// Secret de contrôle neuf d'un service fournisseur managé : 256 bits de la source d'aléa du
/// système, jamais dérivés du générateur d'identifiants du démon, dont la séquence est
/// reproductible.
pub(crate) fn fresh_provider_service_secret()
-> Result<HostControlSecret, ProviderServiceLaunchError> {
    Ok(HostControlSecret::generate()?)
}

/// Démarre l'hôte de processus détenu d'un service managé, ou refuse avant tout processus fils.
///
/// Toute erreur retournée est certaine et survient avant la frontière du `spawn` : aucun
/// processus n'existe et l'appelant solde le marqueur de dispatch en refus sans effet
/// (REQ-MODEL-015). Passé le `spawn`, la fonction ne peut plus échouer ; un hôte dont l'identité
/// ne peut être établie est retenu pour observation et réconciliation.
fn spawn_provider_service_host(
    store: &UnleashStore,
    envelope: &CommandEnvelope,
    caller: &CallerAuthority,
    bootstrap: HostBootstrapSpec,
    permit: ProviderServiceLaunchPermit,
    executable: &Path,
) -> Result<OwnedProviderServiceHost, ProviderServiceLaunchRefused> {
    use unleash_store::ProviderServiceLaunchRefusal as Cause;
    let check_clock = || {
        let config = store.config();
        if config.clock_uncertain.load(Ordering::Acquire)
            || config.clock.now_ms() >= permit.expires_at()
        {
            return Err(ProviderServiceLaunchRefused::from_kind(
                Cause::StalePermit,
                "stale_permit",
                "clock",
            ));
        }
        Ok(())
    };
    check_clock()?;
    verify_bootstrap(permit.context(), &bootstrap)
        .map_err(|error| refused_launch(Cause::BootstrapMismatch, "bootstrap_mismatch", error))?;
    if bootstrap.resource_fence != Fence::new(1) || bootstrap.canaries_secret_path.is_some() {
        return Err(ProviderServiceLaunchRefused::from_kind(
            Cause::BootstrapMismatch,
            "bootstrap_fence",
            "process_host",
        ));
    }
    validate_rendezvous_dir(&bootstrap.runtime_dir).map_err(|error| {
        refused_launch(Cause::RuntimeInUse, "runtime_directory_rejected", error)
    })?;
    let occupied = match std::fs::read_dir(&bootstrap.runtime_dir) {
        Ok(mut entries) => entries.next().is_some(),
        Err(error) => {
            return Err(refused_launch(
                Cause::RuntimeInUse,
                "runtime_directory_unreadable",
                error,
            ));
        }
    };
    if occupied {
        return Err(ProviderServiceLaunchRefused::from_kind(
            Cause::RuntimeInUse,
            "runtime_in_use",
            "runtime",
        ));
    }
    // L'aléa du système n'a aucun repli déterministe : son indisponibilité est certaine.
    let secret = fresh_provider_service_secret()
        .map_err(|error| refused_launch(Cause::RandomUnavailable, "random_unavailable", error))?;
    write_service_bootstrap(&bootstrap).map_err(|error| {
        refused_launch(Cause::LaunchUnavailable, "bootstrap_write_failed", error)
    })?;
    store_control_secret(&bootstrap.control_secret_path, &secret).map_err(|error| {
        refused_launch(
            Cause::LaunchUnavailable,
            "control_secret_write_failed",
            error,
        )
    })?;
    store
        .validate_provider_service_launch_permit(envelope, caller, &permit)
        .map_err(|error| refused_launch(Cause::StalePermit, "permit_rejected", error))?;
    check_clock()?;
    let dispatch_id = permit.dispatch_id();
    // No path after the spawn boundary can reuse this permit.
    drop(permit);
    let bootstrap_path = bootstrap.runtime_dir.join("bootstrap.json");
    let child = PackagedTerminalHostLauncher
        .spawn(executable, &bootstrap_path)
        .map_err(|error| refused_launch(Cause::LaunchUnavailable, "spawn_failed", error))?;
    let host_identity = unleash_platform::inspect_process_identity(child.id())
        .ok()
        .filter(|identity| {
            identity.pgid == child.id() && identity.owner_uid == unleash_platform::effective_uid()
        });
    Ok(OwnedProviderServiceHost {
        child,
        host_identity,
        bootstrap,
        secret,
        command_id: envelope.command_id,
        dispatch_id,
    })
}

/// Refus certain avant tout processus fils, avec la famille fermée de son erreur source.
fn refused_launch<E>(
    cause: unleash_store::ProviderServiceLaunchRefusal,
    code: &'static str,
    error: E,
) -> ProviderServiceLaunchRefused
where
    ProviderServiceLaunchError: From<E>,
{
    let error = ProviderServiceLaunchError::from(error);
    ProviderServiceLaunchRefused::from_kind(
        cause,
        code,
        ProviderServiceLaunchRefused::kind_of(&error),
    )
}

/// Écrit le bootstrap du service dans son répertoire d'exécution, par la couche plateforme.
///
/// L'appelant a vérifié le répertoire vide juste avant : le fichier est donc neuf. L'écriture
/// est atomique, en `0600`, sans suivi de lien symbolique et sous la garde `.claude/` ; le
/// démon ne fait lui-même aucun appel système propre à un OS.
///
/// # Errors
/// Refuse un bootstrap non encodable ou un fichier impossible à écrire.
pub fn write_service_bootstrap(
    bootstrap: &HostBootstrapSpec,
) -> Result<(), ProviderServiceLaunchError> {
    let bytes = serde_json::to_vec(bootstrap)?;
    unleash_platform::write_private_file_atomic(
        &bootstrap.runtime_dir.join("bootstrap.json"),
        &bytes,
    )?;
    Ok(())
}

async fn evaluate_with_probe(
    store: Arc<UnleashStore>,
    envelope: CommandEnvelope,
    caller: CallerAuthority,
    bootstrap: HostBootstrapSpec,
    probe_override: Option<Arc<dyn IsolationProbePort>>,
) -> Result<AuthorizationOutcome, ProviderServiceEvaluationError> {
    let reader = Arc::clone(&store);
    let original = envelope.clone();
    let actor = caller.clone();
    let (context, snapshot, probe) =
        tokio::task::spawn_blocking(move || -> Result<_, ProviderServiceEvaluationError> {
            let (context, policy) =
                reader.read_provider_service_launch_evaluation(&original, &actor)?;
            let snapshot = initial_policy(&context, policy)?;
            verify_bootstrap(&context, &bootstrap)?;
            let probe: Arc<dyn IsolationProbePort> = if let Some(probe) = probe_override {
                probe
            } else {
                probe_strict_service_confinement(&bootstrap, context.plan.confinement_digest)?;
                Arc::new(PreparedServiceSeatbeltProbe)
            };
            Ok((context, snapshot, probe))
        })
        .await??;
    let intent: ActionIntent =
        serde_json::from_value(serde_json::Value::Object(context.broker_intent()?.manifest))?;
    let authority = compute_effective_authority(
        context.project_id,
        context.policy_revision,
        context.scope_revision,
        &[AuthorityLayer {
            layer_name: "provider_service_launch_preparation".into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::ProcessExec])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([intent.verb.clone()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![context.plan.executable]),
            allowed_network_hosts: Some(BTreeSet::new()),
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::Forbidden,
            data_locality: DataLocality::LocalOnly,
            isolation_mode: IsolationMode::Strict,
            require_action_isolation: true,
            max_scope_kind: if context.project_id.is_some() {
                ScopeKind::Project
            } else {
                ScopeKind::Global
            },
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    );
    let timer = Arc::new(SystemClockAndTimer::new());
    let broker = ActionBroker::new_with_policy_snapshot(
        store.config().clock.clone(),
        timer.clone(),
        timer,
        store.config().id_generator.clone(),
        probe,
        Arc::new(StrictNoneAcceptedObligationChecker),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        BrokerConfig {
            current_fence: context.lineage_fence,
            evaluate_timeout: Duration::from_secs(2),
            health_check_interval: Duration::from_secs(30),
            cache_max_entries: 1,
            cache_ttl: Duration::ZERO,
            canaries_to_redact: vec![],
        },
        Arc::new(ServiceEvaluationJournal {
            store,
            envelope,
            caller,
        }),
        snapshot,
    )?;
    Ok(broker.authorize_action(intent, &authority).await?)
}

// This adapter is created only by the evaluation that loaded the exact profile.
struct PreparedServiceSeatbeltProbe;

impl IsolationProbePort for PreparedServiceSeatbeltProbe {
    fn probe_isolation(&self, requested: &IsolationRequirements) -> IsolationBackendStatus {
        let supported = IsolationRequirements::strict_default();
        if requested == &supported {
            IsolationBackendStatus::Available {
                backend_name: "macos-seatbelt".into(),
                supported_capabilities: supported.required_capabilities,
                abi_version: "seatbelt-sbpl-v1".into(),
            }
        } else {
            IsolationBackendStatus::Unenforceable {
                backend_name: "macos-seatbelt".into(),
                missing_capabilities: requested.required_capabilities.clone(),
                reason: "isolation requirements differ from the managed service profile".into(),
                remediation: "evaluate the prepared Strict service profile".into(),
            }
        }
    }
}

fn verify_bootstrap(
    context: &ProviderServiceLaunchContext,
    bootstrap: &HostBootstrapSpec,
) -> Result<ProviderServiceLaunchFingerprint, ProviderServiceEvaluationError> {
    let unavailable = || {
        StoreError::EvidenceUnavailable(
            "provider service bootstrap differs from the durable preparation".to_owned(),
        )
    };
    let context_digest = canonical_sha256(context).map_err(StoreError::from)?;
    if bootstrap.allocation_context_digest != Some(context_digest)
        || bootstrap.host_id != context.host_id
        || bootstrap.process_id != context.process_id
        || bootstrap.process_run_uuid != context.process_run_uuid
        || bootstrap.action_id != context.action_id
        || bootstrap.authority_generation != context.lineage_fence.authority_generation
        || bootstrap.daemon_epoch != context.lineage_fence.epoch
        || std::path::Path::new(&bootstrap.program) != context.plan.executable.as_path()
    {
        return Err(unavailable().into());
    }
    let observed = inspect_strict_service_launch_plan(bootstrap)?;
    if observed.executable_digest != context.plan.executable_digest
        || observed.command_digest != context.plan.command_digest
        || observed.environment_digest != context.plan.environment_digest
        || observed.confinement_digest != context.plan.confinement_digest
    {
        return Err(unavailable().into());
    }
    Ok(ProviderServiceLaunchFingerprint {
        context_digest,
        executable_digest: observed.executable_digest,
        command_digest: observed.command_digest,
        environment_digest: observed.environment_digest,
        confinement_digest: observed.confinement_digest,
    })
}

fn initial_policy(
    context: &ProviderServiceLaunchContext,
    policy: PolicySummary,
) -> Result<InitialEffectivePolicy, ActionBrokerError> {
    if let Some(guard) = policy.guard_config
        && (guard.guard_mode != GuardPolicyMode::BrokerOnly
            || guard.endpoint.is_some()
            || guard.transport != GuardTransport::None
            || guard.secret_ref_id.is_some()
            || guard.fallback_policy_ref.is_some()
            || guard.guard_mapping_profile != NONE_ACCEPTED_PROFILE_ID)
    {
        return Err(ActionBrokerError::GuardUnavailable {
            reason: "Provider service evaluation requires a qualified Guard port".into(),
        });
    }
    Ok(InitialEffectivePolicy {
        project_id: context.project_id,
        policy_revision: context.policy_revision,
        scope_revision: context.scope_revision,
        policy_digest: context.policy_digest,
        isolation_mode: match policy.effective_isolation_mode {
            PolicyIsolationMode::Standard => IsolationMode::Standard,
            PolicyIsolationMode::Strict => IsolationMode::Strict,
        },
        guard_mode: GuardMode::BrokerOnly,
        lineage_fence: context.lineage_fence,
    })
}

struct ServiceEvaluationJournal {
    store: Arc<UnleashStore>,
    envelope: CommandEnvelope,
    caller: CallerAuthority,
}

impl BrokerJournalPort for ServiceEvaluationJournal {
    fn append<'a>(
        &'a self,
        entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async move {
            let (evaluation, intent, phase) = crate::broker_journal::project(entry)?;
            let expected_revision = match phase {
                BrokerPhase::Authorizing { .. } => Revision::INITIAL,
                BrokerPhase::Authorization { .. } => Revision::new(1),
                _ => return Err(BrokerJournalError),
            };
            let request = BrokerPhaseRequest {
                authority_generation: intent.lineage_fence.authority_generation,
                expected_revision,
                evaluation,
                phase,
            };
            let store = Arc::clone(&self.store);
            let envelope = self.envelope.clone();
            let caller = self.caller.clone();
            tokio::task::spawn_blocking(move || {
                store.commit_provider_service_launch_broker_phase(&envelope, &caller, request)
                    .map_err(|error| {
                        tracing::warn!(code = %error.error_code(), "Provider service evaluation was not persisted");
                        BrokerJournalError
                    })
                    .map(|_| ())
            }).await.map_err(|_| BrokerJournalError)?
        })
    }
}

// Le module de tests tourne sur toutes les plateformes : les contrats du writer y sont exercés
// par les ports du writer sur un plan synthétique. Seule sa partie `native` (évaluation réelle
// par le broker, lancement d'un hôte, écoute possédée) est réservée à macOS, seul système où
// le plan strict est qualifié (REQ-MODEL-015).
#[cfg(test)]
mod tests;
