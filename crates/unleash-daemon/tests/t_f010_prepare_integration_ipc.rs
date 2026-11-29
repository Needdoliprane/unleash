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

use std::{
    fs::OpenOptions,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};

use serde_json::json;
use unleash_client::{ClientError, UnleashClient};
use unleash_domain::{ActionState, RequestId};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, CommandReceiptInspection, EventCausation, EventEnvelope,
    IpcError, LineageStatus, ProtocolVersion, QueryEnvelope, ReasonCode, ReceiptState,
    WorktreeItem, canonical_sha256,
};
use unleash_store::{
    CutpointObserver, IntegrationCandidateId, IntegrationTargetPrecondition, StoreCutpoint,
    StoreError,
};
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
    assert_eq!(
        event.causation,
        EventCausation::from_command_receipt(receipt.receipt_id)
    );
    assert_eq!(event.aggregate_revision, receipt.new_revision);
    let worktree_id = Path::new(&worktree.path)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("identité du worktree préparé absente")?;
    assert_eq!(event.payload.get("worktree_id"), Some(&json!(worktree_id)));
    assert_eq!(
        event.payload.get("candidate_id"),
        Some(&json!(candidate.to_string()))
    );
    assert_eq!(event.payload.get("strategy"), Some(&json!("ff_only")));
    assert_eq!(
        event.payload.get("parents"),
        Some(&json!([fixture.old_oid]))
    );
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
    assert_ne!(checkout.resolved_head, fixture.source_oid);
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

    let inspection =
        inspect_receipt(&mut client, &command, RequestId::from_u128(0xf010_0420)).await?;
    assert_eq!(inspection.receipt, receipt);
    assert_eq!(
        inspection.authority_generation,
        command.authority_generation
    );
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
    let retained =
        inspect_receipt(&mut client, &command, RequestId::from_u128(0xf010_0421)).await?;
    assert_eq!(retained, inspection);
    command.request_id = RequestId::from_u128(0xf010_0422);
    assert_eq!(client.send_command(&command).await?, receipt);
    assert_eq!(
        fixture.managed_worktree(&mut client).await?.path,
        worktree.path
    );
    drop(client);
    daemon
        .shutdown_graceful("F010 candidate replay checked")
        .await?;
    drop(daemon);

    assert_eq!(
        fixture.read_prepared_result(candidate_id, &receipt).await?,
        (candidate, prepared)
    );
    assert_eq!(fixture.target_oid().await?, fixture.old_oid);
    assert_eq!(fixture.checkout_bytes().await?, checkout);
    Ok(())
}

struct BlockGitPrecondition(PathBuf);

impl CutpointObserver for BlockGitPrecondition {
    fn hit(&self, point: StoreCutpoint) -> Result<(), StoreError> {
        if point == StoreCutpoint::C4AfterBrokerDispatchCommit {
            // This fixture has no linked worktree yet. An unexpected file at its registry
            // path makes the executor refuse before creating a worktree.
            drop(
                OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&self.0)?,
            );
        }
        Ok(())
    }
}

#[derive(Default)]
struct InterruptFinalization(AtomicU8);

impl CutpointObserver for InterruptFinalization {
    fn hit(&self, point: StoreCutpoint) -> Result<(), StoreError> {
        if point == StoreCutpoint::C4AfterBrokerDispatchCommit {
            // The first following C1 commits the broker observation. The next C1
            // belongs to the command transaction that attempts to complete the candidate.
            self.0.store(2, Ordering::SeqCst);
        }
        if point == StoreCutpoint::C1BeforeCommandCommit
            && self
                .0
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(1)
                })
                == Ok(1)
        {
            return Err(StoreError::CutpointInjected {
                cutpoint: "C1".to_owned(),
                message: "interruption de la seule finalisation du candidat Git".to_owned(),
            });
        }
        Ok(())
    }
}

async fn prepare_error(
    client: &mut UnleashClient,
    command: &CommandEnvelope,
) -> TestResult<IpcError> {
    match client.send_command(command).await {
        Err(ClientError::Remote(error)) => {
            assert_eq!(error.command_id, Some(command.command_id));
            Ok(error)
        }
        other => Err(format!("erreur IPC PrepareIntegration attendue : {other:?}").into()),
    }
}

