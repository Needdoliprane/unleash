// SPDX-License-Identifier: Apache-2.0

use crate::auth::AuthenticatedSession;
use crate::auth::Capability;
use crate::worker_launch::parse_raw_test_observation_doc;
use crate::worker_launch::parsed_report_summary_json;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::path::Path;
use unleash_domain::ActionId;
use unleash_domain::EvidenceId;
use unleash_domain::ProjectId;
use unleash_domain::RunId;
use unleash_domain::Sha256Digest;
use unleash_domain::StreamId;
use unleash_harness::contract::ClaimProposition;
use unleash_harness::contract::ClaimTruthDisposition;
use unleash_harness::contract::ClaimTruthEvaluation;
use unleash_harness::contract::ClosedPredicateId;
use unleash_harness::contract::ExactRef;
use unleash_harness::contract::ExecutionMatchDisposition;
use unleash_harness::contract::ExecutionMatchEvaluation;
use unleash_harness::contract::ExecutionMatchReason;
use unleash_harness::contract::ExpectedTestExecution;
use unleash_harness::contract::ObservationMetadata;
use unleash_harness::contract::OnUnknown;
use unleash_harness::contract::PredicateRef;
use unleash_harness::contract::RuleParameters;
use unleash_harness::contract::RuleSeverity;
use unleash_harness::contract::SealedCursor;
use unleash_harness::contract::SealedExecutionBinding;
use unleash_harness::contract::TestExecutionObservation;
use unleash_harness::contract::ValidatedContractDefinition;
use unleash_harness::contract::ValidatedContractRule;
use unleash_harness::contract::ValidatorCatalogVersion;
use unleash_harness::contract::ValidatorKind;
use unleash_harness::contract::VerdictStatus;
use unleash_harness::contract::evaluate_claim_predicate;
use unleash_harness::contract::evaluate_test_execution_matches;
use unleash_harness::contract::parse_claim_value;
use unleash_harness::contract::validate_contract_definition_value;
use unleash_harness::contract::validate_contract_profile_value;
use unleash_protocol::ClientKind;
use unleash_protocol::CommandEnvelope;
use unleash_protocol::IpcError;
use unleash_protocol::ReasonCode;
use unleash_protocol::dto::JudgmentVerdict;
use unleash_protocol::dto::RecordJudgmentPayload;
use unleash_protocol::dto::TypedRef;
use unleash_protocol::parse_json_value_strict;
use unleash_store::StoreError;

use super::primitives::{DaemonGuardContext, read_verified_cas_bytes_conn};
use super::studio_helpers::enforce_target_project_visibility;

// ============================================================================
// Worker / Anchor / Evidence Security Helpers
// ============================================================================

pub(super) fn enforce_worker_channel_strict(
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<(), IpcError> {
    if session.client_kind != ClientKind::Worker
        || !session.capabilities.contains(&Capability::WorkerReport)
        || session.capabilities.contains(&Capability::Administer)
    {
        return Err(IpcError::from_reason(
            ReasonCode::OperationNotAuthorized,
            String::from("Opération strictement réservée au canal worker authentifié"),
        )
        .with_command_id(cmd.command_id));
    }
    Ok(())
}

pub(super) fn verify_claim_worker_principal_conn(
    conn: &Connection,
    actor_ref: &str,
) -> Result<(), StoreError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT principal_kind, state FROM principals WHERE principal_id = ?1",
            [actor_ref],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((kind, state)) if kind == "agent" && state == "active" => Ok(()),
        Some(_) => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("principal non autorisé à émettre un worker claim"),
        }),
        None if actor_ref.starts_with("worker:uid:") => Ok(()),
        None => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("principal worker non enregistré ou non autorisé"),
        }),
    }
}

pub(super) fn require_trusted_service_or_system_principal_conn(
    conn: &Connection,
    actor_ref: &str,
) -> Result<(), StoreError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT principal_kind, state FROM principals WHERE principal_id = ?1",
            [actor_ref],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((kind, state))
            if matches!(kind.as_str(), "service" | "system") && state == "active" =>
        {
            Ok(())
        }
        _ => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from(
                "observation et jugement strictement réservés aux services/harness fiables",
            ),
        }),
    }
}

struct ClaimActionAnchor {
    project: Option<ProjectId>,
    run: Option<RunId>,
    invocation_id: Option<String>,
    attempt_id: Option<String>,
    replay_worker_id: Option<String>,
    origin_kind: Option<String>,
}

fn read_claim_action_anchor_conn(
    conn: &Connection,
    action_id: Option<ActionId>,
) -> Result<ClaimActionAnchor, StoreError> {
    let Some(aid) = action_id else {
        return Ok(ClaimActionAnchor {
            project: None,
            run: None,
            invocation_id: None,
            attempt_id: None,
            replay_worker_id: None,
            origin_kind: None,
        });
    };
    let row = conn
        .query_row(
            "SELECT project_id, run_id, invocation_id, attempt_id, replay_worker_id, origin_kind
               FROM actions
              WHERE action_id = ?1",
            [aid.to_string()],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((act_proj_raw, act_run_raw, invocation_id, attempt_id, replay_worker_id, origin)) =
        row
    else {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("action cible introuvable pour le claim"),
        });
    };
    if origin == "control_plane" {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("claim interdit sur une action control_plane"),
        });
    }
    let project = act_proj_raw
        .as_deref()
        .map(|s| {
            s.parse::<ProjectId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from("actions.project_id invalide en base"))
            })
        })
        .transpose()?;
    let run = act_run_raw
        .as_deref()
        .map(|s| {
            s.parse::<RunId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from("actions.run_id invalide en base"))
            })
        })
        .transpose()?;
    Ok(ClaimActionAnchor {
        project,
        run,
        invocation_id,
        attempt_id,
        replay_worker_id,
        origin_kind: Some(origin),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Vérification complète d'ancrage worker (UID/PID noyau, tentative active, invocation/agent, projet)"
)]
pub(super) fn verify_claim_anchor_conn(
    conn: &Connection,
    daemon: &DaemonGuardContext,
    actor_ref: &str,
    socket_pid: Option<u32>,
    socket_owner_uid: u32,
    run_id: Option<RunId>,
    action_id: Option<ActionId>,
    cmd_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(Option<ProjectId>, Option<RunId>), StoreError> {
    if let Some(ep) = cmd_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let Some(caller_pid) = socket_pid else {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("PID noyau absent pour vérifier l'identité du worker"),
        });
    };
    if socket_owner_uid != daemon.owner_uid {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("UID noyau différent du propriétaire du daemon"),
        });
    }

    let anchor = read_claim_action_anchor_conn(conn, action_id)?;
    let action_project = anchor.project;
    let action_run = anchor.run;
    let action_inv = anchor.invocation_id;
    let action_attempt = anchor.attempt_id;
    let action_replay = anchor.replay_worker_id;
    let action_origin = anchor.origin_kind;

    if let (Some(req_r), Some(act_r)) = (run_id, action_run)
        && req_r != act_r
    {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("divergence entre run_id et action_id du claim"),
        });
    }
    let effective_run = run_id.or(action_run);

    let run_project = resolve_claim_run_project_conn(conn, effective_run)?;

    if let (Some(rp), Some(ap)) = (run_project, action_project)
        && rp != ap
    {
        return Err(StoreError::StorageCorrupt(String::from(
            "actions.project_id diverge de missions.project_id",
        )));
    }
    let resolved_project = run_project.or(action_project);
    let Some(target_proj) = resolved_project else {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("projet du claim non vérifiable dans le store"),
        });
    };
    if cmd_project.is_some_and(|cp| cp != target_proj)
        || allowed.is_some_and(|set| !set.contains(&target_proj))
    {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("usurpation ou divergence de projet sur claim worker refusée"),
        });
    }

    let claimed_agent_id = resolve_worker_claimed_agent_conn(conn, actor_ref)?;
    let anchor_ok = verify_claim_execution_anchor_conn(
        conn,
        daemon,
        caller_pid,
        socket_owner_uid,
        claimed_agent_id.as_deref(),
        action_origin.as_deref(),
        action_inv.as_deref(),
        action_attempt.as_deref(),
        action_replay.as_deref(),
        effective_run,
    )?;
    if !anchor_ok {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from(
                "aucune tentative d'invocation active et authentifiée ne correspond à ce worker",
            ),
        });
    }

    Ok((Some(target_proj), effective_run))
}

fn resolve_claim_run_project_conn(
    conn: &Connection,
    effective_run: Option<RunId>,
) -> Result<Option<ProjectId>, StoreError> {
    let Some(rid) = effective_run else {
        return Ok(None);
    };
    let row: Option<String> = conn
        .query_row(
            "SELECT m.project_id
               FROM workflow_runs r
               JOIN missions m ON m.mission_id = r.mission_id
              WHERE r.run_id = ?1",
            [rid.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(p_str) = row else {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("run cible introuvable pour le claim"),
        });
    };
    let pid = p_str.parse::<ProjectId>().map_err(|_| {
        StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
    })?;
    Ok(Some(pid))
}

fn resolve_worker_claimed_agent_conn(
    conn: &Connection,
    actor_ref: &str,
) -> Result<Option<String>, StoreError> {
    if let Some(stripped) = actor_ref.strip_prefix("worker:agent:") {
        return Ok(Some(stripped.to_owned()));
    }
    let agent_principal: Option<String> = conn
        .query_row(
            "SELECT actor_id FROM principals
              WHERE principal_id = ?1 AND principal_kind = 'agent' AND state = 'active'",
            [actor_ref],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(act) = agent_principal {
        let stripped = act.strip_prefix("worker:agent:").unwrap_or(&act);
        return Ok(Some(stripped.to_owned()));
    }
    Ok(None)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Vérification SQL jointe invocations/tentatives/processus/replay_workers pour ownership worker réel"
)]
fn verify_claim_execution_anchor_conn(
    conn: &Connection,
    daemon: &DaemonGuardContext,
    caller_pid: u32,
    peer_uid: u32,
    claimed_agent_id: Option<&str>,
    action_origin: Option<&str>,
    action_inv: Option<&str>,
    action_attempt: Option<&str>,
    action_replay: Option<&str>,
    effective_run: Option<RunId>,
) -> Result<bool, StoreError> {
    let auth_gen = daemon.authority_generation.to_string();
    let pid_i64 = i64::from(caller_pid);
    let uid_i64 = i64::from(peer_uid);

    if action_origin == Some("replay") {
        let Some(replay_id) = action_replay else {
            return Ok(false);
        };
        if claimed_agent_id.is_some() {
            return Ok(false);
        }
        let ok: bool = conn.query_row(
            "SELECT EXISTS(
                SELECT 1
                  FROM replay_workers rw
                  JOIN processes p ON p.process_id = rw.process_id
                 WHERE rw.replay_worker_id = ?1
                   AND (?2 IS NULL OR rw.run_id = ?2)
                   AND rw.state = 'running'
                   AND rw.authority_generation = ?3
                   AND rw.daemon_epoch = ?4
                   AND p.state = 'live'
                   AND p.authority_generation = ?3
                   AND p.pid = ?5
                   AND p.owner_uid = ?6
             )",
            params![
                replay_id,
                effective_run.map(|r| r.to_string()),
                auth_gen,
                daemon.daemon_epoch,
                pid_i64,
                uid_i64,
            ],
            |r| r.get(0),
        )?;
        return Ok(ok);
    }

    if action_origin == Some("invocation") && (action_inv.is_none() || action_attempt.is_none()) {
        return Ok(false);
    }

    let ok: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1
              FROM invocations i
              JOIN invocation_attempts ia ON ia.invocation_id = i.invocation_id
              JOIN processes p ON p.process_id = ia.process_id
             WHERE (?1 IS NULL OR i.invocation_id = ?1)
               AND (?2 IS NULL OR ia.attempt_id = ?2)
               AND (?3 IS NULL OR i.run_id = ?3)
               AND (?4 IS NULL OR i.agent_id = ?4)
               AND i.state IN ('admitted', 'running', 'checkpointing')
               AND ia.state IN ('admitted', 'running', 'checkpointing')
               AND ia.authority_generation = ?5
               AND ia.daemon_epoch = ?6
               AND p.state = 'live'
               AND p.authority_generation = ?5
               AND p.pid = ?7
               AND p.owner_uid = ?8
         )",
        params![
            action_inv,
            action_attempt,
            effective_run.map(|r| r.to_string()),
            claimed_agent_id,
            auth_gen,
            daemon.daemon_epoch,
            pid_i64,
            uid_i64,
        ],
        |r| r.get(0),
    )?;
    Ok(ok)
}

