// SPDX-License-Identifier: Apache-2.0
//! Tests live payants de plomberie cloud (`unleash-model-router` + `ActionBroker`).
//!
//! Exécutés uniquement sur demande explicite avec `UNLEASH_LIVE_TESTS=1`
//! (`cargo test -p unleash-model-router --test live_cloud_plumbing -- --ignored live_`).
//! Aucune clé n'est jamais affichée, loggée ou committée ; l'allowlist fermée
//! (`claude-haiku-5-5`, `gpt-6-luna`) et le plafond `UNLEASH_LIVE_TEST_BUDGET_USD` sont
//! imposés par [`unleash_testkit::LiveTestGuard`].

use std::collections::BTreeSet;
use std::error::Error;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use secrecy::{ExposeSecret, SecretString};
use unleash_action_broker::{
    ActionBroker, ActionIntent, ActionProvenance, ActionSubject, AuthorityLayer,
    AuthorizationOutcome, BoxFuture, BrokerConfig, BrokerJournalEntry, BrokerJournalError,
    BrokerJournalPort, EffectsClass, IsolationMode, IsolationRequirements,
    LocalAuthorityFallbackPolicy, MonotonicClockPort, ScopeKind, SecretStore,
    compute_effective_authority,
};
use unleash_domain::{
    ActionId, ActionState, ActorId, AuthorityGeneration, ClockPort, DaemonEpoch, DataLocality,
    Fence, LineageFence, ModelPolicy, ReconcileStrategy, Revision, SecretRef, Sha256Digest,
    TimestampMs,
};
use unleash_model_router::conversation_transport::{
    ConversationDialect, ConversationHistory, ConversationLimits, ConversationMessage,
    ConversationObservation, ConversationObservationPort, ConversationOutcome, ConversationRole,
    ConversationTerminal, FrozenRemoteConversationRequest, REMOTE_CONVERSATION_VERB,
    execute_remote,
};
use unleash_model_router::transport::{BrokerDispatch, ProfileRef, TransportError};
use unleash_protocol::canonical_sha256;
use unleash_testkit::{
    BrokerExecutionSpy, DeterministicIdGenerator, LiveModel, LiveTestGuard, ManualClock,
    ManualClockTimer, SecretResolutionSpy, TestIsolationProbe,
};

type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

struct AcceptJournal;

impl BrokerJournalPort for AcceptJournal {
    fn append<'a>(
        &'a self,
        _entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async { Ok(()) })
    }
}

struct RecordingAdoption {
    calls: AtomicUsize,
}

impl RecordingAdoption {
    const fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
}

