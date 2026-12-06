// SPDX-License-Identifier: Apache-2.0
//! Observation de l'identité OS de boot (`boot_identity`) et de processus (`start_identity`)
//! via `proc_pidinfo` (macOS) et `/proc` (Linux).
//!
//! L'observation seule n'autorise jamais un `kill(pid)` direct sans ancrage parent / `pidfd`
//! (`process-supervision.md`, `F011`).

use core::fmt;
use serde::{Deserialize, Serialize};

use crate::errors::PlatformError;

/// Identité de session de boot du système d'exploitation (`boot_identity`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct BootIdentity(String);

impl BootIdentity {
    /// Construit une `BootIdentity` non vide.
    ///
    /// # Errors
    /// Retourne [`PlatformError::InvalidPath`] si la valeur est vide.
    pub fn new(value: impl Into<String>) -> Result<Self, PlatformError> {
        let s = value.into();
        if s.trim().is_empty() {
            return Err(PlatformError::InvalidPath {
                path: String::from("<boot_identity>"),
                reason: String::from("boot_identity ne peut pas être vide"),
            });
        }
        Ok(Self(s))
    }

    /// Représentation textuelle canonique.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BootIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Identité de démarrage OS propre à un PID (`start_identity`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct StartIdentity(String);

impl StartIdentity {
    /// Construit une `StartIdentity` non vide.
    ///
    /// # Errors
    /// Retourne [`PlatformError::InvalidPath`] si la valeur est vide.
    pub fn new(value: impl Into<String>) -> Result<Self, PlatformError> {
        let s = value.into();
        if s.trim().is_empty() {
            return Err(PlatformError::InvalidPath {
                path: String::from("<start_identity>"),
                reason: String::from("start_identity ne peut pas être vide"),
            });
        }
        Ok(Self(s))
    }

    /// Représentation textuelle canonique.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StartIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Backend OS utilisé pour observer l'identité d'un processus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum IdentityBackend {
    /// Apple Darwin `proc_pidinfo(PROC_PIDTBSDINFO)` + `kern.boottime`.
    MacosProcPidinfo,
    /// Linux `/proc/<pid>/stat` + `/proc/sys/kernel/random/boot_id`.
    LinuxProcfs,
}

/// Empreinte d'identité OS observée pour un processus à un instant donné.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OsProcessIdentity {
    /// Identifiant PID.
    pub pid: u32,
    /// Identifiant de groupe de processus PGID.
    pub pgid: u32,
    /// UID effectif/réel propriétaire observé.
    pub owner_uid: u32,
    /// Identité de boot de la machine au moment de l'observation.
    pub boot_identity: BootIdentity,
    /// Identité de démarrage unique du processus dans ce boot.
    pub start_identity: StartIdentity,
    /// Backend OS utilisé.
    pub backend: IdentityBackend,
}

/// Verdict de comparaison entre une identité de processus attendue et l'état OS actuel.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProcessVerification {
    /// Le processus vivant correspond à `boot_identity`, `start_identity` et `owner_uid`.
    Match,
    /// La machine a redémarré depuis la capture (`boot_identity` différent).
    BootChanged,
    /// Le PID existe mais appartient à un autre processus (`start_identity` ou `owner_uid` divergent).
    IdentityMismatch {
        /// Identité observée actuellement sur ce PID.
        observed: OsProcessIdentity,
    },
    /// Aucun processus actif ne porte ce PID.
    Exited,
}

/// Lit l'identité de boot courante du système d'exploitation.
///
/// # Errors
/// Retourne [`PlatformError::OsCall`] ou [`PlatformError::Io`] si la lecture échoue.
pub fn current_boot_identity() -> Result<BootIdentity, PlatformError> {
    current_boot_identity_os()
}

