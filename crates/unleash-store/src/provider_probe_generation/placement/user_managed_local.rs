// SPDX-License-Identifier: Apache-2.0
//! Preuve locale `user_managed + local_only + ollama_chat` (REQ-MODEL-015).
//!
//! Un endpoint loopback ou `localhost` ne prouve jamais à lui seul la localité. Cette voie
//! exige l'observation OS du propriétaire exact de la socket d'écoute, son appartenance au même
//! utilisateur effectif que le daemon, un binaire Ollama autorisé dans la liste blanche fermée
//! et une vérification passive `POST /api/show` sans redirection ni offload `remote_*`.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, atomic::Ordering};

use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use unleash_domain::{
    ActionId, ActionState, DataLocality, ProviderProbeId, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, ProviderDialectKind, ProviderServerManagement, canonical_sha256,
    canonicalize_to_vec,
};
use uuid::Uuid;

use super::super::authorizing::{read_bound_record, verify_live_generation};
use super::super::{publish_candidate, retire_candidates};
use super::admission_handoff::pending_evaluation;
use super::remote::USER_MANAGED_LOCAL_LIMITS;
use super::{
    FIELD, MAX_PLACEMENT_BYTES, ManagedGenerationAdmission, OBSERVER, OWNER, Observation, PREFIX,
    PlacementDisposition, PlacementHeader, PlacementLimit, PlacementMethod, PlacementState,
    admitted_chat_inputs, observe_eligibility, read_daemon_state_conn, take, take_optional,
    unavailable, verify_header,
};
use crate::commands::DaemonStateRow;
use crate::objects::read_verified_evidence_bytes_bounded;
use crate::provider_probe_generation::disposition::OriginalGenerationAdmission;
use crate::{
    AdmissionDecision, AdmissionOutcome, BrokerEvaluation, CallerAuthority,
    ConfiguredProviderProfile, PreparedProviderProbe, ProviderServiceProcessIdentity, StoreConfig,
    StoreError, UnleashStore, WriteCriticality,
};

/// Liste blanche stricte des noms de binaire canoniques reconnus comme serveur Ollama local.
pub const USER_MANAGED_LOCAL_ALLOWLISTED_BINARIES: [&str; 3] =
    ["ollama", "ollama-runner", "ollama.exe"];

/// Indique si un nom de fichier canonique d'exécutable appartient à la liste blanche Ollama locale.
#[must_use]
pub fn is_allowlisted_ollama_executable_basename(basename: &str) -> bool {
    USER_MANAGED_LOCAL_ALLOWLISTED_BINARIES.contains(&basename)
}

/// Résultat fermé de la vérification passive `POST /api/show` soumis à l'adoption durable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserManagedLocalShowEvidence {
    /// Route `/api/show` interrogée sur l'origine configurée.
    pub show_endpoint: String,
    /// Empreinte SHA-256 du JSON complet retourné par `/api/show` (sans `remote_host`/`remote_model`).
    pub response_digest: Sha256Digest,
}

/// Observation OS brute du pair loopback local transmise par le contrôleur du daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserManagedLocalPeerObservation {
    /// Adresse numérique loopback effectivement vérifiée.
    pub endpoint: SocketAddr,
    /// Identité OS complète du processus propriétaire de la socket.
    pub process: ProviderServiceProcessIdentity,
    /// Backend OS utilisé pour l'observation (`linux_procfs` ou `macos_proc_pidinfo`).
    pub identity_backend: String,
    /// Nom canonique de l'exécutable du processus écoutant sur la boucle locale.
    pub executable_basename: String,
    /// Empreinte optionnelle du binaire exécutable, si observée.
    pub executable_digest: Option<Sha256Digest>,
    /// Date locale d'observation OS.
    pub observed_at_ms: TimestampMs,
}

