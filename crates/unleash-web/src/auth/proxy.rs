// SPDX-License-Identifier: Apache-2.0
//! Profil d'authentification `trusted_proxy` (`ADR-27`).
//!
//! N'accorde une session `proxy:<user>` que si le pair TCP appartient explicitement à
//! `trusted_proxies`, que l'en-tête utilisateur configuré est non vide et que le groupe
//! obligatoire éventuel (`required_group`) est présent (fail-closed).

use crate::config::TrustedProxyConfig;
use crate::security::PeerContext;

/// Authentificateur `trusted_proxy`.
#[derive(Debug, Clone)]
pub struct TrustedProxyAuthenticator {
    config: TrustedProxyConfig,
}

impl TrustedProxyAuthenticator {
    /// Crée un authentificateur `trusted_proxy` à partir de sa configuration validée.
    #[must_use]
    pub const fn new(config: TrustedProxyConfig) -> Self {
        Self { config }
    }

    /// Retourne la configuration d'en-têtes associée.
    #[must_use]
    pub const fn config(&self) -> &TrustedProxyConfig {
        &self.config
    }

    /// Vérifie l'identité transmise par un reverse proxy approuvé.
    ///
    /// # Errors
    /// Retourne un motif non secret si le pair n'est pas approuvé, si l'utilisateur est absent
    /// ou si le groupe requis manque.
    pub fn authenticate(&self, peer: &PeerContext) -> Result<String, &'static str> {
        if !peer.from_trusted_proxy {
            return Err("pair réseau hors trusted_proxies");
        }
        let Some(user) = peer
            .trusted_proxy_user
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        else {
            return Err("en-tête utilisateur proxy absent ou vide");
        };
        if let Some(required) = self
            .config
            .required_group
            .as_deref()
            .map(str::trim)
            .filter(|g| !g.is_empty())
            && !peer.trusted_proxy_groups.iter().any(|g| g == required)
        {
            return Err("groupe requis absent dans les en-têtes proxy");
        }
        Ok(format!("proxy:{user}"))
    }
}
