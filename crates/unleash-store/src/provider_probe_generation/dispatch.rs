// SPDX-License-Identifier: Apache-2.0
//! Claim one transport permit under the exact current admitted generation.
//! REQ-MODEL-006, REQ-MODEL-007, REQ-MODEL-015 : le marqueur de dispatch lie la requête native au
//! placement et à l'admission ; l'observation terminale rend la place et règle le budget.

use std::{
    net::{IpAddr, SocketAddr},
    sync::atomic::Ordering,
};

use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use unleash_domain::{
    ActionId, ActionState, DispatchId, MicrosAmount, ProviderProbeId, Revision, Sha256Digest,
    TimestampMs,
};
use unleash_protocol::ProviderPricing;
use unleash_protocol::provider_probe::{
    OllamaChatPlacement, OllamaChatRequestBinding, ProbeNativeDurations, ProbeTerminalKind,
    ProbeUsage, REMOTE_PROBE_PERMIT_UNAVAILABLE, RemoteProbeDialect, admitted_ollama_chat_digest,
    is_remote_probe_terminal_failure_reason, owned_loopback_request_digest,
};

use super::placement::admitted_generation_at_state;
use super::unavailable;
use crate::{
    AdmissionCommit, AdmissionUnit, AttestedProviderServiceLaunch, BrokerActionReceipt,
    BrokerObservationCause, BrokerPhase, BrokerPhaseCommit, BrokerPhaseRequest,
    ConfiguredProviderProfile, ExecutionContinuation, PreparedProviderProbe,
    ProviderServiceBackend, StoreConfig, StoreCutpoint, StoreError, UnleashStore, WriteCriticality,
    broker_writer::{
        ManagedGenerationObservationAccess,
        ManagedGenerationObservationOutcome::{
            self, ExpiredBeforeExchange, OutcomeUnknown, Success,
        },
    },
    commands::read_daemon_state_conn,
    provider_probe_connect_observation::{finish_probe_execution, validate_probe_continuation},
};

/// Adaptateur du dispatch d'une génération Ollama managée.
pub(crate) const MANAGED_GENERATION_ADAPTER: &str = "unleash-ollama-chat";
const PERMIT_UNAVAILABLE_REASON: &str = "ollama_chat_managed_permit_unavailable";

/// Indique si un adaptateur exécute la génération d'une sonde (managée ou distante approuvée).
pub(crate) fn is_generation_adapter(adapter: &str) -> bool {
    adapter == MANAGED_GENERATION_ADAPTER || remote_adapters().contains(&adapter)
}

/// Adaptateurs des transports distants qualifiés.
pub(crate) fn remote_adapters() -> [&'static str; 4] {
    [
        RemoteProbeDialect::OpenaiResponses.adapter_id(),
        RemoteProbeDialect::AnthropicMessages.adapter_id(),
        RemoteProbeDialect::OpenaiChatCompletions.adapter_id(),
        RemoteProbeDialect::GoogleGeminiNative.adapter_id(),
    ]
}

/// Motif local du refus certain avant échange, propre à l'adaptateur du dispatch.
fn permit_unavailable_reason(adapter: &str) -> &'static str {
    if adapter == MANAGED_GENERATION_ADAPTER {
        PERMIT_UNAVAILABLE_REASON
    } else {
        REMOTE_PROBE_PERMIT_UNAVAILABLE
    }
}

/// Native configuration the executor must match when it freezes the admitted bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManagedOllamaTransport {
    /// Fingerprint of the native request, owned peer, placement and admission.
    pub request_digest: Sha256Digest,
    /// Fingerprint of the exact resolved profile configuration.
    pub profile_digest: Sha256Digest,
    /// Connection timeout in milliseconds.
    pub connect_ms: u64,
    /// Total exchange timeout in milliseconds.
    pub total_ms: u64,
}