/// Preuve durable relue d'un placement `user_managed + local_only + ollama_chat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserManagedLocalPlacementEvidence {
    /// Méthode exacte de placement retenue.
    pub method: PlacementMethod,
    /// Destination normalisée du profil versionné.
    pub destination: String,
    /// Adresse numérique loopback vérifiée côté OS.
    pub endpoint: SocketAddr,
    /// Hôte configuré (littéral loopback ou `localhost`).
    pub host: String,
    /// Port configuré.
    pub port: u16,
    /// Route native `/api/chat` dérivée.
    pub route: String,
    /// Identité de boot du système à l'observation.
    pub boot_identity: String,
    /// PID du serveur Ollama local observé.
    pub process_id: u32,
    /// Identité OS de démarrage dans le même boot.
    pub process_start_identity: String,
    /// UID effectif propriétaire du processus local.
    pub owner_uid: u32,
    /// Backend OS ayant observé le pair.
    pub identity_backend: String,
    /// Nom canonique vérifié dans la liste blanche Ollama.
    pub executable_basename: String,
    /// Empreinte éventuelle de l'exécutable observé.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_digest: Option<Sha256Digest>,
    /// Preuve passive `/api/show` associée.
    pub show: UserManagedLocalShowEvidence,
    /// État vérifié.
    pub state: PlacementState,
    /// Limites explicites documentées de la preuve locale (`local-models.md`).
    pub limits: Vec<PlacementLimit>,
    /// Instant d'observation.
    pub observed_at_ms: TimestampMs,
    /// Échéance de la preuve.
    pub valid_until_ms: TimestampMs,
}

/// Cible à vérifier par le contrôleur du daemon avant l'adoption durable du placement local.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingUserManagedLocalTarget {
    /// Identité de la sonde.
    pub probe_id: ProviderProbeId,
    /// Empreinte du contexte immuable.
    pub context_digest: Sha256Digest,
    /// Identité de l'action broker liée.
    pub action_id: ActionId,
    /// Hôte configuré (`127.0.0.1`, `::1` ou `localhost`).
    pub host: String,
    /// Port configuré.
    pub port: u16,
    /// Route `/api/chat` dérivée.
    pub chat_endpoint: String,
    /// Route `/api/show` dérivée.
    pub show_endpoint: String,
    /// Identifiant exact du modèle configuré.
    pub resolved_model_id: String,
    /// Délai de connexion configuré sur le profil, borné par l'enveloppe.
    pub connect_timeout_ms: u64,
    /// Délai total borné de la sonde.
    pub generation_timeout_ms: u64,
    /// Échéance absolue de la sonde.
    pub deadline: TimestampMs,
}

/// État durable d'une sonde `user_managed + local_only + ollama_chat` en attente d'admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingUserManagedLocalDecision {
    /// Aucune preuve locale n'est encore adoptée : observer le pair OS et `/api/show`.
    NeedsVerification(Box<PendingUserManagedLocalTarget>),
    /// Placement déjà vérifié et adopté ; prêt pour l'admission dans le pool partagé.
    AlreadyVerified {
        /// Identifiant de preuve enregistré dans `evidence`.
        evidence_id: Uuid,
        /// Empreinte de l'objet de preuve canonique.
        evidence_digest: Sha256Digest,
        /// Adresse numérique loopback vérifiée.
        endpoint: SocketAddr,
        /// Identité OS du processus serveur vérifié.
        process: ProviderServiceProcessIdentity,
        /// Backend OS ayant observé ce processus.
        identity_backend: String,
        /// Évaluation pendante du courtier.
        evaluation: BrokerEvaluation,
    },
}

#[derive(Serialize)]
pub(in crate::provider_probe_generation) struct UserManagedLocalObservation {
    pub(super) method: PlacementMethod,
    #[serde(flatten)]
    pub(super) header: PlacementHeader,
    pub(super) endpoint: SocketAddr,
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) route: String,
    pub(super) process: ProviderServiceProcessIdentity,
    pub(super) identity_backend: String,
    pub(super) executable_basename: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) executable_digest: Option<Sha256Digest>,
    pub(super) show: UserManagedLocalShowEvidence,
    pub(super) state: PlacementState,
    pub(super) limits: Vec<PlacementLimit>,
}

