// SPDX-License-Identifier: Apache-2.0
//! Valeurs bornées utilisées dans les définitions de workflow.

use std::str::FromStr;

use serde::Deserialize;
use thiserror::Error;

/// Plus grand entier positif représentable exactement dans le profil JSON.
pub const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// Échec de validation d'une valeur du DSL.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum ValueError {
    /// Identifiant vide, trop long ou de forme invalide.
    #[error("identifiant invalide")]
    Identifier,
    /// Nombre de caractères hors de la plage du champ.
    #[error("longueur du texte hors plage")]
    TextLength,
    /// Entier hors de la plage du champ.
    #[error("entier hors plage")]
    IntegerRange,
    /// Chemin JSON invalide ou racine étrangère à la projection.
    #[error("pointeur de projection invalide")]
    ProjectionPath,
}

/// Identifiant ASCII de workflow, nœud, slot ou ressource versionnée.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[serde(try_from = "String")]
pub struct Identifier(String);

impl Identifier {
    /// Valeur textuelle de l'identifiant.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Identifier {
    type Error = ValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.len() > 128
            || !value.split(['.', '_', '-']).all(|segment| {
                !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            })
        {
            return Err(ValueError::Identifier);
        }
        Ok(Self(value))
    }
}

impl FromStr for Identifier {
    type Err = ValueError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.to_owned().try_into()
    }
}

/// Entier non signé dans un intervalle fermé.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(try_from = "u64")]
pub struct Counter<const MIN: u64, const MAX: u64>(u64);

impl<const MIN: u64, const MAX: u64> Counter<MIN, MAX> {
    /// Construit une valeur dans l'intervalle du type.
    ///
    /// # Errors
    /// Retourne [`ValueError::IntegerRange`] hors de l'intervalle.
    pub const fn new(value: u64) -> Result<Self, ValueError> {
        if value < MIN || value > MAX {
            return Err(ValueError::IntegerRange);
        }
        Ok(Self(value))
    }

    /// Valeur entière validée.
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl<const MIN: u64, const MAX: u64> TryFrom<u64> for Counter<MIN, MAX> {
    type Error = ValueError;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

/// Version positive dans la plage sûre JSON.
pub type Version = Counter<1, MAX_SAFE_INTEGER>;

/// Référence à une version exacte d'une ressource.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct VersionRef {
    /// Identifiant de la ressource.
    pub id: Identifier,
    /// Version immuable.
    pub version: Version,
}

impl VersionRef {
    /// Associe un identifiant et une version validés.
    pub const fn new(id: Identifier, version: Version) -> Self {
        Self { id, version }
    }
}

/// Niveau d'un rôle dans la hiérarchie d'orchestration.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub enum Level {
    /// Exécutant.
    N,
    /// Leader.
    #[serde(rename = "N+1")]
    NPlusOne,
    /// Superviseur.
    #[serde(rename = "N+2")]
    NPlusTwo,
}

/// Texte dont la longueur en caractères Unicode est bornée.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(try_from = "String")]
pub struct Text<const MIN: usize, const MAX: usize>(String);

impl<const MIN: usize, const MAX: usize> Text<MIN, MAX> {
    /// Contenu sans normalisation.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<const MIN: usize, const MAX: usize> TryFrom<String> for Text<MIN, MAX> {
    type Error = ValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if !(MIN..=MAX).contains(&value.chars().count()) {
            return Err(ValueError::TextLength);
        }
        Ok(Self(value))
    }
}

impl<const MIN: usize, const MAX: usize> FromStr for Text<MIN, MAX> {
    type Err = ValueError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.to_owned().try_into()
    }
}

/// Entier signé dans la plage sûre JSON.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(try_from = "i64")]
pub struct SafeInteger(i64);

impl SafeInteger {
    /// Valeur entière validée.
    pub const fn get(self) -> i64 {
        self.0
    }
}

impl TryFrom<i64> for SafeInteger {
    type Error = ValueError;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        let limit = MAX_SAFE_INTEGER.cast_signed();
        if !(-limit..=limit).contains(&value) {
            return Err(ValueError::IntegerRange);
        }
        Ok(Self(value))
    }
}

/// Scalaire admis par les gardes de comparaison.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(untagged)]
pub enum Scalar {
    /// Booléen JSON.
    Bool(bool),
    /// Entier sûr JSON.
    Integer(SafeInteger),
    /// Texte, éventuellement vide.
    Text(Text<0, 8192>),
    /// Valeur nulle.
    Null,
}

/// Racine d'un chemin dans la projection d'une activation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Root {
    /// Entrées du run.
    Input,
    /// Résultats des nœuds.
    Results,
    /// Faits de la projection.
    Facts,
    /// Valeurs d'itération et lots du profil v1.2.
    Items,
}

/// JSON Pointer limité aux racines de projection du workflow.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(try_from = "String")]
pub struct ProjectionPath {
    root: Root,
    value: String,
}

impl ProjectionPath {
    /// Pointeur tel qu'il figure dans la définition.
    pub fn as_str(&self) -> &str {
        &self.value
    }

    /// Racine du pointeur.
    pub const fn root(&self) -> Root {
        self.root
    }
}

impl TryFrom<String> for ProjectionPath {
    type Error = ValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let path = value.strip_prefix('/').ok_or(ValueError::ProjectionPath)?;
        let (name, suffix) = path.split_once('/').unwrap_or((path, ""));
        let root = match name {
            "input" => Root::Input,
            "results" => Root::Results,
            "facts" => Root::Facts,
            "items" => Root::Items,
            _ => return Err(ValueError::ProjectionPath),
        };

        if value.chars().count() > 1024 {
            return Err(ValueError::ProjectionPath);
        }
        let mut bytes = suffix.bytes();
        while let Some(byte) = bytes.next() {
            if byte == b'~' && !matches!(bytes.next(), Some(b'0' | b'1')) {
                return Err(ValueError::ProjectionPath);
            }
        }
        Ok(Self { root, value })
    }
}

impl FromStr for ProjectionPath {
    type Err = ValueError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.to_owned().try_into()
    }
}
