// SPDX-License-Identifier: Apache-2.0
//! Constructeurs concis de champs et lecture contextuelle du formulaire clavier.

use std::collections::BTreeMap;

use unleash_domain::{ProjectId, Revision};
use uuid::Uuid;

use crate::state::TuiState;

use super::{CommandFormField, FieldKind, grapheme_count};

// ---------------------------------------------------------------------------
// Constructeurs concis de champs & lecture contextuelle
// ---------------------------------------------------------------------------

pub(super) fn txt(
    key: &'static str,
    label: &'static str,
    value: &str,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::Text,
        required,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

pub(super) fn uuid_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::Uuid,
        required,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

pub(super) fn sha_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::Sha256,
        required,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

pub(super) fn oid_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::GitOid,
        required,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

pub(super) fn json_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::JsonObject,
        required,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

pub(super) fn int_f(
    key: &'static str,
    label: &'static str,
    value: i64,
    min: i64,
    max: i64,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    let val = value.to_string();
    let cursor = grapheme_count(&val);
    CommandFormField {
        key,
        label,
        kind: FieldKind::Int { min, max },
        required,
        value: val,
        cursor,
        edited_by_user: false,
        help,
    }
}

pub(super) fn opt_int_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    min: i64,
    max: i64,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::Int { min, max },
        required: false,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

pub(super) fn bool_f(
    key: &'static str,
    label: &'static str,
    value: bool,
    help: &'static str,
) -> CommandFormField {
    let val = if value {
        String::from("true")
    } else {
        String::from("false")
    };
    let cursor = grapheme_count(&val);
    CommandFormField {
        key,
        label,
        kind: FieldKind::Bool,
        required: true,
        value: val,
        cursor,
        edited_by_user: false,
        help,
    }
}

pub(super) fn enum_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    opts: &'static [&'static str],
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::Enum(opts),
        required: true,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

pub(super) fn csv_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::CsvList,
        required,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

pub(super) fn field_map(fields: &[CommandFormField]) -> BTreeMap<&'static str, String> {
    fields
        .iter()
        .map(|f| (f.key, f.value.trim().to_owned()))
        .collect()
}

pub(super) fn parse_csv(raw: &str) -> Vec<String> {
    raw.split([',', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(super) fn str_or(
    map: &BTreeMap<&'static str, String>,
    key: &'static str,
    fallback: &str,
) -> String {
    map.get(key)
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| fallback.to_owned())
}

pub(super) fn opt_str(map: &BTreeMap<&'static str, String>, key: &'static str) -> Option<String> {
    map.get(key).filter(|s| !s.is_empty()).cloned()
}

pub(super) fn int_or(
    map: &BTreeMap<&'static str, String>,
    key: &'static str,
    fallback: i64,
) -> i64 {
    map.get(key)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(fallback)
}

pub(super) fn u64_or(
    map: &BTreeMap<&'static str, String>,
    key: &'static str,
    fallback: u64,
) -> u64 {
    map.get(key)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(fallback)
}

pub(super) fn bool_or(
    map: &BTreeMap<&'static str, String>,
    key: &'static str,
    fallback: bool,
) -> bool {
    match map.get(key).map(String::as_str) {
        Some("true") => true,
        Some("false") => false,
        _ => fallback,
    }
}

pub(super) fn uuid_or(
    map: &BTreeMap<&'static str, String>,
    key: &'static str,
    fallback: Uuid,
) -> Uuid {
    map.get(key)
        .and_then(|s| Uuid::parse_str(s).ok())
        .filter(|u| !u.is_nil())
        .unwrap_or(fallback)
}

pub(super) fn opt_uuid_str(id: Option<Uuid>) -> String {
    id.filter(|u| !u.is_nil())
        .map_or_else(String::new, |u| u.to_string())
}

pub(super) fn opt_project(state: &TuiState) -> Option<ProjectId> {
    state.spaces.overview.selected_project
}

pub(super) fn ctx_project_rev(state: &TuiState, pid: Option<ProjectId>) -> Revision {
    let Some(pid) = pid else {
        return Revision::new(1);
    };
    state
        .spaces
        .overview
        .projects
        .iter()
        .find(|p| p.project_id == pid)
        .map_or(Revision::new(1), |p| p.revision)
}

pub(super) fn opt_mission(state: &TuiState) -> Option<(Uuid, Revision)> {
    state
        .spaces
        .overview
        .missions
        .iter()
        .find(|m| Some(m.mission_id) == state.spaces.overview.selected_mission)
        .or_else(|| state.spaces.overview.missions.first())
        .map(|m| (m.mission_id.as_uuid(), m.revision))
}

pub(super) fn opt_distinct_consumer_mission(
    state: &TuiState,
    producer: Option<Uuid>,
) -> Option<Uuid> {
    state
        .spaces
        .overview
        .missions
        .iter()
        .map(|m| m.mission_id.as_uuid())
        .find(|id| Some(*id) != producer)
}

pub(super) fn opt_run(state: &TuiState) -> Option<(Uuid, Revision)> {
    state
        .workflows
        .selected_run()
        .map(|(_, r, rev)| (r.as_uuid(), rev))
}

pub(super) fn ctx_repo_id(state: &TuiState) -> String {
    state
        .spaces
        .workspaces
        .repo_id
        .as_deref()
        .or_else(|| {
            state
                .spaces
                .workspaces
                .repositories
                .first()
                .map(String::as_str)
        })
        .unwrap_or("")
        .to_owned()
}

pub(super) fn ctx_lineage(state: &TuiState) -> Uuid {
    state
        .authority_generation
        .map_or_else(Uuid::nil, |a| a.as_uuid())
}
