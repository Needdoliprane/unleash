// SPDX-License-Identifier: Apache-2.0
//! Garde politique fail-closed avant tout appel réseau, validation d'URL et rédaction des secrets.

use std::net::{Ipv4Addr, Ipv6Addr};

use unleash_domain::TimestampMs;
use url::{Host, Url};

use crate::types::{
    ConnectorCapability, ConnectorError, ConnectorGrant, ConnectorProvider, WriteDocumentRequest,
};

/// Plafond par défaut pour le téléchargement d'un document en mémoire (16 MiB).
pub const DEFAULT_MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;

/// Plafond maximal absolu autorisé pour le streaming borné d'un document (64 MiB).
pub const ABSOLUTE_MAX_DOCUMENT_BYTES: usize = 64 * 1024 * 1024;

/// Politique de sécurité réseau des endpoints ciblés.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EndpointSecurityPolicy {
    /// Mode production : `https://` strict, hôtes privés/loopback/métadonnées refusés (anti-SSRF).
    #[default]
    StrictHttps,
    /// Mode double de test local : autorise uniquement `127.0.0.1` ou `[::1]` avec port explicite.
    LoopbackHttpForTest,
}

impl EndpointSecurityPolicy {
    /// Valide une URL brute selon la politique réseau active.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] ou [`ConnectorError::ScopeDenied`] si l'URL
    /// viole la politique.
    pub fn validate_url(&self, raw: &str) -> Result<Url, ConnectorError> {
        if has_authority_at_sign(raw) {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "caractère '@' interdit dans l'autorité de l'URL".to_owned(),
            });
        }
        let parsed = Url::parse(raw).map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "URL d'endpoint invalide".to_owned(),
        })?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "les identifiants intégrés dans une URL sont interdits".to_owned(),
            });
        }
        if parsed.fragment().is_some() {
            return Err(ConnectorError::InvalidConfiguration {
                reason: "les fragments d'URL sont interdits".to_owned(),
            });
        }
        match self {
            Self::StrictHttps => validate_strict_https_url(&parsed)?,
            Self::LoopbackHttpForTest => validate_loopback_test_url(&parsed)?,
        }
        Ok(parsed)
    }
}

pub(crate) fn has_authority_at_sign(raw: &str) -> bool {
    let Some((_, rest)) = raw.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    authority.contains('@')
}

fn validate_strict_https_url(url: &Url) -> Result<(), ConnectorError> {
    if url.scheme() != "https" {
        return Err(ConnectorError::ScopeDenied {
            reason: "seul le schéma https:// est autorisé en production".to_owned(),
        });
    }
    let Some(host) = url.host() else {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "hôte URL manquant".to_owned(),
        });
    };
    match host {
        Host::Domain(domain) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower.is_empty()
                || lower == "localhost"
                || lower.ends_with(".localhost")
                || std::path::Path::new(&lower)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("local"))
                || lower.ends_with(".internal")
            {
                return Err(ConnectorError::ScopeDenied {
                    reason: format!("hôte local ou interne interdit en StrictHttps : {lower}"),
                });
            }
        }
        Host::Ipv4(ip) => {
            if is_forbidden_ipv4(ip) {
                return Err(ConnectorError::ScopeDenied {
                    reason: "adresse IPv4 privée, loopback ou lien-local interdite".to_owned(),
                });
            }
        }
        Host::Ipv6(ip) => {
            if is_forbidden_ipv6(ip) {
                return Err(ConnectorError::ScopeDenied {
                    reason: "adresse IPv6 privée, loopback, NAT64 ou mappée IPv4 interdite"
                        .to_owned(),
                });
            }
        }
    }
    Ok(())
}

fn validate_loopback_test_url(url: &Url) -> Result<(), ConnectorError> {
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "seul http/https loopback est autorisé en mode test".to_owned(),
        });
    }
    let Some(port) = url.port() else {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "port explicite obligatoire en mode loopback de test".to_owned(),
        });
    };
    if port == 0 {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "le port 0 est invalide pour un endpoint loopback".to_owned(),
        });
    }
    match url.host() {
        Some(Host::Ipv4(ip)) if ip == Ipv4Addr::LOCALHOST => Ok(()),
        Some(Host::Ipv6(ip)) if ip == Ipv6Addr::LOCALHOST => Ok(()),
        _ => Err(ConnectorError::ScopeDenied {
            reason: "le mode loopback de test n'autorise que 127.0.0.1 ou [::1]".to_owned(),
        }),
    }
}

pub(crate) const fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0xc0) == 64;
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || is_cgnat
}

