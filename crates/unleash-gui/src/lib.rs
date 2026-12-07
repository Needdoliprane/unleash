// SPDX-License-Identifier: Apache-2.0
//! # unleash-gui
//!
//! Responsabilité exclusive : Hôte desktop Tauri 2 d'OVPT Unleash (`ADR-03`, `F014`).
//!
//! ## Frontières architecturales strictes
//! - `#![forbid(unsafe_code)]`.
//! - Consomme exclusivement `unleash_client::UnleashClient` (zéro `rusqlite`, zéro règle métier,
//!   zéro machine d'état parallèle).
//! - Expose exactement les 200 opérations du catalogue rattachées à au moins un groupe `PAR-…`,
//!   en excluant explicitement `Hello`, `RecordClaim`, `RecordObservation` et `RecordJudgment`.
//! - Restreint les capacités Tauri à la seule fenêtre `main`, avec CSP de production stricte et
//!   sans plugin `shell`, `fs` ou `http`.
//! - Parse tout document Markdown côté Rust en AST borné avant exposition au renderer React.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod commands;
pub mod errors;
pub use unleash_gui_core::inputs;
pub mod markdown;
pub mod registry;
pub mod secret_bridge;
pub mod state;
pub mod ts_export;
pub mod update_bridge;

pub use commands::{
    GuiCommandInput, GuiMarkdownInput, GuiQueryInput, GuiSubscribeInput, MAX_GUI_PAYLOAD_BYTES,
    validate_webview_payload,
};
pub use errors::{GuiError, GuiErrorPayload};
pub use markdown::{
    MAX_AST_DEPTH, MAX_AST_NODES, MAX_MARKDOWN_INPUT_BYTES, MarkdownBlockNode, MarkdownDocumentAst,
    MarkdownInlineNode, parse_markdown_ast, sanitize_external_url,
};
pub use registry::{
    FORBIDDEN_GUI_OPERATIONS, ensure_operation_kind, exposed_gui_operations,
    exposed_gui_parity_groups, tauri_command_name, validate_exposed_operation,
};
pub use secret_bridge::{
    MAX_NATIVE_SECRET_BYTES, MAX_SECRET_IDENTIFIER_BYTES, MAX_SECRET_PROMPT_LABEL_BYTES,
    MAX_SECRET_PURPOSE_BYTES, NativeSecretImportOutcome, NativeSecretImportSpec,
    NativeSecretImportState, NativeSecretReadResult, NativeSecretReader,
    PlatformSecretPromptReader, SECRET_IMPORT_SESSION_TTL_MS, complete_native_secret_import,
    complete_native_secret_import_with_sink, gui_complete_native_secret_import,
};
pub use state::{
    EventStreamSink, GuiAppState, GuiStreamNotification, PresentationCore, StreamLimits,
};
pub use update_bridge::{
    DEFAULT_GUI_MAX_ARTIFACT_BYTES, DEFAULT_GUI_UPDATE_TIMEOUT_MS, DEFAULT_RELEASE_KEY_ID,
    GuiUpdateApplyRequest, GuiUpdateApplyResponse, GuiUpdateApplyStatus, GuiUpdateCheckRequest,
    GuiUpdateCheckResponse, GuiUpdateCheckStatus, GuiUpdaterPolicy, MAX_GUI_MANIFEST_BYTES,
    apply_release_update, check_release_update, current_platform_triple, gui_apply_update,
    gui_check_update, parse_ed25519_public_key_hex,
};

use tauri::Manager as _;
use unleash_client::ClientConfig;

/// Politique fail-closed appliquée à toute tentative d'ouverture de nouvelle fenêtre `WebView` (`window.open`, liens `target="_blank"`, `SEC-P3-4`).
#[must_use]
pub fn deny_new_window<R: tauri::Runtime>(
    url: &tauri::Url,
) -> tauri::webview::NewWindowResponse<R> {
    tracing::warn!(
        scheme = url.scheme(),
        host = url.host_str().unwrap_or(""),
        "Ouverture de nouvelle fenêtre WebView refusée (fail-closed)"
    );
    tauri::webview::NewWindowResponse::Deny
}

