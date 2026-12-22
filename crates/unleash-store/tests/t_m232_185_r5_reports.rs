// SPDX-License-Identifier: Apache-2.0
//! Témoins de régression M232 (`185-R5`) pour `unleash-store` (`reports.rs`) :
//! - `FIAB-1114` : `CompareReports` relit les blocs JSON des rendus Markdown et HTML.
//! - `FIAB-1115` : section demandée au contenu absent classée `unavailable` (et non `added`/`removed`).
//! - `FIAB-1116` (P1) : totaux non plafonnés à 50 (`publications_count`, `uses_count`,
//!   `distinct_receipts_count`, `missing_count`, `missing_sources_count`) avec extraits `<= 50`.
//! - `FIAB-1117` : sujet `automation` conserve les mêmes preuves et lacunes que `run`.
//! - `FIAB-1118` : `latest_verdict` suit `last_event_seq` durable du reçu lié même si l'horloge recule.

use std::error::Error;
use std::fs;

use rusqlite::params;
use serde_json::{Value, json};
use tempfile::TempDir;
use unleash_domain::{
    ActorId, AuthorityGeneration, CommandId, GoalId, MissionId, ProjectId, ReceiptId, RequestId,
    RunId, Sha256Digest,
};
use unleash_store::reports::{
    CreateReportSnapshotRequest, REPORT_BOUNDARY_CURRENT_SNAPSHOT, ReportFormat,
};
use unleash_store::{
    PrepareObjectRequest, PublishObjectReferenceRequest, StoreConfig, UnleashStore,
    WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct ReportFixture {
    _dir: TempDir,
    cfg: StoreConfig,
    store: UnleashStore,
    auth: AuthorityGeneration,
    actor: ActorId,
    user_principal: String,
    project_id: ProjectId,
    mission_id: MissionId,
    run_id: RunId,
    obs_hash: Sha256Digest,
}

impl ReportFixture {
    fn new(tag: &str) -> Result<Self, Box<dyn Error>> {
        let dir = local_test_dir(tag)?;
        let cfg = StoreConfig::new(dir.path());
        let store = UnleashStore::open(cfg.clone())?;
        let daemon = store.daemon_state()?;
        let auth = daemon.authority_generation;
        let actor = ActorId::new("m232-fixture-actor")?;
        let user_principal = String::from("principal-m232-user");
        let project_id = ProjectId::from_uuid(Uuid::from_u128(0x5500_0001));
        let goal_id = GoalId::from_uuid(Uuid::from_u128(0x5500_0002));
        let mission_id = MissionId::from_uuid(Uuid::from_u128(0x5500_0003));
        let run_id = RunId::from_uuid(Uuid::from_u128(0x5500_0004));
        let wf_hash = publish_cas(&store, br#"{"workflow":"m232-r5"}"#)?;
        let obs_hash = publish_cas(&store, br#"{"evidence":"m232-r5"}"#)?;

        let p_user = user_principal.clone();
        let auth_s = auth.to_string();
        let wf_s = wf_hash.as_prefixed_str();
        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let t = now.as_i64();
            tx.execute(
                "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                 VALUES(?1, 'user', 'm232-fixture-actor', 'active', ?2)",
                params![p_user, t],
            )?;
            tx.execute(
                "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms, updated_at_ms)
                 VALUES(?1, 'Projet M232', 1, 'active', 1, ?2, ?2)",
                params![project_id.to_string(), t],
            )?;
            tx.execute(
                "INSERT INTO goals(goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms)
                 VALUES(?1, ?2, 'user', ?3, NULL, 0, 'human', 'active', 'goal:m232', 1, ?4)",
                params![goal_id.to_string(), project_id.to_string(), p_user, t],
            )?;
            tx.execute(
                "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision)
                 VALUES(?1, ?2, ?3, 'user', ?4, NULL, 'human', NULL, NULL, 'active', 1)",
                params![
                    mission_id.to_string(),
                    goal_id.to_string(),
                    project_id.to_string(),
                    p_user
                ],
            )?;
            tx.execute(
                "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms)
                 VALUES('wf.m232@1', 1, 'published', ?1, ?2)",
                params![wf_s, t],
            )?;
            tx.execute(
                "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, purpose, selection_reason, effective_bundle_hash, state, revision, started_at_ms)
                 VALUES(?1, ?2, 'wf.m232@1', 'operational', 'test', ?3, 'succeeded', 1, ?4)",
                params![run_id.to_string(), mission_id.to_string(), wf_s, t],
            )?;
            tx.execute(
                "INSERT INTO resource_fences(authority_generation, resource_kind, resource_key, last_fence)
                 VALUES(?1, 'git_ref', 'repo:main', 1)",
                params![auth_s],
            )?;
            tx.execute(
                "INSERT INTO resource_leases(lease_id, authority_generation, resource_kind, resource_key, owner_type, owner_id, daemon_epoch, fence, boot_identity, ttl_ms, last_heartbeat_seq, expires_at_ms, state)
                 VALUES(?1, ?2, 'git_ref', 'repo:main', 'action', 'owner-1', 1, 1, 'boot-1', 60000, 1, ?3, 'held')",
                params![Uuid::from_u128(0x5500_0010).to_string(), auth_s, t + 60_000],
            )?;
            tx.execute(
                "INSERT INTO integration_candidates(candidate_id, project_id, project_revision, revision, repo_id, repository_root_path, target_ref, git_profile_digest, old_oid_json, source_oid_json, new_oid_json)
                 VALUES(?1, ?2, 1, 1, 'Échéances & Prévision', '/tmp/repo', 'Toulouse <équipe>', 'sha256:0000000000000000000000000000000000000000000000000000000000000000', NULL, '{\"oid\":\"aaa\"}', '{\"oid\":\"bbb\"}')",
                params![Uuid::from_u128(0x5500_0011).to_string(), project_id.to_string()],
            )?;
            Ok(())
        })?;

        Ok(Self {
            _dir: dir,
            cfg,
            store,
            auth,
            actor,
            user_principal,
            project_id,
            mission_id,
            run_id,
            obs_hash,
        })
    }

    fn seed_actions_publications_and_discovery(&self, count: u32) -> TestResult {
        let project_id = self.project_id.to_string();
        let run_id = self.run_id.to_string();
        let mission_id = self.mission_id.to_string();
        let auth = self.auth.to_string();
        let user_p = self.user_principal.clone();
        let candidate_id = Uuid::from_u128(0x5500_0011).to_string();
        let lease_id = Uuid::from_u128(0x5500_0010).to_string();
        let payload_hash = self.obs_hash.as_prefixed_str();

        self.store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                let distinct_receipts = count.div_ceil(2);
                for r in 0..distinct_receipts {
                    let dr_id = Uuid::from_u128(0x5505_0000 + u128::from(r)).to_string();
                    tx.execute(
                        "INSERT INTO discovery_receipts(discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
                         VALUES(?1, ?2, 'allow', ?3, ?4)",
                        params![dr_id, auth, payload_hash, i64::from(r)],
                    )?;
                }
                for i in 0..count {
                    let idx = u128::from(i);
                    let ts = i64::from(i);
                    let action_id = Uuid::from_u128(0x5501_0000 + idx).to_string();
                    let pub_id = Uuid::from_u128(0x5502_0000 + idx).to_string();
                    let pub_cmd_id = Uuid::from_u128(0x5502_8000 + idx).to_string();
                    let pub_receipt_id = Uuid::from_u128(0x5502_9000 + idx).to_string();
                    let use_id = Uuid::from_u128(0x5503_0000 + idx).to_string();
                    let use_cmd_id = Uuid::from_u128(0x5503_8000 + idx).to_string();
                    let use_receipt_id = Uuid::from_u128(0x5503_9000 + idx).to_string();
                    let dr_id = Uuid::from_u128(0x5505_0000 + u128::from(i / 2)).to_string();

                    tx.execute(
                        "INSERT INTO actions(action_id, origin_kind, control_principal_id, run_id, step_id, invocation_id, attempt_id, replay_worker_id, action_type, payload_hash, authorization_ref, policy_revision, resource_lease_id, authority_generation, daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key, revision, created_at_ms, project_id, subject_kind, subject_id, updated_at_ms)
                         VALUES(?1, 'control_plane', ?2, ?3, NULL, NULL, NULL, NULL, 'rapprocher', ?4, NULL, 1, NULL, ?5, 1, 1, 'observed_success', 'manual_reconciliation', NULL, 1, ?6, ?7, 'run', ?3, ?6)",
                        params![action_id, user_p, run_id, payload_hash, auth, ts, project_id],
                    )?;
                    tx.execute(
                        "INSERT INTO command_receipts(actor_id, command_id, authority_generation, receipt_id, request_id, command_type, command_digest, aggregate_id, state, response_state, response_json, response_retained_until_ms, first_event_seq, last_event_seq, committed_at_ms)
                         VALUES('m232-fixture-actor', ?1, ?2, ?3, ?1, 'PublishCandidate', ?4, ?5, 'completed', 'full', '{}', 999999999, 1, 1, ?6)",
                        params![pub_cmd_id, auth, pub_receipt_id, payload_hash, pub_id, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO integration_publications(publication_id, candidate_id, candidate_revision, project_id, repo_id, target_ref, action_id, lease_id, lease_epoch, scope_id, state, reconciliation_status, observed_old_oid_json, observed_new_oid_json, evidence_id, command_receipt_id, revision, created_at_ms, updated_at_ms)
                         VALUES(?1, ?2, 1, ?3, 'Échéances & Prévision', 'Toulouse <équipe>', ?4, ?5, 1, 'scope-1', 'published', NULL, NULL, NULL, NULL, ?6, 1, ?7, ?7)",
                        params![pub_id, candidate_id, project_id, action_id, lease_id, pub_receipt_id, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO command_receipts(actor_id, command_id, authority_generation, receipt_id, request_id, command_type, command_digest, aggregate_id, state, response_state, response_json, response_retained_until_ms, first_event_seq, last_event_seq, committed_at_ms)
                         VALUES('m232-fixture-actor', ?1, ?2, ?3, ?1, 'RecordDiscoveryUse', ?4, ?5, 'completed', 'full', '{}', 999999999, 1, 1, ?6)",
                        params![use_cmd_id, auth, use_receipt_id, payload_hash, use_id, ts],
                    )?;
                    tx.execute(
                        "INSERT INTO discovery_uses(use_id, discovery_receipt_id, project_id, use_kind, predecessor_use_id, action_id, target_kind, target_id, target_version, target_digest, before_cursor_json, after_cursor_json, command_receipt_id, recorded_at_ms)
                         VALUES(?1, ?2, ?3, 'creation_observation', NULL, ?4, 'mission', ?5, '1', NULL, NULL, NULL, ?6, ?7)",
                        params![use_id, dr_id, project_id, action_id, mission_id, use_receipt_id, ts],
                    )?;
                }
                Ok(())
            })?;
        Ok(())
    }

    fn seed_missing_evidence(&self, count: u32) -> TestResult {
        let run_id = self.run_id.to_string();
        let obs_hash = self.obs_hash.as_prefixed_str();
        let producer = self.user_principal.clone();
        self.store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                for i in 0..count {
                    let ev_id = Uuid::from_u128(0x5506_0000 + u128::from(i)).to_string();
                    tx.execute(
                        "INSERT INTO evidence(evidence_id, kind, action_id, run_id, snapshot_ref, object_hash, producer_id, observed_at_ms, schema_version, supersedes_id, availability)
                         VALUES(?1, 'observation', NULL, ?2, 'snap-missing', ?3, ?4, ?5, 1, NULL, 'purged')",
                        params![ev_id, run_id, obs_hash, producer, i64::from(i)],
                    )?;
                }
                Ok(())
            })?;
        Ok(())
    }

    fn create_report(
        &self,
        seed: u128,
        subject_kind: &str,
        subject_id: &str,
        format: ReportFormat,
        sections: &[&str],
    ) -> Result<Uuid, Box<dyn Error>> {
        let res = self
            .store
            .create_report_snapshot(CreateReportSnapshotRequest {
                actor_id: self.actor.clone(),
                command_id: CommandId::from_u128(0x5509_0000 + seed),
                request_id: RequestId::from_uuid(Uuid::from_u128(0x5509_8000 + seed)),
                authority_generation: self.auth,
                project_id: Some(self.project_id),
                subject_kind: subject_kind.to_owned(),
                subject_id: subject_id.to_owned(),
                boundary: REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
                sections: sections.iter().map(|s| (*s).to_owned()).collect(),
                format,
                created_by_principal_id: self.user_principal.clone(),
            })?;
        Ok(res.report.report_id)
    }

    fn read_json(&self, report_id: Uuid) -> Result<Value, Box<dyn Error>> {
        let detail = self.store.get_report_snapshot(report_id)?;
        let text = detail
            .value
            .content_utf8
            .as_deref()
            .ok_or("contenu UTF-8 du rapport absent")?;
        Ok(serde_json::from_str(text)?)
    }
}

