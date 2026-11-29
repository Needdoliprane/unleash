// SPDX-License-Identifier: Apache-2.0
//! Reconnaissance du format de bundle d'un skill épinglé.

use serde_json::Value;

/// Reconnaît le bundle v1 et le bundle v2 avec son unique opérateur natif versionné.
#[must_use]
pub fn is_supported_skill_format(document: &Value) -> bool {
    let schema = document.get("schema_version").and_then(Value::as_str);
    match (schema, document.get("native_executor")) {
        (Some("unleash.skill.v1"), None) => true,
        (Some("unleash.skill.v2"), Some(Value::Object(executor))) => {
            executor.len() == 2
                && executor.get("kind").and_then(Value::as_str) == Some("json_sha256")
                && executor.get("version").and_then(Value::as_u64) == Some(1)
        }
        _ => false,
    }
}