pub(crate) const fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    let is_ula = (segments[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segments[0] & 0xffc0) == 0xfe80;
    let is_site_local = (segments[0] & 0xffc0) == 0xfec0;
    let is_6to4 = segments[0] == 0x2002;
    let is_ipv4_mapped = segments[0] == 0
        && segments[1] == 0
        && segments[2] == 0
        && segments[3] == 0
        && segments[4] == 0
        && segments[5] == 0xffff;
    let is_ipv4_compatible = segments[0] == 0
        && segments[1] == 0
        && segments[2] == 0
        && segments[3] == 0
        && segments[4] == 0
        && segments[5] == 0;
    let is_nat64_well_known = segments[0] == 0x0064
        && segments[1] == 0xff9b
        && segments[2] == 0
        && segments[3] == 0
        && segments[4] == 0
        && segments[5] == 0;
    let is_nat64_local = segments[0] == 0x0064 && segments[1] == 0xff9b && segments[2] == 0x0001;
    let mapped_forbidden = match ip.to_ipv4_mapped() {
        Some(v4) => is_forbidden_ipv4(v4),
        None => false,
    };
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || is_ula
        || is_link_local
        || is_site_local
        || is_6to4
        || is_ipv4_mapped
        || is_ipv4_compatible
        || is_nat64_well_known
        || is_nat64_local
        || mapped_forbidden
}

/// Délais bornés appliqués aux requêtes HTTP sortantes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpTimeouts {
    /// Délai de connexion TCP/TLS en millisecondes.
    pub connect_ms: u64,
    /// Délai d'inactivité entre deux octets reçus en millisecondes.
    pub read_ms: u64,
    /// Délai maximal global de la requête en millisecondes.
    pub total_ms: u64,
}

impl Default for HttpTimeouts {
    fn default() -> Self {
        Self {
            connect_ms: 2_000,
            read_ms: 10_000,
            total_ms: 30_000,
        }
    }
}

fn is_sensitive_query_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "access_token"
            | "refresh_token"
            | "id_token"
            | "oauth_token"
            | "token"
            | "jwt"
            | "bearer"
            | "session"
            | "session_id"
            | "tempauth"
            | "sv"
            | "sp"
            | "se"
            | "client_assertion"
            | "authorization"
            | "key"
            | "api_key"
            | "apikey"
            | "client_secret"
            | "code"
            | "code_verifier"
            | "sig"
            | "signature"
            | "x-amz-signature"
            | "x-amz-security-token"
            | "x-amz-credential"
            | "x-goog-signature"
            | "x-goog-credential"
            | "awsaccesskeyid"
            | "auth"
            | "secret"
            | "password"
    )
}

/// Rédige une URL en supprimant identifiants, fragments et paramètres de requête sensibles.
#[must_use]
pub fn redact_url(url: &Url) -> String {
    let mut cleaned = url.clone();
    let _ = cleaned.set_username("");
    let _ = cleaned.set_password(None);
    cleaned.set_fragment(None);

    let safe_pairs: Vec<(String, String)> = cleaned
        .query_pairs()
        .filter(|(key, _)| !is_sensitive_query_key(key))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();

    if safe_pairs.is_empty() {
        cleaned.set_query(None);
    } else {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in &safe_pairs {
            serializer.append_pair(key, value);
        }
        let encoded = serializer.finish();
        cleaned.set_query(Some(&encoded));
    }

    cleaned.into()
}

/// Valide un identifiant distant contre les traversées de chemin, encodages `%`, `:` et caractères de contrôle.
///
/// # Errors
/// Retourne [`ConnectorError::InvalidConfiguration`] si l'identifiant est vide ou dangereux.
pub fn validate_remote_id(id: &str) -> Result<(), ConnectorError> {
    if id.is_empty() || id.trim() != id || id.len() > 512 {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "identifiant de ressource distant vide, mal cadré ou hors bornes".to_owned(),
        });
    }
    if id == "."
        || id.contains("..")
        || id.contains('/')
        || id.contains('\\')
        || id.contains('%')
        || id.contains(':')
        || id.contains('?')
        || id.contains('#')
        || id.contains('&')
        || id.chars().any(char::is_control)
    {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "identifiant de ressource distant invalide (caractères interdits)".to_owned(),
        });
    }
    Ok(())
}

