//! Internal synthetic `SQLite` bench; no network and no claimed runtime qualification.

use serde_json::{Value, json};
use unleash_domain::{
    ActionOrigin, ActorId, AuthorizationEvaluationId, DataLocality, Fence, LineageFence,
    MicrosAmount, ModelPolicy, ProjectId, ProviderProbeId, RequestId, Revision, Sha256Digest,
};
use unleash_protocol::{
    CommandEnvelope, ProtocolVersion, ReceiptState, SetProviderProfilePayload, canonical_sha256,
    canonicalize_to_vec,
};
use unleash_store::{
    AggregateKind, BrokerCause, BrokerEvaluation, BrokerIntent, BrokerPhase, BrokerPhaseRequest,
    CallerAuthority, CallerRole, CommandMutation, CommitCommandRequest, PROVIDER_PROBE_VERB,
    PrepareObjectRequest, PreparedProviderProbe, ProbeGenerationLimits, ProviderProfileConfiguration,
    ProviderProbePreparation, PublishObjectReferenceRequest, UnleashStore,
};
use uuid::Uuid;

/// Identité configurée du profil synthétique du banc d'admission.
pub(super) const BENCH_PROFILE: Uuid = Uuid::from_u128(0xf012_0000_0000_0001);
/// Référence de sa version 1, citée par les sondes du banc d'admission.
pub(super) const BENCH_PROFILE_REF: &str = "profile";
/// Modèle qu'elle déclare.
pub(super) const BENCH_MODEL: &str = "fixture";
/// Reçu de configuration de cette version 1 : la résolution exige un reçu réel.
pub(super) const BENCH_RECEIPT: Uuid = Uuid::from_u128(0xf012_0000_0000_0002);

/// Version 1 d'un profil configuré du banc : UUID de fixture, contenu canonique publié, tarif et
/// localité explicites. Le catalogue courant n'admet que des versions configurées (`REQ-MODEL-012`).
pub(super) struct ConfiguredProfile {
    /// UUID du profil : identité exacte que demande une sonde.
    pub profile_id: Uuid,
    /// Référence technique de la version, citée par les sondes.
    pub reference: String,
    /// Portée de la version.
    pub project_id: Option<ProjectId>,
    config_json: String,
    digest: Sha256Digest,
    provider_id: String,
    locality: &'static str,
    pricing_version: String,
    price_valid_until_ms: Option<i64>,
}

impl ConfiguredProfile {
    /// Version 1 locale, sans tarif (`none_local`).
    pub(super) fn local(
        store: &UnleashStore,
        profile_id: Uuid,
        reference: &str,
        project_id: Option<ProjectId>,
        model: &str,
    ) -> Self {
        Self::publish(
            store,
            profile_id,
            reference,
            project_id,
            model,
            "local_only",
            json!({"kind":"none_local"}),
        )
    }

