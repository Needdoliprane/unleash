// SPDX-License-Identifier: Apache-2.0
//! Persistance transactionnelle F008 des scellements pré-effet, lecture des preuves
//! d'exécution et enregistrement causal des jugements de vérité du harness.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, AuthorityGeneration, ProjectId, RunId, Sequence, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    EventCursor, MAX_FRAME_BYTES, ReasonCode, canonical_sha256, canonicalize_to_vec,
    parse_json_value_strict,
};
use uuid::Uuid;

use crate::commands::{DaemonStateRow, read_daemon_state_conn, read_daemon_state_tx};
use crate::objects::{
    PrepareObjectRequest, PreparedObjectHandle, PublishObjectReferenceRequest,
    read_verified_evidence_bytes_bounded, tx_prepare_object, tx_publish_object_reference,
    write_prepared_object_bytes_to_disk,
};
use crate::{StoreConfig, StoreError, UnleashStore, WriteCriticality};

use super::super::{integer, unsigned};
use super::output::{ATTEMPT_OWNER, output_unavailable};
use super::{WorkerLaunchPreparation, WorkerProcessObservation, commit_worker_running};

pub(super) struct StagedTruthJudgment {
    pub(super) judgment_uuid: Uuid,
    pub(super) snapshot_ref: Option<String>,
    pub(super) event_payload: Value,
    pub(super) handle: PreparedObjectHandle,
}

struct PreStagedSeal {
    slot: String,
    rule_ids: Value,
    contract_ref: Value,
    expectation: Value,
    exp_ev_id: Uuid,
    bind_ev_id: Uuid,
    exp_handle: PreparedObjectHandle,
}

