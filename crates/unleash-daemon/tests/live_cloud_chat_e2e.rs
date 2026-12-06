// SPDX-License-Identifier: Apache-2.0
//! Tests live payants de bout en bout à travers le vrai daemon (`UnleashDaemon`, `SQLite`,
//! socket IPC Unix, `LocalSecureKeyring`, `conversation_service`, `provider_probe_generation_service`).
//!
//! Exécutés uniquement sur demande explicite avec `UNLEASH_LIVE_TESTS=1`
//! (`cargo test -p unleash-daemon --test live_cloud_chat_e2e -- --ignored live_`).
//! Modèles strictement restreints à `claude-haiku-5-5` et `gpt-6-luna` via [`LiveTestGuard`].

use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{AccountId, ActorId, CommandId, MicrosAmount, RequestId, Revision, SecretRef};
use unleash_platform::KeyringPort;
use unleash_protocol::{ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, ReceiptState};
use unleash_store::{
    AggregateKind, BudgetScopeType, CallerAuthority, CallerRole, CommandMutation,
    CommitCommandRequest, SecretReferenceInput, StoreConfig, UnleashStore,
};
use unleash_testkit::{LiveModel, LiveTestGuard, local_test_dir};
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

fn now_ms() -> TestResult<u64> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "horloge système avant l'époque")?
        .as_millis();
    Ok(u64::try_from(millis)?)
}

fn command_env(
    client: &UnleashClient,
    id: u128,
    kind: &str,
    target: Uuid,
    revision: u64,
    payload: Value,
) -> TestResult<CommandEnvelope> {
    let Value::Object(map) = payload else {
        return Err("payload JSON objet attendu".into());
    };
    Ok(CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id: target,
        expected_revision: Revision::new(revision),
        command_type: kind.to_owned(),
        payload: map,
    })
}

fn query_env(id: u128, kind: &str, payload: Value) -> TestResult<QueryEnvelope> {
    let Value::Object(map) = payload else {
        return Err("payload JSON objet attendu".into());
    };
    Ok(QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        query_type: kind.to_owned(),
        project_id: None,
        payload: map,
    })
}

fn seed_secret_ref_and_budget(
    data_root: &Path,
    profile_id: Uuid,
    secret_ref_id: &str,
    secret_ref: SecretRef,
    cmd_num: u128,
) -> TestResult {
    let store = UnleashStore::open(StoreConfig::new(data_root))?;
    let actor = ActorId::new(format!("uid:{}", unleash_platform::effective_uid()))?;
    store.register_principal(actor.as_str(), "user", actor.as_str())?;
    store.upsert_budget_account(
        AccountId::from_u128(0x1102_0001),
        BudgetScopeType::Global,
        "global",
        "USD",
        MicrosAmount::new(1_000_000),
    )?;
    store.commit_command(CommitCommandRequest {
        actor_id: actor.clone(),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(cmd_num),
            command_id: CommandId::from_u128(cmd_num),
            authority_generation: store.active_authority_generation()?,
            actor_ref: Some(actor.to_string()),
            project_id: None,
            aggregate_id: Uuid::from_u128(cmd_num),
            expected_revision: Revision::INITIAL,
            command_type: "SetSecretReference".to_owned(),
            payload: serde_json::Map::new(),
        },
        target_aggregate: AggregateKind::SecretReference,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::SetSecretReference {
            input: SecretReferenceInput {
                secret_ref_id: secret_ref_id.to_owned(),
                secret_ref,
                namespace: "provider".to_owned(),
                purpose: "api_key".to_owned(),
                secret_kind: "bearer_token".to_owned(),
                target_kind: "provider_profile".to_owned(),
                target_id: profile_id.to_string(),
                scope_kind: "user".to_owned(),
                scope_id: "default".to_owned(),
                backend_kind: "os_keychain".to_owned(),
            },
            caller: CallerAuthority {
                actor_id: actor,
                role: CallerRole::HumanOperator,
            },
        },
        events: Vec::new(),
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    })?;
    store.shutdown()?;
    Ok(())
}

async fn start_daemon(
    data: &Path,
    rdv: &Path,
    keyring: Arc<dyn KeyringPort>,
) -> TestResult<(DaemonHandle, UnleashClient)> {
    let outcome = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.to_path_buf()),
        rendezvous_dir: Some(rdv.to_path_buf()),
        provider_keyring: keyring,
        ..DaemonConfig::default()
    })
    .await?;
    let DaemonStartOutcome::Started(handle) = outcome else {
        return Err("démarrage d'un daemon neuf attendu".into());
    };
    let client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "live-cloud-e2e",
    ))
    .await?;
    Ok((handle, client))
}

