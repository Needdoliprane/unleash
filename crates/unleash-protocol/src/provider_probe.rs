// SPDX-License-Identifier: Apache-2.0
//! Forme IPC de `TestProviderProfile` (F012), sans autorisation ni admission implicite.

use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, AuthorizationEvaluationId, DataLocality, MicrosAmount, Sha256Digest, TimestampMs,
};

use crate::provider_profile::{ProviderDialect, ProviderDialectKind};
use crate::{ProtocolError, canonical_sha256, parse_json_value_strict};

// IPC/JCS : au-delà, les clients JavaScript ne préservent plus chaque entier.
const MAX_EXACT_JSON_INTEGER: u64 = 9_007_199_254_740_991;
// Borne du corps admis d'un probe de génération Ollama.
const MAX_PREPARATION_BODY_BYTES: usize = 65_536;

/// Coordonnées internes du placement retenu par le writer pour une admission Ollama.
/// Ce type n'est ni un DTO IPC ni une autorisation de transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OllamaChatPlacement {
    /// URL canonique vérifiée dans le profil et la preuve.
    pub endpoint: String,
    /// Boot dans lequel le writer a admis le processus.
    pub boot_identity: String,
    /// PID issu de la preuve de placement.
    pub process_id: u32,
    /// Identité OS de démarrage du processus.
    pub process_start_identity: String,
    /// Empreinte de l'objet de preuve de placement.
    pub evidence_digest: Sha256Digest,
    /// Empreinte du fait durable d'admission, bail et réservation compris.
    pub admission_digest: Sha256Digest,
    /// Première échéance du contexte, du placement et du bail.
    pub valid_until_ms: TimestampMs,
}

/// Maximum decoded response size for the Ollama v1 chat transport.
pub const OLLAMA_CHAT_MAX_RESPONSE_BYTES: usize = 1_048_576;

/// Exact native request fields shared by the writer and the transport.
pub struct OllamaChatRequestBinding<'a> {
    /// Canonical native URL.
    pub endpoint: &'a str,
    /// Logical provider profile identifier.
    pub profile_id: &'a str,
    /// Exact version of the selected profile.
    pub profile_version: u64,
    /// Digest of the immutable profile configuration.
    pub profile_digest: Sha256Digest,
    /// Connection timeout in milliseconds.
    pub connect_ms: u64,
    /// Exchange timeout in milliseconds.
    pub total_ms: u64,
    /// Digest of the exact native request body.
    pub body_digest: Sha256Digest,
}

impl OllamaChatRequestBinding<'_> {
    /// Digest of the native POST before binding it to the owned peer and admission.
    ///
    /// # Errors
    /// Fails if the binding cannot be canonicalized.
    pub fn digest(&self) -> Result<Sha256Digest, ProtocolError> {
        canonical_sha256(&json!({
            "schema":"unleash.ollama_chat.v1","method":"POST","endpoint":self.endpoint,
            "profile_id":self.profile_id,"profile_version":self.profile_version,"profile_digest":self.profile_digest,
            "connect_timeout_ms":self.connect_ms,"timeout_ms":self.total_ms,
            "body_digest":self.body_digest,"response_max_bytes":OLLAMA_CHAT_MAX_RESPONSE_BYTES,
            "accept":"application/x-ndjson","retries":0,
        }))
    }
}

/// Bind a native request to the numeric loopback socket and its process identity.
///
/// # Errors
/// Fails if the process identity or request binding cannot be canonicalized.
pub fn owned_loopback_request_digest<T: Serialize>(
    request: Sha256Digest,
    endpoint: SocketAddr,
    identity: &T,
) -> Result<Sha256Digest, ProtocolError> {
    let identity = serde_json::to_value(identity)?;
    canonical_sha256(&json!({
        "schema": "unleash.owned_loopback_request.v1",
        "transport_request_digest": request,
        "endpoint": endpoint,
        "process_identity": identity,
    }))
}

