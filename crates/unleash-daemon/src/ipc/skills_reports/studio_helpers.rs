// SPDX-License-Identifier: Apache-2.0

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeSet;
use std::collections::HashSet;
use unleash_domain::DiscoveryReceiptId;
use unleash_domain::DraftId;
use unleash_domain::ProjectId;
use unleash_domain::RegistryVersionId;
use unleash_domain::Revision;
use unleash_domain::Sha256Digest;
use unleash_domain::TimestampMs;
use unleash_protocol::ReasonCode;
use unleash_protocol::dto::PublishedVersionState;
use unleash_protocol::dto::RegistryDraftProjection;
use unleash_protocol::dto::RegistrySearchItem;
use unleash_protocol::dto::RegistryVersionProjection;
use unleash_protocol::dto::RoleModelPolicyProjection;
use unleash_protocol::dto::ScopeKind;
use unleash_protocol::dto::VersionDiffEntry;
use unleash_protocol::dto::VersionUsageItem;
use unleash_protocol::from_json_str_strict;
use unleash_store::StoreError;
use unleash_store::registry_studio::PublicationState;
use unleash_store::registry_studio::RegistryBundleDocument;
use unleash_store::registry_studio::RegistryDraftDetail;
use unleash_store::registry_studio::RegistryScopeKind;
use unleash_store::registry_studio::RegistryVersionRecord;
use unleash_store::registry_studio::StudioEntryKind;
use uuid::Uuid;

// ============================================================================
// Helpers Studio / Scope / Binding
// ============================================================================

pub(in crate::ipc) fn deterministic_version_uuid(registry_version_id: &str) -> Uuid {
    let digest = Sha256Digest::from_bytes(registry_version_id.as_bytes());
    let mut bytes = [0_u8; 16];
    for (dst, src) in bytes.iter_mut().zip(digest.as_raw_bytes().iter()) {
        *dst = *src;
    }
    Uuid::from_bytes(bytes)
}

fn store_scope_to_wire(scope: RegistryScopeKind) -> ScopeKind {
    match scope {
        RegistryScopeKind::Global => ScopeKind::Global,
        RegistryScopeKind::Project => ScopeKind::Project,
        RegistryScopeKind::Repository => ScopeKind::Repository,
    }
}

const fn scope_kind_str(scope: ScopeKind) -> &'static str {
    match scope {
        ScopeKind::Global => "global",
        ScopeKind::User => "user",
        ScopeKind::Repository => "repository",
        ScopeKind::Workspace => "workspace",
        _ => "project",
    }
}

pub(super) fn map_draft_detail_to_wire(detail: &RegistryDraftDetail) -> RegistryDraftProjection {
    let raw_mode = detail
        .document
        .metadata
        .get("raw_content_mode")
        .and_then(Value::as_str)
        == Some("markdown");
    let content = if raw_mode {
        Some(detail.document.instructions_markdown.clone())
    } else {
        serde_json::to_string(&detail.document).ok()
    };
    RegistryDraftProjection {
        draft_id: detail.draft.draft_id.to_string(),
        entry_kind: detail.draft.entry_kind.as_str().to_owned(),
        scope_kind: store_scope_to_wire(detail.draft.scope_kind),
        namespace: detail.draft.scope_owner_key.clone(),
        entry_id: detail.draft.entry_id.clone(),
        content_hash: detail.draft.content_hash,
        content,
        validation_report_id: detail.draft.validation_report_id.map(|id| id.to_string()),
        revision: detail.draft.revision.as_u64(),
    }
}

pub(super) fn map_version_to_wire(
    v: &RegistryVersionRecord,
    model_policy: Option<RoleModelPolicyProjection>,
) -> RegistryVersionProjection {
    RegistryVersionProjection {
        version_id: RegistryVersionId::from_uuid(deterministic_version_uuid(
            &v.registry_version_id,
        )),
        entry_kind: v.entry_kind.as_str().to_owned(),
        scope_kind: store_scope_to_wire(v.scope_kind),
        namespace: v.scope_owner_key.clone(),
        id: v.entry_id.clone(),
        version: u32::try_from(v.version).unwrap_or(u32::MAX),
        schema_version: v.schema_version,
        content_hash: v.content_hash,
        status: match v.publication_state {
            PublicationState::Published => PublishedVersionState::Published,
            PublicationState::Deprecated => PublishedVersionState::Deprecated,
            PublicationState::Revoked => PublishedVersionState::Revoked,
        },
        author_principal_id: v.author_principal_id.clone(),
        discovery_receipt_id: v.discovery_receipt_id,
        evaluation_report_id: v.evaluation_report_id.to_string(),
        published_at_ms: v.published_at_ms.as_i64(),
        model_policy,
    }
}

pub(super) fn package_role_bundle_document(
    role_id: &str,
    content: Option<&str>,
    skills: &[String],
    provenance_ref: Option<&str>,
    discovery_receipt_id: Option<DiscoveryReceiptId>,
) -> RegistryBundleDocument {
    if let Some(raw) = content
        && let Ok(mut parsed) = from_json_str_strict::<RegistryBundleDocument>(raw)
    {
        attach_bundle_metadata(
            &mut parsed.metadata,
            provenance_ref,
            discovery_receipt_id,
            false,
        );
        if parsed.dependencies.is_empty() && !skills.is_empty() {
            parsed.dependencies = skills.to_vec();
        }
        return parsed;
    }
    let mut metadata = json!({});
    attach_bundle_metadata(&mut metadata, provenance_ref, discovery_receipt_id, true);
    RegistryBundleDocument {
        title: role_id.to_owned(),
        instructions_markdown: content.unwrap_or_default().to_owned(),
        contract: json!({}),
        permissions: Vec::new(),
        dependencies: skills.to_vec(),
        metadata,
    }
}

