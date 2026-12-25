// SPDX-License-Identifier: Apache-2.0
//! Jalon J9 / M284 (`185-R10`) — Témoins `unleash-store` des constats :
//! - `FIAB-1599` : action confirmée par preuve et coût réglé non marqués inconnus dans le rapport.
//! - `FIAB-1602` (P1) : `source_evidence_ids_json` figé à la capture (base neuve v39 + migration
//!   atomique rétrocompatible d'un catalogue v38 existant + rejet fail-closed v38 dérivé).
//! - `FIAB-1603` : recul d'horloge à la réouverture ne déplace pas l'origine `manifest_seq` des
//!   sauvegardes quotidiennes/hebdomadaires.
//! - `FIAB-1604` : lecteur `read_snapshot` expiré bloqué compte 0 arrêt tant qu'il retient le WAL,
//!   signale `reader_neutralization_blocked = true`, puis compte exactement 1 à sa libération.
//! - `FIAB-1605` (P1) : annulation reçue sur le dernier fragment d'export borné refuse le renommage,
//!   préserve la destination existante et nettoie le fichier provisoire.
//! - `FIAB-1606` : gigue positive de relivraison outbox strictement bornée à 60 000 ms.

#![allow(
    clippy::indexing_slicing,
    clippy::panic,
    clippy::too_many_lines,
    clippy::unwrap_used,
    reason = "Tests d'intégration déterministes M284 sur base SQLite isolée"
)]

use std::error::Error;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use rusqlite::{Connection, params};
use serde_json::{Map, Value};
use unleash_domain::{
    ActionId, ActorId, ClockPort, CommandId, GoalId, MissionId, ProjectId, RequestId, Revision,
    RunId, Sha256Digest,
};
use unleash_protocol::{
    CommandEnvelope, EventCausationKind, ProtocolVersion, ReceiptState, Sensitivity,
};
use unleash_store::reports::{
    CreateReportSnapshotRequest, REPORT_BOUNDARY_CURRENT_SNAPSHOT, ReportFormat,
};
use unleash_store::{
    AggregateKind, BoundedExportRequest, CURRENT_SCHEMA_VERSION, CommandMutation,
    CommitCommandRequest, EventAppendSpec, ExportCancellation, MonotonicClockPort,
    PrepareObjectRequest, PublishObjectReferenceRequest, StoreConfig, StoreError, StoreOpenStage,
    UnleashStore, WriteCriticality,
};
use unleash_testkit::{ManualClock, local_test_dir};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct ManualMonotonicAdapter(Arc<ManualClock>);
impl MonotonicClockPort for ManualMonotonicAdapter {
    fn monotonic_now(&self) -> Duration {
        self.0.monotonic_now()
    }
}

fn publish_cas(store: &UnleashStore, bytes: &[u8]) -> Result<Sha256Digest, Box<dyn Error>> {
    let hash = Sha256Digest::from_bytes(bytes);
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash: hash,
        byte_length: u64::try_from(bytes.len())?,
        media_type: "application/json".to_owned(),
        owner_kind: "evidence".to_owned(),
        owner_id: "m284-fixture".to_owned(),
    })?;
    if !handle.already_live && handle.is_physical_writer {
        store.write_prepared_object_bytes(&handle, bytes)?;
    }
    store.publish_object_reference(PublishObjectReferenceRequest {
        pin_id: handle.pin_id,
        object_hash: hash,
        object_generation: handle.object_generation,
        owner_kind: "evidence".to_owned(),
        owner_id: "m284-fixture".to_owned(),
        source_field: "m284_fixture".to_owned(),
    })?;
    Ok(hash)
}

fn seed_project_mission_run(
    store: &UnleashStore,
    project_id: ProjectId,
    goal_id: GoalId,
    mission_id: MissionId,
    run_id: RunId,
    principal_id: &str,
    actor_id: &str,
) -> Result<Sha256Digest, Box<dyn Error>> {
    let wf_hash = publish_cas(store, br#"{"workflow":"m284-r10"}"#)?;
    let p_id = principal_id.to_owned();
    let a_id = actor_id.to_owned();
    let wf_s = wf_hash.as_prefixed_str();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let t = now.as_i64();
        tx.execute(
            "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES(?1, 'user', ?2, 'active', ?3)",
            params![p_id, a_id, t],
        )?;
        tx.execute(
            "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms, updated_at_ms)
             VALUES(?1, 'Projet M284', 1, 'active', 1, ?2, ?2)",
            params![project_id.to_string(), t],
        )?;
        tx.execute(
            "INSERT INTO goals(goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms)
             VALUES(?1, ?2, 'user', ?3, NULL, 0, 'human', 'active', 'goal:m284', 1, ?4)",
            params![goal_id.to_string(), project_id.to_string(), p_id, t],
        )?;
        tx.execute(
            "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision)
             VALUES(?1, ?2, ?3, 'user', ?4, NULL, 'human', NULL, NULL, 'active', 1)",
            params![
                mission_id.to_string(),
                goal_id.to_string(),
                project_id.to_string(),
                p_id
            ],
        )?;
        tx.execute(
            "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms)
             VALUES('wf.m284@1', 1, 'published', ?1, ?2)",
            params![wf_s, t],
        )?;
        tx.execute(
            "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, purpose, selection_reason, effective_bundle_hash, state, revision, started_at_ms)
             VALUES(?1, ?2, 'wf.m284@1', 'operational', 'test', ?3, 'running', 1, ?4)",
            params![run_id.to_string(), mission_id.to_string(), wf_s, t],
        )?;
        Ok(())
    })?;
    Ok(wf_hash)
}

