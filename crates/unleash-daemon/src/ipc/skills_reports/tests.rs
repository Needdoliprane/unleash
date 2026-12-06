// SPDX-License-Identifier: Apache-2.0

use crate::git_inspector;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use unleash_domain::ActorId;
use unleash_domain::CommandId;
use unleash_domain::ProjectId;
use unleash_domain::Revision;
use unleash_protocol::CommandEnvelope;
use unleash_protocol::ErrorCode;
use unleash_protocol::GitObjectFormat;
use unleash_protocol::GitObjectId;
use unleash_protocol::IpcError;
use unleash_protocol::ReasonCode;
use unleash_protocol::dto::PublishIntegrationPayload;
use unleash_store::StoreError;
use unleash_store::UnleashStore;
use unleash_store::WriteCriticality;

use super::bind_role::BindRoleDoc;
use super::integration_publish::{
    classify_finalize_tx_error, execute_ref_cas_with_hooks, execute_ref_cas_with_observer,
    finalize_integration_publish, prepare_and_record_integration_intent_tx,
    reobserve_post_cas_real, run_git_cas_command,
};
use super::primitives::compute_wire_digest;
use super::reports_exports::{
    redact_inline_kv_secrets, redact_secrets_in_text, redact_url_credentials,
};

#[test]
fn redacts_url_userinfo_with_or_without_colon() {
    assert_eq!(
        redact_url_credentials("https://secret_token@host/path"),
        "https://[REDACTED]@host/path"
    );
    assert_eq!(
        redact_url_credentials("https://user:pass@host.example:8443/repo?a=1"),
        "https://[REDACTED]@host.example:8443/repo?a=1"
    );
    assert_eq!(
        redact_url_credentials("https://host.example/no-creds"),
        "https://host.example/no-creds"
    );
}

#[test]
fn sec_p3_2_bind_role_doc_denies_unknown_fields() {
    let valid = serde_json::json!({
        "schema_version": "unleash.role.v1",
        "role_id": "role.impl",
        "version": 1,
        "name": "Impl",
        "scope": { "kind": "global" },
        "level": "N",
        "entry_skill": { "id": "skill.entry", "version": 1 },
        "skills": [],
        "contracts": [],
        "requested_capabilities": [],
        "context_policy": {
            "allowed_sources": ["mission"],
            "max_input_tokens": 1024,
            "include_private_reasoning": false
        }
    });
    assert!(serde_json::from_value::<BindRoleDoc>(valid.clone()).is_ok());

    let mut extra = valid;
    if let Some(obj) = extra.as_object_mut() {
        obj.insert(String::from("unexpected_field"), serde_json::json!(true));
    }
    assert!(serde_json::from_value::<BindRoleDoc>(extra).is_err());
}

#[test]
fn redacts_inline_kv_sensitive_suffixes_without_false_positives() {
    let sample = "access_token=abc auth_token=def session_secret=ghi bearer_token=jkl oauth_secret=mno signing_key=pqr custom_credential=stu svc_credentials=vwx mode=json count=5";
    let redacted = redact_secrets_in_text(sample);
    assert_eq!(
        redacted,
        "access_token=[REDACTED] auth_token=[REDACTED] session_secret=[REDACTED] bearer_token=[REDACTED] oauth_secret=[REDACTED] signing_key=[REDACTED] custom_credential=[REDACTED] svc_credentials=[REDACTED] mode=json count=5"
    );
    assert_eq!(
        redact_inline_kv_secrets("access_token=\"quoted secret\" ok_flag=true"),
        "access_token=\"[REDACTED]\" ok_flag=true"
    );
}

#[test]
fn classify_finalize_tx_error_never_swallows_store_error() {
    let cid = CommandId::from_u128(0x9999);
    let conflict = IpcError::from_reason(ReasonCode::TargetMoved, "head changed");
    let escalated = classify_finalize_tx_error(
        cid,
        Some(conflict),
        &StoreError::RecoveryInProgress(String::from("frozen")),
    );
    assert_eq!(escalated.code, ErrorCode::OutcomeUnknown);
    assert_eq!(escalated.reason_code, Some(ReasonCode::GitOutcomeUnknown));

    let corrupt = classify_finalize_tx_error(
        cid,
        Some(IpcError::from_reason(
            ReasonCode::TargetMoved,
            "head changed",
        )),
        &StoreError::StorageCorrupt(String::from("corrupt receipt row")),
    );
    assert_eq!(corrupt.code, ErrorCode::InternalFailure);
    assert_eq!(corrupt.reason_code, Some(ReasonCode::StorageCorrupt));

    let unknown = IpcError::from_reason(ReasonCode::GitOutcomeUnknown, "git status uncertain");
    let kept = classify_finalize_tx_error(
        cid,
        Some(unknown),
        &StoreError::RecoveryInProgress(String::from("frozen")),
    );
    assert_eq!(kept.code, ErrorCode::OutcomeUnknown);
    assert_eq!(kept.reason_code, Some(ReasonCode::GitOutcomeUnknown));
}