/// Bind the exact owned Ollama request to its durable admission and placement.
///
/// # Errors
/// Fails if the admission binding cannot be canonicalized.
pub fn admitted_ollama_chat_digest(
    owned_request: Sha256Digest,
    placement: &OllamaChatPlacement,
) -> Result<Sha256Digest, ProtocolError> {
    canonical_sha256(&json!({
        "schema": "unleash.admitted_ollama_chat.v1",
        "transport_request_digest": owned_request,
        "admission_digest": placement.admission_digest,
        "placement_digest": placement.evidence_digest,
        "valid_until_ms": placement.valid_until_ms,
    }))
}

/// Maximum decoded response size for one remote generation probe.
pub const REMOTE_PROBE_MAX_RESPONSE_BYTES: usize = 1_048_576;

/// Motif local d'une issue inconnue d'une sonde distante : l'effet reste à réconcilier.
pub const REMOTE_PROBE_OUTCOME_UNKNOWN: &str = "remote_probe_outcome_unknown";

/// Motif local d'un refus sans effet : le permis du dispatch n'a pas été pris avant l'échange.
pub const REMOTE_PROBE_PERMIT_UNAVAILABLE: &str = "remote_probe_permit_unavailable";

/// Motif d'une limitation HTTP 429 lors d'un échange de sonde distante (F012-R02) :
/// aucune reprise implicite n'est effectuée ici et l'issue reste à réconcilier.
pub const REMOTE_PROBE_RATE_LIMITED_UNMAPPED: &str = "provider_rate_limited_unmapped";

/// Motif terminal d'une limitation HTTP 429 après épuisement des reprises bornées ou délai > 300 s.
pub const REMOTE_PROBE_RATE_LIMITED: &str = "provider_rate_limited";

/// Motifs fermés de refus fournisseur avant génération (`401`/`403`/`404`/`400`/`413`/`415`/`422`).
pub const REMOTE_PROBE_REFUSAL_REASONS: [&str; 4] = [
    "provider_authentication_refused",
    "provider_access_refused",
    "provider_model_unavailable",
    "provider_request_rejected",
];

/// Indique si un motif appartient au jeu fermé des refus fournisseur certains avant génération.
#[must_use]
pub fn is_remote_probe_refusal_reason(reason: &str) -> bool {
    REMOTE_PROBE_REFUSAL_REASONS.contains(&reason)
}

/// Indique si un motif ferme un échec terminal sans effet d'une sonde distante (refus ou 429 épuisé).
#[must_use]
pub fn is_remote_probe_terminal_failure_reason(reason: &str) -> bool {
    is_remote_probe_refusal_reason(reason) || reason == REMOTE_PROBE_RATE_LIMITED
}

/// Issue sémantique terminale fermée d'une sonde de génération achevée (F012-R04).
///
/// Un flux `2xx` complet, un refus sémantique `2xx`, une troncature et un contrat invalide
/// restent distincts dans toute observation et projection durable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeTerminalKind {
    /// Génération terminée normalement avec contenu ou appels valides.
    Complete,
    /// Refus sémantique explicite exprimé dans un flux `2xx`.
    Refusal,
    /// Sortie interrompue par une limite fournisseur (`length`/`max_tokens`).
    Truncated,
    /// Contrat d'appel outil ou schéma de sortie invalide.
    InvalidContract,
}

/// Dialecte qualifié pour un placement distant approuvé (REQ-MODEL-015).
///
/// Tout autre dialecte, ou toute autre version, n'a pas de transport distant qualifié : une sonde
/// qui le déclare reste en attente de placement et ne reçoit aucun contexte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteProbeDialect {
    /// `OpenAI` Responses, version 1.
    OpenaiResponses,
    /// Anthropic Messages, version 1.
    AnthropicMessages,
    /// `OpenAI`-compatible Chat Completions, version 1 (vLLM, `SGLang`, TGI, `LiteLLM`, `OpenRouter`,
    /// Mistral, etc. — ADR-28).
    OpenaiChatCompletions,
    /// Google Gemini natif (`:streamGenerateContent?alt=sse`, ADR-28).
    GoogleGeminiNative,
}

