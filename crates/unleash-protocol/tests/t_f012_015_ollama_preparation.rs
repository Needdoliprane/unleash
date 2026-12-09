// SPDX-License-Identifier: Apache-2.0
//! REQ-MODEL-015 — A definitive preparation refusal must belong to the exact admitted request.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use serde_json::json;
use unleash_domain::{ActionId, AuthorizationEvaluationId, Sha256Digest, TimestampMs};
use unleash_protocol::{
    canonical_sha256, canonicalize_to_vec,
    provider_probe::{
        OllamaChatPlacement, OllamaChatPreparationAuthorization, OllamaChatPreparationError,
        OllamaChatPreparationInputs, OllamaChatPreparationRefusalReason, OllamaChatRequestBinding,
        admitted_ollama_chat_digest, check_admitted_ollama_chat_preparation, ollama_chat_body,
        owned_loopback_request_digest,
    },
};

fn body_with_numeric_prompt(prompt: u32) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut document = ollama_chat_body("inert-fixture", "OK", 1, &BTreeMap::new());
    *document
        .pointer_mut("/messages/0/content")
        .ok_or("missing fixture prompt")? = json!(prompt);
    canonicalize_to_vec(&document).map_err(Into::into)
}

#[test]
fn t_f012_015_refusal_requires_exact_admission() -> Result<(), Box<dyn std::error::Error>> {
    let admitted_body = body_with_numeric_prompt(7)?;
    let changed_body = body_with_numeric_prompt(8)?;
    let body_digest = Sha256Digest::from_bytes(&admitted_body);

    let placement = OllamaChatPlacement {
        endpoint: "http://127.0.0.1:11434/api/chat".into(),
        boot_identity: "fixture-boot".into(),
        process_id: 20,
        process_start_identity: "fixture-child".into(),
        evidence_digest: Sha256Digest::from_bytes(b"fixture placement"),
        admission_digest: Sha256Digest::from_bytes(b"fixture admission"),
        valid_until_ms: TimestampMs::new(20_000),
    };
    let endpoint: SocketAddr = "127.0.0.1:11434".parse()?;
    let peer_identity = json!({
        "pid": placement.process_id,
        "pgid": 10,
        "owner_uid": 501,
        "boot_identity": placement.boot_identity,
        "start_identity": placement.process_start_identity,
        "backend": "macos_proc_pidinfo",
    });
    let request = OllamaChatRequestBinding {
        endpoint: &placement.endpoint,
        profile_id: "00000000-0000-4000-8000-000000000019",
        profile_version: 1,
        profile_digest: Sha256Digest::from_bytes(b"fixture profile"),
        connect_ms: 1_000,
        total_ms: 2_000,
        body_digest,
    };
    let owned = owned_loopback_request_digest(request.digest()?, endpoint, &peer_identity)?;
    let request_digest = admitted_ollama_chat_digest(owned, &placement)?;
    let action_id = ActionId::from_u128(20);
    let evaluation_id = AuthorizationEvaluationId::from_u128(21);
    let decision_digest = canonical_sha256(&json!({
        "action_id": action_id,
        "evaluation_id": evaluation_id,
        "decision_ref": "fixture-authorization",
        "payload_digest": body_digest,
    }))?;
    let authorization = OllamaChatPreparationAuthorization {
        action_id,
        evaluation_id,
        decision_digest,
    };
    let mut inputs = OllamaChatPreparationInputs {
        request: &request,
        placement: &placement,
        peer_endpoint: endpoint,
        peer_identity: &peer_identity,
        body: &admitted_body,
    };

    let Err(OllamaChatPreparationError::Definitive(proof)) = check_admitted_ollama_chat_preparation(
        &authorization,
        &authorization,
        request_digest,
        &inputs,
    ) else {
        return Err("the exact admitted invalid prompt must produce a definitive proof".into());
    };
    assert_eq!(proof.action_id(), action_id);
    assert_eq!(proof.evaluation_id(), evaluation_id);
    assert_eq!(proof.decision_digest(), decision_digest);
    assert_eq!(proof.request_digest(), request_digest);
    assert_eq!(
        proof.reason(),
        OllamaChatPreparationRefusalReason::InvalidUserPrompt
    );

    inputs.body = &changed_body;
    assert!(matches!(
        check_admitted_ollama_chat_preparation(
            &authorization,
            &authorization,
            request_digest,
            &inputs
        ),
        Err(OllamaChatPreparationError::BindingMismatch)
    ));

    inputs.body = &admitted_body;
    let different_evaluation = OllamaChatPreparationAuthorization {
        action_id,
        evaluation_id: AuthorizationEvaluationId::from_u128(22),
        decision_digest,
    };
    assert!(matches!(
        check_admitted_ollama_chat_preparation(
            &authorization,
            &different_evaluation,
            request_digest,
            &inputs
        ),
        Err(OllamaChatPreparationError::BindingMismatch)
    ));
    Ok(())
}
