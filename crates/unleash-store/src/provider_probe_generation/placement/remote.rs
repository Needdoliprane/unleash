// SPDX-License-Identifier: Apache-2.0
//! Placement distant approuvé d'une sonde de génération : décision du writer, preuve,
//! proposition de budget et entrées admises. REQ-MODEL-015, REQ-MODEL-006.
//!
//! La décision n'appartient à aucun client : le writer la déduit de l'état durable (profil
//! versionné, mandat actif, contexte figé) et l'engage avec l'éligibilité de la sonde.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use unleash_domain::{
    ActionState, DataLocality, ProviderProbeId, ReceiptId, SecretRef, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, PlacementClass, ProviderAuthentication, ProviderKind,
    ProviderServerManagement, ProviderTlsConfig, canonical_sha256, canonicalize_to_vec,
    provider_probe::{
        RemoteProbeDialect, RemoteProbePlacement, RemoteProbeRequestBinding,
        admitted_remote_probe_digest, remote_probe_body_with_thinking,
    },
    provider_profile::ProviderEndpointDestination,
};
use uuid::Uuid;

use super::super::authorizing::{read_bound_record, verify_live_generation};
use super::super::{FIXTURE_PROMPT, publish_candidate, retire_candidates};
use super::admission_handoff::pending_evaluation;
use super::{
    AdmittedGeneration, FIELD, MAX_PLACEMENT_BYTES, OBSERVER, OWNER, Observation, PREFIX,
    PlacementDisposition, PlacementHeader, RemoteObservation, SelectedAdmission,
    admitted_chat_inputs_at_state, observe_eligibility, owned_body, selected_admission,
    unavailable, verified_fact, verify_header, verify_live_grant, verify_observation_at_state,
};
use crate::commands::{DaemonStateRow, read_daemon_state_conn};
use crate::objects::read_verified_evidence_bytes_bounded;
use crate::provider_probes::remote_endpoint;
use crate::{
    AdmissionCommit, AdmissionUnit, BrokerEvaluation, BudgetAccountCharge,
    BudgetReservationRequest, CallerAuthority, ConfiguredProviderProfile, PreparedProviderProbe,
    PricingCheckStatus, StoreConfig, StoreError, UnleashStore, WriteCriticality,
};

/// Méthode de placement retenue pour une sonde de génération.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementMethod {
    /// Processus local géré par Unleash, sans sortie réseau.
    ManagedProcessNoEgress,
    /// Destination distante déjà autorisée, au transport épinglé.
    ApprovedRemoteEndpoint,
    /// Processus loopback géré par l'utilisateur vérifié par pair OS et `/api/show` passif.
    UserManagedLocalOsPeerAndShowV1,
}

/// État vérifié d'un placement ; seul un état vérifié est jamais engagé.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementState {
    /// Chaque champ de la preuve a été recoupé avec l'état durable.
    Verified,
    /// Un placement inconnu est refusé, quelle que soit la localité demandée.
    Unknown,
}

/// TLS obligatoire pour une destination distante.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteTlsPolicy {
    /// Seul `https` est admis ; HTTP reste réservé au loopback qualifié.
    HttpsRequired,
}

/// Proxy admis entre le daemon et la destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteProxyPolicy {
    /// Aucun proxy, implicite ou configuré : la connexion est directe.
    None,
}

/// Redirections admises par le transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteRedirectPolicy {
    /// Aucune redirection n'est suivie ; une réponse 3xx laisse l'issue inconnue.
    #[serde(rename = "none")]
    Refused,
}

/// Politique de transport que la preuve épingle et que le client du transport réalise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacementVerification {
    /// Validation TLS exigée.
    pub tls: RemoteTlsPolicy,
    /// Proxy admis.
    pub proxy: RemoteProxyPolicy,
    /// Redirections admises.
    pub redirects: RemoteRedirectPolicy,
}

/// La seule politique de transport admise pour un placement distant approuvé.
pub(super) const PINNED_TRANSPORT: PlacementVerification = PlacementVerification {
    tls: RemoteTlsPolicy::HttpsRequired,
    proxy: RemoteProxyPolicy::None,
    redirects: RemoteRedirectPolicy::Refused,
};

/// Ce qu'une preuve de placement ne démontre pas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementLimit {
    /// La localité physique du serveur distant n'est pas observée par le daemon.
    PhysicalLocalityUnverified,
    /// Les relais situés derrière la destination autorisée ne sont pas observés.
    UpstreamRelaysUnverified,
    /// La révocation en ligne du certificat distant n'est pas observée par le transport.
    RevocationUnobserved,
    /// L'isolation entre processus d'un même compte OS n'est pas prouvée (`local-models.md`).
    SameUidProcessIsolationUnverified,
    /// L'absence d'intermédiaire sur boucle locale au sein du même compte OS reste non exclue.
    LoopbackIntermediaryNotExcluded,
    /// Une observation passive bornée n'établit pas l'absence future de fuite après le contrôle.
    PostObservationLeakageUnverified,
}