fn derive_ollama_transport_inner(
    probe: &PreparedProviderProbe,
    profile: &ConfiguredProviderProfile,
    mut placement: OllamaChatPlacement,
    chat_endpoint: String,
    peer_addr: SocketAddr,
    identity: &crate::ProviderServiceProcessIdentity,
    backend: &str,
) -> Result<(OllamaChatPlacement, ManagedOllamaTransport), StoreError> {
    placement.endpoint = chat_endpoint;
    let preparation = &probe.context.preparation;
    let total_ms = preparation.limits.timeout_ms;
    let connect_ms = profile
        .configuration
        .payload
        .limits()
        .connect_timeout_ms
        .min(total_ms);
    let binding = OllamaChatRequestBinding {
        endpoint: &placement.endpoint,
        profile_id: &preparation.requested_profile_id,
        profile_version: preparation.requested_profile_version,
        profile_digest: profile.configuration_digest,
        connect_ms,
        total_ms,
        body_digest: probe.payload_digest(),
    };
    let owned = owned_loopback_request_digest(
        binding.digest()?,
        peer_addr,
        &json!({
            "pid": identity.pid,
            "pgid": identity.pgid,
            "owner_uid": identity.owner_uid,
            "boot_identity": identity.boot_identity,
            "start_identity": identity.start_identity,
            "backend": backend,
        }),
    )?;
    let transport = ManagedOllamaTransport {
        request_digest: admitted_ollama_chat_digest(owned, &placement)?,
        profile_digest: profile.configuration_digest,
        connect_ms,
        total_ms,
    };
    Ok((placement, transport))
}

pub(super) fn derive_transport(
    probe: &PreparedProviderProbe,
    profile: &ConfiguredProviderProfile,
    placement: OllamaChatPlacement,
    launch: &AttestedProviderServiceLaunch,
) -> Result<(OllamaChatPlacement, ManagedOllamaTransport), StoreError> {
    let destination = profile
        .configuration
        .payload
        .endpoint_destination()
        .map_err(|_| unavailable("destination native Ollama invalide"))?;
    if destination.normalized_endpoint() != placement.endpoint {
        return Err(unavailable("destination de placement Ollama divergente"));
    }
    let chat_endpoint = destination
        .ollama_chat_endpoint()
        .ok_or_else(|| unavailable("destination native Ollama non qualifiée"))?;
    let ip: IpAddr = destination
        .host()
        .parse()
        .map_err(|_| unavailable("destination native Ollama non numérique"))?;
    let backend = match launch.context.plan.backend {
        ProviderServiceBackend::MacosSeatbeltStrictServiceV1 => "macos_proc_pidinfo",
    };
    derive_ollama_transport_inner(
        probe,
        profile,
        placement,
        chat_endpoint,
        SocketAddr::new(ip, destination.port()),
        &launch.attestation.child,
        backend,
    )
}

pub(super) fn derive_user_managed_local_transport(
    probe: &PreparedProviderProbe,
    profile: &ConfiguredProviderProfile,
    placement: OllamaChatPlacement,
    peer_addr: SocketAddr,
    identity: &crate::ProviderServiceProcessIdentity,
    backend: &str,
) -> Result<(OllamaChatPlacement, ManagedOllamaTransport), StoreError> {
    let destination = profile
        .configuration
        .payload
        .endpoint_destination()
        .map_err(|_| unavailable("destination native Ollama invalide"))?;
    if destination.normalized_endpoint() != placement.endpoint {
        return Err(unavailable("destination de placement Ollama divergente"));
    }
    let chat_endpoint = destination
        .user_managed_local_ollama_chat_endpoint()
        .ok_or_else(|| unavailable("destination locale Ollama non qualifiée"))?;
    derive_ollama_transport_inner(
        probe,
        profile,
        placement,
        chat_endpoint,
        peer_addr,
        identity,
        backend,
    )
}

/// Lien d'un dispatch de génération à sa requête native, son placement et son admission.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManagedGenerationDispatchBinding {
    pub(crate) action_id: ActionId,
    /// Adaptateur enregistré sur le marqueur, parmi ceux d'une génération de sonde.
    pub(crate) adapter_id: String,
    pub(crate) transport_digest: Sha256Digest,
    admission_digest: Sha256Digest,
    placement_digest: Sha256Digest,
    body_digest: Sha256Digest,
}

