// SPDX-License-Identifier: Apache-2.0
//! T-F012-003/004/005/007/012 : réponse du fournisseur sur les deux dialectes cloud.
//! Serveurs TLS de boucle, clés synthétiques, journal de fixture ; aucune clé réelle, aucun
//! réseau hors de la boucle. REQ-MODEL-003, REQ-MODEL-004, REQ-MODEL-005, REQ-MODEL-007,
//! REQ-MODEL-012, REQ-MODEL-017.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;

use serde_json::{Value, json};
use tokio::net::TcpListener;
use unleash_action_broker::{
    ActionBrokerError, ActionIntent, ActionProvenance, ActionReceipt, AuthorityLayer,
    AuthorizationDecision, AuthorizationOutcome, BrokerAuditEvent, EffectiveAuthority,
    EffectsClass, IsolationMode, IsolationRequirements, NormalizedResourceRef, ScopeKind,
    compute_effective_authority,
};
use unleash_domain::{
    ActionId, ActionState, ActorId, DataLocality, DispatchId, LineageFence, ModelPolicy,
    ReconcileStrategy, Revision, SecretRef, Sha256Digest, TimestampMs,
};
use unleash_protocol::canonical_sha256;

use crate::anthropic::{AnthropicOutcome, AnthropicStream, AnthropicUsage, StopReason};
use crate::anthropic_transport::{
    MESSAGES_VERB, MessagesRequest, execute_fixture as execute_messages,
    output_value as messages_value,
};
use crate::openai::{OpenAiOutcome, OpenAiStream};
use crate::provider_answer::{
    ModelDivergence, ProviderAnswer, ProviderRefusal, RefusedByProvider, classify_provider_answer,
};
use crate::transport::{
    BrokerDispatch, FrozenRequest, RateLimited, TransportError,
    execute_fixture as execute_responses, output_value as responses_value,
};
use crate::transport_tests::{
    BrokerFixture, Capture, TlsFixture, fixture_ref, profile, response, serve,
};
use crate::{MAX_MODEL_NAME, StreamError, ToolProposal};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const MODEL: &str = "fixture-model";
const INPUT: &str = "hello";
const ACTION: ActionId = ActionId::from_u128(0xF012_C001);
const DEADLINE: TimestampMs = TimestampMs::new(1_767_225_660_000);
const JSON: &str = "Content-Type: application/json\r\n";
const SSE: &str = "Content-Type: text/event-stream\r\n";

/// Entrées d'exécution du courtier de fixture, pour l'action et la décision exactes.
macro_rules! dispatch {
    ($fixture:expr, $authority:expr, $decision:expr) => {
        BrokerDispatch {
            broker: &$fixture.broker,
            action: ACTION,
            decision: &$decision.decision_ref,
            fence: $fixture.fence,
            authority: &$authority,
            clock: $fixture.clock.clone(),
            secrets: &$fixture.secrets,
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dialect {
    Responses,
    Messages,
}

impl Dialect {
    const ALL: [Self; 2] = [Self::Responses, Self::Messages];

    const fn path(self) -> &'static str {
        match self {
            Self::Responses => "/v1/responses",
            Self::Messages => "/v1/messages",
        }
    }

    const fn provider(self) -> &'static str {
        match self {
            Self::Responses => "openai",
            Self::Messages => "anthropic",
        }
    }

    const fn verb(self) -> &'static str {
        match self {
            Self::Responses => "model.responses.stream",
            Self::Messages => MESSAGES_VERB,
        }
    }
}

/// Classe dialecte-neutre du document de résultat, telle que le reçu l'empreinte.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Complete(&'static str),
    Refusal,
    Truncated,
    InvalidContract,
}

/// Vérifie la classe du document contre celle attendue par la fixture.
fn assert_kind(document: &Value, expected: Kind) -> TestResult<()> {
    let kind = document.get("kind").and_then(Value::as_str);
    let text = document.get("text").and_then(Value::as_str);
    match (kind, expected) {
        (Some("complete"), Kind::Complete(expected)) if text == Some(expected) => Ok(()),
        (Some("refusal"), Kind::Refusal)
        | (Some("truncated"), Kind::Truncated)
        | (Some("invalid_contract"), Kind::InvalidContract) => Ok(()),
        (kind, expected) => Err(format!("classe {kind:?}, attendue {expected:?}").into()),
    }
}

/// Corpus versionné : chaque fixture avec sa classe attendue et son modèle rapporté.
type Row = (
    Dialect,
    &'static str,
    &'static str,
    Kind,
    Option<&'static str>,
);

