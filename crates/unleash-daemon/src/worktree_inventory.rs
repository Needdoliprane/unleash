// SPDX-License-Identifier: Apache-2.0
//! Inventaire des worktrees d'un dépôt rattaché : requête `ListWorktrees` et disponibilité
//! d'adoption d'une cible d'intégration (`REQ-GIT-001`, `AC-F010-001`, Q-10, ADR-09).
//!
//! L'inventaire expose les faits observés. La disponibilité d'une cible est évaluée à part, quand
//! la cible effective du workflow est connue : Unleash ne met jamais à jour une branche checkout
//! dans un worktree, y compris pendant un rebase ou un bisect, et une cible ainsi occupée est
//! annoncée `blocked_target_checkout` avant toute mission.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;
use unleash_domain::{ActorId, AuthorityGeneration, ProjectId, RequestId, StreamId};
use unleash_protocol::{
    ErrorCode, EventCursor, InventoryCoverageStatus, IpcError, ListWorktreesPayload,
    ListWorktreesResult, MAX_FRAME_BYTES, QueryEnvelope, QueryResponse, ReasonCode, RetryClass,
    WorktreeItem, is_worktree_branch_ref,
};
use unleash_store::StoreError;
use uuid::Uuid;

use crate::auth::AuthenticatedSession;
use crate::git_inspector::{self, InventoryError};
use crate::ipc::DaemonRuntimeState;

const COLLECTION_TTL: Duration = Duration::from_secs(120);
const MAX_RETAINED_COLLECTIONS: usize = 16;
const MAX_RETAINED_BYTES: usize = 16 * 1024 * 1024;
const CURSOR_PREFIX: &str = "worktrees_";

#[derive(Clone, Copy, Debug)]
struct InventoryCursor {
    collection: Uuid,
    offset: usize,
}

impl InventoryCursor {
    fn parse(value: &str) -> Result<Self, IpcError> {
        let invalid = || invalid_argument("Curseur d'inventaire invalide");
        let (collection, offset) = value
            .strip_prefix(CURSOR_PREFIX)
            .and_then(|parts| parts.split_once('_'))
            .ok_or_else(invalid)?;
        let collection = Uuid::parse_str(collection).map_err(|_| invalid())?;
        let offset = offset.parse().map_err(|_| invalid())?;
        if collection.is_nil() || offset == 0 {
            return Err(invalid());
        }
        Ok(Self { collection, offset })
    }

