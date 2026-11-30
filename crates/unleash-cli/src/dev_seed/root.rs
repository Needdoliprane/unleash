// SPDX-License-Identifier: Apache-2.0
//! Admission de la racine de données de développement (ADR-23).
//!
//! La décision sur une racine se prend sans aucun effet : rien n'est créé, vidé ni marqué avant
//! qu'elle soit prise. La recréation d'une base est une action de développement explicite,
//! extérieure au démarrage du daemon : elle n'a lieu que par `--reset`, et seulement sur une
//! racine marquée par l'outil ou qui est déjà une base Unleash. Un chemin relatif ou non
//! canonique, un répertoire étranger, le dossier de conception, la racine d'un dépôt et les
//! emplacements de la plateforme ne sont jamais des cibles.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};
use unleash_domain::Sha256Digest;
use unleash_platform::{PlatformPaths, assert_not_under_claude, write_private_file_atomic};

use super::{DevSeedError, dataset};

/// Marqueur d'appartenance à l'amorçage, relatif à la racine.
pub(super) const MARKER: &str = "dev-seed/seed.json";

/// Fichier de la base `SQLite` du daemon, relatif à la racine.
const DATABASE: &str = "unleash-authority.db";

/// Outil propriétaire inscrit dans le marqueur.
const TOOL: &str = "unleash dev seed";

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
/// Chemin relatif ou non canonique, dossier de conception, racine d'un dépôt, emplacement de la
/// plateforme, base d'un autre jeu ou d'un autre plan, racine non vide, répertoire étranger, ou
/// erreur d'entrée-sortie.
pub(super) fn examine(
    data_root: &Path,
    reset: bool,
    platform: &PlatformPaths,
    plan: &Sha256Digest,
) -> Result<Decision, DevSeedError> {
    if !data_root.is_absolute() {
        return Err(refusal(
            data_root,
            "désigner la racine de développement par un chemin absolu",
        ));
    }
    if !is_clean(data_root) {
        return Err(refusal(
            data_root,
            "chemin non canonique (composantes `.` ou `..`) : désigner la racine par son \
             chemin absolu et net",
        ));
    }
    if assert_not_under_claude(data_root).is_err() {
        return Err(refusal(
            data_root,
            "racine sous `.claude`, le dossier de conception ; jamais une cible",
        ));
    }
    if let Some(sentinel) = [".claude", ".git"]
        .into_iter()
        .find(|sentinel| data_root.join(sentinel).symlink_metadata().is_ok())
    {
        return Err(refusal(
            data_root,
            format!(
                "racine d'un dépôt ou de son dossier de conception (contient `{sentinel}`) ; \
                 jamais une cible"
            ),
        ));
    }
    refuse_platform_locations(data_root, platform)?;
    let entries = match std::fs::read_dir(data_root) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => {
            return Err(refusal(
                data_root,
                "le chemin désigné n'est pas un répertoire",
            ));
        }
        Err(error) => return Err(DevSeedError::Io(error)),
    };
    let first = entries.and_then(|mut list| list.next());
    match first {
        None => Ok(Decision::Fresh),
        Some(Err(error)) => Err(DevSeedError::Io(error)),
        Some(Ok(_)) => decide_occupied(data_root, reset, read_marker(data_root)?.as_ref(), plan),
    }
}

// Seule une base posée par le plan courant se rejoue : une base d'un autre jeu ou d'un autre
// plan n'est jamais rejouée en silence, elle est recréée sur `--reset` ou refusée.
fn decide_occupied(
    data_root: &Path,
    reset: bool,
    marker: Option<&Marker>,
    plan: &Sha256Digest,
) -> Result<Decision, DevSeedError> {
    let current = marker.is_some_and(|marker| {
        marker.dataset == dataset::ID
            && marker.plan == plan.as_prefixed_str()
            && marker.tool == TOOL
    });
    match marker {
        Some(_) if reset || current => Ok(if reset {
            Decision::Recreated
        } else {
            Decision::Seeded
        }),
        Some(marker) => Err(refusal(
            data_root,
            format!(
                "la base a été posée par le jeu {} (plan {}) et non par le jeu courant {} \
                 (plan {}) : rien n'est rejoué en silence ; ajouter --reset pour la recréer",
                marker.dataset,
                marker.plan,
                dataset::ID,
                plan.as_prefixed_str()
            ),
        )),
        None if reset && data_root.join(DATABASE).is_file() => Ok(Decision::Recreated),
        None => Err(refusal(
            data_root,
            if reset {
                "répertoire étranger, sans marqueur d'amorçage ni base Unleash ; rien n'est \
                 supprimé"
            } else {
                "racine non vide sans marqueur d'amorçage : elle ressemble à une base \
                 existante ; arrêter son daemon et ajouter --reset pour la recréer"
            },
        )),
    }
}