pub(super) fn package_skill_bundle_document(
    skill_id: &str,
    content: &str,
    contract_ref: Option<&str>,
    provenance_ref: Option<&str>,
    discovery_receipt_id: Option<DiscoveryReceiptId>,
) -> RegistryBundleDocument {
    if let Ok(mut parsed) = from_json_str_strict::<RegistryBundleDocument>(content) {
        attach_bundle_metadata(
            &mut parsed.metadata,
            provenance_ref,
            discovery_receipt_id,
            false,
        );
        return parsed;
    }
    let mut metadata = json!({});
    attach_bundle_metadata(&mut metadata, provenance_ref, discovery_receipt_id, true);
    RegistryBundleDocument {
        title: skill_id.to_owned(),
        instructions_markdown: content.to_owned(),
        contract: match contract_ref {
            Some(c) => json!({ "contract_ref": c }),
            None => json!({}),
        },
        permissions: Vec::new(),
        dependencies: Vec::new(),
        metadata,
    }
}

fn attach_bundle_metadata(
    metadata: &mut Value,
    provenance_ref: Option<&str>,
    discovery_receipt_id: Option<DiscoveryReceiptId>,
    markdown_mode: bool,
) {
    if !metadata.is_object() {
        *metadata = json!({});
    }
    if let Some(obj) = metadata.as_object_mut() {
        if let Some(prov) = provenance_ref {
            obj.insert(String::from("provenance_ref"), json!(prov));
        }
        if let Some(disc) = discovery_receipt_id {
            obj.insert(
                String::from("discovery_receipt_id"),
                json!(disc.to_string()),
            );
        }
        if markdown_mode {
            obj.insert(String::from("raw_content_mode"), json!("markdown"));
        }
    }
}

pub(super) fn merge_role_bundle_document(
    existing: &RegistryBundleDocument,
    role_id: Option<&str>,
    content: Option<&str>,
    skills: Option<Vec<String>>,
) -> RegistryBundleDocument {
    if let Some(raw) = content
        && let Ok(parsed) = from_json_str_strict::<RegistryBundleDocument>(raw)
    {
        return parsed;
    }
    let mut doc = existing.clone();
    if let Some(id) = role_id {
        id.clone_into(&mut doc.title);
    }
    if let Some(raw) = content {
        raw.clone_into(&mut doc.instructions_markdown);
    }
    if let Some(deps) = skills {
        doc.dependencies = deps;
    }
    doc
}

pub(super) fn merge_skill_bundle_document(
    existing: &RegistryBundleDocument,
    skill_id: Option<&str>,
    content: Option<&str>,
    contract_ref: Option<&str>,
) -> RegistryBundleDocument {
    if let Some(raw) = content
        && let Ok(parsed) = from_json_str_strict::<RegistryBundleDocument>(raw)
    {
        return parsed;
    }
    let mut doc = existing.clone();
    if let Some(id) = skill_id {
        id.clone_into(&mut doc.title);
    }
    if let Some(raw) = content {
        raw.clone_into(&mut doc.instructions_markdown);
    }
    if let Some(c) = contract_ref {
        doc.contract = json!({ "contract_ref": c });
    }
    doc
}

fn resolve_repository_project_ids_conn(
    conn: &Connection,
    repo_id: &str,
) -> Result<Vec<ProjectId>, StoreError> {
    let mut out = BTreeSet::new();
    let mut proj_stmt = conn.prepare("SELECT project_id, repositories_json FROM projects")?;
    let proj_rows = proj_stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    for (pid_raw, repos_json) in proj_rows {
        let pid = pid_raw.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("projects.project_id invalide en base"))
        })?;
        let repos: Vec<Value> = from_json_str_strict(&repos_json).map_err(|e| {
            StoreError::StorageCorrupt(format!("projects.repositories_json corrompu : {e}"))
        })?;
        if repos
            .iter()
            .any(|item| item.get("repo_id").and_then(Value::as_str) == Some(repo_id))
        {
            out.insert(pid);
        }
    }

    for sql in [
        "SELECT DISTINCT project_id FROM worktrees WHERE repo_id = ?1",
        "SELECT DISTINCT project_id FROM integration_candidates WHERE repo_id = ?1",
    ] {
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt
            .query_map([repo_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for pid_raw in rows {
            let pid = pid_raw.parse::<ProjectId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from("project_id de dépôt corrompu en base"))
            })?;
            out.insert(pid);
        }
    }

    Ok(out.into_iter().collect())
}

