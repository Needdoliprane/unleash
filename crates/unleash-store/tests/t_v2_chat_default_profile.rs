// SPDX-License-Identifier: Apache-2.0
//! REQ-UI-010, REQ-MODEL-002: explicit absence of a chat preference in the Settings snapshot.
#![allow(
    clippy::unwrap_used,
    reason = "Synthetic local fixtures and explicit contract assertions"
)]
use serde_json::Value;
use unleash_store::{SettingsScopeKind, StoreConfig, UnleashStore};
use unleash_testkit::local_test_dir;

#[test]
fn t_v2_chat_default_absence_is_explicit_in_settings_snapshot() {
    let dir = local_test_dir("chat-default-settings").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let snapshot = store
        .read_settings_snapshot(SettingsScopeKind::User, "default")
        .unwrap();
    let value = serde_json::to_value(snapshot.value).unwrap();
    assert!(
        value.get("chat_default_profile").is_some(),
        "ReadSettings must explicitly project the absence of a chat preference"
    );
    assert_eq!(value.get("chat_default_profile"), Some(&Value::Null));
}
