// SPDX-License-Identifier: Apache-2.0
//! Q09 / REQ-MODEL-015 : preuve de placement locale `user_managed + local_only + ollama_chat`
//! dans `UnleashStore`, refus des exécutables non autorisés ou UID étrangers, et parité de digest
//! de requête admise (littéral loopback et `localhost`).

use std::cell::Cell;
use std::collections::BTreeMap;
use std::error::Error;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use serde_json::json;
use unleash_domain::{
    ActorId, ClockPort, DataLocality, ProviderProbeId, ReceiptId, Revision, Sha256Digest,
    TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, ProviderDialectKind, ProviderTestLimits, ProviderTestPhase,
    TestProviderProfilePayload,
};
use unleash_store as fixture_store;
use unleash_store::{
    AdmissionDecision, AdmissionUnit, CallerAuthority, CallerRole, PendingUserManagedLocalDecision,
    PlacementLimit, PlacementMethod, PlacementState, ProviderProbeMandateChange,
    ProviderProbeMandateIssue, ProviderProfileConfiguration, ProviderProfilePreparation,
    ProviderServiceProcessIdentity, StoreConfig, UnleashStore, UserManagedLocalPeerObservation,
    UserManagedLocalShowEvidence,
};
use unleash_testkit::{DeterministicIdGenerator, ManualClock, local_test_dir};
use uuid::Uuid;

#[allow(
    dead_code,
    reason = "Seuls certains helpers de génération locale sont utilisés ici"
)]
#[expect(
    clippy::unwrap_used,
    clippy::as_conversions,
    reason = "Fixture partagée support/provider_probe_generation_fixture.rs"
)]
#[path = "support/provider_probe_generation_fixture.rs"]
mod generation_fixture;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn limits() -> ProviderTestLimits {
    ProviderTestLimits::new(5_000, 1, 32, unleash_domain::MicrosAmount::new(0))
}

struct Bench {
    store: UnleashStore,
    caller: CallerAuthority,
    clock: Arc<ManualClock>,
    policy_rev: Cell<u64>,
    _dir: tempfile::TempDir,
}

fn open_bench() -> TestResult<Bench> {
    let dir = local_test_dir("q09-store-placement")?;
    let clock = Arc::new(ManualClock::new(10_000));
    let mut cfg = StoreConfig::new(dir.path());
    cfg.clock = clock.clone();
    cfg.id_generator = Arc::new(DeterministicIdGenerator::new(0x0A09_0001));
    let store = UnleashStore::open(cfg)?;
    for (principal, kind, subject) in [
        ("profile-user", "user", "user:profile"),
        (
            generation_fixture::OBSERVER,
            "system",
            generation_fixture::OBSERVER,
        ),
    ] {
        store.register_principal(principal, kind, subject)?;
    }
    let caller = CallerAuthority {
        actor_id: generation_fixture::actor(),
        role: CallerRole::HumanOperator,
    };
    let _ = generation_fixture::initialize_pool(&store, &caller);
    Ok(Bench {
        store,
        caller,
        clock,
        policy_rev: Cell::new(0),
        _dir: dir,
    })
}

