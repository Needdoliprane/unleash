// SPDX-License-Identifier: Apache-2.0
//! Profil d'authentification `one_time_code` (`ADR-27`, `INV-052`).
//!
//! - Génère un code cryptographique aléatoire de `128 bits` d'entropie (`getrandom`).
//! - Ne conserve en mémoire que son empreinte SHA-256 (jamais le code en clair) et un préfixe
//!   d'audit non secret `otp:<8-hex>` dérivé par second hachage.
//! - Vérification en temps constant, invalidation atomique dès le premier échange (`single_use`),
//!   expiration sur horloge monotone (`Instant`), révocation explicite et écriture optionnelle
//!   dans un fichier privé `0600`.

use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use subtle::ConstantTimeEq as _;
use unleash_platform::{assert_not_under_claude, write_private_file_atomic};
use zeroize::Zeroizing;

use crate::config::OneTimeCodeConfig;
use crate::error::WebError;
use crate::session::sha256_digest;

/// Motif typé de rejet lors de la vérification d'un code unique.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OtpRejectReason {
    /// Code incorrect.
    Invalid,
    /// Code expiré (`code_ttl_secs` dépassé).
    Expired,
    /// Code déjà consommé (`single_use = true`).
    Consumed,
    /// Code explicitement révoqué.
    Revoked,
}

struct OtpState {
    code_sha256: [u8; 32],
    actor_label: String,
    expires_at: Instant,
    single_use: bool,
    consumed: bool,
    revoked: bool,
}

/// Authentificateur `one_time_code` (état borné en mémoire, zéro secret stocké en clair).
pub struct OtpAuthenticator {
    state: Mutex<OtpState>,
}

impl fmt::Debug for OtpAuthenticator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (actor, consumed, revoked) = self.state.lock().map_or_else(
            |_| (String::from("otp:unknown"), true, true),
            |g| (g.actor_label.clone(), g.consumed, g.revoked),
        );
        f.debug_struct("OtpAuthenticator")
            .field("actor_label", &actor)
            .field("consumed", &consumed)
            .field("revoked", &revoked)
            .finish()
    }
}

impl OtpAuthenticator {
    /// Initialise un code unique aléatoire `>= 128 bits`, l'écrit éventuellement en `0600` dans
    /// `config.output_file`, et retourne `(authentificateur, code_initial_opérateur)`.
    ///
    /// Le code retourné ne doit être exposé qu'une seule fois à l'opérateur (jamais dans `tracing`).
    ///
    /// # Errors
    /// Retourne [`WebError`] si `getrandom` ou l'écriture sécurisée `0600` échoue.
    pub fn generate(config: &OneTimeCodeConfig) -> Result<(Self, Zeroizing<String>), WebError> {
        let mut raw = Zeroizing::new([0u8; 16]);
        getrandom::fill(&mut *raw)
            .map_err(|err| WebError::Auth(format!("échec génération entropie OTP : {err}")))?;
        let hex_lower = Zeroizing::new(hex::encode(*raw));
        let formatted = format_otp_groups(hex_lower.as_str());

        let normalized = normalize_otp_input(&formatted);
        let code_sha256 = sha256_digest(normalized.as_bytes());
        let mut audit_input = Vec::with_capacity(6 + 32);
        audit_input.extend_from_slice(b"actor:");
        audit_input.extend_from_slice(&code_sha256);
        let audit_digest = sha256_digest(&audit_input);
        let actor_label = format!("otp:{}", hex::encode(&audit_digest[..4]));

        if let Some(ref output_path) = config.output_file {
            assert_not_under_claude(output_path)?;
            let mut file_body = Zeroizing::new(String::with_capacity(formatted.len() + 1));
            file_body.push_str(&formatted);
            file_body.push('\n');
            write_private_file_atomic(output_path, file_body.as_bytes()).map_err(WebError::from)?;
        }

        let auth = Self {
            state: Mutex::new(OtpState {
                code_sha256,
                actor_label,
                expires_at: Instant::now() + Duration::from_secs(config.code_ttl_secs),
                single_use: config.single_use,
                consumed: false,
                revoked: false,
            }),
        };
        Ok((auth, formatted))
    }

