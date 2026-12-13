// SPDX-License-Identifier: Apache-2.0
//! Simulation en mémoire des transitions de bail avec deux candidats.
//! Aucun Pod, bail Kubernetes réel ou signal système n’intervient ici.
//! La fenêtre de bascule est mesurée sur une horloge simulée.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::BTreeSet;
use std::sync::Arc;

use unleash_daemon::ha_leader::{
    InMemoryLeaseStore, LeaderElector, LeadershipStatus, LeaseError, LeaseTiming,
};

#[test]
fn m37_active_lease_cannot_silently_start_as_a_local_writer() {
    use std::ffi::OsStr;
    use unleash_daemon::ha_leader::validate_daemon_ha_mode;

    assert!(validate_daemon_ha_mode(None).is_ok());
    assert!(validate_daemon_ha_mode(Some(OsStr::new(""))).is_ok());
    assert!(validate_daemon_ha_mode(Some(OsStr::new("warm_recovery"))).is_ok());
    assert!(validate_daemon_ha_mode(Some(OsStr::new("single_authority"))).is_ok());
    assert!(matches!(
        validate_daemon_ha_mode(Some(OsStr::new("active_lease"))),
        Err(unleash_daemon::DaemonError::InvalidConfiguration(_))
    ));
    assert!(matches!(
        validate_daemon_ha_mode(Some(OsStr::new("active_active_unknown"))),
        Err(unleash_daemon::DaemonError::InvalidConfiguration(_))
    ));
}

#[test]
fn t_m23_ha_leader_election_failover_under_15s_and_zero_double_trigger() {
    let timing = LeaseTiming::default();
    assert_eq!(timing.lease_duration_ms, 15_000);
    assert_eq!(timing.renew_deadline_ms, 10_000);
    assert_eq!(timing.retry_period_ms, 2_000);
    assert!(timing.validate().is_ok());

    // Validation fail-closed de paramètres hors contrat (> 15s ou incohérents).
    assert!(matches!(
        LeaseTiming {
            lease_duration_ms: 16_000,
            renew_deadline_ms: 10_000,
            retry_period_ms: 2_000,
        }
        .validate(),
        Err(LeaseError::InvalidConfig(_))
    ));
    assert!(matches!(
        LeaseTiming {
            lease_duration_ms: 15_000,
            renew_deadline_ms: 15_000,
            retry_period_ms: 2_000,
        }
        .validate(),
        Err(LeaseError::InvalidConfig(_))
    ));

    let store = Arc::new(InMemoryLeaseStore::new());
    let mut pod_a = LeaderElector::new(
        "unleash-scheduler-leader",
        "unleash-daemon-pod-a",
        timing,
        Arc::clone(&store),
    )
    .expect("elector A");
    let mut pod_b = LeaderElector::new(
        "unleash-scheduler-leader",
        "unleash-daemon-pod-b",
        timing,
        Arc::clone(&store),
    )
    .expect("elector B");

    let t0 = 1_850_000_000_000_i64;
    let mut executed_cron_slots = BTreeSet::new();
    let mut double_executions = 0usize;

    // 1. 10 ticks nominaux (t=0..18s, pas=2s) : Pod A reste l'unique leader (fence=1), Pod B reste standby.
    for tick in 0..10_i64 {
        let now = t0 + tick * 2_000;
        let st_a = pod_a.step(now).expect("step A");
        let st_b = pod_b.step(now).expect("step B");
        assert_eq!(
            usize::from(st_a.is_leader()) + usize::from(st_b.is_leader()),
            1,
            "strictement 1 leader actif au tick {tick}"
        );
        assert_eq!(st_a.leader_fence(), Some(1));
        assert!(!st_b.is_leader());

        // Simulation d'un déclenchement cron/workflow gardé par `guard_dispatch`.
        for elector in [&pod_a, &pod_b] {
            if let Ok(fence) = elector.guard_dispatch(now) {
                assert_eq!(fence, 1);
                if !executed_cron_slots.insert(tick) {
                    double_executions += 1;
                }
            }
        }
    }
    assert_eq!(executed_cron_slots.len(), 10);
    assert_eq!(double_executions, 0);

    // 2. Crash brutal du Pod A après son dernier renouvellement à t = t0 + 18_000 (expire à t0 + 33_000).
    let last_a_renew = t0 + 18_000;
    let mut takeover_at_ms = None;
    for step_idx in 1..=10_i64 {
        let now = last_a_renew + step_idx * 2_000;
        let st_b = pod_b.step(now).expect("step B during crash failover");
        if let LeadershipStatus::Leader { fence, .. } = st_b {
            takeover_at_ms = Some(now - last_a_renew);
            assert_eq!(fence, 2, "clôture monotone incrémentée sur bascule");
            break;
        }
    }
    let failover_ms = takeover_at_ms.expect("Pod B doit reprendre la main après perte du Pod A");
    assert!(
        (15_000..=16_000).contains(&failover_ms),
        "bascule attendue dès l'expiration du bail 15s (mesuré {failover_ms}ms)"
    );

    // 3. L'ancien Pod A ralenti (stale fence=1) est strictement refusé fail-closed !
    let after_failover_now = last_a_renew + failover_ms + 500;
    let stale_err = pod_a
        .guard_dispatch(after_failover_now)
        .expect_err("ancien leader périmé doit être bloqué");
    assert_eq!(
        stale_err,
        LeaseError::StaleFence {
            current_fence: 2,
            provided_fence: 1,
        }
    );
    // Et Pod B exécute les 10 ticks suivants sans aucun doublon.
    for tick in 10..20_i64 {
        let now = after_failover_now + (tick - 10) * 2_000;
        let st_b = pod_b.step(now).expect("renew B");
        assert_eq!(st_b.leader_fence(), Some(2));
        assert!(pod_a.guard_dispatch(now).is_err());
        let fence = pod_b.guard_dispatch(now).expect("guard B");
        assert_eq!(fence, 2);
        if !executed_cron_slots.insert(tick) {
            double_executions += 1;
        }
    }
    assert_eq!(executed_cron_slots.len(), 20);
    assert_eq!(double_executions, 0);

    // 4. Arrêt gracieux SIGTERM du Pod B : libération volontaire → Pod A reprend immédiatement (< 1s, fence=3).
    let sigterm_now = after_failover_now + 20_000;
    assert!(pod_b.release_on_shutdown(sigterm_now).expect("release B"));
    assert!(!pod_b.status().is_leader());

    let immediate_a = pod_a.step(sigterm_now + 100).expect("immediate takeover A");
    assert_eq!(immediate_a.leader_fence(), Some(3));
    assert_eq!(pod_a.guard_dispatch(sigterm_now + 100).expect("guard A"), 3);

    // 5. Format filaire `coordination.k8s.io/v1` Lease conforme.
    let rec = store
        .inspect("unleash-scheduler-leader")
        .expect("lease record");
    let lease_json = rec.to_k8s_lease_json("unleash", 15);
    assert_eq!(lease_json["apiVersion"], "coordination.k8s.io/v1");
    assert_eq!(lease_json["kind"], "Lease");
    assert_eq!(lease_json["metadata"]["name"], "unleash-scheduler-leader");
    assert_eq!(lease_json["spec"]["holderIdentity"], "unleash-daemon-pod-a");
    assert_eq!(lease_json["spec"]["leaseDurationSeconds"], 15);
    assert_eq!(lease_json["spec"]["leaseTransitions"], 3);
}