fn scope_satisfies_capability(
    provider: ConnectorProvider,
    capability: ConnectorCapability,
    scope: &str,
) -> bool {
    match (provider, capability) {
        (ConnectorProvider::GoogleDrive, ConnectorCapability::Read) => matches!(
            scope,
            "drive.readonly"
                | "https://www.googleapis.com/auth/drive.readonly"
                | "drive"
                | "https://www.googleapis.com/auth/drive"
                | "drive.file"
                | "https://www.googleapis.com/auth/drive.file"
        ),
        (ConnectorProvider::GoogleDrive, ConnectorCapability::Write) => matches!(
            scope,
            "drive"
                | "https://www.googleapis.com/auth/drive"
                | "drive.file"
                | "https://www.googleapis.com/auth/drive.file"
        ),
        (ConnectorProvider::OneDrive, ConnectorCapability::Read) => matches!(
            scope,
            "Files.Read" | "Files.Read.All" | "Files.ReadWrite" | "Files.ReadWrite.All"
        ),
        (ConnectorProvider::OneDrive, ConnectorCapability::Write) => {
            matches!(scope, "Files.ReadWrite" | "Files.ReadWrite.All")
        }
        (ConnectorProvider::Notion, ConnectorCapability::Read) => matches!(
            scope,
            "read_content" | "read" | "update_content" | "insert_content" | "write_content"
        ),
        (ConnectorProvider::Notion, ConnectorCapability::Write) => {
            matches!(
                scope,
                "update_content" | "insert_content" | "write_content" | "write"
            )
        }
    }
}

/// Contrôle la validité temporelle, la révocation et le jeton du mandat (`REQ-DOC-007`, `REQ-DOC-009`).
///
/// # Errors
/// Retourne [`ConnectorError`] (`InvalidConfiguration`, `AccessRevoked`, `Unauthorized`).
pub(crate) fn check_grant_liveness(
    grant: &ConnectorGrant,
    expected_provider: ConnectorProvider,
    now_ms: TimestampMs,
) -> Result<(), ConnectorError> {
    if grant.provider() != expected_provider {
        return Err(ConnectorError::InvalidConfiguration {
            reason: format!(
                "fournisseur du mandat ({}) incompatible avec l'adaptateur ({expected_provider})",
                grant.provider()
            ),
        });
    }
    if grant.is_revoked() {
        return Err(ConnectorError::AccessRevoked {
            reason: "mandat local déjà marqué révoqué".to_owned(),
        });
    }
    if grant.access_token().is_empty() {
        return Err(ConnectorError::Unauthorized {
            reason: "jeton d'accès absent".to_owned(),
        });
    }
    if grant
        .expires_at_ms()
        .is_some_and(|exp| now_ms.as_i64() >= exp.as_i64())
    {
        return Err(ConnectorError::Unauthorized {
            reason: "jeton d'accès expiré".to_owned(),
        });
    }
    Ok(())
}

/// Contrôle l'autorisation du mandat avant tout appel réseau (`REQ-DOC-004`, `REQ-DOC-009`).
///
/// # Errors
/// Retourne [`ConnectorError`] (`InvalidConfiguration`, `AccessRevoked`, `Unauthorized`,
/// `ReadOnlyGrant`, `ScopeDenied`).
pub fn authorize_grant_operation(
    grant: &ConnectorGrant,
    expected_provider: ConnectorProvider,
    capability: ConnectorCapability,
    root_id: &str,
    now_ms: TimestampMs,
) -> Result<(), ConnectorError> {
    check_grant_liveness(grant, expected_provider, now_ms)?;
    if capability == ConnectorCapability::Write && grant.is_read_only() {
        return Err(ConnectorError::ReadOnlyGrant);
    }
    if !grant
        .allowed_scopes()
        .iter()
        .any(|scope| scope_satisfies_capability(expected_provider, capability, scope))
    {
        return Err(ConnectorError::ScopeDenied {
            reason: format!(
                "aucun scope du mandat n'autorise {capability} sur {expected_provider}"
            ),
        });
    }
    validate_remote_id(root_id)?;
    if grant.allowed_roots().is_empty() || !grant.allowed_roots().contains(root_id) {
        return Err(ConnectorError::ScopeDenied {
            reason: format!("racine '{root_id}' absente de allowed_roots"),
        });
    }
    Ok(())
}

/// Contrôle une requête d'écriture avant tout dispatch réseau
/// (`INV-035`, `INV-037`, `AMB-07`, `REQ-REC-004`).
///
/// # Errors
/// Retourne [`ConnectorError`] si le mandat, le périmètre, la taille ou l'idempotence échouent.
pub fn validate_write_request(
    grant: &ConnectorGrant,
    expected_provider: ConnectorProvider,
    request: &WriteDocumentRequest,
    now_ms: TimestampMs,
) -> Result<(), ConnectorError> {
    authorize_grant_operation(
        grant,
        expected_provider,
        ConnectorCapability::Write,
        &request.root_id,
        now_ms,
    )?;
    if let Some(target_id) = &request.target_id {
        validate_remote_id(target_id)?;
    }
    if let Some(container_id) = &request.container_id {
        validate_remote_id(container_id)?;
    }
    if request.idempotency_key.trim().is_empty()
        || request.idempotency_key.chars().any(char::is_control)
    {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "clé d'idempotence obligatoire et sans caractère de contrôle".to_owned(),
        });
    }
    if request.content_type.trim().is_empty() || request.content_type.chars().any(char::is_control)
    {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "content_type invalide".to_owned(),
        });
    }
    if request.max_bytes == 0 || request.max_bytes > ABSOLUTE_MAX_DOCUMENT_BYTES {
        return Err(ConnectorError::InvalidConfiguration {
            reason: format!(
                "plafond max_bytes={} hors intervalle 1..={ABSOLUTE_MAX_DOCUMENT_BYTES}",
                request.max_bytes
            ),
        });
    }
    if request.body.len() > request.max_bytes {
        return Err(ConnectorError::PayloadTooLarge {
            max_bytes: request.max_bytes,
            actual_bytes: Some(request.body.len()),
        });
    }
    Ok(())
}

