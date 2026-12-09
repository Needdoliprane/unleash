// SPDX-License-Identifier: Apache-2.0
//! Deterministic exports of the existing Chat, preference and governance wire DTOs.
use serde_json::{Value, json};
use std::collections::BTreeMap;
use unleash_domain::{DataLocality, ModelPolicy};
use unleash_protocol::agent_governance::{AgentGovernanceProjection, AgentGovernanceStatus};
use unleash_protocol::dto::{ChatDefaultProfile, ChatDefaultProfileChange, ScopeKind};
use unleash_protocol::{
    ConversationAssistantRequest, ConversationAssistantTurn, ConversationTurnState,
    generate_all_ts_files,
};
type TestResult = Result<(), Box<dyn std::error::Error>>;

fn declaration<'a>(
    files: &'a BTreeMap<String, String>,
    name: &str,
) -> Result<&'a str, Box<dyn std::error::Error>> {
    files
        .get(&format!("{name}.ts"))
        .map(String::as_str)
        .ok_or_else(|| format!("missing generated wire DTO {name}").into())
}
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "Assert the complete exported bounded DTO catalog in one deterministic generation"
)]
fn chat_ts_catalog_is_deterministic_and_keeps_closed_wire_shapes() -> TestResult {
    let files = generate_all_ts_files();
    assert_eq!(files, generate_all_ts_files());
    for name in [
        "ConversationAssistantRequest",
        "ConversationTurnState",
        "ConversationAssistantTurn",
        "ChatDefaultProfileChange",
        "ChatDefaultProfile",
        "ScopeKind",
        "AgentGovernanceStatus",
        "AgentGovernanceProjection",
    ] {
        let exported = declaration(&files, name)?;
        assert!(exported.contains(&format!("export type {name} =")));
        assert!(!exported.contains("bigint"));
        assert!(!exported.contains(": any"));
        assert!(!exported.contains(": unknown"));
        assert!(
            files
                .get("index.ts")
                .ok_or("index absent")?
                .contains(&format!("export * from \"./{name}\";"))
        );
    }
    let request = declaration(&files, "ConversationAssistantRequest")?;
    for field in [
        "profile_id: string,",
        "profile_version: number,",
        "model_policy: \"forbidden\" | \"allowed_bounded\",",
        "max_output_tokens?: number | null,",
        "timeout_ms?: number | null,",
    ] {
        assert!(request.contains(field), "{field}: {request}");
    }
    let turn = declaration(&files, "ConversationAssistantTurn")?;
    for field in [
        "turn_id: string,",
        "message_id: string,",
        "invocation_id: string,",
        "response_message_id?: string | null,",
        "attempt_id?: string | null,",
        "state: ConversationTurnState,",
        "profile_id: string,",
        "profile_version: number,",
        "model_id: string,",
        "data_locality: \"local_only\" | \"approved_remote\",",
        "observed_locality?: \"local_only\" | \"approved_remote\" | null,",
        "started_at_ms?: number | null,",
        "finished_at_ms?: number | null,",
        "latency_ms?: number | null,",
        "input_tokens?: number | null,",
        "output_tokens?: number | null,",
    ] {
        assert!(turn.contains(field), "{field}: {turn}");
    }
    assert!(
        turn.contains("import type { ConversationTurnState } from \"./ConversationTurnState\";")
    );
    assert!(declaration(&files,"ConversationTurnState")?.contains("= \"queued\" | \"running\" | \"succeeded\" | \"failed\" | \"cancelled\" | \"outcome_unknown\";"));
    assert!(declaration(&files, "ChatDefaultProfileChange")?.contains("\"operation\": \"set\""));
    assert!(declaration(&files, "ChatDefaultProfileChange")?.contains("\"operation\": \"clear\""));
    for field in ["profile_id: string,", "profile_version: number,"] {
        assert!(declaration(&files, "ChatDefaultProfileChange")?.contains(field));
    }
    for field in [
        "profile_id: string,",
        "profile_version: number,",
        "configuration_digest: string,",
    ] {
        assert!(declaration(&files, "ChatDefaultProfile")?.contains(field));
    }
    let governance = declaration(&files, "AgentGovernanceProjection")?;
    for field in [
        "scope_kind: ScopeKind,",
        "scope_id: string,",
        "status: AgentGovernanceStatus,",
        "revision: number,",
        "reason: string | null,",
        "guard_propagation_state: string | null,",
    ] {
        assert!(governance.contains(field), "{field}: {governance}");
    }
    assert!(
        declaration(&files, "AgentGovernanceStatus")?
            .contains("= \"active\" | \"suspended\" | \"revoked\";")
    );
    assert!(
        declaration(&files, "ScopeKind")?
            .contains("= \"global\" | \"user\" | \"project\" | \"repository\" | \"workspace\";")
    );
    assert!(declaration(&files, "ProtocolVersion")?.contains("\"unleash.ipc.v2\""));
    Ok(())
}
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "Compare native serialization and strict deserialization of related optional wire fields"
)]
fn chat_optional_fields_and_identity_shapes_match_actual_rust_wire() -> TestResult {
    let request: ConversationAssistantRequest = serde_json::from_value(
        json!({"profile_id":"existing-string-id","profile_version":7,"model_policy":"allowed_bounded"}),
    )?;
    let encoded = serde_json::to_value(&request)?;
    assert_eq!(
        encoded.get("profile_id").and_then(Value::as_str),
        Some("existing-string-id")
    );
    assert_eq!(
        encoded.get("profile_version").and_then(Value::as_u64),
        Some(7)
    );
    assert!(encoded.get("timeout_ms").is_none());
    assert!(encoded.get("max_output_tokens").is_none());
    let nullable: ConversationAssistantRequest = serde_json::from_value(
        json!({"profile_id":"existing-string-id","profile_version":7,"model_policy":"allowed_bounded","max_output_tokens":null,"timeout_ms":null}),
    )?;
    assert_eq!(request, nullable);
    let mut unknown = encoded.clone();
    unknown
        .as_object_mut()
        .ok_or("request must be an object")?
        .insert("extra".into(), json!(true));
    assert!(serde_json::from_value::<ConversationAssistantRequest>(unknown).is_err());
    let turn: ConversationAssistantTurn = serde_json::from_value(json!({
    "turn_id":"existing-turn-string","message_id":"existing-message-string","invocation_id":"existing-invocation-string","state":"queued","profile_id":"existing-profile-string","profile_version":7,"model_id":"configured-model","data_locality":"local_only"
    }))?;
    let encoded = serde_json::to_value(turn)?;
    for field in [
        "response_message_id",
        "attempt_id",
        "reason",
        "observed_locality",
        "started_at_ms",
        "finished_at_ms",
        "latency_ms",
        "input_tokens",
        "output_tokens",
    ] {
        assert!(encoded.get(field).is_none());
    }
    let mut unknown = encoded;
    unknown
        .as_object_mut()
        .ok_or("turn must be an object")?
        .insert("extra".into(), json!(true));
    assert!(serde_json::from_value::<ConversationAssistantTurn>(unknown).is_err());
    assert!(serde_json::from_value::<ChatDefaultProfile>(json!({"profile_id":"invalid-uuid","profile_version":7,"configuration_digest":"a".repeat(64)})).is_err());
    let profile: ChatDefaultProfile = serde_json::from_value(
        json!({"profile_id":"00000000-0000-0000-0000-000000000001","profile_version":7,"configuration_digest":"a".repeat(64)}),
    )?;
    let encoded = serde_json::to_value(profile)?;
    assert_eq!(
        encoded.get("profile_id").and_then(Value::as_str),
        Some("00000000-0000-0000-0000-000000000001")
    );
    assert_eq!(
        encoded.get("configuration_digest").and_then(Value::as_str),
        Some("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );

    let clear: ChatDefaultProfileChange = serde_json::from_value(json!({"operation":"clear"}))?;
    assert_eq!(serde_json::to_value(clear)?, json!({"operation":"clear"}));
    assert!(
        serde_json::from_value::<ChatDefaultProfileChange>(
            json!({"operation":"clear","profile_id":"00000000-0000-0000-0000-000000000001"})
        )
        .is_err()
    );
    let governance = AgentGovernanceProjection {
        scope_kind: ScopeKind::Global,
        scope_id: "global".into(),
        status: AgentGovernanceStatus::Active,
        revision: 0,
        reason: None,
        guard_propagation_state: None,
    };
    let encoded = serde_json::to_value(governance)?;
    assert_eq!(encoded.get("reason"), Some(&Value::Null));
    assert_eq!(encoded.get("guard_propagation_state"), Some(&Value::Null));
    Ok(())
}
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "Exhaustive enum matches bind the inline scalar exports to the existing native variants"
)]
fn inline_policy_and_locality_literals_follow_native_serde_variants() -> TestResult {
    fn policy_wire(policy: ModelPolicy) -> &'static str {
        match policy {
            ModelPolicy::Forbidden => "forbidden",
            ModelPolicy::AllowedBounded => "allowed_bounded",
        }
    }
    fn locality_wire(locality: DataLocality) -> &'static str {
        match locality {
            DataLocality::LocalOnly => "local_only",
            DataLocality::ApprovedRemote => "approved_remote",
        }
    }
    fn turn_wire(state: ConversationTurnState) -> &'static str {
        match state {
            ConversationTurnState::Queued => "queued",
            ConversationTurnState::Running => "running",
            ConversationTurnState::Succeeded => "succeeded",
            ConversationTurnState::Failed => "failed",
            ConversationTurnState::Cancelled => "cancelled",
            ConversationTurnState::OutcomeUnknown => "outcome_unknown",
        }
    }
    let files = generate_all_ts_files();
    for policy in [ModelPolicy::Forbidden, ModelPolicy::AllowedBounded] {
        let wire = policy_wire(policy);
        assert_eq!(serde_json::to_value(policy)?, json!(wire));
        assert!(
            declaration(&files, "ConversationAssistantRequest")?.contains(&format!("\"{wire}\""))
        );
    }
    for locality in [DataLocality::LocalOnly, DataLocality::ApprovedRemote] {
        let wire = locality_wire(locality);
        assert_eq!(serde_json::to_value(locality)?, json!(wire));
        assert!(declaration(&files, "ConversationAssistantTurn")?.contains(&format!("\"{wire}\"")));
    }
    for state in [
        ConversationTurnState::Queued,
        ConversationTurnState::Running,
        ConversationTurnState::Succeeded,
        ConversationTurnState::Failed,
        ConversationTurnState::Cancelled,
        ConversationTurnState::OutcomeUnknown,
    ] {
        let wire = turn_wire(state);
        assert_eq!(serde_json::to_value(state)?, json!(wire));
        assert!(declaration(&files, "ConversationTurnState")?.contains(&format!("\"{wire}\"")));
    }
    assert!(serde_json::from_value::<ConversationTurnState>(json!("inferred")).is_err());
    assert!(serde_json::from_value::<AgentGovernanceStatus>(json!("inferred")).is_err());
    assert!(serde_json::from_value::<ModelPolicy>(json!("inferred")).is_err());
    assert!(serde_json::from_value::<DataLocality>(json!("inferred")).is_err());
    Ok(())
}
