// SPDX-License-Identifier: Apache-2.0
//! Abstraction de saisie native masquée de secret (`REQ-SEC-003`, `BeginSecretImport`, `T-F017-003`).
//!
//! Fournit un contrat fermé ([`SecretPromptPort`]), un type mémoire protégé par `secrecy` et
//! `zeroize` qui ne révèle jamais le secret en `Debug`/`Display` ni par sérialisation
//! ([`RedactedSecretInput`]), un adaptateur `TTY` sans écho fondé sur `crossterm`
//! ([`TtySecretPrompt`]) avec restauration `RAII` du mode terminal, ainsi qu'un double déterministe
//! en mémoire ([`ScriptedSecretPrompt`]) pour les tests de `BeginSecretImport`.

use core::fmt;
use std::collections::VecDeque;
use std::io::{IsTerminal, Write};
use std::sync::Mutex;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, read};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use secrecy::{ExposeSecret, SecretString};
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

/// Taille maximale par défaut d'un secret saisi via [`SecretPromptPort`] (8 Kio).
pub const DEFAULT_MAX_SECRET_BYTES: usize = 8192;

/// Plafond supérieur absolu accepté par [`SecretPromptRequest::validate`] (64 Kio).
pub const MAX_SECRET_PROMPT_BYTES: usize = 64 * 1024;

/// Erreur typée émise lors d'une demande de saisie masquée de secret.
///
/// Aucune variante ne contient jamais de caractère saisi ni d'octet du secret.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum SecretPromptError {
    /// Paramètres de requête de saisie invalides (libellé vide, injection ANSI, taille nulle).
    #[error("Requête de saisie masquée invalide : {reason}")]
    InvalidRequest {
        /// Motif du rejet (sans contenu secret).
        reason: String,
    },
    /// Erreur I/O sur le terminal interactif (aucun octet du secret inclus).
    #[error("Erreur I/O lors de la saisie masquée sur terminal : {reason}")]
    Io {
        /// Détail d'erreur OS/terminal.
        reason: String,
    },
}

/// Demande typée de saisie masquée de secret destinée à [`SecretPromptPort`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretPromptRequest {
    /// Libellé non secret affiché à l'utilisateur avant lecture sans écho.
    pub prompt_label: String,
    /// Intention métier non secrète associée (ex. `BeginSecretImport:openai`).
    pub purpose: String,
    /// Plafond strict d'octets `UTF-8` acceptés en mémoire.
    pub max_bytes: usize,
    /// Autorise une entrée vide (`false` par défaut).
    pub allow_empty: bool,
}

impl SecretPromptRequest {
    /// Construit une demande de saisie masquée avec les bornes de sécurité par défaut.
    #[must_use]
    pub fn new(prompt_label: impl Into<String>, purpose: impl Into<String>) -> Self {
        Self {
            prompt_label: prompt_label.into(),
            purpose: purpose.into(),
            max_bytes: DEFAULT_MAX_SECRET_BYTES,
            allow_empty: false,
        }
    }

    /// Configure le plafond maximal d'octets acceptés pour la saisie.
    #[must_use]
    pub const fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Indique si une entrée vide peut être soumise sans rejet.
    #[must_use]
    pub const fn with_allow_empty(mut self, allow_empty: bool) -> Self {
        self.allow_empty = allow_empty;
        self
    }

    /// Valide les métadonnées de la demande avant toute interaction terminal.
    ///
    /// # Errors
    /// Retourne [`SecretPromptError::InvalidRequest`] si le libellé ou l'intention sont vides,
    /// contiennent des caractères de contrôle (`\0`, `\n`, `\r`, `\x1b`), ou si
    /// `max_bytes == 0 || max_bytes > MAX_SECRET_PROMPT_BYTES`.
    pub fn validate(&self) -> Result<(), SecretPromptError> {
        if self.prompt_label.trim().is_empty() {
            return Err(SecretPromptError::InvalidRequest {
                reason: String::from("prompt_label ne doit pas être vide"),
            });
        }
        if self.purpose.trim().is_empty() {
            return Err(SecretPromptError::InvalidRequest {
                reason: String::from("purpose ne doit pas être vide"),
            });
        }
        if self.max_bytes == 0 || self.max_bytes > MAX_SECRET_PROMPT_BYTES {
            return Err(SecretPromptError::InvalidRequest {
                reason: format!(
                    "max_bytes doit être compris entre 1 et {MAX_SECRET_PROMPT_BYTES}"
                ),
            });
        }
        if contains_control_chars(&self.prompt_label) || contains_control_chars(&self.purpose) {
            return Err(SecretPromptError::InvalidRequest {
                reason: String::from("caractères de contrôle ou séquences ANSI interdits"),
            });
        }
        Ok(())
    }
}