impl RemoteProbeDialect {
    /// Dialecte qualifié correspondant à la déclaration d'un profil, s'il en existe un.
    #[must_use]
    pub fn qualified(dialect: &ProviderDialect) -> Option<Self> {
        match (dialect.kind, dialect.version) {
            (ProviderDialectKind::OpenaiResponses, 1) => Some(Self::OpenaiResponses),
            (ProviderDialectKind::AnthropicMessages, 1) => Some(Self::AnthropicMessages),
            (ProviderDialectKind::OpenaiChatCompletions, 1) => Some(Self::OpenaiChatCompletions),
            (ProviderDialectKind::GoogleGeminiNative, 1) => Some(Self::GoogleGeminiNative),
            _ => None,
        }
    }

    /// Nom canonique du dialecte, tel qu'il figure dans les preuves.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::OpenaiResponses => "openai_responses",
            Self::AnthropicMessages => "anthropic_messages",
            Self::OpenaiChatCompletions => "openai_chat_completions",
            Self::GoogleGeminiNative => "google_gemini_native",
        }
    }

    /// Chemin natif de la route de génération, sous le préfixe `/v1` ou `/v1beta`.
    #[must_use]
    pub const fn route(self) -> &'static str {
        match self {
            Self::OpenaiResponses => "/v1/responses",
            Self::AnthropicMessages => "/v1/messages",
            Self::OpenaiChatCompletions => "/v1/chat/completions",
            Self::GoogleGeminiNative => "/v1beta/models",
        }
    }

    /// Adaptateur du dispatch de courtier qui exécute ce dialecte.
    #[must_use]
    pub const fn adapter_id(self) -> &'static str {
        match self {
            Self::OpenaiResponses => "unleash-openai-responses",
            Self::AnthropicMessages => "unleash-anthropic-messages",
            Self::OpenaiChatCompletions => "unleash-openai-chat-completions",
            Self::GoogleGeminiNative => "unleash-google-gemini-native",
        }
    }
}

/// Construit le corps natif exact d'une sonde de génération distante pour un tour synthétique.
///
/// La préparation persistée et le transport canonisent ce même document avant de calculer leur
/// empreinte. Aucun historique, outil ni identifiant de continuation serveur n'y figure.
#[must_use]
pub fn remote_probe_body(
    dialect: RemoteProbeDialect,
    model: &str,
    prompt: &str,
    output_tokens: u64,
) -> Value {
    remote_probe_body_with_thinking(dialect, model, prompt, output_tokens, None)
}

/// Construit le corps natif exact d'une sonde de génération distante avec préférence optionnelle
/// `chat_template_kwargs.enable_thinking` (uniquement sur `OpenaiChatCompletions`).
///
/// Lorsque `enable_thinking` vaut `None`, la sortie est strictement identique à
/// [`remote_probe_body`].
#[must_use]
pub fn remote_probe_body_with_thinking(
    dialect: RemoteProbeDialect,
    model: &str,
    prompt: &str,
    output_tokens: u64,
    enable_thinking: Option<bool>,
) -> Value {
    let mut body = match dialect {
        RemoteProbeDialect::OpenaiResponses => json!({
            "model":model,"input":prompt,"stream":true,"store":false,
            "max_output_tokens":output_tokens
        }),
        RemoteProbeDialect::AnthropicMessages => json!({
            "model":model,"messages":[{"role":"user","content":prompt}],
            "max_tokens":output_tokens,"stream":true
        }),
        RemoteProbeDialect::OpenaiChatCompletions => json!({
            "model":model,"messages":[{"role":"user","content":prompt}],
            "max_tokens":output_tokens,"stream":true,
            "stream_options":{"include_usage":true}
        }),
        RemoteProbeDialect::GoogleGeminiNative => json!({
            "contents":[{"role":"user","parts":[{"text":prompt}]}],
            "generationConfig":{"maxOutputTokens":output_tokens}
        }),
    };
    if dialect == RemoteProbeDialect::OpenaiChatCompletions
        && let Some(flag) = enable_thinking
        && let Some(obj) = body.as_object_mut()
    {
        obj.insert(
            "chat_template_kwargs".to_owned(),
            json!({ "enable_thinking": flag }),
        );
    }
    body
}

