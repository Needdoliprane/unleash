// SPDX-License-Identifier: Apache-2.0
//! Verrou exclusif d'autorité OS par UID effectif (`flock`), indépendant de `data_root` et
//! des surcharges `XDG_RUNTIME_DIR` (`REQ-CORE-001`, `AC-F001-001`).

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use rustix::fs::{FileType, FlockOperation, Mode, OFlags, fchmod, flock, fstat, open};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};

use crate::errors::PlatformError;
use crate::paths::{
    assert_not_under_claude, canonicalize_with_existing_prefix, effective_uid, normalize_lexical,
    prepare_canonical_rendezvous_dir,
};
use crate::process_identity::{BootIdentity, StartIdentity, current_process_identity};
use crate::rendezvous::{ensure_private_rendezvous_dir, validate_unix_socket_path_len};

/// Nom du fichier de verrou d'autorité dans le répertoire de rendez-vous.
pub const AUTHORITY_LOCK_FILENAME: &str = "authority.lock";

/// Nom du socket Unix de rendez-vous dans le répertoire de rendez-vous.
pub const SOCKET_FILENAME: &str = "daemon.sock";

/// Métadonnées publiques non secrètes inscrites dans le fichier verrou sous protection `flock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorityLockMetadata {
    /// UID effectif propriétaire de l'autorité.
    pub owner_uid: u32,
    /// Racine de données canonique servie par cette autorité.
    pub data_root: PathBuf,
    /// Chemin du socket Unix associé.
    pub socket_path: PathBuf,
    /// PID de l'instance détentrice.
    pub pid: u32,
    /// Identité de boot OS au moment de l'acquisition.
    pub boot_identity: BootIdentity,
    /// Identité de démarrage OS du processus détenteur.
    pub start_identity: StartIdentity,
}

/// Garde RAII détenant le verrou exclusif OS `flock` d'autorité pour un UID effectif.
///
/// Tant que cette garde n'a pas été libérée, toute autre acquisition pour le même UID
/// échoue avec [`PlatformError::DaemonAlreadyRunning`] (même `data_root`) ou
/// [`PlatformError::AuthorityAlreadyActive`] (autre `data_root`).
#[must_use = "Libérer immédiatement AuthorityLock relâcherait l'exclusivité d'autorité daemon"]
#[derive(Debug)]
pub struct AuthorityLock {
    file: Option<File>,
    lock_path: PathBuf,
    rendezvous_dir: PathBuf,
    metadata: AuthorityLockMetadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthorityReleaseStep {
    ClearMetadata,
    SyncMetadata,
    Unlock,
}

impl AuthorityLock {
    /// Acquiert le verrou exclusif d'autorité pour `data_root` dans le répertoire de rendez-vous
    /// canonique par défaut de l'UID effectif courant : un seul candidat par OS, dérivé de l'UID
    /// sans lire l'état du disque. Sous Linux, la racine runtime doit préexister et être qualifiée,
    /// sinon refus avant toute création (`REQ-CORE-001`).
    ///
    /// # Errors
    /// - [`PlatformError::AuthorityAlreadyActive`] si une instance tourne déjà sur une autre racine.
    /// - [`PlatformError::DaemonAlreadyRunning`] si une instance tourne déjà sur la même racine.
    /// - [`PlatformError::RuntimeRootUnavailable`] si la racine runtime manque ou n'est pas qualifiée.
    /// - [`PlatformError::ForbiddenDocumentationPath`] si un chemin touche `.claude/`.
    pub fn acquire(data_root: &Path) -> Result<Self, PlatformError> {
        let rdv = prepare_canonical_rendezvous_dir()?;
        Self::acquire_in(&rdv, data_root)
    }

