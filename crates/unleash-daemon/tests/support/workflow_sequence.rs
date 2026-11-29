// SPDX-License-Identifier: Apache-2.0
//! One-child sequence used by the startup and native completion fixtures.

use serde_json::{Value, json};

#[expect(
    clippy::unwrap_used,
    reason = "La fixture de séquence exige la tâche et le budget de sa définition"
)]
pub(super) fn sequence_at_budget(workflow: &mut Value, activation_limit: u32) {
    let mut task = workflow.get_mut("body").unwrap().take();
    *task.get_mut("max_attempts").unwrap() = json!(1);
    *workflow.get_mut("body").unwrap() =
        json!({"id": "delivery", "kind": "sequence", "steps": [task]});
    *workflow
        .pointer_mut("/budget/max_step_activations")
        .unwrap() = json!(activation_limit);
}