/// Compteurs rapportés par un fournisseur pour une sonde ; absents quand non rapportés.
///
/// Un compteur absent n'est jamais un zéro (REQ-MODEL-011). Les jetons de raisonnement sont un
/// détail de la sortie : ils ne sont jamais comptés deux fois au coût.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeUsage {
    /// Jetons d'entrée, hors catégories de cache.
    pub input: Option<u64>,
    /// Jetons d'entrée lus depuis un cache.
    pub cached_input: Option<u64>,
    /// Jetons écrits dans un cache.
    pub cache_write: Option<u64>,
    /// Jetons de sortie.
    pub output: Option<u64>,
    /// Jetons de sortie consacrés au raisonnement, quand le dialecte les rapporte.
    pub reasoning: Option<u64>,
}

/// Unité temporelle des durées natives rapportées par un fournisseur (F012-R05).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeDurationUnit {
    /// Nanosecondes telles que rapportées par Ollama `/api/chat`.
    Nanoseconds,
}

/// Compteurs temporels natifs optionnels rapportés par un fournisseur lors d'une sonde (F012-R05).
///
/// Une durée absente reste `None` ; un zéro explicite reste `Some(0)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeNativeDurations {
    /// Unité des compteurs présents.
    pub unit: ProbeDurationUnit,
    /// Durée totale de génération (`total_duration`).
    pub total_duration: Option<u64>,
    /// Temps de chargement du modèle (`load_duration`).
    pub load_duration: Option<u64>,
    /// Temps d'évaluation du prompt (`prompt_eval_duration`).
    pub prompt_eval_duration: Option<u64>,
    /// Temps de génération des jetons (`eval_duration`).
    pub eval_duration: Option<u64>,
}

/// Coordonnées internes du placement distant retenu par le writer pour une admission.
/// Ce type n'est ni un DTO IPC ni une autorisation de transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteProbePlacement {
    /// Route native canonique vérifiée dans le profil et la preuve.
    pub endpoint: String,
    /// Hôte autorisé de la destination.
    pub host: String,
    /// Port autorisé de la destination.
    pub port: u16,
    /// Empreinte de l'objet de preuve de placement.
    pub evidence_digest: Sha256Digest,
    /// Empreinte du fait durable d'admission, bail et réservation compris.
    pub admission_digest: Sha256Digest,
    /// Première échéance du contexte, du placement et du bail.
    pub valid_until_ms: TimestampMs,
}

/// Champs exacts de la requête native distante, partagés par le writer et le transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteProbeRequestBinding<'a> {
    /// Dialecte qualifié.
    pub dialect: RemoteProbeDialect,
    /// Route native canonique.
    pub endpoint: &'a str,
    /// Hôte autorisé.
    pub host: &'a str,
    /// Port autorisé.
    pub port: u16,
    /// Identifiant logique du profil fournisseur.
    pub profile_id: &'a str,
    /// Version exacte du profil sélectionné.
    pub profile_version: u64,
    /// Empreinte de la configuration immuable du profil.
    pub profile_digest: Sha256Digest,
    /// Délai de connexion, en millisecondes.
    pub connect_ms: u64,
    /// Délai de l'échange entier, en millisecondes.
    pub total_ms: u64,
    /// Empreinte du corps natif exact.
    pub body_digest: Sha256Digest,
    /// Empreinte de la référence opaque du secret, ou `None` en authentification sans secret
    /// (`self_hosted_private` / mTLS seul), jamais la valeur du secret.
    pub secret_ref_digest: Option<Sha256Digest>,
}