impl UserManagedLocalObservation {
    pub(super) fn from_object(
        mut object: serde_json::Map<String, serde_json::Value>,
    ) -> Result<Self, StoreError> {
        let endpoint = take(&mut object, "endpoint")?;
        let host = take(&mut object, "host")?;
        let port = take(&mut object, "port")?;
        let route = take(&mut object, "route")?;
        let process = take(&mut object, "process")?;
        let identity_backend = take(&mut object, "identity_backend")?;
        let executable_basename = take(&mut object, "executable_basename")?;
        let executable_digest = take_optional(&mut object, "executable_digest")?;
        let show = take(&mut object, "show")?;
        let state = take(&mut object, "state")?;
        let limits = take(&mut object, "limits")?;
        Ok(Self {
            method: PlacementMethod::UserManagedLocalOsPeerAndShowV1,
            header: PlacementHeader::from_object(object)?,
            endpoint,
            host,
            port,
            route,
            process,
            identity_backend,
            executable_basename,
            executable_digest,
            show,
            state,
            limits,
        })
    }

    pub(super) fn server_key(&self) -> Result<Sha256Digest, StoreError> {
        Ok(canonical_sha256(&(
            &self.process.boot_identity,
            self.process.pid,
            &self.process.start_identity,
        ))?)
    }
}

pub(in crate::provider_probe_generation) fn is_user_managed_local_ollama_profile(
    profile: &ConfiguredProviderProfile,
    preparation_locality: DataLocality,
) -> bool {
    let payload = &profile.configuration.payload;
    let dialect = payload.dialect();
    dialect.kind == ProviderDialectKind::OllamaChat
        && dialect.version == 1
        && payload.server_management() == ProviderServerManagement::UserManaged
        && payload.locality() == DataLocality::LocalOnly
        && matches!(
            preparation_locality,
            DataLocality::LocalOnly | DataLocality::ApprovedRemote
        )
}

fn validated_routes(
    profile: &ConfiguredProviderProfile,
    secret_refs_empty: bool,
) -> Result<
    (
        unleash_protocol::provider_profile::ProviderEndpointDestination,
        String,
        String,
    ),
    StoreError,
> {
    if !secret_refs_empty {
        return Err(unavailable(
            "sonde locale Ollama ne doit porter aucun secret",
        ));
    }
    let destination = profile
        .configuration
        .payload
        .endpoint_destination()
        .map_err(|_| unavailable("destination locale Ollama invalide"))?;
    let chat_route = destination
        .user_managed_local_ollama_chat_endpoint()
        .ok_or_else(|| unavailable("route /api/chat locale Ollama non qualifiée"))?;
    let show_route = destination
        .user_managed_local_ollama_show_endpoint()
        .ok_or_else(|| unavailable("route /api/show locale Ollama non qualifiée"))?;
    Ok((destination, chat_route, show_route))
}

fn check_peer_fields(
    expected_boot_identity: &str,
    config: &StoreConfig,
    destination: &unleash_protocol::provider_profile::ProviderEndpointDestination,
    endpoint: SocketAddr,
    process: &ProviderServiceProcessIdentity,
    identity_backend: &str,
    executable_basename: &str,
) -> Result<(), StoreError> {
    let literal_matches = if destination.is_loopback_literal() {
        destination.host().parse::<IpAddr>().ok() == Some(endpoint.ip())
    } else {
        destination.host() == "localhost"
    };
    let valid_start = !process.start_identity.is_empty()
        && process.start_identity.len() <= 256
        && !process.start_identity.chars().any(char::is_control);
    let valid_backend = matches!(identity_backend, "linux_procfs" | "macos_proc_pidinfo");
    if !endpoint.ip().is_loopback()
        || endpoint.port() != destination.port()
        || !literal_matches
        || process.pid == 0
        || process.pgid == 0
        || process.owner_uid != config.owner_uid
        || process.boot_identity != expected_boot_identity
        || !valid_start
        || !valid_backend
        || !is_allowlisted_ollama_executable_basename(executable_basename)
    {
        return Err(unavailable(
            "identité OS ou exécutable du serveur local Ollama non qualifié",
        ));
    }
    Ok(())
}

