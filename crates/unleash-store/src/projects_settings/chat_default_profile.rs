// SPDX-License-Identifier: Apache-2.0
//! A scoped chat preference pins configuration without granting model authority.

use rusqlite::Connection;
use serde_json::{Map, Value};
use unleash_domain::{AuthorityGeneration, ProjectId};
use unleash_protocol::ReasonCode;
use unleash_protocol::dto::{ChatDefaultProfile, ChatDefaultProfileChange};

use crate::{SettingsScopeKind, StoreError, model_selection_bindings, provider_profiles};

const KEY: &str = "chat_default_profile";

pub(super) fn read(extra: &Map<String, Value>) -> Result<Option<ChatDefaultProfile>, StoreError> {
    extra
        .get(KEY)
        .filter(|value| !value.is_null())
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(StoreError::from)
}

fn conflict(message: &str) -> StoreError {
    StoreError::ContractViolation {
        reason: Some(ReasonCode::ModelConfigurationConflict),
        message: message.to_owned(),
    }
}

pub(super) fn apply(
    conn: &Connection,
    authority_generation: AuthorityGeneration,
    scope_kind: SettingsScopeKind,
    scope_id: &str,
    patch: Option<&Map<String, Value>>,
    current: &Map<String, Value>,
    next: &mut Map<String, Value>,
) -> Result<(), StoreError> {
    let Some(change) = patch.and_then(|patch| patch.get(KEY)) else {
        if let Some(retained) = current.get(KEY) {
            next.insert(KEY.into(), retained.clone());
        }
        return Ok(());
    };
    let project: Option<ProjectId> = match scope_kind {
        SettingsScopeKind::User if scope_id == "default" => None,
        SettingsScopeKind::Project => Some(scope_id.parse()?),
        _ => {
            return Err(conflict(
                "chat default requires user/default or exact project scope",
            ));
        }
    };
    let change: ChatDefaultProfileChange = serde_json::from_value(change.clone())?;
    match change {
        ChatDefaultProfileChange::Clear {} => {
            next.remove(KEY);
        }
        ChatDefaultProfileChange::Set {
            profile_id,
            profile_version,
        } => {
            if profile_id.is_nil() || !(1..=9_007_199_254_740_991).contains(&profile_version) {
                return Err(conflict(
                    "chat default requires a nonzero exact profile reference",
                ));
            }
            let configured = provider_profiles::resolve(conn, profile_id, profile_version)?
                .ok_or_else(|| conflict("chat default profile is unavailable"))?;
            let reference =
                model_selection_bindings::PreferredProfileRef::from_configured(&configured);
            let retained = model_selection_bindings::require_profile(
                conn,
                authority_generation,
                project,
                &reference,
            )?;
            next.insert(
                KEY.into(),
                serde_json::to_value(ChatDefaultProfile {
                    profile_id,
                    profile_version,
                    configuration_digest: retained.configuration_digest,
                })?,
            );
        }
    }
    Ok(())
}