impl RemoteProbeRequestBinding<'_> {
    /// Empreinte de la requête native, politique de transport comprise.
    ///
    /// La politique épinglée (`https` obligatoire, aucun proxy, aucune redirection suivie, aucun
    /// essai renouvelé) est celle que réalise le constructeur de client du transport.
    ///
    /// # Errors
    /// Échoue si l'empreinte ne peut être canonifiée.
    pub fn digest(&self) -> Result<Sha256Digest, ProtocolError> {
        canonical_sha256(&json!({
            "schema":"unleash.remote_probe.v1","method":"POST","dialect":self.dialect,
            "endpoint":self.endpoint,"host":self.host,"port":self.port,
            "profile_id":self.profile_id,"profile_version":self.profile_version,
            "profile_digest":self.profile_digest,"connect_timeout_ms":self.connect_ms,
            "timeout_ms":self.total_ms,"body_digest":self.body_digest,
            "secret_ref_digest":self.secret_ref_digest,"response_max_bytes":REMOTE_PROBE_MAX_RESPONSE_BYTES,
            "tls":"https_required","proxy":"none","redirects":"none","retries":0,
        }))
    }
}

/// Lie la requête distante exacte à son admission et à son placement durables.
///
/// # Errors
/// Échoue si l'empreinte ne peut être canonifiée.
pub fn admitted_remote_probe_digest(
    request: Sha256Digest,
    placement: &RemoteProbePlacement,
) -> Result<Sha256Digest, ProtocolError> {
    canonical_sha256(&json!({
        "schema": "unleash.admitted_remote_probe.v1",
        "transport_request_digest": request,
        "admission_digest": placement.admission_digest,
        "placement_digest": placement.evidence_digest,
        "valid_until_ms": placement.valid_until_ms,
    }))
}

/// Identité de la décision d'autorisation utilisée pour préparer la requête managée.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OllamaChatPreparationAuthorization {
    /// Action dont l'intention porte l'empreinte de la requête admise.
    pub action_id: ActionId,
    /// Évaluation dont provient la décision.
    pub evaluation_id: AuthorizationEvaluationId,
    /// Empreinte de la décision durable.
    pub decision_digest: Sha256Digest,
}

/// Entrées de préparation de la requête Ollama managée.
pub struct OllamaChatPreparationInputs<'a> {
    /// Métadonnées immuables de la requête.
    pub request: &'a OllamaChatRequestBinding<'a>,
    /// Placement et admission retenus.
    pub placement: &'a OllamaChatPlacement,
    /// Adresse numérique du pair managé.
    pub peer_endpoint: SocketAddr,
    /// Représentation de l'identité native utilisée pour l'empreinte du pair.
    pub peer_identity: &'a Value,
    /// Octets du corps présenté au constructeur.
    pub body: &'a [u8],
}

impl std::fmt::Debug for OllamaChatPreparationInputs<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OllamaChatPreparationInputs")
            .finish_non_exhaustive()
    }
}

impl OllamaChatPreparationInputs<'_> {
    fn matches_placement(&self) -> bool {
        let placement = self.placement;
        let peer = self.peer_identity;
        let socket = self.peer_endpoint;
        let host: url::Host<&str> = match socket.ip() {
            IpAddr::V4(address) => url::Host::Ipv4(address),
            IpAddr::V6(address) => url::Host::Ipv6(address),
        };
        self.request.endpoint == placement.endpoint
            && socket.ip().is_loopback()
            && url::Url::parse(self.request.endpoint).is_ok_and(|endpoint| {
                endpoint.scheme() == "http"
                    && endpoint.path() == "/api/chat"
                    && endpoint.host() == Some(host)
                    && endpoint.port_or_known_default() == Some(socket.port())
            })
            && peer.get("pid").and_then(Value::as_u64) == Some(u64::from(placement.process_id))
            && peer.get("boot_identity").and_then(Value::as_str)
                == Some(placement.boot_identity.as_str())
            && peer.get("start_identity").and_then(Value::as_str)
                == Some(placement.process_start_identity.as_str())
    }
}