pub(super) fn resolve_studio_scope(
    conn: &Connection,
    wire_scope: Option<ScopeKind>,
    wire_owner_key: Option<&str>,
    envelope_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(RegistryScopeKind, String), StoreError> {
    if let Some(ep) = envelope_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let scope_kind = match (wire_scope, envelope_project) {
        (Some(ScopeKind::Global), _) | (None, None) => RegistryScopeKind::Global,
        (Some(ScopeKind::Project), _) | (None, Some(_)) => RegistryScopeKind::Project,
        (Some(ScopeKind::Repository), _) => RegistryScopeKind::Repository,
        (Some(_), _) => {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("scope_kind doit être global, project ou repository"),
            });
        }
    };
    let owner_key = match scope_kind {
        RegistryScopeKind::Global => {
            if allowed.is_some() {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::AccessDenied),
                    message: String::from(
                        "Session restreinte par projet interdite sur la portée globale",
                    ),
                });
            }
            String::from("global")
        }
        RegistryScopeKind::Project => {
            let pid = if let Some(raw) = wire_owner_key {
                let p: ProjectId = raw.parse().map_err(|_| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("scope_owner_key projet invalide"),
                })?;
                if envelope_project.is_some_and(|ep| ep != p) {
                    return Err(StoreError::ScopeDenied {
                        reason: Some(ReasonCode::AccessDenied),
                        message: String::from("scope_owner_key diffère du projet de commande"),
                    });
                }
                p
            } else {
                envelope_project.ok_or_else(|| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from(
                        "project_id ou scope_owner_key requis pour portée projet",
                    ),
                })?
            };
            if allowed.is_some_and(|set| !set.contains(&pid)) {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::AccessDenied),
                    message: String::from("Projet hors du périmètre autorisé"),
                });
            }
            pid.to_string()
        }
        RegistryScopeKind::Repository => {
            let repo_id = wire_owner_key
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("scope_owner_key requis pour portée repository"),
                })?;
            let repo_projects = resolve_repository_project_ids_conn(conn, repo_id)?;
            if repo_projects.is_empty() {
                return Err(StoreError::NotFound(String::from(
                    "dépôt de registre introuvable",
                )));
            }
            if let Some(ep) = envelope_project
                && !repo_projects.contains(&ep)
            {
                return Err(StoreError::NotFound(String::from(
                    "dépôt de registre introuvable",
                )));
            }
            if let Some(set) = allowed
                && !repo_projects.iter().any(|p| set.contains(p))
            {
                return Err(StoreError::NotFound(String::from(
                    "dépôt de registre introuvable",
                )));
            }
            repo_id.to_owned()
        }
    };
    Ok((scope_kind, owner_key))
}

pub(in crate::ipc) fn enforce_target_project_visibility(
    target_project: Option<ProjectId>,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    not_found_msg: &str,
) -> Result<(), StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    match (target_project, explicit_project, allowed) {
        (Some(tp), Some(ep), _) if tp != ep => Err(StoreError::NotFound(not_found_msg.to_owned())),
        (Some(tp), _, Some(set)) if !set.contains(&tp) => {
            Err(StoreError::NotFound(not_found_msg.to_owned()))
        }
        (None, Some(_), _) | (None, _, Some(_)) => {
            Err(StoreError::NotFound(not_found_msg.to_owned()))
        }
        _ => Ok(()),
    }
}

pub(super) fn check_registry_read_visibility(
    conn: &Connection,
    scope_kind: RegistryScopeKind,
    scope_owner_key: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<bool, StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    match scope_kind {
        RegistryScopeKind::Project => {
            let pid: ProjectId = scope_owner_key.parse().map_err(|_| {
                StoreError::StorageCorrupt(String::from("scope_owner_key projet invalide en base"))
            })?;
            Ok(explicit_project.is_none_or(|ep| ep == pid)
                && allowed.is_none_or(|set| set.contains(&pid)))
        }
        RegistryScopeKind::Repository => {
            if explicit_project.is_none() && allowed.is_none() {
                return Ok(true);
            }
            let repo_projects = resolve_repository_project_ids_conn(conn, scope_owner_key)?;
            Ok(repo_projects.iter().any(|p| {
                explicit_project.is_none_or(|ep| ep == *p)
                    && allowed.is_none_or(|set| set.contains(p))
            }))
        }
        RegistryScopeKind::Global => Ok(true),
    }
}

pub(super) fn enforce_registry_read_scope(
    conn: &Connection,
    scope_kind: RegistryScopeKind,
    scope_owner_key: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    if !check_registry_read_visibility(
        conn,
        scope_kind,
        scope_owner_key,
        explicit_project,
        allowed,
    )? {
        return Err(StoreError::NotFound(String::from(
            "entrée de registre introuvable",
        )));
    }
    Ok(())
}

pub(super) fn enforce_registry_write_scope(
    conn: &Connection,
    scope_kind: RegistryScopeKind,
    scope_owner_key: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    if scope_kind == RegistryScopeKind::Global && allowed.is_some() {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Modification globale interdite sous portée projet restreinte"),
        });
    }
    if !check_registry_read_visibility(
        conn,
        scope_kind,
        scope_owner_key,
        explicit_project,
        allowed,
    )? {
        return Err(StoreError::NotFound(String::from(
            "entrée de registre introuvable",
        )));
    }
    Ok(())
}

pub(super) struct StudioDraftRow {
    pub(super) draft_id: DraftId,
    pub(super) scope_kind: RegistryScopeKind,
    pub(super) scope_owner_key: String,
    pub(super) entry_id: String,
    pub(super) content_hash: Sha256Digest,
    pub(super) validation_report_id: Option<Uuid>,
    pub(super) revision: Revision,
}