/// Vérifie une observation locale `user_managed + local_only` champ par champ contre l'état durable.
pub(in crate::provider_probe_generation) fn verify(
    _tx: &Transaction<'_>,
    config: &StoreConfig,
    record: &PreparedProviderProbe,
    profile: &ConfiguredProviderProfile,
    fact: &UserManagedLocalObservation,
) -> Result<(), StoreError> {
    let context = &record.context;
    if !is_user_managed_local_ollama_profile(profile, context.preparation.locality) {
        return Err(unavailable(
            "profil incompatible avec un placement Ollama géré localement",
        ));
    }
    let (destination, chat_route, show_route) =
        validated_routes(profile, context.preparation.secret_refs.is_empty())?;
    let daemon_boot_matches = !fact.process.boot_identity.is_empty()
        && fact.process.boot_identity.len() <= 256
        && !fact.process.boot_identity.chars().any(char::is_control);
    if fact.method != PlacementMethod::UserManagedLocalOsPeerAndShowV1
        || fact.state != PlacementState::Verified
        || fact.limits != USER_MANAGED_LOCAL_LIMITS
        || fact.host != destination.host()
        || fact.port != destination.port()
        || fact.route != chat_route
        || fact.show.show_endpoint != show_route
        || !daemon_boot_matches
    {
        return Err(unavailable(
            "placement local géré par l'utilisateur divergent",
        ));
    }
    check_peer_fields(
        &fact.process.boot_identity,
        config,
        &destination,
        fact.endpoint,
        &fact.process,
        &fact.identity_backend,
        &fact.executable_basename,
    )
}

pub(super) fn verify_against_daemon(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    config: &StoreConfig,
    record: &PreparedProviderProbe,
    profile: &ConfiguredProviderProfile,
    fact: &UserManagedLocalObservation,
) -> Result<(), StoreError> {
    if fact.process.boot_identity != daemon.boot_identity {
        return Err(unavailable(
            "identifiant de boot du serveur local divergent",
        ));
    }
    verify(tx, config, record, profile, fact)
}