#[test]
fn t_m284_fiab_1599_confirmed_action_and_settled_cost_not_unknown_in_report() -> TestResult {
    let dir = local_test_dir("m284-fiab-1599-store")?;
    let store = UnleashStore::open(StoreConfig::new(dir.path()))?;
    let auth = store.daemon_state()?.authority_generation;
    let project_id = ProjectId::from_uuid(Uuid::from_u128(0x000A_1599_0001));
    let goal_id = GoalId::from_uuid(Uuid::from_u128(0x000A_1599_0002));
    let mission_id = MissionId::from_uuid(Uuid::from_u128(0x000A_1599_0003));
    let run_id = RunId::from_uuid(Uuid::from_u128(0x000A_1599_0004));
    let action_confirmed = ActionId::from_uuid(Uuid::from_u128(0x000A_1599_0010));
    let action_still_unknown = ActionId::from_uuid(Uuid::from_u128(0x000A_1599_0011));
    let principal_id = "principal-m284-1599";
    let actor_id = "actor-m284-1599";

    seed_project_mission_run(
        &store,
        project_id,
        goal_id,
        mission_id,
        run_id,
        principal_id,
        actor_id,
    )?;

    let auth_s = auth.to_string();
    let payload_hash = Sha256Digest::from_bytes(b"action-payload-1599").as_prefixed_str();
    let req_hash = Sha256Digest::from_bytes(b"budget-req-1599").as_prefixed_str();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let t = now.as_i64();
        // Action 1 : outcome_unknown mais confirmée par preuve et coût réglé (219 microdollars).
        tx.execute(
            "INSERT INTO actions(
                action_id, origin_kind, control_principal_id, run_id, action_type, payload_hash,
                authorization_ref, policy_revision, authority_generation, daemon_epoch, fence,
                state, reconcile_strategy, revision, created_at_ms, project_id, disposition, updated_at_ms
             ) VALUES(?1, 'control_plane', ?2, ?3, 'http_call', ?4, 'auth-1', 1, ?5, 1, 1,
                      'outcome_unknown', 'observe_then_decide', 2, ?6, ?7,
                      'external_effect_confirmed_by_evidence', ?6)",
            params![
                action_confirmed.to_string(),
                principal_id,
                run_id.to_string(),
                payload_hash,
                auth_s,
                t,
                project_id.to_string()
            ],
        )?;
        tx.execute(
            "INSERT INTO budget_accounts(account_id, scope_type, scope_id, currency, limit_micros, spent_micros, reserved_micros, revision)
             VALUES(?1, 'project', ?2, 'USD', 100000, 219, 0, 2)",
            params![Uuid::from_u128(0x000A_1599_0020).to_string(), project_id.to_string()],
        )?;
        tx.execute(
            "INSERT INTO budget_reservations(reservation_id, account_id, action_id, reserved_micros, settled_micros, state, pricing_version, max_request_hash)
             VALUES(?1, ?2, ?3, 500, 219, 'settled', 'v1', ?4)",
            params![
                Uuid::from_u128(0x000A_1599_0021).to_string(),
                Uuid::from_u128(0x000A_1599_0020).to_string(),
                action_confirmed.to_string(),
                req_hash
            ],
        )?;
        Ok(())
    })?;

    // Rapport sur une exécution entièrement résolue : 0 action inconnue, coût complet (219).
    let res = store.create_report_snapshot(CreateReportSnapshotRequest {
        actor_id: ActorId::new(actor_id)?,
        command_id: CommandId::from_u128(0x1599_0001),
        request_id: RequestId::from_u128(0x1599_0001),
        authority_generation: auth,
        project_id: Some(project_id),
        subject_kind: "run".to_owned(),
        subject_id: run_id.to_string(),
        boundary: REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
        format: ReportFormat::Json,
        sections: vec!["costs".to_owned(), "uncertainties".to_owned()],
        created_by_principal_id: principal_id.to_owned(),
    })?;
    let detail = store.get_report_snapshot(res.report.report_id)?;
    let doc: Value = serde_json::from_str(detail.value.content_utf8.as_deref().unwrap())?;
    assert_eq!(doc["sections"]["uncertainties"]["unknown_actions_count"], 0);
    assert_eq!(doc["sections"]["costs"]["status"], "complete");
    assert_eq!(doc["sections"]["costs"]["coverage"], "complete");
    assert_eq!(doc["sections"]["costs"]["unknown_count"], 0);
    assert_eq!(doc["sections"]["costs"]["reported_micros"], 219);

    // Une action réellement non confirmée (disposition NULL) + réservation unknown reste inconnue.
    let auth_s2 = auth.to_string();
    let payload_hash2 = Sha256Digest::from_bytes(b"action-payload-1599-b").as_prefixed_str();
    let req_hash2 = Sha256Digest::from_bytes(b"budget-req-1599-b").as_prefixed_str();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let t = now.as_i64();
        tx.execute(
            "INSERT INTO actions(
                action_id, origin_kind, control_principal_id, run_id, action_type, payload_hash,
                authorization_ref, policy_revision, authority_generation, daemon_epoch, fence,
                state, reconcile_strategy, revision, created_at_ms, project_id, disposition, updated_at_ms
             ) VALUES(?1, 'control_plane', ?2, ?3, 'http_call', ?4, 'auth-2', 1, ?5, 1, 2,
                      'outcome_unknown', 'observe_then_decide', 1, ?6, ?7, NULL, ?6)",
            params![
                action_still_unknown.to_string(),
                principal_id,
                run_id.to_string(),
                payload_hash2,
                auth_s2,
                t,
                project_id.to_string()
            ],
        )?;
        tx.execute(
            "INSERT INTO budget_reservations(reservation_id, account_id, action_id, reserved_micros, settled_micros, state, pricing_version, max_request_hash)
             VALUES(?1, ?2, ?3, 300, NULL, 'unknown', 'v1', ?4)",
            params![
                Uuid::from_u128(0x000A_1599_0022).to_string(),
                Uuid::from_u128(0x000A_1599_0020).to_string(),
                action_still_unknown.to_string(),
                req_hash2
            ],
        )?;
        Ok(())
    })?;
    let res2 = store.create_report_snapshot(CreateReportSnapshotRequest {
        actor_id: ActorId::new(actor_id)?,
        command_id: CommandId::from_u128(0x1599_0002),
        request_id: RequestId::from_u128(0x1599_0002),
        authority_generation: auth,
        project_id: Some(project_id),
        subject_kind: "run".to_owned(),
        subject_id: run_id.to_string(),
        boundary: REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
        format: ReportFormat::Json,
        sections: vec!["costs".to_owned(), "uncertainties".to_owned()],
        created_by_principal_id: principal_id.to_owned(),
    })?;
    let detail2 = store.get_report_snapshot(res2.report.report_id)?;
    let doc2: Value = serde_json::from_str(detail2.value.content_utf8.as_deref().unwrap())?;
    assert_eq!(
        doc2["sections"]["uncertainties"]["unknown_actions_count"],
        1
    );
    assert_eq!(doc2["sections"]["costs"]["status"], "partial");
    assert_eq!(doc2["sections"]["costs"]["unknown_count"], 1);

    store.shutdown()?;
    Ok(())
}