/// Closed native fact of one generation exchange, published by the transport after the
/// response is complete. Il ne contient jamais la réponse ni un secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedGenerationObservation {
    /// Document version.
    pub schema_version: u32,
    /// Action owning the exchange.
    pub action_id: ActionId,
    /// Transport dispatch actually executed.
    pub dispatch_id: DispatchId,
    /// Authorized native request, as recorded by the durable dispatch marker.
    pub request_digest: Sha256Digest,
    /// Bounded HTTP body actually received.
    pub response_digest: Sha256Digest,
    /// Canonical digest of the observed outcome; the receipt's `output_digest`.
    pub outcome_digest: Sha256Digest,
    /// Usage rapporté par le fournisseur ; absent quand il ne l'a pas rapporté.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ProbeUsage>,
    /// Durées natives rapportées par le fournisseur ; absentes quand il ne les a pas rapportées.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durations: Option<ProbeNativeDurations>,
    /// Variante terminale fermée rapportée par la sonde distante (`F012-R04`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_kind: Option<ProbeTerminalKind>,
    /// Identifiant de modèle rapporté par le fournisseur distant (`F012-R04`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_model: Option<String>,
    /// Native observation time, after the response is closed.
    pub observed_at_ms: TimestampMs,
}

/// Single-owner handoff of the durable transport marker.
#[must_use = "the transport executor must retain ownership of this marker"]
pub struct ManagedGenerationDispatchPermit {
    commit: BrokerPhaseCommit,
    dispatch_id: DispatchId,
    transport_digest: Sha256Digest,
    expires_at: TimestampMs,
    admission: Box<AdmissionCommit>,
    claim: DispatchClaim,
}

#[derive(Clone, Copy)]
enum DispatchClaim {
    Pending,
    Claimed,
    ExpiredBeforeExchange(TimestampMs),
}

