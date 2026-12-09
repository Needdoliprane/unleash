// SPDX-License-Identifier: Apache-2.0
//! REQ-CORE-004: the explicit workspace adoption payload is closed.
#![allow(clippy::expect_used)]
use serde_json::json;
use unleash_protocol::dto::core_admin::AdoptWorkspacePayload;

#[test]
fn t_v2_workspace_adoption_payload_closed() {
    let payload: AdoptWorkspacePayload =
        serde_json::from_value(json!({"root_path":"/project/work"})).expect("typed root");
    assert_eq!(payload.root_path, "/project/work");
    assert_eq!(
        serde_json::to_value(payload).expect("round-trip"),
        json!({"root_path":"/project/work"})
    );
    for invalid in [
        json!({}),
        json!({"root_path":true}),
        json!({"root_path":"/project/work","unexpected":true}),
    ] {
        assert!(serde_json::from_value::<AdoptWorkspacePayload>(invalid).is_err());
    }
}
