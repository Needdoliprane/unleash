// SPDX-License-Identifier: Apache-2.0
//! Pont optionnel write-only pour `BeginSecretImport` (`ADR-27`, `REQ-SEC-003`, `INV-052`).
//!
//! Désactivé par défaut (`allow_web_secret_write_only = false` -> endpoint non monté, `404`).
//! Lorsqu'il est explicitement activé sous HTTPS + authentification forte (`oidc` ou `password`),
//! il valide la session `BeginSecretImport` active enregistrée par `submit_command`, enveloppe
//! immédiatement `secret_value` dans `Zeroizing<String>`, persiste dans le [`KeyringPort`]
//! configuré sans jamais relire ni renvoyer d'octet secret, et audite `actor_label`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use secrecy::SecretString;
use serde::{Deserialize, Deserializer, Serialize};
use unleash_domain::SecretRef;
use unleash_gui_core::{BeginSecretImportMeta, current_unix_ms_nonneg};
use unleash_platform::{KeyringError, KeyringPort, MAX_SECRET_PROMPT_BYTES};
use zeroize::Zeroizing;

use crate::error::HttpApiError;

const MAX_TRACKED_SESSIONS: usize = 256;
const MAX_COMPLETED_TOMBSTONES: usize = 16_384;
const SESSION_TTL_MS: u64 = 600_000;
const MAX_IDENTIFIER_BYTES: usize = 128;
const MAX_PURPOSE_BYTES: usize = 512;

/// Chaîne secrète zéroïsée à la libération et masquée en `Debug`.
pub struct RedactedSecretInput(Zeroizing<String>);

impl RedactedSecretInput {
    /// Crée un conteneur zéroïsé autour d'un secret.
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for RedactedSecretInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED_SECRET]")
    }
}

impl<'de> Deserialize<'de> for RedactedSecretInput {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::new(raw))
    }
}

/// Requête fermée `POST /api/v1/secrets/import-write-only`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebSecretImportRequest {
    /// Identifiant de session retourné par `BeginSecretImport`.
    pub import_session_id: String,
    /// Identifiant logique non secret de la référence cible.
    pub secret_ref_id: String,
    /// Intention métier non secrète (`purpose`).
    pub purpose: String,
    /// Valeur secrète write-only (zéroïsée dès la fin du dépôt dans `KeyringPort`).
    pub secret_value: RedactedSecretInput,
}

/// État final non secret aligné sur `NativeSecretImportState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSecretImportState {
    /// Secret persisté avec succès dans le backend `KeyringPort`.
    Completed,
    /// Valeur vide rejetée.
    EmptyRejected,
    /// Valeur au-delà de `MAX_SECRET_PROMPT_BYTES` (`64 KiB`), rejetée et zéroïsée.
    TooLong,
}

/// Issue non secrète alignée champ pour champ sur `NativeSecretImportOutcome`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebSecretImportOutcome {
    /// Identifiant de session `BeginSecretImport`.
    pub import_session_id: String,
    /// Référence logique non secrète.
    pub secret_ref_id: String,
    /// État final de l'import.
    pub state: WebSecretImportState,
    /// Nombre d'octets acceptés (`0` hors état `completed`).
    pub byte_length_accepted: usize,
}

#[derive(Debug, Clone)]
struct BoundImportSession {
    target_ref: String,
    expected_purpose: Option<String>,
    expires_at_ms: u64,
    in_flight: bool,
}

/// Registre borné des sessions `BeginSecretImport` actives côté `unleash-web`.
#[derive(Debug, Default)]
pub(crate) struct WebSecretImportRegistry {
    sessions: BTreeMap<String, BoundImportSession>,
    completed: BTreeSet<String>,
}

impl WebSecretImportRegistry {
    fn purge_expired(&mut self, now_ms: u64) {
        self.sessions
            .retain(|_, entry| entry.in_flight || now_ms < entry.expires_at_ms);
    }

    pub(crate) fn register(&mut self, meta: &BeginSecretImportMeta) -> Result<(), HttpApiError> {
        let now_ms = current_unix_ms_nonneg();
        if self.completed.contains(&meta.session_id) {
            return Err(HttpApiError::bad_request(
                "Session d'import secrète déjà terminée.",
            ));
        }
        self.purge_expired(now_ms);
        if !self.sessions.contains_key(&meta.session_id)
            && (self.sessions.len() >= MAX_TRACKED_SESSIONS
                || self.completed.len() >= MAX_COMPLETED_TOMBSTONES)
        {
            return Err(HttpApiError::too_many_requests(
                "Capacité maximale de sessions d'import secrètes atteinte.",
                10,
            ));
        }
        self.sessions.insert(
            meta.session_id.clone(),
            BoundImportSession {
                target_ref: meta.target_ref.clone(),
                expected_purpose: meta.purpose.clone(),
                expires_at_ms: now_ms.saturating_add(SESSION_TTL_MS),
                in_flight: false,
            },
        );
        Ok(())
    }