fn contains_control_chars(value: &str) -> bool {
    value.chars().any(char::is_control)
}

/// Secret saisi en mémoire protégée (`secrecy::SecretString` + `zeroize::Zeroize`),
/// intégralement masqué en `Debug` et `Display` et non sérialisable.
#[derive(Clone)]
pub struct RedactedSecretInput {
    secret: SecretString,
}

impl RedactedSecretInput {
    /// Encapsule un secret brut dans [`SecretString`] avec capacité exacte, en zéroïsant
    /// le tampon source fourni.
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Self {
        let mut owned = raw.into();
        let mut exact = String::with_capacity(owned.len());
        exact.push_str(&owned);
        owned.zeroize();
        Self {
            secret: SecretString::from(exact),
        }
    }

    /// Transfère un tampon `Zeroizing<String>` dans un tampon de capacité exacte avant de
    /// zéroïser intégralement le tampon pré-alloué source.
    #[must_use]
    pub fn from_zeroizing(mut raw: Zeroizing<String>) -> Self {
        let mut exact = String::with_capacity(raw.len());
        exact.push_str(&raw);
        raw.zeroize();
        Self {
            secret: SecretString::from(exact),
        }
    }

    /// Accès restreint destiné exclusivement au dépôt immédiat dans [`crate::KeyringPort`].
    #[must_use]
    pub fn expose_for_vault(&self) -> &str {
        self.secret.expose_secret()
    }

    /// Extrait le [`SecretString`] sous-jacent pour transfert vers le coffre OS.
    #[must_use]
    pub fn into_secret_string(self) -> SecretString {
        self.secret
    }

    /// Indique si le secret saisi est vide.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.secret.expose_secret().is_empty()
    }
}

impl Zeroize for RedactedSecretInput {
    fn zeroize(&mut self) {
        self.secret.zeroize();
    }
}

impl fmt::Debug for RedactedSecretInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RedactedSecretInput([REDACTED])")
    }
}

impl fmt::Display for RedactedSecretInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Issue fermée d'une opération de saisie masquée de secret (`REQ-SEC-003`).
#[non_exhaustive]
pub enum SecretPromptOutcome {
    /// Secret saisi en mode masqué, prêt pour transfert immédiat au coffre OS.
    Submitted(RedactedSecretInput),
    /// Saisie annulée explicitement par l'utilisateur (`Esc`, `Ctrl-C`, `Ctrl-D`), tampon effacé.
    Cancelled,
    /// Aucun terminal interactif (`TTY`) disponible : aucun repli en lecture claire.
    NoInteractiveTty,
    /// Entrée vide soumise alors que `allow_empty` vaut `false`.
    EmptyRejected,
    /// Entrée ayant dépassé `max_bytes`, tampon partiel zéroïsé et rejeté.
    TooLong {
        /// Borne maximale configurée en octets.
        max_bytes: usize,
    },
}

impl fmt::Debug for SecretPromptOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Submitted(input) => f.debug_tuple("Submitted").field(input).finish(),
            Self::Cancelled => f.write_str("Cancelled"),
            Self::NoInteractiveTty => f.write_str("NoInteractiveTty"),
            Self::EmptyRejected => f.write_str("EmptyRejected"),
            Self::TooLong { max_bytes } => f
                .debug_struct("TooLong")
                .field("max_bytes", max_bytes)
                .finish(),
        }
    }
}