/// Motif attesté du refus définitif de préparation locale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OllamaChatPreparationRefusalReason {
    /// Le premier message du corps figé ne contient pas de texte utilisateur utilisable.
    InvalidUserPrompt,
}

/// Preuve produite par le contrôle de la requête exacte avant tout envoi.
#[derive(Debug)]
pub struct OllamaChatPreparationRefusal {
    authorization: OllamaChatPreparationAuthorization,
    request_digest: Sha256Digest,
    reason: OllamaChatPreparationRefusalReason,
}

impl OllamaChatPreparationRefusal {
    /// Identité de l'action liée à la requête.
    pub const fn action_id(&self) -> ActionId {
        self.authorization.action_id
    }

    /// Évaluation dont provient la décision vérifiée.
    pub const fn evaluation_id(&self) -> AuthorizationEvaluationId {
        self.authorization.evaluation_id
    }

    /// Empreinte de la décision d'autorisation vérifiée.
    pub const fn decision_digest(&self) -> Sha256Digest {
        self.authorization.decision_digest
    }

    /// Empreinte de la requête, du pair, du placement et de l'admission.
    pub const fn request_digest(&self) -> Sha256Digest {
        self.request_digest
    }

    /// Motif constaté dans le corps exact.
    pub const fn reason(&self) -> OllamaChatPreparationRefusalReason {
        self.reason
    }
}

/// Issue du contrôle de préparation locale d'une requête Ollama managée.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OllamaChatPreparationError {
    /// La décision, la requête, le pair ou les octets divergent de l'admission attendue.
    #[error("Ollama preparation binding mismatch")]
    BindingMismatch,
    /// Le calcul de l'empreinte de la requête admise a échoué.
    #[error("Ollama preparation binding digest unavailable")]
    DigestUnavailable,
    /// Le corps exact ne peut pas être lu comme document JSON strict.
    #[error("Ollama preparation body unavailable")]
    BodyUnavailable,
    /// La préparation a constaté un refus définitif sur les entrées vérifiées.
    #[error("definitive Ollama preparation refusal")]
    Definitive(OllamaChatPreparationRefusal),
}

/// Vérifie que le corps exact de la requête admise permet d'extraire le texte utilisateur.
///
/// L'appelant fournit les valeurs attendues issues de la décision durable
/// `Authorized` et de l'admission originale. La réussite atteste la présence
/// d'un texte utilisable dans ces entrées liées.
///
/// # Errors
/// Refuse toute divergence de binding ou l'indisponibilité du corps ou du digest.
/// Seule l'absence d'un texte utilisable dans le document vérifié donne lieu à une preuve.
pub fn check_admitted_ollama_chat_preparation(
    expected_authorization: &OllamaChatPreparationAuthorization,
    presented_authorization: &OllamaChatPreparationAuthorization,
    expected_request_digest: Sha256Digest,
    inputs: &OllamaChatPreparationInputs<'_>,
) -> Result<(), OllamaChatPreparationError> {
    if expected_authorization != presented_authorization
        || inputs.body.len() > MAX_PREPARATION_BODY_BYTES
        || !inputs.matches_placement()
        || Sha256Digest::from_bytes(inputs.body) != inputs.request.body_digest
    {
        return Err(OllamaChatPreparationError::BindingMismatch);
    }

    let request_digest = inputs
        .request
        .digest()
        .and_then(|request| {
            owned_loopback_request_digest(request, inputs.peer_endpoint, inputs.peer_identity)
        })
        .and_then(|owned| admitted_ollama_chat_digest(owned, inputs.placement))
        .map_err(|_| OllamaChatPreparationError::DigestUnavailable)?;
    if request_digest != expected_request_digest {
        return Err(OllamaChatPreparationError::BindingMismatch);
    }

    let encoded = std::str::from_utf8(inputs.body)
        .map_err(|_| OllamaChatPreparationError::BodyUnavailable)?;
    let document = parse_json_value_strict(encoded)
        .map_err(|_| OllamaChatPreparationError::BodyUnavailable)?;
    if document
        .pointer("/messages/0/content")
        .and_then(Value::as_str)
        .is_none_or(|text| text.trim().is_empty())
    {
        let proof = OllamaChatPreparationRefusal {
            authorization: *presented_authorization,
            request_digest,
            reason: OllamaChatPreparationRefusalReason::InvalidUserPrompt,
        };
        return Err(OllamaChatPreparationError::Definitive(proof));
    }
    Ok(())
}

