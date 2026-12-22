// SPDX-License-Identifier: Apache-2.0
//! Construction stricte des enveloppes de commandes et rafraîchissement post-mutation.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::OperationName;
use uuid::Uuid;

use crate::sanitize::sanitize_single_line;
use crate::spaces::Transport;
use crate::spaces::overview_panel::GuidedSetupDraftState;
use crate::spaces::settings::{
    ExecutionPoolView, ProviderProfileBuildOptions,
    build_set_provider_profile_payload_with_options, canonical_connector_auth_mode,
    canonical_connector_client_profile, provider_profile_preset,
};
use crate::spaces::theme::request_query;
use crate::state::TuiState;

use super::CommandFormState;
use super::fields::{bool_or, field_map, int_or, opt_str, parse_csv, str_or, u64_or, uuid_or};

// ---------------------------------------------------------------------------
// Construction exacte de CommandEnvelope (payloads stricts)
// ---------------------------------------------------------------------------

pub(super) fn build_command_envelope_parts(
    pool: &ExecutionPoolView,
    drawer: &CommandFormState,
    op: OperationName,
) -> (Option<ProjectId>, Uuid, Revision, Map<String, Value>) {
    let map = field_map(&drawer.fields);
    let mut payload = Map::new();
    let project_id = drawer.project_id;
    let mut aggregate_id = drawer.aggregate_id;
    let mut expected_revision = drawer.expected_revision;

    let _ = payload_overview(
        op,
        &map,
        drawer,
        &mut aggregate_id,
        project_id,
        &mut payload,
    ) || payload_goals(op, &map, &mut aggregate_id, &mut payload)
        || payload_missions(op, &map, &mut aggregate_id, &mut payload)
        || payload_guided_setup(
            op,
            &map,
            &mut aggregate_id,
            &mut expected_revision,
            &mut payload,
        )
        || payload_git_integration(op, &map, &mut aggregate_id, &mut payload)
        || payload_worktrees_and_deps(op, &map, &mut aggregate_id, &mut payload)
        || payload_agents_and_conv(op, &map, &mut aggregate_id, &mut payload)
        || payload_workflow_drafts(op, &map, &mut aggregate_id, &mut payload)
        || payload_workflow_publish_sim(op, &map, &mut aggregate_id, &mut payload)
        || payload_workflow_runs(op, &map, &mut aggregate_id, &mut payload)
        || payload_workflow_run_steps(op, &map, &mut aggregate_id, &mut payload)
        || payload_automation_drafts(
            op,
            &map,
            &mut aggregate_id,
            &mut expected_revision,
            &mut payload,
        )
        || payload_automation_lifecycle(
            op,
            &map,
            &mut aggregate_id,
            &mut expected_revision,
            &mut payload,
        )
        || payload_skills(op, &map, &mut aggregate_id, &mut payload)
        || payload_roles(op, &map, &mut payload)
        || payload_discovery_intent(op, &map, project_id, &mut payload)
        || payload_discovery_decision(op, &map, &mut payload)
        || payload_knowledge_sources(op, &map, &mut aggregate_id, project_id, &mut payload)
        || payload_reports(op, &map, &mut aggregate_id, &mut payload)
        || payload_terminal_acquire(op, &map, &mut aggregate_id, project_id, &mut payload)
        || payload_terminal_stop_reconcile(op, &map, &mut aggregate_id, &mut payload)
        || payload_terminal_lease_io(op, &map, &mut aggregate_id, &mut payload)
        || payload_connectors(
            op,
            &map,
            &mut aggregate_id,
            &mut expected_revision,
            &mut payload,
        )
        || payload_providers(op, &map, &mut aggregate_id, &mut payload)
        || payload_policy_and_settings(pool, op, &map, &mut payload)
        || payload_secrets(op, &map, &mut aggregate_id, &mut payload)
        || payload_actions(op, &map, &mut aggregate_id, &mut payload)
        || payload_authority_subjects(op, &map, &mut aggregate_id, &mut payload)
        || payload_backup_and_admin(op, &map, &mut aggregate_id, &mut payload);

    (project_id, aggregate_id, expected_revision, payload)
}

pub(super) fn payload_overview(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    drawer: &CommandFormState,
    aggregate_id: &mut Uuid,
    project_id: Option<ProjectId>,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateProject => {
            payload.insert(
                String::from("name"),
                Value::String(str_or(map, "name", "Projet")),
            );
            payload.insert(
                String::from("weight"),
                Value::from(int_or(map, "weight", 5)),
            );
            if let Some(pid) = project_id {
                *aggregate_id = pid.as_uuid();
            }
        }
        OperationName::ReviseProject => {
            payload.insert(
                String::from("name"),
                Value::String(str_or(map, "name", "Alpha")),
            );
            payload.insert(
                String::from("description"),
                Value::String(map.get("description").cloned().unwrap_or_default()),
            );
            payload.insert(
                String::from("weight"),
                Value::from(int_or(map, "weight", 5)),
            );
            payload.insert(
                String::from("primary_root_path"),
                opt_str(map, "primary_root_path").map_or(Value::Null, Value::String),
            );
            let mut sources = drawer.preserved_sources.clone();
            if let Some(path) = opt_str(map, "adopt_workspace_path") {
                if !sources.iter().any(|source| {
                    source.get("path_or_uri").and_then(Value::as_str) == Some(path.as_str())
                }) {
                    sources.push(json!({"kind":"directory","path_or_uri":path,"label":"Espace local","read_only":false}));
                }
                payload.insert("adopt_workspace".into(), json!({"root_path":path}));
            }
            payload.insert(String::from("sources"), Value::Array(sources));
            payload.insert(
                String::from("repositories"),
                Value::Array(drawer.preserved_repositories.clone()),
            );
            payload.insert(
                String::from("settings_json"),
                Value::Object(drawer.preserved_settings_json.clone()),
            );
            if let Some(pid) = project_id {
                *aggregate_id = pid.as_uuid();
            }
        }
        _ => return false,
    }
    true
}

