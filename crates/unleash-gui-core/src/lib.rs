// SPDX-License-Identifier: Apache-2.0
//! # unleash-gui-core
//!
//! Responsabilité exclusive : Cœur de présentation agnostique de Tauri partagé entre l'hôte
//! desktop `unleash-gui` et l'hôte Web distant opt-in `unleash-web` (`ADR-27`, `ADR-03` R7).
//!
//! ## Frontières architecturales strictes
//! - `#![forbid(unsafe_code)]` et `#![deny(missing_docs)]`.
//! - **Zéro dépendance** vers `tauri`, `tauri-build`, `rusqlite`, `sqlx`, `unleash-store`,
//!   `unleash-daemon`, `unleash-web`, `unleash-aifm-bootstrap` ou `unleash-update`.
//! - Consomme exclusivement `unleash_client::UnleashClient` et `unleash_protocol` (zéro règle
//!   métier, zéro transition d'état locale, zéro accès `SQLite`).
//! - Expose la liste blanche fermée des 200 opérations rattachées à au moins un groupe `PAR-…`
//!   (exclusion permanente de `Hello`, `RecordClaim`, `RecordObservation` et `RecordJudgment`).
//! - Parse tout Markdown non fiable côté Rust (`pulldown-cmark`) en AST borné et neutralisé.
//! - Gère les abonnements `SubscribeEvents` multi-sessions sur un [`EventStreamSink`] générique
//!   avec plafonds bornés, reprise sur `EventCursor` et resynchronisation `ResyncRequired`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod errors;
pub mod inputs;
pub mod markdown;
pub mod registry;
pub mod state;
pub mod stream;

pub use errors::{GuiErrorPayload, PresentationError};
pub use inputs::{
    BeginSecretImportMeta, GuiCommandInput, GuiMarkdownInput, GuiQueryInput, GuiSubscribeInput,
    MAX_GUI_PAYLOAD_BYTES, extract_begin_secret_import_meta, prepare_command_payload,
    validate_webview_payload,
};
pub use markdown::{
    MAX_AST_DEPTH, MAX_AST_NODES, MAX_MARKDOWN_INPUT_BYTES, MarkdownBlockNode, MarkdownDocumentAst,
    MarkdownInlineNode, parse_markdown_ast, sanitize_external_url,
};
pub use registry::{
    FORBIDDEN_GUI_OPERATIONS, ensure_operation_kind, exposed_gui_operations,
    exposed_gui_parity_groups, tauri_command_name, validate_exposed_operation,
};
pub use state::{PresentationCore, current_unix_ms_nonneg};
pub use stream::{
    EventStreamSink, GuiStreamNotification, StreamLease, StreamLimits, StreamSubscriptionId,
};