/// Construit le corps natif de chat Ollama v1 pour un tour utilisateur.
///
/// La préparation persistée et le transport canonisent ce même document
/// avant calcul de leur empreinte. L'appelant résout et vérifie les entrées,
/// leur autorité et les bornes applicables.
#[must_use]
pub fn ollama_chat_body(
    model: &str,
    prompt: &str,
    output_tokens: u64,
    tool_schemas: &BTreeMap<String, Value>,
) -> Value {
    let tools: Vec<_> = tool_schemas
        .iter()
        .map(|(name, schema)| {
            json!({"type":"function","function":{"name":name,"parameters":schema}})
        })
        .collect();
    json!({
        "model":model,"messages":[{"role":"user","content":prompt}],
        "stream":true,"options":{"num_predict":output_tokens},"tools":tools
    })
}

/// Erreur de forme ou de borne statique, sans décision d'autorité.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ProviderTestPayloadError {
    /// Référence de profil ou de mandat invalide.
    #[error("invalid profile or mandate reference")]
    InvalidReference,
    /// Capacité invalide ou répétée.
    #[error("invalid or duplicate capability")]
    InvalidCapability,
    /// Délai nul ou limites hors domaine exact JSON ou profil de fixture.
    #[error("invalid test limits")]
    InvalidLimits,
}

/// Phase demandée ; les phases passives ne lancent aucune génération.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProviderTestPhase {
    /// Vérifier la configuration sans génération.
    ValidateConfig,
    /// Vérifier la connexion sans génération ni chargement implicite.
    Connect,
    /// Observer l’inventaire sans chargement implicite de modèle.
    Inventory,
    /// Exécuter le probe de génération autorisé.
    GenerationProbe,
}

/// Limites demandées par le client, susceptibles d'être abaissées par le serveur.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderTestLimits {
    timeout_ms: u64,
    max_calls: u64,
    max_output_tokens: u64,
    max_cost_usd_micros: MicrosAmount,
}

impl ProviderTestLimits {
    /// Prépare des limites demandées ; elles sont validées avec la phase du payload.
    #[must_use]
    pub const fn new(
        timeout_ms: u64,
        max_calls: u64,
        max_output_tokens: u64,
        max_cost_usd_micros: MicrosAmount,
    ) -> Self {
        Self {
            timeout_ms,
            max_calls,
            max_output_tokens,
            max_cost_usd_micros,
        }
    }

    /// Durée maximale demandée, en millisecondes.
    #[must_use]
    pub const fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }
    /// Nombre maximal d'appels demandés.
    #[must_use]
    pub const fn max_calls(&self) -> u64 {
        self.max_calls
    }
    /// Nombre maximal de tokens de sortie cumulés.
    #[must_use]
    pub const fn max_output_tokens(&self) -> u64 {
        self.max_output_tokens
    }
    /// Coût maximal demandé en millionièmes de dollar américain.
    #[must_use]
    pub const fn max_cost_usd_micros(&self) -> MicrosAmount {
        self.max_cost_usd_micros
    }
}

/// Demande typée ; les références et limites ne constituent pas une autorisation.
///
/// La politique effective, l'origine, l'acteur, le mandat et la localité réelle
/// sont vérifiés par le serveur. Le décodage applique les contrôles statiques.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawProviderTest")]
pub struct TestProviderProfilePayload {
    profile_id: String,
    profile_version: u64,
    phase: ProviderTestPhase,
    capability_set: Vec<String>,
    limits: ProviderTestLimits,
    locality: DataLocality,
    mandate_ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProviderTest {
    profile_id: String,
    profile_version: u64,
    phase: ProviderTestPhase,
    capability_set: Vec<String>,
    limits: ProviderTestLimits,
    locality: DataLocality,
    mandate_ref: String,
}

impl TryFrom<RawProviderTest> for TestProviderProfilePayload {
    type Error = ProviderTestPayloadError;

