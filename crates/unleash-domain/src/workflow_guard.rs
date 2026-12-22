// SPDX-License-Identifier: Apache-2.0
//! Types de domaine et évaluateur pur de gardes DSL pour la reprise mécanique
//! (`FIAB-1391`, `FIAB-1392`, `FIAB-1394`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::GuardTruth;

/// Plus grand entier signé représentable exactement en JSON (IEEE 754).
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
/// Plus petit entier signé représentable exactement en JSON (IEEE 754).
const MIN_SAFE_INTEGER: i64 = -9_007_199_254_740_991;

/// Décision durable d'une jointure `parallel` ayant atteint son seuil (`FIAB-1391`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommittedParallelJoin {
    /// Clé canonique d'activation de la jointure (`<node_id>@<activation_scope>`).
    pub join_activation_key: String,
    /// Identifiant du nœud `parallel` dans la définition engagée.
    pub node_id: String,
    /// Vecteur d'itération logique au moment de l'activation.
    pub iteration_vector: Vec<u32>,
    /// Identifiants des branches gagnantes dans l'ordre de décision.
    pub winning_branches: Vec<String>,
    /// Activations de boucles `for_each` visitées par les branches gagnantes.
    #[serde(default)]
    pub visited_loops: Vec<String>,
    /// Activations de boucles `for_each` arrêtées dans des branches perdantes.
    #[serde(default)]
    pub stopped_loops: Vec<StoppedForEachLoop>,
    /// Projection immuable du résultat de jointure (`{"status":"succeeded","outputs":{"branches":...}}`).
    pub output: Value,
}

/// Arrêt explicite d'une boucle `for_each` appartenant à une branche perdante d'une jointure
/// `parallel` satisfaite (`FIAB-1392`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoppedForEachLoop {
    /// Clé d'activation du curseur `for_each` arrêté (sans jamais avancer `next_index`).
    pub loop_id: String,
    /// Identifiant du nœud `parallel` ayant atteint son seuil.
    pub parallel_node_id: String,
    /// Identifiant de la branche perdante ayant subi un arrêt définitif.
    pub branch_id: String,
    /// Motif durable d'arrêt définitif de la branche perdante.
    pub reason: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProjectionRead<'a> {
    Present(&'a Value),
    Absent,
    Unknown,
}

/// Évalue une garde structurée du DSL (`completion.success_when`) à partir d'une projection
/// immuable (`pinned_inputs`, `admitted_facts`, `body_results`, `top_items`), avec la même
/// sémantique trivaluée (`True` / `False` / `Unknown`) que le moteur du harness (`FIAB-1394`).
///
/// # Errors
/// Retourne un message explicatif si la garde JSON est malformée ou si un opérande présent
/// possède un type incompatible avec l'opérateur demandé.
pub fn evaluate_workflow_guard_json(
    guard_json: &Value,
    pinned_inputs: Option<&Map<String, Value>>,
    admitted_facts: Option<&Map<String, Value>>,
    body_results: Option<&Map<String, Value>>,
    top_items: Option<&[Value]>,
) -> Result<GuardTruth, String> {
    let inputs_val = pinned_inputs.cloned().map(Value::Object);
    let facts_val = admitted_facts.cloned().map(Value::Object);
    let items_val = top_items.map(|slice| Value::Array(slice.to_vec()));
    eval_guard(guard_json, &|path| {
        read_projection_path(
            path,
            inputs_val.as_ref(),
            facts_val.as_ref(),
            body_results,
            items_val.as_ref(),
        )
    })
}

fn eval_guard<'a>(
    guard: &Value,
    read: &impl Fn(&str) -> ProjectionRead<'a>,
) -> Result<GuardTruth, String> {
    let obj = guard
        .as_object()
        .ok_or_else(|| "garde de complétion non objet".to_owned())?;
    let op = obj
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| "opérateur `op` absent dans la garde".to_owned())?;

    match op {
        "exists" => {
            let path = required_path(obj)?;
            Ok(match read(path) {
                ProjectionRead::Present(_) => GuardTruth::True,
                ProjectionRead::Absent => GuardTruth::False,
                ProjectionRead::Unknown => GuardTruth::Unknown,
            })
        }
        "all" => eval_terms(required_terms(obj)?, GuardTruth::False, read),
        "any" => eval_terms(required_terms(obj)?, GuardTruth::True, read),
        "not" => {
            let term = obj
                .get("term")
                .ok_or_else(|| "champ `term` absent pour `not`".to_owned())?;
            Ok(negate_truth(eval_guard(term, read)?))
        }
        "eq" => {
            let path = required_path(obj)?;
            let expected = obj
                .get("value")
                .ok_or_else(|| "champ `value` absent pour `eq`".to_owned())?;
            compare_read(path, op, read(path), |obs| scalar_equals(obs, expected))
        }
        "ne" => {
            let path = required_path(obj)?;
            let expected = obj
                .get("value")
                .ok_or_else(|| "champ `value` absent pour `ne`".to_owned())?;
            compare_read(path, op, read(path), |obs| {
                scalar_equals(obs, expected).map(|eq| !eq)
            })
        }
        "in" => {
            let path = required_path(obj)?;
            let values = obj
                .get("values")
                .and_then(Value::as_array)
                .ok_or_else(|| "champ `values` absent pour `in`".to_owned())?;
            compare_read(path, op, read(path), |obs| {
                let mut found = false;
                for expected in values {
                    found |= scalar_equals(obs, expected)?;
                }
                Some(found)
            })
        }
        "lt" | "lte" | "gt" | "gte" => {
            let path = required_path(obj)?;
            let expected = obj
                .get("value")
                .and_then(safe_integer)
                .ok_or_else(|| format!("borne entière sûre absente pour `{op}`"))?;
            compare_read(path, op, read(path), |obs| {
                let observed = safe_integer(obs)?;
                Some(match op {
                    "lt" => observed < expected,
                    "lte" => observed <= expected,
                    "gt" => observed > expected,
                    "gte" => observed >= expected,
                    _ => unreachable!(),
                })
            })
        }
        other => Err(format!("opérateur de garde inconnu `{other}`")),
    }
}

