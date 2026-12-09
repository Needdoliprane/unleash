// SPDX-License-Identifier: Apache-2.0
//! Évaluation pure des gardes structurées du DSL (REQ-WF-003).

use serde_json::Value;
use thiserror::Error;

use crate::ast::{Guard, GuardOp};
use crate::values::{ProjectionPath, SafeInteger, Scalar};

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

impl GuardTruth {
    const fn negated(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            Self::Unknown => Self::Unknown,
        }
    }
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
/// Le lecteur répond depuis le même instantané pour tous les chemins. Il
/// fournit les valeurs déjà résolues dans la portée de la garde et leur
/// disponibilité, sans consulter une source d'I/O ou l'horloge.
///
/// Dans `all`, faux domine inconnu. Dans `any`, vrai domine inconnu.
/// Les termes sont lus dans leur ordre de déclaration jusqu'à la première
/// erreur de type, même après une valeur décisive. `not` préserve inconnu.
///
/// Une comparaison portant sur une valeur absente ou indisponible donne
/// inconnu. `exists` distingue l'absence confirmée de l'indisponibilité.
/// Un entier projeté doit être représenté exactement en entier JSON sûr.
///
/// # Errors
/// Retourne [`GuardTypeError`] pour une valeur présente de type incompatible.
pub fn evaluate_guard<'a>(
    guard: &Guard,
    read: &impl Fn(&ProjectionPath) -> ProjectionRead<'a>,
) -> Result<GuardTruth, GuardTypeError> {
    match guard {
        Guard::Exists { path } => Ok(match read(path) {
            ProjectionRead::Present(_) => GuardTruth::True,
            ProjectionRead::Absent => GuardTruth::False,
            ProjectionRead::Unknown => GuardTruth::Unknown,
        }),
        Guard::All { terms } => evaluate_terms(terms, GuardTruth::False, read),
        Guard::Any { terms } => evaluate_terms(terms, GuardTruth::True, read),
        Guard::Not { term } => evaluate_guard(term, read).map(GuardTruth::negated),
        Guard::Eq { path, value } => compare(path, GuardOp::Eq, read(path), |observed| {
            scalar_equals(observed, value)
        }),
        Guard::Ne { path, value } => compare(path, GuardOp::Ne, read(path), |observed| {
            scalar_equals(observed, value).map(|equal| !equal)
        }),
        Guard::In { path, values } => compare(path, GuardOp::In, read(path), |observed| {
            let mut found = false;
            for value in values {
                found |= scalar_equals(observed, value)?;
            }
            Some(found)
        }),
        Guard::Lt { path, value } => compare(path, GuardOp::Lt, read(path), |observed| {
            safe_integer(observed).map(|observed| observed < *value)
        }),
        Guard::Lte { path, value } => compare(path, GuardOp::Lte, read(path), |observed| {
            safe_integer(observed).map(|observed| observed <= *value)
        }),
        Guard::Gt { path, value } => compare(path, GuardOp::Gt, read(path), |observed| {
            safe_integer(observed).map(|observed| observed > *value)
        }),
        Guard::Gte { path, value } => compare(path, GuardOp::Gte, read(path), |observed| {
            safe_integer(observed).map(|observed| observed >= *value)
        }),
    }
}

fn evaluate_terms<'a>(
    terms: &[Guard],
    decisive: GuardTruth,
    read: &impl Fn(&ProjectionPath) -> ProjectionRead<'a>,
) -> Result<GuardTruth, GuardTypeError> {
    terms.iter().try_fold(decisive.negated(), |previous, term| {
        let current = evaluate_guard(term, read)?;
        Ok(match (previous, current) {
            (left, right) if left == decisive || right == decisive => decisive,
            (GuardTruth::Unknown, _) | (_, GuardTruth::Unknown) => GuardTruth::Unknown,
            (identity, _) => identity,
        })
    })
}

fn compare(
    path: &ProjectionPath,
    operator: GuardOp,
    read: ProjectionRead<'_>,
    comparison: impl FnOnce(&Value) -> Option<bool>,
) -> Result<GuardTruth, GuardTypeError> {
    let ProjectionRead::Present(observed) = read else {
        return Ok(GuardTruth::Unknown);
    };
    match comparison(observed) {
        Some(true) => Ok(GuardTruth::True),
        Some(false) => Ok(GuardTruth::False),
        None => Err(GuardTypeError {
            path: path.clone(),
            operator,
        }),
    }
}

fn scalar_equals(observed: &Value, expected: &Scalar) -> Option<bool> {
    match expected {
        Scalar::Bool(expected) => observed.as_bool().map(|value| value == *expected),
        Scalar::Integer(expected) => safe_integer(observed).map(|value| value == *expected),
        Scalar::Text(expected) => observed.as_str().map(|value| value == expected.as_str()),
        Scalar::Null => observed.is_null().then_some(true),
    }
}

fn safe_integer(value: &Value) -> Option<SafeInteger> {
    SafeInteger::try_from(value.as_i64()?).ok()
}