    fn try_from(raw: RawProviderTest) -> Result<Self, Self::Error> {
        fn valid_ref(value: &str) -> bool {
            !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
        }
        if !valid_ref(&raw.profile_id)
            || !(1..=MAX_EXACT_JSON_INTEGER).contains(&raw.profile_version)
            || !valid_ref(&raw.mandate_ref)
        {
            return Err(ProviderTestPayloadError::InvalidReference);
        }
        let mut seen = HashSet::new();
        if raw.capability_set.len() > 64
            || raw
                .capability_set
                .iter()
                .any(|v| !valid_ref(v) || !seen.insert(v))
        {
            return Err(ProviderTestPayloadError::InvalidCapability);
        }
        if raw.limits.timeout_ms == 0
            || raw.limits.timeout_ms > MAX_EXACT_JSON_INTEGER
            || raw.limits.max_calls > MAX_EXACT_JSON_INTEGER
            || raw.limits.max_output_tokens > MAX_EXACT_JSON_INTEGER
            || raw.limits.max_cost_usd_micros.as_u64() > MAX_EXACT_JSON_INTEGER
        {
            return Err(ProviderTestPayloadError::InvalidLimits);
        }
        if raw.phase == ProviderTestPhase::GenerationProbe
            && (raw.limits.timeout_ms > 60_000
                || !(1..=3).contains(&raw.limits.max_calls)
                || !(1..=512).contains(&raw.limits.max_output_tokens)
                || raw.limits.max_cost_usd_micros.as_u64() > 100_000)
        {
            return Err(ProviderTestPayloadError::InvalidLimits);
        }
        Ok(Self {
            profile_id: raw.profile_id,
            profile_version: raw.profile_version,
            phase: raw.phase,
            capability_set: raw.capability_set,
            limits: raw.limits,
            locality: raw.locality,
            mandate_ref: raw.mandate_ref,
        })
    }
}

impl TestProviderProfilePayload {
    /// Construit une demande avec les mêmes vérifications que le décodage.
    ///
    /// # Errors
    /// Retourne une erreur si les références, capacités ou limites sont invalides.
    pub fn try_new(
        profile_id: String,
        profile_version: u64,
        phase: ProviderTestPhase,
        capability_set: Vec<String>,
        limits: ProviderTestLimits,
        locality: DataLocality,
        mandate_ref: String,
    ) -> Result<Self, ProviderTestPayloadError> {
        RawProviderTest {
            profile_id,
            profile_version,
            phase,
            capability_set,
            limits,
            locality,
            mandate_ref,
        }
        .try_into()
    }

    /// Identité exacte du profil demandé.
    #[must_use]
    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }
    /// Version exacte du profil demandé.
    #[must_use]
    pub const fn profile_version(&self) -> u64 {
        self.profile_version
    }
    /// Phase demandée.
    #[must_use]
    pub const fn phase(&self) -> ProviderTestPhase {
        self.phase
    }
    /// Capacités demandées sans doublons ; leur vocabulaire appartient au profil.
    #[must_use]
    pub fn capability_set(&self) -> &[String] {
        &self.capability_set
    }
    /// Limites demandées, avant intersection avec les politiques effectives.
    #[must_use]
    pub const fn limits(&self) -> &ProviderTestLimits {
        &self.limits
    }
    /// Localité demandée, non une preuve du placement réel.
    #[must_use]
    pub const fn locality(&self) -> DataLocality {
        self.locality
    }
    /// Référence opaque à vérifier auprès de l'autorité.
    #[must_use]
    pub fn mandate_ref(&self) -> &str {
        &self.mandate_ref
    }
}
