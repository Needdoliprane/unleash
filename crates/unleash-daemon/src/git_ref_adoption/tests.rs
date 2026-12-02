// SPDX-License-Identifier: Apache-2.0
//! T-F010-006 — préconditions d’adoption sur un dépôt Git local de fixture.

use std::{env, error::Error, fs, path::Path, time::Duration};

use tempfile::TempDir;
use tokio::process::Command;
use unleash_protocol::{
    ErrorCode, ReasonCode,
    worktrees::{GitObjectFormat, GitObjectId},
};
use unleash_testkit::local_test_dir;

use crate::git_ref_adoption::apply_adoption_ref_cas;

const TARGET: &str = "refs/heads/integration";
const TRACKED: &str = "tracked.txt";
const CHECKOUT_PATHS: [&str; 4] = [
    TRACKED,
    ".git/index",
    ".git/HEAD",
    ".git/refs/heads/integration",
];

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

pub(crate) struct GitFixture {
    repo: TempDir,
    template: TempDir,
}

impl GitFixture {
    pub(crate) async fn initialize(initial_branch: &str) -> TestResult<Self> {
        let fixture = Self {
            repo: local_test_dir("f010-adopt-repo")?,
            template: local_test_dir("f010-adopt-tmpl")?,
        };
        let branch = format!("--initial-branch={initial_branch}");
        fixture
            .git(&["init", "--object-format=sha1", &branch])
            .await?;
        fs::write(fixture.repo.path().join(TRACKED), b"base\n")?;
        fixture.git(&["add", "--", TRACKED]).await?;
        fixture.git(&["commit", "-m", "base"]).await?;
        Ok(fixture)
    }

    pub(crate) fn path(&self) -> &Path {
        self.repo.path()
    }

    pub(crate) async fn checkout_bytes(&self) -> std::io::Result<[Vec<u8>; 3]> {
        Ok([
            tokio::fs::read(self.path().join(".git/HEAD")).await?,
            tokio::fs::read(self.path().join(".git/index")).await?,
            tokio::fs::read(self.path().join(TRACKED)).await?,
        ])
    }

