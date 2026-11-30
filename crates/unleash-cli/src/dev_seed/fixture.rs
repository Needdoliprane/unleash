// SPDX-License-Identifier: Apache-2.0
//! Dépôt Git de fixture locale du jeu de développement.
//!
//! Le dépôt est recréé à l'identique à chaque amorçage : contenu, auteur et dates fixes donnent
//! le même engagement. `git` est appelé programme et arguments séparés, dans un environnement
//! explicite : aucune configuration, aucune clef et aucun hook de l'utilisateur n'intervient.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::DevSeedError;

/// Espace de travail du projet alpha, relatif à la racine.
pub(super) const WORKSPACE: &str = "dev-seed/alpha";

/// Nom du dépôt de fixture, relatif à l'espace de travail.
const REPOSITORY: &str = "repo";

const HELLO: &str = "Bonjour, fixture du jeu de développement Unleash.\n";
const GREET: &str = "pub fn greet(name: &str) -> String {\n    format!(\"Bonjour {name}\")\n}\n";
/// Branche principale du dépôt de fixture.
pub(super) const BRANCH: &str = "main";
const AUTHOR: &str = "Unleash dev seed";
const EMAIL: &str = "dev-seed@unleash.invalid";
const DATE: &str = "2026-11-29T00:00:00+00:00";

/// Dépôt de fixture assuré et engagement de sa branche principale.
#[derive(Debug)]
pub(super) struct Fixture {
    /// Espace de travail du projet alpha : racine principale du projet.
    pub workspace: PathBuf,
    /// Dépôt Git de fixture du projet alpha.
    pub repository: PathBuf,
    /// Engagement courant de la branche principale.
    pub commit: String,
}

/// Espace de travail du projet alpha sous une racine.
pub(super) fn workspace(root: &Path) -> PathBuf {
    root.join(WORKSPACE)
}

/// Dépôt de fixture du projet alpha sous une racine.
pub(super) fn repository(root: &Path) -> PathBuf {
    workspace(root).join(REPOSITORY)
}

/// Assure le dépôt de fixture sous `root` : créé s'il manque, laissé tel quel sinon.
///
/// # Errors
/// `git` introuvable ou en échec, ou erreur d'entrée-sortie.
pub(super) fn ensure(root: &Path) -> Result<Fixture, DevSeedError> {
    let workspace = workspace(root);
    let repository = repository(root);
    if !repository.join(".git").exists() {
        let sources = workspace.join("src");
        std::fs::create_dir_all(&sources)?;
        std::fs::create_dir_all(&repository)?;
        std::fs::write(sources.join("greet.rs"), GREET)?;
        std::fs::write(repository.join("hello.txt"), HELLO)?;
        git(
            &repository,
            &["init", "--quiet", "--initial-branch", BRANCH],
        )?;
        git(&repository, &["add", "--", "hello.txt"])?;
        git(
            &repository,
            &[
                "commit",
                "--quiet",
                "--message",
                "Fixture du jeu de développement",
            ],
        )?;
    }
    let commit = git(&repository, &["rev-parse", "HEAD"])?.trim().to_owned();
    Ok(Fixture {
        workspace,
        repository,
        commit,
    })
}

fn git(repository: &Path, arguments: &[&str]) -> Result<String, DevSeedError> {
    let path = std::env::var_os("PATH")
        .ok_or_else(|| DevSeedError::Fixture(String::from("PATH absent : git est introuvable")))?;
    let output = Command::new("git")
        .env_clear()
        .env("PATH", path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", AUTHOR)
        .env("GIT_AUTHOR_EMAIL", EMAIL)
        .env("GIT_COMMITTER_NAME", AUTHOR)
        .env("GIT_COMMITTER_EMAIL", EMAIL)
        .env("GIT_AUTHOR_DATE", DATE)
        .env("GIT_COMMITTER_DATE", DATE)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .args(arguments)
        .current_dir(repository)
        .output()
        .map_err(|error| DevSeedError::Fixture(format!("git {} : {error}", arguments.join(" "))))?;
    if !output.status.success() {
        return Err(failure(arguments, &output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn failure(arguments: &[&str], output: &Output) -> DevSeedError {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    DevSeedError::Fixture(format!(
        "git {} a échoué ({}) : {stderr}",
        arguments.join(" "),
        output.status
    ))
}
