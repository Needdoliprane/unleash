// SPDX-License-Identifier: Apache-2.0
//! Admission de la racine de données de développement (ADR-23).
//!
//! La décision sur une racine se prend sans aucun effet : rien n'est créé, vidé ni marqué avant
//! qu'elle soit prise. La recréation d'une base est une action de développement explicite,
//! extérieure au démarrage du daemon : elle n'a lieu que par `--reset`, et seulement sur une
//! racine marquée par l'outil ou qui est déjà une base Unleash. Un répertoire étranger n'est
//! jamais vidé ; la base utilisateur par défaut de la plateforme n'est jamais une cible.

use std::path::{Path, PathBuf};

use serde_json::json;
use unleash_platform::{PlatformPaths, write_private_file_atomic};

use super::{DevSeedError, dataset};

/// Marqueur d'appartenance à l'amorçage, relatif à la racine.
pub(super) const MARKER: &str = "dev-seed/seed.json";

/// Fichier de la base `SQLite` du daemon, relatif à la racine.
const DATABASE: &str = "unleash-authority.db";

/// Décision prise sur une racine examinée, avant tout effet.
#[derive(Debug, Clone, Copy)]
pub(super) enum Decision {
    /// Racine absente ou vide : elle sera créée puis marquée.
    Fresh,
    /// Racine marquée par l'outil : ses commandes seront rejouées.
    Seeded,
    /// Racine marquée ou base Unleash, recréée par `--reset` : elle sera vidée puis marquée.
    Recreated,
}

/// Examine la racine désignée et décide de son sort, sans aucun effet.
///
/// Une racine absente ou vide est admise ; avec `reset`, une racine marquée ou déjà base Unleash
/// est recréée ; sans `reset`, seule une racine marquée est admise.
///
/// # Errors
/// Chemin non absolu, base utilisateur par défaut, racine non vide, répertoire étranger, ou
/// erreur de la plateforme locale ou d'entrée-sortie.
pub(super) fn examine(data_root: &Path, reset: bool) -> Result<Decision, DevSeedError> {
    let refused = |reason: &str| DevSeedError::RootRefused {
        path: data_root.display().to_string(),
        reason: reason.to_owned(),
    };
    if !data_root.is_absolute() {
        return Err(refused(
            "désigner la racine de développement par un chemin absolu",
        ));
    }
    if is_default_data_dir(data_root)? {
        return Err(refused(
            "la base utilisateur par défaut de la plateforme n'est jamais une cible de \
             développement ; désigner une autre racine",
        ));
    }
    let entries = match std::fs::read_dir(data_root) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => {
            return Err(refused("le chemin désigné n'est pas un répertoire"));
        }
        Err(error) => return Err(DevSeedError::Io(error)),
    };
    let first = match entries {
        None => None,
        Some(mut entries) => Some(entries.next()),
    };
    match first {
        None => Ok(Decision::Fresh),
        Some(Err(error)) => Err(DevSeedError::Io(error)),
        Some(Ok(_)) => decide_occupied(data_root, reset, refused),
    }
}

fn decide_occupied(
    data_root: &Path,
    reset: bool,
    refused: impl Fn(&str) -> DevSeedError,
) -> Result<Decision, DevSeedError> {
    let marked = data_root.join(MARKER).is_file();
    if marked {
        return Ok(if reset {
            Decision::Recreated
        } else {
            Decision::Seeded
        });
    }
    if reset && data_root.join(DATABASE).is_file() {
        return Ok(Decision::Recreated);
    }
    Err(refused(if reset {
        "répertoire étranger, sans marqueur d'amorçage ni base Unleash ; rien n'est supprimé"
    } else {
        "racine non vide sans marqueur d'amorçage : elle ressemble à une base existante ; \
         arrêter son daemon et ajouter --reset pour la recréer"
    }))
}

/// Applique la décision : crée ou recrée la racine désignée et la rend canonique.
///
/// # Errors
/// Erreur d'entrée-sortie.
pub(super) fn settle(data_root: &Path, decision: Decision) -> Result<PathBuf, DevSeedError> {
    match decision {
        Decision::Seeded => canonical(data_root),
        Decision::Fresh => {
            std::fs::create_dir_all(data_root)?;
            canonical(data_root)
        }
        Decision::Recreated => {
            std::fs::remove_dir_all(data_root)?;
            std::fs::create_dir_all(data_root)?;
            canonical(data_root)
        }
    }
}

/// Inscrit le marqueur de l'outil dans la racine admise.
///
/// # Errors
/// Erreur de la plateforme locale ou d'entrée-sortie.
pub(super) fn write_marker(root: &Path) -> Result<(), DevSeedError> {
    let marker = root.join(MARKER);
    if let Some(parent) = marker.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let document = json!({
        "dataset": dataset::ID,
        "tool": "unleash dev seed",
    });
    write_private_file_atomic(&marker, format!("{document}\n").as_bytes())?;
    Ok(())
}

fn canonical(data_root: &Path) -> Result<PathBuf, DevSeedError> {
    std::fs::canonicalize(data_root).map_err(DevSeedError::Io)
}

fn is_default_data_dir(data_root: &Path) -> Result<bool, DevSeedError> {
    let default = PlatformPaths::resolve()?.data_dir;
    let same = match (data_root.canonicalize(), default.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => data_root == default,
    };
    Ok(same)
}
