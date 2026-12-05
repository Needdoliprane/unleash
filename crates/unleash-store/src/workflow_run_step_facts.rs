// SPDX-License-Identifier: Apache-2.0
//! Read only the retained approval and completion facts of exact step activations.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, params};
use unleash_domain::{ProjectId, RunId, StepState};
use unleash_protocol::{MAX_WIRE_REVISION, workflow_step::WorkflowStepProjection};

use crate::StoreError;

pub(super) fn project_facts(
    conn: &Connection,
    run: RunId,
    project: ProjectId,
    steps: &mut [WorkflowStepProjection],
) -> Result<(), StoreError> {
    if steps.is_empty() {
        return Ok(());
    }
    let step_ids: Vec<_> = steps.iter().map(|step| step.step_id).collect();
    let ids = serde_json::to_string(&step_ids)?;
    let run = run.to_string();
    let project = project.to_string();
    let mut statement = conn.prepare(
        "SELECT DISTINCT step_id FROM actions
         WHERE run_id=?1 AND project_id=?2 AND state='approval_required'
           AND step_id IN (SELECT value FROM json_each(?3))",
    )?;
    let approvals = statement
        .query_map(params![run, project, ids], |row| row.get::<_, String>(0))?
        .collect::<Result<HashSet<_>, _>>()?;

    let mut completions = completion_facts(conn, &run, &project, &ids)?;
    for step in steps {
        let id = step.step_id.to_string();
        step.approval_required = approvals.contains(&id).then_some(true);
        if let Some(Some((duration, code))) = completions.remove(&id) {
            step.duration_ms = duration;
            step.failure_code =
                code.filter(|code| step.state == StepState::Failed && !code.trim().is_empty());
        }
    }
    Ok(())
}

type Completion = (Option<u64>, Option<String>);

fn completion_facts(
    conn: &Connection,
    run: &str,
    project: &str,
    ids: &str,
) -> Result<HashMap<String, Option<Completion>>, StoreError> {
    let mut statement = conn.prepare(STEP_COMPLETIONS)?;
    let observed = statement.query_map(params![run, project, ids], |row| {
        let started_at: Option<i64> = row.get(2)?;
        let finished_at: i64 = row.get(1)?;
        let duration = started_at.and_then(|start| elapsed_ms(start, finished_at));
        Ok((row.get::<_, String>(0)?, (duration, row.get(3)?)))
    })?;
    let mut completions = HashMap::new();
    for observed in observed {
        let (step_id, observation) = observed?;
        // Ambiguous completion provenance must not select one execution arbitrarily.
        completions
            .entry(step_id)
            .and_modify(|completion| *completion = None)
            .or_insert(Some(observation));
    }
    Ok(completions)
}

pub(super) fn elapsed_ms(started_at: i64, finished_at: i64) -> Option<u64> {
    finished_at
        .checked_sub(started_at)
        .and_then(|duration| u64::try_from(duration).ok())
        .filter(|duration| *duration <= MAX_WIRE_REVISION)
}