pub(super) fn read_studio_draft_row_conn(
    conn: &Connection,
    kind: StudioEntryKind,
    draft_id: DraftId,
) -> Result<StudioDraftRow, StoreError> {
    let row: Option<(String, String, String, String, Option<String>, i64)> = conn
        .query_row(
            "SELECT scope_kind, scope_owner_key, entry_id, content_hash, validation_report_id, revision
               FROM registry_drafts
              WHERE draft_id = ?1 AND entry_kind = ?2",
            params![draft_id.to_string(), kind.as_str()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((sk_str, owner, entry_id, hash_str, val_opt, stored_rev)) = row else {
        return Err(StoreError::NotFound(String::from(
            "brouillon de registre introuvable",
        )));
    };
    let draft_revision = u64::try_from(stored_rev).map_err(|_| {
        StoreError::StorageCorrupt(String::from("registry_drafts.revision négative"))
    })?;
    let val_uuid = val_opt
        .as_deref()
        .map(|s| {
            Uuid::parse_str(s).map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "registry_drafts.validation_report_id invalide",
                ))
            })
        })
        .transpose()?;
    Ok(StudioDraftRow {
        draft_id,
        scope_kind: parse_registry_scope(&sk_str)?,
        scope_owner_key: owner,
        entry_id,
        content_hash: hash_str.parse().map_err(|_| {
            StoreError::StorageCorrupt(String::from("registry_drafts.content_hash invalide"))
        })?,
        validation_report_id: val_uuid,
        revision: Revision::new(draft_revision),
    })
}

pub(super) fn collect_studio_search_items_sql(
    conn: &Connection,
    kind: StudioEntryKind,
    term: Option<&str>,
    scope_kind: Option<ScopeKind>,
    status_filter: Option<&str>,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<RegistrySearchItem>, StoreError> {
    let scope_str = scope_kind.map(scope_kind_str);
    let needle = term
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let mut ranked_items = Vec::new();

    if matches!(status_filter, None | Some("draft" | "validated")) {
        collect_studio_draft_items_sql(
            conn,
            kind,
            scope_str,
            needle.as_deref(),
            status_filter,
            explicit_project,
            allowed,
            &mut ranked_items,
        )?;
    }

    if matches!(
        status_filter,
        None | Some("published" | "deprecated" | "revoked")
    ) {
        collect_studio_version_items_sql(
            conn,
            kind,
            scope_str,
            needle.as_deref(),
            status_filter,
            explicit_project,
            allowed,
            &mut ranked_items,
        )?;
    }

    ranked_items.sort_by(|(a, a_rank), (b, b_rank)| {
        a.id.cmp(&b.id)
            .then_with(|| a_rank.cmp(b_rank))
            .then_with(|| b.version.cmp(&a.version))
            .then_with(|| a.namespace.cmp(&b.namespace))
    });
    Ok(ranked_items.into_iter().map(|(item, _)| item).collect())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Collecte SQL filtrée des brouillons studio"
)]
fn collect_studio_draft_items_sql(
    conn: &Connection,
    kind: StudioEntryKind,
    scope_str: Option<&str>,
    needle: Option<&str>,
    status_filter: Option<&str>,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    items: &mut Vec<(RegistrySearchItem, u8)>,
) -> Result<(), StoreError> {
    let mut d_stmt = conn.prepare(
        "SELECT draft_id, scope_kind, scope_owner_key, entry_id, validation_report_id, revision
           FROM registry_drafts
          WHERE entry_kind = ?1
            AND (?2 IS NULL OR scope_kind = ?2)
          ORDER BY entry_id ASC",
    )?;
    let drafts = d_stmt
        .query_map(params![kind.as_str(), scope_str], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (draft_id, sk_str, owner, entry_id, val_id, rev) in drafts {
        let sk = parse_registry_scope(&sk_str)?;
        if !check_registry_read_visibility(conn, sk, &owner, explicit_project, allowed)? {
            continue;
        }
        if let Some(q) = needle
            && !entry_id.to_lowercase().contains(q)
            && !draft_id.to_lowercase().contains(q)
        {
            continue;
        }
        let st = if val_id.is_some() {
            "validated"
        } else {
            "draft"
        };
        if status_filter.is_some_and(|sf| sf != st) {
            continue;
        }
        let rev_u64 = u64::try_from(rev).map_err(|_| {
            StoreError::StorageCorrupt(String::from("registry_drafts.revision négative"))
        })?;
        items.push((
            RegistrySearchItem {
                id: entry_id,
                draft_id: Some(draft_id),
                version_id: None,
                version: 0,
                namespace: owner,
                status: String::from(st),
                revision: rev_u64,
            },
            scope_precedence_rank(sk),
        ));
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Collecte SQL des versions publiées studio"
)]
fn collect_studio_version_items_sql(
    conn: &Connection,
    kind: StudioEntryKind,
    scope_str: Option<&str>,
    needle: Option<&str>,
    status_filter: Option<&str>,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    items: &mut Vec<(RegistrySearchItem, u8)>,
) -> Result<(), StoreError> {
    let mut v_stmt = conn.prepare(
        "SELECT registry_version_id, scope_kind, scope_owner_key, entry_id, version, publication_state
           FROM registry_versions
          WHERE entry_kind = ?1
            AND (?2 IS NULL OR scope_kind = ?2)
            AND (?3 IS NULL OR publication_state = ?3)
          ORDER BY entry_id ASC, version DESC",
    )?;
    let versions = v_stmt
        .query_map(params![kind.as_str(), scope_str, status_filter], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (ver_id, sk_str, owner, entry_id, ver_i64, pub_state) in versions {
        let sk = parse_registry_scope(&sk_str)?;
        if !check_registry_read_visibility(conn, sk, &owner, explicit_project, allowed)? {
            continue;
        }
        if let Some(q) = needle
            && !entry_id.to_lowercase().contains(q)
            && !ver_id.to_lowercase().contains(q)
        {
            continue;
        }
        let ver_u32 = u32::try_from(ver_i64).map_err(|_| {
            StoreError::StorageCorrupt(String::from("registry_versions.version hors bornes"))
        })?;
        let ver_uuid = deterministic_version_uuid(&ver_id);
        let current_agg_rev_i64: i64 = conn.query_row(
            "SELECT COALESCE(MAX(aggregate_revision), 1)
               FROM events
              WHERE aggregate_type = 'registry_version' AND aggregate_id = ?1",
            [ver_uuid.to_string()],
            |r| r.get(0),
        )?;
        let current_agg_rev = u64::try_from(current_agg_rev_i64).unwrap_or(1);
        items.push((
            RegistrySearchItem {
                id: entry_id,
                draft_id: None,
                version_id: Some(ver_uuid.to_string()),
                version: ver_u32,
                namespace: owner,
                status: pub_state,
                revision: current_agg_rev,
            },
            scope_precedence_rank(sk),
        ));
    }
    Ok(())
}

pub(super) fn read_draft_scope_conn(
    conn: &Connection,
    kind: StudioEntryKind,
    draft_id: DraftId,
) -> Result<(RegistryScopeKind, String), StoreError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT scope_kind, scope_owner_key
               FROM registry_drafts
              WHERE draft_id = ?1 AND entry_kind = ?2",
            params![draft_id.to_string(), kind.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((sk_raw, owner)) = row else {
        return Err(StoreError::NotFound(String::from(
            "brouillon de registre introuvable",
        )));
    };
    Ok((parse_registry_scope(&sk_raw)?, owner))
}

pub(super) const fn scope_precedence_rank(scope: RegistryScopeKind) -> u8 {
    match scope {
        RegistryScopeKind::Repository => 0,
        RegistryScopeKind::Project => 1,
        RegistryScopeKind::Global => 2,
    }
}

fn pick_highest_precedence_scoped_id<T>(
    candidates: Vec<(RegistryScopeKind, T)>,
    ambiguous_message: &'static str,
) -> Result<Option<T>, StoreError> {
    let Some(best_rank) = candidates
        .iter()
        .map(|(sk, _)| scope_precedence_rank(*sk))
        .min()
    else {
        return Ok(None);
    };
    let mut winners = candidates
        .into_iter()
        .filter(|(sk, _)| scope_precedence_rank(*sk) == best_rank)
        .map(|(_, val)| val);
    let first = winners.next();
    if winners.next().is_some() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::AmbiguousReference),
            message: String::from(ambiguous_message),
        });
    }
    Ok(first)
}

