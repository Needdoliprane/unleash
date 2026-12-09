// SPDX-License-Identifier: Apache-2.0
//! Journal the original generation intent and the admitted broker decision.

use std::{fmt, sync::atomic::Ordering};

use rusqlite::{OptionalExtension, Transaction, params};
use unleash_domain::{ActionState, ProviderProbeId, Revision, TimestampMs};
use unleash_protocol::{
    CommandEnvelope, ReceiptState, canonical_sha256, compute_command_digest_v2,
    provider_probe::{OllamaChatPlacement, RemoteProbePlacement},
};

use crate::commands::{DaemonStateRow, read_daemon_state_conn};

use crate::{
    AdmissionCommit, BrokerActionSnapshot, BrokerEvaluation, BrokerIntent, BrokerPhase,
    BrokerPhaseCommit, BrokerPhaseRequest, CallerAuthority, ManagedGenerationAdmission,
    ManagedOllamaTransport, PolicyIsolationMode, PolicySummary, PreparedProviderProbe,
    RemoteGenerationAdmission, RemoteProbeTransport, StoreConfig, StoreCutpoint, StoreError,
    UnleashStore, WriteCriticality,
};

use super::{
    adopt_candidate, hidden, limits,
    placement::{admitted_chat_inputs_at_state, admitted_remote_inputs_at_state},
    publish, resolve_tx, retire_candidates, unavailable,
};

pub(super) fn read_bound_record(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
) -> Result<PreparedProviderProbe, StoreError> {
    let receipt = crate::commands::classify_command_replay(
        tx,
        daemon,
        &caller.actor_id,
        command,
        compute_command_digest_v2(command)?,
    )?
    .filter(|receipt| receipt.state == ReceiptState::Accepted)
    .ok_or_else(hidden)?;
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    let record = crate::provider_probes::read_context(tx, probe)?.ok_or_else(hidden)?;
    let context = &record.context;
    if context.command_receipt_id != receipt.receipt_id
        || context.actor_id != caller.actor_id
        || context.project_id != command.project_id
        || context.authority_generation != daemon.authority_generation
        || context.daemon_epoch != daemon.daemon_epoch
    {
        return Err(hidden());
    }
    Ok(record)
}

pub(super) fn verify_live_generation(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    record: &PreparedProviderProbe,
) -> Result<super::Resolution, StoreError> {
    let context = &record.context;
    let resolved = resolve_tx(tx, daemon, now, command, caller)?;
    if context.principal_id != resolved.grant.principal_id
        || context.preparation.mandate_ref != resolved.grant.mandate_ref.to_string()
        || context.preparation.profile_version_ref != resolved.profile.profile_version_ref
        || context.preparation.limits != limits(&resolved)
        || context.security_policy_digest != resolved.policy_digest
        || context.deadline > resolved.grant.expires_at_ms
        || context.deadline <= now
    {
        return Err(unavailable("préparation de génération modifiée ou expirée"));
    }
    Ok(resolved)
}

fn read_pending(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
) -> Result<Option<PreparedProviderProbe>, StoreError> {
    let record = read_bound_record(tx, daemon, command, caller)?;
    if crate::broker_writer::inspect_action_conn(tx, record.context.action_id)?.is_some() {
        return Ok(None);
    }
    verify_live_generation(tx, daemon, now, command, caller, &record)?;
    Ok(Some(record))
}