pub(super) fn verify_observation_or_judgment_anchor_conn(
    conn: &Connection,
    run_id: Option<RunId>,
    action_id: Option<ActionId>,
    cmd_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    defer_unbound_visibility: bool,
) -> Result<(Option<ProjectId>, Option<RunId>), StoreError> {
    if let Some(ep) = cmd_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let (action_project, action_run): (Option<ProjectId>, Option<RunId>) = if let Some(aid) =
        action_id
    {
        let row: Option<(Option<String>, Option<String>)> = conn
            .query_row(
                "SELECT project_id, run_id FROM actions WHERE action_id = ?1",
                [aid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((act_proj_raw, act_run_raw)) = row else {
            return Err(StoreError::NotFound(String::from("action introuvable")));
        };
        let ap = act_proj_raw
            .as_deref()
            .map(|s| {
                s.parse::<ProjectId>().map_err(|_| {
                    StoreError::StorageCorrupt(String::from("actions.project_id invalide en base"))
                })
            })
            .transpose()?;
        let ar = act_run_raw
            .as_deref()
            .map(|s| {
                s.parse::<RunId>().map_err(|_| {
                    StoreError::StorageCorrupt(String::from("actions.run_id invalide en base"))
                })
            })
            .transpose()?;
        (ap, ar)
    } else {
        (None, None)
    };
    if let (Some(r), Some(ar)) = (run_id, action_run)
        && r != ar
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("divergence entre run_id et action_id"),
        });
    }
    let effective_run = run_id.or(action_run);
    let run_project = if let Some(rid) = effective_run {
        let p_str: Option<String> = conn
            .query_row(
                "SELECT m.project_id
                   FROM workflow_runs r
                   JOIN missions m ON m.mission_id = r.mission_id
                  WHERE r.run_id = ?1",
                [rid.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let p = p_str.ok_or_else(|| StoreError::NotFound(String::from("run introuvable")))?;
        Some(p.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
        })?)
    } else {
        None
    };
    if let (Some(rp), Some(ap)) = (run_project, action_project)
        && rp != ap
    {
        return Err(StoreError::StorageCorrupt(String::from(
            "actions.project_id diverge de missions.project_id",
        )));
    }
    let resolved_project = run_project.or(action_project);
    if !(defer_unbound_visibility && run_id.is_none() && action_id.is_none()) {
        enforce_target_project_visibility(
            resolved_project,
            cmd_project,
            allowed,
            "ancrage hors périmètre projet",
        )?;
    }
    Ok((resolved_project, effective_run))
}

pub(super) enum F008ObsValidation {
    None,
    RawParsed(Value),
    SealedBinding {
        binding: Box<SealedExecutionBinding>,
        expected: Option<Box<ExpectedTestExecution>>,
    },
}

struct VerifiedJudgmentObs {
    evidence_id: EvidenceId,
    action_id: Option<String>,
    doc: Option<Value>,
}

struct VerifiedJudgmentClaim {
    evidence_id: EvidenceId,
    action_id: Option<String>,
    doc: Value,
}

struct VerifiedContractRef {
    doc: Option<Value>,
}

pub(super) struct VerifiedJudgmentInputs {
    pub(super) project_id: Option<ProjectId>,
    pub(super) effective_run: Option<RunId>,
    pub(super) truth_evaluation: Option<Value>,
}

struct JudgmentObservationRow {
    kind: String,
    run_raw: Option<String>,
    act_run_raw: Option<String>,
    action_raw: Option<String>,
    obj_hash_raw: String,
    availability: String,
    producer_kind: String,
    obj_state: Option<String>,
    proj_raw: Option<String>,
    superseded: bool,
}

struct JudgmentClaimRow {
    kind: String,
    run_raw: Option<String>,
    act_run_raw: Option<String>,
    action_raw: Option<String>,
    snap: Option<String>,
    obj_hash_str: String,
    producer_id: String,
    availability: String,
    obj_state: Option<String>,
    proj_raw: Option<String>,
    superseded: bool,
}

#[derive(Clone, Copy)]
enum JudgmentProjectScope {
    Unbound,
    Scoped(Option<ProjectId>),
}

#[derive(Clone, Copy)]
enum JudgmentRunScope {
    Unbound,
    Scoped(Option<RunId>),
}

fn resolve_evidence_run_id(
    ev_run_raw: Option<&str>,
    act_run_raw: Option<&str>,
    ev_err_label: &str,
) -> Result<Option<RunId>, StoreError> {
    let ev_run = ev_run_raw
        .map(|s| {
            s.parse::<RunId>()
                .map_err(|_| StoreError::StorageCorrupt(ev_err_label.to_owned()))
        })
        .transpose()?;
    let act_run = act_run_raw
        .map(|s| {
            s.parse::<RunId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from("actions.run_id invalide en base"))
            })
        })
        .transpose()?;
    if let (Some(r1), Some(r2)) = (ev_run, act_run)
        && r1 != r2
    {
        return Err(StoreError::StorageCorrupt(String::from(
            "evidence.run_id diverge de actions.run_id en base",
        )));
    }
    Ok(ev_run.or(act_run))
}

fn track_judgment_evidence_run(
    expected_run: &mut JudgmentRunScope,
    item_run: Option<RunId>,
) -> Result<(), StoreError> {
    match *expected_run {
        JudgmentRunScope::Unbound => *expected_run = JudgmentRunScope::Scoped(item_run),
        JudgmentRunScope::Scoped(prev) if prev != item_run => {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceSnapshotMismatch),
                message: String::from(
                    "mélange cross-runs ou divergence de run_id entre preuves dans RecordJudgment",
                ),
            });
        }
        JudgmentRunScope::Scoped(_) => {}
    }
    Ok(())
}

fn resolve_binding_run_hint_conn(
    conn: &Connection,
    daemon_stream_id: StreamId,
    binding_id: &str,
) -> Result<Option<RunId>, StoreError> {
    let run_str_opt: Option<Option<String>> = conn
        .query_row(
            "SELECT json_extract(payload_json, '$.run_id')
               FROM events
              WHERE event_type = 'ExecutionBindingSealed'
                AND stream_id = ?1
                AND json_extract(payload_json, '$.binding_id') = ?2
              ORDER BY sequence DESC
              LIMIT 1",
            params![daemon_stream_id.to_string(), binding_id],
            |r| r.get(0),
        )
        .optional()?;
    run_str_opt
        .flatten()
        .map(|s| {
            s.parse::<RunId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "run_id invalide dans ExecutionBindingSealed",
                ))
            })
        })
        .transpose()
}

fn track_judgment_evidence_project(
    expected_proj: &mut JudgmentProjectScope,
    item_proj: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    if let Some(pid) = item_proj
        && allowed.is_some_and(|set| !set.contains(&pid))
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("preuve hors périmètre projet autorisé"),
        });
    }
    if item_proj.is_none() && allowed.is_some() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("preuve sans ancrage projet sous session restreinte"),
        });
    }
    match *expected_proj {
        JudgmentProjectScope::Unbound => *expected_proj = JudgmentProjectScope::Scoped(item_proj),
        JudgmentProjectScope::Scoped(prev) if prev != item_proj => {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceSnapshotMismatch),
                message: String::from(
                    "mélange cross-projets ou divergence de projet entre preuves dans RecordJudgment",
                ),
            });
        }
        JudgmentProjectScope::Scoped(_) => {}
    }
    Ok(())
}

fn read_judgment_observation_row_conn(
    conn: &Connection,
    obs_id: EvidenceId,
) -> Result<JudgmentObservationRow, StoreError> {
    let row = conn
        .query_row(
            "SELECT e.kind, e.run_id, a.run_id, e.action_id, e.object_hash, e.availability,
                    p.principal_kind, o.state,
                    COALESCE(
                        wm.project_id,
                        a.project_id,
                        awm.project_id,
                        (SELECT ev.project_id
                           FROM events ev
                          WHERE ev.aggregate_type = 'evidence'
                            AND ev.aggregate_id = e.evidence_id
                            AND ev.project_id IS NOT NULL
                          ORDER BY ev.sequence ASC
                          LIMIT 1)
                    ),
                    EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
               FROM evidence e
               LEFT JOIN principals p ON p.principal_id = e.producer_id
               LEFT JOIN object_records o ON o.object_hash = e.object_hash
               LEFT JOIN workflow_runs wr ON wr.run_id = e.run_id
               LEFT JOIN missions wm ON wm.mission_id = wr.mission_id
               LEFT JOIN actions a ON a.action_id = e.action_id
               LEFT JOIN workflow_runs awr ON awr.run_id = a.run_id
               LEFT JOIN missions awm ON awm.mission_id = awr.mission_id
              WHERE e.evidence_id = ?1",
            [obs_id.to_string()],
            |r| {
                Ok(JudgmentObservationRow {
                    kind: r.get(0)?,
                    run_raw: r.get(1)?,
                    act_run_raw: r.get(2)?,
                    action_raw: r.get(3)?,
                    obj_hash_raw: r.get(4)?,
                    availability: r.get(5)?,
                    producer_kind: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                    obj_state: r.get(7)?,
                    proj_raw: r.get(8)?,
                    superseded: r.get(9)?,
                })
            },
        )
        .optional()?;
    row.ok_or_else(|| StoreError::ContractViolation {
        reason: Some(ReasonCode::EvidenceUnavailable),
        message: String::from("observation référencée absente"),
    })
}

fn verify_judgment_observation_item_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    obs_id: EvidenceId,
    daemon_stream_id: StreamId,
    expected_run: &mut JudgmentRunScope,
    expected_proj: &mut JudgmentProjectScope,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<VerifiedJudgmentObs, StoreError> {
    let obs_row = read_judgment_observation_row_conn(conn, obs_id)?;
    if obs_row.kind != "observation" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("preuve non conforme : observation attendue"),
        });
    }
    if !matches!(obs_row.producer_kind.as_str(), "service" | "system") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("observation non émise par un principal fiable service/system"),
        });
    }
    if obs_row.availability != "available" || obs_row.obj_state.as_deref() != Some("live") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from("observation ou objet CAS indisponible"),
        });
    }
    if obs_row.superseded {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from("observation supplantée par une révision plus récente"),
        });
    }
    let obs_run = resolve_evidence_run_id(
        obs_row.run_raw.as_deref(),
        obs_row.act_run_raw.as_deref(),
        "evidence.run_id invalide en base",
    )?;
    let obs_proj = obs_row
        .proj_raw
        .as_deref()
        .map(|s| {
            s.parse::<ProjectId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from("projet d'observation invalide en base"))
            })
        })
        .transpose()?;
    track_judgment_evidence_project(expected_proj, obs_proj, allowed)?;
    let digest: Sha256Digest = obs_row.obj_hash_raw.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("evidence.object_hash observation invalide"))
    })?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, digest)?;
    let doc = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| parse_json_value_strict(text).ok());
    let effective_obs_run = if obs_run.is_some() {
        obs_run
    } else if let Some(bid) = doc
        .as_ref()
        .and_then(|d| {
            d.get("execution_binding_id")
                .or_else(|| d.get("binding_id"))
        })
        .and_then(Value::as_str)
    {
        resolve_binding_run_hint_conn(conn, daemon_stream_id, bid)?
    } else {
        None
    };
    track_judgment_evidence_run(expected_run, effective_obs_run)?;
    Ok(VerifiedJudgmentObs {
        evidence_id: obs_id,
        action_id: obs_row.action_raw,
        doc,
    })
}