pub(super) fn resolve_draft_id_conn(
    conn: &Connection,
    kind: StudioEntryKind,
    payload_draft_id: Option<&str>,
    aggregate_id: Uuid,
    artifact_id: Option<&str>,
    project_id: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<DraftId, StoreError> {
    if let Some(raw) = payload_draft_id {
        return raw
            .parse::<DraftId>()
            .map_err(|_| StoreError::InvalidArgument {
                reason: None,
                message: String::from("draft_id UUID invalide"),
            });
    }
    if !aggregate_id.is_nil() {
        let d = DraftId::from_uuid(aggregate_id);
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM registry_drafts WHERE draft_id = ?1 AND entry_kind = ?2)",
            params![d.to_string(), kind.as_str()],
            |r| r.get(0),
        )?;
        if exists {
            return Ok(d);
        }
    }
    if let Some(entry_id) = artifact_id {
        let mut stmt = conn.prepare(
            "SELECT draft_id, scope_kind, scope_owner_key
               FROM registry_drafts
              WHERE entry_kind = ?1 AND entry_id = ?2",
        )?;
        let rows = stmt
            .query_map(params![kind.as_str(), entry_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut visible = Vec::new();
        for (draft_id, sk_str, owner) in rows {
            let sk = parse_registry_scope(&sk_str)?;
            if check_registry_read_visibility(conn, sk, &owner, project_id, allowed)? {
                visible.push((sk, draft_id));
            }
        }
        if let Some(id) = pick_highest_precedence_scoped_id(
            visible,
            "référence de brouillon ambiguë au même niveau de portée",
        )? {
            return id.parse::<DraftId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "registry_drafts.draft_id invalide en base",
                ))
            });
        }
    }
    if !aggregate_id.is_nil() {
        return Ok(DraftId::from_uuid(aggregate_id));
    }
    Err(StoreError::NotFound(String::from("brouillon de registre")))
}

