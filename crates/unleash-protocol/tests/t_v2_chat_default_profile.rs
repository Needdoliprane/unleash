// SPDX-License-Identifier: Apache-2.0
//! REQ-MODEL-002: closed chat preference edits and exact configured identity.
#![allow(
    clippy::unwrap_used,
    reason = "Synthetic local fixtures and explicit contract assertions"
)]
use serde_json::json;
use unleash_protocol::dto::{ChatDefaultProfile, ChatDefaultProfileChange};

#[test]
fn t_v2_chat_default_change_is_closed() {
    for value in [
        json!({"operation":"set","profile_id":"00000000-0000-4000-8000-000000000001","profile_version":1}),
        json!({"operation":"clear"}),
    ] {
        assert!(serde_json::from_value::<ChatDefaultProfileChange>(value).is_ok());
    }
    for value in [
        json!({"operation":"clear","profile_id":"00000000-0000-4000-8000-000000000001"}),
        json!({"operation":"set","profile_id":"00000000-0000-4000-8000-000000000001"}),
        json!({"operation":"set","profile_id":"bad","profile_version":1}),
        json!({"operation":"set","profile_id":"00000000-0000-4000-8000-000000000001","profile_version":1,"allow_remote":true}),
        json!(null),
    ] {
        assert!(serde_json::from_value::<ChatDefaultProfileChange>(value).is_err());
    }
}

#[test]
fn t_v2_chat_default_projection_pins_digest_and_version() {
    let value = json!({"profile_id":"00000000-0000-4000-8000-000000000001","profile_version":4,"configuration_digest":format!("sha256:{}","ab".repeat(32))});
    let parsed: ChatDefaultProfile = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(parsed.profile_version, 4);
    assert_eq!(serde_json::to_value(parsed).unwrap(), value);
    let mut value = value;
    value
        .as_object_mut()
        .unwrap()
        .insert("ready".into(), json!(true));
    assert!(serde_json::from_value::<ChatDefaultProfile>(value).is_err());
}