fn read_judgment_claim_row_conn(
    conn: &Connection,
    claim_id: EvidenceId,
) -> Result<JudgmentClaimRow, StoreError> {
    let row = conn
        .query_row(
            "SELECT e.kind, e.run_id, a.run_id, e.action_id, e.snapshot_ref, e.object_hash, e.producer_id,
                    e.availability, o.state,
                    COALESCE(
                        wm.project_id,
                        a.project_id,
                        awm.project_id,
                        (SELECT ev.project_id
                           FROM events ev
                          WHERE ev.aggregate_type = 'evidence'
                            AND ev.aggregate_id = e.evidence_id
                            AND ev.project_id IS NOT NULL
                          ORDER BY ev.sequence ASC
                          LIMIT 1)
                    ),
                    EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
               FROM evidence e
               LEFT JOIN object_records o ON o.object_hash = e.object_hash
               LEFT JOIN workflow_runs wr ON wr.run_id = e.run_id
               LEFT JOIN missions wm ON wm.mission_id = wr.mission_id
               LEFT JOIN actions a ON a.action_id = e.action_id
               LEFT JOIN workflow_runs awr ON awr.run_id = a.run_id
               LEFT JOIN missions awm ON awm.mission_id = awr.mission_id
              WHERE e.evidence_id = ?1",
            [claim_id.to_string()],
            |r| {
                Ok(JudgmentClaimRow {
                    kind: r.get(0)?,
                    run_raw: r.get(1)?,
                    act_run_raw: r.get(2)?,
                    action_raw: r.get(3)?,
                    snap: r.get(4)?,
                    obj_hash_str: r.get(5)?,
                    producer_id: r.get(6)?,
                    availability: r.get(7)?,
                    obj_state: r.get(8)?,
                    proj_raw: r.get(9)?,
                    superseded: r.get(10)?,
                })
            },
        )
        .optional()?;
    row.ok_or_else(|| StoreError::ContractViolation {
        reason: Some(ReasonCode::EvidenceUnavailable),
        message: String::from("claim référencé introuvable"),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Validation complète de chaque claim référencé et cohérence projet/run cross-preuves"
)]
fn verify_judgment_claim_item_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    judge_actor_ref: &str,
    payload: &RecordJudgmentPayload,
    claim_id: EvidenceId,
    daemon_stream_id: StreamId,
    expected_run: &mut JudgmentRunScope,
    expected_proj: &mut JudgmentProjectScope,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<VerifiedJudgmentClaim, StoreError> {
    let claim_row = read_judgment_claim_row_conn(conn, claim_id)?;
    if claim_row.kind != "claim" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("preuve référencée dans claim_ids n'est pas un claim"),
        });
    }
    if claim_row.availability != "available" || claim_row.obj_state.as_deref() != Some("live") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from("claim ou objet CAS indisponible"),
        });
    }
    if claim_row.superseded {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from("claim supplanté par une révision plus récente"),
        });
    }
    if claim_row.producer_id == judge_actor_ref {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("auto-certification interdite : juge == producteur du claim"),
        });
    }
    let claim_run = resolve_evidence_run_id(
        claim_row.run_raw.as_deref(),
        claim_row.act_run_raw.as_deref(),
        "evidence.run_id claim invalide",
    )?;
    if claim_row.snap.as_deref() != Some(payload.subject.snapshot_ref.id.as_str()) {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("divergence de snapshot_ref entre claim et jugement"),
        });
    }
    let digest: Sha256Digest = claim_row.obj_hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("evidence.object_hash claim invalide"))
    })?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, digest)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| StoreError::StorageCorrupt(format!("document claim CAS non UTF-8 : {e}")))?;
    let doc: Value = parse_json_value_strict(text)
        .map_err(|e| StoreError::StorageCorrupt(format!("JSON du claim CAS corrompu : {e}")))?;
    let Some(claim_sha) = doc
        .pointer("/subject/snapshot_ref/sha256")
        .and_then(Value::as_str)
    else {
        return Err(StoreError::StorageCorrupt(String::from(
            "subject.snapshot_ref.sha256 absent du document claim",
        )));
    };
    if claim_sha != payload.subject.snapshot_ref.sha256 {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("divergence de snapshot_ref.sha256 entre claim et jugement"),
        });
    }
    let effective_claim_run = if claim_run.is_some() {
        claim_run
    } else if let Some(bid) = doc
        .pointer("/proposition/execution_binding_id")
        .and_then(Value::as_str)
    {
        resolve_binding_run_hint_conn(conn, daemon_stream_id, bid)?
    } else {
        None
    };
    track_judgment_evidence_run(expected_run, effective_claim_run)?;
    let claim_proj = match claim_row.proj_raw.as_deref() {
        Some(s) => Some(s.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("projet du claim invalide en base"))
        })?),
        None => doc
            .pointer("/subject/scope_id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<ProjectId>().ok()),
    };
    track_judgment_evidence_project(expected_proj, claim_proj, allowed)?;
    Ok(VerifiedJudgmentClaim {
        evidence_id: claim_id,
        action_id: claim_row.action_raw,
        doc,
    })
}

fn verify_inferred_run_project_conn(
    conn: &Connection,
    effective_run: Option<RunId>,
    inferred_run: Option<RunId>,
    expected_proj: &mut JudgmentProjectScope,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    if let Some(rid) = inferred_run
        && effective_run.is_none()
    {
        let p_str: Option<String> = conn
            .query_row(
                "SELECT m.project_id
                   FROM workflow_runs r
                   JOIN missions m ON m.mission_id = r.mission_id
                  WHERE r.run_id = ?1",
                [rid.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let p = p_str.ok_or_else(|| StoreError::NotFound(String::from("run introuvable")))?;
        let run_proj = p.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
        })?;
        track_judgment_evidence_project(expected_proj, Some(run_proj), allowed)?;
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Validation finale de cohérence run/projet/visibilité et scope_id sur jugement"
)]
fn finalize_inferred_judgment_scope_conn(
    conn: &Connection,
    resolved_project: Option<ProjectId>,
    cmd_project: Option<ProjectId>,
    effective_run: Option<RunId>,
    inferred_run: Option<RunId>,
    expected_proj: &mut JudgmentProjectScope,
    payload: &RecordJudgmentPayload,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<ProjectId>, StoreError> {
    verify_inferred_run_project_conn(conn, effective_run, inferred_run, expected_proj, allowed)?;
    let inferred_project = match *expected_proj {
        JudgmentProjectScope::Scoped(pid) => pid.or(resolved_project),
        JudgmentProjectScope::Unbound => resolved_project,
    };
    enforce_target_project_visibility(
        inferred_project,
        cmd_project,
        allowed,
        "ancrage hors périmètre projet",
    )?;
    if let (Some(ip), Ok(scope_pid)) = (
        inferred_project,
        payload.subject.scope_id.parse::<ProjectId>(),
    ) && scope_pid != ip
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("subject.scope_id diverge du projet des preuves du jugement"),
        });
    }
    Ok(inferred_project)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Validation structurale complète + vérification F008 de vérité sur une lecture/transaction"
)]
pub(super) fn verify_judgment_evidence_inputs_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    judge_actor_ref: &str,
    payload: &RecordJudgmentPayload,
    resolved_project: Option<ProjectId>,
    cmd_project: Option<ProjectId>,
    effective_run: Option<RunId>,
    daemon_stream_id: StreamId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<VerifiedJudgmentInputs, StoreError> {
    if payload.verdict == JudgmentVerdict::Satisfied && payload.observation_ids.is_empty() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from(
                "un verdict satisfied exige au moins une observation probante vérifiée",
            ),
        });
    }

    let mut expected_proj = match resolved_project {
        Some(pid) => JudgmentProjectScope::Scoped(Some(pid)),
        None => JudgmentProjectScope::Unbound,
    };
    let mut expected_run = match effective_run {
        Some(rid) => JudgmentRunScope::Scoped(Some(rid)),
        None => JudgmentRunScope::Unbound,
    };
    let mut linked_obs = Vec::with_capacity(payload.observation_ids.len());
    for obs_id in &payload.observation_ids {
        linked_obs.push(verify_judgment_observation_item_conn(
            conn,
            artifacts_dir,
            *obs_id,
            daemon_stream_id,
            &mut expected_run,
            &mut expected_proj,
            allowed,
        )?);
    }
    let mut linked_claims = Vec::with_capacity(payload.claim_ids.len());
    for claim_id in &payload.claim_ids {
        linked_claims.push(verify_judgment_claim_item_conn(
            conn,
            artifacts_dir,
            judge_actor_ref,
            payload,
            *claim_id,
            daemon_stream_id,
            &mut expected_run,
            &mut expected_proj,
            allowed,
        )?);
    }

    let inferred_run = match expected_run {
        JudgmentRunScope::Scoped(rid) => rid.or(effective_run),
        JudgmentRunScope::Unbound => effective_run,
    };
    let inferred_project = finalize_inferred_judgment_scope_conn(
        conn,
        resolved_project,
        cmd_project,
        effective_run,
        inferred_run,
        &mut expected_proj,
        payload,
        allowed,
    )?;
    let contract_ref = verify_judgment_contract_ref_conn(
        conn,
        artifacts_dir,
        &payload.contract_ref,
        inferred_project,
    )?;

    let truth_evaluation = evaluate_judgment_truth_if_active_conn(
        conn,
        artifacts_dir,
        judge_actor_ref,
        payload,
        inferred_project,
        inferred_run,
        daemon_stream_id,
        allowed,
        &linked_obs,
        &linked_claims,
        contract_ref.doc.as_ref(),
    )?;

    Ok(VerifiedJudgmentInputs {
        project_id: inferred_project,
        effective_run: inferred_run,
        truth_evaluation,
    })
}

fn verify_judgment_contract_ref_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    contract_ref: &TypedRef,
    resolved_project: Option<ProjectId>,
) -> Result<VerifiedContractRef, StoreError> {
    if !matches!(
        contract_ref.kind.as_str(),
        "contract" | "contract_profile" | "registry_version"
    ) {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("contract_ref.kind doit désigner un contrat de registre"),
        });
    }
    let version_num = contract_ref
        .version
        .as_deref()
        .map(|raw| {
            raw.trim()
                .trim_start_matches('v')
                .parse::<i64>()
                .map_err(|_| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("contract_ref.version invalide"),
                })
        })
        .transpose()?;
    let proj_str = resolved_project.map(|p| p.to_string());
    let row: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT v.content_hash, v.publication_state, o.state
               FROM registry_versions v
               LEFT JOIN object_records o ON o.object_hash = v.content_hash
              WHERE v.entry_kind IN ('contract', 'contract_profile')
                AND (v.registry_version_id = ?1 OR v.entry_id = ?1)
                AND (?2 IS NULL OR v.version = ?2)
                AND ((v.scope_kind = 'global' AND v.scope_owner_key = 'global')
                     OR (?3 IS NOT NULL AND v.scope_kind = 'project' AND v.scope_owner_key = ?3))
              ORDER BY CASE v.scope_kind WHEN 'project' THEN 0 ELSE 1 END ASC, v.version DESC
              LIMIT 1",
            params![contract_ref.id, version_num, proj_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((hash_str, pub_state, obj_state)) = row else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("contrat de référence introuvable ou hors périmètre"),
        });
    };
    if pub_state == "revoked" {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::DefinitionRevoked,
            message: String::from("contrat de référence révoqué"),
        });
    }
    if obj_state.as_deref() != Some("live") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from("objet CAS du contrat de référence indisponible"),
        });
    }
    let digest: Sha256Digest = hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("content_hash du contrat invalide"))
    })?;
    if let Some(exp) = contract_ref.digest
        && exp != digest
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("contract_ref.digest diverge du contrat enregistré"),
        });
    }
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, digest)?;
    let text = std::str::from_utf8(&bytes).map_err(|e| {
        StoreError::StorageCorrupt(format!("document CAS du contrat non UTF-8 : {e}"))
    })?;
    let doc = parse_json_value_strict(text)
        .map_err(|e| StoreError::StorageCorrupt(format!("JSON CAS du contrat invalide : {e}")))?;
    Ok(VerifiedContractRef { doc: Some(doc) })
}

pub(super) fn next_events_sequence_conn(conn: &Connection) -> Result<u64, StoreError> {
    let next_i64: i64 = conn.query_row(
        "SELECT MAX(
            COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'events'), 0),
            COALESCE((SELECT MAX(sequence) FROM events), 0)
         ) + 1",
        [],
        |r| r.get(0),
    )?;
    u64::try_from(next_i64)
        .map_err(|_| StoreError::StorageCorrupt(String::from("séquence events hors bornes")))
}

pub(super) fn extract_f008_obs_anchor_ids(doc: &Value) -> Option<(String, String, &'static str)> {
    let label = match doc.get("schema_version").and_then(Value::as_str) {
        Some("unleash.test-execution-observation.v1") => "test-execution-observation",
        Some("unleash.raw-test-observation.v1") => "raw-test-observation",
        _ => return None,
    };
    let action_id = doc.get("action_id").and_then(Value::as_str)?.to_owned();
    let binding_id = doc
        .get("execution_binding_id")
        .and_then(Value::as_str)?
        .to_owned();
    Some((action_id, binding_id, label))
}

fn check_pre_dispatch_seal_event_match_conn(
    conn: &Connection,
    ev_json: &str,
    run_str: &str,
    doc_action_id: &str,
    doc_binding_id: &str,
) -> Result<bool, StoreError> {
    let Ok(ev_val) = parse_json_value_strict(ev_json) else {
        return Ok(false);
    };
    let Some(b_val) = ev_val.get("binding") else {
        return Ok(false);
    };
    let Ok(binding) = serde_json::from_value::<SealedExecutionBinding>(b_val.clone()) else {
        return Ok(false);
    };
    if binding.validate().is_err()
        || binding.binding_id != doc_binding_id
        || binding.action_id != doc_action_id
    {
        return Ok(false);
    }
    let inv_belongs_to_run: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM invocations WHERE invocation_id = ?1 AND run_id = ?2
        )",
        params![binding.activation_ref.id, run_str],
        |r| r.get(0),
    )?;
    if !inv_belongs_to_run {
        return Ok(false);
    }
    let ev_live = ev_val
        .get("evidence_id")
        .and_then(Value::as_str)
        .map(|eid| {
            conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM evidence e
                    JOIN object_records o ON o.object_hash = e.object_hash
                   WHERE e.evidence_id = ?1
                     AND e.availability = 'available'
                     AND o.state = 'live'
                     AND e.run_id = ?2
                     AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
                )",
                params![eid, run_str],
                |r| r.get::<_, bool>(0),
            )
        })
        .transpose()?
        .unwrap_or(false);
    Ok(ev_live)
}