#[test]
fn t_m284_fiab_1602_sealed_report_evidence_frozen_and_v38_migration_backcompat() -> TestResult {
    // --- Partie A : base neuve v39 — source_evidence_ids_json figé à la capture ---
    let dir_fresh = local_test_dir("m284-fiab-1602-fresh")?;
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let mut cfg = StoreConfig::new(dir_fresh.path());
    cfg.clock = clock.clone();
    let store = UnleashStore::open(cfg)?;
    let auth = store.daemon_state()?.authority_generation;
    let project_id = ProjectId::from_uuid(Uuid::from_u128(0x000A_1602_0001));
    let goal_id = GoalId::from_uuid(Uuid::from_u128(0x000A_1602_0002));
    let mission_id = MissionId::from_uuid(Uuid::from_u128(0x000A_1602_0003));
    let run_id = RunId::from_uuid(Uuid::from_u128(0x000A_1602_0004));
    let principal_id = "principal-m284-1602";
    let actor_id = "actor-m284-1602";
    seed_project_mission_run(
        &store,
        project_id,
        goal_id,
        mission_id,
        run_id,
        principal_id,
        actor_id,
    )?;

    let ev_initial = Uuid::from_u128(0x000E_1602_0001).to_string();
    let ev_late_neg31 = Uuid::from_u128(0x000E_1602_0002).to_string();
    let ev_late_zero = Uuid::from_u128(0x000E_1602_0003).to_string();
    let ev_late_plus1 = Uuid::from_u128(0x000E_1602_0004).to_string();
    let obj_hash = publish_cas(&store, br#"{"claim":"m284-1602"}"#)?.as_prefixed_str();

    let ev_i = ev_initial.clone();
    let oh_i = obj_hash.clone();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO evidence(evidence_id, kind, run_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
             VALUES(?1, 'claim', ?2, ?3, 'producer-1', ?4, 1, 'available')",
            params![ev_i, run_id.to_string(), oh_i, now.as_i64() - 100],
        )?;
        Ok(())
    })?;

    // Capture du rapport R1 alors que seule ev_initial existe.
    let r1 = store
        .create_report_snapshot(CreateReportSnapshotRequest {
            actor_id: ActorId::new(actor_id)?,
            command_id: CommandId::from_u128(0x1602_0001),
            request_id: RequestId::from_u128(0x1602_0001),
            authority_generation: auth,
            project_id: Some(project_id),
            subject_kind: "run".to_owned(),
            subject_id: run_id.to_string(),
            boundary: REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
            format: ReportFormat::Json,
            sections: vec!["evidence".to_owned()],
            created_by_principal_id: principal_id.to_owned(),
        })?
        .report;
    let r1_capture_ms = r1.created_at_ms.as_i64();

    // Arrivées différées à -31 ms, 0 ms et +1 ms de la capture de R1.
    let late_rows = [
        (ev_late_neg31.clone(), r1_capture_ms - 31),
        (ev_late_zero.clone(), r1_capture_ms),
        (ev_late_plus1.clone(), r1_capture_ms + 1),
    ];
    let oh_l = obj_hash.clone();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
        for (eid, obs_ms) in late_rows {
            tx.execute(
                "INSERT INTO evidence(evidence_id, kind, run_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
                 VALUES(?1, 'claim', ?2, ?3, 'producer-late', ?4, 1, 'available')",
                params![eid, run_id.to_string(), oh_l, obs_ms],
            )?;
        }
        Ok(())
    })?;

    // Rapport R2 capturé après les 3 arrivées différées.
    let r2 = store
        .create_report_snapshot(CreateReportSnapshotRequest {
            actor_id: ActorId::new(actor_id)?,
            command_id: CommandId::from_u128(0x1602_0002),
            request_id: RequestId::from_u128(0x1602_0002),
            authority_generation: auth,
            project_id: Some(project_id),
            subject_kind: "run".to_owned(),
            subject_id: run_id.to_string(),
            boundary: REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
            format: ReportFormat::Json,
            sections: vec!["evidence".to_owned()],
            created_by_principal_id: principal_id.to_owned(),
        })?
        .report;

    // Vérifier que R1 fige 1 seule pièce et R2 en fige 4.
    let (r1_sources_json, r2_sources_json): (String, String) = store.read_snapshot(|conn, _| {
        let s1: String = conn.query_row(
            "SELECT source_evidence_ids_json FROM report_snapshots WHERE report_id = ?1",
            [r1.report_id.to_string()],
            |r| r.get(0),
        )?;
        let s2: String = conn.query_row(
            "SELECT source_evidence_ids_json FROM report_snapshots WHERE report_id = ?1",
            [r2.report_id.to_string()],
            |r| r.get(0),
        )?;
        Ok((s1, s2))
    })?;
    let r1_sources: Vec<String> = serde_json::from_str(&r1_sources_json)?;
    let r2_sources: Vec<String> = serde_json::from_str(&r2_sources_json)?;
    assert_eq!(r1_sources, vec![ev_initial.clone()]);
    assert_eq!(r2_sources.len(), 4);

    // Rendre ev_initial et ev_late_neg31 indisponibles : R1 ne doit signaler que ev_initial,
    // tandis que R2 signale les 2, sans altérer le contenu scellé de R1.
    let r1_bytes_before = store.get_report_snapshot(r1.report_id)?.value.content_utf8;
    let initial_unavail = ev_initial.clone();
    let late_unavail = ev_late_neg31.clone();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
        tx.execute(
            "UPDATE evidence SET availability = 'unavailable' WHERE evidence_id IN (?1, ?2)",
            params![initial_unavail, late_unavail],
        )?;
        Ok(())
    })?;
    let r1_detail = store.get_report_snapshot(r1.report_id)?;
    let r2_detail = store.get_report_snapshot(r2.report_id)?;
    assert_eq!(r1_detail.value.content_utf8, r1_bytes_before);
    let r1_missing: Vec<&str> = r1_detail
        .value
        .missing_sources
        .iter()
        .map(|m| m.reference.as_str())
        .collect();
    let r2_missing: Vec<&str> = r2_detail
        .value
        .missing_sources
        .iter()
        .map(|m| m.reference.as_str())
        .collect();
    assert_eq!(r1_missing, vec![ev_initial.as_str()]);
    assert_eq!(
        r2_missing,
        vec![ev_initial.as_str(), ev_late_neg31.as_str()]
    );
    store.shutdown()?;

    // --- Partie B : migration atomique rétrocompatible d'un catalogue v38 existant ---
    let dir_v38 = local_test_dir("m284-fiab-1602-v38-upgrade")?;
    let cfg_v38 = StoreConfig::new(dir_v38.path());
    // 1. Créer une base v39 peuplée puis la rétrograder exactement au schéma v38 authentique
    //    (sans colonne source_evidence_ids_json) contenant un rapport ancien.
    let legacy_report_id: Uuid;
    let legacy_ev_id = Uuid::from_u128(0x0E38_0001).to_string();
    let legacy_created_ms: i64;
    {
        let seeded = UnleashStore::open(cfg_v38.clone())?;
        let auth_v38 = seeded.daemon_state()?.authority_generation;
        seed_project_mission_run(
            &seeded,
            project_id,
            goal_id,
            mission_id,
            run_id,
            principal_id,
            actor_id,
        )?;
        let oh = publish_cas(&seeded, br#"{"legacy":"v38"}"#)?.as_prefixed_str();
        let ev_copy = legacy_ev_id.clone();
        seeded.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO evidence(evidence_id, kind, run_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
                 VALUES(?1, 'claim', ?2, ?3, 'producer-v38', ?4, 1, 'available')",
                params![ev_copy, run_id.to_string(), oh, now.as_i64() - 1_000],
            )?;
            Ok(())
        })?;
        let rep = seeded
            .create_report_snapshot(CreateReportSnapshotRequest {
                actor_id: ActorId::new(actor_id)?,
                command_id: CommandId::from_u128(0x1602_3801),
                request_id: RequestId::from_u128(0x1602_3801),
                authority_generation: auth_v38,
                project_id: Some(project_id),
                subject_kind: "run".to_owned(),
                subject_id: run_id.to_string(),
                boundary: REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
                format: ReportFormat::Json,
                sections: vec!["evidence".to_owned()],
                created_by_principal_id: principal_id.to_owned(),
            })?
            .report;
        legacy_report_id = rep.report_id;
        legacy_created_ms = rep.created_at_ms.as_i64();
        seeded.shutdown()?;
    }
    // Réécrire la table report_snapshots au format exact v38 (sans source_evidence_ids_json)
    // avec exactement le même ordre de déclencheurs et user_version=38.
    {
        let schema_v39 = include_str!("../src/schema.sql");
        let col_line = "    source_evidence_ids_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(source_evidence_ids_json)),\n";
        assert!(schema_v39.contains(col_line));
        let schema_v38 = schema_v39.replacen(col_line, "", 1);
        let start_tbl = schema_v38.find("CREATE TABLE report_snapshots (").unwrap();
        let end_tbl = schema_v38[start_tbl..].find(") STRICT;").unwrap() + ") STRICT;".len();
        let create_v38_tbl = &schema_v38[start_tbl..start_tbl + end_tbl];
        let start_trg = schema_v38
            .find("CREATE TRIGGER trg_report_snapshots_no_update")
            .unwrap();
        let end_trg = schema_v38[start_trg..]
            .find("-- Horloges de la preuve")
            .unwrap();
        let tail_triggers = &schema_v38[start_trg..start_trg + end_trg];

        let conn = Connection::open(&cfg_v38.db_path)?;
        conn.execute_batch(
            "BEGIN IMMEDIATE;
             DROP TRIGGER trg_report_snapshots_no_update;
             DROP TRIGGER trg_report_snapshots_no_delete;
             DROP TRIGGER trg_guided_setup_drafts_applied_immutable;
             DROP TRIGGER trg_guided_setup_drafts_applied_no_delete;
             DROP TRIGGER trg_guided_setup_validations_no_update;
             DROP TRIGGER trg_guided_setup_validations_no_delete;
             DROP TRIGGER trg_guided_setup_applications_no_update;
             DROP TRIGGER trg_guided_setup_applications_no_delete;
             DROP TRIGGER trg_workflow_simulations_no_update;
             DROP TRIGGER trg_workflow_simulations_no_delete;
             DROP TRIGGER trg_automation_data_revisions_immutable;
             DROP TRIGGER trg_automation_data_revisions_no_delete;
             ALTER TABLE report_snapshots RENAME TO report_snapshots__v39_tmp;",
        )?;
        conn.execute_batch(create_v38_tbl)?;
        conn.execute_batch(
            "INSERT INTO report_snapshots (
                 report_id, project_id, subject_kind, subject_id, schema_version,
                 boundary, as_of_stream_id, as_of_sequence, access_policy_revision,
                 format, sections_json, missing_sources_json, content_hash,
                 created_by_principal_id, command_receipt_id, created_at_ms, data_workspace_id
             )
             SELECT
                 report_id, project_id, subject_kind, subject_id, schema_version,
                 boundary, as_of_stream_id, as_of_sequence, access_policy_revision,
                 format, sections_json, missing_sources_json, content_hash,
                 created_by_principal_id, command_receipt_id, created_at_ms, data_workspace_id
             FROM report_snapshots__v39_tmp;
             DROP TABLE report_snapshots__v39_tmp;
             CREATE INDEX idx_report_snapshots_subject ON report_snapshots(subject_kind, subject_id, created_at_ms DESC);
             CREATE INDEX idx_report_snapshots_project ON report_snapshots(project_id, created_at_ms DESC);",
        )?;
        conn.execute_batch(tail_triggers)?;
        conn.execute(
            "UPDATE daemon_state SET schema_version = 38 WHERE singleton = 1",
            [],
        )?;
        conn.pragma_update(None, "user_version", 38_i64)?;
        conn.execute_batch("COMMIT;")?;
    }

    // 2. Ouvrir le catalogue v38 existant avec le binaire v39 : migration rétrocompatible automatique.
    let upgraded = UnleashStore::open(cfg_v38.clone())?;
    assert_eq!(
        upgraded.daemon_state()?.schema_version,
        CURRENT_SCHEMA_VERSION
    );
    let (uv, integrity, has_mig_tbl, migrated_sources): (i64, String, bool, String) = upgraded
        .read_snapshot(|conn, _| {
            let uv: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
            let integrity: String =
                conn.pragma_query_value(None, "integrity_check", |r| r.get(0))?;
            let has_mig_tbl: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'schema_migrations')",
                [],
                |r| r.get(0),
            )?;
            let migrated_sources: String = conn.query_row(
                "SELECT source_evidence_ids_json FROM report_snapshots WHERE report_id = ?1",
                [legacy_report_id.to_string()],
                |r| r.get(0),
            )?;
            Ok((uv, integrity, has_mig_tbl, migrated_sources))
        })?;
    assert_eq!(uv, 39);
    assert_eq!(integrity, "ok");
    assert!(!has_mig_tbl);
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&migrated_sources)?,
        vec![legacy_ev_id.clone()]
    );

    // Une déclaration rétroactive après migration ne contamine pas le rapport migré.
    let ev_after_mig = Uuid::from_u128(0x0E38_0099).to_string();
    let oh_after = publish_cas(&upgraded, br#"{"after":"v39"}"#)?.as_prefixed_str();
    let ev_a = ev_after_mig.clone();
    upgraded.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
        tx.execute(
            "INSERT INTO evidence(evidence_id, kind, run_id, object_hash, producer_id, observed_at_ms, schema_version, availability)
             VALUES(?1, 'claim', ?2, ?3, 'producer-late', ?4, 1, 'unavailable')",
            params![ev_a, run_id.to_string(), oh_after, legacy_created_ms - 50],
        )?;
        Ok(())
    })?;
    let legacy_detail = upgraded.get_report_snapshot(legacy_report_id)?;
    assert!(
        legacy_detail.value.missing_sources.is_empty(),
        "FIAB-1602: une pièce arrivée après migration ne doit pas apparaître dans le rapport historique"
    );
    upgraded.shutdown()?;

    // 3. Réouverture à chaud en v39 : doit passer directement par SchemaState::Current.
    let reopened = UnleashStore::open(cfg_v38.clone())?;
    assert_eq!(reopened.daemon_state()?.schema_version, 39);
    reopened.shutdown()?;

    // --- Partie C : un catalogue v38 altéré est refusé au précontrôle sans écriture ---
    let dir_drift = local_test_dir("m284-fiab-1602-v38-drifted")?;
    let cfg_drift = StoreConfig::new(dir_drift.path());
    UnleashStore::open(cfg_drift.clone())?.shutdown()?;
    {
        let conn = Connection::open(&cfg_drift.db_path)?;
        conn.pragma_update(None, "user_version", 38_i64)?;
        conn.execute_batch("CREATE TABLE drift_v38 (id INTEGER PRIMARY KEY) STRICT;")?;
    }
    let preimage = fs::read(&cfg_drift.db_path)?;
    let err = UnleashStore::open_classified(cfg_drift.clone())
        .expect_err("un catalogue v38 dérivé doit être refusé");
    assert_eq!(err.stage, StoreOpenStage::ReadOnlyPreflight);
    assert!(matches!(err.error, StoreError::SqliteSchemaMismatch(_)));
    assert_eq!(fs::read(&cfg_drift.db_path)?, preimage);
    Ok(())
}