const CORPUS: [Row; 13] = [
    (
        Dialect::Responses,
        "text",
        include_str!("../fixtures/openai-responses-2026-11-18-text.sse"),
        Kind::Complete("Héllo"),
        None,
    ),
    (
        Dialect::Responses,
        "refusal",
        include_str!("../fixtures/openai-responses-2026-11-18-refusal.sse"),
        Kind::Refusal,
        None,
    ),
    (
        Dialect::Responses,
        "truncated",
        include_str!("../fixtures/openai-responses-2026-11-18-incomplete.sse"),
        Kind::Truncated,
        None,
    ),
    (
        Dialect::Responses,
        "tool-without-contract",
        include_str!("../fixtures/openai-responses-2026-11-18-function.sse"),
        Kind::InvalidContract,
        None,
    ),
    (
        Dialect::Responses,
        "arguments-split",
        include_str!("../fixtures/openai-responses-2026-11-30-arguments-split.sse"),
        Kind::InvalidContract,
        None,
    ),
    (
        Dialect::Responses,
        "model-ignored",
        include_str!("../fixtures/openai-responses-2026-11-30-model-ignored.sse"),
        Kind::Complete("Héllo"),
        Some("other-model"),
    ),
    (
        Dialect::Messages,
        "text",
        include_str!("../fixtures/anthropic-messages-2026-11-18-text.sse"),
        Kind::Complete("Héllo"),
        None,
    ),
    (
        Dialect::Messages,
        "tool-without-contract",
        include_str!("../fixtures/anthropic-messages-2026-11-18-tool.sse"),
        Kind::InvalidContract,
        None,
    ),
    (
        Dialect::Messages,
        "refusal",
        include_str!("../fixtures/anthropic-messages-2026-11-30-refusal.sse"),
        Kind::Refusal,
        None,
    ),
    (
        Dialect::Messages,
        "truncated",
        include_str!("../fixtures/anthropic-messages-2026-11-30-truncated.sse"),
        Kind::Truncated,
        None,
    ),
    (
        Dialect::Messages,
        "arguments-invalid",
        include_str!("../fixtures/anthropic-messages-2026-11-30-arguments-invalid.sse"),
        Kind::InvalidContract,
        None,
    ),
    (
        Dialect::Messages,
        "arguments-split",
        include_str!("../fixtures/anthropic-messages-2026-11-30-arguments-split.sse"),
        Kind::InvalidContract,
        None,
    ),
    (
        Dialect::Messages,
        "model-ignored",
        include_str!("../fixtures/anthropic-messages-2026-11-30-model-ignored.sse"),
        Kind::Complete("Héllo"),
        Some("other-model"),
    ),
];

// T-F012-005 / AC-F012-005 / REQ-MODEL-005 : fixtures fournisseurs versionnées et limites
// exactes. Chaque fixture traverse le vrai transport ; les classes restent distinctes, l'empreinte
// du reçu est celle du document de résultat, et il n'y a qu'un POST. Une sonde de texte ne déclare
// aucun contrat d'outil : une proposition d'outil y est un contrat invalide, jamais un succès.
#[tokio::test]
async fn t_f012_005_versioned_provider_fixtures_stay_distinct_through_the_transports() -> TestResult
{
    let tls = TlsFixture::new()?;
    for (dialect, name, body, kind, reported) in CORPUS {
        let (capture, answer) = exchange(dialect, &tls, "200 OK", SSE, body).await?;
        let receipt = answer.receipt?;
        assert_eq!(
            receipt.state,
            ActionState::ObservedSuccess,
            "{dialect:?} {name}"
        );
        let document = answer.outcome?.ok_or("document de résultat attendu")?;
        assert_eq!(
            receipt.output_digest,
            Some(canonical_sha256(&document)?),
            "{dialect:?} {name} : le reçu porte l'empreinte du document de résultat"
        );
        assert_kind(&document, kind)?;
        assert_divergence(answer.divergence?.as_ref(), reported)?;
        assert!(answer.refusal?.is_none(), "{dialect:?} {name}");
        assert_sent_once(&capture, dialect);
    }
    Ok(())
}

/// Ce que le vrai exécuteur rend d'un échange, ramené à un document de résultat.
struct Answer {
    receipt: Result<ActionReceipt, ActionBrokerError>,
    outcome: Result<Option<Value>, TransportError>,
    rate_limited: Result<Option<RateLimited>, TransportError>,
    refusal: Result<Option<RefusedByProvider>, TransportError>,
    divergence: Result<Option<ModelDivergence>, TransportError>,
    dispatches: Vec<DispatchId>,
}