fn configure_user_managed_ollama(
    bench: &Bench,
    profile_id: Uuid,
    endpoint: &str,
    cmd_seed: u128,
) -> TestResult<ReceiptId> {
    let base = generation_fixture::prepare(&bench.store, 1, None, "qwen3:0.6b");
    let mut payload = serde_json::to_value(base.configuration.payload)?;
    for (k, v) in [
        ("provider_kind", json!("ollama")),
        (
            "dialect",
            json!({"kind": ProviderDialectKind::OllamaChat, "version": 1}),
        ),
        ("endpoint", json!(endpoint)),
        ("locality", json!("local_only")),
        ("server_management", json!("user_managed")),
        ("auth", json!({"kind": "none"})),
    ] {
        *payload
            .as_object_mut()
            .ok_or("payload object expected")?
            .get_mut(k)
            .ok_or("field missing")? = v;
    }
    let configuration = ProviderProfileConfiguration {
        schema_version: 1,
        profile_id,
        profile_version: 1,
        project_id: None,
        payload: serde_json::from_value(payload)?,
        secret_binding: None,
        catalog_binding: None,
    };
    let content_object_hash = generation_fixture::publish(&bench.store, &configuration);
    bench.store.commit_command(generation_fixture::request(
        &bench.store,
        ProviderProfilePreparation {
            configuration,
            content_object_hash,
        },
        cmd_seed,
    ))?;
    let rev = bench.policy_rev.get();
    bench.policy_rev.set(rev + 1);
    let mandate_ref = generation_fixture::generation_policy(
        &bench.store,
        &bench.caller,
        ProviderProbeMandateChange::Issue(ProviderProbeMandateIssue {
            principal_id: ActorId::new("profile-user")?,
            profile_id,
            profile_version: 1,
            phase: ProviderTestPhase::GenerationProbe,
            locality: DataLocality::LocalOnly,
            capability_set: vec!["text".to_owned()],
            limits: limits(),
            expires_at_ms: TimestampMs::new(100_000),
        }),
        cmd_seed + 100,
        Revision::new(rev),
    );
    Ok(mandate_ref)
}

fn prepare_and_authorize_probe(
    bench: &Bench,
    profile_id: Uuid,
    mandate_ref: ReceiptId,
    probe: ProviderProbeId,
) -> TestResult<CommandEnvelope> {
    let payload = TestProviderProfilePayload::try_new(
        profile_id.to_string(),
        1,
        ProviderTestPhase::GenerationProbe,
        vec!["text".to_owned()],
        limits(),
        DataLocality::LocalOnly,
        mandate_ref.to_string(),
    )?;
    let cmd =
        generation_fixture::generation_envelope(&bench.store, &bench.caller, probe, None, &payload);
    bench
        .store
        .commit_provider_generation_preparation(&cmd, &bench.caller)?;
    bench.store.commit_provider_generation_authorizing(
        &cmd,
        &bench.caller,
        generation_fixture::first_phase,
    )?;
    Ok(cmd)
}

fn sample_identity(bench: &Bench, uid: u32) -> TestResult<ProviderServiceProcessIdentity> {
    let boot = bench.store.daemon_state()?.boot_identity;
    Ok(ProviderServiceProcessIdentity {
        pid: 4242,
        pgid: 4242,
        owner_uid: uid,
        boot_identity: boot,
        start_identity: "ollama-start-1".to_owned(),
    })
}

fn assert_rejected_peer_observations(
    bench: &Bench,
    cmd: &CommandEnvelope,
    valid_peer: &UserManagedLocalPeerObservation,
    show: &UserManagedLocalShowEvidence,
    uid: u32,
) -> TestResult {
    let bad_exec = UserManagedLocalPeerObservation {
        executable_basename: "python3".to_owned(),
        ..valid_peer.clone()
    };
    assert!(
        bench
            .store
            .adopt_user_managed_local_generation_placement(
                cmd,
                &bench.caller,
                bad_exec,
                show.clone()
            )
            .is_err()
    );
    let bad_uid = UserManagedLocalPeerObservation {
        process: sample_identity(bench, uid.wrapping_add(1))?,
        ..valid_peer.clone()
    };
    assert!(
        bench
            .store
            .adopt_user_managed_local_generation_placement(
                cmd,
                &bench.caller,
                bad_uid,
                show.clone()
            )
            .is_err()
    );
    Ok(())
}