    fn claim(&mut self, req: &WebSecretImportRequest) -> Result<SecretRef, HttpApiError> {
        validate_identifier(&req.import_session_id, "import_session_id")?;
        validate_identifier(&req.secret_ref_id, "secret_ref_id")?;
        if req.purpose.trim().is_empty()
            || req.purpose.len() > MAX_PURPOSE_BYTES
            || req.purpose.chars().any(char::is_control)
        {
            return Err(HttpApiError::bad_request("Champ purpose invalide."));
        }
        let secret_ref = SecretRef::new(req.secret_ref_id.clone())
            .map_err(|err| HttpApiError::bad_request(format!("secret_ref_id invalide : {err}")))?;

        if self.completed.contains(&req.import_session_id) {
            return Err(HttpApiError::bad_request(
                "import_session_id déjà consommé : rejeu refusé.",
            ));
        }
        let now_ms = current_unix_ms_nonneg();
        self.purge_expired(now_ms);

        let Some(entry) = self.sessions.get_mut(&req.import_session_id) else {
            return Err(HttpApiError::bad_request(
                "import_session_id inconnu, expiré ou non enregistré par BeginSecretImport.",
            ));
        };
        if entry.in_flight {
            return Err(HttpApiError::bad_request(
                "Import déjà en cours pour cet import_session_id.",
            ));
        }
        if entry.target_ref != req.secret_ref_id {
            return Err(HttpApiError::bad_request(
                "secret_ref_id divergent de la session BeginSecretImport enregistrée.",
            ));
        }
        if let Some(expected_purpose) = &entry.expected_purpose
            && expected_purpose != &req.purpose
        {
            return Err(HttpApiError::bad_request(
                "purpose divergent de la session BeginSecretImport enregistrée.",
            ));
        }
        entry.in_flight = true;
        Ok(secret_ref)
    }

    fn finish(&mut self, session_id: &str, completed: bool) {
        if completed {
            self.sessions.remove(session_id);
            self.completed.insert(session_id.to_owned());
        } else if let Some(entry) = self.sessions.get_mut(session_id) {
            entry.in_flight = false;
        }
    }
}

fn validate_identifier(value: &str, field: &str) -> Result<(), HttpApiError> {
    if value.is_empty()
        || value.trim() != value
        || value.len() > MAX_IDENTIFIER_BYTES
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
        || value.contains("..")
        || value.contains(['"', '\'', '\\'])
    {
        return Err(HttpApiError::bad_request(format!("{field} invalide.")));
    }
    Ok(())
}

/// Exécute un dépôt write-only validé dans `keyring` et zéroïse la valeur immédiatement.
pub(crate) async fn execute_write_only_secret_import(
    registry: &Arc<Mutex<WebSecretImportRegistry>>,
    keyring: &Arc<dyn KeyringPort>,
    actor_label: &str,
    req: WebSecretImportRequest,
) -> Result<WebSecretImportOutcome, HttpApiError> {
    let secret_ref = {
        let mut guard = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.claim(&req)?
    };

    let import_session_id = req.import_session_id.clone();
    let secret_ref_id = req.secret_ref_id.clone();
    let secret_len = req.secret_value.as_str().len();

    let outcome = if secret_len == 0 {
        WebSecretImportOutcome {
            import_session_id: import_session_id.clone(),
            secret_ref_id,
            state: WebSecretImportState::EmptyRejected,
            byte_length_accepted: 0,
        }
    } else if secret_len > MAX_SECRET_PROMPT_BYTES {
        WebSecretImportOutcome {
            import_session_id: import_session_id.clone(),
            secret_ref_id,
            state: WebSecretImportState::TooLong,
            byte_length_accepted: 0,
        }
    } else {
        let secret_buf = Zeroizing::new(req.secret_value.as_str().to_owned());
        let keyring_clone = Arc::clone(keyring);
        let store_res = tokio::task::spawn_blocking(move || {
            let mut owned = secret_buf;
            let secret = SecretString::from(std::mem::take(&mut *owned));
            keyring_clone.store(&secret_ref, secret)
        })
        .await
        .map_err(|_| HttpApiError::internal("Tâche de stockage du secret interrompue."))?;

        match store_res {
            Ok(()) => WebSecretImportOutcome {
                import_session_id: import_session_id.clone(),
                secret_ref_id,
                state: WebSecretImportState::Completed,
                byte_length_accepted: secret_len,
            },
            Err(err) => {
                let mut guard = registry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.finish(&import_session_id, false);
                return Err(map_keyring_error(&err));
            }
        }
    };

    drop(req);

    {
        let mut guard = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.finish(
            &import_session_id,
            outcome.state == WebSecretImportState::Completed,
        );
    }

    tracing::info!(
        actor = %actor_label,
        import_session_id = %outcome.import_session_id,
        secret_ref_id = %outcome.secret_ref_id,
        state = ?outcome.state,
        byte_length_accepted = outcome.byte_length_accepted,
        "Import secret write-only terminé (zéro octet secret journalisé)"
    );

    Ok(outcome)
}

fn map_keyring_error(err: &KeyringError) -> HttpApiError {
    match err {
        KeyringError::InvalidReference(_) => {
            HttpApiError::bad_request("Référence de secret invalide.")
        }
        KeyringError::Locked | KeyringError::AccessDenied { .. } => {
            HttpApiError::forbidden("Coffre de secrets verrouillé ou accès refusé.")
        }
        _ => HttpApiError::internal("Coffre de secrets indisponible."),
    }
}