fn make_publish_cmd(
    auth: unleash_domain::AuthorityGeneration,
    actor_str: &str,
    project_id: ProjectId,
    cid: unleash_store::IntegrationCandidateId,
    target_ref: &str,
    salt: u128,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: unleash_protocol::ProtocolVersion,
        request_id: unleash_domain::RequestId::from_u128(0x6172_2000 + salt),
        command_id: CommandId::from_u128(0x6172_3000 + salt),
        authority_generation: auth,
        actor_ref: Some(actor_str.to_owned()),
        project_id: Some(project_id),
        aggregate_id: cid.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: "PublishIntegration".to_owned(),
        payload: serde_json::from_value(json!({
            "candidate_id": cid.to_string(),
            "target_ref": target_ref,
            "repo_id": "repo-1",
        }))
        .unwrap(),
    }
}

fn setup_git02_bench(
    rt: &tokio::runtime::Runtime,
    repo: &Path,
    old_oid: &GitObjectId,
    new_oid: &GitObjectId,
) -> (
    tempfile::TempDir,
    Arc<UnleashStore>,
    unleash_domain::AuthorityGeneration,
    ProjectId,
    [unleash_store::IntegrationCandidateId; 3],
) {
    use unleash_store::{
        DirectIntegrationTarget, IntegrationTargetPrecondition, PreparedIntegrationCandidateInput,
        ProjectRepositorySpec, StoreConfig,
    };
    let data_dir = unleash_testkit::local_test_dir("git02-postcas-store").unwrap();
    let store = Arc::new(UnleashStore::open(StoreConfig::new(data_dir.path())).unwrap());
    store.initialize_daemon_principals().unwrap();
    let auth = store.daemon_state().unwrap().authority_generation;
    let actor_str = "user:git02-test";
    let project_id = ProjectId::from_u128(0x6172_0001);
    store
        .register_principal(actor_str, "user", actor_str)
        .unwrap();
    let repos_json = serde_json::to_string(&vec![ProjectRepositorySpec {
        repo_id: "repo-1".to_owned(),
        root_path: repo.to_string_lossy().into_owned(),
        default_branch: None,
    }])
    .unwrap();
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO projects(project_id, name, state, repositories_json, created_at_ms, revision)
                 VALUES(?1, 'GIT02', 'active', ?2, ?3, 1)",
                params![project_id.to_string(), repos_json, now.as_i64()],
            )?;
            Ok(())
        })
        .unwrap();
    let base_inv = rt.block_on(git_inspector::collect(repo, None)).unwrap();
    let mut cids = Vec::new();
    for tref in [
        "refs/heads/integration_ok",
        "refs/heads/integration_chk",
        "refs/heads/integration_unavail",
    ] {
        let rec = store
            .record_prepared_integration_candidate(PreparedIntegrationCandidateInput {
                project_id,
                expected_project_revision: Revision::new(1),
                repo_id: "repo-1".to_owned(),
                target: DirectIntegrationTarget {
                    ref_name: tref.to_owned(),
                    precondition: IntegrationTargetPrecondition::ObservedOid(old_oid.clone()),
                    git_profile_digest: base_inv.git_profile_digest,
                },
                source_oid: old_oid.clone(),
                new_oid: new_oid.clone(),
            })
            .unwrap();
        cids.push(rec.candidate_id);
    }
    let trio: [unleash_store::IntegrationCandidateId; 3] = cids.try_into().unwrap();
    (data_dir, store, auth, project_id, trio)
}

struct Git02Run<'a> {
    rt: &'a tokio::runtime::Runtime,
    store: &'a Arc<UnleashStore>,
    repo: &'a Path,
    auth: unleash_domain::AuthorityGeneration,
    project_id: ProjectId,
    old_oid: &'a GitObjectId,
    new_oid: &'a GitObjectId,
}