fn authority(dialect: Dialect, secret: &SecretRef) -> EffectiveAuthority {
    compute_effective_authority(
        None,
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: "fixture".into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::ModelDispatch])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([dialect.verb().to_owned()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(Vec::new()),
            allowed_network_hosts: Some(BTreeSet::from(["localhost".to_owned()])),
            allowed_secret_refs: Some(BTreeSet::from([secret.as_opaque_str().to_owned()])),
            model_policy: ModelPolicy::AllowedBounded,
            data_locality: DataLocality::ApprovedRemote,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Global,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    )
}

fn intent(
    dialect: Dialect,
    payload_digest: Sha256Digest,
    port: u16,
    fence: LineageFence,
    authority: &EffectiveAuthority,
    secret: &SecretRef,
) -> TestResult<ActionIntent> {
    Ok(ActionIntent {
        action_id: ACTION,
        subject: unleash_action_broker::ActionSubject::new_control_plane(
            ActorId::new("fixture")?,
            "fixture-receipt".into(),
        )?,
        project_id: None,
        verb: dialect.verb().into(),
        resource_refs: vec![
            NormalizedResourceRef::ModelTarget {
                provider: dialect.provider().into(),
                model_id: MODEL.into(),
                locality: DataLocality::ApprovedRemote,
            },
            NormalizedResourceRef::NetworkEndpoint {
                host: "localhost".into(),
                port: Some(port),
                is_private_or_loopback: true,
            },
        ],
        payload_digest,
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::ModelDispatch,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: fence,
        action_deadline: DEADLINE,
        isolation_requirements: IsolationRequirements::from_authority(authority),
        secret_refs: vec![secret.clone()],
        provenance: ActionProvenance::EngineInternal,
    })
}

async fn authorize(
    fixture: &BrokerFixture,
    intent: ActionIntent,
    authority: &EffectiveAuthority,
) -> TestResult<AuthorizationDecision> {
    match fixture.broker.authorize_action(intent, authority).await? {
        AuthorizationOutcome::Authorized(decision) => Ok(decision),
        AuthorizationOutcome::ApprovalRequired { .. } => Err("approbation inattendue".into()),
    }
}

fn committed_dispatches(fixture: &BrokerFixture) -> Vec<DispatchId> {
    fixture
        .broker
        .audit_events()
        .into_iter()
        .filter_map(|event| match event {
            BrokerAuditEvent::ActionDispatchCommitted {
                action_id,
                dispatch_id,
                ..
            } if action_id == ACTION => Some(dispatch_id),
            _ => None,
        })
        .collect()
}

/// Un échange au plus, par le vrai transport du dialecte, derrière le courtier de fixture.
async fn run(dialect: Dialect, tls: &TlsFixture, port: u16) -> TestResult<Answer> {
    let fixture = BrokerFixture::new()?;
    let authority = authority(dialect, &fixture.secret);
    let endpoint = format!("https://localhost:{port}{}", dialect.path());
    let bound = |digest: Sha256Digest| {
        intent(
            dialect,
            digest,
            port,
            fixture.fence,
            &authority,
            &fixture.secret,
        )
    };
    let mut answer = match dialect {
        Dialect::Responses => {
            let request = FrozenRequest::new(&endpoint, MODEL, INPUT, profile()?, fixture_ref()?)?;
            let intent = bound(request.payload_digest()?)?;
            let decision = authorize(&fixture, intent, &authority).await?;
            let execution = execute_responses(
                request,
                dispatch!(fixture, authority, decision),
                Some(tls.ca.clone()),
            )
            .await?;
            let outcome = execution.outcome;
            let outcome = outcome.map(|value| value.as_ref().map(responses_value));
            Answer {
                receipt: execution.receipt,
                outcome,
                rate_limited: execution.rate_limited,
                refusal: execution.refusal,
                divergence: execution.divergence,
                dispatches: Vec::new(),
            }
        }
        Dialect::Messages => {
            let request =
                MessagesRequest::new(&endpoint, MODEL, INPUT, profile()?, fixture_ref()?)?;
            let intent = bound(request.payload_digest()?)?;
            let decision = authorize(&fixture, intent, &authority).await?;
            let execution = execute_messages(
                request,
                dispatch!(fixture, authority, decision),
                Some(tls.ca.clone()),
            )
            .await?;
            let outcome = execution.outcome;
            let outcome = outcome.map(|value| value.as_ref().map(messages_value));
            Answer {
                receipt: execution.receipt,
                outcome,
                rate_limited: execution.rate_limited,
                refusal: execution.refusal,
                divergence: execution.divergence,
                dispatches: Vec::new(),
            }
        }
    };
    answer.dispatches = committed_dispatches(&fixture);
    Ok(answer)
}

