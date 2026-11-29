// SPDX-License-Identifier: Apache-2.0
//! Inspection and allocation of one detached fast-forward preparation worktree.

use std::path::Path;
use std::time::Duration;

use serde_json::json;
use tokio::{fs, time::Instant};
use unleash_protocol::{
    ErrorCode, GitObjectFormat, GitObjectId, InventoryCoverageStatus, IpcError, ReasonCode,
    RetryClass, canonical_sha256, git_integration::PrepareIntegrationPayload,
};
use unleash_store::FastForwardGitEvidence;

use super::{Inspector, arguments, collect, read_up_to};
use crate::worktree_inventory::to_ipc_error;

const STEP_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_CONFIG: [&str; 6] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "maintenance.auto=false",
    "-c",
    "gc.auto=0",
];

pub(crate) async fn inspect(
    repository: &Path,
    payload: &PrepareIntegrationPayload,
) -> Result<FastForwardGitEvidence, IpcError> {
    let git = Inspector::bounded_by(Instant::now() + STEP_TIMEOUT);
    check_repository(&git, repository).await?;
    let inventory = collect(repository, None)
        .await
        .map_err(|error| to_ipc_error(&error))?;
    let target = payload.target_ref.as_str();
    if inventory.items.iter().any(|item| {
        item.branch_ref.as_deref() == Some(target)
            || item
                .operation_branches
                .iter()
                .any(|operation| operation.branch_ref == target)
    }) {
        return Err(IpcError::from_reason(
            ReasonCode::TargetCheckedOut,
            "La branche cible est checkout ou réservée par une opération Git",
        ));
    }
    if inventory.coverage.status != InventoryCoverageStatus::Complete {
        return Err(IpcError::new(
            ErrorCode::ResourceBusy,
            None,
            "L'inventaire ne permet pas de confirmer que la branche cible est libre",
            RetryClass::AfterRefresh,
        ));
    }

    let git = Inspector::bounded_by(Instant::now() + STEP_TIMEOUT);
    let format = inventory.object_format;
    let old = &payload.expected_target_oid;
    let source = &payload.source_oid;
    require_commit(&git, repository, format, old).await?;
    require_commit(&git, repository, format, source).await?;
    require_target(&git, repository, payload).await?;
    let (_, exit) = git
        .run(
            "merge-base",
            &arguments(&["merge-base", "--is-ancestor", &old.hex, &source.hex]),
            Some(repository),
            &[0, 1],
            |stdout| read_up_to(stdout, 0),
        )
        .await
        .map_err(|error| to_ipc_error(&error))?;
    if exit != Some(0) {
        return Err(IpcError::from_reason(
            ReasonCode::PolicyRefused,
            "La source n'est pas un fast-forward de la cible",
        ));
    }
    let parents = read_parents(&git, repository, source).await?;
    let profile_digest = canonical_sha256(&json!({
        "profile": "unleash.git.prepare_ff.v1",
        "read_profile_digest": inventory.git_profile_digest,
        "config": WRITE_CONFIG,
        "options": ["--detach", "--no-checkout", "--lock"],
    }))
    .map_err(|_| invalid("Empreinte du profil Git indisponible"))?;
    Ok(FastForwardGitEvidence {
        profile_digest,
        parents,
    })
}

async fn check_repository(git: &Inspector, repository: &Path) -> Result<(), IpcError> {
    let directory = repository.join(".git");
    check_write_paths(repository).await?;
    for (option, expected) in [
        ("--show-toplevel", repository),
        ("--absolute-git-dir", directory.as_path()),
        ("--git-common-dir", directory.as_path()),
    ] {
        let output = git
            .output(
                "initial-worktree-root",
                &arguments(&["rev-parse", "--path-format=absolute", option]),
                Some(repository),
            )
            .await
            .map_err(|error| to_ipc_error(&error))?;
        if output_line(&output).map(Path::new) != Some(expected) {
            return Err(invalid("Coordonnées Git du dépôt rattaché contradictoires"));
        }
    }
    let grafts = fs::symlink_metadata(directory.join("info").join("grafts")).await;
    let shallow = git
        .output(
            "shallow-repository",
            &arguments(&["rev-parse", "--is-shallow-repository"]),
            Some(repository),
        )
        .await
        .map_err(|error| to_ipc_error(&error))?;
    if shallow != b"false\n"
        || !matches!(grafts, Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return Err(invalid(
            "L'ascendance exige le graphe Git complet et non réécrit",
        ));
    }
    Ok(())
}

async fn check_write_paths(repository: &Path) -> Result<(), IpcError> {
    let directory = repository.join(".git");
    if !fs::canonicalize(repository)
        .await
        .is_ok_and(|actual| actual == repository)
        || !fs::symlink_metadata(&directory)
            .await
            .is_ok_and(|metadata| metadata.is_dir())
    {
        return Err(invalid(
            "La préparation exige un dépôt rattaché à un répertoire Git propre",
        ));
    }
    match fs::symlink_metadata(directory.join("worktrees")).await {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(invalid(
            "Registre des worktrees Git indisponible ou redirigé",
        )),
    }
}

