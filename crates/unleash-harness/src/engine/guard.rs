//! Évaluation pure des gardes structurées du DSL (REQ-WF-003).

use serde_json::Value;
use thiserror::Error;

use crate::ast::{Guard, GuardOp};
use crate::values::ProjectionPath;

/// Valeur de vérité d'une garde.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuardTruth {
    /// La condition est satisfaite.
    True,
    /// La condition est réfutée.
    False,
    /// La projection ne permet pas de décider.
    Unknown,
}

/// Résultat de lecture dans la projection locale au point d'évaluation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectionRead<'a> {
    /// Valeur JSON visible et observée, y compris `null`.
    Present(&'a Value),
    /// Absence établie dans une projection complète pour ce chemin.
    Absent,
    /// Valeur indisponible, masquée, périmée ou en attente d'observation.
    Unknown,
}

/// Opérande de projection incompatible avec une comparaison de garde.
#[derive(Debug, Error, Eq, PartialEq)]
#[error("type incompatible pour la comparaison {operator:?} à {path:?}")]
pub struct GuardTypeError {
    /// Chemin lu dans la projection.
    pub path: ProjectionPath,
    /// Opérateur appliqué à la valeur lue.
    pub operator: GuardOp,
}

/// Évalue une garde décodée à partir des lectures d'un état local immuable.
///
/// Le lecteur fournit les valeurs déjà résolues dans la portée de la garde
/// et leur disponibilité pour cet état.
///
/// # Errors
/// Retourne [`GuardTypeError`] pour une valeur présente de type incompatible.
pub fn evaluate_guard<'a>(
    _guard: &Guard,
    _read: &impl Fn(&ProjectionPath) -> ProjectionRead<'a>,
) -> Result<GuardTruth, GuardTypeError> {
    // Corps provisoire pour observer le premier échec de T-F005-003.
    Ok(GuardTruth::Unknown)
}
