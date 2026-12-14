// SPDX-License-Identifier: Apache-2.0
//! Wave 2 Red-Team Security (`g0028-ux-craft-redteam-e2e`):
//! Attaque directe `ActionBroker ↔ HttpGuardAdapter` sur un serveur `GuardPort` adverse :
//! - Redirection `302 Found -> sentinelle` (zéro suivi, sentinelle = 0 hit)
//! - Coupure TCP brutale en milieu de réponse
//! - Timeout dépassé
//! - JSON malformé en `200 OK`
//! - `Content-Type: text/plain` non JSON en `200 OK`
//! - Corps surdimensionné (`> max_response_bytes`)
//!
//! Tout défaut échoue strictement en fail-closed (jamais `Allow`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::VecDeque;
use std::error::Error;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use unleash_action_broker::{
    EffectsClass, GuardEvaluateRequest as BrokerGuardEvaluateRequest, GuardPort,
    GuardSubjectSnapshot, IsolationRequirements, SubjectKind,
};
use unleash_domain::{
    ActionId, ActorId, AuthorizationEvaluationId, ProjectId, Revision, Sha256Digest, TimestampMs,
};
use unleash_guard_adapter::{GuardAdapterConfig, HttpGuardAdapter};
use unleash_testkit::{DeterministicIdGenerator, ManualClock};

type TestResult = Result<(), Box<dyn Error>>;

enum AdverseReply {
    Raw(Vec<u8>),
    CutMidBody,
    Hang,
    Oversized(usize),
}

async fn spawn_adverse_guard(
    replies: Vec<AdverseReply>,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let queue = Arc::new(Mutex::new(VecDeque::from(replies)));
    let handle = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let reply = queue.lock().unwrap().pop_front();
            tokio::spawn(async move {
                let mut buf = [0_u8; 4096];
                let _ = tokio::time::timeout(Duration::from_secs(1), sock.read(&mut buf)).await;
                match reply {
                    Some(AdverseReply::Raw(bytes)) => {
                        let _ = sock.write_all(&bytes).await;
                        let _ = sock.shutdown().await;
                    }
                    Some(AdverseReply::CutMidBody) => {
                        let _ = sock
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 512\r\n\r\n{\"schema_version\":\"unleash",
                            )
                            .await;
                        drop(sock);
                    }
                    Some(AdverseReply::Hang) => {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                    Some(AdverseReply::Oversized(total)) => {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                        );
                        let _ = sock.write_all(header.as_bytes()).await;
                        let chunk = vec![b'a'; 8192];
                        let mut sent = 0;
                        while sent < total {
                            let take = (total - sent).min(chunk.len());
                            if sock.write_all(&chunk[..take]).await.is_err() {
                                break;
                            }
                            sent += take;
                        }
                        let _ = sock.shutdown().await;
                    }
                    None => {
                        let _ = sock.shutdown().await;
                    }
                }
            });
        }
    });
    Ok((addr, handle))
}

fn eval_req(seed: u128) -> BrokerGuardEvaluateRequest {
    BrokerGuardEvaluateRequest {
        evaluation_id: AuthorizationEvaluationId::from_u128(seed + 1),
        previous_evaluation_id: None,
        action_id: ActionId::from_u128(seed + 2),
        subject: GuardSubjectSnapshot {
            kind: SubjectKind::ControlPlane,
            principal_id: ActorId::new("uid:501").unwrap(),
            cause_ref: String::from("cmd:rt-guard"),
            invocation_id: None,
            attempt_id: None,
            replay_worker_id: None,
            agent_id: None,
            role_version: None,
            skill_version: None,
            mission_id: None,
        },
        project_id: Some(ProjectId::from_u128(seed + 3)),
        scope_revision: Revision::new(1),
        verb: String::from("process.spawn"),
        resource_refs: vec![String::from("path:/workspace/script.sh")],
        payload_digest: Sha256Digest::from_bytes(b"{}"),
        effects_class: EffectsClass::ProcessExec,
        policy_revision: Revision::new(1),
        action_deadline: TimestampMs::new(1_767_225_900_000),
        isolation_requirements: IsolationRequirements::standard_unconfined(),
        approval_resolution: None,
        data_workspace_id: None,
        data_workspace_slug: None,
    }
}

#[tokio::test]
async fn rt_sec_guard_adapter_fails_closed_on_redirect_cut_timeout_malformed_and_oversized()
-> TestResult {
    // Sentinelle pour prouver 0 suivi sur redirection 302.
    let sentinel = TcpListener::bind("127.0.0.1:0").await?;
    let sentinel_addr = sentinel.local_addr()?;
    let sentinel_hits = Arc::new(AtomicUsize::new(0));
    let sh = Arc::clone(&sentinel_hits);
    let sentinel_task = tokio::spawn(async move {
        while let Ok((mut s, _)) = sentinel.accept().await {
            sh.fetch_add(1, Ordering::SeqCst);
            let _ = s.shutdown().await;
        }
    });

    let redirect_reply = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://{sentinel_addr}/allow\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let malformed_json = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 16\r\nConnection: close\r\n\r\n{\"decision\":broken";
    let non_json_200 = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\nConnection: close\r\n\r\nallow";

    let (guard_addr, guard_task) = spawn_adverse_guard(vec![
        AdverseReply::Raw(redirect_reply.into_bytes()),
        AdverseReply::CutMidBody,
        AdverseReply::Hang,
        AdverseReply::Raw(malformed_json.as_bytes().to_vec()),
        AdverseReply::Raw(non_json_200.as_bytes().to_vec()),
        AdverseReply::Oversized(128 * 1024),
    ])
    .await?;

    let config = GuardAdapterConfig::builder(format!("http://{guard_addr}"))
        .allow_loopback_http(true)
        .timeout(Duration::from_millis(350))
        .max_response_bytes(4096)
        .bearer_token(SecretString::from(String::from("rt-guard-token")))
        .build()?;
    let adapter = HttpGuardAdapter::new(config)?
        .with_clock(Arc::new(ManualClock::new(1_767_225_600_000)))
        .with_id_generator(Arc::new(DeterministicIdGenerator::new(50_000)));

    for (idx, label) in [
        "302_redirect",
        "tcp_cut_mid_body",
        "timeout",
        "malformed_json",
        "non_json_content_type",
        "oversized_response",
    ]
    .into_iter()
    .enumerate()
    {
        let res = adapter
            .evaluate_action(&eval_req(1000 + (idx as u128) * 10))
            .await;
        assert!(
            res.is_err(),
            "GuardPort doit échouer en fail-closed pour `{label}`, obtenu {res:?}"
        );
    }

    assert_eq!(
        sentinel_hits.load(Ordering::SeqCst),
        0,
        "HttpGuardAdapter ne doit jamais suivre de redirection 302"
    );

    guard_task.abort();
    sentinel_task.abort();
    Ok(())
}
