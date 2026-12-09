// SPDX-License-Identifier: Apache-2.0
//! Sélection du validateur de forme JSON local du harness (REQ-CONTRACT-001 et 002).

use std::io::{self, Write};

use jsonschema::Draft;
use serde_json::Value;
use thiserror::Error;

const MAX_JSON_BYTES: usize = 1024 * 1024;
const MAX_JSON_DEPTH: usize = 64;

/// Schéma local et instance de la cible d'un contrôle de forme.
#[derive(Clone, Copy, Debug)]
pub struct SchemaCheck<'a> {
    /// Schéma JSON Draft 2020-12.
    pub schema: &'a Value,
    /// Valeur JSON à contrôler.
    pub instance: &'a Value,
}

/// Résultat structurel du contrôle d'une instance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SchemaVerdict {
    /// L'instance respecte le schéma.
    Pass,
    /// L'instance enfreint le schéma.
    Fail,
}

/// Motif de refus avant l'évaluation de l'instance.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
#[non_exhaustive]
pub enum SchemaRuleError {
    /// L'implémentation demandée est indisponible à cette interface.
    #[error("validateur de forme inconnu")]
    UnknownValidator,
    /// Les paramètres doivent contenir uniquement une cible `input` ou `output`.
    #[error("paramètres de validateur invalides")]
    InvalidRuleParameters,
    /// Le schéma est invalide, hors profil ou contient une référence indisponible.
    #[error("schéma JSON local Draft 2020-12 invalide")]
    InvalidSchema,
    /// L'instance ou le schéma dépasse une borne de taille ou de profondeur.
    #[error("document JSON trop volumineux ou trop profond pour la validation")]
    SchemaLimitExceeded,
}

/// Évalue la règle `json_schema` sur la cible choisie par ses paramètres.
///
/// Le verdict décrit la forme. Le schéma et l'instance de la cible sont bornés
/// à 1 Mio de JSON compact et 64 niveaux de conteneurs. La résolution se limite
/// aux ressources du document et aux méta-schémas intégrés du validateur.
///
/// # Errors
/// Retourne [`SchemaRuleError`] si le validateur, ses paramètres ou son schéma
/// sont indisponibles ou invalides, ou si une borne du document est dépassée.
pub fn evaluate_schema_rule(
    validator: &str,
    parameters: &Value,
    input: SchemaCheck<'_>,
    output: SchemaCheck<'_>,
) -> Result<SchemaVerdict, SchemaRuleError> {
    if validator != "json_schema" {
        return Err(SchemaRuleError::UnknownValidator);
    }

    let target = parameters
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("target"))
        .and_then(Value::as_str);
    let SchemaCheck { schema, instance } = match target {
        Some("input") => input,
        Some("output") => output,
        _ => return Err(SchemaRuleError::InvalidRuleParameters),
    };
    check_json_bounds(instance)?;
    check_json_bounds(schema)?;

    if Draft::Draft202012.detect(schema) != Draft::Draft202012 {
        return Err(SchemaRuleError::InvalidSchema);
    }
    let compiled = jsonschema::draft202012::options()
        .offline()
        .should_validate_formats(true)
        .build(schema)
        .map_err(|_| SchemaRuleError::InvalidSchema)?;
    Ok(if compiled.is_valid(instance) {
        SchemaVerdict::Pass
    } else {
        SchemaVerdict::Fail
    })
}

fn check_json_bounds(value: &Value) -> Result<(), SchemaRuleError> {
    if !within_json_depth(value, 0) {
        return Err(SchemaRuleError::SchemaLimitExceeded);
    }
    serde_json::to_writer(JsonByteBudget(MAX_JSON_BYTES), value)
        .map_err(|_| SchemaRuleError::SchemaLimitExceeded)
}

fn within_json_depth(value: &Value, depth: usize) -> bool {
    let check_child = |child| within_json_depth(child, depth + 1);
    match value {
        Value::Array(values) => depth < MAX_JSON_DEPTH && values.iter().all(check_child),
        Value::Object(fields) => depth < MAX_JSON_DEPTH && fields.values().all(check_child),
        _ => true,
    }
}

// Compte les octets que produirait le sérialiseur dans un tampon JSON, sans les stocker.
struct JsonByteBudget(usize);

impl Write for JsonByteBudget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