/// Observe l'identité OS complète du processus `pid`.
///
/// # Errors
/// - [`PlatformError::ProcessNotFound`] si `pid` n'existe pas (ou est invalide).
/// - [`PlatformError::PermissionDenied`] si les droits OS refusent l'inspection.
/// - [`PlatformError::OsCall`] / [`PlatformError::Io`] pour toute autre erreur système.
pub fn inspect_process_identity(pid: u32) -> Result<OsProcessIdentity, PlatformError> {
    if pid == 0 {
        return Err(PlatformError::ProcessNotFound { pid });
    }
    inspect_process_identity_os(pid)
}

/// Observe l'identité OS complète du processus courant.
///
/// # Errors
/// Propage [`inspect_process_identity`].
pub fn current_process_identity() -> Result<OsProcessIdentity, PlatformError> {
    inspect_process_identity(std::process::id())
}

/// Retourne le chemin exécutable canonique du processus exactement identifié par `expected`.
///
/// Revérifie l'identité complète avant et après lecture pour exclure toute réutilisation de PID
/// ainsi que les binaires supprimés (` (deleted)` sous Linux).
///
/// # Errors
/// - [`PlatformError::ProcessNotFound`] si le PID a disparu ou changé d'identité.
/// - [`PlatformError::PermissionDenied`] si les droits OS refusent l'inspection.
/// - [`PlatformError::InvalidPath`] si le chemin exécutable est supprimé ou non canonique.
/// - [`PlatformError::OsCall`] / [`PlatformError::Io`] pour toute autre erreur système.
pub fn inspect_process_executable(
    expected: &OsProcessIdentity,
) -> Result<std::path::PathBuf, PlatformError> {
    if expected.pid == 0 {
        return Err(PlatformError::ProcessNotFound { pid: 0 });
    }
    let before = inspect_process_identity(expected.pid)?;
    if before != *expected {
        return Err(PlatformError::ProcessNotFound { pid: expected.pid });
    }
    let executable = inspect_process_executable_os(expected.pid)?;
    let after = inspect_process_identity(expected.pid)?;
    if after != *expected {
        return Err(PlatformError::ProcessNotFound { pid: expected.pid });
    }
    Ok(executable)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn inspect_process_executable_os(pid: u32) -> Result<std::path::PathBuf, PlatformError> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let pid_i32 = libc::pid_t::try_from(pid).map_err(|_| PlatformError::ProcessNotFound { pid })?;
    let max_len = usize::try_from(libc::PROC_PIDPATHINFO_MAXSIZE).unwrap_or(4096);
    let buf_cap = u32::try_from(max_len).map_err(|_| PlatformError::OsCall {
        op: "proc_pidpath(buffersize)",
        source: std::io::Error::from_raw_os_error(libc::EINVAL),
    })?;
    let mut buf = vec![0_u8; max_len];
    // SAFETY: `buf` est alloué pour exactement `buf_cap` octets (`PROC_PIDPATHINFO_MAXSIZE`),
    // et `libc::proc_pidpath` n'écrit jamais au-delà de `buffersize`.
    let written =
        unsafe { libc::proc_pidpath(pid_i32, buf.as_mut_ptr().cast::<libc::c_void>(), buf_cap) };
    if written <= 0 {
        let err = std::io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ESRCH) | None => Err(PlatformError::ProcessNotFound { pid }),
            Some(libc::EPERM | libc::EACCES) => Err(PlatformError::PermissionDenied {
                context: format!("proc_pidpath(pid={pid})"),
            }),
            Some(_) => Err(PlatformError::OsCall {
                op: "proc_pidpath",
                source: err,
            }),
        };
    }
    let len = usize::try_from(written).map_err(|_| PlatformError::ProcessNotFound { pid })?;
    let slice = buf
        .get(..len)
        .ok_or(PlatformError::ProcessNotFound { pid })?;
    let path = std::path::PathBuf::from(OsString::from_vec(slice.to_vec()));
    let canonical = std::fs::canonicalize(&path).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => PlatformError::InvalidPath {
            path: path.display().to_string(),
            reason: String::from("exécutable introuvable lors de la canonisation"),
        },
        std::io::ErrorKind::PermissionDenied => PlatformError::PermissionDenied {
            context: format!("canonicalize({})", path.display()),
        },
        _ => PlatformError::Io(err),
    })?;
    let meta = std::fs::metadata(&canonical)?;
    if !meta.is_file() {
        return Err(PlatformError::InvalidPath {
            path: canonical.display().to_string(),
            reason: String::from("la cible exécutable n'est pas un fichier régulier"),
        });
    }
    Ok(canonical)
}