    fn encode(self) -> String {
        format!(
            "{CURSOR_PREFIX}{}_{}",
            self.collection.simple(),
            self.offset
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InventoryScope {
    project: ProjectId,
    repo_id: String,
    page_size: u16,
    actor: ActorId,
    authority: AuthorityGeneration,
    stream: StreamId,
}

#[derive(Debug)]
struct RetainedInventory {
    scope: InventoryScope,
    root: String,
    inventory: ListWorktreesResult,
    watermark: EventCursor,
    expires: Duration,
    bytes: usize,
}

impl RetainedInventory {
    fn new(
        scope: InventoryScope,
        root: String,
        inventory: ListWorktreesResult,
        watermark: EventCursor,
        now: Duration,
    ) -> Result<Self, IpcError> {
        if inventory
            .items
            .iter()
            .zip(inventory.items.iter().skip(1))
            .any(|(earlier, later)| earlier.path >= later.path)
        {
            return Err(internal_failure(
                "Ordre de la collecte d'inventaire incohérent",
            ));
        }
        // Le budget facture le résultat entier et son association en octets de JSON compact.
        let bytes = serde_json::to_vec(&(
            &inventory,
            &root,
            watermark,
            &scope.actor,
            scope.authority,
            scope.page_size,
        ))
        .map_err(|_| internal_failure("Mesure de la collecte impossible"))?
        .len();
        Ok(Self {
            scope,
            root,
            inventory,
            watermark,
            expires: now.saturating_add(COLLECTION_TTL),
            bytes,
        })
    }
}

/// Collectes paginées en mémoire, limitées à la durée de vie du daemon.
#[derive(Debug, Default)]
pub(crate) struct RetainedWorktreeInventories(Mutex<HashMap<Uuid, Arc<RetainedInventory>>>);

impl RetainedWorktreeInventories {
    fn insert(
        &self,
        id: Uuid,
        collection: RetainedInventory,
        now: Duration,
    ) -> Result<(), IpcError> {
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|_, entry| now < entry.expires);
        if id.is_nil() || entries.contains_key(&id) {
            return Err(internal_failure("Identifiant de collecte indisponible"));
        }
        let retained_bytes: usize = entries.values().map(|entry| entry.bytes).sum();
        if entries.len() >= MAX_RETAINED_COLLECTIONS
            || collection.bytes > MAX_RETAINED_BYTES.saturating_sub(retained_bytes)
        {
            return Err(IpcError::from_reason(
                ReasonCode::LocalResourceExhausted,
                "Budget de conservation des inventaires atteint",
            ));
        }
        entries.insert(id, Arc::new(collection));
        Ok(())
    }

    fn resume(
        &self,
        cursor: InventoryCursor,
        scope: &InventoryScope,
        root: Option<&str>,
        now: Duration,
    ) -> Result<(ListWorktreesResult, EventCursor), IpcError> {
        let entry = {
            let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            entries.retain(|_, entry| now < entry.expires);
            entries
                .get(&cursor.collection)
                .cloned()
                .ok_or_else(cursor_expired)?
        };
        if entry.scope.authority != scope.authority || entry.scope.stream != scope.stream {
            return Err(cursor_expired());
        }
        if entry.scope != *scope {
            return Err(invalid_argument(
                "Curseur hors de la portée de l'inventaire",
            ));
        }
        if root != Some(entry.root.as_str()) {
            return Err(cursor_expired());
        }
        if cursor.offset >= entry.inventory.items.len()
            || !cursor.offset.is_multiple_of(usize::from(scope.page_size))
        {
            return Err(invalid_argument(
                "Position de curseur d'inventaire invalide",
            ));
        }
        let result = inventory_page(&entry.inventory, cursor, scope.page_size)?;
        Ok((result, entry.watermark))
    }
}

fn cursor_expired() -> IpcError {
    IpcError::from_reason(
        ReasonCode::CursorExpired,
        "Collecte indisponible ; recommencer la lecture sans curseur",
    )
}

fn inventory_page(
    inventory: &ListWorktreesResult,
    cursor: InventoryCursor,
    page_size: u16,
) -> Result<ListWorktreesResult, IpcError> {
    let end = cursor
        .offset
        .saturating_add(usize::from(page_size))
        .min(inventory.items.len());
    let items = inventory
        .items
        .get(cursor.offset..end)
        .ok_or_else(|| internal_failure("Page d'inventaire incohérente"))?;
    let next_cursor = (end < inventory.items.len()).then(|| {
        InventoryCursor {
            offset: end,
            ..cursor
        }
        .encode()
    });
    Ok(ListWorktreesResult {
        project_id: inventory.project_id,
        repo_id: inventory.repo_id.clone(),
        object_format: inventory.object_format,
        git_profile_digest: inventory.git_profile_digest,
        observed_at: inventory.observed_at,
        items: items.to_vec(),
        coverage: inventory.coverage,
        next_cursor,
    })
}

/// Disponibilité d'une cible d'intégration à l'adoption d'un dépôt (Q-10, ADR-09).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum IntegrationReadiness {
    /// La cible est checkout, ou réservée par un rebase ou un bisect, dans le worktree cité.
    BlockedTargetCheckout {
        /// Chemin observé du worktree qui occupe la cible.
        worktree: String,
    },
    /// La collecte ou une association est incomplète : la cible n'est pas supposée libre.
    Unknown,
    /// Aucun worktree observé ne checkout ni ne réserve la cible.
    NotCheckedOut,
}

/// Évalue la disponibilité d'une cible, donnée par son nom complet de branche, à partir d'un
/// inventaire. Une cible observée checkout est annoncée bloquée même si la collecte est
/// incomplète ; une collecte incomplète ne laisse jamais conclure que la cible est libre.
#[must_use]
pub fn integration_readiness(
    inventory: &ListWorktreesResult,
    target_ref: &str,
) -> IntegrationReadiness {
    if !is_worktree_branch_ref(target_ref) {
        return IntegrationReadiness::Unknown;
    }
    let occupied = |item: &WorktreeItem| {
        item.branch_ref.as_deref() == Some(target_ref)
            || item
                .operation_branches
                .iter()
                .any(|association| association.branch_ref == target_ref)
    };
    if let Some(item) = inventory.items.iter().find(|item| occupied(item)) {
        return IntegrationReadiness::BlockedTargetCheckout {
            worktree: item.path.clone(),
        };
    }
    if inventory.coverage.status == InventoryCoverageStatus::Complete {
        IntegrationReadiness::NotCheckedOut
    } else {
        IntegrationReadiness::Unknown
    }
}

fn invalid_argument(message: &str) -> IpcError {
    IpcError::new(ErrorCode::InvalidArgument, None, message, RetryClass::Never)
}

fn internal_failure(message: &str) -> IpcError {
    IpcError::new(ErrorCode::InternalFailure, None, message, RetryClass::Never)
}

fn hidden() -> IpcError {
    // Aucune information ne révèle si c'est le projet ou le dépôt qui manque.
    IpcError::new(
        ErrorCode::NotFoundOrHidden,
        None,
        "Dépôt introuvable ou masqué dans le projet",
        RetryClass::Never,
    )
}

/// Projette un échec de collecte vers l'erreur commune du contrat F010. Le message porte la
/// cause observée : nom de l'étape et code de sortie, jamais un chemin ni une sortie Git.
pub(crate) fn to_ipc_error(error: &InventoryError) -> IpcError {
    match error {
        InventoryError::GitUnavailable { .. } | InventoryError::VersionUnsupported => {
            IpcError::from_reason(
                ReasonCode::GitVersionUnsupported,
                format!("Git système indisponible ou incompatible (ADR-09). {error}"),
            )
        }
        InventoryError::UnreadableRepository => {
            invalid_argument("La racine enregistrée du dépôt n'est pas lisible comme dépôt Git")
        }
        InventoryError::DeadlineReached | InventoryError::StreamLimitReached => {
            IpcError::from_reason(
                ReasonCode::LocalResourceExhausted,
                "Inventaire au-delà des bornes locales de temps ou de volume",
            )
        }
        InventoryError::CommandFailed { .. }
        | InventoryError::OutputUnreadable
        | InventoryError::InspectionInterrupted
        | InventoryError::UnexpectedOutput => {
            internal_failure(&format!("Inspection Git impossible : {error}"))
        }
    }
}

/// Serve `ListWorktrees` : résout le dépôt dans ceux que le projet a enregistrés, collecte
/// l'inventaire hors de toute transaction, puis contrôle le résultat contre le contrat fermé
/// avant de le restituer. Un curseur reprend la collecte d'origine avec la même autorité
/// et la même association. La capacité et la portée projet ont déjà été vérifiées par l'IPC.
///
/// # Errors
/// Retourne [`IpcError`] pour une requête invalide, un projet ou un dépôt introuvable ou masqué,
/// une collecte impossible, ou un résultat incohérent avec le contrat.
pub(crate) async fn query(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let project = query
        .project_id
        .ok_or_else(|| invalid_argument("ListWorktrees requiert project_id"))?;
    let payload: ListWorktreesPayload = serde_json::from_value(Value::Object(query.payload))
        .map_err(|_| invalid_argument("Payload ListWorktrees invalide"))?;
    payload
        .validate()
        .map_err(|_| invalid_argument("Paramètres ListWorktrees invalides"))?;
    let cursor = payload
        .opaque_cursor
        .as_deref()
        .map(InventoryCursor::parse)
        .transpose()?;

    let repo_id = payload.repo_id.clone();
    let store = Arc::clone(&state.store);
    let snapshot =
        tokio::task::spawn_blocking(move || store.project_worktree_registry(project, &repo_id))
            .await
            .map_err(|_| internal_failure("Lecture du projet interrompue"))?
            .map_err(|error| {
                if matches!(error, StoreError::NotFound(_)) {
                    hidden()
                } else {
                    crate::error::store_error_to_ipc_error(&error, None)
                }
            })?;
    if snapshot.cursor.stream_id != state.stream_id {
        return Err(cursor_expired());
    }
    let scope = InventoryScope {
        project,
        page_size: payload.effective_page_size(),
        repo_id: payload.repo_id,
        actor: session.actor_id.clone(),
        authority: state.authority_generation,
        stream: snapshot.cursor.stream_id,
    };
    let (project_record, managed_paths) = snapshot.value;
    let root = project_record
        .repositories
        .into_iter()
        .find(|repository| repository.repo_id == scope.repo_id)
        .map(|repository| repository.root_path);
    let config = state.store.config();
    if let Some(cursor) = cursor {
        let (result, watermark) = state.worktree_inventories.resume(
            cursor,
            &scope,
            root.as_deref(),
            config.monotonic_clock.monotonic_now(),
        )?;
        return reply(query.request_id, &scope, result, watermark);
    }

    let root = root.ok_or_else(hidden)?;
    let managed: HashSet<String> = managed_paths.into_iter().collect();
    let inventory = git_inspector::collect(&PathBuf::from(&root), Some(&managed))
        .await
        .map_err(|error| to_ipc_error(&error))?;
    let observed_at_ms = config.clock.now_ms();
    let result = ListWorktreesResult {
        project_id: project,
        repo_id: scope.repo_id.clone(),
        object_format: inventory.object_format,
        git_profile_digest: inventory.git_profile_digest,
        observed_at: DateTime::<Utc>::from_timestamp_millis(observed_at_ms.as_i64())
            .unwrap_or(DateTime::UNIX_EPOCH),
        items: inventory.items,
        coverage: inventory.coverage,
        next_cursor: None,
    };
    if result.items.len() <= usize::from(scope.page_size) {
        return reply(query.request_id, &scope, result, snapshot.cursor);
    }

    let id = config.id_generator.new_uuid();
    let first = inventory_page(
        &result,
        InventoryCursor {
            collection: id,
            offset: 0,
        },
        scope.page_size,
    )?;
    let response = reply(query.request_id, &scope, first, snapshot.cursor)?;
    let now = config.monotonic_clock.monotonic_now();
    let retained = RetainedInventory::new(scope, root, result, snapshot.cursor, now)?;
    state.worktree_inventories.insert(id, retained, now)?;
    Ok(response)
}

fn reply(
    request_id: RequestId,
    scope: &InventoryScope,
    result: ListWorktreesResult,
    watermark: EventCursor,
) -> Result<QueryResponse, IpcError> {
    result
        .check_contract(scope.project, &scope.repo_id, scope.page_size)
        .map_err(|_| internal_failure("Inventaire des worktrees incohérent avec le contrat"))?;
    let result = serde_json::to_value(result)
        .map_err(|_| internal_failure("Sérialisation de l'inventaire impossible"))?;
    let response = QueryResponse {
        request_id,
        watermark: Some(watermark),
        result,
    };
    if serde_json::to_vec(&response)
        .map_err(|_| internal_failure("Sérialisation de la trame d'inventaire impossible"))?
        .len()
        > MAX_FRAME_BYTES
    {
        return Err(IpcError::from_reason(
            ReasonCode::LocalResourceExhausted,
            "Page d'inventaire trop volumineuse pour l'IPC",
        ));
    }
    Ok(response)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use unleash_domain::{Sequence, Sha256Digest};
    use unleash_protocol::{
        GitObjectFormat, GitObjectId, InventoryCoverage, OperationBranch,
        OperationBranchProvenance, ReservedBranchOperation, WorktreeDirty, WorktreeOwnership,
    };
    use unleash_testkit::ManualClock;

    use super::*;

    fn item(path: &str, branch: Option<&str>) -> WorktreeItem {
        WorktreeItem {
            path: path.to_owned(),
            head_oid: Some(GitObjectId::parse(GitObjectFormat::Sha1, &"2".repeat(40)).unwrap()),
            branch_ref: branch.map(ToOwned::to_owned),
            dirty: WorktreeDirty::Dirty,
            operations: Vec::new(),
            operations_complete: true,
            operation_branches: Vec::new(),
            operation_branches_complete: true,
            ownership: WorktreeOwnership::External,
        }
    }

    fn inventory(items: Vec<WorktreeItem>, complete: bool) -> ListWorktreesResult {
        ListWorktreesResult {
            project_id: ProjectId::from_u128(0x10),
            repo_id: String::from("repo-01"),
            object_format: GitObjectFormat::Sha1,
            git_profile_digest: Sha256Digest::parse_hex(&"3".repeat(64)).unwrap(),
            observed_at: DateTime::parse_from_rfc3339("2026-11-24T12:00:00Z")
                .unwrap()
                .to_utc(),
            items,
            coverage: InventoryCoverage {
                status: if complete {
                    InventoryCoverageStatus::Complete
                } else {
                    InventoryCoverageStatus::Incomplete
                },
            },
            next_cursor: None,
        }
    }

    fn fixture_scope() -> InventoryScope {
        InventoryScope {
            project: ProjectId::from_u128(0x10),
            repo_id: "repo-01".to_owned(),
            page_size: 1,
            actor: ActorId::new("fixture-reader").unwrap(),
            authority: AuthorityGeneration::from_u128(0x20),
            stream: StreamId::from_u128(0x30),
        }
    }

    fn retained(when: Duration, scope: &InventoryScope) -> RetainedInventory {
        RetainedInventory::new(
            scope.clone(),
            "/fixture/repo".to_owned(),
            inventory(
                vec![item("/fixture/a", None), item("/fixture/b", None)],
                false,
            ),
            EventCursor::new(scope.stream, Sequence::new(42)),
            when,
        )
        .unwrap()
    }

    #[test]
    fn f010_pagination_expires_at_the_monotonic_deadline() {
        let clock = ManualClock::default();
        let scope = fixture_scope();
        let cache = RetainedWorktreeInventories::default();
        let id = Uuid::from_u128(1);
        let now = clock.monotonic_now();
        cache.insert(id, retained(now, &scope), now).unwrap();
        let cursor = InventoryCursor {
            collection: id,
            offset: 1,
        };

        clock.advance_monotonic(Duration::from_millis(119_999));
        let (last, watermark) = cache
            .resume(cursor, &scope, Some("/fixture/repo"), clock.monotonic_now())
            .unwrap();
        assert_eq!(last.items, [item("/fixture/b", None)]);
        assert_eq!(last.coverage.status, InventoryCoverageStatus::Incomplete);
        assert_eq!(last.next_cursor, None);
        assert_eq!(watermark, EventCursor::new(scope.stream, Sequence::new(42)));

        clock.advance_monotonic(Duration::from_millis(1));
        let expired = cache
            .resume(cursor, &scope, Some("/fixture/repo"), clock.monotonic_now())
            .unwrap_err();
        assert_eq!(expired.code, ErrorCode::ResyncRequired);
        assert_eq!(expired.reason_code, Some(ReasonCode::CursorExpired));
        assert_eq!(expired.retry_class, RetryClass::AfterRefresh);
    }

    #[test]
    fn f010_pagination_rejects_another_scope_or_association() {
        let scope = fixture_scope();
        let cache = RetainedWorktreeInventories::default();
        let id = Uuid::from_u128(1);
        let now = Duration::ZERO;
        cache.insert(id, retained(now, &scope), now).unwrap();
        let cursor = InventoryCursor {
            collection: id,
            offset: 1,
        };

        let other_scopes = [
            InventoryScope {
                project: ProjectId::from_u128(0x11),
                ..scope.clone()
            },
            InventoryScope {
                repo_id: "repo-02".to_owned(),
                ..scope.clone()
            },
            InventoryScope {
                page_size: 2,
                ..scope.clone()
            },
            InventoryScope {
                actor: ActorId::new("other-fixture-reader").unwrap(),
                ..scope.clone()
            },
        ];
        for other in &other_scopes {
            let refused = cache
                .resume(cursor, other, Some("/fixture/repo"), now)
                .unwrap_err();
            assert_eq!(refused.code, ErrorCode::InvalidArgument);
        }
        let other_authority = InventoryScope {
            authority: AuthorityGeneration::from_u128(0x21),
            ..scope.clone()
        };
        let other_stream = InventoryScope {
            stream: StreamId::from_u128(0x31),
            ..scope.clone()
        };
        for (current, root) in [
            (&scope, Some("/fixture/replaced")),
            (&scope, None),
            (&other_authority, Some("/fixture/repo")),
            (&other_stream, Some("/fixture/repo")),
        ] {
            let refused = cache.resume(cursor, current, root, now).unwrap_err();
            assert_eq!(refused.code, ErrorCode::ResyncRequired);
            assert_eq!(refused.reason_code, Some(ReasonCode::CursorExpired));
        }
        let foreign =
            InventoryCursor::parse("runs_00000000000000000000000000000001_1").unwrap_err();
        assert_eq!(foreign.code, ErrorCode::InvalidArgument);
        assert!(
            cache
                .resume(cursor, &scope, Some("/fixture/repo"), now)
                .is_ok()
        );
    }

    #[test]
    fn f010_pagination_saturation_preserves_live_collections() {
        let scope = fixture_scope();
        let cache = RetainedWorktreeInventories::default();
        let now = Duration::ZERO;
        for n in 1..=16 {
            cache
                .insert(Uuid::from_u128(n), retained(now, &scope), now)
                .unwrap();
        }
        let busy = cache
            .insert(Uuid::from_u128(17), retained(now, &scope), now)
            .unwrap_err();
        assert_eq!(busy.code, ErrorCode::ResourceBusy);
        assert_eq!(busy.reason_code, Some(ReasonCode::LocalResourceExhausted));
        let cursor = InventoryCursor {
            collection: Uuid::from_u128(1),
            offset: 1,
        };
        assert!(
            cache
                .resume(cursor, &scope, Some("/fixture/repo"), now)
                .is_ok()
        );
        let expired_at = Duration::from_secs(120);
        cache
            .insert(
                Uuid::from_u128(17),
                retained(expired_at, &scope),
                expired_at,
            )
            .unwrap();
    }

    // T-F010-001 / AC-F010-001 / REQ-GIT-001 : une cible checkout dans un worktree humain,
    // même dirty, est annoncée bloquée (Q-10).
    #[test]
    fn a_checked_out_target_is_blocked_even_when_dirty() {
        let human = inventory(
            vec![
                item("/w/human", Some("refs/heads/integration")),
                item("/w/other", None),
            ],
            true,
        );
        assert_eq!(
            integration_readiness(&human, "refs/heads/integration"),
            IntegrationReadiness::BlockedTargetCheckout {
                worktree: String::from("/w/human")
            }
        );
        assert_eq!(
            integration_readiness(&human, "refs/heads/main"),
            IntegrationReadiness::NotCheckedOut
        );
    }

    // T-F010-001 / AC-F010-001 / REQ-GIT-001 : une cible réservée par un rebase ou un bisect
    // compte comme checkout (Q-10).
    #[test]
    fn a_target_reserved_by_a_rebase_or_a_bisect_is_blocked() {
        let mut rebasing = item("/w/rebasing", None);
        rebasing.operations = vec![unleash_protocol::GitOperation::Rebase];
        rebasing.operation_branches = vec![OperationBranch {
            operation: ReservedBranchOperation::Rebase,
            branch_ref: String::from("refs/heads/integration"),
            provenance: OperationBranchProvenance::RebaseMetadata,
        }];
        let collection = inventory(vec![rebasing], true);
        assert_eq!(
            integration_readiness(&collection, "refs/heads/integration"),
            IntegrationReadiness::BlockedTargetCheckout {
                worktree: String::from("/w/rebasing")
            }
        );
        assert_eq!(
            integration_readiness(&collection, "refs/heads/main"),
            IntegrationReadiness::NotCheckedOut
        );
    }

    // T-F010-001 / AC-F010-001 / REQ-GIT-001 : une collecte incomplète laisse la disponibilité
    // inconnue, jamais libre.
    #[test]
    fn an_incomplete_collection_never_leaves_a_target_free() {
        let incomplete = inventory(vec![item("/w/human", Some("refs/heads/other"))], false);
        assert_eq!(
            integration_readiness(&incomplete, "refs/heads/integration"),
            IntegrationReadiness::Unknown
        );
        // La cible observée checkout reste un fait positif.
        let seen = inventory(
            vec![item("/w/human", Some("refs/heads/integration"))],
            false,
        );
        assert_eq!(
            integration_readiness(&seen, "refs/heads/integration"),
            IntegrationReadiness::BlockedTargetCheckout {
                worktree: String::from("/w/human")
            }
        );
    }

    // T-F010-001 / AC-F010-001 / REQ-GIT-001 : une cible qui n'est pas un nom complet de branche
    // ne conclut rien.
    #[test]
    fn a_target_that_is_not_a_full_branch_ref_stays_unknown() {
        let collection = inventory(vec![item("/w/human", Some("refs/heads/integration"))], true);
        for target in ["", "integration", "refs/remotes/origin/integration"] {
            assert_eq!(
                integration_readiness(&collection, target),
                IntegrationReadiness::Unknown,
                "cible acceptée : {target:?}"
            );
        }
    }

    // T-F010-001 / AC-F010-001 / REQ-GIT-001 : les échecs de collecte suivent la projection
    // d'erreurs de F010.
    #[test]
    fn collection_failures_follow_the_f010_error_projection() {
        let unsupported = to_ipc_error(&InventoryError::VersionUnsupported);
        assert_eq!(unsupported.code, ErrorCode::CapabilityDenied);
        assert_eq!(
            unsupported.reason_code,
            Some(ReasonCode::GitVersionUnsupported)
        );
        assert_eq!(
            to_ipc_error(&InventoryError::GitUnavailable {
                kind: "fichier requis au lancement introuvable",
            })
            .reason_code,
            Some(ReasonCode::GitVersionUnsupported)
        );

        let exhausted = to_ipc_error(&InventoryError::DeadlineReached);
        assert_eq!(exhausted.code, ErrorCode::ResourceBusy);
        assert_eq!(
            exhausted.reason_code,
            Some(ReasonCode::LocalResourceExhausted)
        );
        assert_eq!(exhausted.retry_class, RetryClass::AfterHumanDecision);
        assert_eq!(
            to_ipc_error(&InventoryError::StreamLimitReached).reason_code,
            Some(ReasonCode::LocalResourceExhausted)
        );

        let unreadable = to_ipc_error(&InventoryError::UnreadableRepository);
        assert_eq!(unreadable.code, ErrorCode::InvalidArgument);
        assert_eq!(unreadable.retry_class, RetryClass::Never);
        for failed in [
            InventoryError::CommandFailed {
                step: "tracked-changes",
                code: Some(128),
            },
            InventoryError::OutputUnreadable,
            InventoryError::InspectionInterrupted,
            InventoryError::UnexpectedOutput,
        ] {
            assert_eq!(to_ipc_error(&failed).code, ErrorCode::InternalFailure);
        }
    }
}