impl std::fmt::Debug for ManagedGenerationDispatchPermit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ManagedGenerationDispatchPermit")
            .field("dispatch_id", &self.dispatch_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl ManagedGenerationDispatchPermit {
    /// Cursor and action of the durable dispatch commit.
    #[must_use]
    pub const fn commit(&self) -> &BrokerPhaseCommit {
        &self.commit
    }

    /// Exact transport dispatch recorded by the writer.
    #[must_use]
    pub const fn dispatch_id(&self) -> DispatchId {
        self.dispatch_id
    }

    /// Exact authorized native request.
    #[must_use]
    pub const fn transport_digest(&self) -> Sha256Digest {
        self.transport_digest
    }

    /// Earliest expiry of the transport inputs or the broker decision.
    #[must_use]
    pub const fn expires_at(&self) -> TimestampMs {
        self.expires_at
    }
}

/// Sort budgétaire d'une issue terminale d'une génération.
#[derive(Clone, Copy)]
enum BudgetOutcome<'a> {
    /// Refus avant tout échange : la réservation est rendue, rien n'est dépensé.
    Release,
    /// Échange terminé : le coût d'usage est réglé s'il est connu, la réservation conservée sinon.
    Settle(Option<&'a ProbeUsage>),
}

impl UnleashStore {
    /// Commit the native transport once for the already admitted and authorized probe.
    ///
    /// # Errors
    /// Refuses stale or divergent admission, authorization or transport and any second claim.
    pub fn commit_managed_generation_dispatch(
        &self,
        admission: &AdmissionCommit,
        request: BrokerPhaseRequest,
        transport_digest: Sha256Digest,
    ) -> Result<ManagedGenerationDispatchPermit, StoreError> {
        let admission = Box::new(admission.clone());
        let config = self.config().clone();
        let permit = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let BrokerPhase::Dispatch {
                action_id,
                decision,
                dispatch_id,
                ..
            } = &request.phase
            else {
                return Err(unavailable("phase de transport génération invalide"));
            };
            let admitted = admitted_generation_at_state(
                tx,
                &config,
                now,
                &admission,
                ActionState::Authorized,
            )?;
            if admitted.action_id() != *action_id || admitted.request_digest()? != transport_digest
            {
                return Err(unavailable("requête native génération divergente"));
            }
            let binding = ManagedGenerationDispatchBinding {
                action_id: *action_id,
                adapter_id: admitted.adapter_id().to_owned(),
                transport_digest,
                admission_digest: admitted.admission_digest(),
                placement_digest: admitted.placement_digest(),
                body_digest: admitted.body_digest(),
            };
            let until = admitted.valid_until_ms();
            let expires_at = decision.expiry.map_or(until, |expiry| expiry.min(until));
            let dispatch_at = config.clock.now_ms();
            if dispatch_at < now
                || dispatch_at >= expires_at
                || config.clock_uncertain.load(Ordering::Acquire)
            {
                return Err(unavailable(
                    "requête native génération expirée avant dispatch",
                ));
            }
            let commit = crate::broker_writer::commit_managed_generation_dispatch_tx(
                tx,
                &config,
                dispatch_at,
                &request,
                &binding,
            )?;
            Ok(ManagedGenerationDispatchPermit {
                commit,
                dispatch_id: *dispatch_id,
                transport_digest,
                expires_at,
                admission,
                claim: DispatchClaim::Pending,
            })
        })?;
        self.config()
            .cutpoints
            .hit(StoreCutpoint::C4AfterBrokerDispatchCommit)?;
        Ok(permit)
    }

    /// Take the exact permit immediately before opening the generation transport.
    ///
    /// An exact, expired claim retains a local refusal in the opaque permit for observation.
    ///
    /// # Errors
    /// Refuses a mismatched, already used, expired or time-uncertain permit.
    pub fn claim_managed_generation_dispatch(
        &self,
        permit: &mut ManagedGenerationDispatchPermit,
        action: ActionId,
        dispatch: DispatchId,
        transport_digest: Sha256Digest,
    ) -> Result<(), StoreError> {
        if !matches!(permit.claim, DispatchClaim::Pending)
            || permit.commit.action_id != action
            || permit.dispatch_id != dispatch
            || permit.transport_digest != transport_digest
        {
            return Err(unavailable("prise de permis de génération divergente"));
        }
        let now = self.config().clock.now_ms();
        if self.config().clock_uncertain.load(Ordering::Acquire) {
            return Err(unavailable(
                "horloge incertaine avant transport de génération",
            ));
        }
        if now >= permit.expires_at {
            permit.claim = DispatchClaim::ExpiredBeforeExchange(now);
            return Err(unavailable("permis de génération expiré avant l'échange"));
        }
        permit.claim = DispatchClaim::Claimed;
        Ok(())
    }

    /// Commit the observation of a generation through its dedicated port.
    ///
    /// Success requires the exact native fact of that dispatch. A confirmed failure requires
    /// the refusal retained in the permit by an expired claim before any exchange. Either
    /// terminal outcome closes the probe and releases its lease and reservation atomically;
    /// a priced probe additionally settles or releases its budget. An unknown outcome retains
    /// every resource. An exact replay returns the original cursor.
    ///
    /// # Errors
    /// Refuses a permit, receipt or fact divergent from the durable dispatch. A terminal outcome
    /// also requires the original probe and resources of the admitted execution.
    pub fn commit_managed_generation_observation(
        &self,
        permit: &ManagedGenerationDispatchPermit,
        request: BrokerPhaseRequest,
        observation: Option<ManagedGenerationObservation>,
    ) -> Result<BrokerPhaseCommit, StoreError> {
        let config = self.config().clone();
        // Seules les valeurs copiées du permis entrent dans la transaction du writer.
        let dispatch = permit.dispatch_id();
        let transport_digest = permit.transport_digest();
        let dispatch_revision = permit.commit.revision;
        let admission = permit.admission.clone();
        let claim = permit.claim;
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let BrokerPhase::Observation {
                receipt,
                cause,
                reason,
                ..
            } = &request.phase
            else {
                return Err(unavailable("observation de génération managée attendue"));
            };
            let action = request.phase.action_id();
            if receipt.dispatch_id != dispatch || *cause != BrokerObservationCause::Execution {
                return Err(unavailable("observation de génération managée divergente"));
            }
            let (binding, started_at, adapter) =
                read_dispatch_marker(tx, &request, dispatch, transport_digest)?;
            let clock_reliable = !config.clock_uncertain.load(Ordering::Acquire);
            let check = ObservationCheck {
                action,
                dispatch,
                dispatch_revision,
                expected_revision: request.expected_revision,
                started_at,
                clock_reliable,
                adapter: &adapter,
                claim,
            };
            let (outcome, budget) = classify_generation_observation(
                &check,
                &binding,
                receipt,
                reason.as_deref(),
                observation.as_ref(),
            )?;
            let commit = crate::broker_writer::commit_managed_generation_observation_tx(
                tx,
                &config,
                now,
                &request,
                ManagedGenerationObservationAccess {
                    dispatch_id: dispatch,
                    outcome,
                },
            )?;
            if !commit.replayed
                && let Some(budget) = budget
            {
                // Check the new receipt before disposition in the same transaction.
                if let Success(native) = outcome
                    && clock_reliable
                    && native.observed_at_ms > receipt.observed_at_ms
                {
                    return Err(unavailable("fait natif de génération divergent"));
                }
                finish_generation_execution(tx, &config, now, &binding, &admission, budget)?;
            }
            Ok(commit)
        })
    }
}

