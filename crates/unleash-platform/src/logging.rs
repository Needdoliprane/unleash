// SPDX-License-Identifier: Apache-2.0
//! Initialisation sûre du subscriber `tracing` (`F-FUNC-04b`, `INV-052`, Mandat 45 OVPT).
//!
//! - Supporte le format texte local (`pretty`/`text`) et le format NDJSON canonique OVPT
//!   (`UNLEASH_LOG_FORMAT=json`, activé automatiquement lorsque `KUBERNETES_SERVICE_HOST` est présent).
//! - Schéma JSON canonique sur une seule ligne (`timestamp` RFC 3339 UTC millisecondes `Z`,
//!   `level` en minuscules strictes, `service`, `message`, `target`, et héritage automatique des
//!   champs des spans `tracing` actifs : `request_id`, `trace_id`, `span_id`, `parent_span_id`,
//!   `tenant_id`, etc.).
//! - Écrit les logs JSON sur `stdout` pour les services/daemons (hors `--ready-json` et sorties
//!   CLI `--json`, qui conservent `stderr`) et applique une rédaction défensive `INV-052`
//!   (aucun secret, jeton, cookie, query string sensible ni séquence ANSI).
//! - Fournit [`TraceContext`] (`X-Request-ID` + `traceparent` W3C) et sa propagation asynchrone
//!   via `tokio::task_local!` (`scope_trace_context` / `current_trace_context`).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::future::Future;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

/// Nom d'en-tête HTTP canonique pour l'identifiant de corrélation bout-en-bout.
pub const HEADER_REQUEST_ID: &str = "x-request-id";

/// Nom d'en-tête HTTP W3C Trace Context.
pub const HEADER_TRACEPARENT: &str = "traceparent";

/// Variable d'environnement pilotant le format de sortie (`json` | `pretty` | `text`).
pub const ENV_LOG_FORMAT: &str = "UNLEASH_LOG_FORMAT";

/// Variable d'environnement surchargeant le champ canonique `service`.
pub const ENV_LOG_SERVICE: &str = "UNLEASH_LOG_SERVICE";

/// Format d'émission du subscriber `tracing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// Format texte compact historique (défaut sur poste local hors Kubernetes).
    Text,
    /// Format NDJSON plat conforme au contrat OVPT (défaut sous Kubernetes ou `UNLEASH_LOG_FORMAT=json`).
    Json,
}

/// Résout le [`LogFormat`] effectif depuis `UNLEASH_LOG_FORMAT` et la détection Kubernetes.
#[must_use]
pub fn resolve_log_format(raw: Option<&str>, in_kubernetes: bool) -> LogFormat {
    match raw.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("json") => LogFormat::Json,
        Some(v) if v.eq_ignore_ascii_case("pretty") || v.eq_ignore_ascii_case("text") => {
            LogFormat::Text
        }
        _ if in_kubernetes => LogFormat::Json,
        _ => LogFormat::Text,
    }
}

/// Retourne `true` si l'environnement courant demande le format NDJSON OVPT.
#[must_use]
pub fn is_json_log_format_env() -> bool {
    let raw = std::env::var(ENV_LOG_FORMAT).ok();
    let in_k8s = std::env::var("KUBERNETES_SERVICE_HOST")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    resolve_log_format(raw.as_deref(), in_k8s) == LogFormat::Json
}

/// Niveau de journalisation par défaut lorsque `RUST_LOG` est absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    /// Erreurs uniquement.
    Error,
    /// Avertissements et erreurs.
    Warn,
    /// Cycle de vie opérationnel (démarrage, prêt, arrêt) et avertissements.
    Info,
    /// Diagnostics détaillés.
    Debug,
    /// Traces fines.
    Trace,
}

impl LogLevel {
    const fn to_filter(self) -> LevelFilter {
        match self {
            Self::Error => LevelFilter::ERROR,
            Self::Warn => LevelFilter::WARN,
            Self::Info => LevelFilter::INFO,
            Self::Debug => LevelFilter::DEBUG,
            Self::Trace => LevelFilter::TRACE,
        }
    }
}

/// Contexte de corrélation bout-en-bout (`X-Request-ID` + W3C `traceparent`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceContext {
    /// Identifiant de corrélation bout-en-bout (`^[A-Za-z0-9._-]{8,64}$`).
    pub request_id: String,
    /// Identifiant de trace W3C (32 caractères hexadécimaux minuscules non nuls).
    pub trace_id: String,
    /// Identifiant de span local courant (16 caractères hexadécimaux minuscules non nuls).
    pub span_id: String,
    /// Identifiant de span parent amont si propagé par un proxy ou service appelant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    /// Identifiant de tenant non-PII si résolu (UUID ou slug borné).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    /// Identifiant de workspace métier/données non-PII (`ovpt.workspaces.v1`, UUID ou slug borné).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

impl TraceContext {
    /// Construit un [`TraceContext`] depuis des en-têtes entrants (`X-Request-ID`, `traceparent`),
    /// en générant les identifiants absents ou invalides de manière sûre (anti log-forging).
    #[must_use]
    pub fn from_incoming(
        request_id_header: Option<&str>,
        traceparent_header: Option<&str>,
        tenant_id: Option<&str>,
    ) -> Self {
        let request_id = request_id_header
            .and_then(validate_request_id)
            .unwrap_or_else(generate_request_id);
        let (trace_id, parent_span_id) =
            traceparent_header.and_then(parse_traceparent).map_or_else(
                || (generate_trace_id(), None),
                |(tid, parent)| (tid, Some(parent)),
            );
        Self {
            request_id,
            trace_id,
            span_id: generate_span_id(),
            parent_span_id,
            tenant_id: tenant_id.and_then(validate_tenant_id),
            workspace_id: None,
        }
    }

