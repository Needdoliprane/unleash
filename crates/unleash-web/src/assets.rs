// SPDX-License-Identifier: Apache-2.0
//! Service confiné d'assets statiques pour `apps/gui-renderer/dist` (`ADR-27`).
//!
//! - Rejette strictement toute tentative de traversée de chemin (`..`, `\`, `\0`, encodages
//!   `%2e`, `%2f`, `%5c`) et vérifie la containment canonique `canonical_path.starts_with(&root)`.
//! - Retourne le fallback SPA `index.html` uniquement pour les routes hors `/api/*` sans
//!   extension de fichier.
//! - Types MIME explicites et `Cache-Control: public, max-age=31536000, immutable` pour
//!   `/assets/*`, `no-cache` pour `index.html`.

use std::path::{Component, Path, PathBuf};

use crate::error::HttpApiError;

/// Plafond maximal de lecture d'un asset statique (`16 MiB`).
const MAX_STATIC_ASSET_BYTES: usize = 16 * 1024 * 1024;

/// Résultat d'une résolution d'asset statique prêt à être renvoyé en HTTP.
#[derive(Debug, Clone)]
pub(crate) struct StaticAssetResponse {
    pub(crate) bytes: Vec<u8>,
    pub(crate) content_type: &'static str,
    pub(crate) cache_control: &'static str,
}

/// Résolveur d'assets statiques confiné à une racine canonique.
#[derive(Debug, Clone)]
pub struct StaticAssets {
    canonical_root: Option<PathBuf>,
}

impl StaticAssets {
    /// Initialise le résolveur d'assets statiques à partir d'un répertoire optionnel.
    #[must_use]
    pub fn new(dist_dir: Option<&Path>) -> Self {
        let canonical_root = dist_dir.and_then(|dir| std::fs::canonicalize(dir).ok());
        Self { canonical_root }
    }

    /// Résout un chemin URI HTTP (`GET /`, `/assets/*`, ou route SPA) en asset statique.
    ///
    /// # Errors
    /// Retourne [`HttpApiError`] (`400` ou `403` sur traversée, `404` si absent ou hors dist).
    #[cfg(test)]
    pub(crate) fn resolve(&self, raw_path: &str) -> Result<StaticAssetResponse, HttpApiError> {
        self.resolve_with_base_path(raw_path, None)
    }

    /// Résout un chemin URI HTTP avec prise en charge d'un préfixe inverse-proxy `base_path`
    /// (ex. `/ui-proxy/workspaces/<uuid>`).
    ///
    /// Pour `index.html`, lorsque `base_path` est défini, injecte `<meta name="unleash-base-path">`
    /// et réécrit les URLs d'assets/favicons afin de rester 100 % compatible avec `base-uri 'none'`
    /// et `script-src 'self'` (zéro balise `<base>`, zéro script inline).
    ///
    /// # Errors
    /// Retourne [`HttpApiError`] (`400` ou `403` sur traversée, `404` si absent ou hors dist).
    pub(crate) fn resolve_with_base_path(
        &self,
        raw_path: &str,
        base_path: Option<&str>,
    ) -> Result<StaticAssetResponse, HttpApiError> {
        let Some(root) = &self.canonical_root else {
            return Err(HttpApiError::not_found(
                "Assets statiques indisponibles (dist_dir non configuré).",
            ));
        };

        validate_raw_asset_uri_path(raw_path)?;

        let trimmed = raw_path.trim_start_matches('/');
        if trimmed.is_empty() {
            let mut resp = read_confined_asset(root, Path::new("index.html"), false)?;
            apply_base_path_to_html(&mut resp, base_path);
            return Ok(resp);
        }

        let rel = Path::new(trimmed);
        for component in rel.components() {
            match component {
                Component::Normal(seg) => {
                    let s = seg.to_string_lossy();
                    if s.is_empty() || s.contains(['\\', '\0']) || s == ".." {
                        return Err(HttpApiError::forbidden("Chemin d'asset interdit."));
                    }
                }
                _ => return Err(HttpApiError::forbidden("Traversée de chemin interdite.")),
            }
        }

        // Essayer d'abord le fichier exact s'il existe dans le répertoire dist.
        let candidate = root.join(rel);
        if candidate.is_file() {
            let is_immutable = trimmed.starts_with("assets/");
            let mut resp = read_confined_asset(root, rel, is_immutable)?;
            if resp.content_type.starts_with("text/html") {
                apply_base_path_to_html(&mut resp, base_path);
            }
            return Ok(resp);
        }

        // Fallback SPA contrôlé uniquement hors `/api/*` et sans extension de fichier.
        if !trimmed.starts_with("api/") && trimmed != "api" && !has_file_extension(trimmed) {
            let mut resp = read_confined_asset(root, Path::new("index.html"), false)?;
            apply_base_path_to_html(&mut resp, base_path);
            return Ok(resp);
        }

        Err(HttpApiError::not_found("Ressource statique introuvable."))
    }
}

