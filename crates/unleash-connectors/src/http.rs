// SPDX-License-Identifier: Apache-2.0
//! Socle HTTP interne partagé : client `reqwest` (`rustls`, sans redirection ni retry caché),
//! streaming borné avec `SHA-256` à la volée, lecture `Retry-After` et classification d'erreurs.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{AUTHORIZATION, ETAG, HeaderMap, RETRY_AFTER};
use sha2::{Digest, Sha256};
use unleash_domain::{Sha256Digest, TimestampMs};
use url::Url;

use crate::policy::{
    EndpointSecurityPolicy, HttpTimeouts, is_forbidden_ipv4, is_forbidden_ipv6, redact_url,
};
use crate::types::{ConnectorError, ConnectorProvider, ConnectorSecret};

/// Taille maximale des réponses JSON de métadonnées ou OAuth (2 MiB).
pub(crate) const MAX_METADATA_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestMode {
    Read { allow_cursor_400: bool },
    Write { operation: &'static str },
}

#[derive(Debug, Clone, Copy)]
struct StrictHttpsDnsResolver;

impl Resolve for StrictHttpsDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let trimmed = host.trim_start_matches('[').trim_end_matches(']');
            let candidates: Vec<SocketAddr> = if let Ok(ip) = trimmed.parse::<IpAddr>() {
                vec![SocketAddr::new(ip, 0)]
            } else {
                tokio::net::lookup_host((trimmed, 0)).await?.collect()
            };
            let allowed: Vec<SocketAddr> = candidates
                .into_iter()
                .filter(|addr| match addr.ip() {
                    IpAddr::V4(v4) => !is_forbidden_ipv4(v4),
                    IpAddr::V6(v6) => !is_forbidden_ipv6(v6),
                })
                .collect();
            if allowed.is_empty() {
                let err: Box<dyn std::error::Error + Send + Sync> = Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "résolution DNS refusée par la politique SSRF StrictHttps",
                ));
                return Err(err);
            }
            let addrs: Addrs = Box::new(allowed.into_iter());
            Ok(addrs)
        })
    }
}

pub(crate) fn build_client(
    security: EndpointSecurityPolicy,
    timeouts: HttpTimeouts,
) -> Result<reqwest::Client, ConnectorError> {
    let mut builder = reqwest::Client::builder()
        .tls_backend_rustls()
        .https_only(matches!(security, EndpointSecurityPolicy::StrictHttps))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_millis(timeouts.connect_ms.max(1)))
        .read_timeout(Duration::from_millis(timeouts.read_ms.max(1)))
        .timeout(Duration::from_millis(timeouts.total_ms.max(1)));
    if matches!(security, EndpointSecurityPolicy::StrictHttps) {
        builder = builder.dns_resolver(Arc::new(StrictHttpsDnsResolver));
    }
    builder
        .build()
        .map_err(|_| ConnectorError::InvalidConfiguration {
            reason: "impossible de construire le client HTTP TLS".to_owned(),
        })
}

pub(crate) fn parse_retry_after_ms(headers: &HeaderMap, now_ms: TimestampMs) -> Option<u64> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = raw.parse::<u64>() {
        return Some(seconds.saturating_mul(1_000));
    }
    let target_epoch_secs = parse_imf_fixdate_epoch_secs(raw)?;
    let target_ms = target_epoch_secs.saturating_mul(1_000);
    let delta = target_ms.saturating_sub(now_ms.as_i64()).max(0);
    u64::try_from(delta).ok()
}

