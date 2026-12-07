// SPDX-License-Identifier: Apache-2.0
//! Profil d'authentification `password` (Argon2id + comparaison temps constant, `ADR-27`).
//!
//! - Ne stocke jamais de mot de passe en clair.
//! - Compare le nom d'utilisateur en temps constant et exécute **toujours** la vérification
//!   Argon2id (contre un hash factice de mêmes paramètres si le nom d'utilisateur diverge)
//!   afin d'éliminer tout oracle de temps.
//! - Exécute le hachage CPU-intensif via `tokio::task::spawn_blocking`.

use std::fmt;
use std::sync::Arc;

use argon2::password_hash::{PasswordHash, PasswordHasher as _, PasswordVerifier as _, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

use crate::error::WebError;
use crate::session::constant_time_eq_str;

/// Nombre maximal de vérifications Argon2id exécutées simultanément (anti-saturation CPU/mémoire).
pub const MAX_CONCURRENT_ARGON2: usize = 4;

/// Authentificateur `password` basé sur Argon2id PHC.
pub struct PasswordAuthenticator {
    username: String,
    password_hash: Zeroizing<String>,
    dummy_hash: String,
    concurrency: Arc<Semaphore>,
}

impl fmt::Debug for PasswordAuthenticator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordAuthenticator")
            .field("username", &self.username)
            .field("password_hash", &"[REDACTED]")
            .field("available_permits", &self.concurrency.available_permits())
            .finish_non_exhaustive()
    }
}

impl PasswordAuthenticator {
    /// Initialise l'authentificateur à partir d'un nom d'utilisateur et d'un hash PHC Argon2id validé.
    ///
    /// # Errors
    /// Retourne [`WebError::Auth`] si le hash PHC n'est pas un Argon2id valide.
    pub fn new(username: String, password_hash: Zeroizing<String>) -> Result<Self, WebError> {
        Self::with_concurrency_limit(username, password_hash, MAX_CONCURRENT_ARGON2)
    }

    /// Initialise l'authentificateur avec un plafond explicite de vérifications Argon2id simultanées.
    ///
    /// # Errors
    /// Retourne [`WebError::Auth`] si le hash PHC n'est pas un Argon2id valide.
    pub fn with_concurrency_limit(
        username: String,
        password_hash: Zeroizing<String>,
        max_concurrent: usize,
    ) -> Result<Self, WebError> {
        let parsed = PasswordHash::new(password_hash.as_str())
            .map_err(|_| WebError::Auth(String::from("hash Argon2id PHC invalide")))?;
        if parsed.algorithm != Algorithm::Argon2id.ident() {
            return Err(WebError::Auth(String::from(
                "seul l'algorithme Argon2id est accepté",
            )));
        }
        let dummy_hash = build_matching_dummy_hash(&parsed)?;
        Ok(Self {
            username,
            password_hash,
            dummy_hash,
            concurrency: Arc::new(Semaphore::new(max_concurrent.max(1))),
        })
    }

    /// Vérifie `(candidate_username, candidate_password)` en temps constant sans bloquer l'exécuteur Tokio.
    ///
    /// Le mot de passe candidat est zéroïsé dès la fin de la vérification.
    ///
    /// # Errors
    /// Retourne [`WebError::RateLimited`] si le plafond concurrent Argon2id est saturé, ou
    /// [`WebError::Server`] si la tâche `spawn_blocking` Argon2id est interrompue.
    pub async fn verify(
        &self,
        candidate_username: String,
        candidate_password: Zeroizing<String>,
    ) -> Result<Option<String>, WebError> {
        let permit = Arc::clone(&self.concurrency)
            .try_acquire_owned()
            .map_err(|_| {
                WebError::RateLimited(String::from(
                    "plafond de vérifications Argon2id simultanées atteint",
                ))
            })?;
        let expected_user = self.username.clone();
        let real_hash = self.password_hash.clone();
        let dummy_hash = self.dummy_hash.clone();

        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let user_matches = constant_time_eq_str(&candidate_username, &expected_user);
            let target_hash_str = if user_matches {
                real_hash.as_str()
            } else {
                dummy_hash.as_str()
            };
            let verify_ok = PasswordHash::new(target_hash_str).is_ok_and(|parsed| {
                Argon2::default()
                    .verify_password(candidate_password.as_bytes(), &parsed)
                    .is_ok()
            });
            drop(candidate_password);
            if user_matches && verify_ok {
                Some(format!("password:{expected_user}"))
            } else {
                None
            }
        })
        .await
        .map_err(|err| {
            WebError::Server(format!(
                "tâche de vérification Argon2id interrompue : {err}"
            ))
        })
    }
}