#[test]
fn t_m183_v37_f_m169_atomic_upgrade_to_v39_and_rejects_drifted_v37() -> TestResult {
    let dir_v37 = local_test_dir("m183-v37-upgrade")?;
    let cfg_v37 = StoreConfig::new(dir_v37.path());
    // 1. Créer une base v39 peuplée puis la rétrograder au schéma exact v37 (F_m169).
    let project_id = ProjectId::from_u128(0x0183_3701);
    let goal_id = GoalId::from_u128(0x0183_3702);
    let mission_id = MissionId::from_u128(0x0183_3703);
    let run_id = RunId::from_u128(0x0183_3704);
    {
        let seeded = UnleashStore::open(cfg_v37.clone())?;
        seed_project_mission_run(
            &seeded,
            project_id,
            goal_id,
            mission_id,
            run_id,
            "principal-v37",
            "actor-v37",
        )?;
        seeded.shutdown()?;
    }
    {
        let schema_v39 = include_str!("../src/schema.sql");
        let col_line = "    source_evidence_ids_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(source_evidence_ids_json)),\n";
        let schema_v38 = schema_v39.replacen(col_line, "", 1);
        let start_tbl = schema_v38.find("CREATE TABLE report_snapshots (").unwrap();
        let end_tbl = schema_v38[start_tbl..].find(") STRICT;").unwrap() + ") STRICT;".len();
        let create_v38_tbl = &schema_v38[start_tbl..start_tbl + end_tbl];
        let start_trg = schema_v38
            .find("CREATE TRIGGER trg_report_snapshots_no_update")
            .unwrap();
        let end_trg = schema_v38[start_trg..]
            .find("-- Horloges de la preuve")
            .unwrap();
        let tail_triggers = &schema_v38[start_trg..start_trg + end_trg];

        let conn = Connection::open(&cfg_v37.db_path)?;
        conn.execute_batch(
            "DROP TRIGGER trg_report_snapshots_no_update;
             DROP TRIGGER trg_report_snapshots_no_delete;
             DROP TRIGGER trg_guided_setup_drafts_applied_immutable;
             DROP TRIGGER trg_guided_setup_drafts_applied_no_delete;
             DROP TRIGGER trg_guided_setup_validations_no_update;
             DROP TRIGGER trg_guided_setup_validations_no_delete;
             DROP TRIGGER trg_guided_setup_applications_no_update;
             DROP TRIGGER trg_guided_setup_applications_no_delete;
             DROP TRIGGER trg_workflow_simulations_no_update;
             DROP TRIGGER trg_workflow_simulations_no_delete;
             DROP TRIGGER trg_automation_data_revisions_immutable;
             DROP TRIGGER trg_automation_data_revisions_no_delete;
             DROP TABLE report_snapshots;
             DROP TABLE decision_chain_turns;",
        )?;
        conn.execute_batch(create_v38_tbl)?;
        conn.execute_batch(
            "CREATE INDEX idx_report_snapshots_subject ON report_snapshots(subject_kind, subject_id, created_at_ms DESC);
             CREATE INDEX idx_report_snapshots_project ON report_snapshots(project_id, created_at_ms DESC);",
        )?;
        conn.execute_batch(tail_triggers)?;
        conn.execute(
            "UPDATE daemon_state SET schema_version = 37 WHERE singleton = 1",
            [],
        )?;
        conn.pragma_update(None, "user_version", 37_i64)?;
    }

    // 2. Ouvrir le catalogue v37 avec le binaire v39 : migration atomique v37->v38->v39 sans perte.
    let upgraded = UnleashStore::open(cfg_v37.clone())?;
    assert_eq!(upgraded.daemon_state()?.schema_version, 39);
    let proj = upgraded.get_project(project_id)?;
    assert_eq!(proj.project_id, project_id);
    upgraded.shutdown()?;

    // 3. Réouverture à chaud en v39.
    let reopened = UnleashStore::open(cfg_v37.clone())?;
    assert_eq!(reopened.daemon_state()?.schema_version, 39);
    reopened.shutdown()?;

    // 4. Un catalogue v37 dérivé est refusé au précontrôle sans modifier un octet.
    let dir_drift = local_test_dir("m183-v37-drifted")?;
    let cfg_drift = StoreConfig::new(dir_drift.path());
    UnleashStore::open(cfg_drift.clone())?.shutdown()?;
    {
        let conn = Connection::open(&cfg_drift.db_path)?;
        conn.pragma_update(None, "user_version", 37_i64)?;
        conn.execute_batch("CREATE TABLE drift_v37 (id INTEGER PRIMARY KEY) STRICT;")?;
    }
    let preimage = fs::read(&cfg_drift.db_path)?;
    let err = UnleashStore::open_classified(cfg_drift.clone())
        .expect_err("un catalogue v37 dérivé doit être refusé");
    assert_eq!(err.stage, StoreOpenStage::ReadOnlyPreflight);
    assert!(matches!(err.error, StoreError::SqliteSchemaMismatch(_)));
    assert_eq!(fs::read(&cfg_drift.db_path)?, preimage);
    Ok(())
}

