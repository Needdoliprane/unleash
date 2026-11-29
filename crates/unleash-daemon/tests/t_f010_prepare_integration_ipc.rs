// SPDX-License-Identifier: Apache-2.0
//! T-F010-004 / REQ-GIT-004 — préparation fast-forward sur le socket local.

#[path = "support/prepare_integration_fixture.rs"]
mod fixture;
#[allow(
    dead_code,
    reason = "Les suites qui partagent cette fixture en utilisent des parties différentes"
)]
#[expect(
    clippy::unwrap_used,
    reason = "Les helpers Store partagés vérifient leurs données de fixture"
)]
#[path = "../../unleash-store/tests/support/workflow_run.rs"]
mod workflow_run;

use std::path::Path;

use serde_json::json;
use unleash_client::UnleashClient;
use unleash_domain::RequestId;
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, CommandReceiptInspection, EventCausation, EventEnvelope,
    LineageStatus, ProtocolVersion, QueryEnvelope, ReceiptState, WorktreeItem, canonical_sha256,
};
use unleash_store::{IntegrationCandidateId, IntegrationTargetPrecondition};
use uuid::Uuid;

use fixture::{IntegrationFixture, REPO_ID, TARGET_REF, TestResult};

async fn inspect_receipt(
    client: &mut UnleashClient,
    command: &CommandEnvelope,
    request_id: RequestId,
) -> TestResult<CommandReceiptInspection> {
    let response = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id,
            project_id: command.project_id,
            query_type: "GetCommandReceipt".to_owned(),
            payload: serde_json::from_value(json!({"command_id": command.command_id}))?,
        })
        .await?;
    assert_eq!(response.request_id, request_id);
    Ok(serde_json::from_value(response.result)?)
}

fn candidate_id(receipt: &CommandReceipt) -> TestResult<IntegrationCandidateId> {
    let id = receipt
        .result_ref
        .as_deref()
        .and_then(|reference| reference.strip_prefix("integration-candidate:"))
        .ok_or("PrepareIntegration doit référencer son candidat durable")?;
    Ok(IntegrationCandidateId::from_uuid(Uuid::parse_str(id)?))
}

fn check_prepared_event(
    event: &EventEnvelope,
    receipt: &CommandReceipt,
    candidate: IntegrationCandidateId,
    worktree: &WorktreeItem,
    fixture: &IntegrationFixture,
) -> TestResult {
    assert_eq!(event.command_id, Some(receipt.command_id));
    assert_eq!(event.causation, EventCausation::from_command_receipt(receipt.receipt_id));
    assert_eq!(event.aggregate_revision, receipt.new_revision);
    let worktree_id = Path::new(&worktree.path)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("identité du worktree préparé absente")?;
    assert_eq!(event.payload.get("worktree_id"), Some(&json!(worktree_id)));
    assert_eq!(event.payload.get("candidate_id"), Some(&json!(candidate.to_string())));
    assert_eq!(event.payload.get("strategy"), Some(&json!("ff_only")));
    assert_eq!(event.payload.get("parents"), Some(&json!([fixture.old_oid])));
    assert_eq!(
        event.payload.get("validation_digest"),
        Some(&json!(canonical_sha256(&json!([]))?))
    );
    Ok(())
}

#[tokio::test]
async fn t_f010_004_prepares_and_reopens_a_fast_forward_candidate() -> TestResult {
    let fixture = IntegrationFixture::new().await?;
    let checkout = fixture.checkout_bytes().await?;
    let (daemon, mut client) = fixture.start().await?;
    let (mut command, project_revision) = fixture.prepare_command(&mut client).await?;
    let epoch = client.hello().daemon_epoch;

    let receipt = client
        .send_command(&command)
        .await
        .map_err(|error| format!("PrepareIntegration sur le socket local : {error:?}"))?;
    assert_eq!(receipt.command_id, command.command_id);
    assert_eq!(receipt.aggregate_id, command.aggregate_id);
    assert_eq!(receipt.state, ReceiptState::Completed);
    let candidate_id = candidate_id(&receipt)?;
    let worktree = fixture.managed_worktree(&mut client).await?;
    assert_eq!(fixture.target_oid().await?, fixture.old_oid);
    assert_eq!(fixture.checkout_bytes().await?, checkout);

    let inspection = inspect_receipt(&mut client, &command, RequestId::from_u128(0xf010_0420))
        .await?;
    assert_eq!(inspection.receipt, receipt);
    assert_eq!(inspection.authority_generation, command.authority_generation);
    assert_eq!(inspection.lineage_status, LineageStatus::Current);
    drop(client);
    daemon.shutdown_graceful("F010 candidate prepared").await?;
    drop(daemon);

    let (candidate, prepared) = fixture.read_prepared_result(candidate_id, &receipt).await?;
    check_prepared_event(&prepared, &receipt, candidate_id, &worktree, &fixture)?;
    assert_eq!(candidate.candidate_id, candidate_id);
    assert_eq!(Some(candidate.project_id), command.project_id);
    assert_eq!(candidate.project_revision, project_revision);
    assert_eq!(candidate.repo_id, REPO_ID);
    assert_eq!(candidate.repository_root_path, fixture.repository_path()?);
    assert_eq!(candidate.target.ref_name, TARGET_REF);
    assert_eq!(
        candidate.target.precondition,
        IntegrationTargetPrecondition::ObservedOid(fixture.old_oid.clone())
    );
    assert_eq!(candidate.source_oid, fixture.source_oid);
    assert_eq!(candidate.new_oid, fixture.source_oid);

    let (daemon, mut client) = fixture.start().await?;
    assert!(client.hello().daemon_epoch > epoch);
    let retained = inspect_receipt(&mut client, &command, RequestId::from_u128(0xf010_0421))
        .await?;
    assert_eq!(retained, inspection);
    command.request_id = RequestId::from_u128(0xf010_0422);
    assert_eq!(client.send_command(&command).await?, receipt);
    assert_eq!(fixture.managed_worktree(&mut client).await?.path, worktree.path);
    drop(client);
    daemon.shutdown_graceful("F010 candidate replay checked").await?;
    drop(daemon);

    assert_eq!(fixture.read_prepared_result(candidate_id, &receipt).await?, (candidate, prepared));
    assert_eq!(fixture.target_oid().await?, fixture.old_oid);
    assert_eq!(fixture.checkout_bytes().await?, checkout);
    Ok(())
}