struct ObservationCheck<'a> {
    action: ActionId,
    dispatch: DispatchId,
    dispatch_revision: Revision,
    expected_revision: Revision,
    started_at: i64,
    clock_reliable: bool,
    adapter: &'a str,
    claim: DispatchClaim,
}

fn classify_generation_observation<'a>(
    check: &ObservationCheck<'_>,
    binding: &ManagedGenerationDispatchBinding,
    receipt: &BrokerActionReceipt,
    reason: Option<&str>,
    observation: Option<&'a ManagedGenerationObservation>,
) -> Result<
    (
        ManagedGenerationObservationOutcome<'a>,
        Option<BudgetOutcome<'a>>,
    ),
    StoreError,
> {
    match (receipt.state, reason, observation, check.claim) {
        (
            ActionState::ObservedSuccess,
            None,
            Some(native),
            DispatchClaim::Pending | DispatchClaim::Claimed,
        ) => {
            if native.schema_version != 1
                || native.action_id != check.action
                || native.dispatch_id != check.dispatch
                || native.request_digest != binding.transport_digest
                || receipt.output_digest != Some(native.outcome_digest)
                || (check.clock_reliable && native.observed_at_ms.as_i64() < check.started_at)
            {
                return Err(unavailable("fait natif de génération divergent"));
            }
            Ok((
                Success(native),
                Some(BudgetOutcome::Settle(native.usage.as_ref())),
            ))
        }
        (ActionState::OutcomeUnknown, _, None, DispatchClaim::Pending | DispatchClaim::Claimed) => {
            if receipt.output_digest.is_some() {
                return Err(unavailable("issue inconnue de génération sans empreinte"));
            }
            // Une issue inconnue garde la place et la réservation : rien n'est réglé.
            Ok((OutcomeUnknown, None))
        }
        (
            ActionState::ObservedFailure,
            Some(reason),
            None,
            DispatchClaim::ExpiredBeforeExchange(refused_at),
        ) if reason == permit_unavailable_reason(check.adapter)
            && check.expected_revision == check.dispatch_revision
            && receipt.observed_at_ms >= refused_at
            && receipt.output_digest.is_none()
            && receipt.remote_audit_ref.is_none()
            && !receipt.remote_audit_unavailable =>
        {
            Ok((ExpiredBeforeExchange, Some(BudgetOutcome::Release)))
        }
        (ActionState::ObservedFailure, Some(reason), None, DispatchClaim::Claimed)
            if remote_adapters().contains(&check.adapter)
                && is_remote_probe_terminal_failure_reason(reason)
                && check.expected_revision == check.dispatch_revision
                && receipt.observed_at_ms.as_i64() >= check.started_at
                && receipt.output_digest.is_none()
                && receipt.remote_audit_ref.is_none()
                && !receipt.remote_audit_unavailable =>
        {
            Ok((ExpiredBeforeExchange, Some(BudgetOutcome::Release)))
        }
        _ => Err(unavailable(
            "observation de génération sans issue qualifiée",
        )),
    }
}

