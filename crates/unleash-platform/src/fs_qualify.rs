// SPDX-License-Identifier: Apache-2.0
//! Qualification du système de fichiers local pour la racine de données et `SQLite` (`REQ-CORE-001`).
//!
//! Un emplacement réseau (`NFS`, `SMB/CIFS`, `AFP`, `WebDAV`, `9p`, `FUSE`, systèmes distribués)
//! ne satisfait pas les hypothèses de verrouillage et de durabilité atomique de `SQLite` en mode WAL.
//! La qualification s'exécute avant toute création de répertoire, verrou ou ouverture RW de la base.

use std::fs;
use std::path::{Path, PathBuf};

use crate::errors::PlatformError;

// Magics Linux (`/usr/include/linux/magic.h`).
#[cfg(any(target_os = "linux", test))]
const EXT2_3_4_SUPER_MAGIC: u64 = 0xEF53;
#[cfg(any(target_os = "linux", test))]
const TMPFS_MAGIC: u64 = 0x0102_1994;
#[cfg(any(target_os = "linux", test))]
const RAMFS_MAGIC: u64 = 0x8584_58F6;
#[cfg(any(target_os = "linux", test))]
const OVERLAYFS_SUPER_MAGIC: u64 = 0x794C_7630;
#[cfg(any(target_os = "linux", test))]
const XFS_SUPER_MAGIC: u64 = 0x5846_5342;
#[cfg(any(target_os = "linux", test))]
const BTRFS_SUPER_MAGIC: u64 = 0x9123_683E;
#[cfg(any(target_os = "linux", test))]
const F2FS_SUPER_MAGIC: u64 = 0xF2F5_2010;
#[cfg(any(target_os = "linux", test))]
const ZFS_SUPER_MAGIC: u64 = 0x2FC1_2FC1;
#[cfg(any(target_os = "linux", test))]
const BCACHEFS_SUPER_MAGIC: u64 = 0xCA45_1A4E;
#[cfg(any(target_os = "linux", test))]
const EROFS_SUPER_MAGIC: u64 = 0xE0F5_E1E2;

#[cfg(any(target_os = "linux", test))]
const NFS_SUPER_MAGIC: u64 = 0x6969;
#[cfg(any(target_os = "linux", test))]
const SMB_SUPER_MAGIC: u64 = 0x517B;
#[cfg(any(target_os = "linux", test))]
const CIFS_SUPER_MAGIC: u64 = 0xFF53_4D42;
#[cfg(any(target_os = "linux", test))]
const SMB2_SUPER_MAGIC: u64 = 0xFE53_4D42;
#[cfg(any(target_os = "linux", test))]
const V9FS_MAGIC: u64 = 0x0102_1997;
#[cfg(any(target_os = "linux", test))]
const FUSE_SUPER_MAGIC: u64 = 0x6573_5546;
#[cfg(any(target_os = "linux", test))]
const FUSE_CTL_MAGIC: u64 = 0x6573_5543;
#[cfg(any(target_os = "linux", test))]
const AFS_SUPER_MAGIC: u64 = 0x5346_414F;
#[cfg(any(target_os = "linux", test))]
const AFS_FS_MAGIC: u64 = 0x6B41_4653;
#[cfg(any(target_os = "linux", test))]
const CEPH_SUPER_MAGIC: u64 = 0x00C3_6400;
#[cfg(any(target_os = "linux", test))]
const LUSTRE_SUPER_MAGIC: u64 = 0x0BD0_0BD0;
#[cfg(any(target_os = "linux", test))]
const CODA_SUPER_MAGIC: u64 = 0x7375_7245;
#[cfg(any(target_os = "linux", test))]
const NCP_SUPER_MAGIC: u64 = 0x564C;
#[cfg(any(target_os = "linux", test))]
const GPFS_SUPER_MAGIC: u64 = 0x4750_4653;

#[cfg(target_os = "macos")]
const MACOS_MNT_LOCAL: u32 = 0x0000_1000;