fn publish_cas(store: &UnleashStore, bytes: &[u8]) -> Result<Sha256Digest, Box<dyn Error>> {
    let hash = Sha256Digest::from_bytes(bytes);
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash: hash,
        byte_length: u64::try_from(bytes.len())?,
        media_type: String::from("application/json"),
        owner_kind: String::from("evidence"),
        owner_id: String::from("m232-fixture"),
    })?;
    store.write_prepared_object_bytes(&handle, bytes)?;
    store.publish_object_reference(PublishObjectReferenceRequest {
        pin_id: handle.pin_id,
        object_hash: hash,
        object_generation: handle.object_generation,
        owner_kind: String::from("evidence"),
        owner_id: String::from("m232-fixture"),
        source_field: String::from("object_hash"),
    })?;
    Ok(hash)
}

#[test]
fn fiab_1114_compare_reports_parses_json_markdown_and_html_sections() -> TestResult {
    let fx = ReportFixture::new("m232-fiab-1114")?;
    fx.seed_actions_publications_and_discovery(1)?;
    let run_s = fx.run_id.to_string();

    let mut same_reports = Vec::new();
    for (idx, fmt) in [
        ReportFormat::Json,
        ReportFormat::Markdown,
        ReportFormat::Html,
    ]
    .into_iter()
    .enumerate()
    {
        same_reports.push(fx.create_report(
            idx as u128 + 1,
            "run",
            &run_s,
            fmt,
            &["deliverables"],
        )?);
    }

    fx.store
        .execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
            tx.execute("UPDATE integration_publications SET state = 'failed'", [])?;
            Ok(())
        })?;
    let altered = fx.create_report(10, "run", &run_s, ReportFormat::Json, &["deliverables"])?;

    for (i, &left) in same_reports.iter().enumerate() {
        for (j, &right) in same_reports.iter().enumerate() {
            let cmp = fx.store.compare_reports(left, right)?;
            assert_eq!(
                cmp.value.section_diffs.first().map(|d| d.status.as_str()),
                Some("unchanged"),
                "FIAB-1114: même section formats ({i}, {j}) doit être unchanged"
            );
        }
        let cmp_altered = fx.store.compare_reports(left, altered)?;
        assert_eq!(
            cmp_altered
                .value
                .section_diffs
                .first()
                .map(|d| d.status.as_str()),
            Some("modified"),
            "FIAB-1114: contenu modifié depuis format {i} doit être modified"
        );
    }
    Ok(())
}