impl UnleashStore {
    /// Lit dans un snapshot cohérent le profil de contrat épinglé, le bundle effectif
    /// et les attentes d'exécution vivantes d'une tâche admise avant son démarrage.
    ///
    /// Retourne une liste vide si l'invocation n'est pas liée à une tâche workflow
    /// portant un skill d'entrée.
    ///
    /// # Errors
    /// Refuse un contrat introuvable/révoqué, un objet CAS corrompu ou l'échec du résolveur.
    pub fn prepare_worker_pre_dispatch_seal(
        &self,
        preparation: &WorkerLaunchPreparation,
        resolve: impl FnOnce(&Value, Option<&Value>, &[Value], &Value) -> Result<Vec<Value>, StoreError>,
    ) -> Result<Vec<Value>, StoreError> {
        let Some(task) = preparation.workflow_task() else {
            return Ok(Vec::new());
        };
        if task.entry_skill().is_none() {
            return Ok(Vec::new());
        }
        let contract_version_id = task.contract_version_id().to_owned();
        let inv_id = preparation.invocation_id;
        let run_id = task.run_id();
        let config = self.config().clone();
        let (profile_val, bundle_val, db_expectations, seal_meta) =
            self.read_snapshot(|conn, _| {
                let row: Option<(String, String)> = conn
                    .query_row(
                        "SELECT content_hash, publication_state FROM registry_versions
                          WHERE registry_version_id = ?1
                            AND entry_kind IN ('contract', 'contract_profile')",
                        [&contract_version_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((hash_str, pub_state)) = row else {
                    return Err(StoreError::ContractViolation {
                        reason: Some(ReasonCode::ContractRejected),
                        message: String::from("profil de contrat introuvable avant dispatch"),
                    });
                };
                if pub_state == "revoked" {
                    return Err(StoreError::CapabilityDenied {
                        reason: ReasonCode::DefinitionRevoked,
                        message: String::from("profil de contrat révoqué avant dispatch"),
                    });
                }
                let profile_hash: Sha256Digest = hash_str.parse()?;
                let profile_val = read_cas_json_strict(conn, &config, profile_hash)?;
                let bundle_hash_opt: Option<String> = conn
                    .query_row(
                        "SELECT b.content_object_hash
                           FROM invocations i
                           JOIN effective_bundles b ON b.bundle_hash = i.effective_bundle_hash
                          WHERE i.invocation_id = ?1",
                        [inv_id.to_string()],
                        |r| r.get(0),
                    )
                    .optional()?;
                let bundle_val = match bundle_hash_opt {
                    Some(h) => {
                        let d: Sha256Digest = h.parse()?;
                        Some(read_cas_json_strict(conn, &config, d)?)
                    }
                    None => None,
                };
                let (mission_id, project_id, run_bundle_hash): (String, String, String) = conn
                    .query_row(
                        "SELECT wr.mission_id, m.project_id, wr.effective_bundle_hash
                           FROM workflow_runs wr
                           JOIN missions m ON m.mission_id = wr.mission_id
                          WHERE wr.run_id = ?1",
                        [run_id.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )?;
                let mission_manifest_hash: Option<String> = conn
                    .query_row(
                        "SELECT object_hash
                           FROM object_references
                          WHERE owner_kind = 'mission'
                            AND owner_id = ?1
                            AND source_field LIKE 'scope_manifest%'
                            AND state = 'live'
                          ORDER BY source_field DESC
                          LIMIT 1",
                        [&mission_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let db_expectations = read_run_expected_executions_conn(conn, &config, run_id)?;
                let seal_meta = json!({
                    "mission_id": mission_id,
                    "project_id": project_id,
                    "profile_hash": profile_hash.as_prefixed_str(),
                    "bundle_hash": run_bundle_hash,
                    "mission_manifest_hash": mission_manifest_hash,
                });
                Ok((profile_val, bundle_val, db_expectations, seal_meta))
            })?;
        resolve(
            &profile_val,
            bundle_val.as_ref(),
            &db_expectations,
            &seal_meta,
        )
    }

    /// Engage atomiquement la transition `running` du worker et scelle avant tout effet externe
    /// ses attentes d'exécution (`ExpectedTestExecution` + `SealedExecutionBinding` + événement
    /// `ExecutionBindingSealed`) avec le curseur exact du journal et un `action_id` UUID valide.
    ///
    /// Si l'un des scellements échoue, la transaction entière (y compris `InvocationStarted`)
    /// est annulée et aucun pin de préparation n'est conservé.
    ///
    /// # Errors
    /// Refuse une admission obsolète, une divergence de contexte/contrat ou toute erreur CAS/SQL.
    pub fn commit_invocation_worker_running_and_seal(
        &self,
        preparation: WorkerLaunchPreparation,
        identity: WorkerProcessObservation,
        prepared_seals: Vec<Value>,
        seal_builder: impl Fn(&Value, &str, &str, u64) -> Result<Value, StoreError> + Send + 'static,
    ) -> Result<EventCursor, StoreError> {
        if prepared_seals.is_empty() {
            return self.commit_invocation_worker_running(preparation, identity);
        }
        let task = preparation.workflow_task().ok_or_else(output_unavailable)?;
        let run_id = task.run_id();
        let inv_id = preparation.invocation_id;
        let attempt_id = preparation.attempt_id;
        let attempt_str = attempt_id.to_string();
        let prepared_rev = preparation.prepared_revision.as_u64();
        let run_prep = if task.native_sequence_definition().is_some() {
            preparation
        } else {
            preparation.without_workflow_task()
        };
        let staged = stage_pre_dispatch_expectations(self, &attempt_str, prepared_seals)?;
        let exp_pins: Vec<String> = staged
            .iter()
            .map(|entry| entry.exp_handle.pin_id.clone())
            .collect();
        let config = self.config().clone();
        let tx_res = self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            let start_cursor = commit_worker_running(tx, &config, now, &run_prep, &identity)?;
            ensure_harness_system_principal_tx(tx, now)?;
            let daemon = read_daemon_state_tx(tx)?;
            if daemon.stream_id != start_cursor.stream_id {
                return Err(output_unavailable());
            }
            let seq_i64 = integer(start_cursor.sequence.as_u64())?;
            let (start_ev_id, correlation_id, project_raw): (String, String, Option<String>) = tx
                .query_row(
                "SELECT event_id, correlation_id, project_id
                       FROM events
                      WHERE stream_id = ?1 AND sequence = ?2",
                params![daemon.stream_id.to_string(), seq_i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let project_id = project_raw
                .as_deref()
                .map(str::parse::<ProjectId>)
                .transpose()?;
            let stream_str = daemon.stream_id.to_string();
            for entry in &staged {
                let item_input = json!({
                    "slot": entry.slot,
                    "expectation": entry.expectation,
                    "rule_ids": entry.rule_ids,
                    "contract_ref": entry.contract_ref,
                    "invocation_id": inv_id,
                    "attempt_id": attempt_id,
                    "prepared_revision": prepared_rev,
                });
                let expected_seq = next_events_sequence_tx(tx)?;
                let action_id = ActionId::from_uuid(config.id_generator.new_uuid()).to_string();
                let binding_val = seal_builder(&item_input, &action_id, &stream_str, expected_seq)?;
                commit_one_pre_dispatch_seal_tx(
                    tx,
                    &config,
                    (&daemon, now),
                    (run_id, inv_id, attempt_id, project_id),
                    (&attempt_str, &start_ev_id, &correlation_id, &action_id),
                    expected_seq,
                    entry,
                    &binding_val,
                )?;
            }
            Ok(start_cursor)
        });
        if tx_res.is_err() {
            for pin_id in &exp_pins {
                let _ = self.release_pin(pin_id);
            }
        }
        tx_res
    }

    /// Lit dans un snapshot cohérent toutes les preuves F008 du run associées à la tentative
    /// courante : contexte, attentes, bindings scellés sur le flux actif, observations avec
    /// curseur strict et claims déposés.
    ///
    /// Les documents stockés corrompus sont remontés explicitement avec `corrupt_error` afin
    /// que le moteur conclue à `fail` (`EvidenceProjectionInvalid`) et jamais `unknown`.
    ///
    /// # Errors
    /// Retourne une erreur si l'état `SQLite` du daemon ou de la tentative est illisible.
    pub fn read_worker_truth_evidence(
        &self,
        preparation: &WorkerLaunchPreparation,
    ) -> Result<Value, StoreError> {
        let task = preparation.workflow_task().ok_or_else(output_unavailable)?;
        let run_str = task.run_id().to_string();
        let inv_id_str = preparation.invocation_id.to_string();
        let attempt_id_str = preparation.attempt_id.to_string();
        let config = self.config().clone();
        self.read_snapshot(|conn, _| {
            let daemon = read_daemon_state_conn(conn)?;
            let stream_str = daemon.stream_id.to_string();
            let context_doc =
                read_cas_json_strict(conn, &config, preparation.context_manifest_digest)
                    .ok()
                    .unwrap_or(Value::Null);
            let bindings = read_worker_bindings_conn(
                conn,
                &stream_str,
                &run_str,
                &inv_id_str,
                &attempt_id_str,
            )?;
            let (expectations, observations) =
                read_worker_observations_conn(conn, &config, &stream_str, &run_str)?;
            let claims = read_worker_claims_conn(conn, &config, &run_str)?;

            Ok(json!({
                "context": context_doc,
                "expectations": expectations,
                "bindings": bindings,
                "observations": observations,
                "claims": claims,
            }))
        })
    }
}

fn read_worker_bindings_conn(
    conn: &Connection,
    stream_str: &str,
    run_str: &str,
    inv_id_str: &str,
    attempt_id_str: &str,
) -> Result<Vec<Value>, StoreError> {
    let mut bind_stmt = conn.prepare(
        "SELECT sequence, payload_json
           FROM events
          WHERE event_type = 'ExecutionBindingSealed'
            AND stream_id = ?1
            AND json_extract(payload_json, '$.run_id') = ?2
            AND (json_extract(payload_json, '$.invocation_id') IS NULL
                 OR json_extract(payload_json, '$.invocation_id') = ?3)
            AND (json_extract(payload_json, '$.attempt_id') IS NULL
                 OR json_extract(payload_json, '$.attempt_id') = ?4)
          ORDER BY sequence ASC",
    )?;
    let bind_rows = bind_stmt
        .query_map(
            params![stream_str, run_str, inv_id_str, attempt_id_str],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let mut bindings = Vec::with_capacity(bind_rows.len());
    for (seq_i64, ev_json) in bind_rows {
        let Ok(ev_val) = parse_json_value_strict(&ev_json) else {
            bindings
                .push(json!({ "corrupt_error": "événement ExecutionBindingSealed JSON invalide" }));
            continue;
        };
        let Some(mut binding_val) = ev_val.get("binding").cloned() else {
            bindings
                .push(json!({ "corrupt_error": "champ binding absent de ExecutionBindingSealed" }));
            continue;
        };
        let Ok(seq_u64) = u64::try_from(seq_i64) else {
            bindings.push(json!({ "corrupt_error": "séquence ExecutionBindingSealed négative" }));
            continue;
        };
        if let Some(obj) = binding_val.as_object_mut() {
            obj.insert(
                String::from("sealed_cursor"),
                json!({ "stream_id": stream_str, "sequence": seq_u64 }),
            );
        }
        bindings.push(json!({ "binding": binding_val }));
    }
    Ok(bindings)
}

fn read_worker_observations_conn(
    conn: &Connection,
    config: &StoreConfig,
    stream_str: &str,
    run_str: &str,
) -> Result<(Vec<Value>, Vec<Value>), StoreError> {
    let mut obs_stmt = conn.prepare(
        "SELECT e.evidence_id, e.object_hash, ev.stream_id, ev.sequence
           FROM evidence e
           LEFT JOIN principals p ON p.principal_id = e.producer_id
           LEFT JOIN object_records o ON o.object_hash = e.object_hash
           LEFT JOIN events ev ON ev.stream_id = ?2
                AND ev.aggregate_type = 'evidence'
                AND ev.aggregate_id = e.evidence_id
                AND ev.event_type = 'ObservationRecorded'
          WHERE e.kind = 'observation'
            AND e.run_id = ?1
            AND e.availability = 'available'
            AND o.state = 'live'
            AND COALESCE(p.principal_kind, CASE WHEN e.producer_id = 'system:harness' THEN 'system' ELSE '' END) IN ('service', 'system')
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
          ORDER BY COALESCE(ev.sequence, 0) ASC, e.observed_at_ms ASC",
    )?;
    let obs_rows = obs_stmt
        .query_map(params![run_str, stream_str], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut expectations = Vec::new();
    let mut observations = Vec::new();
    for (ev_id, hash_str, ev_stream, ev_seq) in obs_rows {
        let doc = match hash_str
            .parse::<Sha256Digest>()
            .map_err(StoreError::from)
            .and_then(|d| read_cas_json_strict(conn, config, d))
        {
            Ok(doc) => doc,
            Err(err) => {
                observations.push(json!({
                    "evidence_id": ev_id,
                    "corrupt_error": err.to_string(),
                }));
                continue;
            }
        };
        match doc.get("schema_version").and_then(Value::as_str) {
            Some("unleash.expected-test-execution.v1") => expectations.push(doc),
            Some("unleash.expected-execution-binding.v1") => {}
            _ => observations.push(json!({
                "evidence_id": ev_id,
                "stream_id": ev_stream,
                "sequence": ev_seq,
                "doc": doc,
            })),
        }
    }
    Ok((expectations, observations))
}

fn read_worker_claims_conn(
    conn: &Connection,
    config: &StoreConfig,
    run_str: &str,
) -> Result<Vec<Value>, StoreError> {
    let mut claim_stmt = conn.prepare(
        "SELECT e.evidence_id, e.object_hash
           FROM evidence e
           LEFT JOIN object_records o ON o.object_hash = e.object_hash
          WHERE e.kind = 'claim'
            AND e.run_id = ?1
            AND e.availability = 'available'
            AND o.state = 'live'
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
          ORDER BY e.observed_at_ms ASC",
    )?;
    let claim_rows = claim_stmt
        .query_map([run_str], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut claims = Vec::with_capacity(claim_rows.len());
    for (ev_id, hash_str) in claim_rows {
        match hash_str
            .parse::<Sha256Digest>()
            .map_err(StoreError::from)
            .and_then(|d| read_cas_json_strict(conn, config, d))
        {
            Ok(doc) => claims.push(json!({
                "evidence_id": ev_id,
                "doc": doc,
            })),
            Err(err) => claims.push(json!({
                "evidence_id": ev_id,
                "corrupt_error": err.to_string(),
            })),
        }
    }
    Ok(claims)
}

pub(super) fn stage_truth_judgment_cas(
    store: &UnleashStore,
    config: &StoreConfig,
    run_id: RunId,
    preparation: &WorkerLaunchPreparation,
    judgment_spec: &Value,
) -> Result<StagedTruthJudgment, StoreError> {
    let snapshot_ref = judgment_spec
        .get("snapshot_ref")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let body = judgment_spec.get("doc").ok_or_else(output_unavailable)?;
    let verdict_str = body
        .get("verdict")
        .and_then(Value::as_str)
        .ok_or_else(output_unavailable)?;
    let claim_ids = body.get("claim_ids").cloned().unwrap_or_else(|| json!([]));
    let observation_ids = body
        .get("observation_ids")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let sealed_binding_ids = body
        .get("sealed_binding_ids")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let truth_eval = body
        .get("truth_evaluation")
        .cloned()
        .ok_or_else(output_unavailable)?;
    let overall_status = truth_eval
        .get("overall_status")
        .and_then(Value::as_str)
        .ok_or_else(output_unavailable)?;
    let completion_decision = truth_eval
        .get("completion_decision")
        .and_then(Value::as_str)
        .ok_or_else(output_unavailable)?;
    let contract_ref = body
        .get("contract_ref")
        .cloned()
        .ok_or_else(output_unavailable)?;

    let judgment_uuid = config.id_generator.new_uuid();
    let cas_doc = json!({
        "judgment_id": judgment_uuid.to_string(),
        "run_id": run_id,
        "invocation_id": preparation.invocation_id,
        "attempt_id": preparation.attempt_id,
        "contract_ref": contract_ref,
        "verdict": verdict_str,
        "claim_ids": claim_ids,
        "observation_ids": observation_ids,
        "sealed_binding_ids": sealed_binding_ids,
        "truth_evaluation": truth_eval,
        "authority_ref": "system:harness",
    });
    let bytes = canonicalize_to_vec(&cas_doc)?;
    let handle = stage_cas_bytes(
        store,
        &bytes,
        "application/json",
        "evidence",
        &judgment_uuid.to_string(),
    )?;
    let event_payload = json!({
        "judgment_evidence_id": judgment_uuid,
        "verdict": verdict_str,
        "claim_ids": cas_doc.get("claim_ids").cloned().unwrap_or_else(|| json!([])),
        "observation_ids": cas_doc.get("observation_ids").cloned().unwrap_or_else(|| json!([])),
        "sealed_binding_ids": cas_doc.get("sealed_binding_ids").cloned().unwrap_or_else(|| json!([])),
        "overall_status": overall_status,
        "completion_decision": completion_decision,
    });
    Ok(StagedTruthJudgment {
        judgment_uuid,
        snapshot_ref,
        event_payload,
        handle,
    })
}

pub(super) fn persist_truth_judgment_in_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    (daemon, now): (&DaemonStateRow, TimestampMs),
    (run_id, project_id): (RunId, ProjectId),
    verdict_cause: EventCursor,
    staged: &StagedTruthJudgment,
) -> Result<(EventCursor, bool), StoreError> {
    let stream_str = daemon.stream_id.to_string();
    let verdict_seq_i64 = integer(verdict_cause.sequence.as_u64())?;
    let (cause_ev_id, corr_id): (String, String) = tx.query_row(
        "SELECT event_id, correlation_id FROM events WHERE stream_id = ?1 AND sequence = ?2",
        params![stream_str, verdict_seq_i64],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let existing_seq: Option<i64> = tx
        .query_row(
            "SELECT sequence FROM events
              WHERE stream_id = ?1 AND causation_kind = 'event' AND causation_id = ?2
                AND event_type = 'ContractualJudgmentRecorded'",
            params![stream_str, cause_ev_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(seq) = existing_seq {
        return Ok((
            EventCursor::new(daemon.stream_id, Sequence::new(unsigned(seq)?)),
            false,
        ));
    }

    ensure_harness_system_principal_tx(tx, now)?;
    let obj_hash = tx_publish_staged_object(
        tx,
        config.id_generator.as_ref(),
        now,
        daemon.authority_generation,
        &staged.handle,
        "evidence",
        &staged.judgment_uuid.to_string(),
        "object_hash",
    )?;
    tx.execute(
        "INSERT INTO evidence(
            evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
            producer_id, observed_at_ms, schema_version, supersedes_id, availability
         ) VALUES(?1, 'judgment', NULL, ?2, ?3, ?4, 'system:harness', ?5, 1, NULL, 'available')",
        params![
            staged.judgment_uuid.to_string(),
            run_id.to_string(),
            staged.snapshot_ref.as_deref(),
            obj_hash.as_prefixed_str(),
            now.as_i64(),
        ],
    )?;
    let cursor = insert_evidence_event_and_outbox_tx(
        tx,
        config,
        (daemon, now),
        &staged.judgment_uuid.to_string(),
        "ContractualJudgmentRecorded",
        project_id,
        "restricted",
        (&cause_ev_id, &corr_id),
        &staged.event_payload,
    )?;
    Ok((cursor, true))
}

fn read_cas_json_strict(
    conn: &Connection,
    config: &StoreConfig,
    digest: Sha256Digest,
) -> Result<Value, StoreError> {
    let bytes = read_verified_evidence_bytes_bounded(conn, config, digest, MAX_FRAME_BYTES)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| StoreError::StorageCorrupt(format!("document CAS non UTF-8 : {e}")))?;
    parse_json_value_strict(text)
        .map_err(|e| StoreError::StorageCorrupt(format!("JSON CAS invalide : {e}")))
}

fn read_run_expected_executions_conn(
    conn: &Connection,
    config: &StoreConfig,
    run_id: RunId,
) -> Result<Vec<Value>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT e.object_hash
           FROM evidence e
           LEFT JOIN principals p ON p.principal_id = e.producer_id
           LEFT JOIN object_records o ON o.object_hash = e.object_hash
          WHERE e.kind = 'observation'
            AND e.run_id = ?1
            AND e.availability = 'available'
            AND o.state = 'live'
            AND COALESCE(p.principal_kind, CASE WHEN e.producer_id = 'system:harness' THEN 'system' ELSE '' END) IN ('service', 'system')
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
          ORDER BY e.observed_at_ms ASC",
    )?;
    let hashes = stmt
        .query_map([run_id.to_string()], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for h in hashes {
        if let Ok(d) = h.parse::<Sha256Digest>()
            && let Ok(val) = read_cas_json_strict(conn, config, d)
            && val.get("schema_version").and_then(Value::as_str)
                == Some("unleash.expected-test-execution.v1")
        {
            out.push(val);
        }
    }
    Ok(out)
}

fn stage_pre_dispatch_expectations(
    store: &UnleashStore,
    attempt_str: &str,
    prepared_seals: Vec<Value>,
) -> Result<Vec<PreStagedSeal>, StoreError> {
    let id_gen = &store.config().id_generator;
    let mut out: Vec<PreStagedSeal> = Vec::with_capacity(prepared_seals.len());
    let mut seen_slots = BTreeSet::new();
    for item in prepared_seals {
        let Some(slot) = item.get("slot").and_then(Value::as_str).map(str::to_owned) else {
            release_staged_seals(store, &out);
            return Err(output_unavailable());
        };
        if !seen_slots.insert(slot.clone()) {
            release_staged_seals(store, &out);
            return Err(output_unavailable());
        }
        let Some(expectation) = item.get("expectation").cloned() else {
            release_staged_seals(store, &out);
            return Err(output_unavailable());
        };
        let Some(rule_ids) = item.get("rule_ids").cloned() else {
            release_staged_seals(store, &out);
            return Err(output_unavailable());
        };
        let Some(contract_ref) = item.get("contract_ref").cloned() else {
            release_staged_seals(store, &out);
            return Err(output_unavailable());
        };
        let exp_bytes = match canonicalize_to_vec(&expectation) {
            Ok(b) => b,
            Err(err) => {
                release_staged_seals(store, &out);
                return Err(err.into());
            }
        };
        let exp_handle = match stage_cas_bytes(
            store,
            &exp_bytes,
            "application/json",
            ATTEMPT_OWNER,
            attempt_str,
        ) {
            Ok(h) => h,
            Err(err) => {
                release_staged_seals(store, &out);
                return Err(err);
            }
        };
        out.push(PreStagedSeal {
            slot,
            rule_ids,
            contract_ref,
            expectation,
            exp_ev_id: id_gen.new_uuid(),
            bind_ev_id: id_gen.new_uuid(),
            exp_handle,
        });
    }
    Ok(out)
}

fn release_staged_seals(store: &UnleashStore, entries: &[PreStagedSeal]) {
    for entry in entries {
        let _ = store.release_pin(&entry.exp_handle.pin_id);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture atomique d'une entrée binding scellé pré-effet (CAS + evidence + événement à séquence exacte)"
)]
fn commit_one_pre_dispatch_seal_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    (daemon, now): (&DaemonStateRow, TimestampMs),
    (run_id, inv_id, attempt_id, project_id): (
        RunId,
        unleash_domain::InvocationId,
        unleash_domain::AttemptId,
        Option<ProjectId>,
    ),
    (attempt_str, start_ev_id, correlation_id, action_id): (&str, &str, &str, &str),
    expected_seq: u64,
    entry: &PreStagedSeal,
    binding_val: &Value,
) -> Result<(), StoreError> {
    if binding_val.get("action_id").and_then(Value::as_str) != Some(action_id)
        || binding_val
            .pointer("/sealed_cursor/stream_id")
            .and_then(Value::as_str)
            != Some(daemon.stream_id.to_string().as_str())
        || binding_val
            .pointer("/sealed_cursor/sequence")
            .and_then(Value::as_u64)
            != Some(expected_seq)
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceProjectionInvalid),
            message: String::from("binding scellé incohérent avec le curseur ou l'action attendus"),
        });
    }
    let snap_id = binding_val
        .pointer("/subject/snapshot_ref/id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(output_unavailable)?;
    let published_bind_hash = publish_seal_cas_and_evidence_tx(
        tx,
        config,
        (daemon, now),
        run_id,
        (attempt_str, snap_id),
        entry,
        binding_val,
    )?;
    insert_sealed_binding_event_tx(
        tx,
        config,
        (daemon, now),
        (run_id, inv_id, attempt_id, project_id),
        (start_ev_id, correlation_id, action_id),
        expected_seq,
        entry,
        published_bind_hash,
        binding_val,
    )
}

fn publish_seal_cas_and_evidence_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    (daemon, now): (&DaemonStateRow, TimestampMs),
    run_id: RunId,
    (attempt_str, snap_id): (&str, &str),
    entry: &PreStagedSeal,
    binding_val: &Value,
) -> Result<Sha256Digest, StoreError> {
    let exp_hash = tx_publish_staged_object(
        tx,
        config.id_generator.as_ref(),
        now,
        daemon.authority_generation,
        &entry.exp_handle,
        ATTEMPT_OWNER,
        attempt_str,
        &format!("expected_execution.{}", entry.slot),
    )?;
    let bind_bytes = canonicalize_to_vec(binding_val)?;
    let bind_hash = Sha256Digest::from_bytes(&bind_bytes);
    let bind_len = u64::try_from(bind_bytes.len()).map_err(|_| output_unavailable())?;
    let bind_handle = tx_prepare_object(
        tx,
        config,
        daemon.authority_generation,
        now,
        &PrepareObjectRequest {
            object_hash: bind_hash,
            byte_length: bind_len,
            media_type: String::from("application/json"),
            owner_kind: ATTEMPT_OWNER.to_owned(),
            owner_id: attempt_str.to_owned(),
        },
    )?;
    if !bind_handle.already_live && bind_handle.is_physical_writer {
        write_prepared_object_bytes_to_disk(config, &bind_handle, &bind_bytes)?;
    }
    let published_bind_hash = tx_publish_staged_object(
        tx,
        config.id_generator.as_ref(),
        now,
        daemon.authority_generation,
        &bind_handle,
        ATTEMPT_OWNER,
        attempt_str,
        &format!("sealed_execution_binding.{}", entry.slot),
    )?;
    for (ev_id, obj_hash) in [
        (&entry.exp_ev_id, exp_hash),
        (&entry.bind_ev_id, published_bind_hash),
    ] {
        tx.execute(
            "INSERT INTO evidence(
                evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                producer_id, observed_at_ms, schema_version, supersedes_id, availability
             ) VALUES(?1, 'observation', NULL, ?2, ?3, ?4, 'system:harness', ?5, 1, NULL, 'available')",
            params![
                ev_id.to_string(),
                run_id.to_string(),
                snap_id,
                obj_hash.as_prefixed_str(),
                now.as_i64(),
            ],
        )?;
    }
    Ok(published_bind_hash)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Émission causale ExecutionBindingSealed avec vérification exacte de séquence"
)]
fn insert_sealed_binding_event_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    (daemon, now): (&DaemonStateRow, TimestampMs),
    (run_id, inv_id, attempt_id, project_id): (
        RunId,
        unleash_domain::InvocationId,
        unleash_domain::AttemptId,
        Option<ProjectId>,
    ),
    (start_ev_id, correlation_id, action_id): (&str, &str, &str),
    expected_seq: u64,
    entry: &PreStagedSeal,
    published_bind_hash: Sha256Digest,
    binding_val: &Value,
) -> Result<(), StoreError> {
    let ev_payload = json!({
        "evidence_id": entry.bind_ev_id,
        "binding_id": binding_val.get("binding_id").cloned().unwrap_or(Value::Null),
        "expectation_slot": entry.slot,
        "expectation_ref": binding_val.get("expectation_ref").cloned().unwrap_or(Value::Null),
        "contract_ref": binding_val.get("contract_ref").cloned().unwrap_or(Value::Null),
        "rule_ids": binding_val.get("rule_ids").cloned().unwrap_or(Value::Null),
        "subject": binding_val.get("subject").cloned().unwrap_or(Value::Null),
        "command": entry.expectation.get("command").cloned().unwrap_or(Value::Null),
        "result_policy": entry.expectation.get("result_policy").cloned().unwrap_or(Value::Null),
        "sealed_cursor": binding_val.get("sealed_cursor").cloned().unwrap_or(Value::Null),
        "run_id": run_id,
        "invocation_id": inv_id,
        "attempt_id": attempt_id,
        "action_id": action_id,
        "binding_sha256": published_bind_hash.as_prefixed_str(),
        "binding": binding_val,
    });
    let proj_resolved = project_id.ok_or_else(output_unavailable)?;
    let inserted = insert_evidence_event_and_outbox_tx(
        tx,
        config,
        (daemon, now),
        &entry.bind_ev_id.to_string(),
        "ExecutionBindingSealed",
        proj_resolved,
        "project",
        (start_ev_id, correlation_id),
        &ev_payload,
    )?;
    if inserted.sequence.as_u64() != expected_seq {
        return Err(StoreError::InvariantViolation(format!(
            "séquence ExecutionBindingSealed inattendue : attendue {expected_seq}, observée {}",
            inserted.sequence.as_u64()
        )));
    }
    Ok(())
}