pub(super) fn verify_f008_obs_action_or_pre_dispatch_seal_conn(
    conn: &Connection,
    run_id: Option<RunId>,
    action_id: Option<ActionId>,
    doc_action_id: &str,
    doc_binding_id: &str,
    kind_label: &str,
) -> Result<(), StoreError> {
    if let Some(aid) = action_id {
        if aid.to_string() == doc_action_id {
            return Ok(());
        }
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceExecutionMismatch),
            message: format!("action_id divergent de {kind_label} dans RecordObservation"),
        });
    }
    let Some(rid) = run_id else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceExecutionMismatch),
            message: format!("action_id ou run_id requis pour {kind_label} dans RecordObservation"),
        });
    };
    let has_action_row: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM actions WHERE action_id = ?1)",
        [doc_action_id],
        |r| r.get(0),
    )?;
    if has_action_row {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceExecutionMismatch),
            message: format!(
                "action_id explicite requis dans RecordObservation pour l'action existante ({kind_label})"
            ),
        });
    }
    let stream_id: String = conn.query_row(
        "SELECT stream_id FROM daemon_state WHERE singleton = 1",
        [],
        |r| r.get(0),
    )?;
    let run_str = rid.to_string();
    let mut stmt = conn.prepare(
        "SELECT payload_json
           FROM events
          WHERE event_type = 'ExecutionBindingSealed'
            AND stream_id = ?1
            AND json_extract(payload_json, '$.run_id') = ?2
            AND json_extract(payload_json, '$.binding_id') = ?3
          ORDER BY sequence DESC",
    )?;
    let rows = stmt
        .query_map(params![stream_id, run_str, doc_binding_id], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for ev_json in rows {
        if check_pre_dispatch_seal_event_match_conn(
            conn,
            &ev_json,
            &run_str,
            doc_action_id,
            doc_binding_id,
        )? {
            return Ok(());
        }
    }
    Err(StoreError::ContractViolation {
        reason: Some(ReasonCode::EvidenceExecutionMismatch),
        message: format!(
            "aucun binding scellé actif du run pour {kind_label} sans action_id dans RecordObservation"
        ),
    })
}

pub(super) fn validate_f008_observation_doc_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    run_id: Option<RunId>,
    action_id: Option<ActionId>,
    doc: &Value,
) -> Result<F008ObsValidation, StoreError> {
    let invalid_proj = |msg: String| StoreError::ContractViolation {
        reason: Some(ReasonCode::EvidenceProjectionInvalid),
        message: msg,
    };
    let check_action_match = |doc_action: &str, kind_label: &str| {
        if action_id.map(|a| a.to_string()).as_deref() == Some(doc_action) {
            Ok(())
        } else {
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceExecutionMismatch),
                message: format!(
                    "action_id absent ou divergent de {kind_label} dans RecordObservation"
                ),
            })
        }
    };
    match doc.get("schema_version").and_then(Value::as_str) {
        Some("unleash.expected-test-execution.v1") => {
            let exp: ExpectedTestExecution = serde_json::from_value(doc.clone())
                .map_err(|e| invalid_proj(format!("expected-test-execution invalide : {e}")))?;
            exp.validate().map_err(|e| invalid_proj(e.to_string()))?;
            Ok(F008ObsValidation::None)
        }
        Some("unleash.expected-execution-binding.v1") => {
            let binding: SealedExecutionBinding = serde_json::from_value(doc.clone())
                .map_err(|e| invalid_proj(format!("expected-execution-binding invalide : {e}")))?;
            binding
                .validate()
                .map_err(|e| invalid_proj(e.to_string()))?;
            check_action_match(&binding.action_id, "expected-execution-binding")?;
            let Some(expected) = find_live_expected_execution_conn(
                conn,
                artifacts_dir,
                run_id,
                action_id,
                &binding.expectation_ref,
            )?
            else {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ExpectedExecutionMissing),
                    message: String::from(
                        "attendu d'exécution introuvable avant scellement du binding",
                    ),
                });
            };
            if let Err(reason) = binding.verify_against_expectation(&expected) {
                let rc = match reason {
                    ExecutionMatchReason::EvidenceSnapshotMismatch => {
                        ReasonCode::EvidenceSnapshotMismatch
                    }
                    ExecutionMatchReason::EvidenceProjectionInvalid => {
                        ReasonCode::EvidenceProjectionInvalid
                    }
                    _ => ReasonCode::EvidenceExecutionMismatch,
                };
                return Err(StoreError::ContractViolation {
                    reason: Some(rc),
                    message: String::from(
                        "binding scellé incompatible avec l'attendu d'exécution enregistré",
                    ),
                });
            }
            Ok(F008ObsValidation::SealedBinding {
                binding: Box::new(binding),
                expected: Some(Box::new(expected)),
            })
        }
        Some("unleash.test-execution-observation.v1") => {
            let obs: TestExecutionObservation = serde_json::from_value(doc.clone())
                .map_err(|e| invalid_proj(format!("test-execution-observation invalide : {e}")))?;
            obs.validate().map_err(|reason| {
                invalid_proj(format!("invariants d'observation violés : {reason:?}"))
            })?;
            verify_f008_obs_action_or_pre_dispatch_seal_conn(
                conn,
                run_id,
                action_id,
                &obs.action_id,
                &obs.execution_binding_id,
                "test-execution-observation",
            )?;
            Ok(F008ObsValidation::None)
        }
        Some("unleash.raw-test-observation.v1") => {
            let (obs, _meta, parsed) = parse_raw_test_observation_doc(doc).map_err(invalid_proj)?;
            verify_f008_obs_action_or_pre_dispatch_seal_conn(
                conn,
                run_id,
                action_id,
                &obs.action_id,
                &obs.execution_binding_id,
                "raw-test-observation",
            )?;
            Ok(F008ObsValidation::RawParsed(parsed_report_summary_json(
                &parsed,
            )))
        }
        _ => Ok(F008ObsValidation::None),
    }
}

fn find_live_expected_execution_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    run_id: Option<RunId>,
    action_id: Option<ActionId>,
    expected_ref: &ExactRef,
) -> Result<Option<ExpectedTestExecution>, StoreError> {
    let run_str = run_id.map(|r| r.to_string());
    let action_str = action_id.map(|a| a.to_string());
    let mut stmt = conn.prepare(
        "SELECT e.object_hash
           FROM evidence e
           LEFT JOIN principals p ON p.principal_id = e.producer_id
           LEFT JOIN object_records o ON o.object_hash = e.object_hash
          WHERE e.kind = 'observation'
            AND e.availability = 'available'
            AND o.state = 'live'
            AND COALESCE(p.principal_kind, CASE WHEN e.producer_id = 'system:harness' THEN 'system' ELSE '' END) IN ('service', 'system')
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
            AND ((?1 IS NOT NULL AND e.action_id = ?1)
                 OR (?2 IS NOT NULL AND e.run_id = ?2))
          ORDER BY e.observed_at_ms ASC",
    )?;
    let hashes = stmt
        .query_map(params![action_str, run_str], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for hash_str in hashes {
        let Ok(digest) = hash_str.parse::<Sha256Digest>() else {
            continue;
        };
        let Ok(bytes) = read_verified_cas_bytes_conn(conn, artifacts_dir, digest) else {
            continue;
        };
        let Some(val) = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| parse_json_value_strict(s).ok())
        else {
            continue;
        };
        if val.get("schema_version").and_then(Value::as_str)
            == Some("unleash.expected-test-execution.v1")
            && let Ok(exp) = serde_json::from_value::<ExpectedTestExecution>(val)
            && exp.exact_ref().ok().as_ref() == Some(expected_ref)
        {
            return Ok(Some(exp));
        }
    }
    Ok(None)
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum BlockingPriority {
    SnapshotMismatch = 0,
    StaleEvidence = 1,
    ExecutionMismatch = 2,
    ProjectionInvalid = 3,
    EvidenceAmbiguous = 4,
    ExpectedMissing = 5,
    ClaimContradicted = 6,
    ContractRejected = 7,
    EvidenceUnavailable = 8,
}

impl BlockingPriority {
    const fn reason_code(self) -> ReasonCode {
        match self {
            Self::SnapshotMismatch => ReasonCode::EvidenceSnapshotMismatch,
            Self::StaleEvidence => ReasonCode::StaleEvidence,
            Self::ExecutionMismatch => ReasonCode::EvidenceExecutionMismatch,
            Self::ProjectionInvalid => ReasonCode::EvidenceProjectionInvalid,
            Self::EvidenceAmbiguous => ReasonCode::EvidenceAmbiguous,
            Self::ExpectedMissing => ReasonCode::ExpectedExecutionMissing,
            Self::ClaimContradicted => ReasonCode::ClaimContradicted,
            Self::ContractRejected => ReasonCode::ContractRejected,
            Self::EvidenceUnavailable => ReasonCode::EvidenceUnavailable,
        }
    }

    const fn from_match_reason(reason: ExecutionMatchReason) -> Self {
        match reason {
            ExecutionMatchReason::Matched | ExecutionMatchReason::EvidenceMissing => {
                Self::EvidenceUnavailable
            }
            ExecutionMatchReason::ExpectedExecutionMissing => Self::ExpectedMissing,
            ExecutionMatchReason::EvidenceAmbiguous => Self::EvidenceAmbiguous,
            ExecutionMatchReason::EvidenceProjectionInvalid => Self::ProjectionInvalid,
            ExecutionMatchReason::EvidenceSnapshotMismatch => Self::SnapshotMismatch,
            ExecutionMatchReason::EvidenceExecutionMismatch => Self::ExecutionMismatch,
            ExecutionMatchReason::StaleEvidence => Self::StaleEvidence,
            ExecutionMatchReason::ProcessResultFailed | ExecutionMatchReason::TestCasesFailed => {
                Self::ContractRejected
            }
        }
    }

    const fn from_claim_disposition(disposition: &ClaimTruthDisposition) -> Option<Self> {
        match disposition {
            ClaimTruthDisposition::Pass => None,
            ClaimTruthDisposition::Contradicted { .. } => Some(Self::ClaimContradicted),
            ClaimTruthDisposition::LinkMismatch(r) | ClaimTruthDisposition::Unknown(r) => {
                Some(Self::from_match_reason(*r))
            }
        }
    }
}

struct LoadedActionObservation {
    obs: TestExecutionObservation,
    meta: ObservationMetadata,
}

#[derive(Default)]
struct TruthEvidencePool {
    bindings: BTreeMap<String, SealedExecutionBinding>,
    expectations: Vec<ExpectedTestExecution>,
    observations: Vec<LoadedActionObservation>,
    saw_f008_doc: bool,
    linked_test_obs_count: usize,
    snapshot_mismatch: Option<String>,
    execution_mismatch: Option<String>,
    projection_invalid: Option<String>,
}

fn is_f008_schema_doc(doc: &Value) -> bool {
    matches!(
        doc.get("schema_version").and_then(Value::as_str),
        Some(
            "unleash.expected-test-execution.v1"
                | "unleash.expected-execution-binding.v1"
                | "unleash.test-execution-observation.v1"
                | "unleash.raw-test-observation.v1"
        )
    )
}

#[derive(Clone, Copy)]
struct TruthRulePolicy {
    severity: RuleSeverity,
    on_unknown: OnUnknown,
}

#[derive(Default)]
struct ResolvedTruthSpec {
    has_truth_rules: bool,
    has_unresolved_required_rules: bool,
    requires_claim_rule: bool,
    predicates: Vec<PredicateRef>,
    execution_rules: Vec<TruthRulePolicy>,
    predicate_rules: Vec<(PredicateRef, TruthRulePolicy)>,
    claim_link_rules: Vec<TruthRulePolicy>,
}

impl ResolvedTruthSpec {
    fn required_policies_allow_fail(policies: &[TruthRulePolicy]) -> bool {
        let mut saw_required = false;
        for pol in policies {
            if pol.severity == RuleSeverity::Required {
                saw_required = true;
                if pol.on_unknown != OnUnknown::Fail {
                    return false;
                }
            }
        }
        saw_required
    }

    fn claim_rules_allow_fail(&self) -> bool {
        let mut combined: Vec<TruthRulePolicy> = self
            .predicate_rules
            .iter()
            .map(|(_, policy)| *policy)
            .collect();
        combined.extend_from_slice(&self.claim_link_rules);
        Self::required_policies_allow_fail(&combined)
    }

    fn execution_allows_fail(&self) -> bool {
        if !self.execution_rules.is_empty() {
            return Self::required_policies_allow_fail(&self.execution_rules);
        }
        if !self.predicate_rules.is_empty() || !self.claim_link_rules.is_empty() {
            return self.claim_rules_allow_fail();
        }
        false
    }

    fn predicate_allows_fail(&self, pred: PredicateRef) -> bool {
        let matching: Vec<TruthRulePolicy> = self
            .predicate_rules
            .iter()
            .filter_map(|(p, policy)| (*p == pred).then_some(*policy))
            .collect();
        Self::required_policies_allow_fail(&matching)
    }

    fn claim_eval_allows_fail(&self, claim_pred: Option<PredicateRef>) -> bool {
        match claim_pred {
            Some(cp) if self.predicate_rules.iter().any(|(p, _)| *p == cp) => {
                self.predicate_allows_fail(cp)
            }
            _ => self.claim_rules_allow_fail(),
        }
    }
}

fn record_validated_rule_into_spec(rule: &ValidatedContractRule, spec: &mut ResolvedTruthSpec) {
    if rule.validator != ValidatorKind::JsonSchema {
        spec.has_truth_rules = true;
    }
    let policy = TruthRulePolicy {
        severity: rule.severity,
        on_unknown: rule.on_unknown,
    };
    match &rule.parameters {
        RuleParameters::TestExecutionMatches { .. }
        | RuleParameters::TestObservationMatches { .. }
        | RuleParameters::ObservedProcessExit { .. } => {
            spec.execution_rules.push(policy);
        }
        RuleParameters::ClaimPredicateMatches { predicate_ref, .. } => {
            if rule.severity == RuleSeverity::Required {
                spec.requires_claim_rule = true;
                if !spec.predicates.contains(predicate_ref) {
                    spec.predicates.push(*predicate_ref);
                }
            }
            spec.predicate_rules.push((*predicate_ref, policy));
        }
        RuleParameters::ClaimEvidenceLinks { .. } => {
            if rule.severity == RuleSeverity::Required {
                spec.requires_claim_rule = true;
            }
            spec.claim_link_rules.push(policy);
        }
        _ => {}
    }
}

fn parse_registry_cas_json_strict(
    conn: &Connection,
    artifacts_dir: &Path,
    hash_str: &str,
) -> Option<Value> {
    let digest = hash_str.parse::<Sha256Digest>().ok()?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, digest).ok()?;
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| parse_json_value_strict(text).ok())
}