    /// Version 1 distante (`approved_remote`), à tarif déclaré valable jusqu'à `valid_until_ms`.
    #[allow(
        dead_code,
        reason = "seul le banc de préparation de sonde distante l'emploie"
    )]
    pub(super) fn remote(
        store: &UnleashStore,
        profile_id: Uuid,
        reference: &str,
        project_id: Option<ProjectId>,
        model: &str,
        valid_until_ms: u64,
    ) -> Self {
        Self::publish(
            store,
            profile_id,
            reference,
            project_id,
            model,
            "approved_remote",
            json!({"kind":"user_declared","entry":{"currency":"USD","input_micros_per_million":null,"cached_input_micros_per_million":null,"cache_write_micros_per_million":null,"output_micros_per_million":123,"observed_at_ms":0,"valid_until_ms":valid_until_ms,"source_url":null},"stale_policy":"block"}),
        )
    }

    fn publish(
        store: &UnleashStore,
        profile_id: Uuid,
        reference: &str,
        project_id: Option<ProjectId>,
        model: &str,
        locality: &'static str,
        pricing: Value,
    ) -> Self {
        let payload: SetProviderProfilePayload = serde_json::from_value(json!({
            "provider_kind":"lmstudio","dialect":{"kind":"openai_chat_completions","version":1},
            "endpoint":"http://127.0.0.1:1234/v1","model":model,"locality":locality,
            "server_management":"user_managed","auth":{"kind":"none"},
            "limits":{"max_inflight":1,"connect_timeout_ms":2000,"queue_timeout_ms":1000,
                "load_timeout_ms":180_000,"first_token_timeout_ms":60_000,
                "generation_timeout_ms":300_000},
            "declared_capabilities":["text"],"pricing":pricing.clone()
        }))
        .unwrap();
        let configuration = ProviderProfileConfiguration {
            schema_version: 1,
            profile_id,
            profile_version: 1,
            project_id,
            payload,
            secret_binding: None,
            catalog_binding: None,
        };
        let config_json = String::from_utf8(canonicalize_to_vec(&configuration).unwrap()).unwrap();
        let digest = canonical_sha256(&configuration).unwrap();
        let document = serde_json::to_value(&configuration).unwrap();
        publish(store, &document);
        let provider_id = serde_json::to_value(configuration.payload.provider_kind())
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned();
        let (pricing_version, price_valid_until_ms) = if pricing["kind"] == json!("none_local") {
            (String::from("none_local"), None)
        } else {
            let entry = &pricing["entry"];
            (
                canonical_sha256(entry).unwrap().to_string(),
                Some(i64::try_from(entry["valid_until_ms"].as_u64().unwrap()).unwrap()),
            )
        };
        Self {
            profile_id,
            reference: reference.to_owned(),
            project_id,
            config_json,
            digest,
            provider_id,
            locality,
            pricing_version,
            price_valid_until_ms,
        }
    }

    /// Écrit la ligne de version 1 dans la transaction du banc, liée à son reçu de configuration.
    pub(super) fn insert(
        &self,
        tx: &rusqlite::Transaction<'_>,
        now: i64,
        principal: &str,
        actor: &str,
        receipt: &str,
        preparation_digest: &Sha256Digest,
    ) -> rusqlite::Result<usize> {
        let (scope_kind, scope_owner_key) =
            self.project_id.map_or(("user", "default".to_owned()), |id| {
                ("project", id.to_string())
            });
        tx.execute(
            "INSERT INTO provider_profiles(profile_version_ref,provider_id,locality,pricing_version,price_valid_until_ms,source_kind,pricing_stale_policy,created_at_ms,profile_id,profile_version,config_object_hash,config_digest,config_json,preparation_digest,scope_kind,scope_owner_key,principal_id,actor_id,receipt_id,catalog_id,catalog_version) VALUES(?1,?2,?3,?4,?5,'user_declared','block',?6,?7,1,?8,?8,?9,?10,?11,?12,?13,?14,?15,NULL,NULL)",
            rusqlite::params![
                self.reference,
                self.provider_id,
                self.locality,
                self.pricing_version,
                self.price_valid_until_ms,
                now,
                self.profile_id.to_string(),
                self.digest.to_string(),
                self.config_json,
                preparation_digest.to_string(),
                scope_kind,
                scope_owner_key,
                principal,
                actor,
                receipt
            ],
        )
    }
}

pub(super) fn publish(store: &UnleashStore, document: &Value) -> Sha256Digest {
    let bytes = canonicalize_to_vec(document).unwrap();
    let hash = Sha256Digest::from_bytes(&bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: bytes.len() as u64,
            media_type: "application/json".to_owned(),
            owner_kind: "probe_fixture".to_owned(),
            owner_id: "installed-probe-fixture@1".to_owned(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&handle, &bytes).unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id,
            object_hash: hash,
            object_generation: handle.object_generation,
            owner_kind: "probe_fixture".to_owned(),
            owner_id: "installed-probe-fixture@1".to_owned(),
            source_field: "content".to_owned(),
        })
        .unwrap();
    hash
}