    /// Dérive un contexte enfant pour un saut aval (conserve `request_id`, `trace_id`, `tenant_id`,
    /// `workspace_id`, promeut `span_id` en `parent_span_id`, génère un nouveau `span_id`).
    #[must_use]
    pub fn for_child_hop(&self) -> Self {
        Self {
            request_id: self.request_id.clone(),
            trace_id: self.trace_id.clone(),
            span_id: generate_span_id(),
            parent_span_id: Some(self.span_id.clone()),
            tenant_id: self.tenant_id.clone(),
            workspace_id: self.workspace_id.clone(),
        }
    }

    /// Formate l'en-tête W3C `traceparent` (`00-<trace_id>-<span_id>-01`) pour réponse ou saut aval.
    #[must_use]
    pub fn traceparent(&self) -> String {
        format!("00-{}-{}-01", self.trace_id, self.span_id)
    }

    /// Retourne une copie enrichie d'un `tenant_id` validé non-PII si celui-ci est valide.
    #[must_use]
    pub fn with_tenant_id(mut self, raw_tenant_id: Option<&str>) -> Self {
        if let Some(valid) = raw_tenant_id.and_then(validate_tenant_id) {
            self.tenant_id = Some(valid);
        }
        self
    }

    /// Retourne une copie enrichie d'un `workspace_id` validé non-PII (`ovpt.workspaces.v1`).
    #[must_use]
    pub fn with_workspace_id(mut self, raw_workspace_id: Option<&str>) -> Self {
        if let Some(valid) = raw_workspace_id.and_then(validate_workspace_id) {
            self.workspace_id = Some(valid);
        }
        self
    }

    /// Valide l'intégralité des champs (utile après désérialisation depuis un transport).
    #[must_use]
    pub fn validated(self) -> Option<Self> {
        let request_id = validate_request_id(&self.request_id)?;
        let trace_id = validate_trace_id(&self.trace_id)?;
        let span_id = validate_span_id(&self.span_id)?;
        let parent_span_id = match self.parent_span_id {
            Some(ref raw) => Some(validate_span_id(raw)?),
            None => None,
        };
        let tenant_id = match self.tenant_id {
            Some(ref raw) => validate_tenant_id(raw),
            None => None,
        };
        let workspace_id = match self.workspace_id {
            Some(ref raw) => validate_workspace_id(raw),
            None => None,
        };
        Some(Self {
            request_id,
            trace_id,
            span_id,
            parent_span_id,
            tenant_id,
            workspace_id,
        })
    }
}

tokio::task_local! {
    static ACTIVE_TRACE_CONTEXT: TraceContext;
}

/// Exécute `fut` dans un scope asynchrone portant `ctx` pour propagation IPC/HTTP aval.
pub async fn scope_trace_context<F>(ctx: TraceContext, fut: F) -> F::Output
where
    F: Future,
{
    ACTIVE_TRACE_CONTEXT.scope(ctx, fut).await
}

/// Retourne une copie du [`TraceContext`] actif dans la tâche Tokio courante, le cas échéant.
#[must_use]
pub fn current_trace_context() -> Option<TraceContext> {
    ACTIVE_TRACE_CONTEXT.try_with(Clone::clone).ok()
}