fn resolve_run_entry_skill_contract_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    effective_run: Option<RunId>,
) -> Result<Option<ValidatedContractDefinition>, StoreError> {
    let Some(run_id) = effective_run else {
        return Ok(None);
    };
    let row_opt: Option<(String, String)> = conn
        .query_row(
            "SELECT rv.content_hash, m.project_id
               FROM workflow_runs wr
               JOIN missions m ON m.mission_id = wr.mission_id
               JOIN effective_bundles eb ON eb.bundle_hash = wr.effective_bundle_hash
               JOIN registry_versions rv ON rv.registry_version_id = eb.role_version_id
              WHERE wr.run_id = ?1
              LIMIT 1",
            [run_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((role_hash_str, run_project_id)) = row_opt else {
        return Ok(None);
    };
    let Some(role_val) = parse_registry_cas_json_strict(conn, artifacts_dir, &role_hash_str) else {
        return Ok(None);
    };
    let Some(entry_skill_obj) = role_val.get("entry_skill") else {
        return Ok(None);
    };
    let Some(skill_id) = entry_skill_obj.get("id").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Some(skill_ver) = entry_skill_obj.get("version").and_then(Value::as_i64) else {
        return Ok(None);
    };
    let (scope_kind, scope_owner) = match entry_skill_obj.get("scope") {
        Some(sc) => {
            let kind = sc.get("kind").and_then(Value::as_str).unwrap_or("global");
            let owner = if kind == "project" {
                sc.get("owner_id")
                    .and_then(Value::as_str)
                    .unwrap_or(run_project_id.as_str())
            } else {
                "global"
            };
            (kind, owner)
        }
        None => ("project", run_project_id.as_str()),
    };
    let mut skill_hash_opt: Option<String> = conn
        .query_row(
            "SELECT v.content_hash
               FROM registry_versions v
               JOIN object_records o ON o.object_hash = v.content_hash
              WHERE v.entry_kind = 'skill'
                AND v.entry_id = ?1
                AND v.version = ?2
                AND v.scope_kind = ?3
                AND v.scope_owner_key = ?4
                AND v.publication_state != 'revoked'
                AND o.state = 'live'
              LIMIT 1",
            params![skill_id, skill_ver, scope_kind, scope_owner],
            |r| r.get(0),
        )
        .optional()?;
    if skill_hash_opt.is_none() && entry_skill_obj.get("scope").is_none() {
        skill_hash_opt = conn
            .query_row(
                "SELECT v.content_hash
                   FROM registry_versions v
                   JOIN object_records o ON o.object_hash = v.content_hash
                  WHERE v.entry_kind = 'skill'
                    AND v.entry_id = ?1
                    AND v.version = ?2
                    AND v.scope_kind = 'global'
                    AND v.scope_owner_key = 'global'
                    AND v.publication_state != 'revoked'
                    AND o.state = 'live'
                  LIMIT 1",
                params![skill_id, skill_ver],
                |r| r.get(0),
            )
            .optional()?;
    }
    let Some(skill_hash_str) = skill_hash_opt else {
        return Ok(None);
    };
    let Some(skill_val) = parse_registry_cas_json_strict(conn, artifacts_dir, &skill_hash_str)
    else {
        return Ok(None);
    };
    let Some(contract_val) = skill_val.get("contract") else {
        return Ok(None);
    };
    Ok(validate_contract_definition_value(contract_val, ValidatorCatalogVersion::V2).ok())
}

fn collect_profile_rule_map_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    resolved_project: Option<ProjectId>,
    profile_id: &str,
    profile_version: u64,
    entry_contract: Option<&ValidatedContractDefinition>,
) -> Result<BTreeMap<Sha256Digest, ValidatedContractRule>, StoreError> {
    let mut rule_map: BTreeMap<Sha256Digest, ValidatedContractRule> = BTreeMap::new();
    if let Some(ec) = entry_contract
        && ec.contract_id == profile_id
        && ec.version == profile_version
    {
        for rule in &ec.rules {
            let _ = rule_map.entry(rule.digest).or_insert_with(|| rule.clone());
        }
    }
    let proj_str = resolved_project.map(|p| p.to_string());
    let mut stmt = conn.prepare(
        "SELECT v.entry_kind, v.content_hash
           FROM registry_versions v
           JOIN object_records o ON o.object_hash = v.content_hash
          WHERE v.entry_kind IN ('contract', 'skill')
            AND v.publication_state != 'revoked'
            AND o.state = 'live'
            AND ((v.scope_kind = 'global' AND v.scope_owner_key = 'global')
                 OR (?1 IS NOT NULL AND v.scope_kind = 'project' AND v.scope_owner_key = ?1))
          ORDER BY CASE v.scope_kind WHEN 'project' THEN 0 ELSE 1 END ASC, v.version DESC",
    )?;
    let rows = stmt
        .query_map([proj_str], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (kind, hash_str) in rows {
        let Some(doc) = parse_registry_cas_json_strict(conn, artifacts_dir, &hash_str) else {
            continue;
        };
        let contract_val = if kind == "skill" {
            let Some(c) = doc.get("contract") else {
                continue;
            };
            c
        } else if doc.get("schema_version").and_then(Value::as_str)
            == Some("unleash.contract-profile.v1")
        {
            continue;
        } else {
            &doc
        };
        let Ok(validated) =
            validate_contract_definition_value(contract_val, ValidatorCatalogVersion::V2)
        else {
            continue;
        };
        if validated.contract_id == profile_id && validated.version == profile_version {
            for rule in validated.rules {
                let _ = rule_map.entry(rule.digest).or_insert(rule);
            }
        }
    }
    Ok(rule_map)
}

fn resolve_contract_truth_spec_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    contract_doc: Option<&Value>,
    resolved_project: Option<ProjectId>,
    effective_run: Option<RunId>,
) -> Result<ResolvedTruthSpec, StoreError> {
    let mut spec = ResolvedTruthSpec::default();
    let entry_contract = resolve_run_entry_skill_contract_conn(conn, artifacts_dir, effective_run)?;
    let Some(doc) = contract_doc else {
        if let Some(ref ec) = entry_contract {
            for rule in &ec.rules {
                record_validated_rule_into_spec(rule, &mut spec);
            }
        }
        return Ok(spec);
    };
    if doc.get("schema_version").and_then(Value::as_str) == Some("unleash.contract-profile.v1") {
        let profile =
            validate_contract_profile_value(doc).map_err(|err| StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: format!("profil contractuel de référence invalide : {err}"),
            })?;
        for ext in &profile.allowed_extension_validators {
            if *ext != ValidatorKind::JsonSchema {
                spec.has_truth_rules = true;
            }
        }
        let rule_map = collect_profile_rule_map_conn(
            conn,
            artifacts_dir,
            resolved_project,
            &profile.profile_id,
            profile.version,
            entry_contract.as_ref(),
        )?;
        let mut resolved_ids = BTreeSet::new();
        for req in &profile.required_rules {
            if let Some(rule) = rule_map.get(&req.sha256)
                && rule.id == req.id
            {
                let _ = resolved_ids.insert(rule.id.clone());
                record_validated_rule_into_spec(rule, &mut spec);
            } else {
                spec.has_unresolved_required_rules = true;
            }
        }
        if let Some(ref ec) = entry_contract
            && ec.contract_id == profile.profile_id
            && ec.version == profile.version
        {
            for rule in &ec.rules {
                if !resolved_ids.contains(&rule.id) {
                    record_validated_rule_into_spec(rule, &mut spec);
                }
            }
        }
        return Ok(spec);
    }

    let validated =
        validate_contract_definition_value(doc, ValidatorCatalogVersion::V2).map_err(|err| {
            StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: format!("contrat de référence invalide : {err}"),
            }
        })?;
    for rule in &validated.rules {
        record_validated_rule_into_spec(rule, &mut spec);
    }
    Ok(spec)
}

fn collect_target_scope(
    payload: &RecordJudgmentPayload,
    linked_obs: &[VerifiedJudgmentObs],
    linked_claims: &[VerifiedJudgmentClaim],
) -> (BTreeSet<String>, BTreeSet<String>, BTreeSet<String>) {
    let mut actions = BTreeSet::new();
    let mut binding_ids = BTreeSet::new();
    if let Some(aid) = payload.action_id {
        let _ = actions.insert(aid.to_string());
    }
    for obs in linked_obs {
        if let Some(ref aid) = obs.action_id {
            let _ = actions.insert(aid.clone());
        }
        if let Some(ref doc) = obs.doc {
            if let Some(bid) = doc
                .get("execution_binding_id")
                .or_else(|| doc.get("binding_id"))
                .and_then(Value::as_str)
            {
                let _ = binding_ids.insert(bid.to_owned());
            }
            if let Some(aid) = doc.get("action_id").and_then(Value::as_str) {
                let _ = actions.insert(aid.to_owned());
            }
        }
    }
    for claim in linked_claims {
        if let Some(ref aid) = claim.action_id {
            let _ = actions.insert(aid.clone());
        }
        if let Some(bid) = claim
            .doc
            .pointer("/proposition/execution_binding_id")
            .and_then(Value::as_str)
        {
            let _ = binding_ids.insert(bid.to_owned());
        }
    }
    let linked_ev_ids = linked_obs
        .iter()
        .map(|o| o.evidence_id.to_string())
        .collect();
    (actions, binding_ids, linked_ev_ids)
}