#[cfg(target_os = "linux")]
fn is_linux_proc_missing(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::NotFound || err.raw_os_error() == Some(libc::ESRCH)
}

#[cfg(target_os = "linux")]
fn inspect_process_executable_os(pid: u32) -> Result<std::path::PathBuf, PlatformError> {
    let exe_link = format!("/proc/{pid}/exe");
    let raw_target = match std::fs::read_link(&exe_link) {
        Ok(target) => target,
        Err(err) if is_linux_proc_missing(&err) => {
            return Err(PlatformError::ProcessNotFound { pid });
        }
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(PlatformError::PermissionDenied {
                context: format!("readlink({exe_link})"),
            });
        }
        Err(err) => return Err(PlatformError::Io(err)),
    };
    let lossy = raw_target.to_string_lossy();
    if lossy.ends_with(" (deleted)") {
        return Err(PlatformError::InvalidPath {
            path: lossy.into_owned(),
            reason: String::from("binaire exécutable supprimé sur disque"),
        });
    }
    let canonical = std::fs::canonicalize(&raw_target).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => PlatformError::InvalidPath {
            path: raw_target.display().to_string(),
            reason: String::from("exécutable introuvable lors de la canonisation"),
        },
        std::io::ErrorKind::PermissionDenied => PlatformError::PermissionDenied {
            context: format!("canonicalize({})", raw_target.display()),
        },
        _ => PlatformError::Io(err),
    })?;
    let meta = std::fs::metadata(&canonical)?;
    if !meta.is_file() {
        return Err(PlatformError::InvalidPath {
            path: canonical.display().to_string(),
            reason: String::from("la cible exécutable n'est pas un fichier régulier"),
        });
    }
    Ok(canonical)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn inspect_process_executable_os(_pid: u32) -> Result<std::path::PathBuf, PlatformError> {
    Err(PlatformError::OsCall {
        op: "inspect_process_executable_unsupported_os",
        source: std::io::Error::from(std::io::ErrorKind::Unsupported),
    })
}

/// Compare une identité de processus enregistrée à l'état OS courant.
///
/// # Errors
/// Propage les erreurs système autres que `ProcessNotFound` (`ESRCH`).
pub fn verify_process_identity(
    expected: &OsProcessIdentity,
) -> Result<ProcessVerification, PlatformError> {
    let current_boot = current_boot_identity()?;
    if current_boot != expected.boot_identity {
        return Ok(ProcessVerification::BootChanged);
    }

    match inspect_process_identity(expected.pid) {
        Ok(observed) => {
            if observed.start_identity == expected.start_identity
                && observed.owner_uid == expected.owner_uid
                && observed.boot_identity == expected.boot_identity
            {
                Ok(ProcessVerification::Match)
            } else {
                Ok(ProcessVerification::IdentityMismatch { observed })
            }
        }
        Err(PlatformError::ProcessNotFound { .. }) => Ok(ProcessVerification::Exited),
        Err(other) => Err(other),
    }
}