fn read_dispatch_marker(
    tx: &Transaction<'_>,
    request: &BrokerPhaseRequest,
    dispatch: DispatchId,
    transport_digest: Sha256Digest,
) -> Result<(ManagedGenerationDispatchBinding, i64, String), StoreError> {
    let (adapter, stored, started_at): (String, String, i64) = tx
        .query_row(
            "SELECT d.adapter_id, e.payload_json, d.started_at_ms
         FROM broker_dispatches b
         JOIN action_dispatches d ON d.dispatch_id=b.dispatch_id AND d.action_id=b.action_id
         JOIN broker_phase_records r ON r.action_id=b.action_id
          AND r.evaluation_id=b.evaluation_id AND r.phase_key='dispatch'
         JOIN events e ON e.event_id=r.event_id AND e.payload_state='full'
         WHERE b.dispatch_id=?1 AND b.action_id=?2 AND b.evaluation_id=?3",
            params![
                dispatch.to_string(),
                request.phase.action_id().to_string(),
                request.evaluation.evaluation_id.to_string(),
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?
        .ok_or_else(|| unavailable("marqueur de génération managée indisponible"))?;
    let stored: serde_json::Value = serde_json::from_str(&stored)?;
    let binding: ManagedGenerationDispatchBinding = stored
        .get("managed_generation")
        .map(|marker| serde_json::from_value(marker.clone()))
        .transpose()?
        .ok_or_else(|| unavailable("lien natif du dispatch de génération absent"))?;
    if !is_generation_adapter(&adapter)
        || binding.adapter_id != adapter
        || binding.action_id != request.phase.action_id()
        || binding.transport_digest != transport_digest
    {
        return Err(unavailable(
            "permis de génération divergent du marqueur durable",
        ));
    }
    Ok((binding, started_at, adapter))
}

fn finish_generation_execution(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    binding: &ManagedGenerationDispatchBinding,
    admission: &AdmissionCommit,
    budget: BudgetOutcome<'_>,
) -> Result<(), StoreError> {
    let unavailable = || unavailable("admission d'origine de la génération indisponible");
    let AdmissionUnit::Probe(probe) = admission.unit else {
        return Err(unavailable());
    };
    let daemon = read_daemon_state_conn(tx)?;
    if admission.event_cursor.stream_id != daemon.stream_id {
        return Err(unavailable());
    }
    let integer = |value| i64::try_from(value).map_err(|_| unavailable());
    let linked: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM events e JOIN provider_probe_contexts c ON c.probe_id=e.aggregate_id
            WHERE e.stream_id=?1 AND e.sequence=?2 AND e.aggregate_id=?3 AND e.aggregate_revision=?4
              AND e.aggregate_type='provider_probe' AND e.event_type='ProviderProbeAdmitted'
              AND e.actor_id='system:scheduler' AND e.payload_hash=?5 AND c.action_id=?6
         )",
        params![
            daemon.stream_id.to_string(),
            integer(admission.event_cursor.sequence.as_u64())?,
            probe.to_string(),
            integer(admission.revision.as_u64())?,
            binding.admission_digest.to_string(),
            binding.action_id.to_string(),
        ],
        |row| row.get(0),
    )?;
    if !linked {
        return Err(unavailable());
    }
    let lease = &admission.lease;
    let continuation = ExecutionContinuation {
        reservation_id: admission.reservation_id,
        unit: admission.unit,
        unit_revision: admission.revision,
        lease_id: lease.lease_id,
        authority_generation: lease.authority_generation,
        daemon_epoch: lease.daemon_epoch,
        fence: lease.fence,
        boot_identity: lease.boot_identity.clone(),
    };
    // The TTL applies to claiming the transport. Terminal observations close the same resources.
    validate_probe_continuation(tx, &daemon, now, probe, &continuation, false)?;
    finish_probe_execution(
        tx,
        now,
        probe,
        continuation.authority_generation,
        continuation.daemon_epoch,
        &continuation,
    )?;
    dispose_budget(tx, probe, binding.action_id, budget)?;
    super::placement::refresh_waiting_remote_probes(tx, config, now)
}