fn append_sealed_binding_query(
    conn: &Connection,
    sql: &str,
    stream_str: &str,
    keys: &[&str],
    raw: &mut BTreeMap<i64, (String, String)>,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare(sql)?;
    for key in keys {
        let rows = stmt
            .query_map(params![stream_str, key], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (seq, stream, payload_json) in rows {
            let _ = raw.insert(seq, (stream, payload_json));
        }
    }
    Ok(())
}

fn collect_sealed_binding_events_conn(
    conn: &Connection,
    effective_run: Option<RunId>,
    daemon_stream_id: StreamId,
    target_actions: &BTreeSet<String>,
    mentioned_bindings: &BTreeSet<String>,
) -> Result<BTreeMap<i64, (String, String)>, StoreError> {
    let run_str = effective_run.map(|r| r.to_string());
    let stream_str = daemon_stream_id.to_string();
    let mut raw_events: BTreeMap<i64, (String, String)> = BTreeMap::new();
    if let Some(ref rs) = run_str {
        append_sealed_binding_query(
            conn,
            "SELECT sequence, stream_id, payload_json FROM events
              WHERE event_type = 'ExecutionBindingSealed' AND stream_id = ?1
                AND json_extract(payload_json, '$.run_id') = ?2 ORDER BY sequence ASC",
            &stream_str,
            &[rs.as_str()],
            &mut raw_events,
        )?;
    }
    let act_keys: Vec<&str> = target_actions.iter().map(String::as_str).collect();
    if !act_keys.is_empty() {
        append_sealed_binding_query(
            conn,
            "SELECT sequence, stream_id, payload_json FROM events
              WHERE event_type = 'ExecutionBindingSealed' AND stream_id = ?1
                AND json_extract(payload_json, '$.action_id') = ?2 ORDER BY sequence ASC",
            &stream_str,
            &act_keys,
            &mut raw_events,
        )?;
    }
    let bind_keys: Vec<&str> = mentioned_bindings.iter().map(String::as_str).collect();
    if !bind_keys.is_empty() {
        append_sealed_binding_query(
            conn,
            "SELECT sequence, stream_id, payload_json FROM events
              WHERE event_type = 'ExecutionBindingSealed' AND stream_id = ?1
                AND json_extract(payload_json, '$.binding_id') = ?2 ORDER BY sequence ASC",
            &stream_str,
            &bind_keys,
            &mut raw_events,
        )?;
    }
    Ok(raw_events)
}

fn load_truth_bindings_into_pool_conn(
    conn: &Connection,
    effective_run: Option<RunId>,
    payload_action_id: Option<ActionId>,
    daemon_stream_id: StreamId,
    target_actions: &BTreeSet<String>,
    mentioned_bindings: &BTreeSet<String>,
    pool: &mut TruthEvidencePool,
) -> Result<(), StoreError> {
    let raw_events = collect_sealed_binding_events_conn(
        conn,
        effective_run,
        daemon_stream_id,
        target_actions,
        mentioned_bindings,
    )?;
    for (seq_i64, (stream_id, ev_json)) in raw_events {
        let Ok(ev_val) = parse_json_value_strict(&ev_json) else {
            let _ = pool.projection_invalid.get_or_insert_with(|| {
                String::from("événement ExecutionBindingSealed JSON malformé")
            });
            continue;
        };
        let Some(b_val) = ev_val.get("binding") else {
            let _ = pool.projection_invalid.get_or_insert_with(|| {
                String::from("champ binding absent de l'événement ExecutionBindingSealed")
            });
            continue;
        };
        let mut binding = match serde_json::from_value::<SealedExecutionBinding>(b_val.clone()) {
            Ok(b) => b,
            Err(err) => {
                let _ = pool
                    .projection_invalid
                    .get_or_insert_with(|| format!("binding scellé malformé : {err}"));
                continue;
            }
        };
        let matches_scope = target_actions.contains(&binding.action_id)
            || mentioned_bindings.contains(&binding.binding_id)
            || (payload_action_id.is_none() && effective_run.is_some());
        if !matches_scope {
            continue;
        }
        let Ok(seq_u64) = u64::try_from(seq_i64) else {
            let _ = pool
                .projection_invalid
                .get_or_insert_with(|| String::from("séquence ExecutionBindingSealed négative"));
            continue;
        };
        binding.sealed_cursor = SealedCursor {
            stream_id,
            sequence: seq_u64,
        };
        if let Err(err) = binding.validate() {
            let _ = pool
                .projection_invalid
                .get_or_insert_with(|| format!("invariants de binding scellé violés : {err}"));
            continue;
        }
        let _ = pool.bindings.insert(binding.binding_id.clone(), binding);
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Ingestion et vérification CAS d'une observation autorisée dans le pool F008"
)]
fn ingest_truth_obs_row_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    payload: &RecordJudgmentPayload,
    linked_ev_ids: &BTreeSet<String>,
    ev_id: &str,
    hash_str: &str,
    available: bool,
    obs_cursor: Option<SealedCursor>,
    pool: &mut TruthEvidencePool,
) {
    let Ok(digest) = hash_str.parse::<Sha256Digest>() else {
        if available {
            let _ = pool
                .projection_invalid
                .get_or_insert_with(|| format!("object_hash invalide sur l'observation {ev_id}"));
        }
        return;
    };
    let Ok(bytes) = read_verified_cas_bytes_conn(conn, artifacts_dir, digest) else {
        if available {
            let _ = pool.projection_invalid.get_or_insert_with(|| {
                format!("objet CAS d'observation {ev_id} corrompu ou introuvable")
            });
        }
        return;
    };
    let Some(doc) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| parse_json_value_strict(s).ok())
    else {
        if available {
            let _ = pool.projection_invalid.get_or_insert_with(|| {
                format!("document CAS d'observation {ev_id} non JSON strict")
            });
        }
        return;
    };
    if is_f008_schema_doc(&doc) {
        pool.saw_f008_doc = true;
    }
    let is_linked = linked_ev_ids.contains(ev_id);
    match doc.get("schema_version").and_then(Value::as_str) {
        Some("unleash.expected-test-execution.v1") => {
            match serde_json::from_value::<ExpectedTestExecution>(doc) {
                Ok(exp) if exp.validate().is_ok() => pool.expectations.push(exp),
                Ok(_) | Err(_) => {
                    let _ = pool
                        .projection_invalid
                        .get_or_insert_with(|| format!("expected-test-execution {ev_id} invalide"));
                }
            }
        }
        Some("unleash.test-execution-observation.v1") => {
            match serde_json::from_value::<TestExecutionObservation>(doc) {
                Ok(obs) if obs.validate().is_ok() => {
                    if is_linked {
                        pool.linked_test_obs_count = pool.linked_test_obs_count.saturating_add(1);
                        check_obs_subject_vs_judgment(&obs, payload, pool);
                    }
                    pool.observations.push(LoadedActionObservation {
                        obs,
                        meta: ObservationMetadata {
                            observation_cursor: obs_cursor,
                            available,
                            require_observation_cursor: true,
                            ..ObservationMetadata::default()
                        },
                    });
                }
                Ok(_) | Err(_) => {
                    let _ = pool.projection_invalid.get_or_insert_with(|| {
                        format!("observation {ev_id} viole le schéma test-execution-observation")
                    });
                }
            }
        }
        Some("unleash.raw-test-observation.v1") => match parse_raw_test_observation_doc(&doc) {
            Ok((obs, mut meta, _)) => {
                meta.observation_cursor = obs_cursor;
                meta.available = available;
                meta.require_observation_cursor = true;
                if is_linked {
                    pool.linked_test_obs_count = pool.linked_test_obs_count.saturating_add(1);
                    check_obs_subject_vs_judgment(&obs, payload, pool);
                }
                pool.observations
                    .push(LoadedActionObservation { obs, meta });
            }
            Err(err) => {
                let _ = pool
                    .projection_invalid
                    .get_or_insert_with(|| format!("observation brute {ev_id} invalide : {err}"));
            }
        },
        _ => {}
    }
}

fn check_obs_subject_vs_judgment(
    obs: &TestExecutionObservation,
    payload: &RecordJudgmentPayload,
    pool: &mut TruthEvidencePool,
) {
    if obs.subject.snapshot_ref.sha256.hex() != payload.subject.snapshot_ref.sha256
        || obs.subject.snapshot_ref.id != payload.subject.snapshot_ref.id
    {
        let _ = pool.snapshot_mismatch.get_or_insert_with(|| {
            format!(
                "snapshot de l'observation {} diverge du sujet du jugement",
                obs.observation_id
            )
        });
    } else if obs.subject.subject_id != payload.subject.subject_id
        || obs.subject.subject_revision != payload.subject.subject_revision
        || obs.subject.scope_id != payload.subject.scope_id
        || obs.subject.scope_revision != payload.subject.scope_revision
    {
        let _ = pool.execution_mismatch.get_or_insert_with(|| {
            format!(
                "sujet ou scope de l'observation {} diverge du jugement",
                obs.observation_id
            )
        });
    }
}

fn obs_doc_matches_binding_scope(
    conn: &Connection,
    artifacts_dir: &Path,
    hash_str: &str,
    scope_binding_ids: &BTreeSet<String>,
    scope_exp_refs: &[ExactRef],
) -> bool {
    let Ok(digest) = hash_str.parse::<Sha256Digest>() else {
        return false;
    };
    let Ok(bytes) = read_verified_cas_bytes_conn(conn, artifacts_dir, digest) else {
        return false;
    };
    let Some(doc) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| parse_json_value_strict(s).ok())
    else {
        return false;
    };
    if doc
        .get("execution_binding_id")
        .or_else(|| doc.get("binding_id"))
        .and_then(Value::as_str)
        .is_some_and(|bid| scope_binding_ids.contains(bid))
    {
        return true;
    }
    doc.get("schema_version").and_then(Value::as_str) == Some("unleash.expected-test-execution.v1")
        && serde_json::from_value::<ExpectedTestExecution>(doc)
            .ok()
            .and_then(|exp| exp.exact_ref().ok())
            .is_some_and(|eref| scope_exp_refs.contains(&eref))
}

struct ObsPoolQueryRow {
    ev_id: String,
    hash_str: String,
    avail: String,
    obj_state: Option<String>,
    ev_stream_opt: Option<String>,
    ev_seq_opt: Option<i64>,
}