fn parse_imf_fixdate_epoch_secs(raw: &str) -> Option<i64> {
    // Format RFC 9110 IMF-fixdate : "Wed, 21 Oct 2026 07:28:00 GMT"
    let (day_name, rest) = raw.split_once(',')?;
    if !matches!(
        day_name.trim(),
        "Mon" | "Tue" | "Wed" | "Thu" | "Fri" | "Sat" | "Sun"
    ) {
        return None;
    }
    let parts: Vec<&str> = rest.split_whitespace().collect();
    let [day_s, month_s, year_s, time_s, tz] = parts.as_slice() else {
        return None;
    };
    if *tz != "GMT" || day_s.len() != 2 || year_s.len() != 4 {
        return None;
    }
    let day = day_s.parse::<u32>().ok()?;
    let year = year_s.parse::<i64>().ok()?;
    let month = match *month_s {
        "Jan" => 1_u32,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    if year < 1970 || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let mut time_parts = time_s.split(':');
    let hour = time_parts.next()?.parse::<u32>().ok()?;
    let minute = time_parts.next()?.parse::<u32>().ok()?;
    let second = time_parts.next()?.parse::<u32>().ok()?;
    if time_parts.next().is_some() || hour >= 24 || minute >= 60 || second > 60 {
        return None;
    }
    let epoch_days = days_from_civil(year, month, day);
    let secs = epoch_days
        .saturating_mul(86_400)
        .saturating_add(i64::from(hour) * 3_600)
        .saturating_add(i64::from(minute) * 60)
        .saturating_add(i64::from(second.min(59)));
    Some(secs)
}

const fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

const fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

// Algorithme de Howard Hinnant convertissant une date grégorienne en jours depuis 1970-01-01.
const fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = month as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(crate) fn sanitize_source_uri(
    raw: Option<&str>,
    fallback: &Url,
    security: EndpointSecurityPolicy,
) -> String {
    if let Some(candidate) = raw
        && let Ok(parsed) = Url::parse(candidate)
    {
        let scheme_allowed = match security {
            EndpointSecurityPolicy::StrictHttps => parsed.scheme() == "https",
            EndpointSecurityPolicy::LoopbackHttpForTest => {
                parsed.scheme() == "http" || parsed.scheme() == "https"
            }
        };
        if scheme_allowed {
            return redact_url(&parsed);
        }
    }
    redact_url(fallback)
}

pub(crate) fn apply_bearer_auth(
    builder: reqwest::RequestBuilder,
    token: &ConnectorSecret,
) -> reqwest::RequestBuilder {
    builder.header(AUTHORIZATION, format!("Bearer {}", token.expose_secret()))
}

#[expect(
    clippy::too_many_arguments,
    reason = "contexte HTTP interne borné et unique pour les adaptateurs"
)]
pub(crate) async fn execute_validated(
    client: &reqwest::Client,
    request: reqwest::Request,
    mode: RequestMode,
    provider: ConnectorProvider,
    resource_hint: &str,
    expected_revision: Option<String>,
    max_response_bytes: usize,
    now_ms: TimestampMs,
) -> Result<(Vec<u8>, Sha256Digest, HeaderMap), ConnectorError> {
    execute_validated_tagged(
        client,
        request,
        mode,
        Some(provider),
        provider.as_str(),
        resource_hint,
        expected_revision,
        max_response_bytes,
        now_ms,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "contexte HTTP interne borné partagé entre adaptateurs documentaires et sondes MCP"
)]
pub(crate) async fn execute_validated_tagged(
    client: &reqwest::Client,
    request: reqwest::Request,
    mode: RequestMode,
    provider: Option<ConnectorProvider>,
    provider_label: &str,
    resource_hint: &str,
    expected_revision: Option<String>,
    max_response_bytes: usize,
    now_ms: TimestampMs,
) -> Result<(Vec<u8>, Sha256Digest, HeaderMap), ConnectorError> {
    tracing::debug!(
        provider = provider_label,
        mode = ?mode,
        resource_hint,
        "dispatching connector HTTP request"
    );

    let response = client.execute(request).await.map_err(|err| match mode {
        RequestMode::Write { operation } => ConnectorError::OutcomeUnknown {
            operation: operation.to_owned(),
            reason: sanitize_reqwest_error(&err),
        },
        RequestMode::Read { .. } => ConnectorError::TransportUnavailable {
            reason: sanitize_reqwest_error(&err),
        },
    })?;

    let status = response.status();
    let headers = response.headers().clone();

    if status.is_redirection() {
        return Err(ConnectorError::ContractViolation {
            reason: format!(
                "redirection HTTP {} refusée par Policy::none",
                status.as_u16()
            ),
        });
    }

    let (body, digest) = read_bounded_stream(response, max_response_bytes, mode).await?;

    if status.is_success() {
        tracing::debug!(
            provider = provider_label,
            status = status.as_u16(),
            byte_len = body.len(),
            "connector HTTP request succeeded"
        );
        return Ok((body, digest, headers));
    }

    Err(classify_http_error(
        provider,
        provider_label,
        status.as_u16(),
        &headers,
        &body,
        mode,
        resource_hint,
        expected_revision,
        now_ms,
    ))
}

