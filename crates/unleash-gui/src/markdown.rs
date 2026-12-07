// SPDX-License-Identifier: Apache-2.0
//! Parseur Markdown vers AST borné côté Rust (`pulldown-cmark`, `ADR-03` R7, `ADR-27`).
//!
//! Délègue intégralement au cœur de présentation agnostique [`unleash_gui_core::markdown`].

pub use unleash_gui_core::markdown::{
    MAX_AST_DEPTH, MAX_AST_NODES, MAX_MARKDOWN_INPUT_BYTES, MarkdownBlockNode, MarkdownDocumentAst,
    MarkdownInlineNode, sanitize_external_url,
};

use crate::errors::GuiError;

/// Analyse un document Markdown brut en AST sûr et borné pour le renderer React.
///
/// # Errors
/// Retourne [`GuiError::InvalidInput`] si l'entrée dépasse [`MAX_MARKDOWN_INPUT_BYTES`].
pub fn parse_markdown_ast(input: &str) -> Result<MarkdownDocumentAst, GuiError> {
    unleash_gui_core::markdown::parse_markdown_ast(input).map_err(GuiError::from)
}