/// Un serveur TLS de boucle, une réponse, un échange au plus.
async fn exchange(
    dialect: Dialect,
    tls: &TlsFixture,
    status: &str,
    headers: &str,
    body: &str,
) -> TestResult<(Capture, Answer)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let worker = serve(
        listener,
        tls.server.clone(),
        response(status, headers, body, body.len()),
    );
    let answer = run(dialect, tls, port).await?;
    let capture = worker.await??;
    Ok((capture, answer))
}

fn single_dispatch(answer: &Answer) -> TestResult<DispatchId> {
    match answer.dispatches.as_slice() {
        [dispatch] => Ok(*dispatch),
        other => Err(format!("{other:?} : un seul dispatch est attendu").into()),
    }
}

fn assert_sent_once(capture: &Capture, dialect: Dialect) {
    let expected = format!("POST {} HTTP/1.1\r\n", dialect.path());
    assert!(
        capture.request.starts_with(expected.as_bytes()),
        "{dialect:?} : requête non reçue"
    );
    assert!(!capture.second_socket, "{dialect:?} : second POST interdit");
}

fn refusal_body(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::Responses => include_str!("../fixtures/openai-error-2026-11-30.json"),
        Dialect::Messages => include_str!("../fixtures/anthropic-error-2026-11-30.json"),
    }
}

fn assert_divergence(actual: Option<&ModelDivergence>, expected: Option<&str>) -> TestResult {
    match (actual, expected) {
        (None, None) => Ok(()),
        (Some(pair), Some(reported)) => {
            assert_eq!(pair.requested(), MODEL);
            assert_eq!(pair.reported(), reported);
            Ok(())
        }
        (actual, expected) => Err(format!("divergence {actual:?}, attendue {expected:?}").into()),
    }
}

// T-F012-012 / AC-F012-012 / REQ-MODEL-012 REQ-MODEL-007 : un refus que le fournisseur énonce
// avant toute génération est un échec certain et motivé, pour les deux dialectes. Il n'est ni une
// issue inconnue ni un succès, et il n'y a jamais de second POST.
#[tokio::test]
async fn t_f012_012_authentication_access_and_model_refusals_are_certain_failures() -> TestResult {
    let tls = TlsFixture::new()?;
    for dialect in Dialect::ALL {
        for (code, phrase, refusal) in [
            (400, "Bad Request", ProviderRefusal::RequestRejected),
            (401, "Unauthorized", ProviderRefusal::AuthenticationRefused),
            (403, "Forbidden", ProviderRefusal::AccessRefused),
            (404, "Not Found", ProviderRefusal::ModelUnavailable),
            (413, "Payload Too Large", ProviderRefusal::RequestRejected),
            (
                415,
                "Unsupported Media Type",
                ProviderRefusal::RequestRejected,
            ),
            (
                422,
                "Unprocessable Entity",
                ProviderRefusal::RequestRejected,
            ),
        ] {
            let status = format!("{code} {phrase}");
            let (capture, answer) =
                exchange(dialect, &tls, &status, JSON, refusal_body(dialect)).await?;
            let dispatch = single_dispatch(&answer)?;
            assert!(
                matches!(
                    &answer.receipt,
                    Err(ActionBrokerError::ContractViolation { reason, .. })
                        if reason == refusal.reason()
                ),
                "{dialect:?} {code} : reçu {:?}",
                answer.receipt
            );
            assert_eq!(
                answer.refusal?,
                Some(RefusedByProvider {
                    action_id: ACTION,
                    dispatch_id: dispatch,
                    status: code,
                    refusal,
                })
            );
            assert!(
                answer.outcome?.is_none(),
                "{dialect:?} {code} : aucun résultat n'accompagne un refus"
            );
            assert!(answer.rate_limited?.is_none());
            assert!(answer.divergence?.is_none());
            assert_sent_once(&capture, dialect);
        }
    }
    Ok(())
}

// T-F012-007 / AC-F012-007 / REQ-MODEL-007 : après envoi, tout ce qui n'est pas un refus énoncé
// n'établit rien. Une panne de disponibilité, un délai, un conflit et tout statut hors de la
// liste arbitrée laissent l'issue inconnue ; elle n'est jamais un succès ni un refus certain.
#[tokio::test]
async fn t_f012_007_every_other_status_after_sending_remains_unknown() -> TestResult {
    let tls = TlsFixture::new()?;
    for dialect in Dialect::ALL {
        for (code, phrase) in [
            (405, "Method Not Allowed"),
            (408, "Request Timeout"),
            (409, "Conflict"),
            (410, "Gone"),
            (500, "Internal Server Error"),
            (502, "Bad Gateway"),
            (503, "Service Unavailable"),
        ] {
            let status = format!("{code} {phrase}");
            let (capture, answer) = exchange(dialect, &tls, &status, "", "").await?;
            assert!(
                matches!(
                    answer.receipt,
                    Err(ActionBrokerError::OutcomeUnknown { .. })
                ),
                "{dialect:?} {code}"
            );
            assert!(answer.refusal?.is_none(), "{dialect:?} {code}");
            assert!(answer.outcome?.is_none(), "{dialect:?} {code}");
            assert!(answer.rate_limited?.is_none(), "{dialect:?} {code}");
            assert!(answer.divergence?.is_none(), "{dialect:?} {code}");
            assert_sent_once(&capture, dialect);
        }
    }
    Ok(())
}