pub(super) fn resolve_registry_version_string_conn(
    conn: &Connection,
    kind: StudioEntryKind,
    version_uuid: Option<RegistryVersionId>,
    logical_id: Option<&str>,
    version_num: Option<u64>,
    project_id: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<String, StoreError> {
    if let Some(vid) = version_uuid {
        let rec = resolve_version_by_uuid_conn(conn, kind, vid)?;
        return Ok(rec.registry_version_id);
    }
    let Some(entry_id) = logical_id.filter(|s| !s.trim().is_empty()) else {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("registry_version_id ou identifiant + version requis"),
        });
    };
    let Some(ver) = version_num else {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("numéro de version exact requis"),
        });
    };
    let ver_i64 = i64::try_from(ver).map_err(|_| StoreError::InvalidArgument {
        reason: None,
        message: String::from("numéro de version hors bornes"),
    })?;
    let mut stmt = conn.prepare(
        "SELECT registry_version_id, scope_kind, scope_owner_key
           FROM registry_versions
          WHERE entry_kind = ?1 AND entry_id = ?2 AND version = ?3",
    )?;
    let rows = stmt
        .query_map(params![kind.as_str(), entry_id, ver_i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut visible = Vec::new();
    for (ver_id, sk_str, owner) in rows {
        let sk = parse_registry_scope(&sk_str)?;
        if check_registry_read_visibility(conn, sk, &owner, project_id, allowed)? {
            visible.push((sk, ver_id));
        }
    }
    pick_highest_precedence_scoped_id(
        visible,
        "référence de version ambiguë au même niveau de portée : préciser registry_version_id",
    )?
    .ok_or_else(|| StoreError::NotFound(String::from("version de registre introuvable")))
}

pub(super) fn resolve_version_by_uuid_conn(
    conn: &Connection,
    kind: StudioEntryKind,
    vid: RegistryVersionId,
) -> Result<RegistryVersionRecord, StoreError> {
    resolve_version_by_ref_conn(conn, Some(kind), &vid.as_uuid().to_string())
}

pub(super) fn resolve_version_by_ref_conn(
    conn: &Connection,
    kind_filter: Option<StudioEntryKind>,
    reference: &str,
) -> Result<RegistryVersionRecord, StoreError> {
    let trimmed = reference.trim();
    let kind_str = kind_filter.map(StudioEntryKind::as_str);
    let direct = conn
        .query_row(
            "SELECT registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                    version, schema_version, content_hash, publication_state, author_principal_id,
                    discovery_receipt_id, evaluation_report_id, published_at_ms
               FROM registry_versions
              WHERE registry_version_id = ?1
                AND (?2 IS NULL OR entry_kind = ?2)",
            params![trimmed, kind_str],
            map_registry_version_row_sql,
        )
        .optional()?;
    if let Some(res) = direct {
        return res;
    }
    if let Ok(target_uuid) = Uuid::parse_str(trimmed) {
        let mut stmt = conn.prepare(
            "SELECT registry_version_id
               FROM registry_versions
              WHERE (?1 IS NULL OR entry_kind = ?1)",
        )?;
        let ids = stmt
            .query_map([kind_str], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(vid) = ids
            .into_iter()
            .find(|id| deterministic_version_uuid(id) == target_uuid)
        {
            return conn.query_row(
                "SELECT registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                        version, schema_version, content_hash, publication_state,
                        author_principal_id, discovery_receipt_id, evaluation_report_id,
                        published_at_ms
                   FROM registry_versions
                  WHERE registry_version_id = ?1",
                [vid],
                map_registry_version_row_sql,
            )?;
        }
    }
    Err(StoreError::NotFound(String::from(
        "version de registre introuvable",
    )))
}

pub(super) fn map_registry_version_row_sql(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<RegistryVersionRecord, StoreError>> {
    let version_id: String = row.get(0)?;
    let entry_kind: String = row.get(1)?;
    let scope_kind: String = row.get(2)?;
    let scope_owner_key: String = row.get(3)?;
    let entry_id: String = row.get(4)?;
    let version: i64 = row.get(5)?;
    let schema_version: i64 = row.get(6)?;
    let content_hash: String = row.get(7)?;
    let pub_state: String = row.get(8)?;
    let author: String = row.get(9)?;
    let disc_id: String = row.get(10)?;
    let eval_id: String = row.get(11)?;
    let published_at_ms: i64 = row.get(12)?;
    Ok((|| {
        let ver_u64 = u64::try_from(version).map_err(|_| {
            StoreError::StorageCorrupt(String::from("registry_versions.version invalide"))
        })?;
        let sv_u32 = u32::try_from(schema_version).map_err(|_| {
            StoreError::StorageCorrupt(String::from("registry_versions.schema_version invalide"))
        })?;
        Ok(RegistryVersionRecord {
            registry_version_id: version_id,
            entry_kind: parse_studio_kind(&entry_kind)?,
            scope_kind: parse_registry_scope(&scope_kind)?,
            scope_owner_key,
            entry_id,
            version: ver_u64,
            schema_version: sv_u32,
            content_hash: content_hash.parse().map_err(|_| {
                StoreError::StorageCorrupt(String::from("registry_versions.content_hash invalide"))
            })?,
            publication_state: match pub_state.as_str() {
                "published" => PublicationState::Published,
                "deprecated" => PublicationState::Deprecated,
                "revoked" => PublicationState::Revoked,
                other => {
                    return Err(StoreError::StorageCorrupt(format!(
                        "publication_state inconnu : {other}"
                    )));
                }
            },
            author_principal_id: author,
            discovery_receipt_id: disc_id.parse().map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "registry_versions.discovery_receipt_id invalide",
                ))
            })?,
            evaluation_report_id: Uuid::parse_str(&eval_id)
                .map_err(|e| StoreError::StorageCorrupt(e.to_string()))?,
            published_at_ms: TimestampMs::new(published_at_ms),
        })
    })())
}

fn parse_studio_kind(raw: &str) -> Result<StudioEntryKind, StoreError> {
    match raw {
        "role" => Ok(StudioEntryKind::Role),
        "skill" => Ok(StudioEntryKind::Skill),
        other => Err(StoreError::StorageCorrupt(format!(
            "entry_kind studio inattendu : {other}"
        ))),
    }
}

pub(super) fn parse_registry_scope(raw: &str) -> Result<RegistryScopeKind, StoreError> {
    match raw {
        "global" => Ok(RegistryScopeKind::Global),
        "project" => Ok(RegistryScopeKind::Project),
        "repository" => Ok(RegistryScopeKind::Repository),
        other => Err(StoreError::StorageCorrupt(format!(
            "scope_kind inconnu : {other}"
        ))),
    }
}

