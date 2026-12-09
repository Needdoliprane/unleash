// SPDX-License-Identifier: Apache-2.0
//! Types explicites des résultats lus par la garde de fin du sous-ensemble v1 (REQ-COMP-004).

use std::collections::BTreeMap;

use serde_json::Value;

use crate::ast::{Definition, Guard, Node, NodeKind};
use crate::values::{Root, Scalar};

use super::CompilationDiagnostic;
use super::guard_paths::for_each_guard_path;

/// Type de sortie explicite pris en charge par la comparaison de gardes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ResultOutputType {
    /// Entier JSON.
    Integer,
    /// Booléen JSON.
    Boolean,
    /// Chaîne JSON.
    String,
    /// Valeur nulle JSON.
    Null,
}

impl ResultOutputType {
    fn accepts_guard(self, guard: &Guard) -> bool {
        match guard {
            Guard::Eq { value, .. } | Guard::Ne { value, .. } => self.accepts_scalar(value),
            Guard::In { values, .. } => values.iter().all(|value| self.accepts_scalar(value)),
            Guard::Lt { .. } | Guard::Lte { .. } | Guard::Gt { .. } | Guard::Gte { .. } => {
                self == Self::Integer
            }
            Guard::Exists { .. } | Guard::All { .. } | Guard::Any { .. } | Guard::Not { .. } => {
                true
            }
        }
    }

    fn accepts_scalar(self, scalar: &Scalar) -> bool {
        matches!(
            (self, scalar),
            (Self::Integer, Scalar::Integer(_))
                | (Self::Boolean, Scalar::Bool(_))
                | (Self::String, Scalar::Text(_))
                | (Self::Null, Scalar::Null)
        )
    }
}

pub(super) fn first_incompatible_result_guard(
    definition: &Definition,
    binding_schemas: &BTreeMap<&str, &Value>,
) -> Option<CompilationDiagnostic> {
    let mut schemas = BTreeMap::new();
    let _ = collect_output_schemas(definition.body(), binding_schemas, &mut schemas);
    let mut status = None;
    let mut output = None;
    for_each_guard_path(
        definition.success_when(),
        "/completion/success_when",
        &mut |guard, path, pointer| {
            if status.is_some() || path.root() != Root::Results {
                return;
            }
            let mut tokens = path.as_str().split('/').skip(2);
            let (Some(node_id), Some(field)) = (tokens.next(), tokens.next()) else {
                return;
            };
            match field {
                "status" if tokens.next().is_none() => {
                    if !ResultOutputType::String.accepts_guard(guard)
                        && let Ok(producer) = node_id.parse()
                    {
                        status = Some(CompilationDiagnostic::IncompatibleResultStatus {
                            pointer,
                            producer,
                            operator: guard.op(),
                        });
                    }
                }
                "outputs" if output.is_none() => {
                    if let Some(expected) = schemas
                        .get(node_id)
                        .and_then(|schema| declared_type(schema, tokens))
                        && !expected.accepts_guard(guard)
                        && let Ok(producer) = node_id.parse()
                    {
                        output = Some(CompilationDiagnostic::IncompatibleResultOutput {
                            pointer,
                            producer,
                            operator: guard.op(),
                            expected,
                        });
                    }
                }
                _ => {}
            }
        },
    );
    // Le diagnostic de statut garde sa priorité sur le nouveau contrôle de sortie.
    status.or(output)
}

fn collect_output_schemas<'node, 'catalogue>(
    node: &'node Node,
    bindings: &BTreeMap<&str, &'catalogue Value>,
    schemas: &mut BTreeMap<&'node str, &'catalogue Value>,
) -> Option<&'catalogue Value> {
    let schema = match node.kind() {
        NodeKind::Task(task) => bindings.get(task.binding().as_str()).copied(),
        NodeKind::Sequence(sequence) => {
            let mut last = None;
            for step in sequence.steps() {
                last = collect_output_schemas(step, bindings, schemas);
            }
            last
        }
        _ => None,
    }?;
    let _ = schemas.insert(node.id().as_str(), schema);
    Some(schema)
}

fn declared_type<'path>(
    mut schema: &Value,
    tokens: impl Iterator<Item = &'path str>,
) -> Option<ResultOutputType> {
    for token in tokens {
        if schema.get("type")?.as_str()? != "object" {
            return None;
        }
        let key = token.replace("~1", "/").replace("~0", "~");
        schema = schema.get("properties")?.get(key)?;
    }
    match schema.get("type")?.as_str()? {
        "integer" => Some(ResultOutputType::Integer),
        "boolean" => Some(ResultOutputType::Boolean),
        "string" => Some(ResultOutputType::String),
        "null" => Some(ResultOutputType::Null),
        _ => None,
    }
}
