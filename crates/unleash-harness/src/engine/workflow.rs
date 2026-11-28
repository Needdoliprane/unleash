//! Transitions pures du reducer de workflow.

use crate::{
    ast::{ChoiceNode, Node},
    engine::guard::{GuardTypeError, ProjectionRead},
    values::ProjectionPath,
};

/// Résultat de sélection d'un nœud de choix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ChoiceSelection<'a> {
    /// Branche retenue dans l'AST publié.
    Selected(&'a Node),
    /// Une garde indécidable empêche de sélectionner la branche.
    Suspended,
}

/// Sélectionne une branche à partir de la projection locale du choix (REQ-WF-003).
///
/// # Errors
/// Propage l'erreur de type d'une garde évaluée.
pub fn select_choice<'choice, 'projection>(
    choice: &'choice ChoiceNode,
    _read: &impl Fn(&ProjectionPath) -> ProjectionRead<'projection>,
) -> Result<ChoiceSelection<'choice>, GuardTypeError> {
    // Corps provisoire pour observer le premier échec du témoin de sélection.
    Ok(ChoiceSelection::Selected(choice.otherwise()))
}