fn run_git02_case<F, Fut>(
    ctx: &Git02Run<'_>,
    (cid, target_ref, salt): (unleash_store::IntegrationCandidateId, &str, u128),
    reobserve: F,
) -> (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
)
where
    F: FnOnce(std::path::PathBuf, String, GitObjectFormat) -> Fut,
    Fut: std::future::Future<
            Output = Result<(GitObjectId, git_inspector::WorktreeInventory), String>,
        >,
{
    let actor_str = "user:git02-test";
    let actor_id = ActorId::new(actor_str).unwrap();
    let cmd = make_publish_cmd(ctx.auth, actor_str, ctx.project_id, cid, target_ref, salt);
    let payload: PublishIntegrationPayload =
        serde_json::from_value(Value::Object(cmd.payload.clone())).unwrap();
    let digest = compute_wire_digest(&cmd).unwrap();
    let prep = prepare_and_record_integration_intent_tx(
        ctx.store, &cmd, &actor_id, actor_str, digest, &payload, cid, None,
    )
    .unwrap()
    .unwrap();
    let outcome = ctx.rt.block_on(execute_ref_cas_with_observer(
        ctx.repo,
        target_ref,
        Some(ctx.old_oid),
        ctx.new_oid,
        reobserve,
    ));
    let err = finalize_integration_publish(
        ctx.store, &cmd, &actor_id, actor_str, digest, &prep, outcome,
    )
    .unwrap_err()
    .0;
    assert_eq!(err.code, ErrorCode::OutcomeUnknown);
    assert_eq!(err.reason_code, Some(ReasonCode::GitOutcomeUnknown));
    ctx.store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT p.state, p.reconciliation_status, p.observed_new_oid_json, p.evidence_id, l.state
                   FROM integration_publications p
                   JOIN resource_leases l ON l.lease_id = p.lease_id
                  WHERE p.publication_id = ?1",
                [&prep.publication_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .map_err(StoreError::from_rusqlite)
        })
        .unwrap()
}

#[test]
fn t_git02_post_cas_divergence_or_checkout_keeps_outcome_unknown_and_lease() {
    use crate::git_ref_adoption::tests::GitFixture;

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (fixture, repo, old_oid, new_oid, diverged_oid) = rt.block_on(async {
        let fixture = GitFixture::initialize("main").await.unwrap();
        let repo = fixture.path().canonicalize().unwrap();
        let old_oid = fixture.oid("HEAD").await.unwrap();
        let new_oid = fixture
            .commit_after(&old_oid, "candidate commit")
            .await
            .unwrap();
        let diverged_oid = fixture
            .commit_after(&new_oid, "concurrent post-cas push")
            .await
            .unwrap();
        for branch in ["integration_ok", "integration_chk", "integration_unavail"] {
            fixture
                .git(&["branch", branch, &old_oid.hex])
                .await
                .unwrap();
        }
        (fixture, repo, old_oid, new_oid, diverged_oid)
    });
    let (_data_dir, store, auth, project_id, [cand_div, cand_chk, cand_unavail]) =
        setup_git02_bench(&rt, &repo, &old_oid, &new_oid);
    let ctx = Git02Run {
        rt: &rt,
        store: &store,
        repo: &repo,
        auth,
        project_id,
        old_oid: &old_oid,
        new_oid: &new_oid,
    };

    // 1. Divergence post-CAS : update-ref réussit, mais la réobservation lit `diverged_oid` != `new_oid`
    let (state1, rec1, obs_new1, ev1, lease1) =
        run_git02_case(&ctx, (cand_div, "refs/heads/integration_ok", 1), {
            let d = diverged_oid.clone();
            |r, _tref, _fmt| async move {
                let inv = git_inspector::collect(&r, None)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok((d, inv))
            }
        });
    assert_eq!(state1, "outcome_unknown");
    assert_eq!(rec1.as_deref(), Some("target_diverged"));
    let parsed_new1: GitObjectId = serde_json::from_str(obs_new1.as_deref().unwrap()).unwrap();
    assert_eq!(parsed_new1, diverged_oid);
    assert!(ev1.is_some());
    assert_eq!(lease1, "held");

    // 2. Apparition checkout post-CAS -> outcome_unknown + target_diverged + bail non libéré
    let (state2, rec2, _, _, lease2) =
        run_git02_case(&ctx, (cand_chk, "refs/heads/integration_chk", 2), {
            let n = new_oid.clone();
            |r, tref, _fmt| async move {
                let mut inv = git_inspector::collect(&r, None)
                    .await
                    .map_err(|e| e.to_string())?;
                if let Some(first) = inv.items.first_mut() {
                    first.branch_ref = Some(tref);
                }
                Ok((n, inv))
            }
        });
    assert_eq!(state2, "outcome_unknown");
    assert_eq!(rec2.as_deref(), Some("target_diverged"));
    assert_eq!(lease2, "held");

    // 3. Observation post-CAS indisponible -> outcome_unknown + observation_unavailable
    let (state3, rec3, _, _, lease3) = run_git02_case(
        &ctx,
        (cand_unavail, "refs/heads/integration_unavail", 3),
        |_r, _tref, _fmt| async { Err(String::from("inventaire post-CAS indisponible")) },
    );
    assert_eq!(state3, "outcome_unknown");
    assert_eq!(rec3.as_deref(), Some("observation_unavailable"));
    assert_eq!(lease3, "held");

    drop(fixture);
    Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
}