async fn read_bounded_stream(
    mut response: reqwest::Response,
    max_bytes: usize,
    mode: RequestMode,
) -> Result<(Vec<u8>, Sha256Digest), ConnectorError> {
    if let Some(declared) = response.content_length() {
        let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
        if declared > max_u64 {
            return Err(match mode {
                RequestMode::Write { operation } => ConnectorError::OutcomeUnknown {
                    operation: operation.to_owned(),
                    reason: format!(
                        "réponse d'écriture post-dispatch hors bornes (Content-Length={declared} > {max_bytes})"
                    ),
                },
                RequestMode::Read { .. } => ConnectorError::PayloadTooLarge {
                    max_bytes,
                    actual_bytes: usize::try_from(declared).ok(),
                },
            });
        }
    }

    let mut buffer = Vec::new();
    let mut hasher = Sha256::new();
    let mut total = 0_usize;

    loop {
        let maybe_chunk = response.chunk().await.map_err(|err| match mode {
            RequestMode::Write { operation } => ConnectorError::OutcomeUnknown {
                operation: operation.to_owned(),
                reason: format!(
                    "interruption du flux de réponse après envoi : {}",
                    sanitize_reqwest_error(&err)
                ),
            },
            RequestMode::Read { .. } => ConnectorError::TransportUnavailable {
                reason: format!(
                    "interruption du flux de lecture : {}",
                    sanitize_reqwest_error(&err)
                ),
            },
        })?;

        let Some(chunk) = maybe_chunk else {
            break;
        };

        let next_total = total.saturating_add(chunk.len());
        if next_total > max_bytes {
            return Err(match mode {
                RequestMode::Write { operation } => ConnectorError::OutcomeUnknown {
                    operation: operation.to_owned(),
                    reason: format!(
                        "flux de réponse d'écriture post-dispatch supérieur à {max_bytes} octets"
                    ),
                },
                RequestMode::Read { .. } => ConnectorError::PayloadTooLarge {
                    max_bytes,
                    actual_bytes: Some(next_total),
                },
            });
        }

        hasher.update(&chunk);
        buffer.extend_from_slice(&chunk);
        total = next_total;
    }

    let digest_bytes: [u8; 32] = hasher.finalize().into();
    Ok((buffer, Sha256Digest::from_raw_bytes(digest_bytes)))
}

