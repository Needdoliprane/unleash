// SPDX-License-Identifier: Apache-2.0
//! Initialisation sûre du subscriber `tracing` sur `stderr` uniquement (`F-FUNC-04b`, `INV-052`).
//!
//! - Écrit **exclusivement** sur `stderr` (jamais sur `stdout`, préservant `--json` et `--ready-json`).
//! - Respecte `RUST_LOG` (niveau global et directives par cible `module=niveau`, ex. `warn,unleash_daemon=debug`).
//! - Applique une défense en profondeur `INV-052` : rédaction automatique des champs sensibles et
//!   des motifs de secrets avant toute émission, ainsi que neutralisation des sauts de ligne et
//!   séquences ANSI.

#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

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
    Stderr,
    Buffer(Arc<Mutex<Vec<u8>>>),
}

impl LogSink {
    fn write_line(&self, line: &str) {
        match self {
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

/// Subscriber `tracing` sans dépendance externe écrivant exclusivement sur `stderr` avec
/// rédaction défensive `INV-052`.
pub struct StderrTracingSubscriber {
    filter: EnvLogFilter,
    sink: LogSink,
    next_span_id: AtomicU64,
}

impl std::fmt::Debug for StderrTracingSubscriber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StderrTracingSubscriber")
            .field("filter", &self.filter)
            .finish_non_exhaustive()
    }
}

impl StderrTracingSubscriber {
    /// Construit un subscriber écrivant sur `stderr`.
    #[must_use]
    pub fn new(filter: EnvLogFilter) -> Self {
        Self {
            filter,
            sink: LogSink::Stderr,
            next_span_id: AtomicU64::new(1),
        }
    }

    /// Construit un subscriber capturant ses lignes dans un tampon mémoire (pour tests).
    #[must_use]
    pub fn with_buffer(filter: EnvLogFilter, buffer: Arc<Mutex<Vec<u8>>>) -> Self {
        Self {
            filter,
            sink: LogSink::Buffer(buffer),
            next_span_id: AtomicU64::new(1),
        }
    }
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
    let filter = EnvLogFilter::parse(default_level, rust_log);
    let subscriber = StderrTracingSubscriber::new(filter);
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

/// Formate un instant [`SystemTime`] en horodatage UTC ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn format_utc_timestamp(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map_or(0_i64, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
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

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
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
        || lower.contains("?key=")
        || lower.contains("&key=")
        || lower.contains("?api_key=")
        || lower.contains("&api_key=")
        || lower.contains("?token=")
        || lower.contains("&token=")
        || lower.contains("?access_token=")
        || lower.contains("&access_token=")
        || lower.contains("x-goog-api-key")
        || value.contains("-----BEGIN ")
        || value.contains("sk-")
        || value.contains("AIza")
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

struct EventFieldVisitor {
    message: Option<String>,
    fields: Vec<(String, String)>,
}

impl EventFieldVisitor {
    const fn new() -> Self {
        Self {
            message: None,
            fields: Vec::new(),
        }
    }

    fn record_formatted(&mut self, field: &Field, raw: &str) {
        let name = field.name();
        if name == "message" {
            self.message = Some(sanitize_for_log(raw));
            return;
        }
        let value = if is_sensitive_field_name(name) {
            String::from("[REDACTED]")
        } else {
            sanitize_for_log(raw)
        };
        self.fields.push((name.to_owned(), value));
    }
}

impl Visit for EventFieldVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.record_formatted(field, value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.record_formatted(field, &value.to_string());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.record_formatted(field, &value.to_string());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.record_formatted(field, &value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.record_formatted(field, &format!("{value:?}"));
    }
}

impl Subscriber for StderrTracingSubscriber {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.filter.allows(metadata.target(), metadata.level())
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(self.filter.max_level())
    }

    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        let id = self.next_span_id.fetch_add(1, Ordering::Relaxed).max(1);
        Id::from_u64(id)
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let meta = event.metadata();
        if !self.filter.allows(meta.target(), meta.level()) {
            return;
        }
        let mut visitor = EventFieldVisitor::new();
        event.record(&mut visitor);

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
        for (key, value) in visitor.fields {
            if value.contains(' ') {
                let _ = write!(line, " {key}=\"{value}\"");
            } else {
                let _ = write!(line, " {key}={value}");
            }
        }
        self.sink.write_line(&line);
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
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
}