    /// Vérifie un code candidat en temps constant et le consomme atomiquement si `single_use = true`.
    ///
    /// # Errors
    /// Retourne [`OtpRejectReason`] si le code est révoqué, consommé, expiré ou invalide.
    pub fn verify_and_consume(&self, candidate: &str) -> Result<String, OtpRejectReason> {
        self.verify_and_consume_at(candidate, Instant::now())
    }

    /// Variante testable avec horloge explicite `now`.
    ///
    /// # Errors
    /// Retourne [`OtpRejectReason`] si le code est révoqué, consommé, expiré ou invalide.
    pub fn verify_and_consume_at(
        &self,
        candidate: &str,
        now: Instant,
    ) -> Result<String, OtpRejectReason> {
        let normalized = normalize_otp_input(candidate);
        let candidate_hash = sha256_digest(normalized.as_bytes());

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.revoked {
            return Err(OtpRejectReason::Revoked);
        }
        if guard.consumed {
            return Err(OtpRejectReason::Consumed);
        }
        if now >= guard.expires_at {
            return Err(OtpRejectReason::Expired);
        }

        let matched = bool::from(candidate_hash.ct_eq(&guard.code_sha256));
        if !matched {
            return Err(OtpRejectReason::Invalid);
        }
        if guard.single_use {
            guard.consumed = true;
        }
        Ok(guard.actor_label.clone())
    }

    /// Révoque immédiatement le code unique actif.
    pub fn revoke(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.revoked = true;
    }

    /// Retourne l'étiquette non secrète `otp:<8-hex>` associée à ce code.
    #[must_use]
    pub fn actor_label(&self) -> String {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .actor_label
            .clone()
    }
}

fn format_otp_groups(hex_lower: &str) -> Zeroizing<String> {
    let upper = Zeroizing::new(hex_lower.to_ascii_uppercase());
    let mut out = Zeroizing::new(String::with_capacity(upper.len() + 7));
    for (idx, ch) in upper.chars().enumerate() {
        if idx > 0 && idx % 4 == 0 {
            out.push('-');
        }
        out.push(ch);
    }
    out
}

fn normalize_otp_input(input: &str) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(input.len()));
    for ch in input.chars() {
        if !ch.is_whitespace() && ch != '-' {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn otp_single_use_ttl_and_revocation() {
        let cfg = OneTimeCodeConfig {
            code_ttl_secs: 60,
            single_use: true,
            output_file: None,
        };
        let (otp, code) = OtpAuthenticator::generate(&cfg).expect("otp gen");
        assert!(code.len() >= 32);
        assert!(!format!("{otp:?}").contains(code.as_str()));

        // Mauvais code refusé sans consommer le vrai
        assert_eq!(
            otp.verify_and_consume("0000-0000"),
            Err(OtpRejectReason::Invalid)
        );

        // Expiration refusée
        assert_eq!(
            otp.verify_and_consume_at(&code, Instant::now() + Duration::from_secs(61)),
            Err(OtpRejectReason::Expired)
        );

        // Premier échange valide -> succès puis consommé
        let actor = otp.verify_and_consume(&code).expect("valid first use");
        assert!(actor.starts_with("otp:"));
        assert_eq!(
            otp.verify_and_consume(&code),
            Err(OtpRejectReason::Consumed)
        );

        // Révocation explicite sur un code multi-usage
        let (otp2, code2) = OtpAuthenticator::generate(&OneTimeCodeConfig {
            code_ttl_secs: 60,
            single_use: false,
            output_file: None,
        })
        .expect("otp2");
        assert!(otp2.verify_and_consume(&code2).is_ok());
        otp2.revoke();
        assert_eq!(
            otp2.verify_and_consume(&code2),
            Err(OtpRejectReason::Revoked)
        );
    }
}