    pub(crate) async fn git(&self, args: &[&str]) -> TestResult<String> {
        let mut command = Command::new("git");
        command
            .current_dir(self.repo.path())
            .env_clear()
            .env("PATH", env::var_os("PATH").ok_or("PATH requis pour Git")?)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TEMPLATE_DIR", self.template.path())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .kill_on_drop(true)
            .args([
                "--no-replace-objects",
                "-c",
                "protocol.allow=never",
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args);
        let output = tokio::time::timeout(Duration::from_secs(15), command.output()).await??;
        assert!(
            output.status.success(),
            "Git de fixture {args:?} : {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    pub(crate) async fn oid(&self, reference: &str) -> TestResult<GitObjectId> {
        let hex = self.git(&["rev-parse", "--verify", reference]).await?;
        Ok(GitObjectId::parse(GitObjectFormat::Sha1, &hex)?)
    }

    pub(crate) async fn commit_after(
        &self,
        parent: &GitObjectId,
        message: &str,
    ) -> TestResult<GitObjectId> {
        let tree = self.git(&["rev-parse", "--verify", "HEAD^{tree}"]).await?;
        let hex = self
            .git(&["commit-tree", &tree, "-p", &parent.hex, "-m", message])
            .await?;
        Ok(GitObjectId::parse(GitObjectFormat::Sha1, &hex)?)
    }
}

#[tokio::test]
async fn t_f010_006_refuses_checked_out_target_without_touching_checkout() -> TestResult {
    let fixture = GitFixture::initialize("integration").await?;
    let repo = fixture.repo.path().canonicalize()?;
    let old = fixture.oid(TARGET).await?;
    let candidate = fixture.commit_after(&old, "adoption proposal").await?;

    let tracked = repo.join(TRACKED);
    fs::write(&tracked, b"staged\n")?;
    fixture.git(&["add", "--", TRACKED]).await?;
    fs::write(&tracked, b"unstaged\r\n")?;

    assert_eq!(fixture.git(&["symbolic-ref", "HEAD"]).await?, TARGET);
    assert_eq!(fixture.git(&["show", ":tracked.txt"]).await?, "staged");
    assert_eq!(fs::read(&tracked)?.as_slice(), b"unstaged\r\n");
    let before = CHECKOUT_PATHS
        .iter()
        .map(|path| fs::read(repo.join(path)))
        .collect::<std::io::Result<Vec<_>>>()?;

    let result = apply_adoption_ref_cas(&repo, TARGET, &old, &candidate).await;

    for (path, previous) in CHECKOUT_PATHS.into_iter().zip(before) {
        assert_eq!(fs::read(repo.join(path))?, previous, "{path}");
    }
    let error = result.err().ok_or("La cible checkout doit être refusée")?;
    assert_eq!(error.code, ErrorCode::ResourceBusy);
    assert_eq!(error.reason_code, Some(ReasonCode::TargetCheckedOut));
    Ok(())
}

#[tokio::test]
async fn t_f010_006_preserves_moved_target_when_given_old_oid() -> TestResult {
    let fixture = GitFixture::initialize("workspace").await?;
    let repo = fixture.repo.path().canonicalize()?;
    let old = fixture.oid("HEAD").await?;
    let recent = fixture.commit_after(&old, "external advancement").await?;
    let candidate = fixture.commit_after(&recent, "adoption proposal").await?;

    fixture.git(&["branch", "integration", &old.hex]).await?;
    assert_eq!(fixture.oid(TARGET).await?, old);
    fixture
        .git(&["update-ref", "--no-deref", TARGET, &recent.hex, &old.hex])
        .await?;
    assert_eq!(fixture.oid(TARGET).await?, recent);

    let result = apply_adoption_ref_cas(&repo, TARGET, &old, &candidate).await;

    assert_eq!(fixture.oid(TARGET).await?, recent);
    let error = result.err().ok_or("L’OID ancien doit être refusé")?;
    assert_eq!(error.code, ErrorCode::RevisionConflict);
    assert_eq!(error.reason_code, Some(ReasonCode::TargetMoved));

    let refreshed = apply_adoption_ref_cas(&repo, TARGET, &recent, &candidate).await;
    assert!(refreshed.is_ok(), "CAS avec l’OID courant : {refreshed:?}");
    assert_eq!(fixture.oid(TARGET).await?, candidate);
    Ok(())
}

#[tokio::test]
async fn t_git02_post_cas_divergence_or_checkout_yields_outcome_unknown() -> TestResult {
    use crate::git_inspector;
    use crate::git_ref_adoption::apply_adoption_ref_cas_with_reobserver;

    let fixture = GitFixture::initialize("workspace").await?;
    let repo = fixture.repo.path().canonicalize()?;
    let old = fixture.oid("HEAD").await?;
    let candidate = fixture.commit_after(&old, "candidate").await?;
    let divergent = fixture
        .commit_after(&candidate, "external post-cas move")
        .await?;
    fixture.git(&["branch", "integration", &old.hex]).await?;

    // Simule une mutation concurrente entre le succès CAS et la réobservation post-CAS.
    let err = apply_adoption_ref_cas_with_reobserver(
        &repo,
        TARGET,
        &old,
        &candidate,
        |r, _tref, _format| async move {
            let inv = git_inspector::collect(&r, None).await.map_err(|_| {
                unleash_protocol::IpcError::from_reason(ReasonCode::GitOutcomeUnknown, "inv")
            })?;
            Ok((divergent, inv))
        },
    )
    .await
    .expect_err("la divergence post-CAS doit refuser avec GitOutcomeUnknown");
    assert_eq!(err.code, ErrorCode::OutcomeUnknown);
    assert_eq!(err.reason_code, Some(ReasonCode::GitOutcomeUnknown));
    Ok(())
}