async fn require_commit(
    git: &Inspector,
    repository: &Path,
    format: GitObjectFormat,
    oid: &GitObjectId,
) -> Result<(), IpcError> {
    if oid.format != format || oid.is_null() || GitObjectId::parse(format, &oid.hex).is_err() {
        return Err(invalid("OID complet non nul au format du dépôt requis"));
    }
    let output = git
        .output(
            "commit-type",
            &arguments(&["cat-file", "-t", &oid.hex]),
            Some(repository),
        )
        .await
        .map_err(|error| to_ipc_error(&error))?;
    if output != b"commit\n" {
        return Err(invalid(
            "Les OID de préparation doivent désigner des commits",
        ));
    }
    Ok(())
}

async fn require_target(
    git: &Inspector,
    repository: &Path,
    payload: &PrepareIntegrationPayload,
) -> Result<(), IpcError> {
    let target = payload.target_ref.as_str();
    let expected = &payload.expected_target_oid;
    let (_, exit) = git
        .run(
            "target-symbolic",
            &arguments(&["symbolic-ref", "--quiet", "--no-recurse", target]),
            Some(repository),
            &[0, 1],
            |stdout| read_up_to(stdout, 4096),
        )
        .await
        .map_err(|error| to_ipc_error(&error))?;
    if exit == Some(0) {
        return Err(IpcError::from_reason(
            ReasonCode::SymbolicTargetUnsupported,
            "La branche cible doit être une référence directe",
        ));
    }
    let (output, exit) = git
        .run(
            "target-oid",
            &arguments(&["show-ref", "--verify", "--hash", target]),
            Some(repository),
            &[0, 128],
            |stdout| read_up_to(stdout, 128),
        )
        .await
        .map_err(|error| to_ipc_error(&error))?;
    if exit == Some(0) && output_line(&output.value) == Some(expected.hex.as_str()) {
        return Ok(());
    }
    Err(IpcError::from_reason(
        ReasonCode::TargetMoved,
        "La branche cible ne désigne plus l'OID attendu",
    ))
}

async fn read_parents(
    git: &Inspector,
    repository: &Path,
    source: &GitObjectId,
) -> Result<Vec<GitObjectId>, IpcError> {
    let output = git
        .output(
            "commit-parents",
            &arguments(&["rev-list", "--parents", "--max-count=1", &source.hex]),
            Some(repository),
        )
        .await
        .map_err(|error| to_ipc_error(&error))?;
    let mut ids = output_line(&output)
        .ok_or_else(|| invalid("Ascendance du commit source illisible"))?
        .split_ascii_whitespace();
    if ids.next() != Some(source.hex.as_str()) {
        return Err(invalid("Les parents ne sont pas ceux du commit source"));
    }
    ids.map(|hex| {
        GitObjectId::parse(source.format, hex)
            .ok()
            .filter(|oid| !oid.is_null())
            .ok_or_else(|| invalid("OID parent du commit source illisible"))
    })
    .collect()
}

fn output_line(bytes: &[u8]) -> Option<&str> {
    let line = std::str::from_utf8(bytes).ok()?.strip_suffix('\n')?;
    (!line.contains('\n')).then_some(line)
}

fn invalid(message: &str) -> IpcError {
    IpcError::new(ErrorCode::InvalidArgument, None, message, RetryClass::Never)
}

/// Separates a proven precondition refusal from an incomplete physical observation.
pub(crate) enum AllocationError {
    Refused(IpcError),
    Unknown,
}

/// Called only by the broker executor after validating the exact committed dispatch.
pub(crate) async fn allocate(
    repository: &Path,
    worktree: &Path,
    payload: &PrepareIntegrationPayload,
) -> Result<(), AllocationError> {
    let git = Inspector::bounded_by(Instant::now() + STEP_TIMEOUT);
    check_write_paths(repository)
        .await
        .map_err(AllocationError::Refused)?;
    let worktree_path = worktree
        .to_str()
        .ok_or_else(|| AllocationError::Refused(invalid("Chemin du worktree non UTF-8")))?;
    ensure_managed_parent(worktree)
        .await
        .map_err(|_| AllocationError::Unknown)?;

    let mut args = arguments(&WRITE_CONFIG);
    args.extend(arguments(&[
        "worktree",
        "add",
        "--detach",
        "--no-checkout",
        "--lock",
        "--reason",
        "Unleash integration candidate",
        "--",
        worktree_path,
        &payload.source_oid.hex,
    ]));
    git.output("prepare-worktree", &args, Some(repository))
        .await
        .map_err(|_| AllocationError::Unknown)?;
    let listing = git
        .worktree_listing(repository)
        .await
        .map_err(|_| AllocationError::Unknown)?;
    if listing.omitted
        || !listing.worktrees.iter().any(|item| {
            item.path == worktree_path
                && item.branch.is_none()
                && item.head == payload.source_oid.hex
        })
    {
        return Err(AllocationError::Unknown);
    }
    require_target(&git, repository, payload)
        .await
        .map_err(|_| AllocationError::Unknown)
}

async fn ensure_managed_parent(worktree: &Path) -> Result<(), IpcError> {
    let parent = worktree
        .parent()
        .ok_or_else(|| invalid("Racine des worktrees gérés absente"))?;
    match fs::create_dir(parent).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(invalid("Racine des worktrees gérés indisponible")),
    }
    if !fs::symlink_metadata(parent)
        .await
        .is_ok_and(|metadata| metadata.is_dir())
        || !fs::canonicalize(parent)
            .await
            .is_ok_and(|actual| actual == parent)
        || !matches!(
            fs::symlink_metadata(worktree).await,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        )
    {
        return Err(invalid("Chemin réservé du worktree occupé ou redirigé"));
    }
    Ok(())
}