/// Port abstrait de saisie native masquée de secret hors `WebView`/logs/arguments.
pub trait SecretPromptPort: Send + Sync {
    /// Demande à l'utilisateur de saisir un secret sans écho visuel et retourne une issue typée.
    ///
    /// # Errors
    /// Retourne [`SecretPromptError`] si la requête est invalide ou si le terminal échoue.
    fn prompt_masked_secret(
        &self,
        request: &SecretPromptRequest,
    ) -> Result<SecretPromptOutcome, SecretPromptError>;
}

/// État intermédiaire produit par la machine à états déterministe du tampon `TTY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretBufferOutcome {
    /// Continuer la lecture d'événements clavier.
    Continue,
    /// Validation par `Entrée` prête à être soumise.
    Submit,
    /// Validation par `Entrée` rejetée car tampon vide et `allow_empty == false`.
    EmptyRejected,
    /// Annulation utilisateur (`Esc`, `Ctrl-C`, `Ctrl-D`), tampon zéroïsé.
    Cancelled,
    /// Dépassement de `max_bytes`, tampon zéroïsé.
    TooLong,
}

/// Traite de façon pure un événement clavier `crossterm` dans un tampon secret sans écho.
///
/// Utilisé par [`TtySecretPrompt`] et directement testable sans `TTY` réel.
pub fn evaluate_tty_key_event(
    buf: &mut String,
    key: KeyEvent,
    max_bytes: usize,
    allow_empty: bool,
) -> SecretBufferOutcome {
    if key.kind == KeyEventKind::Release {
        return SecretBufferOutcome::Continue;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if key.code == KeyCode::Esc || (ctrl && matches!(key.code, KeyCode::Char('c' | 'd'))) {
        buf.zeroize();
        return SecretBufferOutcome::Cancelled;
    }
    match key.code {
        KeyCode::Enter => {
            if buf.is_empty() && !allow_empty {
                SecretBufferOutcome::EmptyRejected
            } else {
                SecretBufferOutcome::Submit
            }
        }
        KeyCode::Backspace => {
            let _ = buf.pop();
            SecretBufferOutcome::Continue
        }
        KeyCode::Char(ch) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
            if ch.is_control() {
                return SecretBufferOutcome::Continue;
            }
            if buf.len().saturating_add(ch.len_utf8()) > max_bytes {
                buf.zeroize();
                return SecretBufferOutcome::TooLong;
            }
            buf.push(ch);
            SecretBufferOutcome::Continue
        }
        _ => SecretBufferOutcome::Continue,
    }
}

/// Traite de façon pure un collage `Event::Paste` en filtrant les retours chariot et bornant `max_bytes`.
pub fn evaluate_tty_paste(
    buf: &mut String,
    pasted: &str,
    max_bytes: usize,
) -> SecretBufferOutcome {
    for ch in pasted.chars() {
        if matches!(ch, '\r' | '\n') || ch.is_control() {
            continue;
        }
        if buf.len().saturating_add(ch.len_utf8()) > max_bytes {
            buf.zeroize();
            return SecretBufferOutcome::TooLong;
        }
        buf.push(ch);
    }
    SecretBufferOutcome::Continue
}

struct RawModeGuard;

impl RawModeGuard {
    fn enter() -> Result<Self, SecretPromptError> {
        enable_raw_mode().map_err(|err| SecretPromptError::Io {
            reason: format!("impossible d'activer le mode raw du terminal : {err}"),
        })?;
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
    }
}

/// Adaptateur réel de saisie masquée sur terminal interactif `TTY` (`crossterm` raw mode sans écho).
#[derive(Debug, Default, Clone, Copy)]
pub struct TtySecretPrompt;

impl TtySecretPrompt {
    /// Crée un adaptateur de saisie masquée sur `TTY`.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl SecretPromptPort for TtySecretPrompt {
    fn prompt_masked_secret(
        &self,
        request: &SecretPromptRequest,
    ) -> Result<SecretPromptOutcome, SecretPromptError> {
        request.validate()?;

        if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
            return Ok(SecretPromptOutcome::NoInteractiveTty);
        }