pub(super) fn enforce_eval_subject_scope_conn(
    conn: &Connection,
    subject_kind: &str,
    subject_id: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    match subject_kind {
        "role_draft" | "skill_draft" => {
            let kind = if subject_kind.starts_with("role") {
                StudioEntryKind::Role
            } else {
                StudioEntryKind::Skill
            };
            let did: DraftId = subject_id.parse().map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "evaluation_reports.subject_id DraftId invalide",
                ))
            })?;
            let (sk, owner) = read_draft_scope_conn(conn, kind, did)?;
            enforce_registry_read_scope(conn, sk, &owner, explicit_project, allowed)?;
        }
        "skill_evaluation" => {
            match resolve_version_by_ref_conn(conn, Some(StudioEntryKind::Skill), subject_id) {
                Ok(rec) => {
                    enforce_registry_read_scope(
                        conn,
                        rec.scope_kind,
                        &rec.scope_owner_key,
                        explicit_project,
                        allowed,
                    )?;
                }
                Err(StoreError::NotFound(_)) => {
                    let did: DraftId = subject_id.parse().map_err(|_| {
                        StoreError::StorageCorrupt(String::from(
                            "evaluation_reports.subject_id invalide",
                        ))
                    })?;
                    let (sk, owner) = read_draft_scope_conn(conn, StudioEntryKind::Skill, did)?;
                    enforce_registry_read_scope(conn, sk, &owner, explicit_project, allowed)?;
                }
                Err(err) => return Err(err),
            }
        }
        "role_version" | "skill_version" => {
            let kind = if subject_kind.starts_with("role") {
                StudioEntryKind::Role
            } else {
                StudioEntryKind::Skill
            };
            let rec = resolve_version_by_ref_conn(conn, Some(kind), subject_id)?;
            enforce_registry_read_scope(
                conn,
                rec.scope_kind,
                &rec.scope_owner_key,
                explicit_project,
                allowed,
            )?;
        }
        _ => {
            if explicit_project.is_some() || allowed.is_some() {
                return Err(StoreError::NotFound(String::from(
                    "rapport d'évaluation introuvable",
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn compute_workflow_version_diff_conn(
    conn: &Connection,
    left_ref: &str,
    right_ref: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(Vec<VersionDiffEntry>, Vec<String>), StoreError> {
    let read_wf = |id: &str| -> Result<(String, Option<String>), StoreError> {
        conn.query_row(
            "SELECT content_hash, publication_project_id FROM workflow_versions WHERE workflow_version_id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(String::from("version de workflow introuvable")))
    };
    let (l_hash, l_proj) = read_wf(left_ref)?;
    let (r_hash, r_proj) = read_wf(right_ref)?;
    for p_opt in [l_proj, r_proj] {
        let target_pid = p_opt
            .as_deref()
            .map(|s| {
                s.parse::<ProjectId>().map_err(|_| {
                    StoreError::StorageCorrupt(String::from(
                        "workflow_versions.publication_project_id invalide",
                    ))
                })
            })
            .transpose()?;
        enforce_target_project_visibility(
            target_pid,
            explicit_project,
            allowed,
            "version de workflow introuvable",
        )?;
    }
    let mut entries = Vec::new();
    if l_hash != r_hash {
        entries.push(VersionDiffEntry {
            path: String::from("workflow_definition.content_hash"),
            change_kind: String::from("modified"),
            before: Some(l_hash),
            after: Some(r_hash),
        });
    }
    Ok((entries, Vec::new()))
}

pub(super) fn compute_automation_version_diff_conn(
    conn: &Connection,
    left_ref: &str,
    right_ref: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(Vec<VersionDiffEntry>, Vec<String>), StoreError> {
    let read_auto = |id: &str| -> Result<(String, String, String, String), StoreError> {
        conn.query_row(
            "SELECT av.content_hash, av.parameter_schema_hash, rv.scope_kind, rv.scope_owner_key
               FROM automation_versions av
               JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
              WHERE av.automation_version_id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(String::from("version d'automatisation introuvable")))
    };
    let (l_hash, l_schema, l_sk, l_owner) = read_auto(left_ref)?;
    let (r_hash, r_schema, r_sk, r_owner) = read_auto(right_ref)?;
    enforce_registry_read_scope(
        conn,
        parse_registry_scope(&l_sk)?,
        &l_owner,
        explicit_project,
        allowed,
    )?;
    enforce_registry_read_scope(
        conn,
        parse_registry_scope(&r_sk)?,
        &r_owner,
        explicit_project,
        allowed,
    )?;

    let mut entries = Vec::new();
    if l_hash != r_hash {
        entries.push(VersionDiffEntry {
            path: String::from("automation.content_hash"),
            change_kind: String::from("modified"),
            before: Some(l_hash),
            after: Some(r_hash),
        });
    }
    if l_schema != r_schema {
        entries.push(VersionDiffEntry {
            path: String::from("automation.parameter_schema_hash"),
            change_kind: String::from("modified"),
            before: Some(l_schema),
            after: Some(r_schema),
        });
    }
    Ok((entries, Vec::new()))
}

pub(super) fn list_registry_version_usages_sql(
    conn: &Connection,
    rec: &RegistryVersionRecord,
) -> Result<Vec<VersionUsageItem>, StoreError> {
    let mut items = Vec::new();
    let ver_uuid_str = deterministic_version_uuid(&rec.registry_version_id).to_string();

    let mut ma_stmt = conn.prepare(
        "SELECT ma.assignment_id, ma.state, m.project_id
           FROM mission_assignments ma
           JOIN missions m ON m.mission_id = ma.mission_id
          WHERE ma.role_version_id IN (?1, ?2)
          ORDER BY ma.assignment_id ASC",
    )?;
    for row in ma_stmt.query_map(params![rec.registry_version_id, ver_uuid_str], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (id, state, pid_str) = row?;
        let pid = pid_str.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
        })?;
        items.push(VersionUsageItem {
            consumer_kind: String::from("mission"),
            consumer_id: id,
            consumer_state: state,
            project_id: Some(pid),
        });
    }

    let mut eb_stmt = conn.prepare(
        "SELECT i.invocation_id, i.state, m.project_id
           FROM effective_bundles eb
           JOIN invocations i ON i.effective_bundle_hash = eb.bundle_hash
           LEFT JOIN workflow_runs r ON r.run_id = i.run_id
           LEFT JOIN missions m ON m.mission_id = r.mission_id
          WHERE eb.role_version_id IN (?1, ?2)
          ORDER BY i.invocation_id ASC",
    )?;
    for row in eb_stmt.query_map(params![rec.registry_version_id, ver_uuid_str], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })? {
        let (id, state, pid_opt) = row?;
        let pid = pid_opt
            .as_deref()
            .map(|s| {
                s.parse::<ProjectId>().map_err(|_| {
                    StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
                })
            })
            .transpose()?;
        items.push(VersionUsageItem {
            consumer_kind: String::from("run"),
            consumer_id: id,
            consumer_state: state,
            project_id: pid,
        });
    }

    let mut b_stmt = conn.prepare(
        "SELECT rb.run_id, rb.slot_id, rb.state, m.project_id
           FROM registry_bindings rb
           JOIN workflow_runs wr ON wr.run_id = rb.run_id
           JOIN missions m ON m.mission_id = wr.mission_id
          WHERE rb.bound_versions_hash IN (?1, ?2, ?3)
          ORDER BY rb.run_id ASC, rb.slot_id ASC",
    )?;
    for row in b_stmt.query_map(
        params![
            rec.content_hash.as_prefixed_str(),
            rec.registry_version_id,
            ver_uuid_str
        ],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        },
    )? {
        let (run_id, slot_id, state, pid_str) = row?;
        let pid = pid_str.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
        })?;
        items.push(VersionUsageItem {
            consumer_kind: String::from("run"),
            consumer_id: format!("{run_id}:{slot_id}"),
            consumer_state: state,
            project_id: Some(pid),
        });
    }

    Ok(items)
}

pub(super) fn list_workflow_version_usages_sql(
    conn: &Connection,
    version_id: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<VersionUsageItem>, StoreError> {
    let wf_proj: Option<Option<String>> = conn
        .query_row(
            "SELECT publication_project_id FROM workflow_versions WHERE workflow_version_id = ?1",
            [version_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(p_opt) = wf_proj else {
        return Err(StoreError::NotFound(String::from(
            "version de workflow introuvable",
        )));
    };
    let target_pid = p_opt
        .as_deref()
        .map(|s| {
            s.parse::<ProjectId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "workflow_versions.publication_project_id invalide",
                ))
            })
        })
        .transpose()?;
    enforce_target_project_visibility(
        target_pid,
        explicit_project,
        allowed,
        "version de workflow introuvable",
    )?;
    let mut stmt = conn.prepare(
        "SELECT wr.run_id, wr.state, m.project_id
           FROM workflow_runs wr
           JOIN missions m ON m.mission_id = wr.mission_id
          WHERE wr.workflow_version_id = ?1
          ORDER BY wr.run_id ASC",
    )?;
    let mut out = Vec::new();
    for row in stmt.query_map([version_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (run_id, state, pid_str) = row?;
        let pid = pid_str.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
        })?;
        out.push(VersionUsageItem {
            consumer_kind: String::from("run"),
            consumer_id: run_id,
            consumer_state: state,
            project_id: Some(pid),
        });
    }
    Ok(out)
}