/// Limites explicites portées par toute preuve de placement distant approuvé.
pub(crate) const LIMITS: [PlacementLimit; 3] = [
    PlacementLimit::PhysicalLocalityUnverified,
    PlacementLimit::UpstreamRelaysUnverified,
    PlacementLimit::RevocationUnobserved,
];

/// Limites explicites portées par toute preuve de placement local géré par l'utilisateur.
pub(crate) const USER_MANAGED_LOCAL_LIMITS: [PlacementLimit; 3] = [
    PlacementLimit::SameUidProcessIsolationUnverified,
    PlacementLimit::LoopbackIntermediaryNotExcluded,
    PlacementLimit::PostObservationLeakageUnverified,
];

/// Preuve de placement d'une sonde de génération, lue par le writer dans son objet publié.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InferencePlacementEvidence {
    /// Méthode de placement retenue.
    pub method: PlacementMethod,
    /// Destination exacte autorisée : endpoint normalisé du profil versionné.
    pub destination: String,
    /// Hôte autorisé.
    pub host: String,
    /// Port autorisé.
    pub port: u16,
    /// Route native canonique contactée.
    pub route: String,
    /// Dialecte qualifié.
    pub dialect: RemoteProbeDialect,
    /// Politique de transport vérifiée.
    pub verification: PlacementVerification,
    /// État vérifié.
    pub state: PlacementState,
    /// Ce que cette preuve ne démontre pas.
    pub limits: Vec<PlacementLimit>,
    /// Instant de la décision.
    pub observed_at_ms: TimestampMs,
    /// Échéance de la preuve.
    pub valid_until_ms: TimestampMs,
}

/// Liaison de transport retenue pour une sonde distante admise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteProbeTransport {
    /// Empreinte de la requête native, liée au placement et à l'admission durables.
    pub request_digest: Sha256Digest,
    /// Empreinte de la configuration exacte du profil.
    pub profile_digest: Sha256Digest,
    /// Délai de connexion retenu, en millisecondes.
    pub connect_ms: u64,
    /// Délai de l'échange entier retenu, en millisecondes.
    pub total_ms: u64,
    /// Route native canonique.
    pub route: String,
    /// Dialecte qualifié.
    pub dialect: RemoteProbeDialect,
    /// Référence opaque du secret, ou `None` en mode `self_hosted_private` sans secret (mTLS).
    pub secret_ref: Option<SecretRef>,
    /// Nom d'en-tête personnalisé si `ProviderAuthentication::CustomHeader` est configuré.
    pub custom_auth_header: Option<String>,
    /// Force `Authorization: Bearer` (ex. Vertex AI `OAuth2` sur `GoogleGeminiNative`, `CDX-UNL-020`).
    pub use_bearer_auth: bool,
    /// Configuration TLS/mTLS optionnelle du profil (CA privée PEM et identité client, `CDX-UNL-020`).
    pub tls: Option<ProviderTlsConfig>,
    /// En-têtes HTTP non-secrets optionnels déclarés sur le profil validé (`CDX-UNL-020`).
    pub extra_headers: BTreeMap<String, String>,
    /// Classe de placement effective du profil (`CDX-UNL-020`).
    pub placement: PlacementClass,
}

/// Entrées validées d'une sonde distante admise, portées par la place d'exécution.
pub struct AdmittedRemoteProbeInputs {
    /// Contexte de préparation durable dont le corps est issu.
    pub probe: PreparedProviderProbe,
    /// Octets canoniques du corps natif du dialecte.
    pub body: Vec<u8>,
    /// Octets canoniques de la preuve de placement retenue lors de l'admission.
    pub placement: Vec<u8>,
    /// Coordonnées et preuves sélectionnées qui bornent la préparation du transport.
    pub transport_placement: RemoteProbePlacement,
    /// Liaison exacte du transport à engager sur le marqueur de dispatch.
    pub transport: RemoteProbeTransport,
}

impl std::fmt::Debug for AdmittedRemoteProbeInputs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdmittedRemoteProbeInputs")
            .field("probe", &self.probe)
            .finish_non_exhaustive()
    }
}

/// Admission durable d'une sonde distante et entrées figées que détient son exécuteur.
pub struct RemoteGenerationAdmission {
    /// Engagement : bail, réservation de place et de budget, curseur d'observation.
    pub commit: Box<AdmissionCommit>,
    /// Relecture validée du corps et du placement distants.
    pub inputs: AdmittedRemoteProbeInputs,
}

impl std::fmt::Debug for RemoteGenerationAdmission {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteGenerationAdmission")
            .field("unit", &self.commit.unit)
            .field("reservation_id", &self.commit.reservation_id)
            .finish_non_exhaustive()
    }
}