impl UnleashStore {
    /// Retains the exact request manifest and writes the first broker phase.
    ///
    /// A repeat of the original receipt may recover an unstarted preparation.
    /// Once Authorizing is durable it cannot start another evaluation.
    ///
    /// # Errors
    ///
    /// Refuses missing, stale or divergent authenticated preparation and evidence.
    pub fn commit_provider_generation_authorizing(
        &self,
        command: &CommandEnvelope,
        caller: &CallerAuthority,
        build_phase: impl FnOnce(
            &PreparedProviderProbe,
            PolicyIsolationMode,
        ) -> Result<BrokerPhaseRequest, StoreError>,
    ) -> Result<Option<BrokerPhaseCommit>, StoreError> {
        crate::provider_profile_validation::validate_envelope_identity(command, caller)?;
        let wire = command.clone();
        let authority = caller.clone();
        let pending = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_conn(tx)?;
            read_pending(tx, &daemon, now, &wire, &authority)?
                .map(|record| {
                    let policy =
                        crate::policies_secrets::read_policy_summary_conn(tx, wire.project_id)?;
                    Ok((record, policy.effective_isolation_mode))
                })
                .transpose()
        })?;
        let Some((record, isolation)) = pending else {
            return Ok(None);
        };
        let request = build_phase(&record, isolation)?;
        let BrokerPhase::Authorizing { intent } = &request.phase else {
            return Err(unavailable("première phase de génération invalide"));
        };
        if intent.action_id != record.context.action_id
            || request.expected_revision != Revision::INITIAL
            || request.evaluation.previous_evaluation_id.is_some()
            || intent
                .manifest
                .get("isolation_requirements")
                .and_then(|requirements| requirements.get("mode"))
                .and_then(serde_json::Value::as_str)
                != Some(isolation.as_str())
        {
            return Err(unavailable(
                "identité de la première phase de génération divergente",
            ));
        }
        let preparation = &record.context.preparation;
        for hash in [
            preparation.fixture_digest,
            preparation.payload_manifest_hash,
            preparation.capability_snapshot_hash,
            preparation.model_policy_hash,
            preparation.data_policy_hash,
        ] {
            self.read_verified_object_bytes(hash)?;
        }
        let manifest = record.request_manifest()?;
        let candidate = publish(
            self,
            &self.config().id_generator.new_uuid().to_string(),
            "request_manifest",
            &manifest,
        )?;
        let wire = command.clone();
        let authority = caller.clone();
        let config = self.config().clone();
        let verified = candidate.clone();
        let result = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_conn(tx)?;
            let Some(current) = read_pending(tx, &daemon, now, &wire, &authority)? else {
                return Ok(None);
            };
            if current != record || canonical_sha256(&current.request_manifest()?)? != verified.hash
            {
                return Err(unavailable(
                    "manifest de génération changé avant Authorizing",
                ));
            }
            adopt_candidate(
                tx,
                &config,
                &daemon,
                &current.context.probe_id.to_string(),
                &verified,
            )?;
            crate::broker_writer::commit_phase_tx(tx, &config, now, &request).map(Some)
        });
        retire_candidates(self, &[candidate]);
        let committed = result?;
        if committed.is_some() {
            self.config()
                .cutpoints
                .hit(StoreCutpoint::C3AfterBrokerIntentCommit)?;
        }
        Ok(committed)
    }
}

/// Transport d'une génération admise, selon la méthode de placement de la sonde.
#[derive(Clone, PartialEq, Eq)]
enum AuthorizingTransport {
    /// Processus local managé, lié à son lancement attesté.
    Managed {
        placement: OllamaChatPlacement,
        transport: ManagedOllamaTransport,
    },
    /// Destination distante approuvée, au transport épinglé.
    Remote {
        placement: RemoteProbePlacement,
        transport: RemoteProbeTransport,
    },
}

impl AuthorizingTransport {
    /// Première échéance du contexte, du placement et du bail d'admission.
    fn valid_until(&self) -> TimestampMs {
        match self {
            Self::Managed { placement, .. } => placement.valid_until_ms,
            Self::Remote { placement, .. } => placement.valid_until_ms,
        }
    }
}

/// An admitted generation's original broker intent and its effective policy.
///
/// Use this projection to journal the decision for one live admission.
pub struct ManagedGenerationAuthorizing {
    admission: AdmissionCommit,
    action: BrokerActionSnapshot,
    evaluation: BrokerEvaluation,
    intent: BrokerIntent,
    policy: PolicySummary,
    probe: PreparedProviderProbe,
    transport: AuthorizingTransport,
}

impl fmt::Debug for ManagedGenerationAuthorizing {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManagedGenerationAuthorizing")
            .field("action_id", &self.action.action_id)
            .field("evaluation_id", &self.evaluation.evaluation_id)
            .field("revision", &self.action.revision)
            .finish_non_exhaustive()
    }
}

impl ManagedGenerationAuthorizing {
    /// Complete intent persisted by the original `Authorizing` phase.
    pub const fn intent(&self) -> &BrokerIntent {
        &self.intent
    }