/// Valide strictement `X-Request-ID` selon `^[A-Za-z0-9._-]{8,64}$` (anti-CRLF / log-forging).
#[must_use]
pub fn validate_request_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !(8..=64).contains(&trimmed.len()) {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Valide un `trace_id` W3C (32 hex minuscules, non entièrement nul).
#[must_use]
pub fn validate_trace_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() != 32
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || trimmed.bytes().all(|b| b == b'0')
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Valide un `span_id` W3C (16 hex minuscules, non entièrement nul).
#[must_use]
pub fn validate_span_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() != 16
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || trimmed.bytes().all(|b| b == b'0')
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Analyse un en-tête W3C `traceparent` (`00-<32hex>-<16hex>-<2hex>`) et retourne `(trace_id, parent_span_id)`.
#[must_use]
pub fn parse_traceparent(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    let mut parts = trimmed.split('-');
    let version = parts.next()?;
    let trace_id = parts.next()?;
    let parent_id = parts.next()?;
    let flags = parts.next()?;
    if parts.next().is_some() || version != "00" || flags.len() != 2 {
        return None;
    }
    if !flags
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    Some((validate_trace_id(trace_id)?, validate_span_id(parent_id)?))
}

/// Valide un identifiant `tenant_id` non-PII (`^[A-Za-z0-9._:-]{1,64}$`, sans `@`).
#[must_use]
pub fn validate_tenant_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Valide un identifiant `workspace_id` non-PII (`ovpt.workspaces.v1`, UUID ou slug `^[A-Za-z0-9._:-]{1,64}$`).
#[must_use]
pub fn validate_workspace_id(raw: &str) -> Option<String> {
    validate_tenant_id(raw)
}

/// Retire toute query string d'un chemin HTTP pour empêcher la fuite de `?code=`/`?token=`.
#[must_use]
pub fn strip_query_string(path: &str) -> &str {
    path.split('?').next().unwrap_or("/")
}

fn random_hex_non_zero(byte_len: usize) -> String {
    let mut buf = vec![0u8; byte_len];
    if getrandom::fill(&mut buf).is_err() || buf.iter().all(|&b| b == 0) {
        // Repli déterministe non nul uniquement si l'entropie OS échoue (jamais en conditions normales).
        static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(1);
        let tick = FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1_u128, |d| d.as_nanos());
        let seed = nanos.to_be_bytes();
        let tick_bytes = tick.to_be_bytes();
        for (i, slot) in buf.iter_mut().enumerate() {
            let a = seed.get(i % seed.len()).copied().unwrap_or(0x5a);
            let b = tick_bytes
                .get(i % tick_bytes.len())
                .copied()
                .unwrap_or(0xa5);
            *slot = a ^ b ^ u8::try_from((i + 1) & 0xff).unwrap_or(1);
        }
        if buf.iter().all(|&b| b == 0)
            && let Some(last) = buf.last_mut()
        {
            *last = 1;
        }
    }
    let mut out = String::with_capacity(byte_len * 2);
    for b in buf {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Génère un identifiant `X-Request-ID` unique conforme (`req_<24 hex>`).
#[must_use]
pub fn generate_request_id() -> String {
    format!("req_{}", random_hex_non_zero(12))
}

/// Génère un `trace_id` W3C aléatoire (32 hex minuscules non nuls).
#[must_use]
pub fn generate_trace_id() -> String {
    random_hex_non_zero(16)
}

/// Génère un `span_id` W3C aléatoire (16 hex minuscules non nuls).
#[must_use]
pub fn generate_span_id() -> String {
    random_hex_non_zero(8)
}

/// Filtre léger compatible `RUST_LOG` (niveau global + directives `cible=niveau`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvLogFilter {
    default_level: LevelFilter,
    targets: Vec<(String, LevelFilter)>,
    max_level: LevelFilter,
}

impl EnvLogFilter {
    /// Construit un filtre à partir d'un niveau par défaut et d'une valeur `RUST_LOG` optionnelle.
    #[must_use]
    pub fn parse(default_level: LogLevel, rust_log: Option<&str>) -> Self {
        let mut fallback = default_level.to_filter();
        let mut targets: Vec<(String, LevelFilter)> = Vec::new();

        if let Some(raw) = rust_log {
            for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if let Some((target, level_str)) = part.split_once('=') {
                    let target = target.trim();
                    if !target.is_empty()
                        && let Some(level) = parse_level_filter(level_str.trim())
                    {
                        if let Some(existing) = targets.iter_mut().find(|(t, _)| t == target) {
                            existing.1 = level;
                        } else {
                            targets.push((target.to_owned(), level));
                        }
                    }
                } else if let Some(level) = parse_level_filter(part) {
                    fallback = level;
                }
            }
        }

        // Trier du préfixe le plus spécifique au moins spécifique pour la correspondance.
        targets.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));

        let max_level = targets
            .iter()
            .map(|(_, lvl)| *lvl)
            .fold(fallback, |acc, lvl| if lvl > acc { lvl } else { acc });

        Self {
            default_level: fallback,
            targets,
            max_level,
        }
    }

    /// Niveau maximal susceptible d'être émis par ce filtre.
    #[must_use]
    pub const fn max_level(&self) -> LevelFilter {
        self.max_level
    }

    /// Indique si un événement de cible `target` et de niveau `level` est autorisé.
    #[must_use]
    pub fn allows(&self, target: &str, level: &Level) -> bool {
        let effective = self.effective_level(target);
        LevelFilter::from_level(*level) <= effective
    }

    fn effective_level(&self, target: &str) -> LevelFilter {
        for (prefix, level) in &self.targets {
            if target == prefix
                || target
                    .strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.starts_with("::"))
            {
                return *level;
            }
        }
        self.default_level
    }
}

fn parse_level_filter(raw: &str) -> Option<LevelFilter> {
    if raw.eq_ignore_ascii_case("off") {
        Some(LevelFilter::OFF)
    } else if raw.eq_ignore_ascii_case("error") {
        Some(LevelFilter::ERROR)
    } else if raw.eq_ignore_ascii_case("warn") || raw.eq_ignore_ascii_case("warning") {
        Some(LevelFilter::WARN)
    } else if raw.eq_ignore_ascii_case("info") {
        Some(LevelFilter::INFO)
    } else if raw.eq_ignore_ascii_case("debug") {
        Some(LevelFilter::DEBUG)
    } else if raw.eq_ignore_ascii_case("trace") {
        Some(LevelFilter::TRACE)
    } else {
        None
    }
}

/// Puits de sortie pour [`StderrTracingSubscriber`].
#[derive(Clone)]
enum LogSink {
    Stdout,
    Stderr,
    Buffer(Arc<Mutex<Vec<u8>>>),
}

impl LogSink {
    fn write_line(&self, line: &str) {
        match self {
            Self::Stdout => {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(line.as_bytes());
                let _ = out.write_all(b"\n");
                let _ = out.flush();
            }
            Self::Stderr => {
                let mut err = std::io::stderr().lock();
                let _ = err.write_all(line.as_bytes());
                let _ = err.write_all(b"\n");
                let _ = err.flush();
            }
            Self::Buffer(buf) => {
                if let Ok(mut guard) = buf.lock() {
                    guard.extend_from_slice(line.as_bytes());
                    guard.push(b'\n');
                }
            }
        }
    }
}

struct SpanState {
    parent: Option<u64>,
    fields: BTreeMap<String, JsonValue>,
    ref_count: usize,
}