/// Placement distant approuvé rendu et engagé par le writer pour une sonde.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePlacementDecision {
    /// Identifiant de la preuve de placement engagée.
    pub evidence_id: Uuid,
    /// Empreinte de l'objet de preuve publié.
    pub evidence_digest: Sha256Digest,
    /// Destination exacte autorisée.
    pub destination: String,
    /// Évaluation du courtier encore pendante pour cette sonde.
    pub evaluation: BrokerEvaluation,
}

/// Transport distant qualifié d'un profil pour une localité demandée.
pub(crate) struct RemoteQualification {
    /// Dialecte qualifié déclaré par le profil.
    pub(crate) dialect: RemoteProbeDialect,
    /// Destination normalisée du profil versionné.
    pub(crate) destination: ProviderEndpointDestination,
    /// Route native canonique.
    pub(crate) route: String,
    /// Référence opaque du secret du profil, ou `None` en mode `self_hosted_private` (mTLS).
    pub(crate) secret_ref: Option<SecretRef>,
    /// Nom d'en-tête HTTP d'authentification personnalisé si déclaré.
    pub(crate) custom_auth_header: Option<String>,
    /// Force `Authorization: Bearer` (ex. Vertex AI `OAuth2` sur `GoogleGeminiNative`).
    pub(crate) use_bearer_auth: bool,
    /// Configuration TLS/mTLS optionnelle du profil.
    pub(crate) tls: Option<ProviderTlsConfig>,
    /// En-têtes HTTP non-secrets optionnels du profil.
    pub(crate) extra_headers: BTreeMap<String, String>,
    /// Classe de placement effective du profil.
    pub(crate) placement: PlacementClass,
}

/// Transport distant qualifié d'un profil pour une localité demandée, s'il en existe un.
///
/// Exige `approved_remote` demandé et déclaré, un serveur géré par l'utilisateur, un dialecte
/// qualifié, une route HTTPS dérivable et une référence de secret : les endpoints non loopback
/// suivent authentification et TLS qualifiés.
pub(crate) fn qualification(
    profile: &ConfiguredProviderProfile,
    requested: DataLocality,
) -> Option<RemoteQualification> {
    let payload = &profile.configuration.payload;
    if requested != DataLocality::ApprovedRemote
        || payload.locality() != DataLocality::ApprovedRemote
        || payload.server_management() != ProviderServerManagement::UserManaged
    {
        return None;
    }
    let dialect = RemoteProbeDialect::qualified(payload.dialect())?;
    let placement = payload.effective_placement_class();
    let (secret_ref, custom_auth_header, use_bearer_auth) = match payload.auth() {
        ProviderAuthentication::None
            if placement == PlacementClass::SelfHostedPrivate
                && !payload.provider_kind().is_external_cloud_provider() =>
        {
            (None, None, false)
        }
        ProviderAuthentication::SecretRef { secret_ref } => (
            Some(secret_ref.clone()),
            None,
            dialect == RemoteProbeDialect::GoogleGeminiNative
                && payload.provider_kind() == ProviderKind::GoogleVertex,
        ),
        ProviderAuthentication::CustomHeader {
            header_name,
            secret_ref,
        } => (Some(secret_ref.clone()), Some(header_name.clone()), false),
        _ => return None,
    };
    let destination = payload.endpoint_destination().ok()?;
    let route = destination.remote_dialect_endpoint_for_model(dialect, payload.model())?;
    Some(RemoteQualification {
        dialect,
        destination,
        route,
        secret_ref,
        custom_auth_header,
        use_bearer_auth,
        tls: payload.tls().filter(|cfg| !cfg.is_empty()).cloned(),
        extra_headers: payload.extra_headers().clone(),
        placement,
    })
}

/// Vérifie un placement distant approuvé champ par champ : profil, contexte figé, politique de
/// transport épinglée et mandat qui autorise la destination.
pub(super) fn verify(
    tx: &Transaction<'_>,
    record: &PreparedProviderProbe,
    profile: &ConfiguredProviderProfile,
    fact: &RemoteObservation,
) -> Result<(), StoreError> {
    let context = &record.context;
    let qualification = qualification(profile, context.preparation.locality)
        .ok_or_else(|| unavailable("transport distant non qualifié pour ce profil"))?;
    let frozen = remote_endpoint(tx, &context.preparation)?;
    if fact.method != PlacementMethod::ApprovedRemoteEndpoint
        || fact.dialect != qualification.dialect
        || fact.host != qualification.destination.host()
        || fact.port != qualification.destination.port()
        || fact.route != qualification.route
        || fact.transport != PINNED_TRANSPORT
        || fact.state != PlacementState::Verified
        || fact.limits != LIMITS
        || frozen != context.remote_endpoint
        || context.preparation.secret_refs.as_slice() != qualification.secret_ref.as_slice()
    {
        return Err(unavailable(
            "placement distant approuvé divergent ou non vérifié",
        ));
    }
    // Le mandat nommé par la préparation est celui qui a autorisé cette destination ;
    // `verify_live_grant` recoupe à chaque étape qu'un mandat actif lie toujours le profil exact.
    let reference: ReceiptId = context
        .preparation
        .mandate_ref
        .parse()
        .map_err(|_| unavailable("mandat du placement distant illisible"))?;
    if crate::provider_probe_mandates::stored_digest(tx, reference)? != Some(fact.mandate_digest) {
        return Err(unavailable("mandat du placement distant divergent"));
    }
    Ok(())
}