// T-F012-007 / AC-F012-007 / REQ-MODEL-007 REQ-MODEL-012 : le classement d'un statut est fermé.
#[test]
fn t_f012_007_provider_status_classification_is_closed() {
    use ProviderAnswer::{Accepted, Refused, Undecided};
    for status in [200_u16, 201, 204, 299] {
        assert_eq!(classify_provider_answer(status), Accepted, "{status}");
    }
    for (status, refusal) in [
        (400_u16, ProviderRefusal::RequestRejected),
        (401, ProviderRefusal::AuthenticationRefused),
        (403, ProviderRefusal::AccessRefused),
        (404, ProviderRefusal::ModelUnavailable),
        (413, ProviderRefusal::RequestRejected),
        (415, ProviderRefusal::RequestRejected),
        (422, ProviderRefusal::RequestRejected),
    ] {
        assert_eq!(
            classify_provider_answer(status),
            Refused { refusal, status }
        );
    }
    for status in [
        100_u16, 199, 300, 301, 399, 405, 408, 409, 410, 423, 429, 500, 503, 599,
    ] {
        assert_eq!(classify_provider_answer(status), Undecided, "{status}");
    }
    let reasons = [
        ProviderRefusal::AuthenticationRefused,
        ProviderRefusal::AccessRefused,
        ProviderRefusal::ModelUnavailable,
        ProviderRefusal::RequestRejected,
    ]
    .map(ProviderRefusal::reason);
    assert_eq!(
        reasons,
        [
            "provider_authentication_refused",
            "provider_access_refused",
            "provider_model_unavailable",
            "provider_request_rejected",
        ]
    );
    assert_eq!(
        reasons.iter().copied().collect::<BTreeSet<_>>().len(),
        4,
        "un reçu ne peut pas confondre deux motifs"
    );
}

// T-F012-003 / AC-F012-003 / REQ-MODEL-003 REQ-MODEL-017 : la divergence est la paire exacte
// (demandé, rapporté). Ni l'absence de modèle rapporté ni l'identité n'en fabriquent une.
#[test]
fn t_f012_003_model_divergence_is_the_exact_pair_and_nothing_else() -> TestResult {
    assert_eq!(ModelDivergence::between("requested", None), None);
    assert_eq!(
        ModelDivergence::between("requested", Some("requested")),
        None
    );
    let Some(pair) = ModelDivergence::between("requested", Some("reported")) else {
        return Err("divergence attendue".into());
    };
    assert_eq!(pair.requested(), "requested");
    assert_eq!(pair.reported(), "reported");
    Ok(())
}

// T-F012-003 / AC-F012-003 / REQ-MODEL-003 : un fournisseur qui accepte le champ `model` mais
// sert un autre modèle est signalé par la paire exacte. L'échange reste terminé : aucune
// politique ne transforme ce signal en échec dans cette tranche.
#[tokio::test]
async fn t_f012_003_model_reported_by_the_provider_is_observed_with_its_divergence() -> TestResult {
    let tls = TlsFixture::new()?;
    for (dialect, nominal, ignored) in [
        (
            Dialect::Responses,
            include_str!("../fixtures/openai-responses-2026-11-18-text.sse"),
            include_str!("../fixtures/openai-responses-2026-11-30-model-ignored.sse"),
        ),
        (
            Dialect::Messages,
            include_str!("../fixtures/anthropic-messages-2026-11-18-text.sse"),
            include_str!("../fixtures/anthropic-messages-2026-11-30-model-ignored.sse"),
        ),
    ] {
        let (_, served) = exchange(dialect, &tls, "200 OK", SSE, nominal).await?;
        assert_eq!(served.receipt?.state, ActionState::ObservedSuccess);
        assert_eq!(
            served.divergence?, None,
            "{dialect:?} : le modèle rapporté est celui demandé"
        );
        let (_, served) = exchange(dialect, &tls, "200 OK", SSE, ignored).await?;
        assert_eq!(
            served.receipt?.state,
            ActionState::ObservedSuccess,
            "{dialect:?} : un signal, pas un échec"
        );
        assert_divergence(served.divergence?.as_ref(), Some("other-model"))?;
        assert!(served.refusal?.is_none());
        assert!(served.rate_limited?.is_none());
    }
    Ok(())
}

