// SPDX-License-Identifier: Apache-2.0
//! Transitions pures du reducer de workflow.

use crate::{
    ast::{ChoiceNode, Node},
    engine::guard::{GuardTruth, GuardTypeError, ProjectionRead, evaluate_guard},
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
/// Les cas sont examinés dans l'ordre publié. Une garde inconnue suspend le choix.
/// La branche par défaut est retenue après des gardes toutes fausses.
///
/// # Errors
/// Propage l'erreur de type d'une garde évaluée.
pub fn select_choice<'choice, 'projection>(
    choice: &'choice ChoiceNode,
    read: &impl Fn(&ProjectionPath) -> ProjectionRead<'projection>,
) -> Result<ChoiceSelection<'choice>, GuardTypeError> {
    for case in choice.cases() {
        match evaluate_guard(case.when(), read)? {
            GuardTruth::True => return Ok(ChoiceSelection::Selected(case.then())),
            GuardTruth::False => {}
            GuardTruth::Unknown => return Ok(ChoiceSelection::Suspended),
        }
    }
    Ok(ChoiceSelection::Selected(choice.otherwise()))
}