fn apply_base_path_to_html(resp: &mut StaticAssetResponse, base_path: Option<&str>) {
    let Some(prefix) = base_path.filter(|p| !p.is_empty() && *p != "/") else {
        return;
    };
    let Ok(html) = String::from_utf8(resp.bytes.clone()) else {
        return;
    };
    let rewritten = html
        .replace("src=\"/assets/", &format!("src=\"{prefix}/assets/"))
        .replace("href=\"/assets/", &format!("href=\"{prefix}/assets/"))
        .replace("src=\"./assets/", &format!("src=\"{prefix}/assets/"))
        .replace("href=\"./assets/", &format!("href=\"{prefix}/assets/"))
        .replace("href=\"./favicon.", &format!("href=\"{prefix}/favicon."))
        .replace("href=\"/favicon.", &format!("href=\"{prefix}/favicon."));
    let meta_tag = format!("    <meta name=\"unleash-base-path\" content=\"{prefix}\" />\n");
    let with_meta = if rewritten.contains("</head>") {
        rewritten.replacen("</head>", &format!("{meta_tag}</head>"), 1)
    } else {
        rewritten
    };
    resp.bytes = with_meta.into_bytes();
}

fn validate_raw_asset_uri_path(raw_path: &str) -> Result<(), HttpApiError> {
    if !raw_path.starts_with('/') || raw_path.len() > 1_024 {
        return Err(HttpApiError::bad_request("Chemin URI invalide."));
    }
    if raw_path.contains(['\\', '\0']) || raw_path.chars().any(char::is_control) {
        return Err(HttpApiError::forbidden(
            "Caractère interdit dans le chemin.",
        ));
    }
    let lower = raw_path.to_ascii_lowercase();
    if lower.contains("..")
        || lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%00")
    {
        return Err(HttpApiError::forbidden(
            "Traversée de chemin ou encodage interdit.",
        ));
    }
    Ok(())
}

fn has_file_extension(rel_path: &str) -> bool {
    let last_segment = rel_path.rsplit('/').next().unwrap_or("");
    matches!(last_segment.rfind('.'), Some(idx) if idx > 0 && idx + 1 < last_segment.len())
}

fn read_confined_asset(
    canonical_root: &Path,
    relative: &Path,
    is_immutable_asset: bool,
) -> Result<StaticAssetResponse, HttpApiError> {
    let joined = canonical_root.join(relative);
    let canonical_path = std::fs::canonicalize(&joined)
        .map_err(|_| HttpApiError::not_found("Ressource statique introuvable."))?;
    if !canonical_path.starts_with(canonical_root) {
        return Err(HttpApiError::forbidden(
            "Accès hors répertoire d'assets refusé.",
        ));
    }
    let meta = std::fs::metadata(&canonical_path)
        .map_err(|_| HttpApiError::not_found("Ressource statique introuvable."))?;
    if !meta.is_file() {
        return Err(HttpApiError::not_found("Ressource statique introuvable."));
    }
    let size = usize::try_from(meta.len()).unwrap_or(usize::MAX);
    if size > MAX_STATIC_ASSET_BYTES {
        return Err(HttpApiError::payload_too_large(MAX_STATIC_ASSET_BYTES));
    }
    let bytes = std::fs::read(&canonical_path)
        .map_err(|_| HttpApiError::internal("Lecture d'asset statique impossible."))?;
    let content_type = mime_type_for_path(&canonical_path);
    let is_html = content_type.starts_with("text/html");
    let cache_control = if is_immutable_asset && !is_html {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    Ok(StaticAssetResponse {
        bytes,
        content_type,
        cache_control,
    })
}

fn mime_type_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_assets_reject_traversal_and_serve_spa_and_mime() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("index.html"),
            "<!doctype html><html></html>",
        )
        .expect("write index");
        std::fs::create_dir_all(dir.path().join("assets")).expect("mkdir assets");
        std::fs::write(dir.path().join("assets/app.js"), "console.log('ok');").expect("write js");
        std::fs::write(dir.path().join("assets/style.css"), "body{}").expect("write css");

        let assets = StaticAssets::new(Some(dir.path()));

        let root_resp = assets.resolve("/").expect("index");
        assert_eq!(root_resp.content_type, "text/html; charset=utf-8");
        assert_eq!(root_resp.cache_control, "no-cache");

        let js_resp = assets.resolve("/assets/app.js").expect("js");
        assert_eq!(
            js_resp.content_type,
            "application/javascript; charset=utf-8"
        );
        assert_eq!(js_resp.cache_control, "public, max-age=31536000, immutable");

        // Fallback SPA sur route sans extension
        let spa_resp = assets.resolve("/projects/42").expect("spa fallback");
        assert_eq!(spa_resp.content_type, "text/html; charset=utf-8");

        // Pas de fallback SPA pour fichier inconnu avec extension ni pour /api/*
        assert!(assets.resolve("/missing.js").is_err());
        assert!(assets.resolve("/api/v1/unknown").is_err());

        // Traversées interdites
        for evil in [
            "/../../etc/passwd",
            "/assets/..%2f..%2fetc/passwd",
            "/%2e%2e/secret",
            "/assets/foo%5cbar",
            "/assets/foo\\bar",
        ] {
            assert!(assets.resolve(evil).is_err(), "devrait refuser {evil}");
        }
    }
}