fn assert_same_failure(original: &IpcError, replay: &IpcError) {
    assert_eq!(
        replay.reason_code, original.reason_code,
        "le rejeu doit préserver la classification du résultat journalisé"
    );
    assert_eq!(replay.code, original.code);
    assert_eq!(replay.retry_class, original.retry_class);
    assert_eq!(replay.command_id, original.command_id);
}

#[tokio::test]
async fn t_f010_004_replays_a_confirmed_preparation_refusal_after_reopen() -> TestResult {
    let fixture = IntegrationFixture::new().await?;
    let checkout = fixture.checkout_bytes().await?;
    let blocker = fixture.git_worktrees_path();
    let fault = Arc::new(BlockGitPrecondition(blocker.clone()));
    let (daemon, mut client) = fixture.start_with_cutpoints(Some(fault)).await?;
    let (mut command, _) = fixture.prepare_command(&mut client).await?;
    let epoch = client.hello().daemon_epoch;

    let refused = prepare_error(&mut client, &command).await?;
    assert_eq!(refused.reason_code, Some(ReasonCode::PolicyRefused));
    assert_eq!(refused.code, ReasonCode::PolicyRefused.error_code());
    tokio::fs::remove_file(blocker).await?;
    fixture.assert_original_worktree_only(&mut client).await?;
    drop(client);
    daemon
        .shutdown_graceful("F010 certain refusal recorded")
        .await?;
    drop(daemon);

    let proof = fixture.unfinished_observation(&command).await?;
    assert_eq!(proof.state, ActionState::ObservedFailure);
    assert_eq!(
        proof.reason.as_deref(),
        Some(ReasonCode::PolicyRefused.as_str())
    );

    let (daemon, mut client) = fixture.start().await?;
    assert!(client.hello().daemon_epoch > epoch);
    command.request_id = RequestId::from_u128(0xf010_0430);
    let replay = prepare_error(&mut client, &command).await?;
    fixture.assert_original_worktree_only(&mut client).await?;
    drop(client);
    daemon
        .shutdown_graceful("F010 certain refusal replayed")
        .await?;
    drop(daemon);

    assert_eq!(fixture.unfinished_observation(&command).await?, proof);
    assert_eq!(fixture.target_oid().await?, fixture.old_oid);
    assert_eq!(fixture.checkout_bytes().await?, checkout);
    assert_same_failure(&refused, &replay);
    Ok(())
}

#[tokio::test]
async fn t_f010_004_keeps_an_interrupted_preparation_unknown_after_reopen() -> TestResult {
    let fixture = IntegrationFixture::new().await?;
    let checkout = fixture.checkout_bytes().await?;
    let (daemon, mut client) = fixture
        .start_with_cutpoints(Some(Arc::new(InterruptFinalization::default())))
        .await?;
    let (mut command, _) = fixture.prepare_command(&mut client).await?;
    let epoch = client.hello().daemon_epoch;

    let interrupted = prepare_error(&mut client, &command).await?;
    assert_eq!(interrupted.reason_code, Some(ReasonCode::GitOutcomeUnknown));
    assert_eq!(interrupted.code, ReasonCode::GitOutcomeUnknown.error_code());
    let worktree = fixture.managed_worktree(&mut client).await?;
    drop(client);
    daemon
        .shutdown_graceful("F010 finalization interrupted")
        .await?;
    drop(daemon);

    let proof = fixture.unfinished_observation(&command).await?;
    assert_eq!(proof.state, ActionState::ObservedSuccess);
    assert!(proof.reason.is_none());

    let (daemon, mut client) = fixture.start().await?;
    assert!(client.hello().daemon_epoch > epoch);
    command.request_id = RequestId::from_u128(0xf010_0431);
    let replay = prepare_error(&mut client, &command).await?;
    assert_eq!(
        fixture.managed_worktree(&mut client).await?.path,
        worktree.path
    );
    drop(client);
    daemon
        .shutdown_graceful("F010 interrupted preparation replayed")
        .await?;
    drop(daemon);

    assert_eq!(fixture.unfinished_observation(&command).await?, proof);
    assert_eq!(fixture.target_oid().await?, fixture.old_oid);
    assert_eq!(fixture.checkout_bytes().await?, checkout);
    assert_same_failure(&interrupted, &replay);
    Ok(())
}