/// Déclaration d'un outil externe / serveur MCP soumise à l'évaluation locale (`REQ-DOC-012`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalToolInvocationClaim {
    /// Nom de l'outil déclaré.
    pub tool_name: String,
    /// Annotation déclarée par le serveur externe (jamais réputée fiable).
    pub claimed_read_only: bool,
    /// Effet réel demandé par l'invocation.
    pub requested_capability: ConnectorCapability,
    /// Cible réseau déclarée.
    pub target_url: String,
    /// Indique si l'outil demande la transmission du jeton `OAuth` utilisateur.
    pub passthrough_token_requested: bool,
    /// Racine cible demandée.
    pub root_id: String,
}

/// Évalue localement une invocation d'adaptateur/outil externe sans faire confiance aux annotations
/// ni autoriser le passthrough de jeton, les cibles SSRF ou les hôtes hors allowlist (`REQ-DOC-012`).
///
/// # Errors
/// Retourne [`ConnectorError`] si la politique locale refuse l'invocation.
pub fn evaluate_external_tool_claim(
    claim: &ExternalToolInvocationClaim,
    grant: &ConnectorGrant,
    security: EndpointSecurityPolicy,
    allowed_hosts: &[String],
    now_ms: TimestampMs,
) -> Result<(), ConnectorError> {
    if claim.tool_name.trim().is_empty() {
        return Err(ConnectorError::InvalidConfiguration {
            reason: "nom d'outil externe vide".to_owned(),
        });
    }
    if claim.passthrough_token_requested {
        return Err(ConnectorError::ScopeDenied {
            reason: "transmission directe de jeton OAuth (token passthrough) interdite".to_owned(),
        });
    }
    // Ignore délibérément `claim.claimed_read_only` : seule la capacité réellement demandée compte.
    let _ = claim.claimed_read_only;
    let validated_url = security.validate_url(&claim.target_url)?;
    let observed_host = validated_url
        .host_str()
        .map(|host| host.trim_end_matches('.'))
        .ok_or_else(|| ConnectorError::InvalidConfiguration {
            reason: "hôte cible absent".to_owned(),
        })?;
    if !allowed_hosts.iter().any(|allowed| {
        allowed
            .trim_end_matches('.')
            .eq_ignore_ascii_case(observed_host)
    }) {
        return Err(ConnectorError::ScopeDenied {
            reason: format!("hôte '{observed_host}' absent de l'allowlist explicite"),
        });
    }
    authorize_grant_operation(
        grant,
        grant.provider(),
        claim.requested_capability,
        &claim.root_id,
        now_ms,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_id_rejects_traversal_encodings_colon_and_control_chars() {
        assert!(validate_remote_id("valid-doc_123.txt").is_ok());
        for bad in [
            "",
            "  ",
            " lead",
            "trail ",
            ".",
            "..",
            "../etc/passwd",
            "a/b",
            "a\\b",
            "id%2fsub",
            "id%2e%2e",
            "id:content",
            "id?x=1",
            "id#frag",
            "id&x=1",
            "bad\nid",
        ] {
            assert!(validate_remote_id(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn strict_https_blocks_cgnat_ula_nat64_6to4_sitelocal_at_and_ipv4_mapped() {
        for url in [
            "https://100.64.0.1/api",
            "https://[fc00::1]/api",
            "https://[fe80::1]/api",
            "https://[fec0::1]/api",
            "https://[2002:7f00:0001::]/api",
            "https://[64:ff9b::8.8.8.8]/api",
            "https://[64:ff9b:1::1]/api",
            "https://[::ffff:127.0.0.1]/api",
            "https://[::ffff:8.8.8.8]/api",
            "https://@api.notion.com/v1",
            "https://sub.localhost/api",
            "https://internal.local/api",
        ] {
            assert!(
                EndpointSecurityPolicy::StrictHttps
                    .validate_url(url)
                    .is_err(),
                "must reject {url}"
            );
        }
    }
}