async fn wait_conversation_terminal(
    client: &mut UnleashClient,
    conversation_id: Uuid,
) -> TestResult<Value> {
    let mut seq = 900_u128;
    tokio::time::timeout(Duration::from_secs(55), async {
        loop {
            seq += 1;
            let resp = client
                .query(&query_env(
                    seq,
                    "GetConversation",
                    json!({ "conversation_id": conversation_id }),
                )?)
                .await?;
            let state = resp
                .result
                .pointer("/assistant_turns/0/state")
                .and_then(Value::as_str)
                .unwrap_or("");
            if matches!(
                state,
                "succeeded" | "failed" | "cancelled" | "outcome_unknown"
            ) {
                return Ok::<Value, Box<dyn Error + Send + Sync>>(resp.result);
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await?
}

fn assert_no_secret_in_sqlite(data_root: &Path, secret_bytes: &[u8]) -> TestResult {
    for filename in [
        "unleash-authority.db",
        "unleash-authority.db-wal",
        "unleash-authority.db-shm",
    ] {
        let path = data_root.join(filename);
        if !path.exists() {
            continue;
        }
        let raw = std::fs::read(&path)?;
        assert!(
            !raw.windows(secret_bytes.len()).any(|w| w == secret_bytes),
            "fuite d'octets de clé API détectée dans {filename}"
        );
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "Scénario E2E live séquentiel d'intégration"
)]
async fn run_live_daemon_chat_e2e(
    model: LiveModel,
    provider_kind: &str,
    dialect_kind: &str,
    endpoint: &str,
    seed_base: u128,
) -> TestResult {
    let guard = LiveTestGuard::from_env()?;
    let permit = guard.authorize_call_usd(model.as_str(), 0.01)?;

    let sandbox = local_test_dir("live-cloud-chat-data")?;
    let rdv = local_test_dir("live-cloud-chat-rdv")?;
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700))?;

    let profile_id = Uuid::from_u128(seed_base + 1);
    let secret_uri = format!("secret://live-dev/{provider_kind}/api-key");
    let secret_ref = SecretRef::new(&secret_uri)?;
    let keyring = Arc::new(unleash_platform::keyring::LocalSecureKeyring::new());
    keyring
        .store(
            &secret_ref,
            SecretString::from(permit.api_key().expose_secret().to_owned()),
        )
        .map_err(|err| format!("stockage keyring test échoué : {err:?}"))?;

    let data_path = sandbox.path().to_path_buf();
    let secret_ref_for_seed = secret_ref.clone();
    let ref_id = format!("live-cred-{provider_kind}");
    tokio::task::spawn_blocking(move || {
        seed_secret_ref_and_budget(
            &data_path,
            profile_id,
            &ref_id,
            secret_ref_for_seed,
            seed_base + 2,
        )
    })
    .await??;

    let (handle, mut client) = start_daemon(
        sandbox.path(),
        rdv.path(),
        Arc::clone(&keyring) as Arc<dyn KeyringPort>,
    )
    .await?;

    let profile_cmd = command_env(
        &client,
        seed_base + 3,
        "SetProviderProfile",
        profile_id,
        0,
        json!({
            "provider_kind": provider_kind,
            "dialect": { "kind": dialect_kind, "version": 1 },
            "endpoint": endpoint,
            "model": model.as_str(),
            "locality": "approved_remote",
            "server_management": "user_managed",
            "auth": { "kind": "secret_ref", "secret_ref": secret_uri },
            "limits": {
                "max_inflight": 1,
                "connect_timeout_ms": 10_000,
                "queue_timeout_ms": 30_000,
                "load_timeout_ms": 30_000,
                "first_token_timeout_ms": 30_000,
                "generation_timeout_ms": 30_000
            },
            "declared_capabilities": ["text"],
            "pricing": {
                "kind": "user_declared",
                "entry": {
                    "currency": "USD",
                    "input_micros_per_million": 1_000_000,
                    "cached_input_micros_per_million": null,
                    "cache_write_micros_per_million": null,
                    "output_micros_per_million": 5_000_000,
                    "observed_at_ms": 0,
                    "valid_until_ms": now_ms()? + 3_600_000,
                    "source_url": null
                },
                "stale_policy": "block"
            }
        }),
    )?;
    let profile_receipt = client.send_command(&profile_cmd).await?;
    assert!(
        matches!(
            profile_receipt.state,
            ReceiptState::Accepted | ReceiptState::Completed
        ),
        "état de reçu inattendu pour SetProviderProfile : {:?}",
        profile_receipt.state
    );

    let conversation_id = Uuid::from_u128(seed_base + 4);
    let send_cmd = command_env(
        &client,
        seed_base + 5,
        "SendHumanMessage",
        conversation_id,
        0,
        json!({
            "conversation_id": conversation_id,
            "body": "Reply with the single word OK.",
            "audience": "project",
            "assistant_request": {
                "profile_id": profile_id,
                "profile_version": 1,
                "model_policy": "allowed_bounded",
                "max_output_tokens": 64,
                "timeout_ms": 45_000
            }
        }),
    )?;
    let send_receipt = client.send_command(&send_cmd).await?;
    assert!(
        matches!(
            send_receipt.state,
            ReceiptState::Accepted | ReceiptState::Completed
        ),
        "état de reçu inattendu pour SendHumanMessage : {:?}",
        send_receipt.state
    );

    let view = wait_conversation_terminal(&mut client, conversation_id).await?;
    let turn_state = view
        .pointer("/assistant_turns/0/state")
        .and_then(Value::as_str);
    if turn_state != Some("succeeded") {
        let db = rusqlite::Connection::open_with_flags(
            sandbox.path().join("unleash-authority.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let mut stmt = db.prepare(
            "SELECT event_type, payload_json FROM events ORDER BY sequence DESC LIMIT 6",
        )?;
        let evs: Vec<String> = stmt
            .query_map([], |r| {
                Ok(format!(
                    "{}: {}",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?
                ))
            })?
            .collect::<Result<_, _>>()?;
        let action_diag = evs.join(" | ");
        return Err(format!(
            "tour assistant non réussi pour {provider_kind}/{model} ; state={turn_state:?} reason={:?} action_diag={action_diag}",
            view.pointer("/assistant_turns/0/reason")
        )
        .into());
    }
    assert_eq!(
        view.pointer("/assistant_turns/0/observed_locality")
            .and_then(Value::as_str),
        Some("approved_remote")
    );
    let messages = view
        .get("messages")
        .and_then(Value::as_array)
        .ok_or("messages absents")?;
    assert_eq!(messages.len(), 2);
    assert_eq!(
        messages
            .get(1)
            .and_then(|m| m.get("author"))
            .and_then(Value::as_str),
        Some("assistant")
    );
    let body = messages
        .get(1)
        .and_then(|m| m.get("body"))
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        !body.trim().is_empty(),
        "corps assistant vide pour {provider_kind}/{model}"
    );
    assert!(
        !view.to_string().contains(permit.api_key().expose_secret()),
        "fuite de secret dans la réponse IPC GetConversation"
    );

    let overview = client
        .query(&query_env(seed_base + 6, "GetOverview", json!({}))?)
        .await?;
    assert_eq!(
        overview.result.get("active_slots").and_then(Value::as_u64),
        Some(0),
        "slot d'admission non libéré après réponse cloud"
    );

    drop(client);
    handle.shutdown_graceful("live cloud restart check").await?;

    // Relecture durable après redémarrage du daemon + audit fuite SQLite.
    assert_no_secret_in_sqlite(sandbox.path(), permit.api_key().expose_secret().as_bytes())?;
    let (handle, mut client) = start_daemon(
        sandbox.path(),
        rdv.path(),
        Arc::clone(&keyring) as Arc<dyn KeyringPort>,
    )
    .await?;
    let reloaded = client
        .query(&query_env(
            seed_base + 7,
            "GetConversation",
            json!({ "conversation_id": conversation_id }),
        )?)
        .await?;
    assert_eq!(
        reloaded
            .result
            .pointer("/assistant_turns/0/state")
            .and_then(Value::as_str),
        Some("succeeded")
    );
    assert_eq!(
        reloaded
            .result
            .pointer("/messages/1/body")
            .and_then(Value::as_str),
        Some(body)
    );
    drop(client);
    handle.shutdown_graceful("live cloud complete").await?;
    Ok(())
}

#[tokio::test]
#[ignore = "test live payant daemon E2E (UNLEASH_LIVE_TESTS=1, .env, claude-haiku-5-5)"]
async fn live_daemon_chat_e2e_anthropic_claude_haiku_5_5() -> TestResult {
    run_live_daemon_chat_e2e(
        LiveModel::ClaudeHaiku55,
        "anthropic",
        "anthropic_messages",
        "https://api.anthropic.com/v1",
        0x1102_1000,
    )
    .await
}

#[tokio::test]
#[ignore = "test live payant daemon E2E (UNLEASH_LIVE_TESTS=1, .env, gpt-6-luna)"]
async fn live_daemon_chat_e2e_openai_gpt_6_luna() -> TestResult {
    run_live_daemon_chat_e2e(
        LiveModel::Gpt6Luna,
        "openai",
        "openai_responses",
        "https://api.openai.com/v1",
        0x1102_2000,
    )
    .await
}
