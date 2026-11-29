// SPDX-License-Identifier: Apache-2.0
//! Resolve and compare the durable authority for one fast-forward preparation.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{ActorId, ProjectId, Revision, Sha256Digest, TimestampMs};
use unleash_protocol::{ReasonCode, canonical_sha256, git_integration::PrepareIntegrationPayload};
use uuid::Uuid;

use crate::{
    DaemonStateRow, GuardPolicyMode, PolicyIsolationMode, StoreConfig, StoreError, SubjectKind,
    commands::ensure_scope_not_frozen_tx,
    policies_secrets::{ensure_subject_not_blocked_tx, read_policy_summary_conn},
    projects_settings::get_project_conn,
    workflow_run_plan::{RunManifestTarget, load_run_manifest, parse_hash},
};

use super::{invalid, refused};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Mandate {
    pub(super) project: ProjectId,
    pub(super) project_revision: Revision,
    pub(super) repository: String,
    pub(super) principal: ActorId,
    pub(super) cause: Uuid,
    pub(super) deadline: TimestampMs,
    pub(super) policy_revision: Revision,
    pub(super) policy_digest: Sha256Digest,
    run_revision: Revision,
    mission_revision: Revision,
    workflow_version: String,
    definition_digest: Sha256Digest,
    plan_digest: Sha256Digest,
}

struct ActiveRun {
    principal: String,
    run_revision: i64,
    mission_revision: i64,
    workflow_version: String,
    definition_digest: String,
    plan_digest: String,
    cause: String,
    deadline: i64,
}

fn active_run(
    conn: &Connection,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    project: ProjectId,
    actor: &ActorId,
    payload: &PrepareIntegrationPayload,
) -> Result<ActiveRun, StoreError> {
    conn.query_row(
        "SELECT u.principal_id, r.revision, m.revision, r.workflow_version_id,
                v.content_hash, r.effective_bundle_hash, e.event_id, t.due_at_ms
         FROM workflow_runs r JOIN missions m ON m.mission_id=r.mission_id
         JOIN projects p ON p.project_id=m.project_id
         JOIN workflow_versions v ON v.workflow_version_id=r.workflow_version_id
         JOIN principals u ON u.principal_id=m.owner_user_id
         JOIN workflow_timers t ON t.run_id=r.run_id AND t.timer_kind='run_deadline'
         JOIN events e ON e.aggregate_id=r.run_id AND e.aggregate_type='workflow_run'
              AND e.event_type='RunStarted' AND e.project_id=p.project_id
              AND e.actor_id=u.actor_id AND e.stream_id=?5 AND e.payload_state='full'
         WHERE r.run_id=?1 AND m.mission_id=?2 AND p.project_id=?3 AND u.actor_id=?4
           AND r.purpose='operational' AND r.state='running' AND m.state='active'
           AND m.owner_kind='user' AND u.principal_kind='user' AND u.state='active'
           AND p.state='active' AND t.step_id IS NULL AND t.state='armed' AND t.due_at_ms>?6",
        params![
            payload.workflow_run_id.to_string(),
            payload.mission_id.to_string(),
            project.to_string(),
            actor.as_str(),
            daemon.stream_id.to_string(),
            now.as_i64(),
        ],
        |row| {
            Ok(ActiveRun {
                principal: row.get(0)?,
                run_revision: row.get(1)?,
                mission_revision: row.get(2)?,
                workflow_version: row.get(3)?,
                definition_digest: row.get(4)?,
                plan_digest: row.get(5)?,
                cause: row.get(6)?,
                deadline: row.get(7)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| StoreError::NotFound("Run et mandat d’intégration actifs".to_owned()))
}

impl Mandate {
    pub(super) fn read(
        conn: &Connection,
        daemon: &DaemonStateRow,
        now: TimestampMs,
        project: ProjectId,
        actor: &ActorId,
        payload: &PrepareIntegrationPayload,
    ) -> Result<Self, StoreError> {
        let run = active_run(conn, daemon, now, project, actor, payload)?;
        ensure_scope_not_frozen_tx(conn, Some(project), None, Some(payload.workflow_run_id))?;
        ensure_subject_not_blocked_tx(conn, SubjectKind::Actor, actor.as_str(), Some(project))?;
        if run.principal != actor.as_str() {
            ensure_subject_not_blocked_tx(
                conn,
                SubjectKind::Actor,
                &run.principal,
                Some(project),
            )?;
        }
        let project_record = get_project_conn(conn, project)?;
        let mut repositories = project_record
            .repositories
            .into_iter()
            .filter(|repository| repository.repo_id == payload.repo_id);
        let repository = repositories
            .next()
            .ok_or_else(|| StoreError::NotFound("dépôt rattaché au projet".to_owned()))?;
        if repositories.next().is_some() {
            return Err(invalid("dépôt rattaché ambigu"));
        }
        let policy = read_policy_summary_conn(conn, Some(project))?;
        let current_policy = policy.project_policy.as_ref().or(policy.global_policy.as_ref());
        if current_policy.is_none_or(|current| current.policy_version != payload.policy_version)
            || policy.effective_isolation_mode != PolicyIsolationMode::Standard
            || policy
                .guard_config
                .as_ref()
                .is_some_and(|guard| guard.guard_mode != GuardPolicyMode::BrokerOnly)
        {
            return Err(refused("politique locale incompatible ou périmée"));
        }
        let policy_revision = policy
            .global_policy
            .iter()
            .chain(&policy.project_policy)
            .map(|policy| policy.revision)
            .max()
            .unwrap_or(Revision::INITIAL);
        let policy_digest = canonical_sha256(&json!({
            "schema_version": 1,
            "global_policy": policy.global_policy,
            "project_policy": policy.project_policy,
            "guard_config": policy.guard_config,
        }))?;
        Ok(Self {
            project,
            project_revision: project_record.revision,
            repository: repository.root_path,
            principal: ActorId::new(run.principal)?,
            cause: Uuid::parse_str(&run.cause)
                .map_err(|_| invalid("cause du démarrage du Run illisible"))?,
            deadline: TimestampMs::new(run.deadline),
            policy_revision,
            policy_digest,
            run_revision: revision(run.run_revision)?,
            mission_revision: revision(run.mission_revision)?,
            workflow_version: run.workflow_version,
            definition_digest: parse_hash(&run.definition_digest)?,
            plan_digest: parse_hash(&run.plan_digest)?,
        })
    }

    pub(super) fn pinned_inputs(
        &self,
        conn: &Connection,
        config: &StoreConfig,
        command: unleash_domain::CommandId,
        payload: &PrepareIntegrationPayload,
    ) -> Result<(Value, Value), StoreError> {
        let plan = load_run_manifest(
            conn,
            config,
            &RunManifestTarget {
                run: payload.workflow_run_id,
                mission: &payload.mission_id.to_string(),
                version: &self.workflow_version,
                definition_hash: self.definition_digest,
                bundle_hash: self.plan_digest,
            },
        )?;
        if self.mission_revision != plan.mission_revision {
            return Err(refused("la révision du mandat a changé"));
        }
        plan.require_current_project_scopes(self.project, self.project_revision, command)?;
        plan.fast_forward_integration_inputs(conn, config, payload)?
            .ok_or_else(|| StoreError::CapabilityDenied {
                reason: ReasonCode::PolicyRefused,
                message: "La tâche épinglée n’autorise pas cette préparation fast-forward"
                    .to_owned(),
            })
    }
}

fn revision(value: i64) -> Result<Revision, StoreError> {
    u64::try_from(value)
        .map(Revision::new)
        .map_err(|_| invalid("révision de mandat Git illisible"))
}