    /// Acquiert le verrou exclusif d'autorité dans un répertoire de rendez-vous explicite
    /// (utilisé notamment pour les tests isolés sous `/tmp`).
    ///
    /// # Errors
    /// Identique à [`Self::acquire`], plus erreurs de validation de permissions `0700`/`0600`
    /// et `SUN_LEN`.
    pub fn acquire_in(rendezvous_dir: &Path, data_root: &Path) -> Result<Self, PlatformError> {
        assert_not_under_claude(data_root)?;
        ensure_private_rendezvous_dir(rendezvous_dir)?;

        let canonical_root = canonicalize_data_root(data_root)?;
        assert_not_under_claude(&canonical_root)?;

        let socket_path = rendezvous_dir.join(SOCKET_FILENAME);
        validate_unix_socket_path_len(&socket_path)?;

        let lock_path = rendezvous_dir.join(AUTHORITY_LOCK_FILENAME);
        assert_not_under_claude(&lock_path)?;

        // IMPORTANT : ne jamais passer O_TRUNC à l'ouverture avant d'avoir acquis flock,
        // sans quoi un second démarrage concurrent écraserait les métadonnées du détenteur actif.
        let owned_fd = open(
            &lock_path,
            OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(|e| PlatformError::OsCall {
            op: "open(authority.lock, O_CREAT|O_RDWR|O_NOFOLLOW)",
            source: std::io::Error::from(e),
        })?;

        let st = fstat(&owned_fd).map_err(|e| PlatformError::OsCall {
            op: "fstat(authority.lock)",
            source: std::io::Error::from(e),
        })?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
            return Err(PlatformError::NotARegularFile {
                path: lock_path.display().to_string(),
            });
        }
        let uid = effective_uid();
        if st.st_uid != uid {
            return Err(PlatformError::OwnershipMismatch {
                path: lock_path.display().to_string(),
                expected_uid: uid,
                actual_uid: st.st_uid,
            });
        }
        fchmod(&owned_fd, Mode::from_raw_mode(0o600)).map_err(|e| PlatformError::OsCall {
            op: "fchmod(authority.lock, 0600)",
            source: std::io::Error::from(e),
        })?;

        match flock(&owned_fd, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {
                let proc_id = current_process_identity()?;
                let metadata = AuthorityLockMetadata {
                    owner_uid: uid,
                    data_root: canonical_root,
                    socket_path,
                    pid: proc_id.pid,
                    boot_identity: proc_id.boot_identity,
                    start_identity: proc_id.start_identity,
                };
                let mut file = File::from(owned_fd);
                let payload = serde_json::to_vec(&metadata)?;
                file.set_len(0)?;
                file.seek(SeekFrom::Start(0))?;
                file.write_all(&payload)?;
                file.sync_all()?;

                Ok(Self {
                    file: Some(file),
                    lock_path,
                    rendezvous_dir: rendezvous_dir.to_path_buf(),
                    metadata,
                })
            }
            Err(errno) if errno == Errno::WOULDBLOCK || errno == Errno::AGAIN => {
                let mut file = File::from(owned_fd);
                let active_meta = read_active_metadata_bounded(&mut file)?;
                if let Some(meta) = active_meta {
                    let active_canon =
                        canonicalize_data_root(&meta.data_root).unwrap_or(meta.data_root);
                    if active_canon == canonical_root {
                        return Err(PlatformError::DaemonAlreadyRunning {
                            active_data_root: active_canon,
                            socket_path: meta.socket_path,
                        });
                    }
                    return Err(PlatformError::AuthorityAlreadyActive {
                        active_data_root: active_canon,
                        requested_data_root: canonical_root,
                        socket_path: meta.socket_path,
                    });
                }

                // Fallback conservateur si l'autre détenteur n'a pas encore publié ses octets :
                // le verrou appartient bien à une autorité active inconnue ; on échoue explicitement.
                Err(PlatformError::AuthorityAlreadyActive {
                    active_data_root: PathBuf::from("<active-authority-pending-metadata>"),
                    requested_data_root: canonical_root,
                    socket_path,
                })
            }
            Err(errno) => Err(PlatformError::OsCall {
                op: "flock(LOCK_EX|LOCK_NB)",
                source: std::io::Error::from(errno),
            }),
        }
    }

    /// Métadonnées de l'autorité actuellement détenue.
    #[must_use]
    pub const fn metadata(&self) -> &AuthorityLockMetadata {
        &self.metadata
    }

    /// Chemin du répertoire de rendez-vous verrouillé.
    #[must_use]
    pub fn rendezvous_dir(&self) -> &Path {
        &self.rendezvous_dir
    }

    /// Chemin du fichier verrou.
    #[must_use]
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    /// Chemin du socket de rendez-vous associé à ce verrou.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.metadata.socket_path
    }

    /// Libère l'autorité après la fin prouvée de tous ses mutateurs admis.
    ///
    /// Le propriétaire doit terminer les tâches et fermer le Store avant cet appel.
    /// La fermeture implicite par `Drop` reste un repli sans acquittement d'arrêt.
    ///
    /// # Errors
    /// Retourne une erreur si l'effacement durable ou `flock(LOCK_UN)` échoue.
    /// La garde et son descripteur restent détenus sur erreur ; seul le succès
    /// ferme le descripteur et interdit les opérations d'autorité ultérieures.
    pub fn release(&mut self) -> Result<(), PlatformError> {
        self.release_with(|_| Ok(()))
    }