#[test]
fn fiab_1115_compare_reports_marks_missing_requested_section_unavailable() -> TestResult {
    let fx = ReportFixture::new("m232-fiab-1115")?;
    let run_s = fx.run_id.to_string();

    let rep_missing = fx.create_report(1, "run", &run_s, ReportFormat::Json, &["outcome"])?;
    let rep_present = fx.create_report(2, "run", &run_s, ReportFormat::Json, &["outcome"])?;
    let rep_other = fx.create_report(3, "run", &run_s, ReportFormat::Json, &["evidence"])?;

    let missing_hash = fx
        .store
        .get_report_snapshot(rep_missing)?
        .value
        .report
        .content_hash
        .as_prefixed_str();
    let rel_path: String =
        fx.store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                let p: String = tx.query_row(
                    "SELECT relative_path FROM object_records WHERE object_hash = ?1",
                    [missing_hash],
                    |r| r.get(0),
                )?;
                Ok(p)
            })?;
    fs::remove_file(fx.cfg.artifacts_dir.join(rel_path))?;

    let control = fx.store.compare_reports(rep_present, rep_other)?;
    assert!(
        control
            .value
            .section_diffs
            .iter()
            .any(|d| d.section == "evidence" && d.status == "added")
    );
    assert!(
        control
            .value
            .section_diffs
            .iter()
            .any(|d| d.section == "outcome" && d.status == "removed")
    );

    for (left, right) in [(rep_missing, rep_present), (rep_present, rep_missing)] {
        let cmp = fx.store.compare_reports(left, right)?;
        assert_eq!(cmp.value.missing_sources.len(), 1);
        assert_eq!(
            cmp.value.section_diffs.first().map(|d| d.status.as_str()),
            Some("unavailable"),
            "FIAB-1115: section demandée mais non lisible doit être unavailable"
        );
    }
    Ok(())
}

