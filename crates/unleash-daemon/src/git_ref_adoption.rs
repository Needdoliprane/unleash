// SPDX-License-Identifier: Apache-2.0
//! Compare-and-swap d’une branche Git existante (REQ-GIT-006).
//!
//! Le futur exécuteur doit tenir la lease de cible, journaliser l’intention avant dispatch
//! et réobserver la ref et les checkouts après l’effet. Ce module est compilé pour la fixture.

use std::{
    env,
    future::Future,
    path::Path,
    process::{Output, Stdio},
    time::Duration,
};

use tokio::{process::Command, time::timeout};
use unleash_protocol::{
    ErrorCode, IpcError, ReasonCode, RetryClass,
    worktrees::{GitObjectFormat, GitObjectId, InventoryCoverageStatus, is_worktree_branch_ref},
};

use crate::git_inspector::{self, InventoryError, WorktreeInventory};

const GIT_TIMEOUT: Duration = Duration::from_secs(15);

fn has_target_checkout_or_operation(inventory: &WorktreeInventory, target_ref: &str) -> bool {
    inventory.items.iter().any(|item| {
        item.branch_ref.as_deref() == Some(target_ref)
            || item
                .operation_branches
                .iter()
                .any(|operation| operation.branch_ref == target_ref)
    })
}

pub(crate) async fn apply_adoption_ref_cas(
    repo: &Path,
    target_ref: &str,
    old_oid: &GitObjectId,
    new_oid: &GitObjectId,
) -> Result<(), IpcError> {
    apply_adoption_ref_cas_with_reobserver(
        repo,
        target_ref,
        old_oid,
        new_oid,
        |r, tref, format| async move {
            let oid = direct_ref_oid(&r, &tref, format).await?;
            let inv = git_inspector::collect(&r, None).await.map_err(|err| {
                IpcError::from_reason(
                    ReasonCode::GitOutcomeUnknown,
                    format!("Réobservation inventaire post-CAS impossible : {err}"),
                )
            })?;
            Ok((oid, inv))
        },
    )
    .await
}

pub(crate) async fn apply_adoption_ref_cas_with_reobserver<F, Fut>(
    repo: &Path,
    target_ref: &str,
    old_oid: &GitObjectId,
    new_oid: &GitObjectId,
    reobserve: F,
) -> Result<(), IpcError>
where
    F: FnOnce(std::path::PathBuf, String, GitObjectFormat) -> Fut,
    Fut: Future<Output = Result<(GitObjectId, WorktreeInventory), IpcError>>,
{
    if !is_worktree_branch_ref(target_ref) {
        return Err(invalid_argument(
            "La cible doit être une branche Git complète",
        ));
    }

    let inventory = git_inspector::collect(repo, None)
        .await
        .map_err(|error| match error {
            InventoryError::GitUnavailable { .. } | InventoryError::VersionUnsupported => {
                IpcError::from_reason(ReasonCode::GitVersionUnsupported, error.to_string())
            }
            _ => internal_failure(error.to_string()),
        })?;
    if has_target_checkout_or_operation(&inventory, target_ref) {
        return Err(IpcError::from_reason(
            ReasonCode::TargetCheckedOut,
            "La branche cible est checkout ou réservée par une opération Git",
        ));
    }
    if inventory.coverage.status != InventoryCoverageStatus::Complete {
        return Err(IpcError::new(
            ErrorCode::ResourceBusy,
            None,
            "L'inventaire incomplet ne permet pas de déclarer la branche libre",
            RetryClass::AfterRefresh,
        ));
    }

    let format = inventory.object_format;
    for oid in [old_oid, new_oid] {
        if oid.format != format || oid.is_null() || GitObjectId::parse(format, &oid.hex).is_err() {
            return Err(invalid_argument(
                "OID complet non nul au format du dépôt requis",
            ));
        }
        let object = git(repo, &["cat-file", "-t", &oid.hex]).await?;
        if !object.status.success() || object.stdout.as_slice() != b"commit\n" {
            return Err(invalid_argument(
                "Un OID d'adoption ne désigne pas un commit",
            ));
        }
    }
    let before = direct_ref_oid(repo, target_ref, format).await?;
    let outcome = git(
        repo,
        &[
            "update-ref",
            "--no-deref",
            target_ref,
            &new_oid.hex,
            &old_oid.hex,
        ],
    )
    .await
    .map_err(|_| unknown_outcome())?;
    if outcome.status.success() {
        let (observed_oid, post_inventory) =
            reobserve(repo.to_path_buf(), target_ref.to_owned(), format)
                .await
                .map_err(|_| unknown_outcome())?;
        if post_inventory.coverage.status != InventoryCoverageStatus::Complete
            || has_target_checkout_or_operation(&post_inventory, target_ref)
            || &observed_oid != new_oid
        {
            return Err(unknown_outcome());
        }
        return Ok(());
    }

    if outcome.status.code().is_some()
        && &before != old_oid
        && direct_ref_oid(repo, target_ref, format)
            .await
            .is_ok_and(|after| after == before)
    {
        return Err(IpcError::from_reason(
            ReasonCode::TargetMoved,
            "L'OID courant de la branche diffère de l'ancien OID attendu",
        ));
    }
    Err(unknown_outcome())
}

async fn direct_ref_oid(
    repo: &Path,
    target_ref: &str,
    format: GitObjectFormat,
) -> Result<GitObjectId, IpcError> {
    let symbolic = git(
        repo,
        &["symbolic-ref", "--quiet", "--no-recurse", target_ref],
    )
    .await?;
    match symbolic.status.code() {
        Some(0) => {
            return Err(IpcError::from_reason(
                ReasonCode::SymbolicTargetUnsupported,
                "La branche cible doit être une référence directe",
            ));
        }
        Some(1) => {}
        _ => return Err(internal_failure("Type de la branche cible illisible")),
    }

    let reference = git(repo, &["show-ref", "--verify", "--hash", target_ref]).await?;
    if !reference.status.success() {
        return Err(invalid_argument(
            "La branche cible doit exister et être lisible",
        ));
    }
    std::str::from_utf8(&reference.stdout)
        .ok()
        .and_then(|line| line.strip_suffix('\n'))
        .and_then(|hex| GitObjectId::parse(format, hex).ok())
        .filter(|oid| !oid.is_null())
        .ok_or_else(|| internal_failure("OID de la branche cible illisible"))
}

async fn git(repo: &Path, arguments: &[&str]) -> Result<Output, IpcError> {
    let path = env::var_os("PATH").ok_or_else(|| internal_failure("PATH de Git absent"))?;
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .env_clear()
        .env("PATH", path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .args([
            "--no-replace-objects",
            "-c",
            "protocol.allow=never",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(arguments);
    let Ok(Ok(output)) = timeout(GIT_TIMEOUT, command.output()).await else {
        return Err(internal_failure("Git n'a pas rendu de résultat"));
    };
    Ok(output)
}

fn invalid_argument(message: &str) -> IpcError {
    IpcError::new(ErrorCode::InvalidArgument, None, message, RetryClass::Never)
}

fn internal_failure(message: impl Into<String>) -> IpcError {
    IpcError::new(ErrorCode::InternalFailure, None, message, RetryClass::Never)
}

fn unknown_outcome() -> IpcError {
    IpcError::from_reason(
        ReasonCode::GitOutcomeUnknown,
        "Issue du CAS Git à réconcilier",
    )
}

#[cfg(test)]
pub(crate) mod tests;