fn sanitize_reqwest_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "délai réseau dépassé".to_owned()
    } else if err.is_connect() {
        "échec de connexion au point d'accès".to_owned()
    } else if err.is_body() || err.is_decode() {
        "flux HTTP interrompu ou tronqué".to_owned()
    } else if err.is_request() {
        "erreur de requête/transport HTTP".to_owned()
    } else {
        "erreur réseau fournisseur".to_owned()
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "classification HTTP centralisée avec horloge injectée"
)]
fn classify_http_error(
    provider: Option<ConnectorProvider>,
    provider_label: &str,
    status: u16,
    headers: &HeaderMap,
    body: &[u8],
    mode: RequestMode,
    resource_hint: &str,
    expected_revision: Option<String>,
    now_ms: TimestampMs,
) -> ConnectorError {
    let retry_after_ms = parse_retry_after_ms(headers, now_ms);
    let observed_etag = headers
        .get(ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .map(str::to_owned);

    match status {
        401 => ConnectorError::Unauthorized {
            reason: "jeton d'accès expiré ou révoqué (HTTP 401)".to_owned(),
        },
        403 => classify_403_tagged(provider, provider_label, body, retry_after_ms),
        404 => ConnectorError::NotFound {
            resource: resource_hint.to_owned(),
        },
        409 | 412 => ConnectorError::RevisionConflict {
            expected: expected_revision,
            observed: observed_etag,
        },
        410 => ConnectorError::CursorExpired {
            reason: "curseur ou état distant expiré (HTTP 410)".to_owned(),
        },
        429 | 529 => ConnectorError::RateLimited { retry_after_ms },
        400 => match mode {
            RequestMode::Read {
                allow_cursor_400: true,
            } => classify_paginated_400(provider_label, body),
            RequestMode::Read {
                allow_cursor_400: false,
            }
            | RequestMode::Write { .. } => ConnectorError::ContractViolation {
                reason: format!("requête rejetée par {provider_label} (HTTP 400)"),
            },
        },
        500..=599 => match mode {
            RequestMode::Write { operation } => ConnectorError::OutcomeUnknown {
                operation: operation.to_owned(),
                reason: format!("réponse serveur HTTP {status} après dispatch d'écriture"),
            },
            RequestMode::Read { .. } => ConnectorError::TransportUnavailable {
                reason: format!("indisponibilité serveur fournisseur (HTTP {status})"),
            },
        },
        other => ConnectorError::ContractViolation {
            reason: format!("statut HTTP inattendu {other}"),
        },
    }
}

fn classify_paginated_400(provider_label: &str, body: &[u8]) -> ConnectorError {
    if let Ok(json) = serde_json::from_slice::<serde_json::Value>(body) {
        let lower = json.to_string().to_ascii_lowercase();
        if lower.contains("invalidpagetoken")
            || lower.contains("start_cursor")
            || lower.contains("cursor")
        {
            return ConnectorError::CursorExpired {
                reason: format!("curseur {provider_label} invalide ou expiré"),
            };
        }
    }
    ConnectorError::ContractViolation {
        reason: format!("requête paginée rejetée par {provider_label} (HTTP 400)"),
    }
}

#[cfg(test)]
fn classify_403(
    provider: ConnectorProvider,
    body: &[u8],
    retry_after_ms: Option<u64>,
) -> ConnectorError {
    classify_403_tagged(Some(provider), provider.as_str(), body, retry_after_ms)
}

fn classify_403_tagged(
    provider: Option<ConnectorProvider>,
    provider_label: &str,
    body: &[u8],
    retry_after_ms: Option<u64>,
) -> ConnectorError {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return ConnectorError::AccessUnverified {
            reason: format!("HTTP 403 {provider_label} sans détail JSON qualifié"),
        };
    };

    match provider {
        Some(ConnectorProvider::GoogleDrive) => classify_google_drive_403(&value, retry_after_ms),
        Some(ConnectorProvider::OneDrive) => classify_onedrive_403(&value, retry_after_ms),
        Some(ConnectorProvider::Notion) => classify_notion_403(&value, retry_after_ms),
        None => classify_mcp_403(&value, retry_after_ms),
    }
}