#[test]
fn fiab_1116_report_totals_count_all_rows_beyond_50_row_extract_limit() -> TestResult {
    let fx_items = ReportFixture::new("m232-fiab-1116-items")?;
    fx_items.seed_actions_publications_and_discovery(101)?;
    let run_s = fx_items.run_id.to_string();
    let rep_id = fx_items.create_report(
        1,
        "run",
        &run_s,
        ReportFormat::Json,
        &["deliverables", "discovery"],
    )?;
    let doc = fx_items.read_json(rep_id)?;
    assert_eq!(doc.pointer("/status"), Some(&json!("complete")));
    assert_eq!(
        doc.pointer("/sections/deliverables/items_count"),
        Some(&json!(101))
    );
    assert_eq!(
        doc.pointer("/sections/deliverables/publications_count"),
        Some(&json!(101))
    );
    assert_eq!(
        doc.pointer("/sections/deliverables/publications")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(50)
    );
    assert_eq!(
        doc.pointer("/sections/discovery/uses_count"),
        Some(&json!(101))
    );
    assert_eq!(
        doc.pointer("/sections/discovery/distinct_receipts_count"),
        Some(&json!(51))
    );
    assert_eq!(
        doc.pointer("/sections/discovery/uses")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(50)
    );

    let fx_missing = ReportFixture::new("m232-fiab-1116-missing")?;
    fx_missing.seed_missing_evidence(111)?;
    let run_m = fx_missing.run_id.to_string();
    let rep_m = fx_missing.create_report(
        2,
        "run",
        &run_m,
        ReportFormat::Json,
        &["evidence", "uncertainties"],
    )?;
    let doc_m = fx_missing.read_json(rep_m)?;
    assert_eq!(doc_m.pointer("/status"), Some(&json!("partial")));
    assert_eq!(
        doc_m.pointer("/sections/evidence/missing_count"),
        Some(&json!(111))
    );
    assert_eq!(
        doc_m.pointer("/sections/uncertainties/missing_sources_count"),
        Some(&json!(111))
    );
    assert!(
        doc_m
            .pointer("/missing_sources")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.len() <= 50)
    );
    Ok(())
}