/// Décision distante déjà engagée pour une sonde qui attend encore son placement.
struct Engaged {
    evidence_id: Uuid,
    evidence_digest: Sha256Digest,
    destination: String,
    evaluation: BrokerEvaluation,
}

enum PendingDecision {
    None,
    Engaged(Box<Engaged>),
    Waiting {
        fact: Box<RemoteObservation>,
        evaluation: BrokerEvaluation,
    },
}

/// Motif d'attente d'une sonde dont le transport n'est pas encore placé.
fn waiting_for_placement(
    tx: &Transaction<'_>,
    record: &PreparedProviderProbe,
) -> Result<bool, StoreError> {
    let context = &record.context;
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM provider_probes p JOIN actions a ON a.action_id=?1
         WHERE p.probe_id=?2 AND p.state='queued' AND p.wait_reason=?3 AND p.fence=0
           AND a.state='authorizing' AND a.fence=0)",
        params![
            context.action_id.to_string(),
            context.probe_id.to_string(),
            crate::provider_probes::WAIT_FOR_PLACEMENT
        ],
        |row| row.get(0),
    )?)
}

/// Sonde encore en file sous une action pendante ; `None` dès qu'elle est admise ou terminée.
fn queued(tx: &Transaction<'_>, record: &PreparedProviderProbe) -> Result<bool, StoreError> {
    let context = &record.context;
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM provider_probes p JOIN actions a ON a.action_id=?1
         WHERE p.probe_id=?2 AND p.state='queued' AND p.fence=0
           AND a.state='authorizing' AND a.fence=0)",
        params![context.action_id.to_string(), context.probe_id.to_string()],
        |row| row.get(0),
    )?)
}

/// Relit la décision distante déjà engagée pour cette action, si elle existe et se vérifie.
fn engaged(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    record: &PreparedProviderProbe,
    profile: &ConfiguredProviderProfile,
    config: &StoreConfig,
) -> Result<Option<Engaged>, StoreError> {
    let context = &record.context;
    let known: Option<(String, String)> = tx
        .query_row(
            "SELECT evidence_id,object_hash FROM evidence
             WHERE action_id=?1 AND producer_id=?2 AND snapshot_ref GLOB (?3 || '*')",
            params![context.action_id.to_string(), OBSERVER, PREFIX],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((evidence_id, object_hash)) = known else {
        return Ok(None);
    };
    let hash: Sha256Digest = object_hash.parse()?;
    let bytes = read_verified_evidence_bytes_bounded(tx, config, hash, MAX_PLACEMENT_BYTES)?;
    let fact: Observation = serde_json::from_slice(&bytes)?;
    let Observation::Remote(remote_fact) = &fact else {
        return Err(unavailable(
            "placement déjà attribué à une autre méthode de placement",
        ));
    };
    verify_header(
        tx,
        now,
        record,
        profile,
        &remote_fact.header,
        ActionState::Authorizing,
    )?;
    verify(tx, record, profile, remote_fact)?;
    // Rejeu après contention : réobserve l'éligibilité si la capacité est désormais libre.
    let pool = crate::budgets::tx_global_execution_pool_id(tx)?
        .ok_or_else(|| unavailable("pool exécution absent avant admission génération"))?;
    let snapshot = crate::admission::read_snapshot(tx, config, pool, now)?;
    observe_eligibility(
        tx,
        config,
        now,
        profile,
        fact.server_key()?,
        (&fact, hash),
        &snapshot,
    )?;
    Ok(Some(Engaged {
        evidence_id: evidence_id
            .parse()
            .map_err(|_| unavailable("identité du placement illisible"))?,
        evidence_digest: hash,
        destination: remote_fact.header.destination.clone(),
        evaluation: pending_evaluation(tx, daemon, record)?,
    }))
}

fn refresh_budget_waiting_remote_probes(
    tx: &Transaction<'_>,
    config: &StoreConfig,
) -> Result<(), StoreError> {
    let budget_waiting: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT probe_id FROM provider_probes
             WHERE state='queued' AND wait_reason IN ('provider_probe_budget_exhausted','provider_probe_budget_missing') AND fence=0",
        )?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for probe_str in budget_waiting {
        if let Ok(pid) = probe_str.parse::<ProviderProbeId>()
            && let Some(record) = crate::provider_probes::read_context(tx, pid)?
            && record.context.remote_endpoint.is_some()
            && let Ok(worst_case) = crate::provider_probes::remote_probe_worst_case_micros(
                tx,
                config,
                &record.context.preparation,
            )
            && crate::provider_probes::ensure_remote_probe_budget_available_tx(
                tx,
                &record.context.profile.provider_id,
                record.context.project_id,
                worst_case,
            )
            .is_ok()
        {
            tx.execute(
                "UPDATE provider_probes SET wait_reason=NULL, revision=revision+1
                 WHERE probe_id=?1 AND state='queued' AND wait_reason IN ('provider_probe_budget_exhausted','provider_probe_budget_missing') AND fence=0",
                [&probe_str],
            )?;
        }
    }
    Ok(())
}