fn classify_mcp_403(value: &serde_json::Value, retry_after_ms: Option<u64>) -> ConnectorError {
    let code = value
        .get("code")
        .or_else(|| value.pointer("/error/code"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    match code {
        "rate_limited" | "tooManyRequests" => ConnectorError::RateLimited { retry_after_ms },
        "accessDenied" | "access_revoked" | "revoked" => ConnectorError::AccessRevoked {
            reason: "accès MCP révoqué par le serveur".to_owned(),
        },
        _ => ConnectorError::AccessUnverified {
            reason: "HTTP 403 MCP de raison non qualifiée".to_owned(),
        },
    }
}

fn classify_google_drive_403(
    value: &serde_json::Value,
    retry_after_ms: Option<u64>,
) -> ConnectorError {
    let reason = value
        .pointer("/error/errors/0/reason")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    match reason {
        "rateLimitExceeded"
        | "userRateLimitExceeded"
        | "dailyLimitExceeded"
        | "sharingRateLimitExceeded" => ConnectorError::RateLimited { retry_after_ms },
        "insufficientFilePermissions" | "domainPolicy" => ConnectorError::AccessRevoked {
            reason: format!("droit Google Drive révoqué ({reason})"),
        },
        "appNotAuthorizedToFile" => ConnectorError::AppNotAuthorized {
            reason: "application non autorisée sur ce fichier Google Drive".to_owned(),
        },
        _ => ConnectorError::AccessUnverified {
            reason: "HTTP 403 Google Drive de raison non qualifiée".to_owned(),
        },
    }
}

fn classify_onedrive_403(value: &serde_json::Value, retry_after_ms: Option<u64>) -> ConnectorError {
    let code = value
        .pointer("/error/code")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    match code {
        "activityLimitReached" | "throttledRequest" | "tooManyRequests" => {
            ConnectorError::RateLimited { retry_after_ms }
        }
        "accessDenied" => ConnectorError::AccessRevoked {
            reason: "droit Microsoft Graph révoqué (accessDenied)".to_owned(),
        },
        _ => ConnectorError::AccessUnverified {
            reason: "HTTP 403 Microsoft Graph de raison non qualifiée".to_owned(),
        },
    }
}

fn classify_notion_403(value: &serde_json::Value, retry_after_ms: Option<u64>) -> ConnectorError {
    let code = value
        .get("code")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    match code {
        "rate_limited" => ConnectorError::RateLimited { retry_after_ms },
        "restricted_resource" => ConnectorError::AccessRevoked {
            reason: "accès Notion révoqué ou page non partagée (restricted_resource)".to_owned(),
        },
        _ => ConnectorError::AccessUnverified {
            reason: "HTTP 403 Notion de raison non qualifiée".to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use reqwest::header::HeaderValue;

    use super::*;

    #[test]
    fn retry_after_parses_seconds_and_http_date_to_ms() {
        let now = TimestampMs::new(1_792_567_600_000); // 2026-10-21T07:26:40Z
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("120"));
        assert_eq!(parse_retry_after_ms(&headers, now), Some(120_000));

        // 2026-10-21T07:28:00Z = +80s
        headers.insert(
            RETRY_AFTER,
            HeaderValue::from_static("Wed, 21 Oct 2026 07:28:00 GMT"),
        );
        assert_eq!(parse_retry_after_ms(&headers, now), Some(80_000));

        headers.insert(RETRY_AFTER, HeaderValue::from_static("not-a-number"));
        assert_eq!(parse_retry_after_ms(&headers, now), None);
    }

    #[test]
    fn sanitize_source_uri_rejects_javascript_and_data_schemes() -> Result<(), url::ParseError> {
        let fallback = Url::parse("https://api.notion.com/v1/pages/p1")?;
        let cleaned = sanitize_source_uri(
            Some("javascript:alert(1)"),
            &fallback,
            EndpointSecurityPolicy::StrictHttps,
        );
        assert_eq!(cleaned, "https://api.notion.com/v1/pages/p1");
        Ok(())
    }

    #[test]
    fn classify_403_distinguishes_quota_revocation_app_and_unknown() {
        let quota = br#"{"error":{"errors":[{"reason":"dailyLimitExceeded"}]}}"#;
        assert!(matches!(
            classify_403(ConnectorProvider::GoogleDrive, quota, Some(5_000)),
            ConnectorError::RateLimited {
                retry_after_ms: Some(5_000)
            }
        ));

        let od_revoked = br#"{"error":{"code":"accessDenied"}}"#;
        assert!(matches!(
            classify_403(ConnectorProvider::OneDrive, od_revoked, None),
            ConnectorError::AccessRevoked { .. }
        ));

        let notion_revoked = br#"{"code":"restricted_resource"}"#;
        assert!(matches!(
            classify_403(ConnectorProvider::Notion, notion_revoked, None),
            ConnectorError::AccessRevoked { .. }
        ));
    }

    #[tokio::test]
    async fn sec_p2_2_strict_https_dns_resolver_blocks_ssrf_and_rebinding_ips() {
        for forbidden in [
            "127.0.0.1",
            "::1",
            "169.254.169.254",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "100.64.0.1",
            "0.0.0.0",
            "fe80::1",
            "fc00::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
        ] {
            let name = forbidden
                .parse::<Name>()
                .expect("nom DNS de test syntaxiquement valide");
            assert!(
                StrictHttpsDnsResolver.resolve(name).await.is_err(),
                "StrictHttpsDnsResolver aurait dû rejeter {forbidden}"
            );
        }

        let public_ip = "93.184.216.34".parse::<Name>().expect("IP publique");
        let resolved: Vec<SocketAddr> = StrictHttpsDnsResolver
            .resolve(public_ip)
            .await
            .expect("IP publique autorisée")
            .collect();
        assert_eq!(resolved.len(), 1);
    }
}