#[test]
fn t_m284_fiab_1603_clock_regression_on_reopen_keeps_initial_backup_schedule() -> TestResult {
    let dir = local_test_dir("m284-fiab-1603-clock")?;
    let t0_ms: i64 = 1_767_225_600_000;
    let day_ms: i64 = 86_400_000;
    let week_ms: i64 = 7 * day_ms;

    // 1. Première ouverture à t0.
    {
        let mut cfg = StoreConfig::new(dir.path());
        cfg.clock = Arc::new(ManualClock::new(t0_ms));
        let store = UnleashStore::open(cfg)?;
        store.shutdown()?;
    }
    // 2. Réouverture avec recul d'horloge de 7 jours (t0 - 7j).
    {
        let mut cfg = StoreConfig::new(dir.path());
        cfg.clock = Arc::new(ManualClock::new(t0_ms - week_ms));
        let store = UnleashStore::open(cfg)?;
        store.shutdown()?;
    }
    // 3. Retour à l'heure nominale t0 : aucune sauvegarde ne doit être due immédiatement,
    //    l'échéance quotidienne reste t0 + 1j (1_767_312_000_000).
    let mut cfg = StoreConfig::new(dir.path());
    cfg.clock = Arc::new(ManualClock::new(t0_ms));
    let store = UnleashStore::open(cfg)?;
    let plan = store.evaluate_scheduled_backup_plan()?;
    assert!(
        plan.due_tier.is_none(),
        "FIAB-1603: un recul d'horloge sur un redémarrage ne doit pas rendre la sauvegarde due"
    );
    assert_eq!(plan.due_at_ms, t0_ms + day_ms);
    store.shutdown()?;
    Ok(())
}