impl ObsPoolQueryRow {
    fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            ev_id: r.get(0)?,
            hash_str: r.get(1)?,
            avail: r.get(2)?,
            obj_state: r.get(3)?,
            ev_stream_opt: r.get(4)?,
            ev_seq_opt: r.get(5)?,
        })
    }

    fn ingest_into_pool(
        self,
        conn: &Connection,
        artifacts_dir: &Path,
        payload: &RecordJudgmentPayload,
        linked_ev_ids: &BTreeSet<String>,
        pool: &mut TruthEvidencePool,
    ) {
        let obs_cursor = match (
            self.ev_stream_opt,
            self.ev_seq_opt.and_then(|v| u64::try_from(v).ok()),
        ) {
            (Some(stream_id), Some(sequence)) => Some(SealedCursor {
                stream_id,
                sequence,
            }),
            _ => None,
        };
        let available = self.avail == "available" && self.obj_state.as_deref() == Some("live");
        ingest_truth_obs_row_conn(
            conn,
            artifacts_dir,
            payload,
            linked_ev_ids,
            &self.ev_id,
            &self.hash_str,
            available,
            obs_cursor,
            pool,
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Chargement des observations/attentes sans run_id liées aux bindings du jugement"
)]
fn load_unbound_binding_obs_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    payload: &RecordJudgmentPayload,
    inferred_project: Option<ProjectId>,
    stream_str: &str,
    linked_ev_ids: &BTreeSet<String>,
    scope_binding_ids: &BTreeSet<String>,
    scope_exp_refs: &[ExactRef],
    seen_obs: &mut BTreeSet<String>,
    pool: &mut TruthEvidencePool,
) -> Result<(), StoreError> {
    let proj_str = inferred_project.map(|p| p.to_string());
    let mut bind_stmt = conn.prepare(
        "SELECT e.evidence_id, e.object_hash, e.availability, o.state, ev.stream_id, ev.sequence
           FROM evidence e
           LEFT JOIN principals p ON p.principal_id = e.producer_id
           LEFT JOIN object_records o ON o.object_hash = e.object_hash
           LEFT JOIN actions a ON a.action_id = e.action_id
           LEFT JOIN events ev ON ev.stream_id = ?1
                AND ev.aggregate_type = 'evidence'
                AND ev.aggregate_id = e.evidence_id
                AND ev.event_type = 'ObservationRecorded'
          WHERE e.kind = 'observation'
            AND e.run_id IS NULL
            AND COALESCE(p.principal_kind, CASE WHEN e.producer_id = 'system:harness' THEN 'system' ELSE '' END) IN ('service', 'system')
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
            AND (?2 IS NULL OR COALESCE(
                a.project_id,
                (SELECT ep.project_id FROM events ep
                  WHERE ep.aggregate_type = 'evidence'
                    AND ep.aggregate_id = e.evidence_id
                    AND ep.project_id IS NOT NULL
                  ORDER BY ep.sequence ASC LIMIT 1)
            ) = ?2)
          ORDER BY COALESCE(ev.sequence, 0) ASC, e.observed_at_ms ASC",
    )?;
    let rows = bind_stmt
        .query_map(params![stream_str, proj_str], ObsPoolQueryRow::from_row)?
        .collect::<Result<Vec<_>, _>>()?;
    for row in rows {
        if seen_obs.contains(&row.ev_id)
            || !obs_doc_matches_binding_scope(
                conn,
                artifacts_dir,
                &row.hash_str,
                scope_binding_ids,
                scope_exp_refs,
            )
        {
            continue;
        }
        let _ = seen_obs.insert(row.ev_id.clone());
        row.ingest_into_pool(conn, artifacts_dir, payload, linked_ev_ids, pool);
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Chargement complet du pool de vérité F008 pour le run, l'action et les bindings liés"
)]
fn load_truth_pool_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    payload: &RecordJudgmentPayload,
    inferred_project: Option<ProjectId>,
    effective_run: Option<RunId>,
    daemon_stream_id: StreamId,
    linked_obs: &[VerifiedJudgmentObs],
    linked_claims: &[VerifiedJudgmentClaim],
) -> Result<TruthEvidencePool, StoreError> {
    let (target_actions, mentioned_bindings, linked_ev_ids) =
        collect_target_scope(payload, linked_obs, linked_claims);
    let mut pool = TruthEvidencePool::default();
    load_truth_bindings_into_pool_conn(
        conn,
        effective_run,
        payload.action_id,
        daemon_stream_id,
        &target_actions,
        &mentioned_bindings,
        &mut pool,
    )?;

    let mut scope_actions = target_actions;
    for binding in pool.bindings.values() {
        let _ = scope_actions.insert(binding.action_id.clone());
    }
    let mut scope_binding_ids = mentioned_bindings;
    scope_binding_ids.extend(pool.bindings.keys().cloned());
    let scope_exp_refs: Vec<ExactRef> = pool
        .bindings
        .values()
        .map(|b| b.expectation_ref.clone())
        .collect();

    let mut seen_obs = BTreeSet::new();
    let run_str = effective_run.map(|r| r.to_string());
    let stream_str = daemon_stream_id.to_string();
    let mut query_stmt = conn.prepare(
        "SELECT e.evidence_id, e.object_hash, e.availability, o.state, ev.stream_id, ev.sequence
           FROM evidence e
           LEFT JOIN principals p ON p.principal_id = e.producer_id
           LEFT JOIN object_records o ON o.object_hash = e.object_hash
           LEFT JOIN events ev ON ev.stream_id = ?4
                AND ev.aggregate_type = 'evidence'
                AND ev.aggregate_id = e.evidence_id
                AND ev.event_type = 'ObservationRecorded'
          WHERE e.kind = 'observation'
            AND COALESCE(p.principal_kind, CASE WHEN e.producer_id = 'system:harness' THEN 'system' ELSE '' END) IN ('service', 'system')
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
            AND ((?1 IS NOT NULL AND e.action_id = ?1)
                 OR (?2 IS NOT NULL AND e.evidence_id = ?2)
                 OR (?3 IS NOT NULL AND e.run_id = ?3 AND (?5 = 1 OR e.action_id IS NULL)))
          ORDER BY COALESCE(ev.sequence, 0) ASC, e.observed_at_ms ASC",
    )?;

    let mut action_or_ev_keys: Vec<(Option<&str>, Option<&str>, Option<&str>, i64)> = scope_actions
        .iter()
        .map(|a| (Some(a.as_str()), None, None, 0))
        .collect();
    for obs_id in &linked_ev_ids {
        action_or_ev_keys.push((None, Some(obs_id.as_str()), None, 0));
    }
    if let Some(ref rs) = run_str {
        let include_action_rows = i64::from(payload.action_id.is_none());
        action_or_ev_keys.push((None, None, Some(rs.as_str()), include_action_rows));
    }

    for (act_k, ev_k, run_k, include_all_run) in action_or_ev_keys {
        let rows = query_stmt
            .query_map(
                params![act_k, ev_k, run_k, stream_str, include_all_run],
                ObsPoolQueryRow::from_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        for row in rows {
            if seen_obs.insert(row.ev_id.clone()) {
                row.ingest_into_pool(conn, artifacts_dir, payload, &linked_ev_ids, &mut pool);
            }
        }
    }

    if effective_run.is_none() && (!scope_binding_ids.is_empty() || !scope_exp_refs.is_empty()) {
        load_unbound_binding_obs_conn(
            conn,
            artifacts_dir,
            payload,
            inferred_project,
            &stream_str,
            &linked_ev_ids,
            &scope_binding_ids,
            &scope_exp_refs,
            &mut seen_obs,
            &mut pool,
        )?;
    }

    Ok(pool)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Chargement d'un claim individuel du périmètre avec vérification CAS, run & projet"
)]
fn load_one_scope_claim_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    judge_actor_ref: &str,
    cid: EvidenceId,
    direct_scope: bool,
    effective_run: Option<RunId>,
    scope_binding_ids: &BTreeSet<String>,
    scope_proj: &mut JudgmentProjectScope,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<VerifiedJudgmentClaim>, StoreError> {
    let claim_row = read_judgment_claim_row_conn(conn, cid)?;
    if claim_row.availability != "available" || claim_row.obj_state.as_deref() != Some("live") {
        if !direct_scope {
            return Ok(None);
        }
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from("claim du périmètre ou objet CAS indisponible"),
        });
    }
    let claim_run = resolve_evidence_run_id(
        claim_row.run_raw.as_deref(),
        claim_row.act_run_raw.as_deref(),
        "evidence.run_id claim invalide",
    )?;
    let digest: Sha256Digest = claim_row.obj_hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("evidence.object_hash claim invalide"))
    })?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, digest)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| StoreError::StorageCorrupt(format!("document claim CAS non UTF-8 : {e}")))?;
    let doc: Value = parse_json_value_strict(text)
        .map_err(|e| StoreError::StorageCorrupt(format!("JSON du claim CAS corrompu : {e}")))?;
    let references_scope_binding = doc
        .pointer("/proposition/execution_binding_id")
        .and_then(Value::as_str)
        .is_some_and(|bid| scope_binding_ids.contains(bid));
    if !direct_scope && !references_scope_binding {
        return Ok(None);
    }
    if let Some(er) = effective_run
        && claim_run != Some(er)
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("divergence de run_id entre claim du périmètre et jugement"),
        });
    }
    if claim_row.producer_id == judge_actor_ref {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from(
                "auto-certification interdite : juge == producteur d'un claim du périmètre",
            ),
        });
    }
    let claim_proj = match claim_row.proj_raw.as_deref() {
        Some(s) => Some(s.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("projet du claim invalide en base"))
        })?),
        None => doc
            .pointer("/subject/scope_id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<ProjectId>().ok()),
    };
    track_judgment_evidence_project(scope_proj, claim_proj, allowed)?;
    Ok(Some(VerifiedJudgmentClaim {
        evidence_id: cid,
        action_id: claim_row.action_raw,
        doc,
    }))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Chargement des claims sans run_id liés aux bindings du périmètre"
)]
fn load_unbound_binding_claims_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    judge_actor_ref: &str,
    inferred_project: Option<ProjectId>,
    scope_binding_ids: &BTreeSet<String>,
    seen: &mut BTreeSet<EvidenceId>,
    scope_proj: &mut JudgmentProjectScope,
    allowed: Option<&HashSet<ProjectId>>,
    out: &mut Vec<(VerifiedJudgmentClaim, bool)>,
) -> Result<(), StoreError> {
    let proj_str = inferred_project.map(|p| p.to_string());
    let mut bind_stmt = conn.prepare(
        "SELECT e.evidence_id
           FROM evidence e
           LEFT JOIN actions a ON a.action_id = e.action_id
          WHERE e.kind = 'claim'
            AND e.run_id IS NULL
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
            AND (?1 IS NULL OR COALESCE(
                a.project_id,
                (SELECT ep.project_id FROM events ep
                  WHERE ep.aggregate_type = 'evidence'
                    AND ep.aggregate_id = e.evidence_id
                    AND ep.project_id IS NOT NULL
                  ORDER BY ep.sequence ASC LIMIT 1)
            ) = ?1)
          ORDER BY e.observed_at_ms ASC",
    )?;
    let ids = bind_stmt
        .query_map([proj_str], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for id_str in ids {
        let Ok(cid) = id_str.parse::<EvidenceId>() else {
            continue;
        };
        if !seen.insert(cid) {
            continue;
        }
        if let Some(claim) = load_one_scope_claim_conn(
            conn,
            artifacts_dir,
            judge_actor_ref,
            cid,
            false,
            None,
            scope_binding_ids,
            scope_proj,
            allowed,
        )? {
            out.push((claim, false));
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Chargement complet des claims non supplantés du périmètre (ferme l'omission via claim_ids: [])"
)]
fn load_all_scope_claims_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    judge_actor_ref: &str,
    payload: &RecordJudgmentPayload,
    effective_run: Option<RunId>,
    inferred_project: Option<ProjectId>,
    linked_obs: &[VerifiedJudgmentObs],
    linked_claims: &[VerifiedJudgmentClaim],
    pool: &TruthEvidencePool,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<(VerifiedJudgmentClaim, bool)>, StoreError> {
    let mut out = Vec::with_capacity(linked_claims.len());
    let mut seen: BTreeSet<EvidenceId> = BTreeSet::new();
    for lc in linked_claims {
        if seen.insert(lc.evidence_id) {
            out.push((
                VerifiedJudgmentClaim {
                    evidence_id: lc.evidence_id,
                    action_id: lc.action_id.clone(),
                    doc: lc.doc.clone(),
                },
                true,
            ));
        }
    }
    let (target_actions, mentioned_bindings, _) =
        collect_target_scope(payload, linked_obs, linked_claims);
    let mut scope_actions = target_actions;
    for binding in pool.bindings.values() {
        let _ = scope_actions.insert(binding.action_id.clone());
    }
    let mut scope_binding_ids: BTreeSet<String> = pool.bindings.keys().cloned().collect();
    scope_binding_ids.extend(mentioned_bindings);
    for entry in &pool.observations {
        let _ = scope_binding_ids.insert(entry.obs.execution_binding_id.clone());
    }
    let run_str = effective_run.map(|r| r.to_string());
    let mut stmt = conn.prepare(
        "SELECT e.evidence_id, e.action_id, e.run_id
           FROM evidence e
          WHERE e.kind = 'claim'
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
            AND ((?1 IS NOT NULL AND e.action_id = ?1)
                 OR (?2 IS NOT NULL AND e.run_id = ?2))
          ORDER BY e.observed_at_ms ASC",
    )?;
    let mut keys: Vec<(Option<&str>, Option<&str>)> = scope_actions
        .iter()
        .map(|a| (Some(a.as_str()), None))
        .collect();
    if let Some(ref rs) = run_str {
        keys.push((None, Some(rs.as_str())));
    }
    let mut scope_proj = JudgmentProjectScope::Scoped(inferred_project);
    for (act_k, run_k) in keys {
        let ids = stmt
            .query_map(params![act_k, run_k], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (id_str, row_action_opt, row_run_opt) in ids {
            let Ok(cid) = id_str.parse::<EvidenceId>() else {
                continue;
            };
            if !seen.insert(cid) {
                continue;
            }
            let same_run_scope = payload.action_id.is_none()
                && run_str.as_deref().is_some()
                && row_run_opt.as_deref() == run_str.as_deref();
            let direct_scope = same_run_scope
                || scope_actions.is_empty()
                || row_action_opt
                    .as_deref()
                    .is_none_or(|a| scope_actions.contains(a));
            if let Some(claim) = load_one_scope_claim_conn(
                conn,
                artifacts_dir,
                judge_actor_ref,
                cid,
                direct_scope,
                effective_run,
                &scope_binding_ids,
                &mut scope_proj,
                allowed,
            )? {
                out.push((claim, false));
            }
        }
    }
    if effective_run.is_none() && !scope_binding_ids.is_empty() {
        load_unbound_binding_claims_conn(
            conn,
            artifacts_dir,
            judge_actor_ref,
            inferred_project,
            &scope_binding_ids,
            &mut seen,
            &mut scope_proj,
            allowed,
            &mut out,
        )?;
    }
    Ok(out)
}

fn find_expectation_for_binding<'a>(
    binding: &SealedExecutionBinding,
    expectations: &'a [ExpectedTestExecution],
) -> Option<&'a ExpectedTestExecution> {
    expectations
        .iter()
        .find(|exp| exp.exact_ref().ok().as_ref() == Some(&binding.expectation_ref))
}

fn collect_obs_for_binding<'a>(
    pool: &'a TruthEvidencePool,
    binding_id: &str,
    binding_opt: Option<&SealedExecutionBinding>,
) -> Vec<(&'a TestExecutionObservation, ObservationMetadata)> {
    pool.observations
        .iter()
        .filter(|entry| {
            entry.obs.execution_binding_id == binding_id
                || binding_opt.is_some_and(|b| entry.obs.action_id == b.action_id)
        })
        .map(|entry| (&entry.obs, entry.meta.clone()))
        .collect()
}

fn eval_single_claim_against_pool(
    claim: &VerifiedJudgmentClaim,
    pool: &TruthEvidencePool,
    contract_preds: &[PredicateRef],
) -> (
    ClaimTruthEvaluation,
    Option<BlockingPriority>,
    Option<PredicateRef>,
    Option<PredicateRef>,
) {
    let parsed = match parse_claim_value(&claim.doc) {
        Ok(c) => c,
        Err(err) => {
            let eval = ClaimTruthEvaluation {
                status: VerdictStatus::Fail,
                disposition: ClaimTruthDisposition::LinkMismatch(
                    ExecutionMatchReason::EvidenceProjectionInvalid,
                ),
                reason_code_name: "EvidenceProjectionInvalid",
                detail: format!("claim {} malformé : {err}", claim.evidence_id),
            };
            return (eval, Some(BlockingPriority::ProjectionInvalid), None, None);
        }
    };
    let (claim_pred_opt, binding_id_opt) = match &parsed.proposition {
        ClaimProposition::Qualitative => (None, None),
        ClaimProposition::ProcessExitCode {
            execution_binding_id,
            ..
        } => (
            Some(PredicateRef {
                id: ClosedPredicateId::ProcessExitCode,
                version: 1,
            }),
            Some(execution_binding_id.as_str()),
        ),
        ClaimProposition::TestExpectationSatisfied {
            execution_binding_id,
            ..
        } => (
            Some(PredicateRef {
                id: ClosedPredicateId::TestExpectationSatisfied,
                version: 1,
            }),
            Some(execution_binding_id.as_str()),
        ),
    };
    let required_pred = match claim_pred_opt {
        Some(cp) if contract_preds.is_empty() || contract_preds.contains(&cp) => cp,
        _ => contract_preds.first().copied().unwrap_or(PredicateRef {
            id: ClosedPredicateId::TestExpectationSatisfied,
            version: 1,
        }),
    };
    let (binding_opt, exp_opt, obs_slice) = match binding_id_opt {
        Some(bid) => {
            let b = pool.bindings.get(bid);
            let e = b.and_then(|binding| find_expectation_for_binding(binding, &pool.expectations));
            (b, e, collect_obs_for_binding(pool, bid, b))
        }
        None => (None, None, Vec::new()),
    };
    let eval = evaluate_claim_predicate(required_pred, binding_opt, exp_opt, &parsed, &obs_slice);
    let prio = BlockingPriority::from_claim_disposition(&eval.disposition);
    let verified_pred = if eval.status == VerdictStatus::Pass {
        claim_pred_opt
    } else {
        None
    };
    (eval, prio, verified_pred, claim_pred_opt)
}

fn collect_judgment_binding_ids(
    pool: &TruthEvidencePool,
    all_claims: &[(VerifiedJudgmentClaim, bool)],
) -> BTreeSet<String> {
    let mut binding_ids: BTreeSet<String> = pool.bindings.keys().cloned().collect();
    for entry in &pool.observations {
        let _ = binding_ids.insert(entry.obs.execution_binding_id.clone());
    }
    for (claim, _) in all_claims {
        if let Some(bid) = claim
            .doc
            .pointer("/proposition/execution_binding_id")
            .and_then(Value::as_str)
        {
            let _ = binding_ids.insert(bid.to_owned());
        }
    }
    binding_ids
}

fn evaluate_binding_executions_against_pool(
    pool: &TruthEvidencePool,
    binding_ids: &BTreeSet<String>,
    statuses: &mut Vec<VerdictStatus>,
    priorities: &mut Vec<(BlockingPriority, String)>,
) -> (Vec<Value>, bool) {
    if binding_ids.is_empty() {
        let eval: ExecutionMatchEvaluation = evaluate_test_execution_matches(None, None, &[]);
        statuses.push(eval.status);
        priorities.push((BlockingPriority::ExpectedMissing, eval.detail.clone()));
        return (
            vec![json!({
                "binding_id": Value::Null,
                "status": "unknown",
                "reason": "ExpectedExecutionMissing",
                "detail": eval.detail,
            })],
            eval.status == VerdictStatus::Unknown,
        );
    }
    let mut exec_checks = Vec::with_capacity(binding_ids.len());
    let mut any_unknown = false;
    for bid in binding_ids {
        let b = pool.bindings.get(bid.as_str());
        let e = b.and_then(|binding| find_expectation_for_binding(binding, &pool.expectations));
        let matching = collect_obs_for_binding(pool, bid, b);
        let eval = evaluate_test_execution_matches(b, e, &matching);
        statuses.push(eval.status);
        if eval.status == VerdictStatus::Unknown {
            any_unknown = true;
        }
        let reason_name = match eval.disposition {
            ExecutionMatchDisposition::Pass => "Matched",
            ExecutionMatchDisposition::Contradicted(r) | ExecutionMatchDisposition::Unknown(r) => {
                priorities.push((BlockingPriority::from_match_reason(r), eval.detail.clone()));
                r.engine_reason_name()
            }
        };
        exec_checks.push(json!({
            "binding_id": bid,
            "status": verdict_status_str_for_judgment(eval.status),
            "reason": reason_name,
            "detail": eval.detail,
        }));
    }
    (exec_checks, any_unknown)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Orchestration complète de vérité F008 lorsque le contrat, le profil ou les preuves sont F008"
)]
fn evaluate_judgment_truth_if_active_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    judge_actor_ref: &str,
    payload: &RecordJudgmentPayload,
    inferred_project: Option<ProjectId>,
    effective_run: Option<RunId>,
    daemon_stream_id: StreamId,
    allowed: Option<&HashSet<ProjectId>>,
    linked_obs: &[VerifiedJudgmentObs],
    linked_claims: &[VerifiedJudgmentClaim],
    contract_doc: Option<&Value>,
) -> Result<Option<Value>, StoreError> {
    let pool = load_truth_pool_conn(
        conn,
        artifacts_dir,
        payload,
        inferred_project,
        effective_run,
        daemon_stream_id,
        linked_obs,
        linked_claims,
    )?;
    let spec = resolve_contract_truth_spec_conn(
        conn,
        artifacts_dir,
        contract_doc,
        inferred_project,
        effective_run,
    )?;
    let truth_mode = pool.saw_f008_doc
        || !pool.bindings.is_empty()
        || spec.has_truth_rules
        || spec.has_unresolved_required_rules;
    if !truth_mode {
        return Ok(None);
    }

    let all_claims = load_all_scope_claims_conn(
        conn,
        artifacts_dir,
        judge_actor_ref,
        payload,
        effective_run,
        inferred_project,
        linked_obs,
        linked_claims,
        &pool,
        allowed,
    )?;
    let scored = score_truth_judgment_checks(&pool, &spec, payload, &all_claims);
    enforce_judgment_verdict_against_truth(
        payload.verdict,
        scored.overall_status,
        scored.allow_violated_on_unknown,
        &scored.priorities,
    )?;

    Ok(Some(json!({
        "overall_status": verdict_status_str_for_judgment(scored.overall_status),
        "execution_checks": scored.exec_checks,
        "claim_checks": scored.claim_checks,
    })))
}