/// Applique le sort budgétaire d'une issue terminale ; une sonde locale n'a aucune réservation.
fn dispose_budget(
    tx: &Transaction<'_>,
    probe: ProviderProbeId,
    action: ActionId,
    budget: BudgetOutcome<'_>,
) -> Result<(), StoreError> {
    let held: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM budget_reservations WHERE action_id=?1 AND state='held')",
        [action.to_string()],
        |row| row.get(0),
    )?;
    if !held {
        return Ok(());
    }
    match budget {
        BudgetOutcome::Release => crate::budgets::tx_release_action_budget(tx, action),
        BudgetOutcome::Settle(usage) => match priced_cost(tx, probe, usage)? {
            Some(cost) => crate::budgets::tx_settle_action_budget(tx, action, cost),
            // Un coût inconnu n'est pas zéro : la réservation reste engagée sur le compte.
            None => crate::budgets::tx_mark_action_budget_unknown(tx, action),
        },
    }
}

/// Coût d'usage au tarif inline figé du profil ; inconnu sans usage, sans tarif applicable ou
/// si un jeton ou un taux nécessaire manque.
fn priced_cost(
    tx: &Transaction<'_>,
    probe: ProviderProbeId,
    usage: Option<&ProbeUsage>,
) -> Result<Option<MicrosAmount>, StoreError> {
    let Some(usage) = usage else {
        return Ok(None);
    };
    let record = crate::provider_probes::read_context(tx, probe)?
        .ok_or_else(|| unavailable("contexte du probe absent au règlement"))?;
    let preparation = &record.context.preparation;
    let identity = preparation
        .requested_profile_id
        .parse()
        .map_err(|_| unavailable("identité du profil illisible"))?;
    let profile =
        crate::provider_profiles::resolve(tx, identity, preparation.requested_profile_version)?
            .ok_or_else(|| unavailable("profil du probe absent au règlement"))?;
    let price = match profile.configuration.payload.pricing() {
        ProviderPricing::UserImport { entry, .. } | ProviderPricing::UserDeclared { entry, .. } => {
            Some(entry)
        }
        _ => None,
    };
    Ok(price.and_then(|price| crate::budgets::priced_probe_cost(usage, price)))
}

/// Admit an `Observation` phase only through the port dedicated to a generation dispatch.
///
/// A generation transport dispatch and the dedicated port are bound to each other: the generic
/// writer stays closed to that dispatch, and the dedicated port serves no other dispatch.
pub(crate) fn reject_generic_observation(
    tx: &Transaction<'_>,
    action: ActionId,
    dedicated_port: bool,
) -> Result<(), StoreError> {
    let [responses, messages, chat_completions, gemini] = remote_adapters();
    let generation: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM action_dispatches WHERE action_id=?1 AND adapter_id IN (?2,?3,?4,?5,?6))",
        params![
            action.to_string(),
            MANAGED_GENERATION_ADAPTER,
            responses,
            messages,
            chat_completions,
            gemini
        ],
        |row| row.get(0),
    )?;
    if generation == dedicated_port {
        return Ok(());
    }
    Err(if generation {
        unavailable("observation de génération exige son port dédié")
    } else {
        unavailable("port d'observation dédié réservé à la génération managée")
    })
}