// T-F012-003 / AC-F012-003 / REQ-MODEL-003 REQ-MODEL-017 : un modèle rapporté vide, blanc,
// contenant un caractère de contrôle ou dépassant la borne (256 octets) échoue fermé dans les
// deux dialectes ; la borne exacte (256 octets) reste acceptée.
#[test]
fn t_f012_003_reported_model_validation_enforces_bounds_and_control_chars() -> TestResult {
    let responses = include_str!("../fixtures/openai-responses-2026-11-18-text.sse");
    let messages = include_str!("../fixtures/anthropic-messages-2026-11-18-text.sse");
    let exact = "m".repeat(MAX_MODEL_NAME);
    let exact_json = json!(&exact).to_string();

    let responses_exact = responses.replace("\"fixture-model\"", &exact_json);
    let mut stream = OpenAiStream::new(BTreeMap::new())?;
    stream.push(responses_exact.as_bytes())?;
    assert!(stream.finish()?.is_some());
    assert_eq!(stream.reported_model(), Some(exact.as_str()));

    let messages_exact = messages.replace("\"fixture-model\"", &exact_json);
    let mut stream = AnthropicStream::new(BTreeMap::new())?;
    stream.push(messages_exact.as_bytes())?;
    assert!(stream.finish()?.is_some());
    assert_eq!(stream.reported_model(), Some(exact.as_str()));

    let too_long = "m".repeat(MAX_MODEL_NAME + 1);
    let cases = ["", "   ", "a\nb", "a\0b", "a\x1bb", too_long.as_str()];
    for invalid in cases {
        let encoded = json!(invalid).to_string();
        let body = responses.replace("\"fixture-model\"", &encoded);
        let mut stream = OpenAiStream::new(BTreeMap::new())?;
        assert_eq!(stream.push(body.as_bytes()), Err(StreamError::InvalidEvent));
        assert_eq!(stream.reported_model(), None);
        assert_eq!(stream.finish(), Err(StreamError::InvalidEvent));

        let body = messages.replace("\"fixture-model\"", &encoded);
        let mut stream = AnthropicStream::new(BTreeMap::new())?;
        assert_eq!(stream.push(body.as_bytes()), Err(StreamError::InvalidEvent));
        assert_eq!(stream.reported_model(), None);
        assert_eq!(stream.finish(), Err(StreamError::InvalidEvent));
    }
    Ok(())
}

fn divergent_model_cases() -> [(Dialect, &'static str, String); 4] {
    let responses = include_str!("../fixtures/openai-responses-2026-11-18-text.sse");
    let completed = responses.replacen("fixture-model", "other-model", 1);
    let in_progress = responses.replacen(
        r#""sequence_number":1,"response":{"id":"resp_1","#,
        r#""sequence_number":1,"response":{"id":"resp_1","model":"other-model","#,
        1,
    );
    let incomplete_base = include_str!("../fixtures/openai-responses-2026-11-18-incomplete.sse");
    let incomplete = incomplete_base
        .replacen(
            r#""sequence_number":0,"response":{"id":"resp_1","#,
            r#""sequence_number":0,"response":{"id":"resp_1","model":"fixture-model","#,
            1,
        )
        .replacen(
            r#""sequence_number":2,"response":{"id":"resp_1","#,
            r#""sequence_number":2,"response":{"id":"resp_1","model":"other-model","#,
            1,
        );
    let messages = include_str!("../fixtures/anthropic-messages-2026-11-18-text.sse");
    let second_start = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_2\",\"type\":\"message\",",
        "\"role\":\"assistant\",\"content\":[],\"model\":\"other-model\",",
        "\"stop_reason\":null,\"stop_sequence\":null,",
        "\"usage\":{\"input_tokens\":0,\"output_tokens\":1}}}\n\n",
    );
    let two_starts = messages.replacen(
        "event: content_block_start",
        &format!("{second_start}event: content_block_start"),
        1,
    );
    [
        (Dialect::Responses, "completed", completed),
        (Dialect::Responses, "in_progress", in_progress),
        (Dialect::Responses, "incomplete", incomplete),
        (Dialect::Messages, "second_message_start", two_starts),
    ]
}