thread_local! {
    static CURRENT_SPAN_STACK: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

/// Subscriber `tracing` sans dépendance externe (mode texte local ou NDJSON canonique OVPT)
/// avec propagation des champs de spans actifs et rédaction défensive `INV-052`.
pub struct StderrTracingSubscriber {
    filter: EnvLogFilter,
    format: LogFormat,
    service: String,
    sink: LogSink,
    next_span_id: AtomicU64,
    spans: Mutex<HashMap<u64, SpanState>>,
}

impl std::fmt::Debug for StderrTracingSubscriber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StderrTracingSubscriber")
            .field("filter", &self.filter)
            .field("format", &self.format)
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

impl StderrTracingSubscriber {
    /// Construit un subscriber écrivant en texte sur `stderr`.
    #[must_use]
    pub fn new(filter: EnvLogFilter) -> Self {
        Self {
            filter,
            format: LogFormat::Text,
            service: String::from("unleash"),
            sink: LogSink::Stderr,
            next_span_id: AtomicU64::new(1),
            spans: Mutex::new(HashMap::new()),
        }
    }

    /// Construit un subscriber configuré pour un service donné (`stdout` en JSON si autorisé).
    #[must_use]
    pub fn for_service(
        service: impl Into<String>,
        filter: EnvLogFilter,
        format: LogFormat,
        allow_stdout_in_json: bool,
    ) -> Self {
        let sink = if format == LogFormat::Json && allow_stdout_in_json {
            LogSink::Stdout
        } else {
            LogSink::Stderr
        };
        Self {
            filter,
            format,
            service: service.into(),
            sink,
            next_span_id: AtomicU64::new(1),
            spans: Mutex::new(HashMap::new()),
        }
    }

    /// Construit un subscriber capturant ses lignes texte dans un tampon mémoire (pour tests).
    #[must_use]
    pub fn with_buffer(filter: EnvLogFilter, buffer: Arc<Mutex<Vec<u8>>>) -> Self {
        Self {
            filter,
            format: LogFormat::Text,
            service: String::from("unleash"),
            sink: LogSink::Buffer(buffer),
            next_span_id: AtomicU64::new(1),
            spans: Mutex::new(HashMap::new()),
        }
    }

    /// Construit un subscriber capturant ses lignes NDJSON OVPT dans un tampon mémoire (pour tests).
    #[must_use]
    pub fn with_json_buffer(
        service: impl Into<String>,
        filter: EnvLogFilter,
        buffer: Arc<Mutex<Vec<u8>>>,
    ) -> Self {
        Self {
            filter,
            format: LogFormat::Json,
            service: service.into(),
            sink: LogSink::Buffer(buffer),
            next_span_id: AtomicU64::new(1),
            spans: Mutex::new(HashMap::new()),
        }
    }

    fn collect_active_span_fields(
        &self,
        explicit_parent: Option<&Id>,
    ) -> BTreeMap<String, JsonValue> {
        let current_id = explicit_parent
            .map(Id::into_u64)
            .or_else(|| CURRENT_SPAN_STACK.with(|stack| stack.borrow().last().copied()));
        let Some(mut cursor) = current_id else {
            return BTreeMap::new();
        };
        let Ok(guard) = self.spans.lock() else {
            return BTreeMap::new();
        };
        let mut chain: Vec<u64> = Vec::new();
        for _ in 0..32 {
            if chain.contains(&cursor) {
                break;
            }
            let Some(state) = guard.get(&cursor) else {
                break;
            };
            chain.push(cursor);
            match state.parent {
                Some(parent) => cursor = parent,
                None => break,
            }
        }
        let mut merged = BTreeMap::new();
        for span_id in chain.into_iter().rev() {
            if let Some(state) = guard.get(&span_id) {
                for (k, v) in &state.fields {
                    merged.insert(k.clone(), v.clone());
                }
            }
        }
        merged
    }
}

/// Initialise le subscriber `tracing` global pour un composant nommé (`unleashd`, `unleash-web`, etc.).
///
/// Respecte `RUST_LOG`, `UNLEASH_LOG_FORMAT` (`json` | `pretty` | `text`, défaut `json` sous
/// Kubernetes), et `UNLEASH_LOG_SERVICE`. En mode JSON avec `allow_stdout_in_json = true`,
/// écrit les lignes NDJSON sur `stdout` (conforme `docs/logging-contract.md`).
///
/// Idempotent : un second appel dans le même processus est ignoré sans panique.
pub fn init_service_tracing(
    default_service: &str,
    default_level: LogLevel,
    allow_stdout_in_json: bool,
) {
    let rust_log = std::env::var("RUST_LOG").ok();
    let format_raw = std::env::var(ENV_LOG_FORMAT).ok();
    let in_k8s = std::env::var("KUBERNETES_SERVICE_HOST")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    let format = resolve_log_format(format_raw.as_deref(), in_k8s);
    let service = std::env::var(ENV_LOG_SERVICE)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_service.to_owned());
    let filter = EnvLogFilter::parse(default_level, rust_log.as_deref());
    let subscriber =
        StderrTracingSubscriber::for_service(service, filter, format, allow_stdout_in_json);
    let _ = tracing::subscriber::set_global_default(subscriber);
}

/// Initialise le subscriber `tracing` global sur `stderr` en lisant `RUST_LOG`.
///
/// Idempotent : un second appel dans le même processus (ex. tests) est ignoré sans panique.
pub fn init_stderr_tracing(default_level: LogLevel) {
    let rust_log = std::env::var("RUST_LOG").ok();
    init_stderr_tracing_with_env(default_level, rust_log.as_deref());
}

/// Initialise le subscriber `tracing` global sur `stderr` avec une chaîne `RUST_LOG` explicite.
///
/// Idempotent : un second appel dans le même processus est ignoré sans panique.
pub fn init_stderr_tracing_with_env(default_level: LogLevel, rust_log: Option<&str>) {
    let format_raw = std::env::var(ENV_LOG_FORMAT).ok();
    let in_k8s = std::env::var("KUBERNETES_SERVICE_HOST")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    let format = resolve_log_format(format_raw.as_deref(), in_k8s);
    let service = std::env::var(ENV_LOG_SERVICE)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| String::from("unleash"));
    let filter = EnvLogFilter::parse(default_level, rust_log);
    let subscriber = StderrTracingSubscriber::for_service(service, filter, format, false);
    let _ = tracing::subscriber::set_global_default(subscriber);
}