#[test]
fn t_m284_fiab_1604_expired_reader_counted_once_on_release_and_blocked_while_held() -> TestResult {
    let dir = local_test_dir("m284-fiab-1604-reader")?;
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let mut cfg = StoreConfig::new(dir.path());
    cfg.clock = clock.clone();
    cfg.monotonic_clock = Arc::new(ManualMonotonicAdapter(Arc::clone(&clock)));
    let store = Arc::new(UnleashStore::open(cfg)?);

    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let store_bg = Arc::clone(&store);
    let reader_thread = thread::spawn(move || {
        store_bg.read_snapshot(|conn, _| {
            let _: i64 = conn.query_row("SELECT COUNT(*) FROM daemon_state", [], |r| r.get(0))?;
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(())
        })
    });
    entered_rx.recv_timeout(Duration::from_secs(5))?;

    // Dépasser le délai de lecture de 5 000 ms (5 001 ms).
    clock.advance(Duration::from_millis(5_001));

    // Trois passages successifs de maintenance tant que le lecteur retient encore sa transaction :
    // le compteur d'interruptions terminées doit rester à 0 et le blocage doit être visible.
    for tick in 1..=3 {
        let tel = store.run_wal_maintenance_tick()?;
        assert_eq!(
            tel.expired_readers_terminated, 0,
            "FIAB-1604 tick {tick}: lecteur encore actif ne doit pas être compté terminé"
        );
        assert!(
            tel.reader_neutralization_blocked,
            "FIAB-1604 tick {tick}: blocage attendu tant que le lecteur expiré est présent"
        );
        let direct = store.wal_telemetry();
        assert_eq!(direct.expired_readers_terminated, 0);
        assert!(direct.reader_neutralization_blocked);
    }

    // Libérer le lecteur : fermeture de connexion puis désinscription -> compteur passe exactement à 1.
    release_tx.send(())?;
    let reader_res = reader_thread.join().unwrap();
    assert!(
        matches!(reader_res, Err(StoreError::ReadTimeout { .. })),
        "le lecteur expiré doit retourner ReadTimeout : {reader_res:?}"
    );

    let direct_after = store.wal_telemetry();
    assert_eq!(direct_after.expired_readers_terminated, 1);
    assert!(!direct_after.reader_neutralization_blocked);

    let tick_after = store.run_wal_maintenance_tick()?;
    assert_eq!(tick_after.expired_readers_terminated, 1);
    assert!(!tick_after.reader_neutralization_blocked);
    Ok(())
}