/// Métadonnées observées pour le point de montage hébergeant un chemin cible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountInfo {
    /// Type normalisé du système de fichiers (`ext4`, `apfs`, `tmpfs`, `overlay`, `smbfs`, `nfs`, etc.).
    pub filesystem_type: String,
    /// Point de montage observé pour le chemin cible ou son plus proche ancêtre existant.
    pub mount_point: PathBuf,
    /// `true` uniquement si le système de fichiers est qualifié comme volume local fiable.
    pub is_local: bool,
    /// Motif additionnel lorsque le montage est rejeté.
    pub detail: Option<String>,
}

/// Port injectable inspectant les caractéristiques de montage d'un chemin local ou simulé.
pub trait FilesystemQualifier: Send + Sync {
    /// Inspecte le montage hébergeant `path` (ou son plus proche ancêtre existant) sans créer de dossier.
    ///
    /// # Errors
    /// Retourne [`PlatformError`] si le chemin est invalide ou si l'inspection OS échoue.
    fn inspect_mount(&self, path: &Path) -> Result<MountInfo, PlatformError>;
}

/// Adaptateur OS qualifiant réellement le montage local (`statfs` macOS / Linux + `mountinfo`).
#[derive(Debug, Default, Clone, Copy)]
pub struct OsFilesystemQualifier;

impl FilesystemQualifier for OsFilesystemQualifier {
    fn inspect_mount(&self, path: &Path) -> Result<MountInfo, PlatformError> {
        let existing = resolve_deepest_existing_canonical_path(path)?;
        inspect_os_mount(&existing)
    }
}

/// Adaptateur déterministe de test simulant un montage local ou réseau sans montage réel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimulatedFilesystemQualifier {
    info: MountInfo,
}

impl SimulatedFilesystemQualifier {
    /// Construit un simulateur acceptant un système de fichiers local.
    #[must_use]
    pub fn local(filesystem_type: impl Into<String>, mount_point: impl Into<PathBuf>) -> Self {
        Self {
            info: MountInfo {
                filesystem_type: filesystem_type.into(),
                mount_point: mount_point.into(),
                is_local: true,
                detail: None,
            },
        }
    }

    /// Construit un simulateur rejetant un système de fichiers réseau ou non qualifié.
    #[must_use]
    pub fn network(filesystem_type: impl Into<String>, mount_point: impl Into<PathBuf>) -> Self {
        let fs_type = filesystem_type.into();
        Self {
            info: MountInfo {
                detail: Some(format!(
                    "montage réseau ou synchronisé simulé ('{fs_type}')"
                )),
                filesystem_type: fs_type,
                mount_point: mount_point.into(),
                is_local: false,
            },
        }
    }
}

impl FilesystemQualifier for SimulatedFilesystemQualifier {
    fn inspect_mount(&self, path: &Path) -> Result<MountInfo, PlatformError> {
        if path.as_os_str().is_empty() {
            return Err(PlatformError::InvalidPath {
                path: String::new(),
                reason: String::from("chemin vide interdit"),
            });
        }
        Ok(self.info.clone())
    }
}

/// Qualifie `path` via [`OsFilesystemQualifier`] avant toute création de fichier/base RW.
///
/// # Errors
/// Retourne [`PlatformError::InvalidPath`] si le volume est réseau, FUSE ou non qualifié,
/// ou [`PlatformError::OsCall`] si l'inspection système échoue.
pub fn qualify_local_filesystem(path: &Path) -> Result<MountInfo, PlatformError> {
    qualify_local_filesystem_with(path, &OsFilesystemQualifier)
}