/// Observe whether the exact process incarnation has terminated. A kernel
/// zombie is terminated even while its parent has not reaped its PID; the
/// existing identity verifier intentionally continues to recognize that PID.
/// This observation never grants permission to signal any process.
///
/// # Errors
/// Propagates unavailable or denied native observations instead of guessing exit.
pub fn verify_process_termination(expected: &OsProcessIdentity) -> Result<bool, PlatformError> {
    match verify_process_identity(expected)? {
        ProcessVerification::Match => {}
        // A UID change can invalidate control authority while the same kernel
        // process remains alive. It does not prove physical termination.
        ProcessVerification::IdentityMismatch { observed }
            if observed.boot_identity == expected.boot_identity
                && observed.start_identity == expected.start_identity => {}
        ProcessVerification::BootChanged
        | ProcessVerification::Exited
        | ProcessVerification::IdentityMismatch { .. } => return Ok(true),
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    match inspect_process_identity_and_state_os(expected.pid) {
        Ok((observed, terminated)) => Ok(observed.start_identity != expected.start_identity
            || observed.boot_identity != expected.boot_identity
            || terminated),
        Err(PlatformError::ProcessNotFound { .. }) => Ok(true),
        Err(error) => Err(error),
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Err(PlatformError::OsCall {
            op: "process_termination_unsupported_os",
            source: std::io::Error::from_raw_os_error(libc::ENOSYS),
        })
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn inspect_process_identity_os(pid: u32) -> Result<OsProcessIdentity, PlatformError> {
    inspect_process_identity_and_state_os(pid).map(|(identity, _)| identity)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn current_boot_identity_os() -> Result<BootIdentity, PlatformError> {
    use std::mem::{MaybeUninit, size_of};

    let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
    let mut boottime = MaybeUninit::<libc::timeval>::zeroed();
    let mut len: libc::size_t = size_of::<libc::timeval>();

    // SAFETY: `mib` est un tableau de 2 `c_int`, `boottime` est aligné et dimensionné à
    // `size_of::<libc::timeval>()`, et `len` est initialisé à cette exacte taille.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            boottime.as_mut_ptr().cast::<libc::c_void>(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || len != size_of::<libc::timeval>() {
        return Err(PlatformError::OsCall {
            op: "sysctl(CTL_KERN, KERN_BOOTTIME)",
            source: std::io::Error::last_os_error(),
        });
    }

    // SAFETY: `sysctl` a réussi et rempli `size_of::<libc::timeval>()` octets dans `boottime`.
    let tv = unsafe { boottime.assume_init() };
    BootIdentity::new(format!("macos-boottime:{}.{:06}", tv.tv_sec, tv.tv_usec))
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn inspect_process_identity_and_state_os(
    pid: u32,
) -> Result<(OsProcessIdentity, bool), PlatformError> {
    use std::mem::{MaybeUninit, size_of};

    let pid_i32 = libc::pid_t::try_from(pid).map_err(|_| PlatformError::ProcessNotFound { pid })?;
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let expected_size = libc::c_int::try_from(size_of::<libc::proc_bsdinfo>()).map_err(|_| {
        PlatformError::OsCall {
            op: "proc_pidinfo(PROC_PIDTBSDINFO)",
            source: std::io::Error::from_raw_os_error(libc::EINVAL),
        }
    })?;

    // SAFETY: `info` est un tampon mutable dimensionné exactement à `size_of::<libc::proc_bsdinfo>()`,
    // passé à `libc::proc_pidinfo` avec flavor `PROC_PIDTBSDINFO`.
    let written = unsafe {
        libc::proc_pidinfo(
            pid_i32,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast::<libc::c_void>(),
            expected_size,
        )
    };

    if written <= 0 {
        let err = std::io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ESRCH) | None => Err(PlatformError::ProcessNotFound { pid }),
            Some(libc::EPERM | libc::EACCES) => Err(PlatformError::PermissionDenied {
                context: format!("proc_pidinfo(pid={pid})"),
            }),
            Some(_) => Err(PlatformError::OsCall {
                op: "proc_pidinfo(PROC_PIDTBSDINFO)",
                source: err,
            }),
        };
    }

    if written != expected_size {
        return Err(PlatformError::OsCall {
            op: "proc_pidinfo(PROC_PIDTBSDINFO, short_read)",
            source: std::io::Error::from_raw_os_error(libc::EINVAL),
        });
    }

    // SAFETY: `proc_pidinfo` a écrit exactement `expected_size` octets dans `info`.
    let bsd = unsafe { info.assume_init() };
    let boot_identity = current_boot_identity_os()?;
    let start_identity = StartIdentity::new(format!(
        "macos-pbi:{pid}:{}.{:06}",
        bsd.pbi_start_tvsec, bsd.pbi_start_tvusec
    ))?;

    Ok((
        OsProcessIdentity {
            pid,
            pgid: bsd.pbi_pgid,
            owner_uid: bsd.pbi_uid,
            boot_identity,
            start_identity,
            backend: IdentityBackend::MacosProcPidinfo,
        },
        bsd.pbi_status == 5,
    ))
}

#[cfg(target_os = "linux")]
fn current_boot_identity_os() -> Result<BootIdentity, PlatformError> {
    if let Ok(raw) = std::fs::read_to_string("/proc/sys/kernel/random/boot_id") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return BootIdentity::new(format!("linux-bootid:{trimmed}"));
        }
    }
    let stat = std::fs::read_to_string("/proc/stat")?;
    for line in stat.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return BootIdentity::new(format!("linux-btime:{trimmed}"));
            }
        }
    }
    Err(PlatformError::OsCall {
        op: "read(/proc/sys/kernel/random/boot_id)",
        source: std::io::Error::from(std::io::ErrorKind::NotFound),
    })
}