        let mut stderr = std::io::stderr();
        let prompt_line = format!("{}: ", request.prompt_label);
        stderr
            .write_all(prompt_line.as_bytes())
            .and_then(|()| stderr.flush())
            .map_err(|err| SecretPromptError::Io {
                reason: format!("échec écriture invite terminal : {err}"),
            })?;

        let _raw_guard = RawModeGuard::enter()?;
        let mut buffer = Zeroizing::new(String::with_capacity(request.max_bytes));

        let outcome = loop {
            let event = read().map_err(|err| SecretPromptError::Io {
                reason: format!("échec lecture clavier raw mode : {err}"),
            })?;
            let step = match event {
                Event::Key(key) => {
                    evaluate_tty_key_event(&mut buffer, key, request.max_bytes, request.allow_empty)
                }
                Event::Paste(pasted) => {
                    let res = evaluate_tty_paste(&mut buffer, &pasted, request.max_bytes);
                    // Zeroiser l'éventuel fragment transitoire issu de Crossterm.
                    let mut owned = pasted;
                    owned.zeroize();
                    res
                }
                Event::Resize(_, _) | Event::FocusGained | Event::FocusLost | Event::Mouse(_) => {
                    SecretBufferOutcome::Continue
                }
            };

            match step {
                SecretBufferOutcome::Continue => {}
                SecretBufferOutcome::Submit => {
                    break SecretPromptOutcome::Submitted(RedactedSecretInput::from_zeroizing(
                        buffer,
                    ));
                }
                SecretBufferOutcome::EmptyRejected => break SecretPromptOutcome::EmptyRejected,
                SecretBufferOutcome::Cancelled => break SecretPromptOutcome::Cancelled,
                SecretBufferOutcome::TooLong => {
                    break SecretPromptOutcome::TooLong {
                        max_bytes: request.max_bytes,
                    };
                }
            }
        };

        let _ = stderr.write_all(b"\r\n").and_then(|()| stderr.flush());
        Ok(outcome)
    }
}

enum ScriptedAction {
    Submit(Zeroizing<String>),
    Cancelled,
    NoInteractiveTty,
    EmptyRejected,
    TooLong,
    IoError(String),
}

/// Double testable en mémoire de [`SecretPromptPort`] pour `BeginSecretImport` / `T-F017-003`.
///
/// Conserve les secrets scriptés uniquement dans des tampons `Zeroizing<String>` et masque
/// totalement tout contenu dans `Debug`.
#[derive(Default)]
pub struct ScriptedSecretPrompt {
    actions: Mutex<VecDeque<ScriptedAction>>,
    recorded_requests: Mutex<Vec<SecretPromptRequest>>,
}

impl fmt::Debug for ScriptedSecretPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let queued_count = self.actions.lock().map_or(0, |guard| guard.len());
        let request_count = self.recorded_requests.lock().map_or(0, |guard| guard.len());
        f.debug_struct("ScriptedSecretPrompt")
            .field("queued_actions", &queued_count)
            .field("recorded_requests", &request_count)
            .field("secrets", &"[REDACTED]")
            .finish()
    }
}

