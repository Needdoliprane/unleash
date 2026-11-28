//! T-F005-001: deliver an exact entry skill through the private worker channel.
#![expect(clippy::unwrap_used, reason = "In-memory worker transcript assertions")]

use serde_json::{Map, Value, json};
use unleash_agent_worker::{WorkerBinding, WorkerChannelError, WorkerTask, run_inherited_channel};
use unleash_domain::{
    AgentId, AttemptId, AuthorityGeneration, DaemonEpoch, Fence, InvocationId, LeaseId,
    ReservationId, Revision, RunId, SessionId, Sha256Digest, StepId, TaskId,
};
use unleash_protocol::{canonical_sha256, read_frame, write_frame};
use uuid::Uuid;

const WIRE_VERSION: &str = "unleash.agent-worker.v3";
const MANIFEST_JSON: &str = r#"{"schema_version":1,"entries":[]}"#;
const PROJECT_ID: &str = "00000000-0000-0000-0000-00000000000c";
const SKILL_JSON: &str = r#" {
  "schema_version": "unleash.skill.v1",
  "skill_id": "skill.fixture",
  "version": 1,
  "name": "Été",
  "description": "Fixture en mémoire.",
  "scope": {"kind": "project", "owner_id": "00000000-0000-0000-0000-00000000000c"},
  "instructions": "Décrire le texte fourni.",
  "input_schema": {"type": "object"},
  "output_schema": {"type": "object"},
  "requested_capabilities": [],
  "tools": [],
  "contract": {
    "contract_id": "contract.fixture",
    "version": 1,
    "rules": [
      {
        "id": "output-shape",
        "validator": "json_schema",
        "phase": "completion",
        "severity": "required",
        "on_unknown": "block",
        "parameters": {"target": "output"}
      }
    ]
  },
  "resources": [],
  "acl": {"read_scopes": ["project"], "requested_grants": []},
  "provenance": {
    "author": "fixture",
    "source_uri": null,
    "license": "Apache-2.0",
    "discovery_receipt_id": "fixture-discovery",
    "derived_from": []
  },
  "evaluation_policy": {"required_checks": ["schema"], "judge_policy": "none"}
}
"#;

#[test]
fn t_f005_001_worker_acknowledges_pinned_skill_bytes() {
    let binding = binding();
    let task = task();
    let pin = skill_pin();
    let permit = permit(&binding, &task, &pin, SKILL_JSON);

    let (result, replies) = transcript(&binding, &permit);

    assert!(result.is_ok(), "V3 skill permit refused: {result:?}");
    assert_eq!(
        replies,
        [
            ready(&binding),
            json!({
                "wire_version": WIRE_VERSION,
                "kind": "activated",
                "pid": std::process::id(),
                "binding": binding,
                "workflow_task_digest": canonical_sha256(&task).unwrap(),
                "entry_skill_pin_digest": canonical_sha256(&pin).unwrap(),
            }),
        ],
    );
}

#[test]
fn t_f005_001_worker_refuses_inconsistent_pinned_skill_bytes() {
    let binding = binding();
    let task = task();
    let pin = skill_pin();
    // A different spelling of the same JSON object must fail the raw-byte check.
    let modified = SKILL_JSON.replacen(" {", "\t{", 1);
    assert_eq!(modified.len(), SKILL_JSON.len());
    assert_ne!(
        Sha256Digest::from_bytes(modified.as_bytes()),
        Sha256Digest::from_bytes(SKILL_JSON.as_bytes()),
    );
    let mut wrong_length = pin.clone();
    *wrong_length.get_mut("byte_length").unwrap() = json!(SKILL_JSON.chars().count());

    for (case, permit) in [
        ("modified bytes", permit(&binding, &task, &pin, &modified)),
        (
            "wrong byte length",
            permit(&binding, &task, &wrong_length, SKILL_JSON),
        ),
    ] {
        let (result, replies) = transcript(&binding, &permit);
        assert_eq!(replies, [ready(&binding)], "{case}");
        assert!(result.is_err(), "{case} must be refused");
    }
}

#[test]
fn t_f005_001_worker_refuses_pinned_skill_for_another_attempt() {
    let binding = binding();
    let mut other = binding.clone();
    other.attempt_id = AttemptId::from_u128(13);
    let permit = permit(&other, &task(), &skill_pin(), SKILL_JSON);

    let (result, replies) = transcript(&binding, &permit);

    assert_eq!(replies, [ready(&binding)]);
    assert!(matches!(result, Err(WorkerChannelError::Permit)));
}