    fn release_with(
        &mut self,
        mut before_step: impl FnMut(AuthorityReleaseStep) -> Result<(), PlatformError>,
    ) -> Result<(), PlatformError> {
        if let Some(file) = self.file.as_ref() {
            before_step(AuthorityReleaseStep::ClearMetadata)?;
            file.set_len(0)?;
            before_step(AuthorityReleaseStep::SyncMetadata)?;
            file.sync_data()?;
            before_step(AuthorityReleaseStep::Unlock)?;
            flock(file, FlockOperation::Unlock).map_err(|errno| PlatformError::OsCall {
                op: "flock(LOCK_UN)",
                source: std::io::Error::from(errno),
            })?;
        }
        drop(self.file.take());
        Ok(())
    }

    /// Supprime un ancien socket orphelin uniquement après acquisition du verrou exclusif,
    /// en vérifiant qu'il ne s'agit ni d'un lien symbolique ni d'un répertoire.
    ///
    /// # Errors
    /// Retourne [`PlatformError`] si la cible est un symlink/répertoire ou si la suppression échoue.
    pub fn remove_stale_socket(&self) -> Result<(), PlatformError> {
        if self.file.is_none() {
            return Err(PlatformError::InvalidPath {
                path: self.lock_path.display().to_string(),
                reason: String::from("Autorité déjà libérée"),
            });
        }
        let sock = &self.metadata.socket_path;
        match fs::symlink_metadata(sock) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(PlatformError::SymlinkNotAllowed {
                        path: sock.display().to_string(),
                    });
                }
                if meta.is_dir() {
                    return Err(PlatformError::InvalidPath {
                        path: sock.display().to_string(),
                        reason: String::from("Impossible de retirer un répertoire comme socket"),
                    });
                }
                fs::remove_file(sock)?;
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(PlatformError::Io(e)),
        }
    }
}

impl Drop for AuthorityLock {
    fn drop(&mut self) {
        // Ne JAMAIS unlink `authority.lock` (race flock + unlink sur nouvel inode).
        // Effacer les métadonnées pendant que flock est détenu, puis fermer le descripteur.
        if let Some(file) = &self.file {
            let _ = file.set_len(0);
            let _ = file.sync_data();
            // Libérer explicitement le verrou `flock` avant fermeture du fd : un `fork()`
            // concurrent dans le même processus peut hériter brièvement du fd `O_CLOEXEC`
            // avant `exec()`, maintenant le `flock` au-delà du simple `close()`.
            let _ = flock(file, FlockOperation::Unlock);
        }
    }
}

fn read_active_metadata_bounded(
    file: &mut File,
) -> Result<Option<AuthorityLockMetadata>, PlatformError> {
    let mut raw = Vec::new();
    for attempt in 0..32_u8 {
        raw.clear();
        file.seek(SeekFrom::Start(0))?;
        file.read_to_end(&mut raw)?;
        if !raw.is_empty()
            && let Ok(parsed) = serde_json::from_slice::<AuthorityLockMetadata>(&raw)
        {
            return Ok(Some(parsed));
        }
        if attempt < 31 {
            std::thread::yield_now();
        }
    }
    Ok(None)
}

/// Indique si un processus détient le verrou d'autorité de `rendezvous_dir`, sans rien y créer
/// ni y écrire : le fichier verrou est ouvert en lecture seule, sans création, et sondé par un
/// verrou partagé non bloquant, relâché aussitôt.
///
/// # Errors
/// Retourne [`PlatformError::OsCall`] si le fichier verrou existe mais ne peut être ouvert ou
/// sondé pour une autre raison que la détention concurrente.
pub fn authority_lock_held(rendezvous_dir: &Path) -> Result<bool, PlatformError> {
    let lock_path = rendezvous_dir.join(AUTHORITY_LOCK_FILENAME);
    let descriptor = match open(
        &lock_path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(descriptor) => descriptor,
        Err(errno) if errno == Errno::NOENT => return Ok(false),
        Err(errno) => {
            return Err(PlatformError::OsCall {
                op: "open(authority.lock, O_RDONLY|O_NOFOLLOW)",
                source: std::io::Error::from(errno),
            });
        }
    };
    match flock(&descriptor, FlockOperation::NonBlockingLockShared) {
        Ok(()) => {
            let _ = flock(&descriptor, FlockOperation::Unlock);
            Ok(false)
        }
        Err(errno) if errno == Errno::WOULDBLOCK || errno == Errno::AGAIN => Ok(true),
        Err(errno) => Err(PlatformError::OsCall {
            op: "flock(LOCK_SH|LOCK_NB)",
            source: std::io::Error::from(errno),
        }),
    }
}