impl ConversationObservationPort for RecordingAdoption {
    fn persist<'a>(
        &'a self,
        observation: &'a ConversationObservation,
        outcome: &'a ConversationOutcome,
    ) -> BoxFuture<'a, Result<(), TransportError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let digest = canonical_sha256(outcome).map_err(|_| TransportError::Digest)?;
            if digest != observation.outcome_digest {
                return Err(TransportError::Digest);
            }
            Ok(())
        })
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Scénario E2E live séquentiel d'une conversation fournisseur réelle"
)]
async fn run_live_conversation_plumbing(
    model: LiveModel,
    provider: &str,
    dialect: ConversationDialect,
    endpoint: &str,
    host: &str,
    action_num: u128,
) -> TestResult {
    let guard = LiveTestGuard::from_env()?;
    let permit = guard.authorize_call_usd(model.as_str(), 0.01)?;

    let clock = Arc::new(ManualClock::new(1_800_000_000_000));
    let fence = LineageFence::new(
        AuthorityGeneration::from_u128(10),
        DaemonEpoch::INITIAL,
        Fence::new(1),
    );
    let broker = ActionBroker::new(
        Arc::clone(&clock) as Arc<dyn ClockPort>,
        Arc::clone(&clock) as Arc<dyn MonotonicClockPort>,
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        Arc::new(DeterministicIdGenerator::new(700)),
        Arc::new(TestIsolationProbe::standard_available()),
        Arc::new(BrokerExecutionSpy::new()),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        BrokerConfig::for_test(fence),
        Arc::new(AcceptJournal),
    );

    let secret_ref = SecretRef::new(format!("live-dev-{provider}-key"))?;
    let secrets = SecretResolutionSpy::in_memory();
    secrets.store(
        &secret_ref,
        SecretString::from(permit.api_key().expose_secret().to_owned()),
    )?;

    let history = ConversationHistory::new(vec![ConversationMessage {
        role: ConversationRole::User,
        content: "Reply with the single word OK.".to_owned(),
    }])?;
    let limits = ConversationLimits {
        connect_ms: 10_000,
        total_ms: 45_000,
        output_tokens: 64,
        load_ms: 30_000,
        first_token_ms: 30_000,
        generation_ms: 30_000,
    };
    let profile = ProfileRef::new(
        &format!("live-profile-{provider}"),
        1,
        Sha256Digest::from_bytes(model.as_str().as_bytes()),
    )?;
    let request = FrozenRemoteConversationRequest::new(
        endpoint,
        provider,
        dialect,
        model.as_str(),
        profile,
        Some(secret_ref.clone()),
        DataLocality::ApprovedRemote,
        &history,
        limits,
    )?;

    let authority = compute_effective_authority(
        None,
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: "live-cloud-plumbing".to_owned(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::ModelDispatch])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([REMOTE_CONVERSATION_VERB.to_owned()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(Vec::new()),
            allowed_network_hosts: Some(BTreeSet::from([host.to_owned()])),
            allowed_secret_refs: Some(BTreeSet::from([secret_ref.as_opaque_str().to_owned()])),
            model_policy: ModelPolicy::AllowedBounded,
            data_locality: DataLocality::ApprovedRemote,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Global,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    );

    let intent = ActionIntent {
        action_id: ActionId::from_u128(action_num),
        subject: ActionSubject::new_control_plane(
            ActorId::new("user:live-plumbing")?,
            "live:cloud-plumbing".to_owned(),
        )?,
        project_id: None,
        verb: REMOTE_CONVERSATION_VERB.to_owned(),
        resource_refs: request.resources(),
        payload_digest: request.payload_digest()?,
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::ModelDispatch,
        scope_revision: authority.scope_revision,
        policy_revision: authority.policy_revision,
        lineage_fence: fence,
        action_deadline: TimestampMs::new(clock.now_ms().as_i64() + 55_000),
        isolation_requirements: IsolationRequirements::standard_unconfined(),
        secret_refs: request.secret_refs(),
        provenance: ActionProvenance::EngineInternal,
    };

    let decision = match broker.authorize_action(intent.clone(), &authority).await? {
        AuthorizationOutcome::Authorized(authorized) => authorized,
        other @ AuthorizationOutcome::ApprovalRequired { .. } => {
            return Err(format!("autorisation broker inattendue : {other:?}").into());
        }
    };

    let adoption = RecordingAdoption::new();
    let execution = execute_remote(
        request,
        BrokerDispatch {
            broker: &broker,
            action: intent.action_id,
            decision: &decision.decision_ref,
            fence,
            authority: &authority,
            clock,
            secrets: &secrets,
        },
        &adoption,
    )
    .await?;

    let receipt = execution.receipt.map_err(|err| {
        format!(
            "échec broker live ({provider}/{model}): {err} ; refusal={:?} ; rate_limited={:?}",
            execution.refusal, execution.rate_limited
        )
    })?;
    assert_eq!(
        receipt.state,
        ActionState::ObservedSuccess,
        "état broker inattendu pour {provider}/{model} ; refusal={:?}",
        execution.refusal
    );
    assert_eq!(adoption.calls.load(Ordering::SeqCst), 1);

    let result = execution
        .result
        .ok_or_else(|| format!("résultat manquant pour {provider}/{model}"))?;
    assert_eq!(result.outcome.locality, DataLocality::ApprovedRemote);
    assert!(
        matches!(
            result.outcome.terminal,
            ConversationTerminal::Complete | ConversationTerminal::Truncated
        ),
        "état terminal inattendu pour {provider}/{model}: {:?}",
        result.outcome.terminal
    );
    assert!(
        !result.outcome.text.trim().is_empty(),
        "réponse texte vide pour {provider}/{model}"
    );
    assert!(
        !result
            .outcome
            .text
            .contains(permit.api_key().expose_secret()),
        "fuite de secret dans le texte retourné"
    );
    if let Some(ref usage) = result.outcome.usage {
        assert!(
            usage.input.unwrap_or(0) > 0 || usage.cached_input.unwrap_or(0) > 0,
            "compteur input nul pour {provider}/{model}: {usage:?}"
        );
        assert!(
            usage.output.unwrap_or(0) > 0,
            "compteur output nul pour {provider}/{model}: {usage:?}"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "test live payant (UNLEASH_LIVE_TESTS=1, .env, claude-haiku-5-5)"]
async fn live_anthropic_claude_haiku_5_5_messages_plumbing() -> TestResult {
    run_live_conversation_plumbing(
        LiveModel::ClaudeHaiku55,
        "anthropic",
        ConversationDialect::AnthropicMessages,
        "https://api.anthropic.com/v1/messages",
        "api.anthropic.com",
        0x1101_0001,
    )
    .await
}

#[tokio::test]
#[ignore = "test live payant (UNLEASH_LIVE_TESTS=1, .env, gpt-6-luna)"]
async fn live_openai_gpt_6_luna_responses_plumbing() -> TestResult {
    run_live_conversation_plumbing(
        LiveModel::Gpt6Luna,
        "openai",
        ConversationDialect::OpenaiResponses,
        "https://api.openai.com/v1/responses",
        "api.openai.com",
        0x1101_0002,
    )
    .await
}

#[tokio::test]
#[ignore = "test live payant (UNLEASH_LIVE_TESTS=1, .env, gpt-6-luna)"]
async fn live_openai_gpt_6_luna_chat_completions_plumbing() -> TestResult {
    run_live_conversation_plumbing(
        LiveModel::Gpt6Luna,
        "openai-compatible",
        ConversationDialect::OpenaiChatCompletions,
        "https://api.openai.com/v1/chat/completions",
        "api.openai.com",
        0x1101_0003,
    )
    .await
}