fn read_engaged_local(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    record: &PreparedProviderProbe,
    profile: &ConfiguredProviderProfile,
    config: &StoreConfig,
) -> Result<Option<(Uuid, Sha256Digest, UserManagedLocalObservation)>, StoreError> {
    let known: Option<(String, String)> = tx
        .query_row(
            "SELECT evidence_id, object_hash FROM evidence
             WHERE action_id=?1 AND producer_id=?2 AND snapshot_ref GLOB (?3 || '*')",
            params![record.context.action_id.to_string(), OBSERVER, PREFIX],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((evidence_id, object_hash)) = known else {
        return Ok(None);
    };
    let hash: Sha256Digest = object_hash.parse()?;
    let bytes = read_verified_evidence_bytes_bounded(tx, config, hash, MAX_PLACEMENT_BYTES)?;
    let fact: Observation = serde_json::from_slice(&bytes)?;
    let Observation::UserManagedLocal(local_fact) = fact else {
        return Err(unavailable(
            "placement déjà attribué à une autre méthode de placement",
        ));
    };
    let wrapped = Observation::UserManagedLocal(local_fact);
    if canonicalize_to_vec(&wrapped)? != bytes {
        return Err(unavailable("preuve de placement locale non canonique"));
    }
    let Observation::UserManagedLocal(local_fact) = wrapped else {
        return Err(unavailable("preuve de placement locale absente"));
    };
    verify_header(
        tx,
        now,
        record,
        profile,
        &local_fact.header,
        ActionState::Authorizing,
    )?;
    verify_against_daemon(tx, daemon, config, record, profile, &local_fact)?;
    let id = evidence_id
        .parse()
        .map_err(|_| unavailable("identité du placement local illisible"))?;
    Ok(Some((id, hash, local_fact)))
}

fn build_observation(
    daemon: &DaemonStateRow,
    config: &StoreConfig,
    record: &PreparedProviderProbe,
    profile: &ConfiguredProviderProfile,
    peer: UserManagedLocalPeerObservation,
    show: UserManagedLocalShowEvidence,
) -> Result<UserManagedLocalObservation, StoreError> {
    let context = &record.context;
    if !is_user_managed_local_ollama_profile(profile, context.preparation.locality) {
        return Err(unavailable(
            "profil incompatible avec un placement Ollama géré localement",
        ));
    }
    let (destination, chat_route, show_route) =
        validated_routes(profile, context.preparation.secret_refs.is_empty())?;
    check_peer_fields(
        &daemon.boot_identity,
        config,
        &destination,
        peer.endpoint,
        &peer.process,
        &peer.identity_backend,
        &peer.executable_basename,
    )?;
    if show.show_endpoint != show_route {
        return Err(unavailable("route /api/show divergente du profil"));
    }
    if peer.observed_at_ms > config.clock.now_ms() {
        return Err(unavailable("date d'observation OS locale invalide"));
    }
    Ok(UserManagedLocalObservation {
        method: PlacementMethod::UserManagedLocalOsPeerAndShowV1,
        header: PlacementHeader {
            schema_version: 1,
            probe_id: context.probe_id,
            action_id: context.action_id,
            context_digest: record.context_digest,
            request_manifest_hash: canonical_sha256(&record.request_manifest()?)?,
            profile_configuration_digest: profile.configuration_digest,
            model_id: context.preparation.resolved_model_id.clone(),
            destination: destination.normalized_endpoint().to_owned(),
            observed_at_ms: peer.observed_at_ms,
            valid_until_ms: context.deadline,
        },
        endpoint: peer.endpoint,
        host: destination.host().to_owned(),
        port: destination.port(),
        route: chat_route,
        process: peer.process,
        identity_backend: peer.identity_backend,
        executable_basename: peer.executable_basename,
        executable_digest: peer.executable_digest,
        show,
        state: PlacementState::Verified,
        limits: USER_MANAGED_LOCAL_LIMITS.to_vec(),
    })
}

impl UnleashStore {
    /// Indique si une sonde `user_managed + local_only + ollama_chat` attend sa vérification
    /// locale ou dispose déjà d'un placement adopté prêt pour l'admission.
    ///
    /// # Errors
    /// Refuse les horloges incertaines, divergences de contexte/mandat ou destinations non locales.
    pub fn read_pending_user_managed_local_ollama(
        &self,
        command: &CommandEnvelope,
        caller: &CallerAuthority,
    ) -> Result<Option<PendingUserManagedLocalDecision>, StoreError> {
        crate::provider_profile_validation::validate_envelope_identity(command, caller)?;
        let request = command.clone();
        let actor = caller.clone();
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_conn(tx)?;
            let record = read_bound_record(tx, &daemon, &request, &actor)?;
            let context = &record.context;
            let active_authorizing: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM provider_probes p JOIN actions a ON a.action_id=?1
                 WHERE p.probe_id=?2 AND p.state='queued' AND p.fence=0
                   AND a.state='authorizing' AND a.fence=0)",
                params![context.action_id.to_string(), context.probe_id.to_string()],
                |row| row.get(0),
            )?;
            if !active_authorizing || context.deadline <= now {
                return Ok(None);
            }
            if context.profile.declared_locality != DataLocality::LocalOnly {
                return Ok(None);
            }
            if config.clock_uncertain.load(Ordering::Acquire) {
                return Err(unavailable("horloge du placement incertaine"));
            }
            let resolved = verify_live_generation(tx, &daemon, now, &request, &actor, &record)?;
            if !is_user_managed_local_ollama_profile(
                &resolved.profile,
                context.preparation.locality,
            ) {
                return Ok(None);
            }
            let profile = &resolved.profile;
            if let Some((evidence_id, evidence_digest, local_fact)) =
                read_engaged_local(tx, &daemon, now, &record, profile, &config)?
            {
                let fact = Observation::UserManagedLocal(local_fact);
                let pool = crate::budgets::tx_global_execution_pool_id(tx)?
                    .ok_or_else(|| unavailable("pool exécution absent avant admission"))?;
                let snapshot = crate::admission::read_snapshot(tx, &config, pool, now)?;
                let server = fact.server_key()?;
                observe_eligibility(
                    tx,
                    &config,
                    now,
                    profile,
                    server,
                    (&fact, evidence_digest),
                    &snapshot,
                )?;
                let Observation::UserManagedLocal(local_fact) = fact else {
                    return Err(unavailable("preuve locale absente"));
                };
                return Ok(Some(PendingUserManagedLocalDecision::AlreadyVerified {
                    evidence_id,
                    evidence_digest,
                    endpoint: local_fact.endpoint,
                    process: local_fact.process,
                    identity_backend: local_fact.identity_backend,
                    evaluation: pending_evaluation(tx, &daemon, &record)?,
                }));
            }
            let (destination, chat_endpoint, show_endpoint) =
                validated_routes(profile, context.preparation.secret_refs.is_empty())?;
            let connect_timeout_ms = profile
                .configuration
                .payload
                .limits()
                .connect_timeout_ms
                .min(context.preparation.limits.timeout_ms);
            Ok(Some(PendingUserManagedLocalDecision::NeedsVerification(
                Box::new(PendingUserManagedLocalTarget {
                    probe_id: context.probe_id,
                    context_digest: record.context_digest,
                    action_id: context.action_id,
                    host: destination.host().to_owned(),
                    port: destination.port(),
                    chat_endpoint,
                    show_endpoint,
                    resolved_model_id: context.preparation.resolved_model_id.clone(),
                    connect_timeout_ms,
                    generation_timeout_ms: context.preparation.limits.timeout_ms,
                    deadline: context.deadline,
                }),
            )))
        })
    }

    /// Adopte la preuve locale vérifiée (`OS peer` + `/api/show` passif) et marque la sonde
    /// éligible à l'admission dans le pool partagé.
    ///
    /// # Errors
    /// Refuse toute observation dont l'UID, l'exécutable, la route `/api/show`, le contexte ou
    /// la fraîcheur divergent du contrat durable.
    pub fn adopt_user_managed_local_generation_placement(
        &self,
        command: &CommandEnvelope,
        caller: &CallerAuthority,
        peer: UserManagedLocalPeerObservation,
        show: UserManagedLocalShowEvidence,
    ) -> Result<Uuid, StoreError> {
        crate::provider_profile_validation::validate_envelope_identity(command, caller)?;
        let request = command.clone();
        let actor = caller.clone();
        let config = self.config().clone();
        let fact = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            if config.clock_uncertain.load(Ordering::Acquire) {
                return Err(unavailable("horloge du placement local incertaine"));
            }
            let daemon = read_daemon_state_conn(tx)?;
            let record = read_bound_record(tx, &daemon, &request, &actor)?;
            let resolved = verify_live_generation(tx, &daemon, now, &request, &actor, &record)?;
            build_observation(&daemon, &config, &record, &resolved.profile, peer, show)
        })?;
        let owner = self.config().id_generator.new_uuid().to_string();
        let candidate = publish_candidate(
            self,
            OWNER,
            &owner,
            FIELD,
            &serde_json::to_value(Observation::UserManagedLocal(fact))?,
        )?;
        let committed = self.record_provider_generation_placement(
            command,
            caller,
            candidate.reference.clone(),
            PlacementDisposition::Schedulable,
        );
        retire_candidates(self, &[candidate]);
        committed
    }

    /// Relit la preuve de placement locale engagée pour une sonde `user_managed + local_only`.
    ///
    /// # Errors
    /// Refuse une preuve illisible, corrompue ou dépassant la borne canonique.
    pub fn read_user_managed_local_placement_evidence(
        &self,
        probe: ProviderProbeId,
    ) -> Result<Option<UserManagedLocalPlacementEvidence>, StoreError> {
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
            let Observation::UserManagedLocal(local_fact) = fact else {
                return Ok(None);
            };
            Ok(Some(UserManagedLocalPlacementEvidence {
                method: local_fact.method,
                destination: local_fact.header.destination,
                endpoint: local_fact.endpoint,
                host: local_fact.host,
                port: local_fact.port,
                route: local_fact.route,
                boot_identity: local_fact.process.boot_identity,
                process_id: local_fact.process.pid,
                process_start_identity: local_fact.process.start_identity,
                owner_uid: local_fact.process.owner_uid,
                identity_backend: local_fact.identity_backend,
                executable_basename: local_fact.executable_basename,
                executable_digest: local_fact.executable_digest,
                show: local_fact.show,
                state: local_fact.state,
                limits: local_fact.limits,
                observed_at_ms: local_fact.header.observed_at_ms,
                valid_until_ms: local_fact.header.valid_until_ms,
            }))
        })
    }

    /// Admet une sonde `user_managed + local_only + ollama_chat` déjà placée dans le pool global
    /// partagé et relit atomiquement ses entrées admises.
    ///
    /// # Errors
    /// Refuse toute preuve expirée/divergente ou erreur du writer d'admission.
    pub fn admit_user_managed_local_generation<F, R>(
        &self,
        command: &CommandEnvelope,
        caller: &CallerAuthority,
        decide: F,
    ) -> Result<(Option<ManagedGenerationAdmission>, R), StoreError>
    where
        F: FnOnce(&crate::ExecutionAdmissionSnapshot) -> Result<(AdmissionDecision, R), StoreError>
            + Send
            + 'static,
        R: Send + 'static,
    {
        crate::provider_profile_validation::validate_envelope_identity(command, caller)?;
        let pool = self.global_execution_pool_id()?;
        let snapshot = self.execution_admission_snapshot(pool)?;
        let token = snapshot.token;
        let inventories = self.read_snapshot(move |conn, _| {
            crate::admission::ScheduledAssignmentInventories::prepare(conn, self.config(), token)
        })?;
        let command = command.clone();
        let caller = caller.clone();
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            if config.clock_uncertain.load(Ordering::Acquire) {
                return Err(unavailable("horloge de l'admission locale incertaine"));
            }
            let daemon = read_daemon_state_conn(tx)?;
            let record = read_bound_record(tx, &daemon, &command, &caller)?;
            let resolved = verify_live_generation(tx, &daemon, now, &command, &caller, &record)?;
            read_engaged_local(tx, &daemon, now, &record, &resolved.profile, &config)?
                .ok_or_else(|| unavailable("placement local vérifié absent avant admission"))?;
            let (outcome, report) =
                crate::admission::commit(tx, &config, now, pool, token, &inventories, decide)?;
            let admitted = match outcome {
                AdmissionOutcome::Unchanged => None,
                AdmissionOutcome::Admitted(commit) => {
                    let inputs =
                        admitted_chat_inputs(tx, &config, config.clock.now_ms(), &commit, true)?;
                    let original = Arc::new(OriginalGenerationAdmission::new(
                        &command, &caller, &commit, &inputs,
                    )?);
                    Some(ManagedGenerationAdmission {
                        commit,
                        inputs,
                        original,
                    })
                }
            };
            Ok((admitted, report))
        })
    }
}