/// Initialise le subscriber `tracing` global sur `stderr` uniquement si `RUST_LOG` est défini
/// et non vide (mode TUI plein écran afin de ne pas perturber l'écran alternatif par défaut).
pub fn init_stderr_tracing_if_env_set() {
    if let Ok(rust_log) = std::env::var("RUST_LOG")
        && !rust_log.trim().is_empty()
    {
        init_stderr_tracing_with_env(LogLevel::Warn, Some(&rust_log));
    }
}

fn decompose_utc_civil(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    // Conversion civile Hinnant (sans débordement ni dépendance externe).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    (year, month, day, hour, minute, second)
}

/// Formate un instant [`SystemTime`] en horodatage UTC ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn format_utc_timestamp(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map_or(0_i64, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let (year, month, day, hour, minute, second) = decompose_utc_civil(secs);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Formate un instant [`SystemTime`] en horodatage RFC 3339 UTC avec millisecondes (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
#[must_use]
pub fn format_utc_timestamp_millis(now: SystemTime) -> String {
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = i64::try_from(dur.as_secs()).unwrap_or(i64::MAX);
    let millis = dur.subsec_millis();
    let (year, month, day, hour, minute, second) = decompose_utc_civil(secs);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

fn is_sensitive_field_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("secret")
        || lower.contains("token")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("authorization")
        || lower.contains("cookie")
        || lower.contains("credential")
        || lower.contains("private_key")
        || lower.contains("bearer")
        || lower.contains("code_verifier")
        || lower == "otp"
        || lower.ends_with("_otp")
        || lower.starts_with("otp_")
}

fn contains_sensitive_value(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("bearer ")
        || lower.contains("unleash_session=")
        || lower.contains("set-cookie:")
        || lower.contains("client_secret=")
        || lower.contains("client_secret:")
        || lower.contains("?key=")
        || lower.contains("&key=")
        || lower.contains("?api_key=")
        || lower.contains("&api_key=")
        || lower.contains("?token=")
        || lower.contains("&token=")
        || lower.contains("?access_token=")
        || lower.contains("&access_token=")
        || lower.contains("?code=")
        || lower.contains("&code=")
        || lower.contains("?state=")
        || lower.contains("&state=")
        || lower.contains("x-goog-api-key")
        || value.contains("-----BEGIN ")
        || value.contains("sk-")
        || value.contains("AIza")
        || value.contains("dckr_pat_")
        || value.contains("dckr_oat_")
        || looks_like_jwt(value)
}

fn looks_like_jwt(value: &str) -> bool {
    value.split_whitespace().any(|token| {
        let mut parts = token.split('.');
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(h), Some(p), Some(s), None) => {
                h.starts_with("eyJ") && h.len() >= 10 && p.len() >= 10 && s.len() >= 10
            }
            _ => false,
        }
    })
}

