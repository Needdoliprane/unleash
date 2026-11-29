// SPDX-License-Identifier: Apache-2.0
//! Evaluate the guard of the pinned one-child sequence using the child's validated output.

use serde_json::{Value, json};
use unleash_domain::GuardTruth;
use unleash_harness::ast::{NodeKind, TaskType, decode};
use unleash_harness::engine::guard::{self, ProjectionRead, evaluate_guard};
use unleash_protocol::canonicalize_to_vec;
use unleash_store::StoreError;

use super::{output_contract_unavailable, parse_worker_output_document};

pub(super) fn evaluate_done(
    definition: &Value,
    candidate: &[u8],
) -> Result<GuardTruth, StoreError> {
    let definition =
        decode(&canonicalize_to_vec(definition)?).map_err(|_| output_contract_unavailable())?;
    let NodeKind::Sequence(sequence) = definition.body().kind() else {
        return Err(output_contract_unavailable());
    };
    let mut steps = sequence.steps();
    let task = steps.next().ok_or_else(output_contract_unavailable)?;
    if task.task_type() != Some(TaskType::ExecuteSkill) || steps.next().is_some() {
        return Err(output_contract_unavailable());
    }
    let result = json!({"status":"succeeded","outputs":parse_worker_output_document(candidate)?});
    let projection = json!({"results":{
        (task.id().as_str()): &result,
        (definition.body().id().as_str()): &result,
    }});
    let truth = evaluate_guard(definition.success_when(), &|path| {
        let path = path.as_str();
        if let Some(value) = projection.pointer(path) {
            ProjectionRead::Present(value)
        } else if path.starts_with("/results/") {
            ProjectionRead::Absent
        } else {
            ProjectionRead::Unknown
        }
    })
    .map_err(|_| output_contract_unavailable())?;
    Ok(match truth {
        guard::GuardTruth::True => GuardTruth::True,
        guard::GuardTruth::False => GuardTruth::False,
        guard::GuardTruth::Unknown => GuardTruth::Unknown,
    })
}