fn canonicalize_data_root(data_root: &Path) -> Result<PathBuf, PlatformError> {
    if !data_root.is_absolute() {
        return Err(PlatformError::InvalidPath {
            path: data_root.display().to_string(),
            reason: String::from("data_root doit être un chemin absolu"),
        });
    }
    let normalized = normalize_lexical(data_root);
    Ok(canonicalize_with_existing_prefix(&normalized).unwrap_or(normalized))
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use unleash_testkit::local_test_dir;

    fn failed_release_keeps_authority(step: AuthorityReleaseStep) {
        let fixture = local_test_dir("authority-release-failure").unwrap();
        let rendezvous = fixture.path().join("rdv");
        let data = fixture.path().join("data");
        let mut owner = AuthorityLock::acquire_in(&rendezvous, &data).unwrap();
        let result = owner.release_with(|current| {
            if current == step {
                return Err(PlatformError::Io(std::io::Error::other(
                    "injected authority release failure",
                )));
            }
            Ok(())
        });
        assert!(result.is_err());
        assert!(
            matches!(
                AuthorityLock::acquire_in(&rendezvous, &data),
                Err(PlatformError::DaemonAlreadyRunning { .. }
                    | PlatformError::AuthorityAlreadyActive { .. })
            ),
            "a failed {step:?} released the still-owned authority"
        );
        assert!(owner.file.is_some(), "the owner lost its descriptor");
        owner.release().unwrap();
        assert!(AuthorityLock::acquire_in(&rendezvous, &data).is_ok());
    }

    #[test]
    fn metadata_clear_failure_keeps_authority_locked() {
        failed_release_keeps_authority(AuthorityReleaseStep::ClearMetadata);
    }

    // REQ-CORE-001 — La sonde du verrou ne crée rien et rend la détention réelle.
    #[test]
    fn authority_lock_probe_never_creates_and_reports_the_holder() {
        let fixture = local_test_dir("authority-probe").unwrap();
        let rendezvous = fixture.path().join("rdv");
        let data = fixture.path().join("data");
        assert!(
            !authority_lock_held(&rendezvous).unwrap(),
            "a missing rendezvous directory holds nothing"
        );
        assert!(
            !rendezvous.exists(),
            "the probe created the rendezvous directory"
        );
        let mut owner = AuthorityLock::acquire_in(&rendezvous, &data).unwrap();
        assert!(authority_lock_held(&rendezvous).unwrap());
        owner.release().unwrap();
        assert!(!authority_lock_held(&rendezvous).unwrap());
    }

    #[test]
    fn metadata_sync_failure_keeps_authority_locked() {
        failed_release_keeps_authority(AuthorityReleaseStep::SyncMetadata);
    }

    #[test]
    fn explicit_unlock_failure_keeps_authority_locked() {
        failed_release_keeps_authority(AuthorityReleaseStep::Unlock);
    }

    // REQ-CORE-001 / T-F001-001: a duplicate open-file-description must not
    // retain the stopped authority or later unlock its replacement.
    #[test]
    fn stopped_authority_releases_flock_while_a_duplicate_file_remains_open() {
        let fixture = local_test_dir("authority-shutdown-duplicate").unwrap();
        let rendezvous = fixture.path().join("rdv");
        let data = fixture.path().join("data");
        let mut first = AuthorityLock::acquire_in(&rendezvous, &data).unwrap();
        let duplicate = first.file.as_ref().unwrap().try_clone().unwrap();
        assert!(matches!(
            AuthorityLock::acquire_in(&rendezvous, &data),
            Err(PlatformError::DaemonAlreadyRunning { .. })
        ));
        first.release().unwrap();

        let replacement = AuthorityLock::acquire_in(&rendezvous, &data).unwrap();
        assert!(matches!(
            AuthorityLock::acquire_in(&rendezvous, &data),
            Err(PlatformError::DaemonAlreadyRunning { .. })
        ));
        drop(duplicate);
        assert!(matches!(
            AuthorityLock::acquire_in(&rendezvous, &data),
            Err(PlatformError::DaemonAlreadyRunning { .. })
        ));
        drop(replacement);
        assert!(AuthorityLock::acquire_in(&rendezvous, &data).is_ok());
    }

    #[test]
    fn released_guard_cannot_remove_the_replacement_authority_socket() {
        let fixture = local_test_dir("authority-released-guard").unwrap();
        let rendezvous = fixture.path().join("rdv");
        let data = fixture.path().join("data");
        let mut first = AuthorityLock::acquire_in(&rendezvous, &data).unwrap();
        first.release().unwrap();
        let replacement = AuthorityLock::acquire_in(&rendezvous, &data).unwrap();
        let socket = replacement.socket_path();
        let _listener = crate::bind_private_unix_listener(socket).unwrap();
        assert!(first.remove_stale_socket().is_err());
        assert!(socket.exists());
    }
}