fn next_events_sequence_tx(tx: &Transaction<'_>) -> Result<u64, StoreError> {
    let next_i64: i64 = tx.query_row(
        "SELECT MAX(
            COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'events'), 0),
            COALESCE((SELECT MAX(sequence) FROM events), 0)
         ) + 1",
        [],
        |r| r.get(0),
    )?;
    unsigned(next_i64)
}

fn ensure_harness_system_principal_tx(
    tx: &Transaction<'_>,
    now: TimestampMs,
) -> Result<(), StoreError> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM principals WHERE principal_id = 'system:harness')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        tx.execute(
            "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES('system:harness', 'system', 'system:harness', 'active', ?1)",
            [now.as_i64()],
        )?;
    }
    Ok(())
}

fn stage_cas_bytes(
    store: &UnleashStore,
    bytes: &[u8],
    media_type: &str,
    owner_kind: &str,
    owner_id: &str,
) -> Result<PreparedObjectHandle, StoreError> {
    let digest = Sha256Digest::from_bytes(bytes);
    let byte_length = u64::try_from(bytes.len()).map_err(|_| StoreError::InvalidArgument {
        reason: None,
        message: String::from("taille d'objet CAS hors bornes"),
    })?;
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash: digest,
        byte_length,
        media_type: media_type.to_owned(),
        owner_kind: owner_kind.to_owned(),
        owner_id: owner_id.to_owned(),
    })?;
    if !handle.already_live
        && handle.is_physical_writer
        && let Err(err) = store.write_prepared_object_bytes(&handle, bytes)
    {
        let _ = store.release_pin(&handle.pin_id);
        return Err(err);
    }
    Ok(handle)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Publication CAS atomique dans la même transaction writer"
)]
fn tx_publish_staged_object(
    tx: &Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    now: TimestampMs,
    authority: AuthorityGeneration,
    handle: &PreparedObjectHandle,
    owner_kind: &str,
    owner_id: &str,
    source_field: &str,
) -> Result<Sha256Digest, StoreError> {
    let hash_str = handle.object_hash.as_prefixed_str();
    let pin_valid: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM object_pins
             WHERE pin_id = ?1 AND authority_generation = ?2
               AND object_hash = ?3 AND object_generation = ?4
               AND state IN ('held', 'reconciling')
         )",
        params![
            handle.pin_id,
            authority.to_string(),
            hash_str,
            handle.object_generation
        ],
        |r| r.get(0),
    )?;
    if !pin_valid {
        return Err(StoreError::InvariantViolation(String::from(
            "pin de préparation absent de la lignée active",
        )));
    }
    tx_publish_object_reference(
        tx,
        id_gen,
        now,
        &PublishObjectReferenceRequest {
            pin_id: handle.pin_id.clone(),
            object_hash: handle.object_hash,
            object_generation: handle.object_generation,
            owner_kind: owner_kind.to_owned(),
            owner_id: owner_id.to_owned(),
            source_field: source_field.to_owned(),
        },
    )?;
    Ok(handle.object_hash)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture causale complète événement evidence + outbox dans la même transaction"
)]
fn insert_evidence_event_and_outbox_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    (daemon, now): (&DaemonStateRow, TimestampMs),
    evidence_id: &str,
    event_type: &str,
    project_id: ProjectId,
    sensitivity: &str,
    (causation_id, correlation_id): (&str, &str),
    payload: &Value,
) -> Result<EventCursor, StoreError> {
    let event_uuid = config.id_generator.new_uuid();
    let event_str = event_uuid.to_string();
    let stream_str = daemon.stream_id.to_string();
    let payload_json = serde_json::to_string(payload)?;
    let payload_hash = canonical_sha256(payload)?.as_prefixed_str();
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
            event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
            recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
            causation_kind, causation_id, correlation_id
         ) VALUES(
            ?1, ?2, 'evidence', ?3, 1,
            (SELECT COALESCE(MAX(event_ordinal) + 1, 0) FROM events
              WHERE aggregate_type = 'evidence' AND aggregate_id = ?3 AND aggregate_revision = 1),
            ?4, 1, ?5, 'system:harness', 'system:harness', ?6, ?6,
            ?7, 'full', ?8, ?9, 'event', ?10, ?11
         )",
        params![
            event_str,
            stream_str,
            evidence_id,
            event_type,
            project_id.to_string(),
            now.as_i64(),
            payload_json,
            payload_hash,
            sensitivity,
            causation_id,
            correlation_id,
        ],
    )?;
    let seq = unsigned(tx.last_insert_rowid())?;
    let auth_str = daemon.authority_generation.to_string();
    for destination in ["clients", "harness"] {
        tx.execute(
            "INSERT INTO outbox(
                event_id, destination, state, next_attempt_at_ms, authority_generation,
                consumer_version, delivery_key
             ) VALUES(?1, ?2, 'pending', ?3, ?4, ?5, ?6)",
            params![
                event_str,
                destination,
                now.as_i64(),
                auth_str,
                config.consumer_version,
                format!("{event_str}:{destination}"),
            ],
        )?;
    }
    Ok(EventCursor::new(daemon.stream_id, Sequence::new(seq)))
}
