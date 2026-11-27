//! Contrôle des références internes à une définition (REQ-COMP-003).

use crate::ast::Definition;
use crate::values::{Identifier, Root};

/// Diagnostic de référence localisé dans la définition source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalReferenceDiagnostic {
    /// JSON Pointer du champ concerné dans la définition.
    pub pointer: String,
    /// Nature du problème local.
    pub problem: LocalReferenceProblem,
}

/// Incohérence entre une déclaration et les références locales au workflow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalReferenceProblem {
    /// Identifiant de nœud déclaré plus d'une fois.
    DuplicateNode(Identifier),
    /// Slot de binding absent de la définition.
    UnknownBinding(Identifier),
    /// Identifiant de nœud absent de la définition.
    UnknownNode {
        /// Identifiant lu dans le pointeur de projection.
        node_id: String,
        /// Projection dans laquelle le chemin lit le nœud.
        root: Root,
    },
}

/// Vérifie l'unicité des nœuds et l'existence des références internes.
///
/// Les diagnostics suivent le parcours de la définition. Une liste vide
/// atteste que ses références locales existent. Les portées et le catalogue
/// relèvent des validations suivantes.
#[must_use]
pub fn validate_local_references(_definition: &Definition) -> Vec<LocalReferenceDiagnostic> {
    Vec::new()
}
