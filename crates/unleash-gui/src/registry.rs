// SPDX-License-Identifier: Apache-2.0
//! Registre contrôlé des opérations exposées au renderer GUI (`ADR-03` R7, `ADR-27`).
//!
//! Délègue intégralement au cœur de présentation agnostique [`unleash_gui_core::registry`].

pub use unleash_gui_core::registry::{
    FORBIDDEN_GUI_OPERATIONS, exposed_gui_operations, exposed_gui_parity_groups, tauri_command_name,
};
use unleash_protocol::{OperationKind, OperationName};

use crate::errors::GuiError;

/// Valide qu'un nom d'opération est connu et autorisé côté GUI (`is_exposed_to_gui()`).
///
/// # Errors
/// Retourne [`GuiError::ForbiddenOperation`] si l'opération est inconnue ou exclue de l'exposition GUI.
pub fn validate_exposed_operation(name: &str) -> Result<OperationName, GuiError> {
    unleash_gui_core::registry::validate_exposed_operation(name).map_err(GuiError::from)
}

/// Vérifie que le genre de l'opération correspond à la voie appelée (`Query` vs `Command`).
///
/// # Errors
/// Retourne [`GuiError::InvalidInput`] en cas de décalage entre le verbe et le type d'opération.
pub fn ensure_operation_kind(op: OperationName, expected: OperationKind) -> Result<(), GuiError> {
    unleash_gui_core::registry::ensure_operation_kind(op, expected).map_err(GuiError::from)
}