#[test]
fn fiab_1117_automation_report_retains_run_evidence_and_partial_status() -> TestResult {
    let fx = ReportFixture::new("m232-fiab-1117")?;
    fx.seed_actions_publications_and_discovery(1)?;
    fx.seed_missing_evidence(1)?;
    let run_s = fx.run_id.to_string();
    let obs_hash = fx.obs_hash.as_prefixed_str();
    let producer = fx.user_principal.clone();
    fx.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            for (idx, kind) in [(0_u32, "observation"), (1, "claim"), (2, "judgment")] {
                tx.execute(
                    "INSERT INTO evidence(evidence_id, kind, action_id, run_id, snapshot_ref, object_hash, producer_id, observed_at_ms, schema_version, supersedes_id, availability)
                     VALUES(?1, ?2, NULL, ?3, 'snap-auto', ?4, ?5, ?6, 1, NULL, 'available')",
                    params![
                        Uuid::from_u128(0x5507_0000 + u128::from(idx)).to_string(),
                        kind,
                        run_s,
                        obs_hash,
                        producer,
                        i64::from(idx)
                    ],
                )?;
            }
            Ok(())
        })?;

    let run_id_s = fx.run_id.to_string();
    let sections = ["outcome", "evidence", "uncertainties", "deliverables"];
    let rep_run = fx.create_report(1, "run", &run_id_s, ReportFormat::Json, &sections)?;
    let rep_auto = fx.create_report(2, "automation", &run_id_s, ReportFormat::Json, &sections)?;

    let doc_run = fx.read_json(rep_run)?;
    let doc_auto = fx.read_json(rep_auto)?;
    assert_eq!(doc_run.pointer("/status"), Some(&json!("partial")));
    assert_eq!(doc_auto.pointer("/status"), Some(&json!("partial")));
    assert_eq!(
        doc_auto.pointer("/sections/evidence"),
        doc_run.pointer("/sections/evidence")
    );
    assert_eq!(
        doc_auto.pointer("/sections/evidence/observations_count"),
        Some(&json!(1))
    );
    assert_eq!(
        doc_auto.pointer("/sections/evidence/claims_count"),
        Some(&json!(1))
    );
    assert_eq!(
        doc_auto.pointer("/sections/evidence/judgments_count"),
        Some(&json!(1))
    );
    assert_eq!(
        doc_auto.pointer("/sections/evidence/missing_count"),
        Some(&json!(1))
    );
    assert_eq!(
        doc_auto.pointer("/sections/uncertainties/missing_sources_count"),
        Some(&json!(1))
    );
    Ok(())
}