fn payload_goals(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateGoal => {
            payload.insert(
                String::from("title"),
                Value::String(str_or(map, "title", "Goal V1")),
            );
            payload.insert(
                String::from("completion_policy"),
                Value::String(str_or(map, "completion_policy", "mechanical")),
            );
            payload.insert(
                String::from("definition_ref"),
                Value::String(str_or(map, "definition_ref", "goal.v1")),
            );
            let crit = parse_csv(map.get("criteria").map_or("", String::as_str));
            if !crit.is_empty() {
                payload.insert(String::from("criteria"), json!(crit));
            }
            payload.insert(
                String::from("priority"),
                Value::from(int_or(map, "priority", 5)),
            );
        }
        OperationName::ReviseGoal => {
            if let Some(id) = opt_str(map, "goal_id").and_then(|s| Uuid::parse_str(&s).ok()) {
                *aggregate_id = id;
            }
            if let Some(dref) = opt_str(map, "definition_ref") {
                payload.insert(String::from("definition_ref"), Value::String(dref));
            }
            if let Some(c) = opt_str(map, "completion_policy") {
                payload.insert(String::from("completion_policy"), Value::String(c));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::RecordGoalDecision | OperationName::RecordMissionDecision => {
            let sid = str_or(map, "subject_id", &aggregate_id.to_string());
            if let Ok(id) = sid.parse::<Uuid>() {
                *aggregate_id = id;
            }
            payload.insert(String::from("subject_id"), Value::String(sid));
            payload.insert(
                String::from("verdict"),
                Value::String(str_or(map, "verdict", "accept")),
            );
            payload.insert(
                String::from("criteria_revision"),
                Value::from(u64_or(map, "criteria_revision", 1)),
            );
            payload.insert(
                String::from("reviewed_revision"),
                Value::from(u64_or(map, "reviewed_revision", 1)),
            );
            payload.insert(
                String::from("confirmed_explicitly"),
                Value::Bool(bool_or(map, "confirmed_explicitly", true)),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_missions(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::AssignMission => {
            payload.insert(
                String::from("completion_policy"),
                Value::String(str_or(map, "completion_policy", "mechanical")),
            );
            payload.insert(
                String::from("state"),
                Value::String(str_or(map, "state", "active")),
            );
            if let Some(gid) = opt_str(map, "goal_id") {
                payload.insert(String::from("goal_id"), Value::String(gid));
            }
        }
        OperationName::ReviseMission => {
            *aggregate_id = uuid_or(map, "mission_id", *aggregate_id);
            if let Some(la) = opt_str(map, "leader_agent_id") {
                payload.insert(String::from("leader_agent_id"), Value::String(la));
            }
            if let Some(cp) = opt_str(map, "completion_policy") {
                payload.insert(String::from("completion_policy"), Value::String(cp));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::PauseMission
        | OperationName::ResumeMission
        | OperationName::CancelMission => {
            *aggregate_id = uuid_or(map, "mission_id", *aggregate_id);
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_guided_setup(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    expected_revision: &mut Revision,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateGuidedSetupDraft => {
            payload.insert(
                String::from("template_id"),
                Value::String(str_or(map, "template_id", "template.reconcile-csv")),
            );
            payload.insert(
                String::from("name"),
                Value::String(str_or(map, "name", "Rapprocher deux CSV")),
            );
            payload.insert(
                String::from("goal"),
                Value::String(str_or(map, "goal", "Rapprocher deux CSV")),
            );
            payload.insert(
                String::from("completion_criteria"),
                json!(parse_csv(
                    map.get("completion_criteria")
                        .map_or("Preuves enregistrées", String::as_str)
                )),
            );
            payload.insert(
                String::from("model_policy"),
                Value::String(str_or(map, "model_policy", "forbidden")),
            );
        }
        OperationName::SaveGuidedSetupDraft => {
            *aggregate_id = uuid_or(map, "draft_id", *aggregate_id);
            let model_policy = str_or(map, "model_policy", "forbidden");
            let mode = if model_policy == "forbidden" {
                "replay"
            } else {
                "supervised"
            };
            payload.insert(
                String::from("name"),
                Value::String(str_or(map, "name", "Brouillon guidé")),
            );
            payload.insert(
                String::from("goal"),
                Value::String(str_or(map, "goal", "Objectif")),
            );
            payload.insert(
                String::from("completion_criteria"),
                json!(parse_csv(
                    map.get("completion_criteria")
                        .map_or("Preuves enregistrées", String::as_str)
                )),
            );
            payload.insert(
                String::from("sources"),
                json!(parse_csv(map.get("sources").map_or("", String::as_str))),
            );
            payload.insert(String::from("mode"), Value::String(String::from(mode)));
            payload.insert(String::from("model_policy"), Value::String(model_policy));
            if let Some(raw_params) = opt_str(map, "parameters")
                && let Ok(obj) = serde_json::from_str::<Map<String, Value>>(&raw_params)
            {
                payload.insert(String::from("parameters"), Value::Object(obj));
            }
            if let Some(pref) = opt_str(map, "provider_profile_ref") {
                payload.insert(String::from("provider_profile_ref"), Value::String(pref));
            }
            if let Some(raw_budget) = opt_str(map, "budget_micros")
                && let Ok(budget) = raw_budget.parse::<u64>()
            {
                payload.insert(String::from("budget_micros"), Value::from(budget));
            }
            payload.insert(
                String::from("policy_refs"),
                json!(parse_csv(map.get("policy_refs").map_or("", String::as_str))),
            );
        }
        OperationName::ValidateGuidedSetup => {
            let did = str_or(map, "draft_id", &aggregate_id.to_string());
            if let Ok(u) = did.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(String::from("draft_id"), Value::String(did));
            payload.insert(
                String::from("template_id"),
                Value::String(str_or(map, "template_id", "template.reconcile-csv")),
            );
        }
        OperationName::ApplyGuidedSetup => {
            payload_guided_apply(map, aggregate_id, expected_revision, payload);
        }
        _ => return false,
    }
    true
}

fn payload_guided_apply(
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    expected_revision: &mut Revision,
    payload: &mut Map<String, Value>,
) {
    if let Some(did) = opt_str(map, "draft_id") {
        if let Ok(u) = did.parse::<Uuid>()
            && !u.is_nil()
        {
            *aggregate_id = u;
        }
        payload.insert(String::from("draft_id"), Value::String(did));
    }
    let rev = u64_or(map, "draft_revision", expected_revision.as_u64());
    *expected_revision = Revision::new(rev);
    payload.insert(String::from("draft_revision"), Value::from(rev));
    if let Some(ch) = opt_str(map, "content_hash") {
        payload.insert(String::from("content_hash"), Value::String(ch));
    }
    payload.insert(
        String::from("template_id"),
        Value::String(str_or(map, "template_id", "template.reconcile-csv")),
    );
    if let Some(vid) = opt_str(map, "validation_id") {
        payload.insert(String::from("validation_id"), Value::String(vid));
    }
    if let Some(prev) = opt_str(map, "preview_digest") {
        payload.insert(String::from("preview_digest"), Value::String(prev));
    }
    payload.insert(
        String::from("model_policy"),
        Value::String(str_or(map, "model_policy", "forbidden")),
    );
}

fn payload_git_integration(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::PrepareIntegration => {
            let source_hex = str_or(map, "source_oid", "");
            let target_hex = str_or(map, "expected_target_oid", "");
            let source_fmt = if source_hex.len() == 64 {
                "sha256"
            } else {
                "sha1"
            };
            let target_fmt = if target_hex.len() == 64 {
                "sha256"
            } else {
                "sha1"
            };
            payload.insert(
                String::from("repo_id"),
                Value::String(str_or(map, "repo_id", "")),
            );
            payload.insert(
                String::from("mission_id"),
                Value::String(str_or(map, "mission_id", "")),
            );
            payload.insert(
                String::from("source_oid"),
                json!({ "format": source_fmt, "hex": source_hex }),
            );
            payload.insert(
                String::from("target_ref"),
                Value::String(str_or(map, "target_ref", "refs/heads/unleash-integration")),
            );
            payload.insert(
                String::from("expected_target_oid"),
                json!({ "format": target_fmt, "hex": target_hex }),
            );
            payload.insert(
                String::from("strategy"),
                Value::String(str_or(map, "strategy", "ff_only")),
            );
            payload.insert(
                String::from("workflow_run_id"),
                Value::String(str_or(map, "workflow_run_id", "")),
            );
            payload.insert(
                String::from("policy_version"),
                Value::String(String::from("unleash.git.v1")),
            );
            payload.insert(
                String::from("required_validation_ids"),
                Value::Array(Vec::new()),
            );
        }
        OperationName::PublishIntegration => {
            if let Some(cid) = opt_str(map, "candidate_id") {
                if let Ok(u) = cid.parse::<Uuid>()
                    && !u.is_nil()
                {
                    *aggregate_id = u;
                }
                payload.insert(String::from("candidate_id"), Value::String(cid));
            }
            payload.insert(
                String::from("target_ref"),
                Value::String(str_or(map, "target_ref", "refs/heads/unleash-integration")),
            );
            if let Some(r) = opt_str(map, "repo_id") {
                payload.insert(String::from("repo_id"), Value::String(r));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_worktrees_and_deps(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::RetireWorktree => {
            *aggregate_id = uuid_or(map, "worktree_id", *aggregate_id);
            payload.insert(
                String::from("worktree_id"),
                Value::String(aggregate_id.to_string()),
            );
            if let Some(p) = opt_str(map, "path") {
                payload.insert(String::from("path"), Value::String(p));
            }
            if let Some(rp) = opt_str(map, "retention_policy") {
                payload.insert(String::from("retention_policy"), Value::String(rp));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::RequestDependency => {
            payload.insert(
                String::from("producer_mission_id"),
                Value::String(str_or(map, "producer_mission_id", "")),
            );
            payload.insert(
                String::from("consumer_mission_id"),
                Value::String(str_or(map, "consumer_mission_id", "")),
            );
            payload.insert(
                String::from("expected_resource_ref"),
                Value::String(str_or(map, "expected_resource_ref", "artifact:build")),
            );
        }
        _ => return false,
    }
    true
}

pub(super) fn payload_agents_and_conv(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateAgent => {
            payload_create_agent(map, payload);
        }
        OperationName::AssignTask => {
            *aggregate_id = uuid_or(map, "task_id", *aggregate_id);
            payload.insert(
                String::from("agent_id"),
                Value::String(str_or(map, "agent_id", "")),
            );
        }
        OperationName::RequestInterruption => {
            let tid = str_or(map, "invocation_id", &aggregate_id.to_string());
            if let Ok(u) = tid.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(
                String::from("target_kind"),
                Value::String(str_or(map, "target_kind", "invocation")),
            );
            payload.insert(String::from("target_id"), Value::String(tid));
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Interruption TUI")),
            );
        }
        OperationName::RequestAgentReassignment => {
            *aggregate_id = uuid_or(map, "agent_id", *aggregate_id);
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Réaffectation TUI")),
            );
        }
        OperationName::SendHumanMessage => {
            *aggregate_id = uuid_or(map, "conversation_id", *aggregate_id);
            payload.insert(
                String::from("conversation_id"),
                Value::String(str_or(map, "conversation_id", "")),
            );
            payload.insert(
                String::from("body"),
                Value::String(str_or(map, "body", "Message TUI")),
            );
            if let Some(profile_id) = opt_str(map, "profile_id") {
                payload.insert(
                    String::from("assistant_request"),
                    json!({
                        "profile_id": profile_id,
                        "profile_version": int_or(map, "profile_version", 1),
                        "model_policy": str_or(map, "model_policy", "allowed_bounded"),
                        "max_output_tokens": int_or(map, "max_output_tokens", 512),
                        "timeout_ms": int_or(map, "timeout_ms", 60_000)
                    }),
                );
            }
            let cit = parse_csv(map.get("citations").map_or("", String::as_str));
            if !cit.is_empty() {
                payload.insert(String::from("citations"), json!(cit));
            }
        }
        OperationName::RequestContextCompaction => {
            *aggregate_id = uuid_or(map, "session_id", *aggregate_id);
            payload.insert(
                String::from("session_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "operator_request")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_create_agent(map: &BTreeMap<&'static str, String>, payload: &mut Map<String, Value>) {
    if str_or(map, "mode", "task_worker") == "bootstrap_project_leader" {
        payload.extend(Map::from_iter([
            ("mode".into(), json!("bootstrap_project_leader")),
            ("level".into(), json!("N+2")),
            (
                "role_binding_ref".into(),
                json!(str_or(map, "role_binding_ref", "")),
            ),
            ("objective".into(), json!(str_or(map, "objective", ""))),
        ]));
        return;
    }
    if str_or(map, "mode", "task_worker") == "operator_delegation" {
        payload.extend(Map::from_iter([
            ("mode".into(), json!("operator_delegation")),
            ("level".into(), json!(str_or(map, "level", "N"))),
            (
                "organization_parent_id".into(),
                json!(str_or(map, "organization_parent_id", "")),
            ),
            (
                "owner_agent_id".into(),
                json!(str_or(map, "owner_agent_id", "")),
            ),
            ("scope_ref".into(), json!(str_or(map, "scope_ref", ""))),
            (
                "role_binding_ref".into(),
                json!(str_or(map, "role_binding_ref", "")),
            ),
            ("objective".into(), json!(str_or(map, "objective", ""))),
            ("mission_id".into(), json!(str_or(map, "mission_id", ""))),
            (
                "mission_revision".into(),
                json!(u64_or(map, "mission_revision", 1)),
            ),
        ]));
        return;
    }
    payload.insert(
        String::from("mission_id"),
        Value::String(str_or(map, "mission_id", "")),
    );
    payload.insert(
        String::from("mission_revision"),
        Value::from(u64_or(map, "mission_revision", 1)),
    );
    payload.insert(
        String::from("task_id"),
        Value::String(str_or(map, "task_id", "")),
    );
    payload.insert(
        String::from("task_revision"),
        Value::from(u64_or(map, "task_revision", 1)),
    );
}

fn payload_workflow_drafts(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateWorkflowDraft => {
            payload.insert(
                String::from("source"),
                json!({ "kind": "text", "text": map.get("text").cloned().unwrap_or_default() }),
            );
        }
        OperationName::SaveWorkflowDraft => {
            payload.insert(
                String::from("text"),
                Value::String(map.get("text").cloned().unwrap_or_default()),
            );
        }
        OperationName::ValidateWorkflowDraft => {
            let did = str_or(map, "draft_id", &aggregate_id.to_string());
            if let Ok(u) = did.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(String::from("draft_id"), Value::String(did));
            payload.insert(
                String::from("draft_revision"),
                Value::from(u64_or(map, "draft_revision", 1)),
            );
            payload.insert(String::from("catalogue_snapshot_ref"), Value::Null);
        }
        OperationName::NormalizeWorkflowDraft => {
            let did = str_or(map, "draft_id", &aggregate_id.to_string());
            if let Ok(u) = did.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(String::from("draft_id"), Value::String(did));
            payload.insert(
                String::from("draft_revision"),
                Value::from(u64_or(map, "draft_revision", 1)),
            );
        }
        OperationName::DraftWorkflowFromIntent => {
            payload.insert(
                String::from("intent_text"),
                Value::String(str_or(map, "intent_text", "Workflow TUI")),
            );
            if let Some(t) = opt_str(map, "target_workflow_id") {
                payload.insert(String::from("target_workflow_id"), Value::String(t));
            }
        }
        _ => return false,
    }
    true
}

fn payload_workflow_publish_sim(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::SimulateWorkflow => {
            let did = str_or(map, "draft_id", &aggregate_id.to_string());
            if let Ok(u) = did.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(String::from("draft_id"), Value::String(did));
            if let Some(s) = opt_str(map, "scenario_name") {
                payload.insert(String::from("scenario_name"), Value::String(s));
            }
            payload.insert(String::from("seed"), Value::from(u64_or(map, "seed", 42)));
        }
        OperationName::PublishWorkflowVersion => {
            let did = str_or(map, "draft_id", &aggregate_id.to_string());
            if let Ok(u) = did.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(String::from("draft_id"), Value::String(did));
            payload.insert(
                String::from("draft_revision"),
                Value::from(u64_or(map, "draft_revision", 1)),
            );
            payload.insert(
                String::from("validation_report_id"),
                Value::String(str_or(map, "validation_report_id", "")),
            );
            payload.insert(
                String::from("normalized_digest"),
                Value::String(str_or(map, "normalized_digest", "")),
            );
            payload.insert(
                String::from("workflow_id"),
                Value::String(str_or(map, "workflow_id", "demo.workflow")),
            );
            payload.insert(
                String::from("expected_previous_version"),
                Value::from(u64_or(map, "expected_previous_version", 0)),
            );
        }
        _ => return false,
    }
    true
}

fn payload_workflow_runs(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateRun => {
            payload.insert(
                String::from("mission_id"),
                Value::String(str_or(map, "mission_id", "")),
            );
            let source_kind = str_or(map, "source_kind", "workflow_version");
            let mut source = serde_json::Map::from_iter([
                ("kind".into(), json!(source_kind)),
                (
                    "id".into(),
                    json!(str_or(map, "workflow_id", "demo.workflow")),
                ),
                ("version".into(), json!(u64_or(map, "version", 1))),
                ("digest".into(), json!(str_or(map, "digest", ""))),
            ]);
            if source_kind == "automation_version" {
                source.insert(
                    "automation_mode".into(),
                    json!(str_or(map, "automation_mode", "replay")),
                );
                source.insert(
                    "data_revision_ref".into(),
                    json!(str_or(map, "data_revision_ref", "")),
                );
            }
            payload.insert("source".into(), Value::Object(source));
            payload.insert(
                String::from("purpose"),
                Value::String(String::from("operational")),
            );
            payload.insert(String::from("predecessor_run_id"), Value::Null);
            payload.insert(
                String::from("selection_reason"),
                Value::String(str_or(map, "selection_reason", "Lancement TUI")),
            );
            payload.insert(
                String::from("scope_ref"),
                Value::String(str_or(map, "scope_ref", "")),
            );
        }
        OperationName::StartRun => {
            *aggregate_id = uuid_or(map, "run_id", *aggregate_id);
        }
        OperationName::PauseRun | OperationName::ResumeRun | OperationName::CancelRun => {
            let rid = str_or(map, "run_id", &aggregate_id.to_string());
            if let Ok(u) = rid.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(String::from("run_id"), Value::String(rid));
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_workflow_run_steps(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::AcceptStep => {
            *aggregate_id = uuid_or(map, "step_id", *aggregate_id);
            payload.insert(
                String::from("step_id"),
                Value::String(aggregate_id.to_string()),
            );
            if let Some(rid) = opt_str(map, "run_id") {
                payload.insert(String::from("run_id"), Value::String(rid));
            }
            payload.insert(
                String::from("step_attempt"),
                Value::from(u64_or(map, "step_attempt", 1)),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::RequestCorrection => {
            *aggregate_id = uuid_or(map, "step_id", *aggregate_id);
            payload.insert(
                String::from("step_id"),
                Value::String(aggregate_id.to_string()),
            );
            if let Some(rid) = opt_str(map, "run_id") {
                payload.insert(String::from("run_id"), Value::String(rid));
            }
            payload.insert(
                String::from("instructions"),
                Value::String(str_or(map, "instructions", "Vérifier avant reprise")),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::BindRole => {
            *aggregate_id = uuid_or(map, "run_id", *aggregate_id);
            payload.insert(
                String::from("run_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(
                String::from("slot_id"),
                Value::String(str_or(map, "slot_id", "reviewer")),
            );
            if let Some(rvid) = opt_str(map, "role_version_id") {
                payload.insert(String::from("role_version_id"), Value::String(rvid));
            }
            if let Some(j) = opt_str(map, "justification") {
                payload.insert(String::from("justification"), Value::String(j));
            }
        }
        _ => return false,
    }
    true
}

fn payload_automation_drafts(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    expected_revision: &mut Revision,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateAutomationDraft => {
            payload.insert(
                String::from("entry_id"),
                Value::String(str_or(map, "entry_id", "auto.reconcile.csv")),
            );
            payload.insert(
                String::from("origin_kind"),
                Value::String(str_or(map, "origin_kind", "manual")),
            );
            payload.insert(
                String::from("supported_modes"),
                json!([str_or(map, "mode", "replay")]),
            );
            if let Some(c) = opt_str(map, "content") {
                payload.insert(String::from("content"), Value::String(c));
            }
        }
        OperationName::SaveAutomationDraft => {
            if let Some(c) = opt_str(map, "content") {
                payload.insert(String::from("content"), Value::String(c));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::ValidateAutomationDraft => {
            *aggregate_id = uuid_or(map, "draft_id", *aggregate_id);
            let rev = u64_or(map, "draft_revision", expected_revision.as_u64().max(1));
            *expected_revision = Revision::new(rev);
            payload.insert(
                String::from("draft_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(String::from("draft_revision"), Value::from(rev));
        }
        OperationName::EvaluateAutomationDraft => {
            *aggregate_id = uuid_or(map, "draft_id", *aggregate_id);
            let rev = u64_or(map, "draft_revision", expected_revision.as_u64().max(1));
            *expected_revision = Revision::new(rev);
            payload.insert(
                String::from("draft_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(String::from("draft_revision"), Value::from(rev));
            payload.insert(
                String::from("automation_mode"),
                Value::String(str_or(map, "automation_mode", "replay")),
            );
            if let Some(t) = opt_str(map, "template_id") {
                payload.insert(String::from("template_id"), Value::String(t));
            }
            payload.insert(
                String::from("target"),
                Value::String(str_or(map, "target", "fixture")),
            );
            payload.insert(
                String::from("model_policy"),
                Value::String(str_or(map, "model_policy", "forbidden")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_automation_lifecycle(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    expected_revision: &mut Revision,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::LearnAutomation => {
            payload.insert(
                String::from("target_ref"),
                Value::String(str_or(map, "target_ref", "demo.learn.csv")),
            );
            payload.insert(
                String::from("model_policy"),
                Value::String(str_or(map, "model_policy", "allowed_bounded")),
            );
            payload.insert(
                String::from("budget_micros"),
                Value::from(u64_or(map, "budget_micros", 2_000_000)),
            );
        }
        OperationName::PublishAutomationVersion => {
            *aggregate_id = uuid_or(map, "draft_id", *aggregate_id);
            let rev = u64_or(map, "draft_revision", expected_revision.as_u64().max(1));
            *expected_revision = Revision::new(rev);
            payload.insert(
                String::from("draft_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(String::from("draft_revision"), Value::from(rev));
            if let Some(n) = opt_str(map, "release_notes") {
                payload.insert(String::from("release_notes"), Value::String(n));
            }
        }
        OperationName::DeprecateAutomationVersion | OperationName::RevokeAutomationVersion => {
            payload.insert(
                String::from("automation_version_id"),
                Value::String(str_or(map, "automation_version_id", "auto.reconcile.csv@1")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Décision TUI")),
            );
        }
        OperationName::ImportAutomationData => {
            payload.insert(
                String::from("source"),
                json!({ "kind": "project_file", "path": str_or(map, "path", "data/input.csv") }),
            );
            if let Some(sr) = opt_str(map, "schema_ref") {
                payload.insert(String::from("schema_ref"), Value::String(sr));
            }
        }
        OperationName::ValidateAutomationData => {
            payload.insert(
                String::from("data_revision_id"),
                Value::String(str_or(map, "data_revision_id", "data-rev-1")),
            );
            payload.insert(
                String::from("automation_version_id"),
                Value::String(str_or(map, "automation_version_id", "auto.reconcile.csv@1")),
            );
            payload.insert(
                String::from("automation_mode"),
                Value::String(str_or(map, "automation_mode", "replay")),
            );
        }
        OperationName::RepairAutomation => {
            if let Some(v) = opt_str(map, "source_automation_version_id") {
                payload.insert(
                    String::from("source_automation_version_id"),
                    Value::String(v),
                );
            }
            if let Some(rep) = opt_str(map, "source_report_id") {
                payload.insert(String::from("source_report_id"), Value::String(rep));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_skills(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateSkillDraft => {
            payload.insert(
                String::from("skill_id"),
                Value::String(str_or(map, "skill_id", "skill.example")),
            );
            payload.insert(
                String::from("content"),
                Value::String(str_or(map, "content", "name: skill\n")),
            );
        }
        OperationName::SaveSkillDraft => {
            if let Some(s) = opt_str(map, "skill_id") {
                payload.insert(String::from("skill_id"), Value::String(s));
            }
            payload.insert(
                String::from("content"),
                Value::String(str_or(map, "content", "name: skill\n")),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::RequestSkillEvaluation => {
            let draft_opt = opt_str(map, "draft_id");
            let reg_opt = opt_str(map, "registry_version_id");
            if let Some(ref did) = draft_opt {
                if let Ok(u) = did.parse::<Uuid>()
                    && !u.is_nil()
                {
                    *aggregate_id = u;
                }
                payload.insert(String::from("draft_id"), Value::String(did.clone()));
            }
            if let Some(ref rvid) = reg_opt {
                if draft_opt.is_none()
                    && let Ok(u) = rvid.parse::<Uuid>()
                    && !u.is_nil()
                {
                    *aggregate_id = u;
                }
                payload.insert(
                    String::from("registry_version_id"),
                    Value::String(rvid.clone()),
                );
            }
            if draft_opt.is_none() && reg_opt.is_none() {
                payload.insert(
                    String::from("draft_id"),
                    Value::String(aggregate_id.to_string()),
                );
            }
            payload.insert(
                String::from("content_digest"),
                Value::String(str_or(map, "content_digest", "")),
            );
            payload.insert(
                String::from("corpus_ref"),
                Value::String(str_or(map, "corpus_ref", "corpus.default")),
            );
            payload.insert(
                String::from("mode"),
                Value::String(str_or(map, "mode", "replay")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_roles(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::ValidateSkill | OperationName::ValidateRole => {
            payload.insert(
                String::from("artifact_id"),
                Value::String(str_or(map, "artifact_id", "artifact.v1")),
            );
            if let Some(v) = opt_str(map, "version") {
                payload.insert(String::from("version"), Value::String(v));
            }
        }
        OperationName::PublishSkillVersion
        | OperationName::DeprecateSkillVersion
        | OperationName::RevokeSkillVersion
        | OperationName::PublishRoleVersion
        | OperationName::DeprecateRoleVersion
        | OperationName::RevokeRoleVersion => {
            payload.insert(
                String::from("artifact_id"),
                Value::String(str_or(map, "artifact_id", "artifact.v1")),
            );
            if let Some(v) = opt_str(map, "version") {
                payload.insert(String::from("version"), Value::String(v));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::CreateRoleDraft => {
            payload.insert(
                String::from("role_id"),
                Value::String(str_or(map, "role_id", "role.reviewer")),
            );
            payload.insert(
                String::from("skills"),
                json!(parse_csv(map.get("skills").map_or("", String::as_str))),
            );
            if let Some(c) = opt_str(map, "content") {
                payload.insert(String::from("content"), Value::String(c));
            }
        }
        OperationName::SaveRoleDraft => {
            if let Some(id) = opt_str(map, "role_id") {
                payload.insert(String::from("role_id"), Value::String(id));
            }
            payload.insert(
                String::from("skills"),
                json!(parse_csv(map.get("skills").map_or("", String::as_str))),
            );
            if let Some(c) = opt_str(map, "content") {
                payload.insert(String::from("content"), Value::String(c));
            }
        }
        _ => return false,
    }
    true
}

fn payload_discovery_intent(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    project_id: Option<ProjectId>,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::DeclareWorkIntent => {
            payload.insert(
                String::from("category"),
                Value::String(str_or(map, "category", "technical_resource")),
            );
            payload.insert(
                String::from("objective"),
                Value::String(str_or(map, "objective", "Vérifier ressources")),
            );
            payload.insert(String::from("mission_id"), Value::Null);
            payload.insert(String::from("constraints"), Value::Array(Vec::new()));
            payload.insert(String::from("deadline_at"), Value::Null);
        }
        OperationName::DiscoverResources => {
            let pid = project_id.map_or_else(Uuid::nil, |id| id.as_uuid());
            payload.insert(
                String::from("intent_id"),
                Value::String(str_or(map, "intent_id", "")),
            );
            payload.insert(
                String::from("intent_revision"),
                Value::from(u64_or(map, "intent_revision", 1)),
            );
            payload.insert(
                String::from("resource_kinds"),
                json!(["technical_resource", "function"]),
            );
            payload.insert(
                String::from("query"),
                Value::String(str_or(map, "query", "*")),
            );
            payload.insert(
                String::from("scope"),
                json!({
                    "project_id": pid,
                    "repo_ids": [],
                    "source_binding_ids": [],
                    "registry_scopes": ["project", "global"]
                }),
            );
            payload.insert(String::from("consumer_context_ref"), Value::Null);
            payload.insert(String::from("include_unmerged"), Value::Bool(false));
            payload.insert(
                String::from("required_freshness"),
                Value::String(String::from("current_or_explicitly_partial")),
            );
            payload.insert(String::from("limit"), Value::from(20u64));
            payload.insert(String::from("opaque_cursor"), Value::Null);
        }
        _ => return false,
    }
    true
}

fn payload_discovery_decision(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::RecordDiscoveryDecision => {
            let iid = str_or(map, "intent_id", "");
            let qid = str_or(map, "query_id", "");
            payload.insert(String::from("intent_id"), Value::String(iid));
            payload.insert(
                String::from("intent_revision"),
                Value::from(u64_or(map, "intent_revision", 1)),
            );
            payload.insert(String::from("query_ids"), json!([qid]));
            payload.insert(
                String::from("purpose"),
                Value::String(String::from("pre_creation")),
            );
            payload.insert(
                String::from("decision"),
                Value::String(String::from("create")),
            );
            payload.insert(String::from("strategy"), Value::String(String::from("new")));
            payload.insert(String::from("candidate_ids"), Value::Array(Vec::new()));
            payload.insert(
                String::from("justification"),
                Value::String(str_or(map, "justification", "Justification TUI")),
            );
            payload.insert(String::from("target_resource_id"), Value::Null);
            payload.insert(String::from("target_version_ref"), Value::Null);
            payload.insert(String::from("supersedes_receipt_id"), Value::Null);
            payload.insert(String::from("creation_use_id"), Value::Null);
            payload.insert(
                String::from("expected_catalog_revision"),
                Value::from(u64_or(map, "expected_catalog_revision", 0)),
            );
        }
        OperationName::AttachDiscoveryReceipt => {
            payload.insert(
                String::from("discovery_receipt_id"),
                Value::String(str_or(map, "discovery_receipt_id", "")),
            );
            payload.insert(
                String::from("use_kind"),
                Value::String(str_or(map, "use_kind", "authorization")),
            );
            payload.insert(
                String::from("target_kind"),
                Value::String(str_or(map, "target_kind", "workflow")),
            );
            payload.insert(
                String::from("target_id"),
                Value::String(str_or(map, "target_id", "demo.workflow")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_knowledge_sources(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    project_id: Option<ProjectId>,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::RebuildIndex => {
            payload.insert(
                String::from("scope"),
                Value::String(str_or(map, "scope", "project")),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::AssignResource => {
            let pid = project_id.map_or_else(Uuid::nil, |id| id.as_uuid());
            payload.insert(
                String::from("connector_account_id"),
                Value::String(str_or(map, "connector_account_id", "acc-default")),
            );
            payload.insert(
                String::from("resource_id"),
                Value::String(str_or(map, "resource_id", "res-1")),
            );
            payload.insert(
                String::from("owner_type"),
                Value::String(String::from("project")),
            );
            payload.insert(String::from("owner_id"), Value::String(pid.to_string()));
            payload.insert(
                String::from("access_mode"),
                Value::String(str_or(map, "access_mode", "read_only")),
            );
            payload.insert(
                String::from("revision_policy"),
                Value::String(String::from("latest_at_activation")),
            );
        }
        OperationName::AssignDocumentScope => {
            payload.insert(
                String::from("root"),
                Value::String(str_or(map, "root", "/Specs")),
            );
            payload.insert(
                String::from("access_mode"),
                Value::String(str_or(map, "access_mode", "read_only")),
            );
        }
        OperationName::ConfigureWatch => {
            payload.insert(
                String::from("connector_account_id"),
                Value::String(str_or(map, "connector_account_id", "acc-default")),
            );
            payload.insert(String::from("scope"), Value::Object(Map::new()));
            payload.insert(
                String::from("poll_interval_s"),
                Value::from(u64_or(map, "poll_interval_s", 300)),
            );
            payload.insert(
                String::from("state"),
                Value::String(str_or(map, "state", "active")),
            );
        }
        OperationName::RemoveAssignment => {
            *aggregate_id = uuid_or(map, "assignment_id", *aggregate_id);
            payload.insert(
                String::from("assignment_id"),
                Value::String(str_or(map, "assignment_id", "")),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::RefreshResource => {
            if let Some(c) = opt_str(map, "connector_account_id") {
                payload.insert(String::from("connector_account_id"), Value::String(c));
            }
            if let Some(r) = opt_str(map, "resource_id") {
                payload.insert(String::from("resource_id"), Value::String(r));
            }
            payload.insert(
                String::from("mode"),
                Value::String(str_or(map, "mode", "delta_sync")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_reports(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateReportSnapshot => {
            let scope = str_or(map, "scope", "project");
            let subject_kind = str_or(map, "subject_kind", &scope);
            payload.insert(String::from("scope"), Value::String(scope));
            payload.insert(String::from("subject_kind"), Value::String(subject_kind));
            if let Some(s) = opt_str(map, "subject_id") {
                payload.insert(String::from("subject_id"), Value::String(s));
            }
            payload.insert(
                String::from("format"),
                Value::String(str_or(map, "format", "json")),
            );
        }
        OperationName::ExportReport => {
            *aggregate_id = uuid_or(map, "report_id", *aggregate_id);
            payload.insert(
                String::from("report_id"),
                Value::String(str_or(map, "report_id", &aggregate_id.to_string())),
            );
            payload.insert(
                String::from("format"),
                Value::String(str_or(map, "format", "markdown")),
            );
            payload.insert(
                String::from("include_evidence_refs"),
                Value::Bool(bool_or(map, "include_evidence_refs", true)),
            );
        }
        OperationName::ExportBundle => {
            payload.insert(
                String::from("target_ref"),
                json!({
                    "kind": str_or(map, "kind", "workflow_version"),
                    "id": str_or(map, "id", "demo.workflow")
                }),
            );
            payload.insert(
                String::from("format"),
                Value::String(str_or(map, "format", "json")),
            );
            payload.insert(
                String::from("include_dependencies"),
                Value::Bool(bool_or(map, "include_dependencies", true)),
            );
        }
        _ => return false,
    }
    true
}

fn payload_terminal_acquire(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    project_id: Option<ProjectId>,
    payload: &mut Map<String, Value>,
) -> bool {
    if op != OperationName::AcquireTerminal {
        return false;
    }
    let scope_rev = u64_or(map, "scope_revision", 1);
    if map.get("mode").map(String::as_str) == Some("registered") {
        let tid = str_or(map, "terminal_id", "");
        if let Ok(u) = tid.parse::<Uuid>() {
            *aggregate_id = u;
        }
        payload.insert(String::from("terminal_id"), Value::String(tid));
        payload.insert(
            String::from("process_run_uuid"),
            Value::String(str_or(map, "process_run_uuid", "")),
        );
        payload.insert(String::from("scope_revision"), Value::from(scope_rev));
        payload.insert(
            String::from("control_mode"),
            Value::String(String::from("exclusive")),
        );
    } else {
        let pid = project_id.map_or_else(Uuid::nil, |id| id.as_uuid());
        if let Some(mid) = opt_str(map, "mission_id") {
            payload.insert(String::from("mission_id"), Value::String(mid));
        } else {
            payload.insert(String::from("mission_id"), Value::Null);
        }
        payload.insert(String::from("invocation_id"), Value::Null);
        payload.insert(
            String::from("purpose_key"),
            Value::String(String::from("tui_interactive")),
        );
        payload.insert(
            String::from("reuse_policy"),
            Value::String(String::from("reuse_compatible")),
        );
        payload.insert(String::from("scope_id"), Value::String(pid.to_string()));
        payload.insert(String::from("scope_revision"), Value::from(scope_rev));
        payload.insert(String::from("worktree_id"), Value::Null);
        payload.insert(String::from("cwd"), Value::String(str_or(map, "cwd", ".")));
        payload.insert(
            String::from("program"),
            Value::String(str_or(map, "program", "/bin/sh")),
        );
        payload.insert(String::from("arguments"), Value::Array(Vec::new()));
        payload.insert(
            String::from("environment_profile_id"),
            Value::String(String::from("default")),
        );
        payload.insert(String::from("pty"), json!({ "rows": 24, "cols": 80 }));
        payload.insert(
            String::from("readiness"),
            json!({ "kind": "process_started", "timeout_ms": 5000 }),
        );
    }
    true
}

fn payload_terminal_stop_reconcile(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::StopProcess => {
            if let Some(t) = opt_str(map, "terminal_id") {
                if let Ok(u) = t.parse::<Uuid>()
                    && !u.is_nil()
                {
                    *aggregate_id = u;
                }
                payload.insert(String::from("terminal_id"), Value::String(t));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::ReconcileProcess => {
            let tid = str_or(map, "terminal_id", "");
            if let Ok(u) = tid.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(
                String::from("kind"),
                Value::String(String::from("attest_terminal_release")),
            );
            payload.insert(String::from("terminal_id"), Value::String(tid));
            payload.insert(
                String::from("process_run_uuid"),
                Value::String(str_or(map, "process_run_uuid", "")),
            );
            payload.insert(
                String::from("source_action_id"),
                Value::String(str_or(map, "source_action_id", "")),
            );
            payload.insert(
                String::from("source_dispatch_id"),
                Value::String(str_or(map, "source_dispatch_id", "")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_terminal_lease_io(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    if !matches!(
        op,
        OperationName::SendTerminalInput
            | OperationName::ResizeTerminal
            | OperationName::ReleaseTerminal
    ) {
        return false;
    }
    let tid = str_or(map, "terminal_id", "");
    if let Ok(u) = tid.parse::<Uuid>() {
        *aggregate_id = u;
    }
    payload.insert(String::from("terminal_id"), Value::String(tid));
    payload.insert(
        String::from("process_run_uuid"),
        Value::String(str_or(map, "process_run_uuid", "")),
    );
    payload.insert(
        String::from("lease_id"),
        Value::String(str_or(map, "lease_id", "")),
    );
    payload.insert(String::from("fence"), Value::from(u64_or(map, "fence", 1)));
    match op {
        OperationName::SendTerminalInput => {
            payload.insert(
                String::from("input_seq"),
                Value::from(u64_or(map, "input_seq", 1)),
            );
            let bytes = str_or(map, "input", "\n").into_bytes();
            payload.insert(String::from("payload_bytes"), Value::from(bytes));
        }
        OperationName::ResizeTerminal => {
            payload.insert(String::from("rows"), Value::from(u64_or(map, "rows", 24)));
            payload.insert(String::from("cols"), Value::from(u64_or(map, "cols", 100)));
        }
        _ => {}
    }
    true
}

fn payload_connectors(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    expected_revision: &mut Revision,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::ConnectAccount => {
            let provider = str_or(map, "provider", "google_drive");
            let provider = if provider == "onedrive" {
                String::from("microsoft_graph")
            } else {
                provider
            };
            payload.insert(String::from("provider"), Value::String(provider.clone()));
            let raw_auth = opt_str(map, "auth_mode");
            let is_secret_ref = provider == "notion"
                || raw_auth
                    .as_deref()
                    .is_some_and(|a| canonical_connector_auth_mode(a) == "secret_ref");
            let secret_ref = opt_str(map, "secret_ref_id");
            let profile_ref = opt_str(map, "profile_ref");
            if is_secret_ref {
                payload.insert(
                    String::from("auth_mode"),
                    Value::String(String::from("secret_ref")),
                );
                payload.insert(
                    String::from("client_profile"),
                    Value::String(String::from("internal_token")),
                );
                if let Some(sr) = secret_ref {
                    payload.insert(String::from("secret_ref_id"), Value::String(sr));
                }
                if *expected_revision > Revision::INITIAL {
                    payload.insert(
                        String::from("account_id"),
                        Value::String(aggregate_id.to_string()),
                    );
                }
            } else {
                if *expected_revision > Revision::INITIAL {
                    *aggregate_id = crate::backend::fresh_uuid();
                    *expected_revision = Revision::INITIAL;
                }
                let client_profile = canonical_connector_client_profile(
                    opt_str(map, "client_profile").as_deref(),
                    profile_ref.as_deref(),
                    false,
                );
                payload.insert(
                    String::from("auth_mode"),
                    Value::String(String::from("oauth_pkce")),
                );
                payload.insert(
                    String::from("client_profile"),
                    Value::String(String::from(client_profile)),
                );
                if client_profile == "bring_your_own"
                    && let Some(pref) = profile_ref
                {
                    payload.insert(String::from("profile_ref"), Value::String(pref));
                }
                payload.insert(String::from("pkce"), Value::Bool(true));
            }
        }
        OperationName::CancelAccountConnection => {
            *aggregate_id = uuid_or(map, "account_id", *aggregate_id);
            payload.insert(
                String::from("connection_id"),
                Value::String(str_or(map, "account_id", "acc-default")),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::DisconnectAccount | OperationName::TestConnectorAccount => {
            *aggregate_id = uuid_or(map, "account_id", *aggregate_id);
            payload.insert(
                String::from("connector_account_id"),
                Value::String(str_or(map, "account_id", "acc-default")),
            );
            if op == OperationName::TestConnectorAccount {
                payload.insert(String::from("bounded_check"), Value::Bool(true));
                payload.insert(String::from("max_items"), Value::from(10u64));
            } else if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_providers(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::SetProviderProfile => {
            *aggregate_id = uuid_or(map, "profile_id", *aggregate_id);
            let kind = str_or(map, "provider_kind", "ollama");
            let preset = provider_profile_preset(&kind);
            let model = str_or(map, "model", preset.default_model);
            let locality = str_or(
                map,
                "locality",
                if preset.is_local {
                    "local_only"
                } else {
                    "approved_remote"
                },
            );
            let auth = match opt_str(map, "secret_ref") {
                Some(sr) => json!({ "kind": "secret_ref", "secret_ref": sr }),
                None => json!({ "kind": "none" }),
            };
            let placement_override = opt_str(map, "placement_class").filter(|p| p != "auto");
            let max_inflight_override = map
                .get("max_inflight")
                .and_then(|raw| raw.trim().parse::<u64>().ok())
                .filter(|v| (1..=50).contains(v));
            let options = ProviderProfileBuildOptions {
                endpoint_override: opt_str(map, "endpoint"),
                placement_override,
                max_inflight_override,
                ca_cert_file: opt_str(map, "ca_cert_file"),
                client_cert_file: opt_str(map, "client_cert_file"),
                client_key_file: opt_str(map, "client_key_file"),
            };
            *payload = build_set_provider_profile_payload_with_options(
                kind, model, auth, &locality, &preset, &options,
            );
        }
        OperationName::TestProviderProfile => {
            *aggregate_id = uuid_or(map, "profile_id", *aggregate_id);
            let phase = str_or(map, "phase", "validate_config");
            let timeout_ms = if phase == "generation_probe" {
                15_000
            } else {
                5_000
            };
            payload.insert(
                String::from("profile_id"),
                Value::String(str_or(map, "profile_id", &aggregate_id.to_string())),
            );
            payload.insert(
                String::from("profile_version"),
                Value::from(u64_or(map, "profile_version", 1)),
            );
            payload.insert(String::from("phase"), Value::String(phase));
            payload.insert(String::from("capability_set"), Value::Array(Vec::new()));
            payload.insert(
                String::from("limits"),
                json!({
                    "timeout_ms": timeout_ms,
                    "max_calls": 1,
                    "max_output_tokens": 64,
                    "max_cost_usd_micros": 0
                }),
            );
            payload.insert(
                String::from("locality"),
                Value::String(str_or(map, "locality", "local_only")),
            );
            payload.insert(
                String::from("mandate_ref"),
                Value::String(
                    opt_str(map, "mandate_ref")
                        .unwrap_or_else(|| String::from("tui:manual_validation")),
                ),
            );
        }
        _ => return false,
    }
    true
}

fn payload_policy_and_settings(
    pool: &ExecutionPoolView,
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::SetPolicy => {
            payload.insert(
                String::from("scope_kind"),
                Value::String(String::from("global")),
            );
            payload.insert(
                String::from("scope_id"),
                Value::String(String::from("global")),
            );
            payload.insert(
                String::from("isolation_mode"),
                Value::String(str_or(map, "isolation_mode", "strict")),
            );
            payload.insert(
                String::from("policy_version"),
                Value::String(String::from("unleash.security.v1")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "TUI")),
            );
        }
        OperationName::ConfigureGuard => {
            payload.insert(String::from("config"), build_configure_guard_config(map));
        }
        OperationName::SetSettings => {
            payload.insert(
                String::from("scope_kind"),
                Value::String(String::from("user")),
            );
            payload.insert(
                String::from("scope_id"),
                Value::String(String::from("default")),
            );
            payload.insert(
                String::from("patch"),
                json!({
                    "confirm_retention_shortening": false,
                    "execution_pool": {
                        "max_active_executions": u64_or(map, "max_active_executions", 5),
                        "control_reserve_mode": str_or(map, "control_reserve_mode", "soft"),
                        "control_reserved_units": pool.control_reserved_units,
                        "control_burst_limit": pool.control_burst_limit,
                        "checkpoint_escalation_s": pool.checkpoint_escalation_s,
                        "project_weight": pool.project_weight
                    }
                }),
            );
        }
        _ => return false,
    }
    true
}

fn build_configure_guard_config(map: &BTreeMap<&'static str, String>) -> Value {
    let guard_mode = str_or(map, "guard_mode", "broker_only");
    let is_broker = guard_mode == "broker_only";
    let transport = if is_broker {
        String::from("none")
    } else {
        let raw = str_or(map, "transport", "https_tls");
        if raw == "none" {
            String::from("https_tls")
        } else {
            raw
        }
    };
    let endpoint = if is_broker {
        None
    } else {
        opt_str(map, "endpoint")
    };
    let secret_ref_id = if is_broker {
        None
    } else {
        opt_str(map, "secret_ref_id")
    };
    let fallback_policy_ref = if guard_mode == "guard_optional" {
        opt_str(map, "fallback_policy_ref")
            .or_else(|| Some(String::from("policy.local.fallback.v1")))
    } else {
        None
    };
    let raw_mapping = str_or(map, "guard_mapping_profile", "none_accepted");
    let guard_mapping_profile = if is_broker {
        String::from("none_accepted")
    } else if matches!(raw_mapping.as_str(), "none_accepted" | "unverified") {
        String::from("unleash.guard_mapping.approval_v1")
    } else {
        raw_mapping
    };
    json!({
        "config_id": "default",
        "guard_mode": guard_mode,
        "endpoint": endpoint,
        "transport": transport,
        "secret_ref_id": secret_ref_id,
        "evaluate_timeout_ms": 2000,
        "health_check_interval_s": 30,
        "decision_cache_max_age_s": 300,
        "fallback_policy_ref": fallback_policy_ref,
        "guard_mapping_profile": guard_mapping_profile,
        "reason": str_or(map, "reason", "Configuration AI-Guard TUI")
    })
}

fn payload_secrets(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::SetSecretReference => {
            *aggregate_id = uuid_or(map, "target_id", *aggregate_id);
            payload.insert(
                String::from("opaque_secret_ref"),
                Value::String(str_or(map, "opaque_secret_ref", "secretref:local:1")),
            );
            payload.insert(
                String::from("target_kind"),
                Value::String(str_or(map, "target_kind", "provider_profile")),
            );
            payload.insert(
                String::from("target_id"),
                Value::String(str_or(map, "target_id", "default")),
            );
        }
        OperationName::RevokeSecretReference => {
            *aggregate_id = uuid_or(map, "secret_ref_id", *aggregate_id);
            payload.insert(
                String::from("secret_ref_id"),
                Value::String(str_or(map, "secret_ref_id", "secretref:local:1")),
            );
            payload.insert(
                String::from("revocation"),
                Value::String(str_or(map, "revocation", "local_only")),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_actions(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::ResolveActionApproval => {
            *aggregate_id = uuid_or(map, "action_id", *aggregate_id);
            payload.insert(
                String::from("action_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(
                String::from("approval_scope"),
                Value::String(str_or(map, "approval_scope", "external_dispatch")),
            );
            payload.insert(
                String::from("payload_digest"),
                Value::String(str_or(map, "payload_digest", "")),
            );
            payload.insert(
                String::from("decision"),
                Value::String(str_or(map, "decision", "approve")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Approbation TUI")),
            );
        }
        OperationName::ReconcileAction => {
            *aggregate_id = uuid_or(map, "action_id", *aggregate_id);
            payload.insert(
                String::from("action_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(
                String::from("outcome"),
                Value::String(str_or(map, "outcome", "unknown")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Réconciliation TUI")),
            );
        }
        OperationName::ResolveActionOutcome => {
            *aggregate_id = uuid_or(map, "action_id", *aggregate_id);
            payload.insert(
                String::from("action_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(
                String::from("disposition"),
                Value::String(str_or(map, "disposition", "acknowledge_unknown")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Disposition TUI")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_authority_subjects(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::ResumeRecoveredInvocation => {
            *aggregate_id = uuid_or(map, "invocation_id", *aggregate_id);
            payload.insert(
                String::from("invocation_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Reprise contrôlée")),
            );
        }
        OperationName::SuspendSubject
        | OperationName::ResumeSubject
        | OperationName::RevokeSubject => {
            *aggregate_id = uuid_or(map, "subject_id", *aggregate_id);
            payload.insert(
                "scope_kind".into(),
                json!(str_or(map, "scope_kind", "global")),
            );
            payload.insert("scope_id".into(), json!(str_or(map, "scope_id", "global")));
            payload.insert(
                String::from("subject_kind"),
                Value::String(str_or(map, "subject_kind", "agent")),
            );
            payload.insert(
                String::from("subject_id"),
                Value::String(str_or(map, "subject_id", "")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Décision sécurité TUI")),
            );
        }
        OperationName::RecordDeclassificationDecision => {
            let source_policy = str_or(map, "source_policy", "project");
            let target_policy = str_or(map, "target_policy", "approved_remote");
            let mut entries = map.get("sources").map_or_else(Vec::new, |s| parse_csv(s));
            if entries.is_empty() {
                entries.push(String::from("doc:local"));
            }
            let sources: Vec<Value> = entries
                .into_iter()
                .map(|source_ref| {
                    json!({
                        "source_ref": source_ref,
                        "policy_before": source_policy,
                        "policy_after": target_policy,
                    })
                })
                .collect();
            payload.insert(String::from("sources"), Value::Array(sources));
            payload.insert(
                String::from("transformation"),
                Value::String(str_or(map, "transformation", "redaction_pii")),
            );
            payload.insert(
                String::from("destination"),
                Value::String(str_or(map, "destination", "approved_remote")),
            );
            payload.insert(
                String::from("content_digest"),
                Value::String(str_or(map, "content_digest", "")),
            );
            payload.insert(
                String::from("scope"),
                Value::String(str_or(map, "scope", "project")),
            );
            payload.insert(
                String::from("valid_until_ms"),
                Value::from(int_or(map, "valid_until_ms", 4_102_444_800_000)),
            );
            payload.insert(
                String::from("justification"),
                Value::String(str_or(map, "justification", "Revue humaine")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_backup_and_admin(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::RequestBackup => {}
        OperationName::ValidateBackup => {
            *aggregate_id = uuid_or(map, "backup_id", *aggregate_id);
            if let Some(b) = opt_str(map, "backup_id") {
                payload.insert(String::from("backup_id"), Value::String(b));
            }
            if let Some(p) = opt_str(map, "manifest_path") {
                payload.insert(String::from("manifest_path"), Value::String(p));
            }
        }
        OperationName::RestoreBackup => {
            *aggregate_id = uuid_or(map, "backup_id", *aggregate_id);
            if let Some(b) = opt_str(map, "backup_id") {
                payload.insert(String::from("backup_id"), Value::String(b));
            }
            payload.insert(
                String::from("confirm_exclusive_recovery"),
                Value::Bool(bool_or(map, "confirm_exclusive_recovery", true)),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::PurgeHistory => {
            payload.insert(
                String::from("scope_kind"),
                Value::String(String::from("user")),
            );
            payload.insert(
                String::from("scope_id"),
                Value::String(String::from("default")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Purge contrôlée")),
            );
        }
        OperationName::StopDaemon => {
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
            if let Some(ms) = map
                .get("drain_timeout_ms")
                .and_then(|s| s.parse::<u64>().ok())
            {
                payload.insert(String::from("drain_timeout_ms"), Value::from(ms));
            }
        }
        _ => return false,
    }
    true
}

fn sync_guided_after_completed(
    state: &mut TuiState,
    op: OperationName,
    agg: Uuid,
    rev: Revision,
    result_ref: Option<&str>,
    envelope: &unleash_protocol::CommandEnvelope,
) {
    match op {
        OperationName::CreateGuidedSetupDraft => {
            let tpl = state
                .spaces
                .overview_meta
                .templates
                .get(state.spaces.overview_meta.selected_template)
                .cloned();
            if let Some(t) = tpl {
                let mut draft = GuidedSetupDraftState::from_template(&t, envelope.project_id);
                if let Some(n) = envelope.payload.get("name").and_then(Value::as_str) {
                    draft.name = sanitize_single_line(n);
                }
                if let Some(g) = envelope.payload.get("goal").and_then(Value::as_str) {
                    draft.goal = sanitize_single_line(g);
                }
                draft.draft_id = Some(agg);
                draft.expected_revision = rev;
                draft.draft_state = String::from("draft");
                state.spaces.overview_meta.guided_draft = Some(draft);
            }
        }
        OperationName::SaveGuidedSetupDraft => {
            if let Some(draft) = state.spaces.overview_meta.guided_draft.as_mut() {
                sync_saved_guided_payload(draft, &envelope.payload);
                draft.expected_revision = rev;
                draft.dirty = false;
                draft.dirty_fields.clear();
                draft.conflicting_fields.clear();
                draft.invalidate_verification();
            }
            state.spaces.overview_meta.server_draft_conflict = None;
        }
        OperationName::ValidateGuidedSetup => {
            if let Some(draft) = state.spaces.overview_meta.guided_draft.as_mut() {
                draft.expected_revision = rev;
                draft.preview_digest = None;
                draft.server_preview_hash = None;
                draft.preview = None;
                draft.validation_status = None;
                draft.validation_errors.clear();
                draft.missing_prerequisites.clear();
                if let Some(vid) = result_ref.and_then(|r| r.strip_prefix("guided-validation:")) {
                    draft.validation_id = Some(vid.to_owned());
                }
            }
        }
        OperationName::ApplyGuidedSetup => {
            if let Some(draft) = state.spaces.overview_meta.guided_draft.as_mut() {
                draft.expected_revision = rev;
                draft.draft_state = String::from("applied");
            }
        }
        _ => return,
    }
    state.spaces.overview_meta.sync_guided_draft_cache();
}

fn sync_saved_guided_payload(draft: &mut GuidedSetupDraftState, payload: &Map<String, Value>) {
    if let Some(n) = payload.get("name").and_then(Value::as_str) {
        draft.name = sanitize_single_line(n);
    }
    if let Some(g) = payload.get("goal").and_then(Value::as_str) {
        draft.goal = sanitize_single_line(g);
    }
    if let Some(arr) = payload.get("completion_criteria").and_then(Value::as_array) {
        draft.completion_criteria = arr
            .iter()
            .filter_map(Value::as_str)
            .map(sanitize_single_line)
            .collect();
    }
    if let Some(arr) = payload.get("sources").and_then(Value::as_array) {
        draft.sources = arr
            .iter()
            .filter_map(Value::as_str)
            .map(sanitize_single_line)
            .collect();
    }
    if let Some(m) = payload.get("mode").and_then(Value::as_str) {
        draft.mode = sanitize_single_line(m);
    }
    if let Some(mp) = payload.get("model_policy").and_then(Value::as_str) {
        draft.model_policy = sanitize_single_line(mp);
    }
    if let Some(obj) = payload.get("parameters").and_then(Value::as_object) {
        draft.parameters = Some(obj.clone());
    }
    if let Some(pref) = payload.get("provider_profile_ref").and_then(Value::as_str) {
        draft.provider_profile_ref = Some(sanitize_single_line(pref));
    }
    if let Some(b) = payload.get("budget_micros").and_then(Value::as_u64) {
        draft.budget_micros = Some(b);
    }
    if let Some(arr) = payload.get("policy_refs").and_then(Value::as_array) {
        draft.policy_refs = arr
            .iter()
            .filter_map(Value::as_str)
            .map(sanitize_single_line)
            .collect();
    }
}

pub(super) fn sync_context_after_completed(
    state: &mut TuiState,
    op: OperationName,
    agg: Uuid,
    rev: Revision,
    result_ref: Option<&str>,
    envelope: &unleash_protocol::CommandEnvelope,
) {
    match op {
        OperationName::ImportAutomationData | OperationName::ValidateAutomationData => {
            if envelope.project_id == state.spaces.overview.selected_project {
                state
                    .spaces
                    .automations
                    .csv_mutation_completed(envelope, result_ref);
                crate::app::clear_csv_inspector(state);
            }
        }
        OperationName::CreateProject => {
            let pid = ProjectId::from_uuid(agg);
            state.spaces.overview.selected_project = Some(pid);
        }
        OperationName::CreateGuidedSetupDraft
        | OperationName::SaveGuidedSetupDraft
        | OperationName::ValidateGuidedSetup
        | OperationName::ApplyGuidedSetup => {
            sync_guided_after_completed(state, op, agg, rev, result_ref, envelope);
        }
        OperationName::CreateWorkflowDraft | OperationName::SaveWorkflowDraft => {
            state.spaces.automations.workflow_draft.draft_id = Some(agg.to_string());
            state.spaces.automations.workflow_draft.draft_revision = rev;
        }
        OperationName::DeclareWorkIntent => {
            state.spaces.knowledge.active_intent = Some((agg, rev.as_u64().max(1)));
        }
        OperationName::DiscoverResources => {
            state.spaces.knowledge.last_query_id = Some(agg);
        }
        OperationName::SendTerminalInput => {
            state.spaces.terminals.terminal_input_draft.clear();
            let tid = agg.to_string();
            let sent_seq = envelope
                .payload
                .get("input_seq")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            if let Some(p) = state
                .spaces
                .terminals
                .processes
                .iter_mut()
                .find(|p| p.terminal_id == tid)
            {
                p.input_seq = p.input_seq.max(sent_seq).saturating_add(1);
                p.revision = rev;
            }
        }
        OperationName::ValidateBackup => {
            state.spaces.terminals.mark_backup_validated(agg);
        }
        OperationName::ResolveActionApproval => {
            let decision = envelope
                .payload
                .get("decision")
                .and_then(Value::as_str)
                .unwrap_or("resolved");
            state
                .spaces
                .terminals
                .mark_approval_decided(agg, decision, rev);
        }
        _ => {}
    }
}

pub(super) fn emit_refresh_queries(
    state: &mut TuiState,
    transport: Transport<'_>,
    op: OperationName,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    new_revision: Revision,
) {
    match op {
        OperationName::CreateProject
        | OperationName::ReviseProject
        | OperationName::CreateGoal
        | OperationName::ReviseGoal
        | OperationName::RecordGoalDecision
        | OperationName::AssignMission
        | OperationName::ReviseMission
        | OperationName::RecordMissionDecision
        | OperationName::PauseMission
        | OperationName::ResumeMission
        | OperationName::CancelMission
        | OperationName::ApplyGuidedSetup => {
            let _ = request_query(transport, OperationName::GetStateSnapshot, None, Map::new());
            let _ = request_query(
                transport,
                OperationName::GetOverview,
                project_id,
                Map::new(),
            );
            let _ = request_query(transport, OperationName::ListGoals, project_id, Map::new());
        }
        OperationName::CreateGuidedSetupDraft | OperationName::SaveGuidedSetupDraft => {
            let mut q = Map::new();
            q.insert(
                String::from("draft_id"),
                Value::String(aggregate_id.to_string()),
            );
            let _ = request_query(transport, OperationName::GetGuidedSetupDraft, project_id, q);
        }
        OperationName::ValidateGuidedSetup => {
            let mut q = Map::new();
            q.insert(
                String::from("draft_id"),
                Value::String(aggregate_id.to_string()),
            );
            q.insert(
                String::from("draft_revision"),
                Value::from(new_revision.as_u64()),
            );
            let _ = request_query(
                transport,
                OperationName::GetGuidedSetupValidation,
                project_id,
                q,
            );
        }
        _ => emit_refresh_queries_collab(
            state,
            transport,
            op,
            project_id,
            aggregate_id,
            new_revision,
        ),
    }
}

fn emit_refresh_queries_collab(
    state: &mut TuiState,
    transport: Transport<'_>,
    op: OperationName,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    new_revision: Revision,
) {
    match op {
        OperationName::PrepareIntegration
        | OperationName::PublishIntegration
        | OperationName::RetireWorktree
        | OperationName::RequestDependency => {
            let _ = request_query(
                transport,
                OperationName::ListWorkspaces,
                project_id,
                Map::new(),
            );
            let _ = request_query(
                transport,
                OperationName::ListDependencies,
                project_id,
                Map::new(),
            );
        }
        OperationName::CreateAgent
        | OperationName::AssignTask
        | OperationName::RequestInterruption
        | OperationName::RequestAgentReassignment
        | OperationName::RequestContextCompaction => {
            let _ = request_query(transport, OperationName::ListAgents, project_id, Map::new());
            let _ = request_query(
                transport,
                OperationName::ListInvocations,
                project_id,
                Map::new(),
            );
        }
        OperationName::SendHumanMessage => {
            let _ = request_query(
                transport,
                OperationName::ListConversations,
                project_id,
                Map::new(),
            );
            let _ = request_query(
                transport,
                OperationName::ListDecisions,
                project_id,
                Map::new(),
            );
        }
        _ => emit_refresh_queries_secondary(
            state,
            transport,
            op,
            project_id,
            aggregate_id,
            new_revision,
        ),
    }
}

fn emit_refresh_queries_secondary(
    state: &mut TuiState,
    transport: Transport<'_>,
    op: OperationName,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    new_revision: Revision,
) {
    match op {
        OperationName::ImportAutomationData | OperationName::ValidateAutomationData => {
            if project_id == state.spaces.overview.selected_project {
                let _ = request_query(
                    transport,
                    OperationName::SearchAutomations,
                    project_id,
                    Map::new(),
                );
                if let Some(reference) = state.spaces.automations.csv_revision_id.clone() {
                    let _ = state
                        .spaces
                        .automations
                        .request_data_revision(transport, project_id, reference);
                }
            }
        }
        OperationName::CreateWorkflowDraft
        | OperationName::SaveWorkflowDraft
        | OperationName::ValidateWorkflowDraft
        | OperationName::NormalizeWorkflowDraft
        | OperationName::DraftWorkflowFromIntent
        | OperationName::SimulateWorkflow
        | OperationName::PublishWorkflowVersion
        | OperationName::CreateRun
        | OperationName::StartRun
        | OperationName::PauseRun
        | OperationName::ResumeRun
        | OperationName::CancelRun
        | OperationName::AcceptStep
        | OperationName::RequestCorrection
        | OperationName::BindRole => {
            let _ = request_query(
                transport,
                OperationName::ListWorkflows,
                project_id,
                Map::new(),
            );
            let _ = request_query(
                transport,
                OperationName::GetOverview,
                project_id,
                Map::new(),
            );
        }
        OperationName::CreateAutomationDraft
        | OperationName::SaveAutomationDraft
        | OperationName::ValidateAutomationDraft
        | OperationName::EvaluateAutomationDraft
        | OperationName::LearnAutomation
        | OperationName::PublishAutomationVersion
        | OperationName::DeprecateAutomationVersion
        | OperationName::RevokeAutomationVersion
        | OperationName::RepairAutomation => {
            let _ = request_query(
                transport,
                OperationName::SearchAutomations,
                project_id,
                Map::new(),
            );
        }
        OperationName::CreateSkillDraft
        | OperationName::SaveSkillDraft
        | OperationName::ValidateSkill
        | OperationName::RequestSkillEvaluation
        | OperationName::PublishSkillVersion
        | OperationName::DeprecateSkillVersion
        | OperationName::RevokeSkillVersion => {
            let _ = request_query(
                transport,
                OperationName::SearchSkills,
                project_id,
                Map::new(),
            );
        }
        OperationName::CreateRoleDraft
        | OperationName::SaveRoleDraft
        | OperationName::ValidateRole
        | OperationName::PublishRoleVersion
        | OperationName::DeprecateRoleVersion
        | OperationName::RevokeRoleVersion => {
            let _ = request_query(
                transport,
                OperationName::SearchRoles,
                project_id,
                Map::new(),
            );
        }
        _ => emit_refresh_queries_ops(state, transport, op, project_id, aggregate_id, new_revision),
    }
}

fn emit_refresh_queries_ops(
    state: &mut TuiState,
    transport: Transport<'_>,
    op: OperationName,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    new_revision: Revision,
) {
    match op {
        OperationName::DeclareWorkIntent
        | OperationName::DiscoverResources
        | OperationName::RecordDiscoveryDecision
        | OperationName::AttachDiscoveryReceipt
        | OperationName::RebuildIndex
        | OperationName::AssignResource
        | OperationName::AssignDocumentScope
        | OperationName::ConfigureWatch
        | OperationName::RemoveAssignment
        | OperationName::RefreshResource => {
            let _ = request_query(
                transport,
                OperationName::SearchKnowledge,
                project_id,
                Map::new(),
            );
            let _ = request_query(
                transport,
                OperationName::ListAssignments,
                project_id,
                Map::new(),
            );
        }
        OperationName::CreateReportSnapshot
        | OperationName::ExportReport
        | OperationName::ExportBundle => {
            let _ = request_query(
                transport,
                OperationName::ListReports,
                project_id,
                Map::new(),
            );
        }
        OperationName::AcquireTerminal
        | OperationName::SendTerminalInput
        | OperationName::ResizeTerminal
        | OperationName::ReleaseTerminal
        | OperationName::StopProcess
        | OperationName::ReconcileProcess => {
            let _ = request_query(
                transport,
                OperationName::ListProcesses,
                project_id,
                Map::new(),
            );
            let _ = request_query(
                transport,
                OperationName::DiscoverTerminals,
                project_id,
                Map::new(),
            );
        }
        OperationName::SetProviderProfile
        | OperationName::TestProviderProfile
        | OperationName::ConnectAccount
        | OperationName::CancelAccountConnection
        | OperationName::DisconnectAccount
        | OperationName::TestConnectorAccount
        | OperationName::SetPolicy
        | OperationName::ConfigureGuard
        | OperationName::SetSettings
        | OperationName::SetSecretReference
        | OperationName::RevokeSecretReference
        | OperationName::BeginSecretImport => {
            let selected_project = state.spaces.overview.selected_project;
            crate::spaces::settings::emit_settings_refresh_for_op(
                Some(&mut state.spaces.settings),
                selected_project,
                transport,
                op,
                project_id,
                aggregate_id,
                new_revision,
            );
        }
        OperationName::ValidateBackup if !aggregate_id.is_nil() => {
            let mut q = Map::new();
            q.insert(
                String::from("backup_id"),
                Value::String(aggregate_id.to_string()),
            );
            let _ = request_query(transport, OperationName::GetBackupManifest, None, q);
            let _ = request_query(transport, OperationName::InspectRecovery, None, Map::new());
        }
        _ => {
            let _ = request_query(transport, OperationName::GetDaemonStatus, None, Map::new());
            let _ = request_query(transport, OperationName::InspectRecovery, None, Map::new());
        }
    }
}