/// Marqueur lu : le jeu, l'empreinte du plan et l'outil qui ont posé la base, rien d'autre.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Marker {
    dataset: String,
    plan: String,
    tool: String,
}

impl Marker {
    fn unknown() -> Self {
        Self {
            dataset: String::from("inconnu"),
            plan: String::from("inconnu"),
            tool: String::from("inconnu"),
        }
    }
}

fn parse_marker(text: &str) -> Option<Marker> {
    let Value::Object(object) = serde_json::from_str::<Value>(text).ok()? else {
        return None;
    };
    if object.len() != 3 {
        return None;
    }
    Some(Marker {
        dataset: object.get("dataset")?.as_str()?.to_owned(),
        plan: object.get("plan")?.as_str()?.to_owned(),
        tool: object.get("tool")?.as_str()?.to_owned(),
    })
}

/// Le marqueur de la racine. Un marqueur absent rend `None` ; un marqueur illisible est celui
/// d'un autre outil : la racine ne se réclame pas de celui-ci, mais il n'est pas non plus
/// ignoré — il vaut celui d'un autre jeu.
fn read_marker(data_root: &Path) -> Result<Option<Marker>, DevSeedError> {
    let path = data_root.join(MARKER);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(DevSeedError::Io(error)),
    };
    Ok(Some(parse_marker(&text).unwrap_or_else(Marker::unknown)))
}

// La base utilisateur par défaut, ses ancêtres et ses descendants, et les répertoires de
// configuration, de journaux et de caches ne sont jamais des cibles : le daemon éphémère les
// partagerait avec celui de l'utilisateur.
fn refuse_platform_locations(
    data_root: &Path,
    platform: &PlatformPaths,
) -> Result<(), DevSeedError> {
    let root = settled(data_root)?;
    let locations = [
        ("données", &platform.data_dir),
        ("configuration", &platform.config_dir),
        ("journaux", &platform.logs_dir),
        ("caches", &platform.cache_dir),
    ];
    for (name, location) in locations {
        let location = settled(location)?;
        if root.starts_with(&location) || location.starts_with(&root) {
            return Err(refusal(
                data_root,
                format!(
                    "la base utilisateur par défaut ou un emplacement de la plateforme ({name} : \
                     {}) est égal à la racine, son ancêtre ou son descendant ; jamais une cible : \
                     désigner une racine de développement distincte",
                    location.display()
                ),
            ));
        }
    }
    Ok(())
}

/// Chemin canonique, même absent : l'ancêtre existant le plus profond est canonisé et le reste
/// lui est ajouté tel quel.
fn settled(path: &Path) -> Result<PathBuf, DevSeedError> {
    if let Ok(canonical) = path.canonicalize() {
        return Ok(canonical);
    }
    let mut rest: Vec<OsString> = Vec::new();
    let mut cursor = path;
    while let Some(parent) = cursor.parent() {
        match parent.canonicalize() {
            Ok(mut canonical) => {
                for component in rest.into_iter().rev() {
                    canonical.push(component);
                }
                return Ok(canonical);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if let Some(name) = cursor.file_name() {
                    rest.push(name.to_os_string());
                }
                cursor = parent;
            }
            Err(error) => return Err(DevSeedError::Io(error)),
        }
    }
    Ok(path.to_path_buf())
}

fn is_clean(path: &Path) -> bool {
    path.components()
        .all(|component| !matches!(component, Component::CurDir | Component::ParentDir))
}

fn refusal(data_root: &Path, reason: impl Into<String>) -> DevSeedError {
    DevSeedError::RootRefused {
        path: data_root.display().to_string(),
        reason: reason.into(),
    }
}

/// Applique la décision : crée ou recrée la racine désignée et la rend canonique.
///
/// # Errors
/// Erreur d'entrée-sortie.
pub(super) fn settle(data_root: &Path, decision: Decision) -> Result<PathBuf, DevSeedError> {
    match decision {
        Decision::Seeded => data_root.canonicalize().map_err(DevSeedError::Io),
        Decision::Fresh => {
            std::fs::create_dir_all(data_root)?;
            data_root.canonicalize().map_err(DevSeedError::Io)
        }
        Decision::Recreated => {
            std::fs::remove_dir_all(data_root)?;
            std::fs::create_dir_all(data_root)?;
            data_root.canonicalize().map_err(DevSeedError::Io)
        }
    }
}