// Each eligible completion identifies the aggregate and the process attempt or fence.
// Retained timestamps from different attempts or streams cannot close each other.
const STEP_COMPLETIONS: &str = "
WITH observed AS (
    SELECT s.step_id,s.state FROM json_each(?3) p JOIN step_instances s ON s.step_id=p.value
    WHERE s.run_id=?1 AND s.state IN ('succeeded','failed','waiting_evidence')
),
completed(step_id, owner_kind, owner_id, start_type, execution_path, execution_key,
          stream_id, sequence, finished_at, failure_code) AS (
    SELECT t.step_id,'task',t.task_id,'TaskStarted','$.attempt_id',
           json_extract(e.payload_json,'$.attempt_id'),e.stream_id,e.sequence,e.occurred_at_ms,
           CASE WHEN s.state='failed' THEN (
               SELECT json_extract(r.payload_json,'$.reason') FROM events r
               WHERE r.aggregate_type='workflow_run' AND r.aggregate_id=?1
                 AND r.project_id=?2 AND r.stream_id=e.stream_id AND r.sequence>e.sequence
                 AND r.event_type='RunTerminated' AND r.payload_state='full'
                 AND r.causation_kind='event' AND r.causation_id=e.event_id
                 AND json_extract(r.payload_json,'$.state')='failed'
                 AND json_type(r.payload_json,'$.reason')='text'
               ORDER BY r.sequence DESC LIMIT 1
           ) END
    FROM observed s JOIN tasks t ON t.step_id=s.step_id
    JOIN events e ON e.aggregate_type='task' AND e.aggregate_id=t.task_id
      AND e.aggregate_revision=t.revision
    WHERE t.run_id=?1 AND t.state=s.state AND e.project_id=?2 AND e.payload_state='full'
      AND (e.event_type='TaskCompleted' AND s.state='succeeded'
           OR e.event_type='TaskContractRejected' AND s.state IN ('failed','waiting_evidence'))
      AND json_extract(e.payload_json,'$.run_id')=?1
      AND json_extract(e.payload_json,'$.step_id')=s.step_id
      AND json_extract(e.payload_json,'$.state')=s.state
      AND json_type(e.payload_json,'$.attempt_id')='text'
    UNION ALL
    SELECT w.step_id,'replay_worker',w.replay_worker_id,'ReplayWorkerStarted','$.fence',
           w.fence,e.stream_id,e.sequence,e.occurred_at_ms,NULL
    FROM observed s JOIN replay_workers w ON w.step_id=s.step_id
    JOIN events e ON e.aggregate_type='replay_worker' AND e.aggregate_id=w.replay_worker_id
      AND e.aggregate_revision=w.revision
    WHERE w.run_id=?1 AND w.state='ended' AND s.state='succeeded'
      AND e.project_id=?2 AND e.payload_state='full' AND e.event_type='ReplayWorkerEnded'
      AND json_extract(e.payload_json,'$.run_id')=?1
      AND json_extract(e.payload_json,'$.step_id')=s.step_id
      AND json_extract(e.payload_json,'$.fence')=w.fence
    UNION ALL
    SELECT w.step_id,'replay_worker',w.replay_worker_id,'ReplayWorkerStarted','$.fence',
           json_extract(e.payload_json,'$.fence'),
           e.stream_id,e.sequence,e.occurred_at_ms,
           CASE WHEN json_type(e.payload_json,'$.code')='text' THEN json_extract(e.payload_json,'$.code') END
    FROM observed s JOIN replay_workers w ON w.step_id=s.step_id
    JOIN events e ON e.aggregate_type='workflow_run' AND e.aggregate_id=w.run_id
    WHERE w.run_id=?1 AND w.state='failed' AND s.state='failed'
      AND e.project_id=?2 AND e.payload_state='full' AND e.event_type='RunTerminated'
      AND json_extract(e.payload_json,'$.state')='failed'
      AND json_extract(e.payload_json,'$.step_id')=s.step_id
      AND json_extract(e.payload_json,'$.replay_worker_id')=w.replay_worker_id
      AND (json_extract(e.payload_json,'$.fence') IS NULL OR json_extract(e.payload_json,'$.fence')=w.fence)
)
SELECT c.step_id,c.finished_at,(
    SELECT e.occurred_at_ms FROM events e
    WHERE e.aggregate_type=c.owner_kind AND e.aggregate_id=c.owner_id
      AND e.event_type=c.start_type AND e.stream_id=c.stream_id AND e.sequence<c.sequence
      AND e.project_id=?2 AND e.payload_state='full'
      AND json_extract(e.payload_json,'$.run_id')=?1
      AND json_extract(e.payload_json,'$.step_id')=c.step_id
      AND json_extract(e.payload_json,c.execution_path)=c.execution_key
    ORDER BY e.sequence DESC LIMIT 1
),c.failure_code
FROM completed c";