pub(super) fn phase(record: &PreparedProviderProbe) -> BrokerPhaseRequest {
    let context = &record.context;
    let fence = LineageFence::new(
        context.authority_generation,
        context.daemon_epoch,
        Fence::new(0),
    );
    let manifest=json!({"action_id":context.action_id,"subject":{"kind":"control_plane","principal_id":context.principal_id,"cause_ref":format!("receipt:{}",context.command_receipt_id),"invocation_id":null,"attempt_id":null,"replay_worker_id":null,"agent_id":null,"mission_id":null,"role_version":null},"project_id":context.project_id,"verb":PROVIDER_PROBE_VERB,"resource_refs":record.resource_refs(),"payload_digest":record.payload_digest(),"reconcile_strategy":"observe_then_decide","effects_class":"model_dispatch","scope_revision":context.scope_revision,"policy_revision":context.policy_revision,"lineage_fence":fence,"action_deadline":context.deadline,"isolation_requirements":{"mode":"standard","require_process_confinement":false,"required_capabilities":[]},"secret_refs":context.preparation.secret_refs,"provenance":{"origin":"engine_internal"}}).as_object().unwrap().clone();
    let intent = BrokerIntent {
        action_id: context.action_id,
        origin: ActionOrigin::ControlPlane {
            control_principal_id: context.principal_id.clone(),
        },
        principal_id: context.principal_id.clone(),
        cause: BrokerCause::CommandReceipt {
            receipt_id: context.command_receipt_id,
        },
        project_id: context.project_id,
        payload_digest: record.payload_digest(),
        scope_revision: context.scope_revision,
        policy_revision: context.policy_revision,
        lineage_fence: fence,
        action_deadline: context.deadline,
        reconcile_strategy: unleash_domain::ReconcileStrategy::ObserveThenDecide,
        intent_digest: canonical_sha256(&manifest).unwrap(),
        manifest,
    };
    BrokerPhaseRequest {
        authority_generation: context.authority_generation,
        expected_revision: Revision::INITIAL,
        evaluation: BrokerEvaluation {
            evaluation_id: AuthorizationEvaluationId::from_uuid(context.action_id.as_uuid()),
            previous_evaluation_id: None,
        },
        phase: BrokerPhase::Authorizing { intent },
    }
}

/// Build through real receipt/preparation/Authorizing APIs for admission invariants.
pub(super) fn seed_admission_probe(
    store: &UnleashStore,
    id: ProviderProbeId,
    project: ProjectId,
    hash: Sha256Digest,
) {
    let actor = ActorId::new("test:admission-bench").unwrap();
    let preparation = ProviderProbePreparation {
        requested_profile_id: BENCH_PROFILE.to_string(),
        requested_profile_version: 1,
        profile_version_ref: BENCH_PROFILE_REF.to_owned(),
        resolved_model_id: BENCH_MODEL.to_owned(),
        capability_set: vec!["text".to_owned()],
        capability_snapshot_hash: hash,
        fixture_id: "synthetic-admission-bench@1".to_owned(),
        fixture_digest: hash,
        payload_manifest_hash: hash,
        model_policy_hash: hash,
        data_policy_hash: hash,
        model_policy: ModelPolicy::AllowedBounded,
        locality: DataLocality::LocalOnly,
        mandate_ref: "synthetic-admission-bench".to_owned(),
        source_run_id: None,
        secret_refs: vec![],
        limits: ProbeGenerationLimits {
            timeout_ms: 60_000,
            max_calls: 1,
            max_output_tokens: 1,
            max_cost_usd_micros: MicrosAmount::ZERO,
        },
    };
    let envelope=CommandEnvelope{protocol_version:ProtocolVersion,request_id:RequestId::from_uuid(id.as_uuid()),command_id:unleash_domain::CommandId::from_uuid(id.as_uuid()),authority_generation:store.active_authority_generation().unwrap(),actor_ref:Some(actor.to_string()),project_id:Some(project),aggregate_id:id.as_uuid(),expected_revision:Revision::INITIAL,command_type:"TestProviderProfile".to_owned(),payload:json!({"profile_id":preparation.requested_profile_id,"profile_version":preparation.requested_profile_version,"phase":"generation_probe","capability_set":preparation.capability_set,"limits":preparation.limits,"locality":preparation.locality,"mandate_ref":preparation.mandate_ref}).as_object().unwrap().clone()};
    store
        .commit_command(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope,
            target_aggregate: AggregateKind::ProviderProbe,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::PrepareProviderProbe {
                probe_id: id,
                caller: CallerAuthority {
                    actor_id: actor,
                    role: CallerRole::PolicyAdmin,
                },
                preparation,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .unwrap();
    let record = store.inspect_provider_probe(id).unwrap().unwrap();
    publish(store, &record.request_manifest().unwrap());
    store.commit_broker_phase(phase(&record)).unwrap();
}