#[cfg(target_os = "linux")]
fn inspect_process_identity_and_state_os(
    pid: u32,
) -> Result<(OsProcessIdentity, bool), PlatformError> {
    use std::os::unix::fs::MetadataExt;

    let proc_dir = format!("/proc/{pid}");
    let stat_path = format!("{proc_dir}/stat");
    let stat_content = match std::fs::read_to_string(&stat_path) {
        Ok(content) => content,
        Err(e) if is_linux_proc_missing(&e) => {
            return Err(PlatformError::ProcessNotFound { pid });
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(PlatformError::PermissionDenied {
                context: format!("read({stat_path})"),
            });
        }
        Err(e) => return Err(PlatformError::Io(e)),
    };

    let (process_group_id, start_ticks) = parse_linux_proc_stat(&stat_content, pid)?;
    let proc_meta = match std::fs::metadata(&proc_dir) {
        Ok(meta) => meta,
        Err(e) if is_linux_proc_missing(&e) => {
            return Err(PlatformError::ProcessNotFound { pid });
        }
        Err(e) => return Err(PlatformError::Io(e)),
    };

    let boot_identity = current_boot_identity_os()?;
    let start_identity = StartIdentity::new(format!("linux-proc:{pid}:{start_ticks}"))?;

    let terminated = stat_content
        .rsplit_once(')')
        .and_then(|(_, tail)| tail.split_whitespace().next())
        .is_some_and(|state| matches!(state, "Z" | "X"));
    Ok((
        OsProcessIdentity {
            pid,
            pgid: process_group_id,
            owner_uid: proc_meta.uid(),
            boot_identity,
            start_identity,
            backend: IdentityBackend::LinuxProcfs,
        },
        terminated,
    ))
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_proc_stat(stat_content: &str, pid: u32) -> Result<(u32, u64), PlatformError> {
    // Le nom du processus (`comm`, champ 2) est entouré de `(...)` et peut contenir espaces et `)`.
    let Some(close_paren) = stat_content.rfind(')') else {
        return Err(PlatformError::OsCall {
            op: "parse(/proc/<pid>/stat)",
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("Format /proc/{pid}/stat invalide"),
            ),
        });
    };
    let after = stat_content
        .get(close_paren + 1..)
        .ok_or_else(|| PlatformError::OsCall {
            op: "parse(/proc/<pid>/stat)",
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("Troncature /proc/{pid}/stat"),
            ),
        })?;
    let mut fields = after.split_ascii_whitespace();
    // Index après ')': 0=state, 1=ppid, 2=pgrp (champ 5 global), ..., 19=starttime (champ 22 global).
    let pgrp_str = fields.nth(2).ok_or_else(|| PlatformError::OsCall {
        op: "parse(/proc/<pid>/stat, pgrp)",
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, "pgrp manquant"),
    })?;
    let process_group_id = pgrp_str.parse::<u32>().map_err(|_| PlatformError::OsCall {
        op: "parse(/proc/<pid>/stat, pgrp)",
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, "pgrp non numérique"),
    })?;
    let starttime_str = fields.nth(16).ok_or_else(|| PlatformError::OsCall {
        op: "parse(/proc/<pid>/stat, starttime)",
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, "starttime manquant"),
    })?;
    let starttime = starttime_str
        .parse::<u64>()
        .map_err(|_| PlatformError::OsCall {
            op: "parse(/proc/<pid>/stat, starttime)",
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, "starttime non numérique"),
        })?;
    Ok((process_group_id, starttime))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn current_boot_identity_os() -> Result<BootIdentity, PlatformError> {
    Err(PlatformError::OsCall {
        op: "boot_identity_unsupported_os",
        source: std::io::Error::from(std::io::ErrorKind::Unsupported),
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn inspect_process_identity_os(_pid: u32) -> Result<OsProcessIdentity, PlatformError> {
    Err(PlatformError::OsCall {
        op: "process_identity_unsupported_os",
        source: std::io::Error::from(std::io::ErrorKind::Unsupported),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        BootIdentity, StartIdentity, current_process_identity, inspect_process_executable,
        inspect_process_identity, parse_linux_proc_stat, verify_process_termination,
    };

    #[test]
    fn linux_proc_stat_handles_parens_and_spaces_in_comm() {
        let sample = "4210 (my ) weird (proc)) S 100 4200 100 0 -1 4194304 10 0 0 0 0 0 0 0 20 0 1 0 987654321 12345 67";
        let (pgid, starttime) = parse_linux_proc_stat(sample, 4210).unwrap();
        assert_eq!(pgid, 4200);
        assert_eq!(starttime, 987_654_321);
    }

    #[test]
    fn t_q09_inspect_process_executable_matches_current_exe_and_rejects_mismatch() {
        let identity = current_process_identity().expect("current process identity");
        let observed_exe =
            inspect_process_executable(&identity).expect("canonical process executable");
        let expected_exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .expect("canonical current_exe");
        assert_eq!(observed_exe, expected_exe);

        let mut wrong = identity.clone();
        wrong.start_identity = StartIdentity::new("wrong-start-identity").expect("valid");
        assert!(inspect_process_executable(&wrong).is_err());

        let mut dead = identity;
        dead.boot_identity = BootIdentity::new("wrong-boot-identity").expect("valid");
        assert!(inspect_process_executable(&dead).is_err());
    }
    #[test]
    fn termination_observation_distinguishes_live_and_unreaped_owned_process() {
        struct Owned(std::process::Child);
        impl Drop for Owned {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut child = Owned(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let identity = inspect_process_identity(child.0.id()).unwrap();
        assert!(!verify_process_termination(&identity).unwrap());
        let mut changed_group = identity.clone();
        changed_group.pgid = identity.pgid.wrapping_add(1);
        assert!(
            !verify_process_termination(&changed_group).unwrap(),
            "PGID change does not prove process exit"
        );
        let mut changed_owner = identity.clone();
        changed_owner.owner_uid = identity.owner_uid.wrapping_add(1);
        assert!(
            !verify_process_termination(&changed_owner).unwrap(),
            "a UID mismatch does not prove physical termination"
        );
        child.0.kill().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !verify_process_termination(&identity).unwrap() {
            assert!(
                std::time::Instant::now() < deadline,
                "owned process did not terminate"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // The observation did not reap or alter the owned handle.
        child.0.wait().unwrap();
        assert!(verify_process_termination(&identity).unwrap());
    }
}
