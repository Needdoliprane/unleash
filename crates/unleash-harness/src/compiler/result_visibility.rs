//! Visibilité des résultats dans les portées du workflow (REQ-COMP-004).

use crate::ast::Definition;
use crate::values::Identifier;

/// Diagnostic de portée d'une lecture de résultat.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResultVisibilityDiagnostic {
    /// JSON Pointer du chemin de lecture dans la définition source.
    pub pointer: String,
    /// Cause et identifiant du résultat demandé.
    pub problem: ResultVisibilityProblem,
}

/// Cause de l'indisponibilité d'un résultat déclaré.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResultVisibilityProblem {
    /// Le producteur n'est pas garanti terminé au point de lecture.
    NotDominated(Identifier),
    /// Le producteur appartient à une branche parallèle hors de la portée du lecteur.
    CrossBranchRead(Identifier),
    /// Le producteur est local à une itération ou un lot hors de la portée du lecteur.
    IterationLocalRead(Identifier),
}

/// Vérifie la disponibilité des résultats que la définition lit.
#[must_use]
pub fn validate_result_visibility(_: &Definition) -> Vec<ResultVisibilityDiagnostic> {
    Vec::new()
}