/// Réobserve l'éligibilité des sondes distantes déjà placées et bloquées par capacité dès qu'une
/// place de génération est libérée, afin qu'aucune sonde en file ne reste orpheline.
pub(crate) fn refresh_waiting_remote_probes(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
) -> Result<(), StoreError> {
    if config.clock_uncertain.load(Ordering::Acquire) {
        return Ok(());
    }
    let Some(pool) = crate::budgets::tx_global_execution_pool_id(tx)? else {
        return Ok(());
    };
    refresh_budget_waiting_remote_probes(tx, config)?;
    let snapshot = crate::admission::read_snapshot(tx, config, pool, now)?;
    let daemon = read_daemon_state_conn(tx)?;
    for candidate in &snapshot.queued {
        if candidate.eligibility_evidence.is_some() {
            continue;
        }
        let AdmissionUnit::Probe(probe_id) = candidate.unit else {
            continue;
        };
        let Some(record) = crate::provider_probes::read_context(tx, probe_id)? else {
            continue;
        };
        if !queued(tx, &record)? {
            continue;
        }
        let Some(object_hash): Option<String> = tx
            .query_row(
                "SELECT object_hash FROM evidence
                 WHERE action_id=?1 AND producer_id=?2 AND snapshot_ref GLOB (?3 || '*')",
                params![record.context.action_id.to_string(), OBSERVER, PREFIX],
                |row| row.get(0),
            )
            .optional()?
        else {
            continue;
        };
        let Ok(hash) = object_hash.parse::<Sha256Digest>() else {
            continue;
        };
        let Ok(profile) = verify_live_grant(tx, &daemon, now, &record) else {
            continue;
        };
        let Ok(bytes) = read_verified_evidence_bytes_bounded(tx, config, hash, MAX_PLACEMENT_BYTES)
        else {
            continue;
        };
        let Ok(fact) = serde_json::from_slice::<Observation>(&bytes) else {
            continue;
        };
        let valid = match &fact {
            Observation::Remote(remote_fact) if record.context.remote_endpoint.is_some() => {
                verify_header(
                    tx,
                    now,
                    &record,
                    &profile,
                    &remote_fact.header,
                    ActionState::Authorizing,
                )
                .is_ok()
                    && verify(tx, &record, &profile, remote_fact).is_ok()
            }
            Observation::UserManagedLocal(local_fact)
                if record.context.remote_endpoint.is_none() =>
            {
                verify_header(
                    tx,
                    now,
                    &record,
                    &profile,
                    &local_fact.header,
                    ActionState::Authorizing,
                )
                .is_ok()
                    && super::user_managed_local::verify(tx, config, &record, &profile, local_fact)
                        .is_ok()
            }
            _ => false,
        };
        if !valid {
            continue;
        }
        let Ok(server) = fact.server_key() else {
            continue;
        };
        observe_eligibility(tx, config, now, &profile, server, (&fact, hash), &snapshot)?;
    }
    Ok(())
}