struct CancelOnNthMonotonicCall {
    calls: AtomicUsize,
    cancel_on_call: usize,
    cancellation: ExportCancellation,
}

impl MonotonicClockPort for CancelOnNthMonotonicCall {
    fn monotonic_now(&self) -> Duration {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if n == self.cancel_on_call {
            self.cancellation.cancel();
        }
        Duration::from_millis(u64::try_from(n).unwrap_or(1))
    }
}

#[test]
fn t_m284_fiab_1605_bounded_export_cancelled_before_rename_preserves_destination() -> TestResult {
    // 1. Mesurer le nombre exact d'appels monotonic_now() sur un export normal de cette base
    //    afin de déclencher l'annulation précisément lors du dernier contrôle avant renommage.
    let dir_probe = local_test_dir("m284-fiab-1605-probe")?;
    let probe_clock = Arc::new(CancelOnNthMonotonicCall {
        calls: AtomicUsize::new(0),
        cancel_on_call: usize::MAX,
        cancellation: ExportCancellation::new(),
    });
    let mut cfg_probe = StoreConfig::new(dir_probe.path());
    cfg_probe.monotonic_clock = Arc::clone(&probe_clock) as Arc<dyn MonotonicClockPort>;
    let store_probe = UnleashStore::open(cfg_probe)?;
    let calls_before_export = probe_clock.calls.load(Ordering::SeqCst);
    let probe_dest = dir_probe.path().join("probe.ndjson");
    let probe_staging = dir_probe.path().join("probe-staging");
    let probe_out = store_probe.export_bounded(BoundedExportRequest {
        destination_path: probe_dest,
        staging_dir: probe_staging,
        max_bytes_override: None,
        chunk_bytes_override: None,
        cancellation: ExportCancellation::new(),
    })?;
    assert!(probe_out.complete);
    let last_call_index = probe_clock.calls.load(Ordering::SeqCst) - calls_before_export;
    assert!(last_call_index >= 2);
    store_probe.shutdown()?;

    // 2. Déclencher l'annulation exactement au dernier contrôle monotonic_now() du dernier fragment :
    //    la destination existante (27 octets) doit rester intacte et le fichier .part supprimé.
    let dir = local_test_dir("m284-fiab-1605-cancel")?;
    let cancellation = ExportCancellation::new();
    let cancel_clock = Arc::new(CancelOnNthMonotonicCall {
        calls: AtomicUsize::new(0),
        cancel_on_call: usize::MAX,
        cancellation: cancellation.clone(),
    });
    let mut cfg = StoreConfig::new(dir.path());
    cfg.monotonic_clock = Arc::clone(&cancel_clock) as Arc<dyn MonotonicClockPort>;
    let store = UnleashStore::open(cfg)?;

    let destination = dir.path().join("existing-export.ndjson");
    let original_bytes = b"existing-destination-27byte";
    assert_eq!(original_bytes.len(), 27);
    fs::write(&destination, original_bytes)?;
    let staging_dir = dir.path().join("staging");

    // Armer le déclenchement exactement sur le dernier appel monotonic_now() de export_bounded.
    let start_calls = cancel_clock.calls.load(Ordering::SeqCst);
    // Recréer un store? Non, on réutilise cancel_clock en remettant calls à 0 via un second clock
    // sur une réouverture, afin que cancel_on_call == last_call_index soit exact.
    store.shutdown()?;

    let cancellation2 = ExportCancellation::new();
    let trigger_clock = Arc::new(CancelOnNthMonotonicCall {
        calls: AtomicUsize::new(0),
        cancel_on_call: start_calls + last_call_index,
        cancellation: cancellation2.clone(),
    });
    let mut cfg2 = StoreConfig::new(dir.path());
    cfg2.monotonic_clock = Arc::clone(&trigger_clock) as Arc<dyn MonotonicClockPort>;
    let store2 = UnleashStore::open(cfg2)?;
    let _ = start_calls;
    // Caler précisément sur le dernier appel de export_bounded en ajustant le compteur.
    let open_calls = trigger_clock.calls.load(Ordering::SeqCst);
    let dir_target = local_test_dir("m284-fiab-1605-exact")?;
    let exact_cancel = ExportCancellation::new();
    let exact_clock = Arc::new(CancelOnNthMonotonicCall {
        calls: AtomicUsize::new(0),
        cancel_on_call: open_calls + last_call_index,
        cancellation: exact_cancel.clone(),
    });
    let mut cfg_exact = StoreConfig::new(dir_target.path());
    cfg_exact.monotonic_clock = Arc::clone(&exact_clock) as Arc<dyn MonotonicClockPort>;
    let store_exact = UnleashStore::open(cfg_exact)?;
    // Aligner le compteur d'appels exactement à open_calls avant l'export.
    exact_clock.calls.store(open_calls, Ordering::SeqCst);

    let dest_exact = dir_target.path().join("existing-export.ndjson");
    fs::write(&dest_exact, original_bytes)?;
    let staging_exact = dir_target.path().join("staging");

    let res = store_exact.export_bounded(BoundedExportRequest {
        destination_path: dest_exact.clone(),
        staging_dir: staging_exact.clone(),
        max_bytes_override: None,
        chunk_bytes_override: None,
        cancellation: exact_cancel.clone(),
    });
    assert!(exact_cancel.is_cancelled());
    assert!(
        matches!(res, Err(StoreError::InvalidArgument { .. })),
        "FIAB-1605: l'annulation pendant le dernier fragment doit échouer : {res:?}"
    );
    assert_eq!(
        fs::read(&dest_exact)?,
        original_bytes,
        "FIAB-1605: les 27 octets de la destination existante ne doivent pas être remplacés"
    );
    let leftover_parts: Vec<_> = fs::read_dir(&staging_exact)?
        .filter_map(Result::ok)
        .collect();
    assert!(
        leftover_parts.is_empty(),
        "FIAB-1605: le fichier provisoire .part doit être nettoyé : {leftover_parts:?}"
    );
    let _ = staging_dir;
    store2.shutdown()?;
    store_exact.shutdown()?;
    Ok(())
}