/// Vérifie qu'une navigation de la `WebView` reste strictement confinée aux origines locales
/// de l'application Tauri (`tauri://localhost` ou `http(s)://tauri.localhost` sans port, `A04-204`).
#[must_use]
pub fn is_allowed_webview_navigation(url: &tauri::Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let scheme = url.scheme();
    if scheme == "tauri" {
        return matches!(url.host_str(), None | Some("localhost")) && url.port().is_none();
    }
    if scheme == "http" || scheme == "https" {
        return url.host_str() == Some("tauri.localhost") && url.port().is_none();
    }
    false
}

/// Attache l'état [`GuiAppState`], le garde de navigation et le routeur des commandes autorisées à un [`tauri::Builder`].
///
/// Cette fonction est générique sur [`tauri::Runtime`] afin d'être réutilisée à l'identique par
/// le binaire de production (`Wry`) et par la suite de tests headless (`MockRuntime`).
#[must_use]
pub fn configure_builder<R: tauri::Runtime>(
    builder: tauri::Builder<R>,
    state: GuiAppState,
) -> tauri::Builder<R> {
    let nav_guard = tauri::plugin::Builder::<R>::new("unleash_navigation_guard")
        .on_navigation(|_webview, url| {
            let allowed = is_allowed_webview_navigation(url);
            if !allowed {
                tracing::warn!(
                    scheme = url.scheme(),
                    host = url.host_str().unwrap_or(""),
                    "Navigation WebView hors origine locale refusée (A04-204)"
                );
            }
            allowed
        })
        .build();
    let builder = builder.plugin(nav_guard).manage(state).setup(|app| {
        if app.get_webview_window("main").is_none() {
            let win_builder = if let Some(cfg) =
                app.config().app.windows.iter().find(|w| w.label == "main")
            {
                tauri::WebviewWindowBuilder::from_config(app.handle(), cfg)?
            } else {
                tauri::WebviewWindowBuilder::new(app.handle(), "main", tauri::WebviewUrl::default())
            };
            win_builder
                .on_new_window(|url, _features| deny_new_window(&url))
                .build()?;
        }
        Ok(())
    });
    commands::install_invoke_handler(builder)
}

/// Démarre l'application desktop Tauri 2 sur le runtime natif (`Wry`).
///
/// La fermeture de la fenêtre ou de l'hôte libère uniquement l'état client local et n'émet aucune
/// commande d'arrêt vers le daemon ni les jobs en cours (`REQ-UI-013`).
///
/// # Errors
/// Retourne [`GuiError::Tauri`] si la construction ou la boucle événementielle Tauri échoue.
pub fn run(initial_client_config: Option<ClientConfig>) -> Result<(), GuiError> {
    let state = GuiAppState::new(initial_client_config);
    let app = configure_builder(tauri::Builder::default(), state)
        .build(tauri::generate_context!())
        .map_err(|e| GuiError::Tauri(e.to_string()))?;
    app.run(|_app_handle, _event| {});
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_allowed_webview_navigation;

    #[test]
    fn a04_204_navigation_guard_allows_only_local_tauri_origins() {
        for allowed in [
            "tauri://localhost/",
            "tauri://localhost/index.html",
            "http://tauri.localhost/",
            "https://tauri.localhost/index.html",
        ] {
            let url = tauri::Url::parse(allowed).expect("URL locale valide");
            assert!(
                is_allowed_webview_navigation(&url),
                "devrait autoriser {allowed}"
            );
        }

        for denied in [
            "http://127.0.0.1:18080/e-form.html",
            "https://example.com/",
            "http://evil.tauri.localhost/",
            "http://evil@tauri.localhost/",
            "tauri://user:pass@localhost/",
            "https://tauri.localhost:8443/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<h1>x</h1>",
        ] {
            let url = tauri::Url::parse(denied).expect("URL de test valide");
            assert!(
                !is_allowed_webview_navigation(&url),
                "devrait refuser {denied}"
            );
        }
    }

    #[test]
    fn sec_p3_4_new_window_policy_denies_all_popups() {
        for raw in ["https://example.com/", "tauri://localhost/"] {
            let url = tauri::Url::parse(raw).expect("URL de test valide");
            assert!(matches!(
                super::deny_new_window::<tauri::test::MockRuntime>(&url),
                tauri::webview::NewWindowResponse::Deny
            ));
        }
    }
}