fn sanitize_for_log(raw: &str) -> String {
    if contains_sensitive_value(raw) {
        return String::from("[REDACTED]");
    }
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push(' '),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn sanitize_field_str(name: &str, raw: &str) -> String {
    if is_sensitive_field_name(name) {
        return String::from("[REDACTED]");
    }
    if name == "http_path" || name == "path" {
        return sanitize_for_log(strip_query_string(raw));
    }
    sanitize_for_log(raw)
}

struct TypedFieldVisitor {
    message: Option<String>,
    fields: Vec<(String, JsonValue)>,
}

impl TypedFieldVisitor {
    const fn new() -> Self {
        Self {
            message: None,
            fields: Vec::new(),
        }
    }

    fn push_value(&mut self, name: &str, val: JsonValue) {
        if name == "message" {
            if let Some(s) = val.as_str() {
                self.message = Some(sanitize_for_log(s));
            } else {
                self.message = Some(sanitize_for_log(&val.to_string()));
            }
            return;
        }
        let sanitized = if is_sensitive_field_name(name) {
            JsonValue::String(String::from("[REDACTED]"))
        } else {
            val
        };
        if let Some(existing) = self.fields.iter_mut().find(|(k, _)| k == name) {
            existing.1 = sanitized;
        } else {
            self.fields.push((name.to_owned(), sanitized));
        }
    }
}

impl Visit for TypedFieldVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        let name = field.name();
        if name == "message" {
            self.message = Some(sanitize_for_log(value));
            return;
        }
        self.push_value(name, JsonValue::String(sanitize_field_str(name, value)));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.push_value(field.name(), JsonValue::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.push_value(field.name(), JsonValue::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.push_value(field.name(), JsonValue::from(value));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        if let Some(num) = serde_json::Number::from_f64(value) {
            self.push_value(field.name(), JsonValue::Number(num));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let name = field.name();
        let raw = format!("{value:?}");
        if name == "message" {
            self.message = Some(sanitize_for_log(&raw));
            return;
        }
        self.push_value(name, JsonValue::String(sanitize_field_str(name, &raw)));
    }
}

fn format_json_value_for_text(value: &JsonValue) -> String {
    match value {
        JsonValue::String(s) => s.clone(),
        JsonValue::Number(n) => n.to_string(),
        JsonValue::Bool(b) => b.to_string(),
        JsonValue::Null => String::from("null"),
        other => other.to_string(),
    }
}

impl Subscriber for StderrTracingSubscriber {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.filter.allows(metadata.target(), metadata.level())
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(self.filter.max_level())
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        let id = self.next_span_id.fetch_add(1, Ordering::Relaxed).max(1);
        let parent = if span.is_root() {
            None
        } else if let Some(explicit) = span.parent() {
            Some(explicit.into_u64())
        } else {
            CURRENT_SPAN_STACK.with(|stack| stack.borrow().last().copied())
        };
        let mut visitor = TypedFieldVisitor::new();
        span.record(&mut visitor);
        let fields = visitor.fields.into_iter().collect();
        if let Ok(mut guard) = self.spans.lock() {
            guard.insert(
                id,
                SpanState {
                    parent,
                    fields,
                    ref_count: 1,
                },
            );
        }
        Id::from_u64(id)
    }

    fn record(&self, span: &Id, values: &Record<'_>) {
        let mut visitor = TypedFieldVisitor::new();
        values.record(&mut visitor);
        if visitor.fields.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.spans.lock()
            && let Some(state) = guard.get_mut(&span.into_u64())
        {
            for (k, v) in visitor.fields {
                state.fields.insert(k, v);
            }
        }
    }

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn clone_span(&self, id: &Id) -> Id {
        if let Ok(mut guard) = self.spans.lock()
            && let Some(state) = guard.get_mut(&id.into_u64())
        {
            state.ref_count = state.ref_count.saturating_add(1);
        }
        id.clone()
    }

    fn try_close(&self, id: Id) -> bool {
        if let Ok(mut guard) = self.spans.lock() {
            let key = id.into_u64();
            if let Some(state) = guard.get_mut(&key) {
                state.ref_count = state.ref_count.saturating_sub(1);
                if state.ref_count == 0 {
                    guard.remove(&key);
                    return true;
                }
            }
        }
        false
    }

    fn event(&self, event: &Event<'_>) {
        let meta = event.metadata();
        if !self.filter.allows(meta.target(), meta.level()) {
            return;
        }
        let mut visitor = TypedFieldVisitor::new();
        event.record(&mut visitor);

        let explicit_parent = if event.is_root() {
            None
        } else {
            event.parent()
        };
        let span_fields = if event.is_root() {
            BTreeMap::new()
        } else {
            self.collect_active_span_fields(explicit_parent)
        };

        match self.format {
            LogFormat::Json => {
                let ts = format_utc_timestamp_millis(SystemTime::now());
                let level = match *meta.level() {
                    Level::ERROR => "error",
                    Level::WARN => "warn",
                    Level::INFO => "info",
                    Level::DEBUG | Level::TRACE => "debug",
                };
                let message = visitor
                    .message
                    .filter(|m| !m.is_empty())
                    .unwrap_or_else(|| meta.target().to_owned());

                let mut obj = JsonMap::with_capacity(8 + span_fields.len() + visitor.fields.len());
                obj.insert(String::from("timestamp"), JsonValue::String(ts));
                obj.insert(String::from("level"), JsonValue::String(level.to_owned()));
                obj.insert(
                    String::from("service"),
                    JsonValue::String(self.service.clone()),
                );
                obj.insert(String::from("message"), JsonValue::String(message));
                obj.insert(
                    String::from("target"),
                    JsonValue::String(meta.target().to_owned()),
                );

                for (k, v) in span_fields {
                    if !matches!(
                        k.as_str(),
                        "timestamp" | "level" | "service" | "message" | "target"
                    ) {
                        obj.insert(k, v);
                    }
                }
                for (k, v) in visitor.fields {
                    if !matches!(
                        k.as_str(),
                        "timestamp" | "level" | "service" | "message" | "target"
                    ) {
                        obj.insert(k, v);
                    }
                }

                if let Ok(line) = serde_json::to_string(&JsonValue::Object(obj)) {
                    self.sink.write_line(&line);
                }
            }
            LogFormat::Text => {
                let ts = format_utc_timestamp(SystemTime::now());
                let level = match *meta.level() {
                    Level::ERROR => "ERROR",
                    Level::WARN => "WARN",
                    Level::INFO => "INFO",
                    Level::DEBUG => "DEBUG",
                    Level::TRACE => "TRACE",
                };
                let mut line = String::with_capacity(128);
                let _ = write!(line, "{ts} {level} {}:", meta.target());
                if let Some(msg) = visitor.message {
                    let _ = write!(line, " {msg}");
                }
                for (key, value) in span_fields {
                    let text_val = format_json_value_for_text(&value);
                    if text_val.contains(' ') {
                        let _ = write!(line, " {key}=\"{text_val}\"");
                    } else {
                        let _ = write!(line, " {key}={text_val}");
                    }
                }
                for (key, value) in visitor.fields {
                    let text_val = format_json_value_for_text(&value);
                    if text_val.contains(' ') {
                        let _ = write!(line, " {key}=\"{text_val}\"");
                    } else {
                        let _ = write!(line, " {key}={text_val}");
                    }
                }
                self.sink.write_line(&line);
            }
        }
    }

    fn enter(&self, span: &Id) {
        let id = span.into_u64();
        CURRENT_SPAN_STACK.with(|stack| {
            stack.borrow_mut().push(id);
        });
    }

    fn exit(&self, span: &Id) {
        let id = span.into_u64();
        CURRENT_SPAN_STACK.with(|stack| {
            let mut guard = stack.borrow_mut();
            if let Some(pos) = guard.iter().rposition(|&item| item == id) {
                guard.remove(pos);
            }
        });
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn t_f_func_04b_env_filter_honors_default_and_rust_log_directives() {
        let default_info = EnvLogFilter::parse(LogLevel::Info, None);
        assert!(default_info.allows("unleashd", &Level::INFO));
        assert!(default_info.allows("unleashd", &Level::WARN));
        assert!(!default_info.allows("unleashd", &Level::DEBUG));

        let default_warn = EnvLogFilter::parse(LogLevel::Warn, None);
        assert!(default_warn.allows("unleash", &Level::WARN));
        assert!(!default_warn.allows("unleash", &Level::INFO));

        let custom = EnvLogFilter::parse(
            LogLevel::Warn,
            Some("error,unleash_daemon=info,unleash_daemon::ipc=debug,invalid_token"),
        );
        assert!(!custom.allows("other_crate", &Level::WARN));
        assert!(custom.allows("other_crate", &Level::ERROR));
        assert!(custom.allows("unleash_daemon", &Level::INFO));
        assert!(!custom.allows("unleash_daemon", &Level::DEBUG));
        assert!(custom.allows("unleash_daemon::ipc::server", &Level::DEBUG));
        assert!(!custom.allows("unleash_daemon::ipc::server", &Level::TRACE));

        let disabled = EnvLogFilter::parse(LogLevel::Info, Some("off"));
        assert!(!disabled.allows("unleashd", &Level::ERROR));
        assert_eq!(disabled.max_level(), LevelFilter::OFF);
    }

    #[test]
    fn t_f_func_04b_utc_timestamp_formats_epoch_and_modern_dates() {
        assert_eq!(format_utc_timestamp(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        // 2024-02-29T12:34:56Z (année bissextile) = 1709210096
        let leap = UNIX_EPOCH + Duration::from_secs(1_709_210_096);
        assert_eq!(format_utc_timestamp(leap), "2024-02-29T12:34:56Z");
        let leap_ms = leap + Duration::from_millis(42);
        assert_eq!(
            format_utc_timestamp_millis(leap_ms),
            "2024-02-29T12:34:56.042Z"
        );
    }

    #[test]
    fn t_f_func_04b_subscriber_redacts_secrets_and_neutralizes_control_chars() {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let filter = EnvLogFilter::parse(LogLevel::Info, None);
        let subscriber = StderrTracingSubscriber::with_buffer(filter, Arc::clone(&buffer));

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(
                daemon_epoch = 7_u64,
                api_key = "sk-live-super-secret-value",
                client_secret = "top-secret-client",
                cookie = "__Host-unleash_session=abc123",
                detail = "Authorization: Bearer eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiIxMjM0NTYifQ.sig1234567890",
                note = "line1\nforged\x1b[31m",
                "Daemon prêt"
            );
            tracing::debug!("Ne doit pas apparaître en niveau info");
        });

        let text = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        assert!(text.contains("INFO "), "niveau INFO attendu : {text}");
        assert!(text.contains("Daemon prêt"), "message attendu : {text}");
        assert!(
            text.contains("daemon_epoch=7"),
            "champ sûr attendu : {text}"
        );
        assert!(
            text.contains("api_key=[REDACTED]"),
            "api_key doit être rédigé : {text}"
        );
        assert!(
            text.contains("client_secret=[REDACTED]"),
            "client_secret doit être rédigé : {text}"
        );
        assert!(
            text.contains("cookie=[REDACTED]"),
            "cookie doit être rédigé : {text}"
        );
        assert!(
            text.contains("detail=[REDACTED]"),
            "Bearer/JWT doit être rédigé : {text}"
        );
        for forbidden in [
            "sk-live-super-secret-value",
            "top-secret-client",
            "abc123",
            "eyJhbGci",
            "Ne doit pas apparaître",
            "\x1b[31m",
        ] {
            assert!(
                !text.contains(forbidden),
                "fuite ou échappement interdit `{forbidden}` dans : {text}"
            );
        }
        assert_eq!(
            text.lines().count(),
            1,
            "les sauts de ligne doivent être neutralisés : {text}"
        );
    }

    #[test]
    fn astra_195_trace_admission_and_text_label_survive_json_normalization() {
        let emit = || {
            tracing::error!(target: "fixture_dependency", "error-event");
            tracing::warn!(target: "fixture_dependency", "warn-event");
            tracing::info!(target: "fixture_dependency", "info-event");
            tracing::debug!(target: "fixture_dependency", "debug-event");
            tracing::trace!(target: "fixture_dependency", "trace-event");
            tracing::trace!(target: "other_dependency", "other-trace-event");
        };
        let profiles = [
            None,
            Some("debug"),
            Some("trace"),
            Some("info,fixture_dependency=trace"),
        ];
        let actual: Vec<_> = profiles
            .into_iter()
            .map(|directive| {
                let buffer = Arc::new(Mutex::new(Vec::new()));
                let filter = EnvLogFilter::parse(LogLevel::Info, directive);
                let subscriber = StderrTracingSubscriber::with_json_buffer(
                    "unleash",
                    filter,
                    Arc::clone(&buffer),
                );
                tracing::subscriber::with_default(subscriber, emit);
                String::from_utf8(buffer.lock().unwrap().clone())
                    .unwrap()
                    .lines()
                    .map(|line| {
                        let event: JsonValue = serde_json::from_str(line).unwrap();
                        event.get("level").unwrap().as_str().unwrap().to_owned()
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(
            actual,
            [
                vec!["error", "warn", "info"],
                vec!["error", "warn", "info", "debug"],
                vec!["error", "warn", "info", "debug", "debug", "debug"],
                vec!["error", "warn", "info", "debug", "debug"],
            ]
        );

        let buffer = Arc::new(Mutex::new(Vec::new()));
        let filter = EnvLogFilter::parse(LogLevel::Info, Some("trace"));
        let subscriber = StderrTracingSubscriber::with_buffer(filter, Arc::clone(&buffer));
        tracing::subscriber::with_default(subscriber, emit);
        let text = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        assert!(text.contains(" TRACE fixture_dependency: trace-event"));
    }

    #[test]
    fn t_m45_json_format_emits_canonical_ndjson_with_span_inheritance_and_zero_secrets() {
        assert_eq!(resolve_log_format(Some("json"), false), LogFormat::Json);
        assert_eq!(resolve_log_format(Some("pretty"), true), LogFormat::Text);
        assert_eq!(resolve_log_format(None, true), LogFormat::Json);
        assert_eq!(resolve_log_format(None, false), LogFormat::Text);

        let buffer = Arc::new(Mutex::new(Vec::new()));
        let filter = EnvLogFilter::parse(LogLevel::Info, None);
        let subscriber =
            StderrTracingSubscriber::with_json_buffer("unleash-web", filter, Arc::clone(&buffer));

        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!(
                "http.request",
                request_id = "req-test-chain-1234",
                trace_id = "4bf92f3577b34da6a3ce929d0e0e4736",
                span_id = "00f067aa0ba902b7",
                tenant_id = "entreprise-a"
            );
            let _entered = span.enter();
            tracing::info!(
                http_method = "GET",
                http_path = "/api/v1/auth/status?token=secret123&code=abc",
                http_status = 200_u16,
                duration_ms = 14_u64,
                authorization = "Bearer top-secret-token-value-1234567890",
                cookie = "__Host-unleash_session=cookie-secret",
                "http.request.completed"
            );
        });

        let raw = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), 1, "exactement 1 ligne NDJSON attendue : {raw}");
        let parsed: JsonValue = serde_json::from_str(lines[0]).expect("NDJSON valide");
        let ts = parsed["timestamp"].as_str().expect("timestamp");
        assert!(
            ts.ends_with('Z') && ts.contains('T') && ts.len() == 24,
            "timestamp RFC 3339 millisecondes Z attendu, observé {ts}"
        );
        assert_eq!(parsed["level"].as_str(), Some("info"));
        assert_eq!(parsed["service"].as_str(), Some("unleash-web"));
        assert_eq!(parsed["message"].as_str(), Some("http.request.completed"));
        assert_eq!(parsed["request_id"].as_str(), Some("req-test-chain-1234"));
        assert_eq!(
            parsed["trace_id"].as_str(),
            Some("4bf92f3577b34da6a3ce929d0e0e4736")
        );
        assert_eq!(parsed["span_id"].as_str(), Some("00f067aa0ba902b7"));
        assert_eq!(parsed["tenant_id"].as_str(), Some("entreprise-a"));
        assert_eq!(parsed["http_method"].as_str(), Some("GET"));
        assert_eq!(parsed["http_path"].as_str(), Some("/api/v1/auth/status"));
        assert_eq!(parsed["http_status"].as_u64(), Some(200));
        assert_eq!(parsed["duration_ms"].as_u64(), Some(14));
        assert_eq!(parsed["authorization"].as_str(), Some("[REDACTED]"));
        assert_eq!(parsed["cookie"].as_str(), Some("[REDACTED]"));
        for secret in [
            "secret123",
            "top-secret-token-value-1234567890",
            "cookie-secret",
            "code=abc",
        ] {
            assert!(
                !raw.contains(secret),
                "fuite de secret `{secret}` dans : {raw}"
            );
        }
    }

    #[test]
    fn t_m45_trace_context_validates_request_id_and_w3c_traceparent() {
        assert_eq!(
            validate_request_id("req-test-chain-1234").as_deref(),
            Some("req-test-chain-1234")
        );
        assert!(validate_request_id("short").is_none());
        assert!(validate_request_id("req-bad\r\nforged").is_none());
        assert!(validate_request_id("req-bad space").is_none());

        let tp = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        assert_eq!(
            parse_traceparent(tp),
            Some((
                String::from("4bf92f3577b34da6a3ce929d0e0e4736"),
                String::from("00f067aa0ba902b7"),
            ))
        );
        assert!(
            parse_traceparent("00-00000000000000000000000000000000-00f067aa0ba902b7-01").is_none()
        );
        assert!(
            parse_traceparent("00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01").is_none()
        );
        assert!(parse_traceparent("invalid").is_none());

        let ctx = TraceContext::from_incoming(
            Some("req-test-chain-1234"),
            Some(tp),
            Some("entreprise-a"),
        );
        assert_eq!(ctx.request_id, "req-test-chain-1234");
        assert_eq!(ctx.trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(ctx.parent_span_id.as_deref(), Some("00f067aa0ba902b7"));
        assert_eq!(ctx.span_id.len(), 16);
        assert!(
            ctx.traceparent()
                .starts_with("00-4bf92f3577b34da6a3ce929d0e0e4736-")
        );

        let child = ctx.for_child_hop();
        assert_eq!(child.request_id, ctx.request_id);
        assert_eq!(child.trace_id, ctx.trace_id);
        assert_eq!(child.parent_span_id.as_deref(), Some(ctx.span_id.as_str()));
        assert_ne!(child.span_id, ctx.span_id);

        let fallback = TraceContext::from_incoming(Some("bad\nheader"), Some("bad"), Some("a@b.c"));
        assert!(fallback.request_id.starts_with("req_"));
        assert!(validate_request_id(&fallback.request_id).is_some());
        assert!(validate_trace_id(&fallback.trace_id).is_some());
        assert!(fallback.parent_span_id.is_none());
        assert!(fallback.tenant_id.is_none());
    }
}