fn run_pre_update_cas_race_case(
    ctx: &Git02Run<'_>,
    candidate_id: unleash_store::IntegrationCandidateId,
    target_ref: &str,
    raced_oid: &GitObjectId,
    seq: u128,
) -> (IpcError, String, String, Option<String>) {
    let actor_str = "user:git02-test";
    let actor_id = ActorId::new(actor_str).unwrap();
    let cmd = make_publish_cmd(
        ctx.auth,
        actor_str,
        ctx.project_id,
        candidate_id,
        target_ref,
        seq,
    );
    let payload: PublishIntegrationPayload =
        serde_json::from_value(Value::Object(cmd.payload.clone())).unwrap();
    let digest = compute_wire_digest(&cmd).unwrap();
    let prep = prepare_and_record_integration_intent_tx(
        ctx.store,
        &cmd,
        &actor_id,
        actor_str,
        digest,
        &payload,
        candidate_id,
        None,
    )
    .unwrap()
    .unwrap();
    let raced_hex = raced_oid.hex.clone();
    let outcome = ctx.rt.block_on(execute_ref_cas_with_hooks(
        ctx.repo,
        target_ref,
        Some(ctx.old_oid),
        ctx.new_oid,
        |repo_p, tref, _| async move {
            let _ = run_git_cas_command(&repo_p, &["update-ref", &tref, &raced_hex]).await;
        },
        reobserve_post_cas_real,
    ));
    let err = finalize_integration_publish(
        ctx.store, &cmd, &actor_id, actor_str, digest, &prep, outcome,
    )
    .unwrap_err()
    .0;
    let (state, lease_state, rec): (String, String, Option<String>) = ctx
        .store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT p.state, l.state, p.reconciliation_status
                 FROM integration_publications p
                 JOIN resource_leases l ON l.lease_id = p.lease_id
                 WHERE p.publication_id = ?1",
                [&prep.publication_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(StoreError::from_rusqlite)
        })
        .unwrap();
    (err, state, lease_state, rec)
}

#[test]
fn t_a01_203_cas_pre_update_race_returns_target_moved_and_r4_desired_state_present() {
    use crate::git_ref_adoption::tests::GitFixture;

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (fixture, repo, old_oid, new_oid, concurrent_oid) = rt.block_on(async {
        let fixture = GitFixture::initialize("main").await.unwrap();
        let repo = fixture.path().canonicalize().unwrap();
        let old_oid = fixture.oid("HEAD").await.unwrap();
        let new_oid = fixture
            .commit_after(&old_oid, "candidate commit")
            .await
            .unwrap();
        let concurrent_oid = fixture
            .commit_after(&old_oid, "concurrent pre-cas commit")
            .await
            .unwrap();
        for branch in ["integration_ok", "integration_chk", "integration_unavail"] {
            fixture
                .git(&["branch", branch, &old_oid.hex])
                .await
                .unwrap();
        }
        (fixture, repo, old_oid, new_oid, concurrent_oid)
    });
    let (_data_dir, store, auth, project_id, [cand_r1, cand_r4, _]) =
        setup_git02_bench(&rt, &repo, &old_oid, &new_oid);
    let ctx = Git02Run {
        rt: &rt,
        store: &store,
        repo: &repo,
        auth,
        project_id,
        old_oid: &old_oid,
        new_oid: &new_oid,
    };

    let (err_r1, state_r1, lease_r1, _) = run_pre_update_cas_race_case(
        &ctx,
        cand_r1,
        "refs/heads/integration_ok",
        &concurrent_oid,
        10,
    );
    assert_eq!(
        err_r1.reason_code,
        Some(ReasonCode::TargetMoved),
        "R1 doit rendre TargetMoved quand une course déplace la cible avant update-ref"
    );
    assert_eq!(state_r1, "failed");
    assert_eq!(lease_r1, "released");

    let (err_r4, state_r4, _, rec_r4) =
        run_pre_update_cas_race_case(&ctx, cand_r4, "refs/heads/integration_chk", &new_oid, 11);
    assert_eq!(err_r4.reason_code, Some(ReasonCode::GitOutcomeUnknown));
    assert_eq!(state_r4, "outcome_unknown");
    assert_eq!(rec_r4.as_deref(), Some("desired_state_present"));

    drop(fixture);
    Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
}