fn build_matching_dummy_hash(real_parsed: &PasswordHash<'_>) -> Result<String, WebError> {
    let params = Params::try_from(real_parsed).unwrap_or_default();
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut salt_bytes = [0u8; 16];
    getrandom::fill(&mut salt_bytes)
        .map_err(|err| WebError::Auth(format!("échec génération sel factice Argon2id : {err}")))?;
    let salt = SaltString::encode_b64(&salt_bytes)
        .map_err(|err| WebError::Auth(format!("encodage sel factice Argon2id : {err}")))?;
    let mut dummy_secret = [0u8; 24];
    getrandom::fill(&mut dummy_secret).map_err(|err| {
        WebError::Auth(format!("échec génération secret factice Argon2id : {err}"))
    })?;
    let hashed = argon2
        .hash_password(&dummy_secret, &salt)
        .map_err(|err| WebError::Auth(format!("échec calcul hash factice Argon2id : {err}")))?;
    Ok(hashed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn password_authenticator_verifies_valid_and_rejects_wrong_user_or_password() {
        let params = Params::new(4096, 1, 1, None).expect("params");
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let salt = SaltString::encode_b64(b"0123456789abcdef").expect("salt");
        let hash = argon2
            .hash_password(b"s3cr3t-pass!", &salt)
            .expect("hash")
            .to_string();

        let auth = PasswordAuthenticator::new(String::from("admin"), Zeroizing::new(hash))
            .expect("init password auth");

        assert_eq!(
            auth.verify(
                String::from("admin"),
                Zeroizing::new(String::from("s3cr3t-pass!"))
            )
            .await
            .expect("verify"),
            Some(String::from("password:admin"))
        );
        assert_eq!(
            auth.verify(
                String::from("admin"),
                Zeroizing::new(String::from("wrong-pass"))
            )
            .await
            .expect("verify"),
            None
        );
        assert_eq!(
            auth.verify(
                String::from("other"),
                Zeroizing::new(String::from("s3cr3t-pass!"))
            )
            .await
            .expect("verify"),
            None
        );
    }

    #[tokio::test]
    async fn password_authenticator_enforces_concurrency_cap() {
        let params = Params::new(4096, 1, 1, None).expect("params");
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let salt = SaltString::encode_b64(b"0123456789abcdef").expect("salt");
        let hash = argon2
            .hash_password(b"s3cr3t-pass!", &salt)
            .expect("hash")
            .to_string();

        let auth = PasswordAuthenticator::with_concurrency_limit(
            String::from("admin"),
            Zeroizing::new(hash),
            1,
        )
        .expect("init password auth");

        // Satisfaire l'unique permis manuellement pour simuler une saturation déterministe.
        let held = Arc::clone(&auth.concurrency)
            .try_acquire_owned()
            .expect("permit");
        let err = auth
            .verify(
                String::from("admin"),
                Zeroizing::new(String::from("s3cr3t-pass!")),
            )
            .await
            .expect_err("saturation Argon2id doit renvoyer RateLimited");
        assert!(matches!(err, WebError::RateLimited(_)));

        drop(held);
        let ok = auth
            .verify(
                String::from("admin"),
                Zeroizing::new(String::from("s3cr3t-pass!")),
            )
            .await
            .expect("verify après libération");
        assert_eq!(ok, Some(String::from("password:admin")));
    }
}