fn pending_decision(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    record: &PreparedProviderProbe,
    config: &StoreConfig,
) -> Result<PendingDecision, StoreError> {
    // Admise, dispatchée ou terminée : aucune décision, et aucune relance d'un placement engagé.
    if !queued(tx, record)? {
        return Ok(PendingDecision::None);
    }
    let resolved = verify_live_generation(tx, daemon, now, command, caller, record)?;
    let profile = &resolved.profile;
    let context = &record.context;
    let Some(qualification) = qualification(profile, context.preparation.locality) else {
        // Aucun transport distant qualifié pour ce profil : la sonde attend, sans contexte.
        return Ok(PendingDecision::None);
    };
    // Rejeu : la décision déjà engagée, revérifiée, est restituée à l'identique.
    if let Some(engaged) = engaged(tx, daemon, now, record, profile, config)? {
        return Ok(PendingDecision::Engaged(Box::new(engaged)));
    }
    if !waiting_for_placement(tx, record)? {
        return Ok(PendingDecision::None);
    }
    Ok(PendingDecision::Waiting {
        fact: Box::new(RemoteObservation {
            method: PlacementMethod::ApprovedRemoteEndpoint,
            header: PlacementHeader {
                schema_version: 1,
                probe_id: context.probe_id,
                action_id: context.action_id,
                context_digest: record.context_digest,
                request_manifest_hash: canonical_sha256(&record.request_manifest()?)?,
                profile_configuration_digest: profile.configuration_digest,
                model_id: context.preparation.resolved_model_id.clone(),
                destination: qualification.destination.normalized_endpoint().to_owned(),
                observed_at_ms: now,
                valid_until_ms: context.deadline,
            },
            host: qualification.destination.host().to_owned(),
            port: qualification.destination.port(),
            route: qualification.route.clone(),
            dialect: qualification.dialect,
            transport: PINNED_TRANSPORT,
            mandate_digest: resolved.grant.mandate_digest,
            state: PlacementState::Verified,
            limits: LIMITS.to_vec(),
        }),
        evaluation: pending_evaluation(tx, daemon, record)?,
    })
}

/// Relit les entrées admises d'une sonde distante à l'état d'action demandé.
pub(in crate::provider_probe_generation) fn admitted_remote_inputs_at_state(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    admission: &AdmissionCommit,
    state: ActionState,
) -> Result<AdmittedRemoteProbeInputs, StoreError> {
    let unavailable = || unavailable("préparation distante de génération indisponible");
    let AdmissionUnit::Probe(probe_id) = admission.unit else {
        return Err(unavailable());
    };
    let selected: SelectedAdmission = selected_admission(tx, config, now, probe_id, admission)?;
    let probe = selected.probe;
    let context = &probe.context;
    let profile = &selected.profile;
    let qualification =
        qualification(profile, context.preparation.locality).ok_or_else(unavailable)?;
    if context.preparation.secret_refs.as_slice() != qualification.secret_ref.as_slice() {
        return Err(unavailable());
    }
    let daemon = read_daemon_state_conn(tx)?;
    let (fact, proof_hash) = verified_fact(tx, config, &probe, selected.eligible, now)?;
    let Observation::Remote(remote_fact) = &fact else {
        return Err(unavailable());
    };
    verify_observation_at_state(tx, config, &daemon, now, &probe, profile, &fact, state)?;
    let preparation = &context.preparation;
    let body = owned_body(
        tx,
        config,
        &probe,
        &remote_probe_body_with_thinking(
            qualification.dialect,
            &preparation.resolved_model_id,
            FIXTURE_PROMPT,
            preparation.limits.max_output_tokens,
            profile.configuration.payload.enable_thinking(),
        ),
    )?;
    let total_ms = preparation.limits.timeout_ms;
    let connect_ms = profile
        .configuration
        .payload
        .limits()
        .connect_timeout_ms
        .min(total_ms);
    let request_digest = RemoteProbeRequestBinding {
        dialect: qualification.dialect,
        endpoint: &qualification.route,
        host: qualification.destination.host(),
        port: qualification.destination.port(),
        profile_id: &preparation.requested_profile_id,
        profile_version: preparation.requested_profile_version,
        profile_digest: profile.configuration_digest,
        connect_ms,
        total_ms,
        body_digest: probe.payload_digest(),
        secret_ref_digest: qualification
            .secret_ref
            .as_ref()
            .map(|r| Sha256Digest::from_bytes(r.as_opaque_str().as_bytes())),
    }
    .digest()
    .map_err(|_| unavailable())?;
    let transport_placement = RemoteProbePlacement {
        endpoint: qualification.route.clone(),
        host: qualification.destination.host().to_owned(),
        port: qualification.destination.port(),
        evidence_digest: proof_hash,
        admission_digest: selected.admission_digest,
        valid_until_ms: selected.valid_until.min(remote_fact.header.valid_until_ms),
    };
    let transport = RemoteProbeTransport {
        request_digest: admitted_remote_probe_digest(request_digest, &transport_placement)
            .map_err(|_| unavailable())?,
        profile_digest: profile.configuration_digest,
        connect_ms,
        total_ms,
        route: qualification.route.clone(),
        dialect: qualification.dialect,
        secret_ref: qualification.secret_ref.clone(),
        custom_auth_header: qualification.custom_auth_header,
        use_bearer_auth: qualification.use_bearer_auth,
        tls: qualification.tls,
        extra_headers: qualification.extra_headers,
        placement: qualification.placement,
    };
    Ok(AdmittedRemoteProbeInputs {
        probe,
        body,
        placement: canonicalize_to_vec(remote_fact)?,
        transport_placement,
        transport,
    })
}