    /// The exact, still-pending evaluation.
    pub const fn evaluation(&self) -> BrokerEvaluation {
        self.evaluation
    }

    /// Action revision at which the decision may be written.
    pub const fn revision(&self) -> Revision {
        self.action.revision
    }

    /// Policy and Guard configuration revalidated against the prepared context.
    pub const fn policy(&self) -> &PolicySummary {
        &self.policy
    }

    /// The retained model policy and locality for the admitted probe.
    pub const fn probe(&self) -> &PreparedProviderProbe {
        &self.probe
    }

    /// Liaison de transport d'un placement distant approuvé ; `None` pour un placement managé.
    #[must_use]
    pub const fn remote_transport(&self) -> Option<&RemoteProbeTransport> {
        match &self.transport {
            AuthorizingTransport::Remote { transport, .. } => Some(transport),
            AuthorizingTransport::Managed { .. } => None,
        }
    }
}

fn authorizing_unavailable() -> StoreError {
    unavailable("phase Authorizing du probe managé indisponible ou divergente")
}

pub(super) fn read_original_intent(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    action: &BrokerActionSnapshot,
) -> Result<(BrokerIntent, BrokerEvaluation), StoreError> {
    if action.state != ActionState::Authorizing
        || action.revision != Revision::INITIAL.next()
        || action.dispatch_id.is_some()
    {
        return Err(authorizing_unavailable());
    }
    let encoded: String = tx
        .query_row(
            "SELECT i.intent_json FROM broker_intents i
             JOIN broker_evaluations e USING(action_id)
             WHERE i.action_id=?1 AND e.evaluation_id=?2 AND e.ordinal=1
               AND e.state='authorizing' AND e.previous_evaluation_id IS NULL
               AND NOT EXISTS(SELECT 1 FROM action_dispatches d WHERE d.action_id=i.action_id)
               AND NOT EXISTS(SELECT 1 FROM broker_phase_records p WHERE p.action_id=i.action_id
                   AND (p.phase_key='dispatch' OR p.phase_key LIKE 'observation:%'))",
            params![
                action.action_id.to_string(),
                action.evaluation_id.to_string()
            ],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(authorizing_unavailable)?;
    let intent: BrokerIntent = serde_json::from_str(&encoded)?;
    if intent.action_id != action.action_id
        || intent.intent_digest != action.intent_digest
        || intent.lineage_fence != action.fence
    {
        return Err(authorizing_unavailable());
    }
    crate::broker_writer::validate_manifest(&intent)?;
    crate::provider_probes::validate_intent(tx, daemon, &intent)?;
    let evaluation = BrokerEvaluation {
        evaluation_id: action.evaluation_id,
        previous_evaluation_id: None,
    };
    let original = BrokerPhaseRequest {
        authority_generation: daemon.authority_generation,
        expected_revision: Revision::INITIAL,
        evaluation,
        phase: BrokerPhase::Authorizing {
            intent: intent.clone(),
        },
    };
    let commit = crate::broker_writer::lookup_phase_record(tx, daemon, &original)?
        .ok_or_else(authorizing_unavailable)?;
    if commit.revision != action.revision || commit.event_cursor != action.last_event_cursor {
        return Err(authorizing_unavailable());
    }
    Ok((intent, evaluation))
}

/// Relit l'intention et la politique d'origine de l'action d'une génération admise.
fn authorizing(
    tx: &Transaction<'_>,
    admission: AdmissionCommit,
    probe: PreparedProviderProbe,
    transport: AuthorizingTransport,
) -> Result<ManagedGenerationAuthorizing, StoreError> {
    let daemon = read_daemon_state_conn(tx)?;
    let action = crate::broker_writer::inspect_action_conn(tx, probe.context.action_id)?
        .ok_or_else(authorizing_unavailable)?;
    let (intent, evaluation) = read_original_intent(tx, &daemon, &action)?;
    let policy = crate::policies_secrets::read_policy_summary_conn(tx, intent.project_id)?;
    Ok(ManagedGenerationAuthorizing {
        admission,
        action,
        evaluation,
        intent,
        policy,
        probe,
        transport,
    })
}

fn read_managed_authorizing(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    admission: AdmissionCommit,
) -> Result<ManagedGenerationAuthorizing, StoreError> {
    let inputs =
        admitted_chat_inputs_at_state(tx, config, now, &admission, true, ActionState::Authorizing)?;
    let transport = inputs
        .managed_transport
        .ok_or_else(authorizing_unavailable)?;
    authorizing(
        tx,
        admission,
        inputs.probe,
        AuthorizingTransport::Managed {
            placement: inputs.transport_placement,
            transport,
        },
    )
}

fn read_remote_authorizing(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    admission: &AdmissionCommit,
) -> Result<ManagedGenerationAuthorizing, StoreError> {
    let inputs =
        admitted_remote_inputs_at_state(tx, config, now, admission, ActionState::Authorizing)?;
    authorizing(
        tx,
        admission.clone(),
        inputs.probe,
        AuthorizingTransport::Remote {
            placement: inputs.transport_placement,
            transport: inputs.transport,
        },
    )
}

impl UnleashStore {
    /// Project the original `Authorizing` and current policy for this exact managed admission.
    ///
    /// # Errors
    /// Refuses stale admission, expired or divergent placement, or a non-pending action.
    pub fn read_managed_generation_authorizing(
        &self,
        admission: &ManagedGenerationAdmission,
    ) -> Result<ManagedGenerationAuthorizing, StoreError> {
        let config = self.config().clone();
        let commit = admission.commit.as_ref().clone();
        let current = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            read_managed_authorizing(tx, &config, now, commit)
        })?;
        let inputs = &admission.inputs;
        let retained = AuthorizingTransport::Managed {
            placement: inputs.transport_placement.clone(),
            transport: inputs
                .managed_transport
                .ok_or_else(authorizing_unavailable)?,
        };
        if current.probe != inputs.probe || current.transport != retained {
            return Err(authorizing_unavailable());
        }
        Ok(current)
    }

    /// Projette l'intention d'origine et la politique courante d'une admission distante exacte.
    ///
    /// # Errors
    /// Refuse une admission périmée, un placement distant expiré ou divergent, ou une action
    /// qui n'est plus pendante.
    pub fn read_remote_generation_authorizing(
        &self,
        admission: &RemoteGenerationAdmission,
    ) -> Result<ManagedGenerationAuthorizing, StoreError> {
        let config = self.config().clone();
        let commit = admission.commit.as_ref().clone();
        let current = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            read_remote_authorizing(tx, &config, now, &commit)
        })?;
        let inputs = &admission.inputs;
        let retained = AuthorizingTransport::Remote {
            placement: inputs.transport_placement.clone(),
            transport: inputs.transport.clone(),
        };
        if current.probe != inputs.probe || current.transport != retained {
            return Err(authorizing_unavailable());
        }
        Ok(current)
    }

    /// Commit exactly one broker decision after revalidating the managed admission in the writer.
    ///
    /// # Errors
    /// Refuses any other phase, an expired or divergent handoff, and an already-decided action.
    pub fn commit_managed_generation_authorization(
        &self,
        pending: &ManagedGenerationAuthorizing,
        request: BrokerPhaseRequest,
    ) -> Result<BrokerPhaseCommit, StoreError> {
        let BrokerPhase::Authorization {
            action_id,
            intent_digest,
            ..
        } = &request.phase
        else {
            return Err(authorizing_unavailable());
        };
        if *action_id != pending.action.action_id
            || *intent_digest != pending.action.intent_digest
            || request.evaluation != pending.evaluation
            || request.expected_revision != pending.revision()
        {
            return Err(authorizing_unavailable());
        }
        let config = self.config().clone();
        let admission = pending.admission.clone();
        let original_action = pending.action.clone();
        let original_transport = pending.transport.clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let current = match &original_transport {
                AuthorizingTransport::Managed { .. } => {
                    read_managed_authorizing(tx, &config, now, admission)?
                }
                AuthorizingTransport::Remote { .. } => {
                    read_remote_authorizing(tx, &config, now, &admission)?
                }
            };
            let checked_at = config.clock.now_ms();
            if current.action != original_action
                || current.transport != original_transport
                || checked_at < now
                || checked_at >= current.transport.valid_until()
                || config.clock_uncertain.load(Ordering::Acquire)
            {
                return Err(authorizing_unavailable());
            }
            crate::broker_writer::commit_phase_tx(tx, &config, checked_at, &request)
        })
    }
}