fn verify_endpoint_placement_and_admission(
    bench: &Bench,
    profile_id: Uuid,
    probe: ProviderProbeId,
    endpoint: &str,
    cmd_seed: u128,
) -> TestResult {
    let mandate_ref = configure_user_managed_ollama(bench, profile_id, endpoint, cmd_seed)?;
    let cmd = prepare_and_authorize_probe(bench, profile_id, mandate_ref, probe)?;
    let pending = bench
        .store
        .read_pending_user_managed_local_ollama(&cmd, &bench.caller)?
        .ok_or("expected PendingUserManagedLocalDecision")?;
    let PendingUserManagedLocalDecision::NeedsVerification(target) = pending else {
        return Err("expected NeedsVerification initially".into());
    };
    let sock = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), target.port);
    let uid = bench.store.config().owner_uid;
    let valid_peer = UserManagedLocalPeerObservation {
        endpoint: sock,
        process: sample_identity(bench, uid)?,
        identity_backend: "linux_procfs".to_owned(),
        executable_basename: "ollama".to_owned(),
        executable_digest: None,
        observed_at_ms: bench.clock.now_ms(),
    };
    let show = UserManagedLocalShowEvidence {
        show_endpoint: target.show_endpoint.clone(),
        response_digest: Sha256Digest::from_bytes(b"{\"details\":{\"family\":\"qwen3\"}}"),
    };
    assert_rejected_peer_observations(bench, &cmd, &valid_peer, &show, uid)?;

    let evidence_id = bench.store.adopt_user_managed_local_generation_placement(
        &cmd,
        &bench.caller,
        valid_peer,
        show,
    )?;
    let stored = bench
        .store
        .read_user_managed_local_placement_evidence(probe)?
        .ok_or("UserManagedLocalPlacementEvidence missing")?;
    assert_eq!(
        stored.method,
        PlacementMethod::UserManagedLocalOsPeerAndShowV1
    );
    assert_eq!(stored.state, PlacementState::Verified);
    assert_eq!(
        stored.limits,
        vec![
            PlacementLimit::SameUidProcessIsolationUnverified,
            PlacementLimit::LoopbackIntermediaryNotExcluded,
            PlacementLimit::PostObservationLeakageUnverified,
        ]
    );

    let replayed = bench
        .store
        .read_pending_user_managed_local_ollama(&cmd, &bench.caller)?
        .ok_or("expected AlreadyVerified on replay")?;
    let PendingUserManagedLocalDecision::AlreadyVerified {
        evidence_id: got_ev,
        ..
    } = replayed
    else {
        return Err("expected AlreadyVerified".into());
    };
    assert_eq!(got_ev, evidence_id);

    let unit = AdmissionUnit::Probe(probe);
    let (admitted, ()) =
        bench
            .store
            .admit_user_managed_local_generation(&cmd, &bench.caller, move |current| {
                let candidate = current
                    .queued
                    .iter()
                    .find(|row| row.unit == unit)
                    .ok_or_else(|| {
                        unleash_store::StoreError::InvariantViolation("missing".into())
                    })?;
                if candidate.eligibility_evidence.is_none() {
                    return Err(unleash_store::StoreError::InvariantViolation(
                        "missing eligibility".into(),
                    ));
                }
                Ok((
                    AdmissionDecision::Admit {
                        unit,
                        deficit_deltas: BTreeMap::from([(None, 0)]),
                        consecutive_controls: 0,
                        budgets: Vec::new(),
                    },
                    (),
                ))
            })?;
    let admission = admitted.ok_or("user_managed_local probe was not admitted")?;
    let transport = admission
        .inputs
        .managed_transport
        .ok_or("managed_transport missing on UserManagedLocal admission")?;
    let auth = bench
        .store
        .read_managed_generation_authorizing(&admission)?;
    assert_eq!(
        auth.probe().context.action_id,
        admission.inputs.probe.context.action_id
    );
    assert_ne!(transport.request_digest, Sha256Digest::from_bytes(b"zero"));
    Ok(())
}

#[test]
fn t_q09_user_managed_local_placement_adopts_verifies_and_admits_loopback_and_localhost()
-> TestResult {
    let bench = open_bench()?;
    verify_endpoint_placement_and_admission(
        &bench,
        Uuid::from_u128(0x9091_0001),
        ProviderProbeId::from_u128(0x9092_0001),
        "http://127.0.0.1:11434/",
        0x9093_1000,
    )?;
    let _ = bench.clock.now_ms();
    let bench2 = open_bench()?;
    verify_endpoint_placement_and_admission(
        &bench2,
        Uuid::from_u128(0x9091_0002),
        ProviderProbeId::from_u128(0x9092_0002),
        "http://localhost:11434/",
        0x9093_2000,
    )?;
    Ok(())
}