/// Qualifie `path` via un port [`FilesystemQualifier`] injectable (fail-closed si `!info.is_local`).
///
/// # Errors
/// Retourne [`PlatformError::InvalidPath`] si `!info.is_local`, ou propage l'erreur du port.
pub fn qualify_local_filesystem_with(
    path: &Path,
    qualifier: &dyn FilesystemQualifier,
) -> Result<MountInfo, PlatformError> {
    let info = qualifier.inspect_mount(path)?;
    if !info.is_local {
        let extra = info
            .detail
            .as_deref()
            .map(|d| format!(" ({d})"))
            .unwrap_or_default();
        return Err(PlatformError::InvalidPath {
            path: path.display().to_string(),
            reason: format!(
                "système de fichiers non local ou non qualifié ('{}', point de montage '{}'){extra} ; \
                 SQLite requiert un volume local",
                info.filesystem_type,
                info.mount_point.display()
            ),
        });
    }
    Ok(info)
}

fn resolve_deepest_existing_canonical_path(path: &Path) -> Result<PathBuf, PlatformError> {
    if path.as_os_str().is_empty() {
        return Err(PlatformError::InvalidPath {
            path: String::new(),
            reason: String::from("chemin vide"),
        });
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    for candidate in abs.ancestors() {
        if fs::symlink_metadata(candidate).is_ok() {
            return fs::canonicalize(candidate).map_err(|err| PlatformError::InvalidPath {
                path: path.display().to_string(),
                reason: format!(
                    "ancêtre existant '{}' illisible : {err}",
                    candidate.display()
                ),
            });
        }
    }
    Err(PlatformError::InvalidPath {
        path: path.display().to_string(),
        reason: String::from("aucun ancêtre existant trouvé pour la qualification du montage"),
    })
}

fn is_rejected_fs_name(raw_name: &str) -> bool {
    let norm = raw_name.trim().to_ascii_lowercase();
    matches!(
        norm.as_str(),
        "nfs"
            | "nfs4"
            | "smbfs"
            | "cifs"
            | "smb2"
            | "smb3"
            | "afpfs"
            | "webdav"
            | "webdavfs"
            | "davfs2"
            | "9p"
            | "v9fs"
            | "ceph"
            | "lustre"
            | "glusterfs"
            | "sshfs"
            | "ftpfs"
            | "afs"
            | "coda"
            | "ncpfs"
            | "gpfs"
            | "fuse"
            | "fuseblk"
            | "fusectl"
            | "macfuse"
            | "osxfuse"
            | "fuse-t"
            | "autofs"
            | "virtiofs"
            | "hgfs"
            | "vboxsf"
    ) || norm.starts_with("fuse.")
        || norm.starts_with("nfs")
}

#[cfg(any(target_os = "macos", test))]
fn is_accepted_macos_fs_name(raw_name: &str) -> bool {
    let norm = raw_name.trim().to_ascii_lowercase();
    matches!(norm.as_str(), "apfs" | "hfs" | "zfs" | "tmpfs" | "ufs")
}

#[cfg(any(target_os = "linux", test))]
fn linux_magic_name(magic: u64) -> Option<(&'static str, bool)> {
    match magic {
        EXT2_3_4_SUPER_MAGIC => Some(("ext4", true)),
        TMPFS_MAGIC => Some(("tmpfs", true)),
        RAMFS_MAGIC => Some(("ramfs", true)),
        OVERLAYFS_SUPER_MAGIC => Some(("overlay", true)),
        XFS_SUPER_MAGIC => Some(("xfs", true)),
        BTRFS_SUPER_MAGIC => Some(("btrfs", true)),
        F2FS_SUPER_MAGIC => Some(("f2fs", true)),
        ZFS_SUPER_MAGIC => Some(("zfs", true)),
        BCACHEFS_SUPER_MAGIC => Some(("bcachefs", true)),
        EROFS_SUPER_MAGIC => Some(("erofs", true)),
        NFS_SUPER_MAGIC => Some(("nfs", false)),
        SMB_SUPER_MAGIC => Some(("smbfs", false)),
        CIFS_SUPER_MAGIC => Some(("cifs", false)),
        SMB2_SUPER_MAGIC => Some(("smb2", false)),
        V9FS_MAGIC => Some(("9p", false)),
        FUSE_SUPER_MAGIC => Some(("fuse", false)),
        FUSE_CTL_MAGIC => Some(("fusectl", false)),
        AFS_SUPER_MAGIC | AFS_FS_MAGIC => Some(("afs", false)),
        CEPH_SUPER_MAGIC => Some(("ceph", false)),
        LUSTRE_SUPER_MAGIC => Some(("lustre", false)),
        CODA_SUPER_MAGIC => Some(("coda", false)),
        NCP_SUPER_MAGIC => Some(("ncpfs", false)),
        GPFS_SUPER_MAGIC => Some(("gpfs", false)),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", test))]
fn classify_linux_mount(
    magic: u64,
    mountinfo_fs_type: Option<&str>,
    mount_point: PathBuf,
) -> MountInfo {
    if let Some(mi_type) = mountinfo_fs_type {
        let norm = mi_type.trim().to_ascii_lowercase();
        if is_rejected_fs_name(&norm) {
            return MountInfo {
                filesystem_type: norm,
                mount_point,
                is_local: false,
                detail: Some(String::from("montage réseau ou FUSE détecté via mountinfo")),
            };
        }
    }

    match linux_magic_name(magic) {
        Some((label, true)) => {
            let fs_name = mountinfo_fs_type
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| String::from(label));
            MountInfo {
                filesystem_type: fs_name,
                mount_point,
                is_local: true,
                detail: None,
            }
        }
        Some((label, false)) => MountInfo {
            filesystem_type: String::from(label),
            mount_point,
            is_local: false,
            detail: Some(format!(
                "système de fichiers réseau ou FUSE '{label}' interdit"
            )),
        },
        None => MountInfo {
            filesystem_type: mountinfo_fs_type
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("unknown(0x{magic:x})")),
            mount_point,
            is_local: false,
            detail: Some(format!(
                "type statfs Linux non reconnu (0x{magic:x}) ; refusé par défaut"
            )),
        },
    }
}

#[cfg(any(target_os = "macos", test))]
fn classify_macos_mount(
    fs_type_raw: &str,
    mnt_local_flag: bool,
    mount_point: PathBuf,
) -> MountInfo {
    let norm = fs_type_raw.trim().to_ascii_lowercase();
    let display_type = if norm.is_empty() {
        String::from("unknown")
    } else {
        norm.clone()
    };
    if !mnt_local_flag {
        return MountInfo {
            filesystem_type: display_type,
            mount_point,
            is_local: false,
            detail: Some(String::from("indicateur MNT_LOCAL absent")),
        };
    }
    if is_rejected_fs_name(&norm) {
        return MountInfo {
            filesystem_type: display_type,
            mount_point,
            is_local: false,
            detail: Some(String::from("système de fichiers réseau ou FUSE interdit")),
        };
    }
    if !is_accepted_macos_fs_name(&norm) {
        return MountInfo {
            filesystem_type: display_type,
            mount_point,
            is_local: false,
            detail: Some(String::from(
                "système de fichiers macOS absent de la liste locale qualifiée",
            )),
        };
    }
    MountInfo {
        filesystem_type: display_type,
        mount_point,
        is_local: true,
        detail: None,
    }
}

#[cfg(any(target_os = "linux", test))]
fn unescape_mountinfo_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut idx = 0_usize;
    while let Some(&b) = bytes.get(idx) {
        if b == b'\\'
            && let Some(esc) = bytes.get(idx + 1..idx + 4)
        {
            let replaced = match esc {
                b"040" => Some(' '),
                b"011" => Some('\t'),
                b"012" => Some('\n'),
                b"134" => Some('\\'),
                _ => None,
            };
            if let Some(ch) = replaced {
                out.push(ch);
                idx += 4;
                continue;
            }
        }
        if let Some(ch) = raw.get(idx..).and_then(|s| s.chars().next()) {
            out.push(ch);
            idx += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

#[cfg(any(target_os = "linux", test))]
fn find_mountinfo_match(content: &str, canonical_path: &Path) -> Option<(PathBuf, String)> {
    let mut best: Option<(usize, PathBuf, String)> = None;
    for line in content.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let mut left_cols = left.split_whitespace();
        let Some(raw_mount_point) = left_cols.nth(4) else {
            continue;
        };
        let Some(fs_type) = right.split_whitespace().next() else {
            continue;
        };
        let mount_point = PathBuf::from(unescape_mountinfo_field(raw_mount_point));
        if canonical_path.starts_with(&mount_point) {
            let len = mount_point.as_os_str().len();
            if best
                .as_ref()
                .is_none_or(|(best_len, _, _)| len >= *best_len)
            {
                best = Some((len, mount_point, fs_type.to_owned()));
            }
        }
    }
    best.map(|(_, mp, fs)| (mp, fs))
}

#[cfg(target_os = "linux")]
fn inspect_os_mount(canonical_existing: &Path) -> Result<MountInfo, PlatformError> {
    let stat = rustix::fs::statfs(canonical_existing).map_err(|err| PlatformError::OsCall {
        op: "statfs",
        source: std::io::Error::from_raw_os_error(err.raw_os_error()),
    })?;
    let magic_hex = format!("{:x}", stat.f_type);
    let magic = u64::from_str_radix(&magic_hex, 16).unwrap_or(0);
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")
        .ok()
        .and_then(|content| find_mountinfo_match(&content, canonical_existing));
    let (mount_point, fs_type_opt) = match mountinfo {
        Some((mp, fs)) => (mp, Some(fs)),
        None => (PathBuf::from("/"), None),
    };
    Ok(classify_linux_mount(
        magic,
        fs_type_opt.as_deref(),
        mount_point,
    ))
}

#[cfg(target_os = "macos")]
fn c_char_slice_to_string(chars: &[std::ffi::c_char]) -> String {
    let mut bytes = Vec::with_capacity(chars.len());
    for &ch in chars {
        let b = u8::from_ne_bytes(ch.to_ne_bytes());
        if b == 0 {
            break;
        }
        bytes.push(b);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(target_os = "macos")]
fn inspect_os_mount(canonical_existing: &Path) -> Result<MountInfo, PlatformError> {
    let stat = rustix::fs::statfs(canonical_existing).map_err(|err| PlatformError::OsCall {
        op: "statfs",
        source: std::io::Error::from_raw_os_error(err.raw_os_error()),
    })?;
    let fs_type = c_char_slice_to_string(&stat.f_fstypename);
    let mount_point = PathBuf::from(c_char_slice_to_string(&stat.f_mntonname));
    let mnt_local = (stat.f_flags & MACOS_MNT_LOCAL) != 0;
    Ok(classify_macos_mount(&fs_type, mnt_local, mount_point))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn inspect_os_mount(_canonical_existing: &Path) -> Result<MountInfo, PlatformError> {
    Ok(MountInfo {
        filesystem_type: String::from("unsupported-os"),
        mount_point: PathBuf::from("/"),
        is_local: false,
        detail: Some(String::from(
            "qualification montage non implémentée sur cet OS",
        )),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use unleash_testkit::local_test_dir;

    #[test]
    fn linux_local_and_network_magics_are_classified_strictly() {
        for (magic, expected_label) in [
            (EXT2_3_4_SUPER_MAGIC, "ext4"),
            (TMPFS_MAGIC, "tmpfs"),
            (OVERLAYFS_SUPER_MAGIC, "overlay"),
            (XFS_SUPER_MAGIC, "xfs"),
            (BTRFS_SUPER_MAGIC, "btrfs"),
            (ZFS_SUPER_MAGIC, "zfs"),
        ] {
            let info = classify_linux_mount(magic, Some(expected_label), PathBuf::from("/tmp"));
            assert!(info.is_local, "{expected_label} doit être accepté");
            assert_eq!(info.filesystem_type, expected_label);
        }

        for magic in [
            NFS_SUPER_MAGIC,
            SMB_SUPER_MAGIC,
            CIFS_SUPER_MAGIC,
            SMB2_SUPER_MAGIC,
            V9FS_MAGIC,
            FUSE_SUPER_MAGIC,
            AFS_SUPER_MAGIC,
            AFS_FS_MAGIC,
            CEPH_SUPER_MAGIC,
            LUSTRE_SUPER_MAGIC,
            CODA_SUPER_MAGIC,
            NCP_SUPER_MAGIC,
            GPFS_SUPER_MAGIC,
            0xDEAD_BEEF,
        ] {
            let info = classify_linux_mount(magic, None, PathBuf::from("/mnt/share"));
            assert!(
                !info.is_local,
                "magic 0x{magic:x} ({}) doit être refusé",
                info.filesystem_type
            );
        }
    }

    #[test]
    fn linux_mountinfo_longest_prefix_overrides_network_or_fuse_types() {
        let mountinfo = "\
200 148 0:52 / / rw,relatime - overlay overlay rw
215 200 0:43 / /mnt/smb\\040share rw,relatime - cifs //nas/share rw
216 200 0:44 / /mnt/ssh rw,relatime - fuse.sshfs user@host:/data rw
";
        let matched_smb =
            find_mountinfo_match(mountinfo, Path::new("/mnt/smb share/nested/data")).unwrap();
        assert_eq!(matched_smb.0, PathBuf::from("/mnt/smb share"));
        assert_eq!(matched_smb.1, "cifs");
        assert!(
            !classify_linux_mount(EXT2_3_4_SUPER_MAGIC, Some(&matched_smb.1), matched_smb.0)
                .is_local
        );

        let matched_ssh = find_mountinfo_match(mountinfo, Path::new("/mnt/ssh/db")).unwrap();
        assert_eq!(matched_ssh.1, "fuse.sshfs");
        assert!(
            !classify_linux_mount(OVERLAYFS_SUPER_MAGIC, Some(&matched_ssh.1), matched_ssh.0)
                .is_local
        );
    }

    #[test]
    fn macos_mount_requires_both_mnt_local_flag_and_qualified_fs_type() {
        for fs_name in ["apfs", "hfs", "zfs", "tmpfs", "ufs"] {
            assert!(
                classify_macos_mount(fs_name, true, PathBuf::from("/")).is_local,
                "{fs_name} avec MNT_LOCAL doit être accepté"
            );
            assert!(
                !classify_macos_mount(fs_name, false, PathBuf::from("/")).is_local,
                "{fs_name} sans MNT_LOCAL doit être refusé"
            );
        }

        for rejected in [
            "nfs",
            "nfs4",
            "smbfs",
            "cifs",
            "smb2",
            "smb3",
            "afpfs",
            "webdav",
            "9p",
            "ceph",
            "lustre",
            "glusterfs",
            "sshfs",
            "ftpfs",
            "macfuse",
            "osxfuse",
            "fuse",
            "fuse-t",
        ] {
            assert!(!classify_macos_mount(rejected, false, PathBuf::from("/Volumes/net")).is_local);
            assert!(
                !classify_macos_mount(rejected, true, PathBuf::from("/Volumes/net")).is_local,
                "{rejected} doit être refusé même si MNT_LOCAL est levé"
            );
        }
    }

    #[test]
    fn os_qualifier_accepts_nonexistent_child_under_local_dir_without_creating_it() {
        let holder = local_test_dir("fs-qualify-local").unwrap();
        let target = holder.path().join("uncreated").join("nested").join("data");
        assert!(!holder.path().join("uncreated").exists());

        let info = qualify_local_filesystem(&target).unwrap();
        assert!(info.is_local);
        assert!(
            !holder.path().join("uncreated").exists(),
            "La qualification ne doit créer aucun répertoire"
        );
    }

    #[test]
    fn simulated_network_qualifier_rejects_with_actionable_error() {
        let holder = local_test_dir("fs-qualify-net").unwrap();
        let target = holder.path().join("never-created");
        let net = SimulatedFilesystemQualifier::network("smbfs", "/Volumes/share");
        let err = qualify_local_filesystem_with(&target, &net).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("smbfs"));
        assert!(!target.exists());
    }
}