impl ScriptedSecretPrompt {
    /// Crée un double vide en mémoire (retourne `Cancelled` par défaut si la file est vide).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn push_action(&self, action: ScriptedAction) {
        let mut guard = self
            .actions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push_back(action);
    }

    /// Programme la soumission d'un secret pour le prochain appel.
    pub fn push_secret(&self, secret: &str) {
        self.push_action(ScriptedAction::Submit(Zeroizing::new(secret.to_owned())));
    }

    /// Programme une annulation utilisateur pour le prochain appel.
    pub fn push_cancelled(&self) {
        self.push_action(ScriptedAction::Cancelled);
    }

    /// Programme l'absence de terminal interactif (`NoInteractiveTty`).
    pub fn push_no_tty(&self) {
        self.push_action(ScriptedAction::NoInteractiveTty);
    }

    /// Programme une soumission vide rejetée (`EmptyRejected`).
    pub fn push_empty_rejected(&self) {
        self.push_action(ScriptedAction::EmptyRejected);
    }

    /// Programme un dépassement de taille maximale (`TooLong`).
    pub fn push_too_long(&self) {
        self.push_action(ScriptedAction::TooLong);
    }

    /// Programme une erreur I/O terminal pour le prochain appel.
    pub fn push_io_error(&self, reason: impl Into<String>) {
        self.push_action(ScriptedAction::IoError(reason.into()));
    }

    /// Retourne la liste des requêtes non secrètes observées.
    #[must_use]
    pub fn recorded_requests(&self) -> Vec<SecretPromptRequest> {
        self.recorded_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl SecretPromptPort for ScriptedSecretPrompt {
    fn prompt_masked_secret(
        &self,
        request: &SecretPromptRequest,
    ) -> Result<SecretPromptOutcome, SecretPromptError> {
        request.validate()?;
        {
            let mut rec = self
                .recorded_requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rec.push(request.clone());
        }

        let next = self
            .actions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front();

        match next {
            Some(ScriptedAction::Submit(mut raw)) => {
                if raw.len() > request.max_bytes {
                    raw.zeroize();
                    return Ok(SecretPromptOutcome::TooLong {
                        max_bytes: request.max_bytes,
                    });
                }
                if raw.is_empty() && !request.allow_empty {
                    return Ok(SecretPromptOutcome::EmptyRejected);
                }
                Ok(SecretPromptOutcome::Submitted(
                    RedactedSecretInput::from_zeroizing(raw),
                ))
            }
            Some(ScriptedAction::Cancelled) | None => Ok(SecretPromptOutcome::Cancelled),
            Some(ScriptedAction::NoInteractiveTty) => Ok(SecretPromptOutcome::NoInteractiveTty),
            Some(ScriptedAction::EmptyRejected) => Ok(SecretPromptOutcome::EmptyRejected),
            Some(ScriptedAction::TooLong) => Ok(SecretPromptOutcome::TooLong {
                max_bytes: request.max_bytes,
            }),
            Some(ScriptedAction::IoError(reason)) => Err(SecretPromptError::Io { reason }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_validation_rejects_empty_zero_max_and_ansi_control_chars() {
        assert!(matches!(
            SecretPromptRequest::new("", "purpose").validate(),
            Err(SecretPromptError::InvalidRequest { .. })
        ));
        assert!(matches!(
            SecretPromptRequest::new("Label", "").validate(),
            Err(SecretPromptError::InvalidRequest { .. })
        ));
        assert!(matches!(
            SecretPromptRequest::new("Label", "purpose")
                .with_max_bytes(0)
                .validate(),
            Err(SecretPromptError::InvalidRequest { .. })
        ));
        assert!(matches!(
            SecretPromptRequest::new("Label", "purpose")
                .with_max_bytes(MAX_SECRET_PROMPT_BYTES + 1)
                .validate(),
            Err(SecretPromptError::InvalidRequest { .. })
        ));
        assert!(
            SecretPromptRequest::new("Label", "purpose")
                .with_max_bytes(MAX_SECRET_PROMPT_BYTES)
                .validate()
                .is_ok()
        );
        assert!(matches!(
            SecretPromptRequest::new("Label\x1b[31m", "purpose").validate(),
            Err(SecretPromptError::InvalidRequest { .. })
        ));
    }

    #[test]
    fn from_zeroizing_copies_exact_secret_and_zeroizes_source_buffer() {
        let mut buf = Zeroizing::new(String::with_capacity(256));
        buf.push_str("sk-exact-cap-test");
        let secret = RedactedSecretInput::from_zeroizing(buf);
        assert_eq!(secret.expose_for_vault(), "sk-exact-cap-test");
    }

    #[test]
    fn paste_evaluator_strips_newlines_and_enforces_max_bytes() {
        let mut buf = String::new();
        assert_eq!(
            evaluate_tty_paste(&mut buf, "tok_abc\r\n", 16),
            SecretBufferOutcome::Continue
        );
        assert_eq!(buf, "tok_abc");

        assert_eq!(
            evaluate_tty_paste(&mut buf, "_too_long_suffix", 10),
            SecretBufferOutcome::TooLong
        );
        assert!(buf.is_empty());
    }
}
