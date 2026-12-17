// SPDX-License-Identifier: Apache-2.0
//! T-F006-010 / T-F002-004 : distinguer la réponse de création de la lecture courante.

use unleash_domain::{ActorId, CommandId, DraftId, ProjectId, RequestId, Revision};
use unleash_store::workflow_simulations::{
    DraftWorkflowFromIntentRequest, NormalizeWorkflowDraftRequest,
};
use unleash_store::{StoreConfig, UnleashStore, WriteCriticality};

#[test]
fn creation_replay_keeps_revision_one() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = UnleashStore::open(StoreConfig::new(dir.path().join("store")))?;
    let project = ProjectId::from_u128(71);
    let id = DraftId::from_u128(72);
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO projects(project_id,name,created_at_ms) VALUES(?1,'demo',?2)",
            rusqlite::params![project.to_string(), now.as_i64()],
        )?;
        Ok(())
    })?;
    let mut create = DraftWorkflowFromIntentRequest {
        command_id: CommandId::from_u128(73),
        request_id: RequestId::from_u128(74),
        actor_id: ActorId::new("user:fixture")?,
        authority_generation: store.active_authority_generation()?,
        draft_id: id.to_string(),
        project_id: project,
        intent_text: "Préparer la revue".into(),
        initial_text_utf8: r#"{ "name": "Revue", "version": 1 }"#.into(),
        assumptions: vec!["Chaque lundi".into()],
        open_questions: vec!["Heure ?".into()],
    };
    let first = store.draft_workflow_from_intent(create.clone())?;
    let next = store.normalize_workflow_draft(NormalizeWorkflowDraftRequest {
        command_id: CommandId::from_u128(75),
        request_id: RequestId::from_u128(76),
        actor_id: create.actor_id.clone(),
        authority_generation: create.authority_generation,
        draft_id: create.draft_id.clone(),
        expected_revision: first.draft.revision,
    })?;
    create.request_id = RequestId::from_u128(77);
    let replay = store.draft_workflow_from_intent(create)?;
    let current = store.get_workflow_draft_snapshot(id, project, None)?.value;
    store.shutdown()?;
    dir.close()?;

    assert!(replay.replayed);
    assert_eq!(current.revision, Revision::new(2));
    assert_eq!(current.text, next.normalized_text);
    assert_ne!(current.text, first.draft.text_utf8);
    assert_eq!(replay.receipt, first.receipt);
    assert_eq!(replay.draft.revision, replay.receipt.new_revision);
    assert_eq!(replay.draft, first.draft);
    assert_eq!(replay.assumptions, first.assumptions);
    assert_eq!(replay.open_questions, first.open_questions);
    Ok(())
}