/// Entrées de génération admises, selon la méthode de placement de la sonde.
pub(in crate::provider_probe_generation) fn admitted_generation_at_state(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    admission: &AdmissionCommit,
    state: ActionState,
) -> Result<AdmittedGeneration, StoreError> {
    let AdmissionUnit::Probe(probe) = admission.unit else {
        return Err(unavailable("préparation native de génération indisponible"));
    };
    let remote = crate::provider_probes::read_context(tx, probe)?
        .is_some_and(|record| record.context.remote_endpoint.is_some());
    if remote {
        Ok(AdmittedGeneration::Remote(Box::new(
            admitted_remote_inputs_at_state(tx, config, now, admission, state)?,
        )))
    } else {
        Ok(AdmittedGeneration::Managed(Box::new(
            admitted_chat_inputs_at_state(tx, config, now, admission, true, state)?,
        )))
    }
}

impl UnleashStore {
    /// Rend et engage, dans le writer, la décision de placement distant approuvé d'une sonde
    /// qui attend son placement. Aucun client ne fournit la décision : elle est déduite du
    /// profil versionné, du mandat actif et du contexte figé, puis publiée comme preuve.
    ///
    /// Une sonde qui n'attend plus, ou dont le profil n'a pas de transport distant qualifié,
    /// ne reçoit aucune décision et reste sans contexte. Un rejeu restitue la décision engagée.
    ///
    /// # Errors
    /// Refuse un mandat révoqué ou expiré, un contexte modifié, une preuve divergente ou une
    /// horloge incertaine.
    pub fn decide_remote_provider_generation_placement(
        &self,
        command: &CommandEnvelope,
        caller: &CallerAuthority,
    ) -> Result<Option<RemotePlacementDecision>, StoreError> {
        crate::provider_profile_validation::validate_envelope_identity(command, caller)?;
        let request = command.clone();
        let actor = caller.clone();
        let config = self.config().clone();
        let pending = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            if config.clock_uncertain.load(Ordering::Acquire) {
                return Err(unavailable("horloge du placement incertaine"));
            }
            let daemon = read_daemon_state_conn(tx)?;
            let record = read_bound_record(tx, &daemon, &request, &actor)?;
            pending_decision(tx, &daemon, now, &request, &actor, &record, &config)
        })?;
        match pending {
            PendingDecision::None => Ok(None),
            PendingDecision::Engaged(engaged) => Ok(Some(RemotePlacementDecision {
                evidence_id: engaged.evidence_id,
                evidence_digest: engaged.evidence_digest,
                destination: engaged.destination,
                evaluation: engaged.evaluation,
            })),
            PendingDecision::Waiting { fact, evaluation } => {
                let destination = fact.header.destination.clone();
                let owner = self.config().id_generator.new_uuid().to_string();
                let candidate = publish_candidate(
                    self,
                    OWNER,
                    &owner,
                    FIELD,
                    &serde_json::to_value(Observation::Remote(*fact))?,
                )?;
                let evidence_digest = candidate.hash;
                let committed = self.record_provider_generation_placement(
                    command,
                    caller,
                    candidate.reference.clone(),
                    PlacementDisposition::Schedulable,
                );
                retire_candidates(self, &[candidate]);
                committed.map(|evidence_id| {
                    Some(RemotePlacementDecision {
                        evidence_id,
                        evidence_digest,
                        destination,
                        evaluation,
                    })
                })
            }
        }
    }

    /// Preuve de placement engagée pour une sonde, lue par le writer dans son objet publié.
    ///
    /// # Errors
    /// Refuse une preuve absente du stockage, illisible ou non canonique.
    pub fn read_remote_placement_evidence(
        &self,
        probe: ProviderProbeId,
    ) -> Result<Option<InferencePlacementEvidence>, StoreError> {
        let config = self.config().clone();
        self.read_snapshot(move |conn, _| {
            let hash: Option<String> = conn
                .query_row(
                    "SELECT e.object_hash FROM evidence e
                     JOIN provider_probe_contexts c ON c.action_id=e.action_id
                     JOIN principals s ON s.principal_id=e.producer_id
                     JOIN object_references r ON r.owner_kind='provider_probe' AND r.owner_id=c.probe_id
                      AND r.object_hash=e.object_hash AND r.source_field=?2 AND r.state='live'
                     WHERE c.probe_id=?1 AND e.producer_id=?3 AND e.kind='observation'
                       AND e.schema_version=1 AND e.availability='available'
                       AND s.principal_kind='system' AND s.actor_id=s.principal_id
                       AND s.state='active' AND e.snapshot_ref GLOB (?4 || '*')",
                    params![probe.to_string(), FIELD, OBSERVER, PREFIX],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(hash) = hash else {
                return Ok(None);
            };
            let bytes = read_verified_evidence_bytes_bounded(
                conn,
                &config,
                hash.parse()?,
                MAX_PLACEMENT_BYTES,
            )?;
            let fact: Observation = serde_json::from_slice(&bytes)?;
            let Observation::Remote(fact) = fact else {
                return Ok(None);
            };
            Ok(Some(InferencePlacementEvidence {
                method: PlacementMethod::ApprovedRemoteEndpoint,
                destination: fact.header.destination,
                host: fact.host,
                port: fact.port,
                route: fact.route,
                dialect: fact.dialect,
                verification: fact.transport,
                state: fact.state,
                limits: fact.limits,
                observed_at_ms: fact.header.observed_at_ms,
                valid_until_ms: fact.header.valid_until_ms,
            }))
        })
    }

    /// Proposition de budget exacte d'une sonde tarifiée : tarif et requête figés, une charge
    /// du montant maximal sur chaque compte applicable. Le writer la revalide et la réserve
    /// avec la place, dans la même transaction d'admission, avant tout réseau.
    ///
    /// # Errors
    /// Refuse un contexte de sonde illisible ou une tarification distante inconnue ou périmée.
    pub fn provider_probe_budget_proposal(
        &self,
        probe: ProviderProbeId,
    ) -> Result<Option<BudgetReservationRequest>, StoreError> {
        let config = self.config().clone();
        self.read_snapshot(move |conn, _| {
            let Some(record) = crate::provider_probes::read_context(conn, probe)? else {
                return Ok(None);
            };
            let context = &record.context;
            if context.profile.declared_locality == DataLocality::LocalOnly {
                return Ok(None);
            }
            let pricing_status = crate::provider_probes::remote_pricing_status(
                conn,
                &config,
                &context.preparation,
                context.deadline.as_i64(),
            )?;
            match pricing_status {
                PricingCheckStatus::Valid => {}
                PricingCheckStatus::Missing => {
                    return Err(StoreError::PricingUnknown {
                        model_id: context.preparation.resolved_model_id.clone(),
                    });
                }
                PricingCheckStatus::Stale { .. } => {
                    return Err(StoreError::PricingStale {
                        pricing_version: context.profile.pricing_version.clone(),
                    });
                }
            }
            let mut statement = conn.prepare(
                "SELECT account_id,scope_type FROM budget_accounts WHERE currency='USD'
                 AND (scope_type='global' OR scope_type='project' AND scope_id=?1
                      OR scope_type='provider' AND scope_id=?2)",
            )?;
            let rows = statement
                .query_map(
                    params![
                        context.project_id.map(|id| id.to_string()),
                        context.profile.provider_id
                    ],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )?
                .collect::<Result<Vec<_>, _>>()?;
            // Sans les comptes obligatoires, aucune proposition n'est admissible : la sonde attend.
            if !rows.iter().any(|(_, scope)| scope == "global")
                || (context.project_id.is_some()
                    && !rows.iter().any(|(_, scope)| scope == "project"))
            {
                return Ok(None);
            }
            let max_micros = crate::provider_probes::remote_probe_worst_case_micros(
                conn,
                &config,
                &context.preparation,
            )?;
            if max_micros > context.preparation.limits.max_cost_usd_micros {
                return Err(StoreError::InvalidArgument {
                    reason: Some(unleash_protocol::ReasonCode::BudgetExhausted),
                    message: format!(
                        "borne maximale calculée ({} micro-USD) supérieure à l'enveloppe ({} micro-USD)",
                        max_micros.as_u64(),
                        context.preparation.limits.max_cost_usd_micros.as_u64()
                    ),
                });
            }
            let charges = rows
                .into_iter()
                .map(|(account_id, _)| {
                    let account_id =
                        account_id
                            .parse()
                            .map_err(|_| StoreError::InvalidArgument {
                                reason: None,
                                message: "compte budgétaire du probe illisible".to_owned(),
                            })?;
                    Ok(BudgetAccountCharge {
                        account_id,
                        max_micros,
                    })
                })
                .collect::<Result<Vec<_>, StoreError>>()?;
            Ok(Some(BudgetReservationRequest {
                action_id: context.action_id,
                model_id: context.preparation.resolved_model_id.clone(),
                pricing_version: context.profile.pricing_version.clone(),
                pricing_status,
                max_request_hash: record.payload_digest(),
                charges,
            }))
        })
    }

    /// Relit les entrées admises d'une sonde distante dans un même snapshot du writer.
    ///
    /// Le consommateur doit obtenir sa propre autorisation de dispatch.
    ///
    /// # Errors
    /// Refuse une admission périmée, un placement divergent ou un corps non canonique.
    pub fn read_admitted_remote_probe(
        &self,
        admission: &AdmissionCommit,
    ) -> Result<AdmittedRemoteProbeInputs, StoreError> {
        let admission = admission.clone();
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            admitted_remote_inputs_at_state(tx, &config, now, &admission, ActionState::Authorizing)
        })
    }
}