// T-F012-003 / AC-F012-003 / REQ-MODEL-003 REQ-MODEL-017 : une réponse qui nomme deux modèles
// différents (`completed`, `in_progress`, `incomplete`) ou un second `message_start` échoue fermé
// et efface le premier nom avant tout résultat.
#[test]
fn t_f012_003_two_reported_models_in_one_answer_fail_closed() -> TestResult {
    for (dialect, case, body) in divergent_model_cases() {
        assert!(body.contains("fixture-model"), "{case}");
        assert!(body.contains("other-model"), "{case}");
        match dialect {
            Dialect::Responses => {
                let mut stream = OpenAiStream::new(BTreeMap::new())?;
                assert_eq!(
                    stream.push(body.as_bytes()),
                    Err(StreamError::InvalidEvent),
                    "{case}"
                );
                assert_eq!(stream.reported_model(), None, "{case}");
                assert_eq!(stream.finish(), Err(StreamError::InvalidEvent), "{case}");
            }
            Dialect::Messages => {
                let mut stream = AnthropicStream::new(BTreeMap::new())?;
                assert_eq!(
                    stream.push(body.as_bytes()),
                    Err(StreamError::InvalidEvent),
                    "{case}"
                );
                assert_eq!(stream.reported_model(), None, "{case}");
                assert_eq!(stream.finish(), Err(StreamError::InvalidEvent), "{case}");
            }
        }
    }
    let nominal = include_str!("../fixtures/openai-responses-2026-11-18-text.sse");
    let mut stream = OpenAiStream::new(BTreeMap::new())?;
    stream.push(nominal.as_bytes())?;
    assert!(stream.finish()?.is_some());
    assert_eq!(stream.reported_model(), Some(MODEL));

    let nominal = include_str!("../fixtures/anthropic-messages-2026-11-18-text.sse");
    let mut stream = AnthropicStream::new(BTreeMap::new())?;
    stream.push(nominal.as_bytes())?;
    assert!(stream.finish()?.is_some());
    assert_eq!(stream.reported_model(), Some(MODEL));
    Ok(())
}

// T-F012-003 / AC-F012-003 / REQ-MODEL-003 REQ-MODEL-017 : sur le transport TLS, une réponse
// portant deux modèles divergents ou un second `message_start` reste `OutcomeUnknown`, sans
// résultat ni divergence, et n'entraîne jamais de second POST.
#[tokio::test]
async fn t_f012_003_inconsistent_reported_models_stay_unknown_over_tls() -> TestResult {
    let tls = TlsFixture::new()?;
    for (dialect, case, body) in divergent_model_cases() {
        let (capture, answer) = exchange(dialect, &tls, "200 OK", SSE, &body).await?;
        assert!(
            matches!(
                answer.receipt,
                Err(ActionBrokerError::OutcomeUnknown { .. })
            ),
            "{dialect:?} {case}"
        );
        assert!(answer.outcome?.is_none(), "{dialect:?} {case}");
        assert!(answer.divergence?.is_none(), "{dialect:?} {case}");
        assert!(answer.refusal?.is_none(), "{dialect:?} {case}");
        assert!(answer.rate_limited?.is_none(), "{dialect:?} {case}");
        assert_sent_once(&capture, dialect);
    }
    Ok(())
}

fn weather_contract() -> BTreeMap<String, Value> {
    BTreeMap::from([(
        "weather".to_owned(),
        json!({"type":"object","required":["city"],"properties":{"city":{"type":"string"}}}),
    )])
}

/// La proposition unique attendue d'un flux d'arguments, jamais une de plus.
fn single_weather_proposal(proposals: &[ToolProposal]) -> TestResult<()> {
    match proposals {
        [tool] if tool.name == "weather" && tool.arguments == json!({"city":"Paris"}) => Ok(()),
        other => Err(format!("{other:?} : une seule proposition `weather` attendue").into()),
    }
}