/// Inscrit dans la racine admise le marqueur du plan courant : son jeu et son empreinte.
///
/// # Errors
/// Erreur de la plateforme locale ou d'entrée-sortie.
pub(super) fn write_marker(root: &Path, plan: &Sha256Digest) -> Result<(), DevSeedError> {
    let marker = root.join(MARKER);
    if let Some(parent) = marker.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let document = json!({
        "dataset": dataset::ID,
        "plan": plan.as_prefixed_str(),
        "tool": TOOL,
    });
    write_private_file_atomic(&marker, format!("{document}\n").as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use unleash_platform::{EnvSnapshot, PlatformOsKind};

    use super::*;

    fn platform(home: &Path) -> PlatformPaths {
        PlatformPaths::resolve_for(
            PlatformOsKind::current(),
            &EnvSnapshot {
                home: Some(home.to_path_buf()),
                ..Default::default()
            },
        )
        .expect("chemins de la plateforme")
    }

    const fn plan() -> Sha256Digest {
        Sha256Digest::from_raw_bytes([7u8; 32])
    }

    // ADR-23 — Aucune racine interdite n'est admise, avec ou sans `--reset`, et rien n'est créé.
    #[test]
    fn forbidden_roots_are_refused_before_any_effect() {
        let sandbox = unleash_testkit::local_test_dir("dev-seed-root").unwrap();
        let home = sandbox.path().join("home");
        let platform = platform(&home);
        let data_name = platform.data_dir.file_name().unwrap().to_os_string();
        let repository = sandbox.path().join("repository");
        std::fs::create_dir_all(repository.join(".git")).unwrap();
        std::fs::create_dir_all(repository.join(".claude")).unwrap();
        std::fs::write(repository.join("Cargo.toml"), "[workspace]\n").unwrap();
        let cases = [
            ("chemin relatif", PathBuf::from("relative/base")),
            (
                "chemin non canonique",
                platform
                    .data_dir
                    .with_file_name("autre")
                    .join("..")
                    .join(&data_name),
            ),
            (
                "ancêtre de la base par défaut",
                platform.data_dir.parent().unwrap().to_path_buf(),
            ),
            ("base par défaut", platform.data_dir.clone()),
            (
                "descendant de la base par défaut",
                platform.data_dir.join("dev"),
            ),
            ("configuration", platform.config_dir.clone()),
            ("journaux", platform.logs_dir.clone()),
            ("caches", platform.cache_dir.clone()),
            ("racine du dépôt", repository.clone()),
            ("sous .claude", repository.join(".claude").join("dev")),
        ];
        for (family, root) in cases {
            for reset in [false, true] {
                let outcome = examine(&root, reset, &platform, &plan());
                let error = outcome
                    .err()
                    .unwrap_or_else(|| panic!("{family}, --reset={reset} : racine admise"));
                assert!(
                    matches!(error, DevSeedError::RootRefused { .. }),
                    "{family}, --reset={reset} : {error}"
                );
            }
        }
        assert!(!home.exists(), "un `HOME` refusé comme cible a été créé");
        assert_eq!(
            std::fs::read_dir(&repository).unwrap().count(),
            3,
            "le contenu du dépôt a changé"
        );
        assert!(
            std::fs::read_dir(repository.join(".claude"))
                .unwrap()
                .next()
                .is_none(),
            "l'examen a écrit sous `.claude`"
        );
    }

    // ADR-23 — Une racine absente ou vide est admise ; marquée par le plan courant, elle se
    // rejoue ou se recrée ; marquée par un autre plan, elle n'est jamais rejouée en silence.
    #[test]
    fn admitted_roots_follow_their_decision() {
        let sandbox = unleash_testkit::local_test_dir("dev-seed-admit").unwrap();
        let platform = platform(&sandbox.path().join("home"));
        let base = sandbox.path().join("dev");
        assert!(matches!(
            examine(&base, true, &platform, &plan()),
            Ok(Decision::Fresh)
        ));
        let root = settle(&base, Decision::Fresh).unwrap();
        write_marker(&root, &plan()).unwrap();
        assert!(matches!(
            examine(&root, false, &platform, &plan()),
            Ok(Decision::Seeded)
        ));
        assert!(matches!(
            examine(&root, true, &platform, &plan()),
            Ok(Decision::Recreated)
        ));
        let other = Sha256Digest::from_raw_bytes([9u8; 32]);
        let stale = examine(&root, false, &platform, &other).expect_err("autre plan");
        let DevSeedError::RootRefused { reason, .. } = stale else {
            panic!("refus attendu : {stale}");
        };
        assert!(reason.contains("--reset"), "{reason}");
        assert!(matches!(
            examine(&root, true, &platform, &other),
            Ok(Decision::Recreated)
        ));
        // Un marqueur illisible vaut celui d'un autre jeu.
        std::fs::write(root.join(MARKER), "{pas du JSON").unwrap();
        assert!(examine(&root, false, &platform, &plan()).is_err());
    }
}