pub(super) fn list_automation_version_usages_sql(
    conn: &Connection,
    version_id: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<VersionUsageItem>, StoreError> {
    let scope_row: Option<(String, String)> = conn
        .query_row(
            "SELECT rv.scope_kind, rv.scope_owner_key
               FROM automation_versions av
               JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
              WHERE av.automation_version_id = ?1",
            [version_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((sk, owner)) = scope_row else {
        return Err(StoreError::NotFound(String::from(
            "version d'automatisation introuvable",
        )));
    };
    enforce_registry_read_scope(
        conn,
        parse_registry_scope(&sk)?,
        &owner,
        explicit_project,
        allowed,
    )?;

    let mut stmt = conn.prepare(
        "SELECT ar.run_id, wr.state, m.project_id
           FROM automation_runs ar
           JOIN workflow_runs wr ON wr.run_id = ar.run_id
           JOIN missions m ON m.mission_id = wr.mission_id
          WHERE ar.automation_version_id = ?1
          ORDER BY ar.run_id ASC",
    )?;
    let mut out = Vec::new();
    for row in stmt.query_map([version_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (run_id, state, pid_str) = row?;
        let pid = pid_str.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
        })?;
        out.push(VersionUsageItem {
            consumer_kind: String::from("automation"),
            consumer_id: run_id,
            consumer_state: state,
            project_id: Some(pid),
        });
    }
    Ok(out)
}