// T-F012-004 / AC-F012-004 / REQ-MODEL-004 : flux découpé au milieu d'une chaîne JSON. Aucun
// outil n'est proposé sur un fragment : un préfixe seul échoue (`Interrupted`, zéro outil proposé),
// toute coupure livre la même proposition unique une fois la réponse valide, et un fragment
// terminal dupliqué est refusé sur les deux dialectes.
#[test]
fn t_f012_004_arguments_cut_inside_a_json_string_propose_once_after_the_valid_answer() -> TestResult
{
    let responses = include_str!("../fixtures/openai-responses-2026-11-30-arguments-split.sse");
    let messages = include_str!("../fixtures/anthropic-messages-2026-11-30-arguments-split.sse");
    for cut in 1..responses.len() {
        let (head, tail) = responses.split_at(cut);
        let mut prefix = OpenAiStream::new(weather_contract())?;
        prefix.push(head.as_bytes())?;
        assert_eq!(prefix.finish(), Err(StreamError::Interrupted));

        let mut stream = OpenAiStream::new(weather_contract())?;
        stream.push(head.as_bytes())?;
        stream.push(tail.as_bytes())?;
        let outcome = stream.finish()?.ok_or("résultat Responses attendu")?;
        assert_eq!(stream.finish()?, None);
        let OpenAiOutcome::Success { tools, .. } = &outcome else {
            return Err(format!("succès Responses attendu : {outcome:?}").into());
        };
        single_weather_proposal(tools)?;
    }
    for cut in 1..messages.len() {
        let (head, tail) = messages.split_at(cut);
        let mut prefix = AnthropicStream::new(weather_contract())?;
        prefix.push(head.as_bytes())?;
        assert_eq!(prefix.finish(), Err(StreamError::Interrupted));

        let mut stream = AnthropicStream::new(weather_contract())?;
        stream.push(head.as_bytes())?;
        stream.push(tail.as_bytes())?;
        let outcome = stream.finish()?.ok_or("résultat Messages attendu")?;
        assert_eq!(stream.finish()?, None);
        let AnthropicOutcome::Success {
            tools,
            stop: StopReason::ToolUse,
            ..
        } = &outcome
        else {
            return Err(format!("succès Messages attendu : {outcome:?}").into());
        };
        single_weather_proposal(tools)?;
    }

    let start = responses
        .find("event: response.completed")
        .ok_or("événement terminal Responses absent")?;
    let duplicated = responses.get(start..).ok_or("fragment terminal absent")?;
    let mut stream = OpenAiStream::new(weather_contract())?;
    stream.push(responses.as_bytes())?;
    assert!(stream.finish()?.is_some());
    assert_eq!(stream.finish()?, None);
    assert_eq!(
        stream.push(duplicated.as_bytes()),
        Err(StreamError::InvalidEvent)
    );
    assert_eq!(stream.finish(), Err(StreamError::InvalidEvent));
    let doubled = format!("{responses}{duplicated}");
    let mut stream = OpenAiStream::new(weather_contract())?;
    assert_eq!(
        stream.push(doubled.as_bytes()),
        Err(StreamError::InvalidEvent)
    );
    assert_eq!(stream.finish(), Err(StreamError::InvalidEvent));

    let start = messages
        .find("event: message_stop")
        .ok_or("événement terminal Messages absent")?;
    let duplicated = messages.get(start..).ok_or("fragment terminal absent")?;
    let mut stream = AnthropicStream::new(weather_contract())?;
    stream.push(messages.as_bytes())?;
    assert!(stream.finish()?.is_some());
    assert_eq!(stream.finish()?, None);
    assert_eq!(
        stream.push(duplicated.as_bytes()),
        Err(StreamError::InvalidEvent)
    );
    assert_eq!(stream.finish(), Err(StreamError::InvalidEvent));
    let doubled = format!("{messages}{duplicated}");
    let mut stream = AnthropicStream::new(weather_contract())?;
    assert_eq!(
        stream.push(doubled.as_bytes()),
        Err(StreamError::InvalidEvent)
    );
    assert_eq!(stream.finish(), Err(StreamError::InvalidEvent));
    Ok(())
}

// T-F012-005 / AC-F012-005 / REQ-MODEL-005 : avec le contrat `weather` présent, les arguments
// JSON malformés de `arguments-invalid.sse` produisent `InvalidSchema` (`invalid_contract`),
// tandis que `arguments-split.sse` produit `Success` sous le même contrat.
#[test]
fn t_f012_005_malformed_tool_arguments_yield_invalid_contract_with_contract() -> TestResult {
    let invalid = include_str!("../fixtures/anthropic-messages-2026-11-30-arguments-invalid.sse");
    let mut stream = AnthropicStream::new(weather_contract())?;
    stream.push(invalid.as_bytes())?;
    let outcome = stream.finish()?.ok_or("résultat Messages attendu")?;
    assert_eq!(
        outcome,
        AnthropicOutcome::InvalidSchema {
            usage: AnthropicUsage {
                input: Some(3),
                output: Some(7),
                cache_read: None,
                cache_creation: None,
            },
        }
    );
    assert_kind(&messages_value(&outcome), Kind::InvalidContract)?;
    assert_eq!(stream.reported_model(), Some(MODEL));

    let valid = include_str!("../fixtures/anthropic-messages-2026-11-30-arguments-split.sse");
    let mut stream = AnthropicStream::new(weather_contract())?;
    stream.push(valid.as_bytes())?;
    let outcome = stream.finish()?.ok_or("résultat Messages valide attendu")?;
    let AnthropicOutcome::Success {
        tools,
        stop: StopReason::ToolUse,
        ..
    } = &outcome
    else {
        return Err(format!("succès Messages attendu : {outcome:?}").into());
    };
    single_weather_proposal(tools)?;
    Ok(())
}