fn eval_terms<'a>(
    terms: &[Value],
    decisive: GuardTruth,
    read: &impl Fn(&str) -> ProjectionRead<'a>,
) -> Result<GuardTruth, String> {
    terms
        .iter()
        .try_fold(negate_truth(decisive), |previous, term| {
            let current = eval_guard(term, read)?;
            Ok(match (previous, current) {
                (left, right) if left == decisive || right == decisive => decisive,
                (GuardTruth::Unknown, _) | (_, GuardTruth::Unknown) => GuardTruth::Unknown,
                (identity, _) => identity,
            })
        })
}

const fn negate_truth(truth: GuardTruth) -> GuardTruth {
    match truth {
        GuardTruth::True => GuardTruth::False,
        GuardTruth::False => GuardTruth::True,
        GuardTruth::Unknown => GuardTruth::Unknown,
    }
}

fn required_path(obj: &Map<String, Value>) -> Result<&str, String> {
    obj.get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "champ `path` absent dans la garde".to_owned())
}

fn required_terms(obj: &Map<String, Value>) -> Result<&[Value], String> {
    obj.get("terms")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| "champ `terms` absent dans la garde".to_owned())
}

fn compare_read(
    path: &str,
    op: &str,
    read: ProjectionRead<'_>,
    cmp: impl FnOnce(&Value) -> Option<bool>,
) -> Result<GuardTruth, String> {
    let ProjectionRead::Present(observed) = read else {
        return Ok(GuardTruth::Unknown);
    };
    match cmp(observed) {
        Some(true) => Ok(GuardTruth::True),
        Some(false) => Ok(GuardTruth::False),
        None => Err(format!(
            "type incompatible pour la comparaison `{op}` à `{path}`"
        )),
    }
}

fn scalar_equals(observed: &Value, expected: &Value) -> Option<bool> {
    match expected {
        Value::Bool(b) => observed.as_bool().map(|v| v == *b),
        Value::Number(_) => {
            let exp = safe_integer(expected)?;
            safe_integer(observed).map(|v| v == exp)
        }
        Value::String(s) => observed.as_str().map(|v| v == s.as_str()),
        Value::Null => observed.is_null().then_some(true),
        Value::Array(_) | Value::Object(_) => None,
    }
}

fn safe_integer(value: &Value) -> Option<i64> {
    let n = value.as_i64()?;
    (MIN_SAFE_INTEGER..=MAX_SAFE_INTEGER)
        .contains(&n)
        .then_some(n)
}

fn read_projection_path<'a>(
    path: &str,
    pinned_inputs: Option<&'a Value>,
    admitted_facts: Option<&'a Value>,
    body_results: Option<&'a Map<String, Value>>,
    top_items: Option<&'a Value>,
) -> ProjectionRead<'a> {
    let trimmed = path.strip_prefix('/').unwrap_or(path);
    let (head, suffix) = trimmed.split_once('/').unwrap_or((trimmed, ""));
    match head {
        "input" => {
            if let Some(inputs) = pinned_inputs {
                if suffix.is_empty() {
                    return ProjectionRead::Present(inputs);
                }
                if let Some(val) = resolve_json_pointer(inputs, suffix) {
                    return ProjectionRead::Present(val);
                }
            }
            if let Some(items) = top_items {
                if suffix == "rows" {
                    return ProjectionRead::Present(items);
                }
                if let Some(sub) = suffix.strip_prefix("rows/") {
                    return resolve_json_pointer(items, sub)
                        .map_or(ProjectionRead::Absent, ProjectionRead::Present);
                }
            }
            if pinned_inputs.is_some() {
                ProjectionRead::Absent
            } else {
                ProjectionRead::Unknown
            }
        }
        "facts" => {
            if let Some(facts) = admitted_facts {
                if suffix.is_empty() {
                    return ProjectionRead::Present(facts);
                }
                if let Some(val) = resolve_json_pointer(facts, suffix) {
                    return ProjectionRead::Present(val);
                }
            }
            ProjectionRead::Unknown
        }
        "results" => {
            let Some(results) = body_results else {
                return ProjectionRead::Unknown;
            };
            if suffix.is_empty() {
                return ProjectionRead::Absent;
            }
            let (node_id, rest) = suffix.split_once('/').unwrap_or((suffix, ""));
            let Some(res_val) = results.get(node_id) else {
                return ProjectionRead::Absent;
            };
            if rest.is_empty() {
                return ProjectionRead::Present(res_val);
            }
            resolve_json_pointer(res_val, rest)
                .map_or(ProjectionRead::Absent, ProjectionRead::Present)
        }
        _ => ProjectionRead::Absent,
    }
}

fn resolve_json_pointer<'a>(root: &'a Value, rel_path: &str) -> Option<&'a Value> {
    let mut current = root;
    for raw_seg in rel_path.split('/') {
        let seg = raw_seg.replace("~1", "/").replace("~0", "~");
        match current {
            Value::Object(map) => current = map.get(&seg)?,
            Value::Array(arr) => {
                let idx = seg.parse::<usize>().ok()?;
                current = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(current)
}