struct ScoredTruthResult {
    overall_status: VerdictStatus,
    allow_violated_on_unknown: bool,
    exec_checks: Vec<Value>,
    claim_checks: Vec<Value>,
    priorities: Vec<(BlockingPriority, String)>,
}

struct TruthScoreAccum {
    statuses: Vec<VerdictStatus>,
    priorities: Vec<(BlockingPriority, String)>,
    all_unknowns_allow_fail: bool,
}

impl Default for TruthScoreAccum {
    fn default() -> Self {
        Self {
            statuses: Vec::new(),
            priorities: Vec::new(),
            all_unknowns_allow_fail: true,
        }
    }
}

fn collect_pool_and_spec_truth_blocks(
    pool: &TruthEvidencePool,
    spec: &ResolvedTruthSpec,
    acc: &mut TruthScoreAccum,
) {
    if let Some(ref msg) = pool.snapshot_mismatch {
        acc.statuses.push(VerdictStatus::Fail);
        acc.priorities
            .push((BlockingPriority::SnapshotMismatch, msg.clone()));
    }
    if let Some(ref msg) = pool.execution_mismatch {
        acc.statuses.push(VerdictStatus::Fail);
        acc.priorities
            .push((BlockingPriority::ExecutionMismatch, msg.clone()));
    }
    if let Some(ref msg) = pool.projection_invalid {
        acc.statuses.push(VerdictStatus::Fail);
        acc.priorities
            .push((BlockingPriority::ProjectionInvalid, msg.clone()));
    }
    if spec.has_unresolved_required_rules {
        acc.statuses.push(VerdictStatus::Unknown);
        acc.all_unknowns_allow_fail = false;
        acc.priorities.push((
            BlockingPriority::ContractRejected,
            String::from("règle requise du profil de contrat non résolue dans le registre épinglé"),
        ));
    }
}

fn collect_unsatisfied_truth_requirements(
    pool: &TruthEvidencePool,
    spec: &ResolvedTruthSpec,
    verdict: JudgmentVerdict,
    all_claims_empty: bool,
    satisfied_preds: &[PredicateRef],
    acc: &mut TruthScoreAccum,
) {
    for req_pred in &spec.predicates {
        if !satisfied_preds.contains(req_pred) {
            acc.statuses.push(VerdictStatus::Unknown);
            if !spec.predicate_allows_fail(*req_pred) {
                acc.all_unknowns_allow_fail = false;
            }
            acc.priorities.push((
                BlockingPriority::EvidenceUnavailable,
                format!(
                    "aucun claim vérifié passant pour le prédicat requis {}@{}",
                    req_pred.id.as_str(),
                    req_pred.version
                ),
            ));
        }
    }
    if spec.requires_claim_rule && all_claims_empty {
        acc.statuses.push(VerdictStatus::Unknown);
        if !spec.claim_rules_allow_fail() {
            acc.all_unknowns_allow_fail = false;
        }
        acc.priorities.push((
            BlockingPriority::EvidenceUnavailable,
            String::from("claim vérifiable requis absent"),
        ));
    }
    if verdict == JudgmentVerdict::Satisfied && pool.linked_test_obs_count == 0 {
        acc.statuses.push(VerdictStatus::Unknown);
        acc.all_unknowns_allow_fail = false;
        let fallback_prio = if pool.bindings.is_empty() {
            BlockingPriority::ExpectedMissing
        } else {
            BlockingPriority::EvidenceUnavailable
        };
        acc.priorities.push((
            fallback_prio,
            String::from(
                "verdict satisfied exige au moins une observation d'exécution de tests vérifiée",
            ),
        ));
    }
}

fn score_truth_judgment_checks(
    pool: &TruthEvidencePool,
    spec: &ResolvedTruthSpec,
    payload: &RecordJudgmentPayload,
    all_claims: &[(VerifiedJudgmentClaim, bool)],
) -> ScoredTruthResult {
    let binding_ids = collect_judgment_binding_ids(pool, all_claims);
    let mut acc = TruthScoreAccum::default();
    collect_pool_and_spec_truth_blocks(pool, spec, &mut acc);

    let (exec_checks, any_exec_unknown) = evaluate_binding_executions_against_pool(
        pool,
        &binding_ids,
        &mut acc.statuses,
        &mut acc.priorities,
    );
    if any_exec_unknown && !spec.execution_allows_fail() {
        acc.all_unknowns_allow_fail = false;
    }
    let (claim_checks, satisfied_preds, all_claim_unknowns_allow_fail) =
        evaluate_all_scope_claims_against_pool(
            pool,
            spec,
            payload,
            all_claims,
            &mut acc.statuses,
            &mut acc.priorities,
        );
    if !all_claim_unknowns_allow_fail {
        acc.all_unknowns_allow_fail = false;
    }
    collect_unsatisfied_truth_requirements(
        pool,
        spec,
        payload.verdict,
        all_claims.is_empty(),
        &satisfied_preds,
        &mut acc,
    );

    let overall_status = if acc.statuses.contains(&VerdictStatus::Fail) {
        VerdictStatus::Fail
    } else if acc.statuses.is_empty() || acc.statuses.contains(&VerdictStatus::Unknown) {
        VerdictStatus::Unknown
    } else {
        VerdictStatus::Pass
    };
    ScoredTruthResult {
        overall_status,
        allow_violated_on_unknown: overall_status == VerdictStatus::Unknown
            && acc.all_unknowns_allow_fail,
        exec_checks,
        claim_checks,
        priorities: acc.priorities,
    }
}

fn evaluate_all_scope_claims_against_pool(
    pool: &TruthEvidencePool,
    spec: &ResolvedTruthSpec,
    payload: &RecordJudgmentPayload,
    all_claims: &[(VerifiedJudgmentClaim, bool)],
    statuses: &mut Vec<VerdictStatus>,
    priorities: &mut Vec<(BlockingPriority, String)>,
) -> (Vec<Value>, Vec<PredicateRef>, bool) {
    let mut claim_checks = Vec::with_capacity(all_claims.len());
    let mut satisfied_preds: Vec<PredicateRef> = Vec::new();
    let mut all_unknowns_allow_fail = true;
    for (claim, is_linked) in all_claims {
        if !is_linked {
            let snap_sha = claim
                .doc
                .pointer("/subject/snapshot_ref/sha256")
                .and_then(Value::as_str);
            if snap_sha != Some(payload.subject.snapshot_ref.sha256.as_str()) {
                statuses.push(VerdictStatus::Fail);
                priorities.push((
                    BlockingPriority::SnapshotMismatch,
                    format!(
                        "snapshot_ref du claim {} diverge du jugement",
                        claim.evidence_id
                    ),
                ));
            }
        }
        let (eval, prio_opt, verified_pred, claim_pred_opt) =
            eval_single_claim_against_pool(claim, pool, &spec.predicates);
        statuses.push(eval.status);
        if eval.status == VerdictStatus::Unknown && !spec.claim_eval_allows_fail(claim_pred_opt) {
            all_unknowns_allow_fail = false;
        }
        if let Some(p) = prio_opt {
            priorities.push((p, eval.detail.clone()));
        }
        if let Some(vp) = verified_pred
            && !satisfied_preds.contains(&vp)
        {
            satisfied_preds.push(vp);
        }
        claim_checks.push(json!({
            "claim_id": claim.evidence_id,
            "linked_in_payload": is_linked,
            "status": verdict_status_str_for_judgment(eval.status),
            "reason": eval.reason_code_name,
            "detail": eval.detail,
        }));
    }
    (claim_checks, satisfied_preds, all_unknowns_allow_fail)
}

fn enforce_judgment_verdict_against_truth(
    verdict: JudgmentVerdict,
    overall_status: VerdictStatus,
    allow_violated_on_unknown: bool,
    priorities: &[(BlockingPriority, String)],
) -> Result<(), StoreError> {
    match verdict {
        JudgmentVerdict::Satisfied if overall_status != VerdictStatus::Pass => {
            let (prio, detail) = priorities
                .iter()
                .min_by_key(|(p, _)| *p)
                .cloned()
                .unwrap_or((
                    BlockingPriority::EvidenceUnavailable,
                    String::from("conditions contractuelles de vérité non satisfaites"),
                ));
            Err(StoreError::ContractViolation {
                reason: Some(prio.reason_code()),
                message: detail,
            })
        }
        JudgmentVerdict::Violated
            if overall_status == VerdictStatus::Pass
                || (overall_status == VerdictStatus::Unknown && !allow_violated_on_unknown) =>
        {
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: if overall_status == VerdictStatus::Pass {
                    String::from(
                        "verdict violated refusé : l'exécution et les claims vérifiables sont passants",
                    )
                } else {
                    String::from(
                        "verdict violated refusé : preuve inconnue soumise à une politique on_unknown = block",
                    )
                },
            })
        }
        JudgmentVerdict::Unknown if overall_status != VerdictStatus::Unknown => {
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: if overall_status == VerdictStatus::Pass {
                    String::from(
                        "verdict unknown refusé : toutes les preuves observables sont complètes et passantes",
                    )
                } else {
                    String::from(
                        "verdict unknown refusé : une contradiction ou un échec prouvé impose violated",
                    )
                },
            })
        }
        _ => Ok(()),
    }
}

const fn verdict_status_str_for_judgment(status: VerdictStatus) -> &'static str {
    match status {
        VerdictStatus::Pass => "pass",
        VerdictStatus::Fail => "fail",
        VerdictStatus::Unknown => "unknown",
    }
}

pub(super) fn is_valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