#[test]
fn t_f005_001_worker_requires_objects_in_v3_skill_permit() {
    let binding = binding();
    let pin = skill_pin();
    let nominal = permit(&binding, &task(), &pin, SKILL_JSON);
    let positional_permit = positional_fields(
        &nominal,
        &["wire_version", "binding", "workflow_task", "entry_skill"],
    );
    let mut positional_skill = nominal.clone();
    *positional_skill.get_mut("entry_skill").unwrap() = positional_fields(
        nominal.get("entry_skill").unwrap(),
        &["pin", "bundle_json"],
    );
    let mut positional_pin = nominal;
    *positional_pin.pointer_mut("/entry_skill/pin").unwrap() = positional_fields(
        &pin,
        &[
            "entry_kind",
            "entry_id",
            "scope",
            "version",
            "registry_version_id",
            "content_hash",
            "byte_length",
        ],
    );

    let expected_replies = [ready(&binding)];
    let failures: Vec<_> = [
        ("permit", positional_permit),
        ("entry_skill", positional_skill),
        ("entry_skill.pin", positional_pin),
    ]
    .into_iter()
    .filter_map(|(level, request)| {
        let (result, replies) = transcript(&binding, &request);
        if matches!(&result, Err(WorkerChannelError::Message)) && replies == expected_replies {
            None
        } else {
            Some((level, result, replies))
        }
    })
    .collect();
    assert!(
        failures.is_empty(),
        "each V3 object must reject positional values after Ready: {failures:?}"
    );
}

fn positional_fields(object: &Value, fields: &[&str]) -> Value {
    Value::Array(
        fields
            .iter()
            .map(|field| object.get(*field).unwrap().clone())
            .collect(),
    )
}

fn binding() -> WorkerBinding {
    WorkerBinding {
        invocation_id: InvocationId::from_u128(1),
        attempt_id: AttemptId::from_u128(2),
        agent_id: AgentId::from_u128(3),
        session_id: SessionId::from_u128(4),
        reservation_id: ReservationId::from_u128(5),
        lease_id: LeaseId::from_u128(6),
        authority_generation: AuthorityGeneration::from_u128(7),
        daemon_epoch: DaemonEpoch::INITIAL,
        fence: Fence::new(4),
        context_manifest_id: Uuid::from_u128(8),
        context_manifest_digest: Sha256Digest::from_bytes(MANIFEST_JSON.as_bytes()),
        scope_id: PROJECT_ID.to_owned(),
        scope_revision: Revision::new(1),
    }
}

fn task() -> WorkerTask {
    WorkerTask::new(
        RunId::from_u128(9),
        StepId::from_u128(10),
        TaskId::from_u128(11),
        "workflow.fixture:v1",
        Sha256Digest::from_bytes(b"fixture workflow definition"),
        "contract.fixture:v1",
        Map::from_iter([("text".to_owned(), json!("été"))]),
    )
}

fn skill_pin() -> Value {
    json!({
        "entry_kind": "skill",
        "entry_id": "skill.fixture",
        "scope": {"kind": "project", "owner_id": PROJECT_ID},
        "version": 1,
        "registry_version_id": "skill-v1",
        "content_hash": Sha256Digest::from_bytes(SKILL_JSON.as_bytes()),
        "byte_length": SKILL_JSON.len(),
    })
}

fn permit(binding: &WorkerBinding, task: &WorkerTask, pin: &Value, bundle_json: &str) -> Value {
    json!({
        "wire_version": WIRE_VERSION,
        "binding": binding,
        "workflow_task": task,
        "entry_skill": {"pin": pin, "bundle_json": bundle_json},
    })
}

fn ready(binding: &WorkerBinding) -> Value {
    json!({
        "wire_version": WIRE_VERSION,
        "kind": "ready",
        "pid": std::process::id(),
        "binding": binding,
    })
}

fn transcript(
    binding: &WorkerBinding,
    permit: &Value,
) -> (Result<(), WorkerChannelError>, Vec<Value>) {
    let bootstrap = json!({
        "wire_version": WIRE_VERSION,
        "binding": binding,
        "manifest_json": MANIFEST_JSON,
    });
    let mut input = Vec::new();
    for message in [&bootstrap, permit] {
        write_frame(&mut input, &serde_json::to_vec(message).unwrap()).unwrap();
    }
    let mut output = Vec::new();
    let result = run_inherited_channel(input.as_slice(), &mut output);
    let mut reader = output.as_slice();
    let mut replies = Vec::new();
    while let Some(frame) = read_frame(&mut reader).unwrap() {
        replies.push(serde_json::from_slice(&frame).unwrap());
    }
    (result, replies)
}