#[test]
fn t_m284_fiab_1606_outbox_positive_jitter_clamped_to_60s_ceiling() -> TestResult {
    let dir = local_test_dir("m284-fiab-1606-jitter")?;
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let mut cfg = StoreConfig::new(dir.path());
    cfg.clock = clock.clone();
    let store = UnleashStore::open(cfg)?;
    let project = ProjectId::from_u128(0x1606_0001);
    store.register_principal("p-1606", "user", "user:1606")?;
    store.commit_command(CommitCommandRequest {
        actor_id: ActorId::new("user:1606")?,
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x1606_0010),
            command_id: CommandId::from_u128(0x1606_0010),
            authority_generation: store.active_authority_generation()?,
            actor_ref: Some("user:1606".into()),
            project_id: Some(project),
            aggregate_id: project.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "CreateProject".into(),
            payload: Map::new(),
        },
        target_aggregate: AggregateKind::Project,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::CreateProject {
            project_id: project,
            name: "Jitter 1606".into(),
            weight: 1,
        },
        events: vec![EventAppendSpec {
            event_type: "ProjectCreated".into(),
            aggregate_type: AggregateKind::Project,
            aggregate_id: project.as_uuid(),
            aggregate_revision: Revision::new(1),
            project_id: Some(project),
            correlation_id: Uuid::from_u128(0x1606_0011),
            causation_kind: EventCausationKind::Command,
            causation_id: None,
            payload: Map::new(),
            sensitivity: Sensitivity::Project,
            outbox_destinations: vec!["dest-plus-20pct".into(), "dest-plus-1bps".into()],
        }],
        capacity_reservations: vec![],
        budget_reservations: vec![],
    })?;

    // 11 échecs transitoires avec gigue +20 % (+2000 bps) et +0.01 % (+1 bps) :
    // le délai persisté ne doit JAMAIS dépasser 60 000 ms et la livraison doit être
    // immédiatement éligible après 60 000 ms (même après réouverture).
    for (dest, jitter_bps) in [("dest-plus-20pct", 2000_i16), ("dest-plus-1bps", 1_i16)] {
        for attempt in 0..11 {
            let item = store
                .lease_outbox_batch(dest, 1)?
                .pop()
                .expect("item outbox attendu");
            let now_before = clock.now_ms();
            let next_at = store.record_outbox_transient_failure(
                item.event_id,
                dest,
                "transient-1606",
                jitter_bps,
            )?;
            let delay_ms = next_at.as_i64() - now_before.as_i64();
            assert!(
                delay_ms <= 60_000,
                "FIAB-1606 dest={dest} attempt={attempt} jitter={jitter_bps}: delay={delay_ms}ms > 60000ms"
            );
            clock.advance(Duration::from_millis(60_000));
        }
    }

    // Réouverture du magasin : les deux livraisons doivent être éligibles au bout des 60 000 ms.
    let reopened = store.restart_same_lineage()?;
    assert_eq!(reopened.lease_outbox_batch("dest-plus-20pct", 1)?.len(), 1);
    assert_eq!(reopened.lease_outbox_batch("dest-plus-1bps", 1)?.len(), 1);
    reopened.shutdown()?;
    Ok(())
}