#[test]
fn fiab_1118_outcome_latest_verdict_follows_durable_event_sequence() -> TestResult {
    for (case_idx, times) in [(0_u32, [7_i64, 8_i64]), (1, [7, 7]), (2, [8, 7])] {
        let fx = ReportFixture::new(&format!("m232-fiab-1118-{case_idx}"))?;
        let auth = fx.auth.to_string();
        let project_id = fx.project_id.to_string();
        let mission_id = fx.mission_id.to_string();
        let user_p = fx.user_principal.clone();
        let digest = fx.obs_hash.as_prefixed_str();

        fx.store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                let rows = [(0_u32, "rework", times[0]), (1_u32, "accept", times[1])];
                for (i, verdict, ts) in rows {
                    let cmd_id = Uuid::from_u128(0x5508_1000 + u128::from(i)).to_string();
                    let receipt_id = ReceiptId::from_u128(0x5508_2000 + u128::from(i)).to_string();
                    // ID lexicalement plus petit pour `accept` afin d'éprouver l'indépendance vis-à-vis de decision_id.
                    let decision_id = Uuid::from_u128(0x5508_9000 - u128::from(i)).to_string();
                    tx.execute(
                        "INSERT INTO command_receipts(actor_id, command_id, authority_generation, receipt_id, request_id, command_type, command_digest, aggregate_id, state, response_state, response_json, response_retained_until_ms, first_event_seq, last_event_seq, committed_at_ms)
                         VALUES('m232-fixture-actor', ?1, ?2, ?3, ?1, 'RecordMissionDecision', ?4, ?5, 'completed', 'full', '{}', 999999999, ?6, ?6, ?7)",
                        params![
                            cmd_id,
                            auth,
                            receipt_id,
                            digest,
                            mission_id,
                            41 + i64::from(i),
                            ts
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO domain_decisions(decision_id, decision_kind, project_id, subject_kind, subject_id, verdict, owner_epoch, reviewed_revision, evidence_bundle_id, reason, payload_json, decided_by_principal_id, command_receipt_id, created_at_ms)
                         VALUES(?1, 'mission_decision', ?2, 'mission', ?3, ?4, 0, ?5, NULL, 'r5', '{}', ?6, ?7, ?8)",
                        params![
                            decision_id,
                            project_id,
                            mission_id,
                            verdict,
                            4 + i64::from(i),
                            user_p,
                            receipt_id,
                            ts
                        ],
                    )?;
                }
                Ok(())
            })?;

        let mission_s = fx.mission_id.to_string();
        let rep = fx.create_report(1, "mission", &mission_s, ReportFormat::Json, &["outcome"])?;
        let doc = fx.read_json(rep)?;
        assert_eq!(
            doc.pointer("/sections/outcome/decisions_count"),
            Some(&json!(2))
        );
        assert_eq!(
            doc.pointer("/sections/outcome/latest_verdict"),
            Some(&json!("accept")),
            "FIAB-1118: horloge {times:?} doit conserver le verdict accept (last_event_seq=42)"
        );
    }
    Ok(())
}
