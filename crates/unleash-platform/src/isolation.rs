// SPDX-License-Identifier: Apache-2.0
//! Génération déterministe et vérifiable des profils d'isolation stricte OS (`Q-05`, `REQ-SEC-001`,
//! `REQ-SEC-005`) et prévol réel des backends `sandbox-exec` (macOS) et `bwrap` (Linux).
//!
//! - **macOS (`macos-seatbelt`)** : génère un profil `SBPL` v1 déterministe (sans lire `$HOME` ni
//!   variables d'environnement), refusant l'écriture hors des racines assignées, refusant la lecture
//!   de `data_root`, `socket_dir`, `profile_output_dir`, trousseaux OS, credentials déclarés,
//!   `.claude/` et arborescences sensibles de `$HOME`, et imposant `(deny network*)` avec
//!   exceptions loopback bornées au proxy d'egress et aux ports de contrôle déclarés.
//! - **Linux (`linux-bubblewrap`)** : construit un plan `bwrap` avec `--unshare-all`,
//!   `--unshare-net`, `--ro-bind / /`, masquage des chemins protégés par `--tmpfs` /
//!   `--ro-bind /dev/null`, `--clearenv`, pont de proxy d'egress contrôlé et filtre `seccomp` BPF
//!   déterministe écrit en Rust pur sans `unsafe`.
//! - **Prévol réel (`probe_host_isolation`)** : vérifie par exécution réelle que la primitive OS
//!   fonctionne et retourne explicitement [`StrictIsolationError::StrictIsolationUnavailable`] sans
//!   jamais produire de faux positif ni effectuer de repli silencieux.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::net::SocketAddr;
#[cfg(unix)]
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use unleash_domain::Sha256Digest;

use crate::paths::CLAUDE_DIR_NAME;

/// Chemin système par défaut de `sandbox-exec` sur macOS.
pub const DEFAULT_MACOS_SANDBOX_EXEC_PATH: &str = "/usr/bin/sandbox-exec";

/// Chemin système par défaut de `bubblewrap` (`bwrap`) sur Linux.
pub const DEFAULT_LINUX_BWRAP_PATH: &str = "/usr/bin/bwrap";

/// Répertoire monté à l'intérieur du conteneur `bwrap` pour le pont du proxy d'egress.
pub const CONTAINER_EGRESS_BRIDGE_DIR: &str = "/run/unleash/egress";

/// Chemin du socket du pont proxy d'egress exposé à l'intérieur du conteneur `bwrap`.
pub const CONTAINER_EGRESS_BRIDGE_SOCKET: &str = "/run/unleash/egress/proxy.sock";

const MINIMAL_SEATBELT_PREFLIGHT_PROFILE: &str = "(version 1)\n(allow default)\n(deny network*)\n";

const HOME_SENSITIVE_SUBPATHS: [&str; 36] = [
    ".claude",
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".docker",
    ".netrc",
    ".npmrc",
    ".git-credentials",
    ".pypirc",
    ".config",
    ".local/share",
    ".local/state",
    "Library/Keychains",
    "Library/Application Support/Unleash",
    "Library/Cookies",
    "Library/Accounts",
    ".cargo/credentials.toml",
    ".cargo/credentials",
    ".vault-token",
    ".azure",
    ".terraform.d",
    ".pgpass",
    ".my.cnf",
    ".bash_history",
    ".zsh_history",
    ".m2/settings.xml",
    ".gradle/gradle.properties",
    ".yarnrc.yml",
    ".oci",
    ".password-store",
    ".gem/credentials",
    ".s3cfg",
    ".boto",
    ".databrickscfg",
    ".Xauthority",
];

const BROWSER_SENSITIVE_HOME_SUBPATHS: [&str; 6] = [
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/Chromium",
    "Library/Safari",
    ".mozilla",
    ".config/chromium",
    ".config/google-chrome",
];

/// Profil d'isolation appliqué en mode strict (`Q-05` / `security-boundaries.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationProfileKind {
    /// Commande, build, test ou terminal interactif borné au worktree/racine assignée (zéro `network-bind`/`network-inbound`).
    WorkspaceCommand,
    /// Service local géré sous `StrictServiceV1` : mêmes frontières fichiers/`$HOME`/`.claude/` que
    /// `WorkspaceCommand`, avec écoute loopback locale (`network-bind`/`network-inbound` sur `localhost:*`)
    /// et zéro sortie `network-outbound` hors proxy d'egress déclaré.
    LocalManagedService,
    /// Profil dédié au moteur navigateur (`BrowserPort`), incluant ports loopback de contrôle.
    BrowserEngine,
}

/// Spécification des frontières à imposer en mode `strict` (`Q-05`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrictIsolationSpec {
    /// Profil demandé (`WorkspaceCommand`, `LocalManagedService` ou `BrowserEngine`).
    pub profile_kind: IsolationProfileKind,
    /// Racines autorisées en écriture (worktree/racine assignée, tmp dédié, cache outil géré).
    pub assigned_write_roots: Vec<PathBuf>,
    /// Racine des données Unleash (`data_root`), strictement interdite hors worktree explicite.
    pub data_root: PathBuf,
    /// Répertoire privé des sockets/verrous d'Unleash, strictement interdit en lecture/écriture.
    pub socket_dir: PathBuf,
    /// Chemins de trousseaux OS interdits en lecture.
    pub keychain_paths: Vec<PathBuf>,
    /// Chemins de credentials déclarés (ex. `~/.ssh`, `~/.aws`) interdits en lecture.
    pub declared_credential_paths: Vec<PathBuf>,
    /// Adresse loopback du proxy d'egress local autorisé (`None` = toute sortie réseau refusée).
    pub egress_proxy_addr: Option<SocketAddr>,
    /// Ports loopback de contrôle supplémentaires autorisés uniquement pour `BrowserEngine`.
    pub extra_loopback_control_ports: Vec<u16>,
    /// Répertoire privé `0700` du host où déposer le profil généré (`0600`) hors des racines d'écriture enfant.
    pub profile_output_dir: PathBuf,
}

/// Erreur typée de construction de profil ou de prévol d'isolation stricte (`Q-05`).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum StrictIsolationError {
    /// La primitive d'isolation OS requise est absente ou a échoué au prévol réel (`Q-05`).
    #[error("Isolation stricte '{backend}' indisponible : {reason} ({remediation})")]
    StrictIsolationUnavailable {
        /// Nom du backend (`macos-seatbelt`, `linux-bubblewrap` ou `unsupported-os`).
        backend: String,
        /// Cause technique observée (jamais de faux positif).
        reason: String,
        /// `true` si le binaire backend manque, `false` si le prévol OS a échoué.
        backend_missing: bool,
        /// Remédiation explicite pour l'utilisateur.
        remediation: String,
    },
    /// Obligation d'isolation invalide ou impossible à représenter de façon sûre.
    #[error("Obligation d'isolation '{backend}' non imposable : {reason} ({remediation})")]
    ObligationUnenforceable {
        /// Nom du backend concerné.
        backend: String,
        /// Motif exact du rejet.
        reason: String,
        /// Remédiation explicite.
        remediation: String,
    },
}

/// Profil macOS Seatbelt `SBPL` v1 déterministe avec empreinte `SHA-256` et portées résolues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacOsSeatbeltProfile {
    /// Contenu `SBPL` v1 déterministe passé à `/usr/bin/sandbox-exec -f`.
    pub sbpl: String,
    /// Empreinte `SHA-256` exacte de `sbpl`.
    pub digest: Sha256Digest,
    /// Racines d'écriture autorisées (formes lexicales et canoniques).
    pub allowed_write_roots: Vec<PathBuf>,
    /// Chemins protégés explicitement refusés en lecture.
    pub denied_read_paths: Vec<PathBuf>,
    /// Ports loopback TCP/IP autorisés en sortie (`egress_proxy_addr` + contrôle navigateur).
    pub allowed_loopback_ports: Vec<u16>,
}

/// Architecture cible pour la génération du bytecode `seccomp-bpf` Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinuxSeccompArch {
    /// Architecture `x86_64` (`AUDIT_ARCH_X86_64`).
    X86_64,
    /// Architecture `aarch64` (`AUDIT_ARCH_AARCH64`).
    Aarch64,
}

impl LinuxSeccompArch {
    /// Sélectionne l'architecture correspondant à l'hôte de compilation courant.
    #[must_use]
    pub const fn for_host() -> Self {
        #[cfg(target_arch = "aarch64")]
        {
            Self::Aarch64
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            Self::X86_64
        }
    }

    const fn audit_arch(self) -> u32 {
        match self {
            Self::X86_64 => 0xC000_003E,
            Self::Aarch64 => 0xC000_00B7,
        }
    }

    const fn clone_syscall_nr(self) -> u32 {
        match self {
            Self::X86_64 => 56,
            Self::Aarch64 => 220,
        }
    }

    const fn blocked_syscall_table(self) -> &'static [(&'static str, u32)] {
        match self {
            Self::X86_64 => &[
                ("ptrace", 101),
                ("kexec_load", 246),
                ("kexec_file_load", 320),
                ("init_module", 175),
                ("finit_module", 313),
                ("delete_module", 176),
                ("mount", 165),
                ("umount2", 166),
                ("pivot_root", 155),
                ("iopl", 172),
                ("ioperm", 173),
                ("bpf", 321),
                ("userfaultfd", 323),
                ("perf_event_open", 298),
                ("name_to_handle_at", 303),
                ("open_by_handle_at", 304),
                ("unshare", 272),
                ("setns", 308),
                ("kcmp", 312),
                ("reboot", 169),
                ("swapon", 167),
                ("swapoff", 168),
                ("process_vm_readv", 310),
                ("process_vm_writev", 311),
                ("add_key", 248),
                ("request_key", 249),
                ("keyctl", 250),
                ("io_uring_setup", 425),
                ("io_uring_enter", 426),
                ("io_uring_register", 427),
                ("open_tree", 428),
                ("move_mount", 429),
                ("fsopen", 430),
                ("fsconfig", 431),
                ("fsmount", 432),
                ("fspick", 433),
                ("pidfd_getfd", 438),
                ("mount_setattr", 442),
            ],
            Self::Aarch64 => &[
                ("ptrace", 117),
                ("kexec_load", 104),
                ("kexec_file_load", 294),
                ("init_module", 105),
                ("finit_module", 273),
                ("delete_module", 106),
                ("mount", 40),
                ("umount2", 39),
                ("pivot_root", 41),
                ("bpf", 280),
                ("userfaultfd", 282),
                ("perf_event_open", 241),
                ("name_to_handle_at", 264),
                ("open_by_handle_at", 265),
                ("unshare", 97),
                ("setns", 268),
                ("kcmp", 272),
                ("reboot", 142),
                ("swapon", 224),
                ("swapoff", 225),
                ("process_vm_readv", 270),
                ("process_vm_writev", 271),
                ("add_key", 217),
                ("request_key", 218),
                ("keyctl", 219),
                ("io_uring_setup", 425),
                ("io_uring_enter", 426),
                ("io_uring_register", 427),
                ("open_tree", 428),
                ("move_mount", 429),
                ("fsopen", 430),
                ("fsconfig", 431),
                ("fsmount", 432),
                ("fspick", 433),
                ("pidfd_getfd", 438),
                ("mount_setattr", 442),
            ],
        }
    }
}

/// Filtre `seccomp-bpf` classique généré de manière déterministe en Rust pur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxSeccompFilter {
    /// Architecture ciblée par les numéros d'appels système et `AUDIT_ARCH`.
    pub arch: LinuxSeccompArch,
    /// Noms des appels système bloqués (`EPERM` ou `ENOSYS` pour `clone3`).
    pub blocked_syscalls: Vec<&'static str>,
    /// Instructions `struct sock_filter` encodées en octets (`[u16 code, u8 jt, u8 jf, u32 k]`).
    pub bpf_instructions: Vec<[u8; 8]>,
    /// Empreinte `SHA-256` du programme BPF généré.
    pub digest: Sha256Digest,
}

impl LinuxSeccompFilter {
    /// Construit le filtre `seccomp-bpf` déterministe pour `arch`.
    ///
    /// Bloque l'ABI `x32` sous `x86_64` (`nr >= 0x4000_0000` → `EPERM`), impose `AUDIT_ARCH`
    /// exact (`SECCOMP_RET_KILL_THREAD` sinon), force `clone3` en `ENOSYS` (repli glibc sur
    /// `clone`), filtre les bits d'espace de noms `CLONE_NEW*` de `clone(2)` (`args[0]` &
    /// `0x7E02_0000` → `EPERM`) et retourne `EPERM` sur tous les appels système dangereux du
    /// profil strict.
    ///
    /// # Errors
    /// Retourne [`StrictIsolationError::ObligationUnenforceable`] si la table d'appels système
    /// dépasse la capacité d'offset de saut relatif (`u8::MAX`).
    pub fn for_arch(arch: LinuxSeccompArch) -> Result<Self, StrictIsolationError> {
        const BPF_LD_W_ABS: u16 = 0x20;
        const BPF_ALU_AND_K: u16 = 0x54;
        const BPF_JMP_JEQ_K: u16 = 0x15;
        const BPF_JMP_JGE_K: u16 = 0x35;
        const BPF_RET_K: u16 = 0x06;
        const SECCOMP_RET_KILL_THREAD: u32 = 0x0000_0000;
        const SECCOMP_RET_ERRNO_EPERM: u32 = 0x0005_0001;
        const SECCOMP_RET_ERRNO_ENOSYS: u32 = 0x0005_0026;
        const SECCOMP_RET_ALLOW: u32 = 0x7FFF_0000;
        const X32_SYSCALL_BIT: u32 = 0x4000_0000;
        const SYS_CLONE3: u32 = 435;
        // CLONE_NEWNS|NEWCGROUP|NEWUTS|NEWIPC|NEWUSER|NEWPID|NEWNET (jamais 0x80 qui est CSIGNAL dans clone(2)).
        const CLONE_NEW_NAMESPACE_MASK: u32 = 0x7E02_0000;
        const SECCOMP_DATA_ARG0_LO_OFFSET: u32 = 16;

        const {
            assert!(
                LinuxSeccompArch::X86_64.blocked_syscall_table().len() <= (u8::MAX as usize) - 7
            );
            assert!(
                LinuxSeccompArch::Aarch64.blocked_syscall_table().len() <= (u8::MAX as usize) - 7
            );
        }

        let table = arch.blocked_syscall_table();
        let count = table.len();
        let mut insns = Vec::with_capacity(count + 13);
        insns.push(encode_sock_filter(BPF_LD_W_ABS, 0, 0, 4));
        insns.push(encode_sock_filter(BPF_JMP_JEQ_K, 1, 0, arch.audit_arch()));
        insns.push(encode_sock_filter(BPF_RET_K, 0, 0, SECCOMP_RET_KILL_THREAD));
        insns.push(encode_sock_filter(BPF_LD_W_ABS, 0, 0, 0));

        if arch == LinuxSeccompArch::X86_64 {
            let x32_jump = u8::try_from(count + 7).map_err(|_| {
                StrictIsolationError::ObligationUnenforceable {
                    backend: String::from("linux-bubblewrap"),
                    reason: String::from("table seccomp trop grande pour saut relatif BPF (x32)"),
                    remediation: String::from("Réduire le nombre de règles seccomp par bloc"),
                }
            })?;
            insns.push(encode_sock_filter(
                BPF_JMP_JGE_K,
                x32_jump,
                0,
                X32_SYSCALL_BIT,
            ));
        }

        let mut blocked_syscalls = Vec::with_capacity(count + 1);
        for (idx, &(name, nr)) in table.iter().enumerate() {
            let jump_to_deny = u8::try_from(count - idx + 6).map_err(|_| {
                StrictIsolationError::ObligationUnenforceable {
                    backend: String::from("linux-bubblewrap"),
                    reason: String::from("dépassement d'offset de saut relatif seccomp-bpf"),
                    remediation: String::from("Réduire le nombre de règles seccomp par bloc"),
                }
            })?;
            insns.push(encode_sock_filter(BPF_JMP_JEQ_K, jump_to_deny, 0, nr));
            blocked_syscalls.push(name);
        }
        blocked_syscalls.push("clone3");

        // T+0: clone3 -> T+5 (ENOSYS, repli propre glibc vers clone(2))
        insns.push(encode_sock_filter(BPF_JMP_JEQ_K, 4, 0, SYS_CLONE3));
        // T+1: clone -> T+2 si égal, sinon T+6 (ALLOW)
        insns.push(encode_sock_filter(
            BPF_JMP_JEQ_K,
            0,
            4,
            arch.clone_syscall_nr(),
        ));
        // T+2: charger args[0] (drapeaux 32 bits de clone)
        insns.push(encode_sock_filter(
            BPF_LD_W_ABS,
            0,
            0,
            SECCOMP_DATA_ARG0_LO_OFFSET,
        ));
        // T+3: isoler les bits CLONE_NEW*
        insns.push(encode_sock_filter(
            BPF_ALU_AND_K,
            0,
            0,
            CLONE_NEW_NAMESPACE_MASK,
        ));
        // T+4: aucun bit CLONE_NEW* -> T+6 (ALLOW), sinon T+7 (EPERM)
        insns.push(encode_sock_filter(BPF_JMP_JEQ_K, 1, 2, 0));
        // T+5: ENOSYS
        insns.push(encode_sock_filter(
            BPF_RET_K,
            0,
            0,
            SECCOMP_RET_ERRNO_ENOSYS,
        ));
        // T+6 (len-2): ALLOW
        insns.push(encode_sock_filter(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW));
        // T+7 (len-1): EPERM
        insns.push(encode_sock_filter(BPF_RET_K, 0, 0, SECCOMP_RET_ERRNO_EPERM));

        let mut flat = Vec::with_capacity(insns.len() * 8);
        for insn in &insns {
            flat.extend_from_slice(insn);
        }
        let digest = Sha256Digest::from_bytes(&flat);

        Ok(Self {
            arch,
            blocked_syscalls,
            bpf_instructions: insns,
            digest,
        })
    }

    /// Sérialise les instructions `sock_filter` en flux d'octets contigu prêt pour `--seccomp`.
    #[must_use]
    pub fn to_bpf_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.bpf_instructions.len() * 8);
        for insn in &self.bpf_instructions {
            out.extend_from_slice(insn);
        }
        out
    }
}

const fn encode_sock_filter(code: u16, jt: u8, jf: u8, k: u32) -> [u8; 8] {
    let [c0, c1] = code.to_le_bytes();
    let [k0, k1, k2, k3] = k.to_le_bytes();
    [c0, c1, jt, jf, k0, k1, k2, k3]
}

/// Configuration du pont de proxy d'egress exposé dans le plan Linux `bwrap` (`--unshare-net`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxEgressBridgePlan {
    /// Adresse loopback du proxy d'egress côté hôte.
    pub host_proxy_addr: SocketAddr,
    /// Répertoire côté hôte du pont contrôlé sous `profile_output_dir/egress-bridge`.
    pub host_bridge_dir: PathBuf,
    /// Chemin du socket de pont exposé à l'intérieur du conteneur `bwrap`.
    pub container_socket_path: PathBuf,
}

/// Plan complet d'isolation Linux `bubblewrap` (`--unshare-all`, `--unshare-net`, `seccomp`,
/// masquage des chemins sensibles et pont proxy d'egress borné).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxBwrapPlan {
    /// Arguments exacts à passer directement à `bwrap`.
    pub bwrap_args: Vec<String>,
    /// Empreinte `SHA-256` consolidée du plan (`bwrap_args` + `seccomp_filter` + pont egress).
    pub profile_digest: Sha256Digest,
    /// Filtre `seccomp-bpf` déterministe associé au lancement.
    pub seccomp_filter: LinuxSeccompFilter,
    /// Pont de proxy d'egress borné lorsque `egress_proxy_addr` est renseigné.
    pub egress_bridge: Option<LinuxEgressBridgePlan>,
    /// Ports loopback de contrôle navigateur autorisés et triés.
    pub allowed_loopback_control_ports: Vec<u16>,
}

impl LinuxBwrapPlan {
    /// Retourne une copie de `bwrap_args` en insérant `--seccomp <fd>` juste avant le séparateur `--`
    /// pour un lanceur qui transmet le descripteur `seccomp-bpf` ouvert au processus enfant.
    ///
    /// # Errors
    /// Retourne [`StrictIsolationError::ObligationUnenforceable`] si `fd < 0`.
    pub fn args_with_seccomp_fd(&self, fd: i32) -> Result<Vec<String>, StrictIsolationError> {
        insert_seccomp_fd_arg(&self.bwrap_args, fd)
    }
}

/// Insère `--seccomp <fd>` juste avant le séparateur `--` d'une liste d'arguments `bwrap`.
///
/// # Errors
/// Retourne [`StrictIsolationError::ObligationUnenforceable`] si `fd < 0`.
pub fn insert_seccomp_fd_arg(
    bwrap_args: &[String],
    fd: i32,
) -> Result<Vec<String>, StrictIsolationError> {
    if fd < 0 {
        return Err(StrictIsolationError::ObligationUnenforceable {
            backend: String::from("linux-bubblewrap"),
            reason: format!("descripteur seccomp négatif interdit : {fd}"),
            remediation: String::from("Fournir un descripteur seccomp valide (>= 0)"),
        });
    }
    let mut out = Vec::with_capacity(bwrap_args.len() + 2);
    let mut inserted = false;
    for arg in bwrap_args {
        if !inserted && arg == "--" {
            out.push(String::from("--seccomp"));
            out.push(fd.to_string());
            inserted = true;
        }
        out.push(arg.clone());
    }
    if !inserted {
        out.push(String::from("--seccomp"));
        out.push(fd.to_string());
    }
    Ok(out)
}

/// Tube anonyme pré-rempli avec le bytecode `seccomp-bpf` prêt pour `bwrap --seccomp <fd>`.
///
/// L'extrémité en lecture conserve `FD_CLOEXEC` côté parent afin qu'aucun autre thread effectuant
/// un `fork`/`exec` concurrent n'hérite accidentellement du descripteur ; seule l'exécution enfant
/// préparée via [`SeccompBpfPipe::configure_child_inherit`] efface `FD_CLOEXEC` après `fork()`.
#[cfg(unix)]
#[derive(Debug)]
pub struct SeccompBpfPipe {
    read_end: OwnedFd,
}

#[cfg(unix)]
impl SeccompBpfPipe {
    /// Crée un tube anonyme contenant exactement `bpf_bytes` et ferme immédiatement l'extrémité
    /// d'écriture afin que le processus enfant observe EOF dès la lecture complète du filtre.
    ///
    /// # Errors
    /// Retourne [`StrictIsolationError::ObligationUnenforceable`] si `bpf_bytes` est vide, n'est
    /// pas un multiple de 8 octets, dépasse `4096` octets (`PIPE_BUF`), ou si le tube échoue.
    pub fn from_bpf_bytes(bpf_bytes: &[u8]) -> Result<Self, StrictIsolationError> {
        if bpf_bytes.is_empty() || !bpf_bytes.len().is_multiple_of(8) || bpf_bytes.len() > 4096 {
            return Err(StrictIsolationError::ObligationUnenforceable {
                backend: String::from("linux-bubblewrap"),
                reason: format!(
                    "payload seccomp-bpf invalide ({} octets, attendu multiple de 8 dans [8..=4096])",
                    bpf_bytes.len()
                ),
                remediation: String::from("Générer un filtre seccomp-bpf compact et valide"),
            });
        }

        let (reader, mut writer) =
            std::io::pipe().map_err(|err| StrictIsolationError::ObligationUnenforceable {
                backend: String::from("linux-bubblewrap"),
                reason: format!("impossible de créer le tube seccomp : {err}"),
                remediation: String::from(
                    "Vérifier les limites de descripteurs de fichiers (RLIMIT_NOFILE)",
                ),
            })?;

        writer.write_all(bpf_bytes).map_err(|err| {
            StrictIsolationError::ObligationUnenforceable {
                backend: String::from("linux-bubblewrap"),
                reason: format!("impossible d'écrire le filtre seccomp dans le tube : {err}"),
                remediation: String::from("Vérifier les limites de descripteurs et d'E/S"),
            }
        })?;
        // Fermer immédiatement l'extrémité écriture avant tout fork().
        drop(writer);

        let read_end = ensure_cloexec_fd_at_least_3(OwnedFd::from(reader))?;
        Ok(Self { read_end })
    }

    /// Numéro de descripteur en lecture à fournir à `bwrap --seccomp <fd>`.
    #[must_use]
    pub fn raw_fd(&self) -> i32 {
        self.read_end.as_raw_fd()
    }

    /// Configure `cmd` pour effacer `FD_CLOEXEC` uniquement sur ce descripteur dans l'enfant
    /// entre `fork()` et `execve()` via des appels exclusivement async-signal-safe.
    ///
    /// L'appelant doit conserver `self` vivant jusqu'après `cmd.spawn()`, puis le relâcher.
    #[allow(unsafe_code)]
    pub fn configure_child_inherit(&self, cmd: &mut Command) {
        let target_fd = self.raw_fd();
        // SAFETY: La fermeture `pre_exec` n'exécute exclusivement que des appels POSIX
        // async-signal-safe (`libc::fcntl` `F_GETFD`/`F_SETFD`) sur `target_fd` (`>= 3`), sans
        // allocation heap ni verrou. Si `self` était déjà détruit, `fcntl` renverrait `EBADF`.
        unsafe {
            cmd.pre_exec(move || {
                let flags = libc::fcntl(target_fd, libc::F_GETFD);
                if flags == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if (flags & libc::FD_CLOEXEC) != 0
                    && libc::fcntl(target_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn ensure_cloexec_fd_at_least_3(fd: OwnedFd) -> Result<OwnedFd, StrictIsolationError> {
    let raw = fd.as_raw_fd();
    if raw >= 3 {
        // SAFETY: `raw` appartient à `fd` et reste ouvert ; `F_GETFD`/`F_SETFD` sont valides.
        unsafe {
            let flags = libc::fcntl(raw, libc::F_GETFD);
            if flags == -1 {
                return Err(StrictIsolationError::ObligationUnenforceable {
                    backend: String::from("linux-bubblewrap"),
                    reason: format!(
                        "impossible de lire FD_CLOEXEC du tube seccomp : {}",
                        std::io::Error::last_os_error()
                    ),
                    remediation: String::from("Vérifier les descripteurs disponibles"),
                });
            }
            if (flags & libc::FD_CLOEXEC) == 0
                && libc::fcntl(raw, libc::F_SETFD, flags | libc::FD_CLOEXEC) == -1
            {
                return Err(StrictIsolationError::ObligationUnenforceable {
                    backend: String::from("linux-bubblewrap"),
                    reason: format!(
                        "impossible d'imposer FD_CLOEXEC sur le tube seccomp : {}",
                        std::io::Error::last_os_error()
                    ),
                    remediation: String::from("Vérifier les descripteurs disponibles"),
                });
            }
        }
        return Ok(fd);
    }

    // SAFETY: `raw` est valide ; `F_DUPFD_CLOEXEC` alloue un descripteur exclusif >= 3 avec
    // `FD_CLOEXEC` ou retourne `-1`.
    let dup_raw = unsafe { libc::fcntl(raw, libc::F_DUPFD_CLOEXEC, 3) };
    if dup_raw == -1 {
        return Err(StrictIsolationError::ObligationUnenforceable {
            backend: String::from("linux-bubblewrap"),
            reason: format!(
                "impossible de dupliquer le tube seccomp (>= 3) : {}",
                std::io::Error::last_os_error()
            ),
            remediation: String::from("Vérifier RLIMIT_NOFILE"),
        });
    }
    // SAFETY: `dup_raw` est un nouveau descripteur ouvert retourné avec succès par `fcntl`.
    let dup_owned = unsafe { OwnedFd::from_raw_fd(dup_raw) };
    drop(fd);
    Ok(dup_owned)
}

/// Plateforme cible observée pour la qualification d'isolation stricte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostIsolationOs {
    /// macOS (`/usr/bin/sandbox-exec`).
    MacOs,
    /// Linux (`bwrap` avec espaces de noms utilisateur et réseau).
    Linux,
    /// Autre OS sans backend d'isolation strict qualifié.
    Unsupported,
}

impl HostIsolationOs {
    /// Détecte la plateforme courante à la compilation.
    #[must_use]
    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Self::Unsupported
        }
    }
}

/// Capacité atomique vérifiée par le prévol de plateforme `unleash-platform::isolation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostIsolationCapability {
    /// Restriction des écritures aux seules racines assignées.
    FilesystemWriteScoping,
    /// Refus de lecture de `data_root`, `socket_dir`, trousseaux, `.claude/` et secrets.
    ForbiddenPathsReadDeny,
    /// Sortie réseau contrainte au seul proxy d'egress local vérifié.
    NetworkEgressProxyOnly,
    /// Environnement enfant reconstruit sans secret général hérité.
    CleanEnvironment,
    /// Héritage du confinement par tous les descendants du processus enfant.
    SubprocessInheritance,
}

/// Résultat positif d'un prévol réel de primitive d'isolation OS sur l'hôte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostIsolationProbeReport {
    /// Plateforme hôte détectée.
    pub os: HostIsolationOs,
    /// Nom canonique du backend (`macos-seatbelt` ou `linux-bubblewrap`).
    pub backend_name: String,
    /// Chemin du binaire OS qualifié.
    pub backend_path: PathBuf,
    /// Identifiant de version / ABI observé lors du prévol réel.
    pub abi_version: String,
    /// Capacités OS effectivement prouvées par la seule primitive système (sans proxy lié).
    pub supported_capabilities: BTreeSet<HostIsolationCapability>,
}

/// Port de prévol des primitives OS (injectable pour tests déterministes négatifs et positifs).
pub trait IsolationPreflightPort: Send + Sync {
    /// Plateforme cible associée à cette sonde.
    fn target_os(&self) -> HostIsolationOs;

    /// Chemin macOS du binaire `sandbox-exec`.
    fn macos_sandbox_exec_path(&self) -> &Path {
        Path::new(DEFAULT_MACOS_SANDBOX_EXEC_PATH)
    }

    /// Chemin Linux du binaire `bwrap`.
    fn linux_bwrap_path(&self) -> &Path {
        Path::new(DEFAULT_LINUX_BWRAP_PATH)
    }

    /// Exécute un prévol réel minimal de `/usr/bin/sandbox-exec`.
    ///
    /// # Errors
    /// Retourne [`StrictIsolationError::StrictIsolationUnavailable`] si le binaire est absent ou refusé.
    fn preflight_macos_seatbelt(&self, sandbox_exec: &Path)
    -> Result<String, StrictIsolationError>;

    /// Exécute un prévol réel de `bwrap --unshare-all --unshare-net`.
    ///
    /// # Errors
    /// Retourne [`StrictIsolationError::StrictIsolationUnavailable`] si `bwrap` manque ou si les
    /// espaces de noms requis sont bloqués par l'environnement.
    fn preflight_linux_bwrap(&self, bwrap: &Path) -> Result<String, StrictIsolationError>;
}

/// Implémentation OS réelle de [`IsolationPreflightPort`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsIsolationPreflight {
    sandbox_exec_path: PathBuf,
    bwrap_path: PathBuf,
}

impl Default for OsIsolationPreflight {
    fn default() -> Self {
        Self {
            sandbox_exec_path: PathBuf::from(DEFAULT_MACOS_SANDBOX_EXEC_PATH),
            bwrap_path: Self::detect_linux_bwrap_path(),
        }
    }
}

impl OsIsolationPreflight {
    /// Crée un prévol pointant vers les emplacements système standards.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Crée un prévol avec chemins explicites (tests de backend absent / invalide).
    #[must_use]
    pub const fn with_paths(sandbox_exec_path: PathBuf, bwrap_path: PathBuf) -> Self {
        Self {
            sandbox_exec_path,
            bwrap_path,
        }
    }

    fn detect_linux_bwrap_path() -> PathBuf {
        for candidate in [DEFAULT_LINUX_BWRAP_PATH, "/bin/bwrap"] {
            let path = Path::new(candidate);
            if is_executable_file(path) {
                return path.to_path_buf();
            }
        }
        PathBuf::from(DEFAULT_LINUX_BWRAP_PATH)
    }

    /// Retourne le chemin configuré de `sandbox-exec`.
    #[must_use]
    pub fn sandbox_exec_path(&self) -> &Path {
        &self.sandbox_exec_path
    }

    /// Retourne le chemin configuré de `bwrap`.
    #[must_use]
    pub fn bwrap_path(&self) -> &Path {
        &self.bwrap_path
    }

    /// Sonde macOS `sandbox-exec` avec un fichier de profil `SBPL` généré sur disque (`-f`).
    ///
    /// # Errors
    /// Retourne [`StrictIsolationError::StrictIsolationUnavailable`] si le binaire est absent ou si
    /// le kernel rejette l'application du profil fourni.
    pub fn preflight_macos_seatbelt_profile(
        &self,
        sandbox_exec: &Path,
        profile_path: &Path,
    ) -> Result<String, StrictIsolationError> {
        run_macos_seatbelt_preflight(sandbox_exec, Some(profile_path))
    }

    /// Sonde Linux `bwrap` avec les montages, masques, `--clearenv`, pont egress et `--seccomp <fd>`
    /// exacts d'un [`LinuxBwrapPlan`] préparé (en substituant `/bin/true` après `--`).
    ///
    /// # Errors
    /// Retourne [`StrictIsolationError::StrictIsolationUnavailable`] si `bwrap` manque ou échoue à
    /// appliquer les montages, masques ou le filtre `--seccomp <fd>`.
    pub fn preflight_linux_bwrap_plan(
        &self,
        bwrap: &Path,
        plan: &LinuxBwrapPlan,
    ) -> Result<String, StrictIsolationError> {
        run_linux_bwrap_plan_preflight(bwrap, plan)
    }
}

impl IsolationPreflightPort for OsIsolationPreflight {
    fn target_os(&self) -> HostIsolationOs {
        HostIsolationOs::current()
    }

    fn macos_sandbox_exec_path(&self) -> &Path {
        &self.sandbox_exec_path
    }

    fn linux_bwrap_path(&self) -> &Path {
        &self.bwrap_path
    }

    fn preflight_macos_seatbelt(
        &self,
        sandbox_exec: &Path,
    ) -> Result<String, StrictIsolationError> {
        run_macos_seatbelt_preflight(sandbox_exec, None)
    }

    fn preflight_linux_bwrap(&self, bwrap: &Path) -> Result<String, StrictIsolationError> {
        run_linux_bwrap_preflight(bwrap)
    }
}

fn run_macos_seatbelt_preflight(
    sandbox_exec: &Path,
    profile_path: Option<&Path>,
) -> Result<String, StrictIsolationError> {
    if !is_executable_file(sandbox_exec) {
        return Err(StrictIsolationError::StrictIsolationUnavailable {
            backend: String::from("macos-seatbelt"),
            reason: format!(
                "exécutable '{}' introuvable ou non exécutable",
                sandbox_exec.display()
            ),
            backend_missing: true,
            remediation: String::from(
                "Installer/restaurer /usr/bin/sandbox-exec ou repasser explicitement le projet en mode standard",
            ),
        });
    }

    let probe_target = if Path::new("/usr/bin/true").exists() {
        "/usr/bin/true"
    } else {
        "/bin/echo"
    };

    let mut cmd = Command::new(sandbox_exec);
    match profile_path {
        Some(path) => {
            cmd.arg("-f").arg(path);
        }
        None => {
            cmd.arg("-p").arg(MINIMAL_SEATBELT_PREFLIGHT_PROFILE);
        }
    }
    let output = cmd.arg("--").arg(probe_target).env_clear().output();

    match output {
        Ok(out) if out.status.success() => Ok(String::from("macos-seatbelt-sbpl-v1")),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            let reason = if stderr.is_empty() {
                format!("sandbox-exec prévol a échoué avec statut {}", out.status)
            } else {
                format!("sandbox-exec prévol refusé : {stderr}")
            };
            Err(StrictIsolationError::StrictIsolationUnavailable {
                backend: String::from("macos-seatbelt"),
                reason,
                backend_missing: false,
                remediation: String::from(
                    "Corriger la disponibilité Seatbelt sur cet hôte ou repasser explicitement le projet en mode standard",
                ),
            })
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(StrictIsolationError::StrictIsolationUnavailable {
                backend: String::from("macos-seatbelt"),
                reason: format!(
                    "exécutable '{}' introuvable : {err}",
                    sandbox_exec.display()
                ),
                backend_missing: true,
                remediation: String::from(
                    "Restaurer /usr/bin/sandbox-exec ou repasser explicitement le projet en mode standard",
                ),
            })
        }
        Err(err) => Err(StrictIsolationError::StrictIsolationUnavailable {
            backend: String::from("macos-seatbelt"),
            reason: format!("impossible d'exécuter '{}': {err}", sandbox_exec.display()),
            backend_missing: false,
            remediation: String::from(
                "Vérifier l'exécution de sandbox-exec ou repasser explicitement le projet en mode standard",
            ),
        }),
    }
}

fn linux_bwrap_probe_target() -> &'static str {
    if Path::new("/bin/true").exists() {
        "/bin/true"
    } else {
        "/usr/bin/true"
    }
}

fn ensure_bwrap_executable(bwrap_path: &Path) -> Result<(), StrictIsolationError> {
    if is_executable_file(bwrap_path) {
        return Ok(());
    }
    Err(StrictIsolationError::StrictIsolationUnavailable {
        backend: String::from("linux-bubblewrap"),
        reason: format!(
            "exécutable bubblewrap '{}' introuvable ou non exécutable",
            bwrap_path.display()
        ),
        backend_missing: true,
        remediation: String::from(
            "Installer bubblewrap (bwrap) ou repasser explicitement le projet en mode standard",
        ),
    })
}

fn run_linux_bwrap_command(
    bwrap_path: &Path,
    base_args: &[String],
    seccomp_bpf: &[u8],
) -> Result<String, StrictIsolationError> {
    ensure_bwrap_executable(bwrap_path)?;
    let seccomp_pipe = SeccompBpfPipe::from_bpf_bytes(seccomp_bpf).map_err(|err| {
        StrictIsolationError::StrictIsolationUnavailable {
            backend: String::from("linux-bubblewrap"),
            reason: format!("impossible de préparer le descripteur --seccomp : {err}"),
            backend_missing: false,
            remediation: String::from(
                "Vérifier les descripteurs de fichiers disponibles ou repasser en mode standard",
            ),
        }
    })?;
    let launch_args = insert_seccomp_fd_arg(base_args, seccomp_pipe.raw_fd()).map_err(|err| {
        StrictIsolationError::StrictIsolationUnavailable {
            backend: String::from("linux-bubblewrap"),
            reason: format!("impossible d'injecter --seccomp <fd> : {err}"),
            backend_missing: false,
            remediation: String::from("Régénérer le plan d'isolation Linux"),
        }
    })?;

    let mut cmd = Command::new(bwrap_path);
    cmd.args(&launch_args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    seccomp_pipe.configure_child_inherit(&mut cmd);

    let spawned = cmd.spawn();
    drop(seccomp_pipe);
    let output = match spawned {
        Ok(child) => child.wait_with_output(),
        Err(err) => Err(err),
    };

    interpret_linux_bwrap_preflight_output(bwrap_path, output)
}

fn run_linux_bwrap_preflight(bwrap_path: &Path) -> Result<String, StrictIsolationError> {
    ensure_bwrap_executable(bwrap_path)?;
    let seccomp_filter = LinuxSeccompFilter::for_arch(LinuxSeccompArch::for_host()).map_err(
        |err| StrictIsolationError::StrictIsolationUnavailable {
            backend: String::from("linux-bubblewrap"),
            reason: format!("impossible de compiler le filtre seccomp-bpf : {err}"),
            backend_missing: false,
            remediation: String::from(
                "Vérifier l'architecture hôte ou repasser explicitement le projet en mode standard",
            ),
        },
    )?;
    let base_args = vec![
        String::from("--unshare-all"),
        String::from("--unshare-net"),
        String::from("--disable-userns"),
        String::from("--assert-userns-disabled"),
        String::from("--ro-bind"),
        String::from("/"),
        String::from("/"),
        String::from("--die-with-parent"),
        String::from("--"),
        String::from(linux_bwrap_probe_target()),
    ];
    run_linux_bwrap_command(bwrap_path, &base_args, &seccomp_filter.to_bpf_bytes())
}

struct ProbeBridgeDirGuard {
    created_dir: Option<PathBuf>,
}

impl Drop for ProbeBridgeDirGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.created_dir.take() {
            let _ = fs::remove_dir(dir);
        }
    }
}

fn run_linux_bwrap_plan_preflight(
    bwrap_path: &Path,
    plan: &LinuxBwrapPlan,
) -> Result<String, StrictIsolationError> {
    ensure_bwrap_executable(bwrap_path)?;

    let mut guard = ProbeBridgeDirGuard { created_dir: None };
    if let Some(ref bridge) = plan.egress_bridge
        && !bridge.host_bridge_dir.exists()
    {
        crate::rendezvous::ensure_private_rendezvous_dir(&bridge.host_bridge_dir).map_err(
            |err| StrictIsolationError::StrictIsolationUnavailable {
                backend: String::from("linux-bubblewrap"),
                reason: format!("impossible de préparer le montage de sonde pont egress : {err}"),
                backend_missing: false,
                remediation: String::from(
                    "Vérifier les permissions du répertoire runtime pour la sonde stricte",
                ),
            },
        )?;
        guard.created_dir = Some(bridge.host_bridge_dir.clone());
    }

    let mut probe_args = Vec::with_capacity(plan.bwrap_args.len());
    for arg in &plan.bwrap_args {
        if arg == "--" {
            break;
        }
        probe_args.push(arg.clone());
    }
    probe_args.push(String::from("--"));
    probe_args.push(String::from(linux_bwrap_probe_target()));

    let res = run_linux_bwrap_command(bwrap_path, &probe_args, &plan.seccomp_filter.to_bpf_bytes());
    drop(guard);
    res
}

fn interpret_linux_bwrap_preflight_output(
    bwrap_path: &Path,
    output: std::io::Result<std::process::Output>,
) -> Result<String, StrictIsolationError> {
    match output {
        Ok(out) if out.status.success() => Ok(String::from("linux-bwrap-unshare-net-seccomp-v1")),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            let reason = if stderr.is_empty() {
                format!(
                    "bwrap --unshare-all --unshare-net --seccomp refusé ({})",
                    out.status
                )
            } else {
                format!(
                    "bwrap --unshare-all --unshare-net --seccomp refusé ({}) : {stderr}",
                    out.status
                )
            };
            Err(StrictIsolationError::StrictIsolationUnavailable {
                backend: String::from("linux-bubblewrap"),
                reason,
                backend_missing: false,
                remediation: String::from(
                    "Activer les espaces de noms utilisateur/réseau et seccomp, ou repasser explicitement le projet en mode standard",
                ),
            })
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(StrictIsolationError::StrictIsolationUnavailable {
                backend: String::from("linux-bubblewrap"),
                reason: format!(
                    "exécutable bubblewrap '{}' introuvable : {err}",
                    bwrap_path.display()
                ),
                backend_missing: true,
                remediation: String::from(
                    "Installer bubblewrap (bwrap) ou repasser en mode standard",
                ),
            })
        }
        Err(err) => Err(StrictIsolationError::StrictIsolationUnavailable {
            backend: String::from("linux-bubblewrap"),
            reason: format!("impossible d'exécuter bwrap --seccomp : {err}"),
            backend_missing: false,
            remediation: String::from(
                "Activer les espaces de noms utilisateur/réseau et seccomp, ou repasser explicitement le projet en mode standard",
            ),
        }),
    }
}

/// Vérifie la disponibilité réelle des primitives d'isolation stricte sur la machine courante.
///
/// Ne prouve jamais `NetworkEgressProxyOnly` à elle seule (un [`crate::egress::EgressProxy`] lié
/// et vérifié reste requis pour la garantie réseau complète).
///
/// # Errors
/// - [`StrictIsolationError::StrictIsolationUnavailable`] si la primitive OS est absente ou échoue
///   au prévol réel.
pub fn probe_host_isolation() -> Result<HostIsolationProbeReport, StrictIsolationError> {
    probe_host_isolation_with(&OsIsolationPreflight::default())
}

/// Variante injectable de [`probe_host_isolation`] utilisant `preflight`.
///
/// # Errors
/// - [`StrictIsolationError::StrictIsolationUnavailable`] si le backend manque, échoue au prévol
///   ou si l'OS est non pris en charge.
pub fn probe_host_isolation_with(
    preflight: &dyn IsolationPreflightPort,
) -> Result<HostIsolationProbeReport, StrictIsolationError> {
    let os_primitive_caps = BTreeSet::from([
        HostIsolationCapability::FilesystemWriteScoping,
        HostIsolationCapability::ForbiddenPathsReadDeny,
        HostIsolationCapability::CleanEnvironment,
        HostIsolationCapability::SubprocessInheritance,
    ]);

    match preflight.target_os() {
        HostIsolationOs::MacOs => {
            let backend_path = preflight.macos_sandbox_exec_path().to_path_buf();
            let abi_version = preflight.preflight_macos_seatbelt(&backend_path)?;
            Ok(HostIsolationProbeReport {
                os: HostIsolationOs::MacOs,
                backend_name: String::from("macos-seatbelt"),
                backend_path,
                abi_version,
                supported_capabilities: os_primitive_caps,
            })
        }
        HostIsolationOs::Linux => {
            let backend_path = preflight.linux_bwrap_path().to_path_buf();
            let abi_version = preflight.preflight_linux_bwrap(&backend_path)?;
            Ok(HostIsolationProbeReport {
                os: HostIsolationOs::Linux,
                backend_name: String::from("linux-bubblewrap"),
                backend_path,
                abi_version,
                supported_capabilities: os_primitive_caps,
            })
        }
        HostIsolationOs::Unsupported => Err(StrictIsolationError::StrictIsolationUnavailable {
            backend: String::from("unsupported-os"),
            reason: String::from("aucun backend d'isolation strict qualifié sur cet OS"),
            backend_missing: true,
            remediation: String::from(
                "Exécuter sur macOS/Linux qualifié ou repasser explicitement le projet en mode standard",
            ),
        }),
    }
}

/// Construit le profil macOS Seatbelt `SBPL` v1 complet et vérifiable pour `spec` (`Q-05`).
///
/// # Errors
/// Retourne [`StrictIsolationError::ObligationUnenforceable`] si les chemins sont invalides,
/// contiennent `.claude/` ou `..`, se chevauchent, ou si les ports/proxy sont invalides.
pub fn build_macos_seatbelt_profile(
    spec: &StrictIsolationSpec,
) -> Result<MacOsSeatbeltProfile, StrictIsolationError> {
    build_macos_seatbelt_profile_with_program(spec, None)
}

/// Variante de [`build_macos_seatbelt_profile`] prenant le chemin du binaire cible afin de
/// conserver son exécution lorsqu'un service `LocalManagedService` masque tout `$HOME` (`OPUS-187`).
///
/// # Errors
/// Mêmes conditions d'erreur que [`build_macos_seatbelt_profile`].
pub fn build_macos_seatbelt_profile_with_program(
    spec: &StrictIsolationSpec,
    program: Option<&Path>,
) -> Result<MacOsSeatbeltProfile, StrictIsolationError> {
    const BACKEND: &str = "macos-seatbelt";
    let ports = validate_network_spec(spec, BACKEND)?;
    let control_ports = dedup_sorted_ports(&spec.extra_loopback_control_ports);
    let validated = resolve_and_validate_isolation_paths(spec, BACKEND)?;

    let mut sbpl = String::new();
    sbpl.push_str("(version 1)\n");
    sbpl.push_str("(allow default)\n");
    append_seatbelt_ipc_and_signal_rules(&mut sbpl);

    append_seatbelt_read_denials(&mut sbpl, spec.profile_kind, &validated.deny_reads, BACKEND)?;
    append_nested_worktree_read_allows(&mut sbpl, spec.profile_kind, &validated, program, BACKEND)?;
    append_seatbelt_claude_read_denials(&mut sbpl);
    append_seatbelt_write_rules(&mut sbpl, &validated.write_roots, BACKEND)?;
    append_sbpl_network_rules(
        &mut sbpl,
        spec.profile_kind,
        spec.egress_proxy_addr,
        &control_ports,
    );

    let digest = Sha256Digest::from_bytes(sbpl.as_bytes());
    Ok(MacOsSeatbeltProfile {
        sbpl,
        digest,
        allowed_write_roots: validated.write_roots,
        denied_read_paths: validated.deny_reads,
        allowed_loopback_ports: ports,
    })
}

/// Rend directement le contenu `SBPL` v1 déterministe d'un profil macOS Seatbelt (`Q-05`).
///
/// # Errors
/// Mêmes conditions d'erreur que [`build_macos_seatbelt_profile`].
pub fn render_macos_seatbelt_profile(
    spec: &StrictIsolationSpec,
) -> Result<String, StrictIsolationError> {
    build_macos_seatbelt_profile(spec).map(|profile| profile.sbpl)
}

/// Variante de [`render_macos_seatbelt_profile`] exposant le binaire cible pour les services
/// locaux gérés (`OPUS-187`).
///
/// # Errors
/// Mêmes conditions d'erreur que [`build_macos_seatbelt_profile_with_program`].
pub fn render_macos_seatbelt_profile_with_program(
    spec: &StrictIsolationSpec,
    program: Option<&Path>,
) -> Result<String, StrictIsolationError> {
    build_macos_seatbelt_profile_with_program(spec, program).map(|profile| profile.sbpl)
}

/// Construit le plan complet Linux `bubblewrap` (`--unshare-all`, `--unshare-net`, `seccomp`,
/// masquage des chemins sensibles et pont proxy d'egress borné) pour l'architecture de l'hôte.
///
/// # Errors
/// Retourne [`StrictIsolationError::ObligationUnenforceable`] si les chemins, ports, proxy ou
/// l'environnement contiennent une violation de contrainte.
pub fn build_linux_bwrap_plan(
    program: &str,
    args: &[String],
    clean_env: &BTreeMap<String, String>,
    spec: &StrictIsolationSpec,
) -> Result<LinuxBwrapPlan, StrictIsolationError> {
    build_linux_bwrap_plan_for_arch(program, args, clean_env, spec, LinuxSeccompArch::for_host())
}

/// Résout de façon déterministe le répertoire personnel de l'utilisateur OS courant
/// indépendamment de l'effacement d'environnement (`env_clear()`), en consultant d'abord la base
/// système (`getpwuid_r(geteuid())` sous Unix) puis en dernier recours `HOME`.
#[must_use]
#[allow(unsafe_code)]
pub fn resolve_os_home_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::ffi::CStr;
        use std::os::unix::ffi::OsStrExt as _;

        // SAFETY: `geteuid` et `sysconf` lisent sans état muté des métadonnées POSIX du processus.
        let (uid, initial) =
            unsafe { (libc::geteuid(), libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX)) };
        let mut buf_len = usize::try_from(initial)
            .ok()
            .filter(|&n| n > 0)
            .unwrap_or(1024)
            .min(16_384);
        for _ in 0..6 {
            let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            let mut buf = vec![0_u8; buf_len];
            // SAFETY: `pwd`, `buf` et `result` sont exclusifs et dimensionnés pour `getpwuid_r`.
            let rc = unsafe {
                libc::getpwuid_r(
                    uid,
                    pwd.as_mut_ptr(),
                    buf.as_mut_ptr().cast::<libc::c_char>(),
                    buf.len(),
                    &raw mut result,
                )
            };
            if rc == libc::ERANGE {
                buf_len = buf_len.saturating_mul(2);
                if buf_len > 65_536 {
                    break;
                }
                continue;
            }
            if rc != 0 || result.is_null() {
                break;
            }
            // SAFETY: `rc == 0 && !result.is_null()`, donc `pwd` est initialisé et pointe dans `buf`.
            let pwd = unsafe { pwd.assume_init() };
            if !pwd.pw_dir.is_null() {
                // SAFETY: `pw_dir` est une chaîne C valide terminée par NUL dans `buf`.
                let bytes = unsafe { CStr::from_ptr(pwd.pw_dir) }.to_bytes();
                if !bytes.is_empty() {
                    return Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)));
                }
            }
            break;
        }
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Variante de [`build_linux_bwrap_plan`] ciblant explicitement `arch` (tests multi-architectures).
///
/// # Errors
/// Mêmes conditions d'erreur que [`build_linux_bwrap_plan`].
pub fn build_linux_bwrap_plan_for_arch(
    program: &str,
    args: &[String],
    clean_env: &BTreeMap<String, String>,
    spec: &StrictIsolationSpec,
    arch: LinuxSeccompArch,
) -> Result<LinuxBwrapPlan, StrictIsolationError> {
    let os_home = resolve_os_home_dir();
    let env_cwd = std::env::current_dir().ok();
    build_linux_bwrap_plan_with_context(
        program,
        args,
        clean_env,
        spec,
        arch,
        os_home.as_deref(),
        env_cwd.as_deref(),
    )
}

/// Variante déterministe de [`build_linux_bwrap_plan_for_arch`] acceptant explicitement `home_dir`
/// et `cwd_dir` (masquage `$HOME` et `.claude/` sans lecture globale d'état dans les tests).
///
/// # Errors
/// Mêmes conditions d'erreur que [`build_linux_bwrap_plan`].
pub fn build_linux_bwrap_plan_with_context(
    program: &str,
    args: &[String],
    clean_env: &BTreeMap<String, String>,
    spec: &StrictIsolationSpec,
    arch: LinuxSeccompArch,
    home_dir: Option<&Path>,
    cwd_dir: Option<&Path>,
) -> Result<LinuxBwrapPlan, StrictIsolationError> {
    const BACKEND: &str = "linux-bubblewrap";
    validate_bwrap_command_inputs(program, args, clean_env, BACKEND)?;
    let _ports = validate_network_spec(spec, BACKEND)?;
    let validated = resolve_and_validate_isolation_paths(spec, BACKEND)?;
    let control_ports = dedup_sorted_ports(&spec.extra_loopback_control_ports);

    let egress_bridge = spec
        .egress_proxy_addr
        .map(|host_proxy_addr| LinuxEgressBridgePlan {
            host_proxy_addr,
            host_bridge_dir: spec.profile_output_dir.join("egress-bridge"),
            container_socket_path: PathBuf::from(CONTAINER_EGRESS_BRIDGE_SOCKET),
        });
    if egress_bridge.is_some() {
        let bridge_mount = Path::new(CONTAINER_EGRESS_BRIDGE_DIR);
        for wr in &validated.write_roots {
            if bridge_mount.starts_with(wr) || wr.starts_with(bridge_mount) {
                return Err(StrictIsolationError::ObligationUnenforceable {
                    backend: String::from(BACKEND),
                    reason: format!(
                        "racine d'écriture '{}' chevauche le point de montage pont '{}'",
                        wr.display(),
                        bridge_mount.display()
                    ),
                    remediation: String::from(
                        "Séparer les racines d'écriture de /run/unleash/egress",
                    ),
                });
            }
        }
    }

    let mut bwrap_args = build_base_bwrap_args(
        program,
        clean_env,
        &validated,
        spec.profile_kind,
        egress_bridge.as_ref(),
        home_dir,
        cwd_dir,
        BACKEND,
    )?;
    if let Some(ref bridge) = egress_bridge {
        append_bwrap_egress_env(&mut bwrap_args, bridge);
    }
    if !control_ports.is_empty() {
        let joined: Vec<String> = control_ports.iter().map(u16::to_string).collect();
        bwrap_args.push(String::from("--setenv"));
        bwrap_args.push(String::from("UNLEASH_LOOPBACK_CONTROL_PORTS"));
        bwrap_args.push(joined.join(","));
    }

    bwrap_args.push(String::from("--"));
    bwrap_args.push(program.to_owned());
    bwrap_args.extend(args.iter().cloned());

    let seccomp_filter = LinuxSeccompFilter::for_arch(arch)?;
    let profile_digest = compute_linux_plan_digest(
        &bwrap_args,
        &seccomp_filter.digest,
        egress_bridge.as_ref(),
        &control_ports,
    );

    Ok(LinuxBwrapPlan {
        bwrap_args,
        profile_digest,
        seccomp_filter,
        egress_bridge,
        allowed_loopback_control_ports: control_ports,
    })
}

fn validate_bwrap_command_inputs(
    program: &str,
    args: &[String],
    clean_env: &BTreeMap<String, String>,
    backend: &'static str,
) -> Result<(), StrictIsolationError> {
    if program.trim().is_empty() {
        return Err(StrictIsolationError::ObligationUnenforceable {
            backend: String::from(backend),
            reason: String::from("programme enfant vide"),
            remediation: String::from("Fournir un binaire cible valide"),
        });
    }
    let prog_path = Path::new(program);
    for comp in prog_path.components() {
        if comp == Component::ParentDir {
            return Err(StrictIsolationError::ObligationUnenforceable {
                backend: String::from(backend),
                reason: format!("traversée '..' interdite dans le programme '{program}'"),
                remediation: String::from("Fournir un binaire cible hors traversée '..'"),
            });
        }
    }
    validate_no_claude_or_control(prog_path, backend)?;
    if let Some(canon_prog) = canonicalize_with_existing_prefix(prog_path) {
        validate_no_claude_or_control(&canon_prog, backend)?;
    }

    for arg in args {
        if arg.contains('\0') {
            return Err(StrictIsolationError::ObligationUnenforceable {
                backend: String::from(backend),
                reason: String::from("argument enfant contenant un octet nul"),
                remediation: String::from("Assainir les arguments du processus enfant"),
            });
        }
    }

    for (key, val) in clean_env {
        if key.is_empty() || key.contains(['\0', '=']) {
            return Err(StrictIsolationError::ObligationUnenforceable {
                backend: String::from(backend),
                reason: format!("clé d'environnement invalide '{key}'"),
                remediation: String::from("Fournir des noms de variables sans '=' ni octet nul"),
            });
        }
        if val.contains('\0') {
            return Err(StrictIsolationError::ObligationUnenforceable {
                backend: String::from(backend),
                reason: format!("valeur d'environnement contenant un octet nul pour '{key}'"),
                remediation: String::from("Assainir les valeurs d'environnement enfant"),
            });
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_base_bwrap_args(
    program: &str,
    clean_env: &BTreeMap<String, String>,
    validated: &ValidatedIsolationPaths,
    profile_kind: IsolationProfileKind,
    egress_bridge: Option<&LinuxEgressBridgePlan>,
    home_dir: Option<&Path>,
    cwd_dir: Option<&Path>,
    backend: &'static str,
) -> Result<Vec<String>, StrictIsolationError> {
    let mut bwrap_args = vec![
        String::from("--unshare-all"),
        String::from("--unshare-net"),
        String::from("--disable-userns"),
        String::from("--assert-userns-disabled"),
        String::from("--die-with-parent"),
        String::from("--ro-bind"),
        String::from("/"),
        String::from("/"),
        String::from("--dev"),
        String::from("/dev"),
        String::from("--proc"),
        String::from("/proc"),
        String::from("--clearenv"),
    ];

    // Masquer systématiquement `/run`, `/tmp` et `/var/tmp` sous `--ro-bind / /` afin qu'aucun
    // socket Unix hôte (tmux, D-Bus utilisateur, docker.sock, X11, ssh-agent) ni secret `/run`
    // ne reste joignable malgré `--unshare-net` (un bind RO n'empêche pas `connect(2)`). Les
    // racines d'écriture assignées (y compris sous `/tmp`) et le pont egress sont montés ensuite.
    for dir in ["/run", "/tmp", "/var/tmp"] {
        bwrap_args.push(String::from("--tmpfs"));
        bwrap_args.push(String::from(dir));
    }

    for (key, val) in clean_env {
        bwrap_args.push(String::from("--setenv"));
        bwrap_args.push(key.clone());
        bwrap_args.push(val.clone());
    }

    let mut pre_bind_masks = BTreeSet::new();
    for denied in &validated.deny_reads {
        collect_mask_target(&mut pre_bind_masks, denied, &validated.write_roots, backend)?;
    }
    collect_home_mask_targets(
        &mut pre_bind_masks,
        home_dir,
        profile_kind,
        &validated.write_roots,
        backend,
    )?;

    let mut post_bind_claude_masks = BTreeSet::new();
    for wr in &validated.write_roots {
        collect_claude_entries_in_dir(&mut post_bind_claude_masks, wr, backend)?;
    }
    if let Some(cwd) = cwd_dir {
        let mut cwd_claude = BTreeSet::new();
        collect_cwd_claude_entries(&mut cwd_claude, cwd, backend)?;
        for entry in cwd_claude {
            let under_write_root = validated.write_roots.iter().any(|wr| entry.starts_with(wr));
            if under_write_root {
                post_bind_claude_masks.insert(entry);
            } else if !validated.deny_reads.iter().any(|d| entry.starts_with(d)) {
                pre_bind_masks.insert(entry);
            }
        }
    }

    for target in &pre_bind_masks {
        append_bwrap_mask(&mut bwrap_args, target, false, backend)?;
    }

    let masked_homes = if profile_kind == IsolationProfileKind::LocalManagedService {
        collect_whole_home_mask_dirs(home_dir, &validated.write_roots)
    } else {
        Vec::new()
    };
    for home_target in &masked_homes {
        bwrap_args.push(String::from("--tmpfs"));
        bwrap_args.push(home_target.display().to_string());
    }

    for wr in &validated.write_roots {
        let s = wr.display().to_string();
        bwrap_args.push(String::from("--bind"));
        bwrap_args.push(s.clone());
        bwrap_args.push(s);
    }

    if !masked_homes.is_empty() {
        append_bwrap_service_program_ro_bind(
            &mut bwrap_args,
            Path::new(program),
            &masked_homes,
            validated,
        );
    }

    for target in &post_bind_claude_masks {
        append_bwrap_mask(&mut bwrap_args, target, true, backend)?;
    }

    if let Some(bridge) = egress_bridge {
        bwrap_args.push(String::from("--bind"));
        bwrap_args.push(bridge.host_bridge_dir.display().to_string());
        bwrap_args.push(String::from(CONTAINER_EGRESS_BRIDGE_DIR));
    }

    Ok(bwrap_args)
}

fn collect_whole_home_mask_dirs(home_dir: Option<&Path>, write_roots: &[PathBuf]) -> Vec<PathBuf> {
    let Some(home) = home_dir else {
        return Vec::new();
    };
    if home.as_os_str().is_empty()
        || !home.is_absolute()
        || home
            .to_str()
            .is_none_or(|s| s.chars().any(char::is_control))
    {
        return Vec::new();
    }
    let mut variants = vec![normalize_curdir(home)];
    if let Ok(canon) = fs::canonicalize(home)
        && !variants.contains(&canon)
    {
        variants.push(canon);
    }
    let mut masked = Vec::new();
    for dir in variants {
        if write_roots
            .iter()
            .any(|wr| dir == *wr || dir.starts_with(wr))
        {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&dir)
            && meta.is_dir()
            && !meta.file_type().is_symlink()
        {
            masked.push(dir);
        }
    }
    masked
}

fn append_bwrap_service_program_ro_bind(
    bwrap_args: &mut Vec<String>,
    program: &Path,
    masked_homes: &[PathBuf],
    validated: &ValidatedIsolationPaths,
) {
    if !program.is_absolute() {
        return;
    }
    let mut candidates = vec![normalize_curdir(program)];
    if let Ok(canon) = fs::canonicalize(program)
        && !candidates.contains(&canon)
    {
        candidates.push(canon);
    }
    for cand in candidates {
        let under_masked_home = masked_homes.iter().any(|h| cand.starts_with(h));
        if !under_masked_home
            || validated.write_roots.iter().any(|wr| cand.starts_with(wr))
            || validated.deny_reads.iter().any(|d| cand.starts_with(d))
            || is_path_under_sensitive_home_subpath(&cand, masked_homes)
        {
            continue;
        }
        if let Ok(meta) = fs::metadata(&cand)
            && meta.is_file()
        {
            let s = cand.display().to_string();
            bwrap_args.push(String::from("--ro-bind"));
            bwrap_args.push(s.clone());
            bwrap_args.push(s);
        }
    }
}

fn is_path_under_sensitive_home_subpath(path: &Path, homes: &[PathBuf]) -> bool {
    for home in homes {
        if let Ok(rel) = path.strip_prefix(home)
            && is_relative_path_sensitive_home_subpath(rel)
        {
            return true;
        }
    }
    false
}

fn is_relative_path_sensitive_home_subpath(rel: &Path) -> bool {
    let rel_str = rel.to_string_lossy();
    let rel_lower = rel_str.to_ascii_lowercase();
    for sub in HOME_SENSITIVE_SUBPATHS {
        let sub_lower = sub.to_ascii_lowercase();
        if rel_lower == sub_lower || rel_lower.starts_with(&format!("{sub_lower}/")) {
            return true;
        }
    }
    false
}

fn collect_mask_target(
    out: &mut BTreeSet<PathBuf>,
    path: &Path,
    write_roots: &[PathBuf],
    backend: &'static str,
) -> Result<(), StrictIsolationError> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() {
        if let Ok(canon) = fs::canonicalize(path) {
            if write_roots
                .iter()
                .any(|wr| canon.starts_with(wr) || wr.starts_with(&canon))
            {
                return Err(StrictIsolationError::ObligationUnenforceable {
                    backend: String::from(backend),
                    reason: format!(
                        "lien symbolique protégé '{}' pointe vers une racine d'écriture",
                        path.display()
                    ),
                    remediation: String::from(
                        "Retirer le lien symbolique vers la racine de travail",
                    ),
                });
            }
            out.insert(canon);
        }
        return Ok(());
    }
    if meta.is_dir() || meta.is_file() {
        out.insert(path.to_path_buf());
    }
    Ok(())
}

fn collect_home_mask_targets(
    out: &mut BTreeSet<PathBuf>,
    home_dir: Option<&Path>,
    profile_kind: IsolationProfileKind,
    write_roots: &[PathBuf],
    backend: &'static str,
) -> Result<(), StrictIsolationError> {
    let Some(home) = home_dir else {
        return Ok(());
    };
    if home.as_os_str().is_empty()
        || home
            .to_str()
            .is_none_or(|s| s.chars().any(char::is_control))
    {
        return Ok(());
    }
    let mut home_variants = vec![normalize_curdir(home)];
    if let Ok(canon) = fs::canonicalize(home)
        && !home_variants.contains(&canon)
    {
        home_variants.push(canon);
    }

    let mut subpaths: Vec<&str> = HOME_SENSITIVE_SUBPATHS.to_vec();
    if profile_kind == IsolationProfileKind::BrowserEngine {
        subpaths.extend_from_slice(&BROWSER_SENSITIVE_HOME_SUBPATHS);
    }

    for base in &home_variants {
        for sub in &subpaths {
            let candidate = base.join(sub);
            if write_roots
                .iter()
                .any(|wr| candidate == *wr || candidate.starts_with(wr))
            {
                continue;
            }
            collect_mask_target(out, &candidate, write_roots, backend)?;
        }
    }
    Ok(())
}

fn collect_cwd_claude_entries(
    out: &mut BTreeSet<PathBuf>,
    cwd: &Path,
    backend: &'static str,
) -> Result<(), StrictIsolationError> {
    let norm = normalize_curdir(cwd);
    collect_claude_entries_in_dir(out, &norm, backend)?;
    if let Ok(canon) = fs::canonicalize(&norm)
        && canon != norm
    {
        collect_claude_entries_in_dir(out, &canon, backend)?;
    }
    Ok(())
}

fn collect_claude_entries_in_dir(
    out: &mut BTreeSet<PathBuf>,
    dir: &Path,
    backend: &'static str,
) -> Result<(), StrictIsolationError> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            continue;
        };
        let name = entry.file_name();
        if !name
            .to_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(CLAUDE_DIR_NAME))
        {
            continue;
        }
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path)
            && meta.file_type().is_symlink()
        {
            return Err(StrictIsolationError::ObligationUnenforceable {
                backend: String::from(backend),
                reason: format!(
                    "lien symbolique '{CLAUDE_DIR_NAME}' interdit dans '{}'",
                    dir.display()
                ),
                remediation: String::from(
                    "Supprimer ou isoler le lien symbolique .claude hors du répertoire assigné",
                ),
            });
        }
        out.insert(path);
    }
    Ok(())
}

fn append_bwrap_mask(
    bwrap_args: &mut Vec<String>,
    target: &Path,
    remount_ro_dir: bool,
    backend: &'static str,
) -> Result<(), StrictIsolationError> {
    let Ok(meta) = fs::symlink_metadata(target) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() {
        return Err(StrictIsolationError::ObligationUnenforceable {
            backend: String::from(backend),
            reason: format!(
                "impossible de masquer de manière sûre le lien symbolique '{}'",
                target.display()
            ),
            remediation: String::from(
                "Utiliser des chemins canoniques directs hors liens symboliques",
            ),
        });
    }
    let path_str = target.display().to_string();
    if meta.is_file() {
        bwrap_args.push(String::from("--ro-bind"));
        bwrap_args.push(String::from("/dev/null"));
        bwrap_args.push(path_str);
    } else if meta.is_dir() {
        bwrap_args.push(String::from("--tmpfs"));
        bwrap_args.push(path_str.clone());
        if remount_ro_dir {
            bwrap_args.push(String::from("--remount-ro"));
            bwrap_args.push(path_str);
        }
    }
    Ok(())
}

/// Expose les variables d'environnement du pont d'egress à l'intérieur du conteneur `--unshare-net`.
///
/// Sous `--unshare-net`, la loopback de l'hôte (`UNLEASH_EGRESS_PROXY_ADDR`) n'est pas joignable
/// directement : le mécanisme effectif monté dans le conteneur est le socket Unix
/// `UNLEASH_EGRESS_BRIDGE_SOCK` (`/run/unleash/egress/proxy.sock`), tandis que
/// `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` restent alignés avec l'URL du proxy hôte pour les
/// clients ou adaptateurs qui consomment ce contrat.
fn append_bwrap_egress_env(bwrap_args: &mut Vec<String>, bridge: &LinuxEgressBridgePlan) {
    let proxy_url = format!("http://{}", bridge.host_proxy_addr);
    for (key, val) in [
        (
            "UNLEASH_EGRESS_PROXY_ADDR",
            bridge.host_proxy_addr.to_string(),
        ),
        (
            "UNLEASH_EGRESS_BRIDGE_DIR",
            String::from(CONTAINER_EGRESS_BRIDGE_DIR),
        ),
        (
            "UNLEASH_EGRESS_BRIDGE_SOCK",
            bridge.container_socket_path.display().to_string(),
        ),
        ("HTTP_PROXY", proxy_url.clone()),
        ("HTTPS_PROXY", proxy_url.clone()),
        ("ALL_PROXY", proxy_url),
        ("NO_PROXY", String::new()),
    ] {
        bwrap_args.push(String::from("--setenv"));
        bwrap_args.push(String::from(key));
        bwrap_args.push(val);
    }
}

fn compute_linux_plan_digest(
    bwrap_args: &[String],
    seccomp_digest: &Sha256Digest,
    egress_bridge: Option<&LinuxEgressBridgePlan>,
    control_ports: &[u16],
) -> Sha256Digest {
    let mut payload = Vec::new();
    for arg in bwrap_args {
        payload.extend_from_slice(arg.as_bytes());
        payload.push(0);
    }
    payload.extend_from_slice(b"seccomp:");
    payload.extend_from_slice(seccomp_digest.as_raw_bytes());
    if let Some(bridge) = egress_bridge {
        payload.extend_from_slice(b"bridge:");
        payload.extend_from_slice(bridge.host_proxy_addr.to_string().as_bytes());
        payload.push(0);
    }
    for port in control_ports {
        payload.extend_from_slice(&port.to_le_bytes());
    }
    Sha256Digest::from_bytes(&payload)
}

fn validate_network_spec(
    spec: &StrictIsolationSpec,
    backend: &'static str,
) -> Result<Vec<u16>, StrictIsolationError> {
    if spec.profile_kind != IsolationProfileKind::BrowserEngine
        && !spec.extra_loopback_control_ports.is_empty()
    {
        return Err(StrictIsolationError::ObligationUnenforceable {
            backend: backend.to_owned(),
            reason: String::from("extra_loopback_control_ports réservé au profil browser_engine"),
            remediation: String::from("Retirer les ports loopback de contrôle du profil"),
        });
    }

    let mut ports = BTreeSet::new();
    if let Some(addr) = spec.egress_proxy_addr {
        if !addr.ip().is_loopback() {
            return Err(StrictIsolationError::ObligationUnenforceable {
                backend: backend.to_owned(),
                reason: format!("le proxy d'egress doit être loopback, reçu {}", addr.ip()),
                remediation: String::from("Configurer le proxy d'egress local sur 127.0.0.1/::1"),
            });
        }
        if addr.port() == 0 {
            return Err(StrictIsolationError::ObligationUnenforceable {
                backend: backend.to_owned(),
                reason: String::from("port 0 interdit pour le proxy d'egress"),
                remediation: String::from("Fournir le port effectif lié du proxy d'egress"),
            });
        }
        ports.insert(addr.port());
    }

    for &port in &spec.extra_loopback_control_ports {
        if port == 0 {
            return Err(StrictIsolationError::ObligationUnenforceable {
                backend: backend.to_owned(),
                reason: String::from("port loopback de contrôle 0 interdit"),
                remediation: String::from("Fournir exclusivement des ports loopback non nuls"),
            });
        }
        ports.insert(port);
    }

    Ok(ports.into_iter().collect())
}

fn dedup_sorted_ports(ports: &[u16]) -> Vec<u16> {
    ports
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn append_seatbelt_ipc_and_signal_rules(sbpl: &mut String) {
    // Bloquer les relais d'évasion hors sandbox (LaunchServices / lsd / AppleEvents) et confiner
    // l'envoi de signaux aux seuls processus du même sandbox Seatbelt (OPUS-186).
    sbpl.push_str("(deny mach-lookup\n");
    sbpl.push_str("  (global-name \"com.apple.coreservices.launchservicesd\")\n");
    sbpl.push_str("  (global-name-regex #\"^com\\.apple\\.lsd\\.\")\n");
    sbpl.push_str("  (global-name \"com.apple.coreservices.appleevents\")\n");
    sbpl.push_str(")\n");
    sbpl.push_str("(deny appleevent-send)\n");
    sbpl.push_str("(deny signal)\n");
    sbpl.push_str("(allow signal (target same-sandbox))\n");
}

fn append_seatbelt_read_denials(
    sbpl: &mut String,
    profile_kind: IsolationProfileKind,
    deny_reads: &[PathBuf],
    backend: &'static str,
) -> Result<(), StrictIsolationError> {
    use std::fmt::Write as _;

    sbpl.push_str("(deny file-read*\n");
    for path in deny_reads {
        let escaped = escape_sbpl_path(path, backend)?;
        let _ = writeln!(sbpl, "  (subpath \"{escaped}\")");
    }
    for fixed_subpath in [
        "/Library/Keychains",
        "/System/Volumes/Data/Library/Keychains",
        "/System/Library/Keychains",
        "/private/var/root/.ssh",
        "/private/var/root/Library/Keychains",
    ] {
        let _ = writeln!(sbpl, "  (subpath \"{fixed_subpath}\")");
        let ere = escape_ere_case_insensitive(fixed_subpath);
        let _ = writeln!(sbpl, "  (regex #\"^{ere}$\")");
        let _ = writeln!(sbpl, "  (regex #\"^{ere}/\")");
    }
    append_claude_ere_lines(sbpl);

    for sub in HOME_SENSITIVE_SUBPATHS {
        append_home_regex_denials(sbpl, sub);
    }
    if profile_kind == IsolationProfileKind::LocalManagedService {
        // Un service local géré n'a pas à lire le répertoire personnel utilisateur : refuser
        // tout $HOME par défaut, les racines assignées (et le binaire cible) étant ré-autorisées
        // ensuite par `append_nested_worktree_read_allows` avant le ré-interdit `.claude` (OPUS-187).
        for home_prefix in [
            "^/Users/[^/]+/",
            "^/System/Volumes/Data/Users/[^/]+/",
            "^/home/[^/]+/",
        ] {
            let _ = writeln!(sbpl, "  (regex #\"{home_prefix}\")");
        }
    }
    if profile_kind == IsolationProfileKind::BrowserEngine {
        for sub in BROWSER_SENSITIVE_HOME_SUBPATHS {
            append_home_regex_denials(sbpl, sub);
        }
    }
    sbpl.push_str(")\n");
    Ok(())
}

fn append_seatbelt_claude_read_denials(sbpl: &mut String) {
    sbpl.push_str("(deny file-read*\n");
    append_claude_ere_lines(sbpl);
    sbpl.push_str(")\n");
}

fn append_claude_ere_lines(sbpl: &mut String) {
    use std::fmt::Write as _;

    let claude_ere = escape_ere_case_insensitive(CLAUDE_DIR_NAME);
    let _ = writeln!(sbpl, "  (regex #\"/{claude_ere}$\")");
    let _ = writeln!(sbpl, "  (regex #\"/{claude_ere}/\")");
}

fn append_home_regex_denials(sbpl: &mut String, subpath: &str) {
    use std::fmt::Write as _;

    let escaped = escape_ere_case_insensitive(subpath);
    for home_prefix in [
        "^/Users/[^/]+/",
        "^/System/Volumes/Data/Users/[^/]+/",
        "^/home/[^/]+/",
    ] {
        let _ = writeln!(sbpl, "  (regex #\"{home_prefix}{escaped}$\")");
        let _ = writeln!(sbpl, "  (regex #\"{home_prefix}{escaped}/\")");
    }
}

fn escape_ere_case_insensitive(raw: &str) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(raw.len() * 4);
    for ch in raw.chars() {
        if ch.is_ascii_alphabetic() {
            let lower = ch.to_ascii_lowercase();
            let upper = ch.to_ascii_uppercase();
            let _ = write!(out, "[{lower}{upper}]");
        } else if ch == '.' {
            out.push_str("[.]");
        } else if matches!(
            ch,
            '+' | '*' | '?' | '^' | '$' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\'
        ) {
            out.push('\\');
            out.push(ch);
        } else {
            out.push(ch);
        }
    }
    out
}

fn append_nested_worktree_read_allows(
    sbpl: &mut String,
    profile_kind: IsolationProfileKind,
    validated: &ValidatedIsolationPaths,
    program: Option<&Path>,
    backend: &'static str,
) -> Result<(), StrictIsolationError> {
    use std::fmt::Write as _;

    let allow_subpaths: Vec<&PathBuf> = if profile_kind == IsolationProfileKind::LocalManagedService
    {
        validated.write_roots.iter().collect()
    } else {
        validated
            .write_roots
            .iter()
            .filter(|wr| {
                validated
                    .data_root_variants
                    .iter()
                    .any(|dr| wr.starts_with(dr) && *wr != dr)
            })
            .collect()
    };

    let mut allow_program_literals = Vec::new();
    if profile_kind == IsolationProfileKind::LocalManagedService
        && let Some(prog) = program
        && prog.is_absolute()
        && validate_no_claude_or_control(prog, backend).is_ok()
    {
        let mut variants = vec![normalize_curdir(prog)];
        if let Some(canon) = canonicalize_with_existing_prefix(prog)
            && validate_no_claude_or_control(&canon, backend).is_ok()
            && !variants.contains(&canon)
        {
            variants.push(canon);
        }
        for cand in variants {
            let under_home = strip_os_home_prefix(&cand);
            if let Some(rel) = under_home
                && !is_relative_path_sensitive_home_subpath(rel)
                && !validated.write_roots.iter().any(|wr| cand.starts_with(wr))
                && !validated.deny_reads.iter().any(|d| cand.starts_with(d))
            {
                allow_program_literals.push(cand);
            }
        }
    }

    if allow_subpaths.is_empty() && allow_program_literals.is_empty() {
        return Ok(());
    }
    sbpl.push_str("(allow file-read*\n");
    for path in allow_subpaths {
        let escaped = escape_sbpl_path(path, backend)?;
        let _ = writeln!(sbpl, "  (subpath \"{escaped}\")");
    }
    for path in allow_program_literals {
        let escaped = escape_sbpl_path(&path, backend)?;
        let _ = writeln!(sbpl, "  (literal \"{escaped}\")");
    }
    sbpl.push_str(")\n");
    Ok(())
}

fn strip_os_home_prefix(path: &Path) -> Option<&Path> {
    for root in [
        Path::new("/System/Volumes/Data/Users"),
        Path::new("/Users"),
        Path::new("/home"),
    ] {
        if let Ok(after_root) = path.strip_prefix(root) {
            let mut comps = after_root.components();
            if matches!(comps.next(), Some(Component::Normal(_))) {
                return Some(comps.as_path());
            }
        }
    }
    None
}

fn append_seatbelt_write_rules(
    sbpl: &mut String,
    write_roots: &[PathBuf],
    backend: &'static str,
) -> Result<(), StrictIsolationError> {
    use std::fmt::Write as _;

    sbpl.push_str("(deny file-write* (subpath \"/\"))\n");
    sbpl.push_str("(allow file-write*\n");
    for path in write_roots {
        let escaped = escape_sbpl_path(path, backend)?;
        let _ = writeln!(sbpl, "  (subpath \"{escaped}\")");
    }
    sbpl.push_str("  (literal \"/dev/null\")\n");
    sbpl.push_str("  (literal \"/dev/zero\")\n");
    sbpl.push_str("  (literal \"/dev/tty\")\n");
    sbpl.push_str("  (literal \"/dev/dtracehelper\")\n");
    sbpl.push_str(")\n");
    sbpl.push_str("(deny file-write*\n");
    append_claude_ere_lines(sbpl);
    sbpl.push_str(")\n");
    Ok(())
}

fn append_sbpl_network_rules(
    sbpl: &mut String,
    profile_kind: IsolationProfileKind,
    egress_proxy_addr: Option<SocketAddr>,
    control_ports: &[u16],
) {
    use std::fmt::Write as _;

    sbpl.push_str("(deny network*)\n");
    if !control_ports.is_empty() {
        for &port in control_ports {
            let _ = writeln!(sbpl, "(allow network-bind (local ip \"localhost:{port}\"))");
            let _ = writeln!(
                sbpl,
                "(allow network-inbound (local ip \"localhost:{port}\"))"
            );
        }
    } else if matches!(
        profile_kind,
        IsolationProfileKind::BrowserEngine | IsolationProfileKind::LocalManagedService
    ) {
        sbpl.push_str("(allow network-bind (local ip \"localhost:*\"))\n");
        sbpl.push_str("(allow network-inbound (local ip \"localhost:*\"))\n");
    }

    let mut outbound_ports: BTreeSet<u16> = control_ports.iter().copied().collect();
    if let Some(proxy_addr) = egress_proxy_addr {
        outbound_ports.insert(proxy_addr.port());
    }
    for port in outbound_ports {
        let _ = writeln!(
            sbpl,
            "(allow network-outbound (remote ip \"localhost:{port}\"))"
        );
    }
}

struct ValidatedIsolationPaths {
    write_roots: Vec<PathBuf>,
    data_root_variants: Vec<PathBuf>,
    deny_reads: Vec<PathBuf>,
}

fn resolve_and_validate_isolation_paths(
    spec: &StrictIsolationSpec,
    backend: &'static str,
) -> Result<ValidatedIsolationPaths, StrictIsolationError> {
    if spec.assigned_write_roots.is_empty() {
        return Err(StrictIsolationError::ObligationUnenforceable {
            backend: backend.to_owned(),
            reason: String::from("aucune racine d'écriture assignée"),
            remediation: String::from(
                "Assigner au moins un worktree ou répertoire temporaire dédié",
            ),
        });
    }

    let write_roots = resolve_strict_path_variants(&spec.assigned_write_roots, backend)?;
    let data_root_variants =
        resolve_strict_path_variants(std::slice::from_ref(&spec.data_root), backend)?;

    let mut non_overlappable = Vec::new();
    non_overlappable.extend(resolve_strict_path_variants(
        std::slice::from_ref(&spec.socket_dir),
        backend,
    )?);
    non_overlappable.extend(resolve_strict_path_variants(&spec.keychain_paths, backend)?);
    non_overlappable.extend(resolve_strict_path_variants(
        &spec.declared_credential_paths,
        backend,
    )?);
    non_overlappable.extend(resolve_strict_path_variants(
        std::slice::from_ref(&spec.profile_output_dir),
        backend,
    )?);

    for wr in &write_roots {
        for data_path in &data_root_variants {
            if data_path.starts_with(wr) {
                return Err(StrictIsolationError::ObligationUnenforceable {
                    backend: backend.to_owned(),
                    reason: format!(
                        "racine d'écriture '{}' englobe ou égale data_root '{}'",
                        wr.display(),
                        data_path.display()
                    ),
                    remediation: String::from("Séparer la racine d'écriture de data_root"),
                });
            }
        }
        for forbidden in &non_overlappable {
            if forbidden.starts_with(wr) || wr.starts_with(forbidden) {
                return Err(StrictIsolationError::ObligationUnenforceable {
                    backend: backend.to_owned(),
                    reason: format!(
                        "racine d'écriture '{}' chevauche le répertoire protégé '{}'",
                        wr.display(),
                        forbidden.display()
                    ),
                    remediation: String::from(
                        "Séparer strictement les racines d'écriture des répertoires de sockets, profils, trousseaux et credentials",
                    ),
                });
            }
        }
    }

    let mut deny_reads = data_root_variants.clone();
    for item in non_overlappable {
        push_unique_path(&mut deny_reads, item);
    }
    Ok(ValidatedIsolationPaths {
        write_roots,
        data_root_variants,
        deny_reads,
    })
}

fn resolve_strict_path_variants(
    paths: &[PathBuf],
    backend: &'static str,
) -> Result<Vec<PathBuf>, StrictIsolationError> {
    let mut out = Vec::new();
    for raw in paths {
        validate_raw_strict_path(raw, backend)?;
        let lexical = normalize_curdir(raw);
        let canonical = canonicalize_with_existing_prefix(&lexical);
        push_unique_path(&mut out, lexical);
        if let Some(c) = canonical {
            validate_no_claude_or_control(&c, backend)?;
            push_unique_path(&mut out, c);
        }
    }
    Ok(out)
}

fn validate_raw_strict_path(
    path: &Path,
    backend: &'static str,
) -> Result<(), StrictIsolationError> {
    if !path.is_absolute() {
        return Err(StrictIsolationError::ObligationUnenforceable {
            backend: backend.to_owned(),
            reason: format!("chemin strict non absolu : '{}'", path.display()),
            remediation: String::from("Fournir exclusivement des chemins absolus"),
        });
    }
    for comp in path.components() {
        if comp == Component::ParentDir {
            return Err(StrictIsolationError::ObligationUnenforceable {
                backend: backend.to_owned(),
                reason: format!(
                    "traversée '..' interdite dans le chemin strict '{}'",
                    path.display()
                ),
                remediation: String::from(
                    "Résoudre et assainir le chemin avant d'invoquer l'isolation",
                ),
            });
        }
    }
    validate_no_claude_or_control(path, backend)
}

fn validate_no_claude_or_control(
    path: &Path,
    backend: &'static str,
) -> Result<(), StrictIsolationError> {
    let s = path
        .to_str()
        .ok_or_else(|| StrictIsolationError::ObligationUnenforceable {
            backend: backend.to_owned(),
            reason: String::from("chemin non UTF-8 invalide pour profil d'isolation"),
            remediation: String::from("Utiliser des chemins UTF-8 valides"),
        })?;
    if s.chars().any(char::is_control) {
        return Err(StrictIsolationError::ObligationUnenforceable {
            backend: backend.to_owned(),
            reason: format!("caractère de contrôle interdit dans le chemin '{s}'"),
            remediation: String::from("Nettoyer les caractères de contrôle des chemins"),
        });
    }
    for comp in path.components() {
        if let Component::Normal(segment) = comp
            && segment
                .to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(CLAUDE_DIR_NAME))
        {
            return Err(StrictIsolationError::ObligationUnenforceable {
                backend: backend.to_owned(),
                reason: format!("chemin interdit sous '{CLAUDE_DIR_NAME}/' : '{s}'"),
                remediation: String::from(
                    "Déplacer les chemins runtime hors du dossier documentaire .claude/",
                ),
            });
        }
    }
    Ok(())
}

fn normalize_curdir(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        if comp != Component::CurDir {
            out.push(comp);
        }
    }
    out
}

fn push_unique_path(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.contains(&path) {
        list.push(path);
    }
}

fn canonicalize_with_existing_prefix(path: &Path) -> Option<PathBuf> {
    let mut suffix = Vec::new();
    let mut cursor = path;
    loop {
        if let Ok(canon) = fs::canonicalize(cursor) {
            let mut full = canon;
            for part in suffix.into_iter().rev() {
                full.push(part);
            }
            return Some(full);
        }
        let name = cursor.file_name()?;
        suffix.push(name.to_os_string());
        cursor = cursor.parent()?;
    }
}

fn escape_sbpl_path(path: &Path, backend: &'static str) -> Result<String, StrictIsolationError> {
    validate_no_claude_or_control(path, backend)?;
    let s = path
        .to_str()
        .ok_or_else(|| StrictIsolationError::ObligationUnenforceable {
            backend: backend.to_owned(),
            reason: String::from("chemin non UTF-8 invalide pour profil Seatbelt"),
            remediation: String::from("Utiliser des chemins UTF-8 valides"),
        })?;
    Ok(s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.permissions().mode() & 0o111) != 0
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn eval_cbpf_with_arg0(insns: &[[u8; 8]], arch: u32, nr: u32, arg0: u32) -> u32 {
        let mut pc = 0_usize;
        let mut acc = 0_u32;
        for _step in 0..1024 {
            let raw = insns[pc];
            let code = u16::from_le_bytes([raw[0], raw[1]]);
            let jt = usize::from(raw[2]);
            let jf = usize::from(raw[3]);
            let k = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
            pc += 1;
            match code {
                0x20 => {
                    acc = match k {
                        0 => nr,
                        4 => arch,
                        16 => arg0,
                        _ => panic!("unexpected seccomp_data offset {k}"),
                    };
                }
                0x54 => acc &= k,
                0x15 => pc += if acc == k { jt } else { jf },
                0x35 => pc += if acc >= k { jt } else { jf },
                0x06 => return k,
                other => panic!("unexpected BPF opcode {other:#x}"),
            }
        }
        panic!("BPF program did not terminate");
    }

    fn eval_cbpf(insns: &[[u8; 8]], arch: u32, nr: u32) -> u32 {
        eval_cbpf_with_arg0(insns, arch, nr, 0)
    }

    #[test]
    fn seccomp_filter_bytecode_is_valid_little_endian_and_blocks_x32() {
        let f1 = LinuxSeccompFilter::for_arch(LinuxSeccompArch::X86_64).unwrap();
        let f2 = LinuxSeccompFilter::for_arch(LinuxSeccompArch::X86_64).unwrap();
        assert_eq!(f1, f2);
        assert_eq!(f1.to_bpf_bytes().len(), f1.bpf_instructions.len() * 8);

        // Vérifie encodage little-endian explicite et opcodes attendus.
        assert_eq!(
            f1.bpf_instructions[0],
            [0x20, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00]
        );
        let len = f1.bpf_instructions.len();
        assert_eq!(
            f1.bpf_instructions[len - 2],
            encode_sock_filter(0x06, 0, 0, 0x7FFF_0000)
        );
        assert_eq!(
            f1.bpf_instructions[len - 1],
            encode_sock_filter(0x06, 0, 0, 0x0005_0001)
        );

        // Exécution symbolique cBPF sur x86_64 :
        // 1. Mauvais AUDIT_ARCH -> SECCOMP_RET_KILL_THREAD (0)
        assert_eq!(eval_cbpf(&f1.bpf_instructions, 0xC000_00B7, 0), 0x0000_0000);
        // 2. ABI x32 (nr >= 0x4000_0000) -> SECCOMP_RET_ERRNO(EPERM) (0x0005_0001)
        assert_eq!(
            eval_cbpf(&f1.bpf_instructions, 0xC000_003E, 0x4000_0001),
            0x0005_0001
        );
        // 3. Syscalls bloqués (ptrace=101, keyctl=250) -> EPERM
        assert_eq!(
            eval_cbpf(&f1.bpf_instructions, 0xC000_003E, 101),
            0x0005_0001
        );
        assert_eq!(
            eval_cbpf(&f1.bpf_instructions, 0xC000_003E, 250),
            0x0005_0001
        );
        // 4. Syscall bénin (read=0) -> SECCOMP_RET_ALLOW (0x7FFF_0000)
        assert_eq!(eval_cbpf(&f1.bpf_instructions, 0xC000_003E, 0), 0x7FFF_0000);

        let arm = LinuxSeccompFilter::for_arch(LinuxSeccompArch::Aarch64).unwrap();
        assert_eq!(
            eval_cbpf(&arm.bpf_instructions, 0xC000_00B7, 40),
            0x0005_0001
        );
        assert_eq!(
            eval_cbpf(&arm.bpf_instructions, 0xC000_00B7, 219),
            0x0005_0001
        );
        assert_eq!(
            eval_cbpf(&arm.bpf_instructions, 0xC000_00B7, 63),
            0x7FFF_0000
        );
    }

    #[test]
    fn ere_case_insensitive_escaping_escapes_dots_and_metacharacters() {
        assert_eq!(
            escape_ere_case_insensitive(".claude"),
            "[.][cC][lL][aA][uU][dD][eE]"
        );
        assert_eq!(
            escape_ere_case_insensitive(".local/share"),
            "[.][lL][oO][cC][aA][lL]/[sS][hH][aA][rR][eE]"
        );
    }

    #[test]
    fn loopback_port_validation_rejects_zero_and_non_loopback() {
        let spec = StrictIsolationSpec {
            profile_kind: IsolationProfileKind::BrowserEngine,
            assigned_write_roots: vec![PathBuf::from("/tmp/w")],
            data_root: PathBuf::from("/tmp/d"),
            socket_dir: PathBuf::from("/tmp/s"),
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))),
            extra_loopback_control_ports: vec![9222],
            profile_output_dir: PathBuf::from("/tmp/p"),
        };
        assert!(matches!(
            validate_network_spec(&spec, "test"),
            Err(StrictIsolationError::ObligationUnenforceable { .. })
        ));
    }

    #[test]
    fn local_managed_service_allows_loopback_bind_only_and_workspace_denies_bind() {
        let mut base = StrictIsolationSpec {
            profile_kind: IsolationProfileKind::LocalManagedService,
            assigned_write_roots: vec![PathBuf::from("/tmp/svc-w")],
            data_root: PathBuf::from("/tmp/svc-d"),
            socket_dir: PathBuf::from("/tmp/svc-s"),
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: None,
            extra_loopback_control_ports: vec![],
            profile_output_dir: PathBuf::from("/tmp/svc-p"),
        };

        let svc_sbpl = render_macos_seatbelt_profile(&base).unwrap();
        assert!(svc_sbpl.contains("(deny network*)"));
        assert!(svc_sbpl.contains("(allow network-bind (local ip \"localhost:*\"))"));
        assert!(svc_sbpl.contains("(allow network-inbound (local ip \"localhost:*\"))"));
        assert!(!svc_sbpl.contains("network-outbound"));
        assert!(svc_sbpl.contains("[.][cC][lL][aA][uU][dD][eE]"));

        base.profile_kind = IsolationProfileKind::WorkspaceCommand;
        let ws_sbpl = render_macos_seatbelt_profile(&base).unwrap();
        assert!(ws_sbpl.contains("(deny network*)"));
        assert!(!ws_sbpl.contains("network-bind"));
        assert!(!ws_sbpl.contains("network-inbound"));
        assert!(!ws_sbpl.contains("network-outbound"));
    }

    #[test]
    fn opus_184_seccomp_blocks_clone_namespaces_clone3_mount_api_and_io_uring() {
        const ALLOW: u32 = 0x7FFF_0000;
        const EPERM: u32 = 0x0005_0001;
        const ENOSYS: u32 = 0x0005_0026;
        const CLONE_THREAD_FLAGS: u32 = 0x003D_0F00; // CLONE_VM|FS|FILES|SIGHAND|THREAD|SYSVSEM|SETTLS|PARENT_SETTID|CHILD_CLEARTID
        const CLONE_FORK_WITH_SIGCHLD: u32 = 0x0120_0011; // CLONE_CHILD_CLEARTID|CLONE_CHILD_SETTID|SIGCHLD (includes 0x11)
        const CLONE_SIG_0X80: u32 = 0x0000_0080; // low byte is CSIGNAL, never CLONE_NEWTIME
        const CLONE_NEW_FLAGS: [u32; 7] = [
            0x0002_0000, // CLONE_NEWNS
            0x0200_0000, // CLONE_NEWCGROUP
            0x0400_0000, // CLONE_NEWUTS
            0x0800_0000, // CLONE_NEWIPC
            0x1000_0000, // CLONE_NEWUSER
            0x2000_0000, // CLONE_NEWPID
            0x4000_0000, // CLONE_NEWNET
        ];

        let x86 = LinuxSeccompFilter::for_arch(LinuxSeccompArch::X86_64).unwrap();
        let arm = LinuxSeccompFilter::for_arch(LinuxSeccompArch::Aarch64).unwrap();

        for (filter, arch_id, clone_nr, extra_blocked) in [
            (
                &x86,
                0xC000_003E_u32,
                56_u32,
                &[
                    172_u32, 173, 298, 303, 312, 425, 426, 427, 428, 429, 430, 431, 432, 433, 438,
                    442,
                ][..],
            ),
            (
                &arm,
                0xC000_00B7_u32,
                220_u32,
                &[
                    241_u32, 264, 272, 425, 426, 427, 428, 429, 430, 431, 432, 433, 438, 442,
                ][..],
            ),
        ] {
            // clone3 (435) -> ENOSYS so glibc cleanly falls back to clone(2)
            assert_eq!(
                eval_cbpf_with_arg0(&filter.bpf_instructions, arch_id, 435, 0),
                ENOSYS,
                "clone3 must return ENOSYS on arch {arch_id:#x}"
            );
            assert!(filter.blocked_syscalls.contains(&"clone3"));

            // Normal clone (threads / fork / CSIGNAL including bit 0x80) -> ALLOW
            assert_eq!(
                eval_cbpf_with_arg0(
                    &filter.bpf_instructions,
                    arch_id,
                    clone_nr,
                    CLONE_THREAD_FLAGS
                ),
                ALLOW
            );
            assert_eq!(
                eval_cbpf_with_arg0(
                    &filter.bpf_instructions,
                    arch_id,
                    clone_nr,
                    CLONE_FORK_WITH_SIGCHLD
                ),
                ALLOW
            );
            assert_eq!(
                eval_cbpf_with_arg0(&filter.bpf_instructions, arch_id, clone_nr, CLONE_SIG_0X80),
                ALLOW
            );

            // clone with any CLONE_NEW* bit -> EPERM
            for flag in CLONE_NEW_FLAGS {
                assert_eq!(
                    eval_cbpf_with_arg0(
                        &filter.bpf_instructions,
                        arch_id,
                        clone_nr,
                        CLONE_FORK_WITH_SIGCHLD | flag
                    ),
                    EPERM,
                    "clone flag {flag:#x} must be denied with EPERM on arch {arch_id:#x}"
                );
            }

            // New mount API, io_uring, perf_event_open, pidfd_getfd, name_to_handle_at, kcmp, iopl/ioperm -> EPERM
            for &nr in extra_blocked {
                assert_eq!(
                    eval_cbpf_with_arg0(&filter.bpf_instructions, arch_id, nr, 0),
                    EPERM,
                    "syscall nr={nr} must be denied with EPERM on arch {arch_id:#x}"
                );
            }
        }
    }

    #[test]
    fn opus_184_bwrap_plan_disables_nested_user_namespaces() {
        // bwrap plan must disable nested user namespaces explicitly
        let spec = StrictIsolationSpec {
            profile_kind: IsolationProfileKind::WorkspaceCommand,
            assigned_write_roots: vec![PathBuf::from("/tmp/opus184-w")],
            data_root: PathBuf::from("/tmp/opus184-d"),
            socket_dir: PathBuf::from("/tmp/opus184-s"),
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: None,
            extra_loopback_control_ports: vec![],
            profile_output_dir: PathBuf::from("/tmp/opus184-p"),
        };
        let plan = build_linux_bwrap_plan_with_context(
            "/bin/echo",
            &[],
            &BTreeMap::new(),
            &spec,
            LinuxSeccompArch::X86_64,
            None,
            None,
        )
        .unwrap();
        assert!(plan.bwrap_args.contains(&String::from("--disable-userns")));
        assert!(
            plan.bwrap_args
                .contains(&String::from("--assert-userns-disabled"))
        );
    }

    #[test]
    fn opus_185_bwrap_unconditionally_masks_run_tmp_and_var_tmp() {
        let base_spec = |egress: Option<SocketAddr>| StrictIsolationSpec {
            profile_kind: IsolationProfileKind::LocalManagedService,
            assigned_write_roots: vec![PathBuf::from("/tmp/opus185-w")],
            data_root: PathBuf::from("/tmp/opus185-d"),
            socket_dir: PathBuf::from("/tmp/opus185-s"),
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: egress,
            extra_loopback_control_ports: vec![],
            profile_output_dir: PathBuf::from("/tmp/opus185-p"),
        };

        for egress in [None, Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 18080)))] {
            let spec = base_spec(egress);
            let plan = build_linux_bwrap_plan_with_context(
                "/bin/echo",
                &[],
                &BTreeMap::new(),
                &spec,
                LinuxSeccompArch::X86_64,
                None,
                None,
            )
            .unwrap();
            let bind_write_pos = plan
                .bwrap_args
                .windows(3)
                .position(|w| w == ["--bind", "/tmp/opus185-w", "/tmp/opus185-w"])
                .expect("assigned write root bind expected");
            for dir in ["/run", "/tmp", "/var/tmp"] {
                let pos = plan
                    .bwrap_args
                    .windows(2)
                    .position(|w| w == ["--tmpfs", dir])
                    .unwrap_or_else(|| {
                        panic!(
                            "missing unconditional --tmpfs {dir} (egress={egress:?}): {:?}",
                            plan.bwrap_args
                        )
                    });
                assert!(
                    pos < bind_write_pos,
                    "--tmpfs {dir} ({pos}) must precede write root bind ({bind_write_pos})"
                );
            }
        }
    }

    #[test]
    fn opus_186_seatbelt_profile_confines_mach_appleevents_signals_and_ttys() {
        let spec = StrictIsolationSpec {
            profile_kind: IsolationProfileKind::LocalManagedService,
            assigned_write_roots: vec![PathBuf::from("/tmp/opus186-w")],
            data_root: PathBuf::from("/tmp/opus186-d"),
            socket_dir: PathBuf::from("/tmp/opus186-s"),
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: None,
            extra_loopback_control_ports: vec![],
            profile_output_dir: PathBuf::from("/tmp/opus186-p"),
        };
        let sbpl = render_macos_seatbelt_profile(&spec).unwrap();
        assert!(
            sbpl.contains("com.apple.coreservices.launchservicesd"),
            "LaunchServices mach-lookup must be denied:\n{sbpl}"
        );
        assert!(
            sbpl.contains("com\\.apple\\.lsd\\."),
            "lsd mach-lookup regex must be denied:\n{sbpl}"
        );
        assert!(
            sbpl.contains("com.apple.coreservices.appleevents"),
            "AppleEvents mach-lookup must be denied:\n{sbpl}"
        );
        assert!(
            sbpl.contains("(deny appleevent-send)"),
            "appleevent-send must be denied:\n{sbpl}"
        );
        assert!(
            sbpl.contains("(deny signal)\n(allow signal (target same-sandbox))"),
            "signal must be confined to same-sandbox:\n{sbpl}"
        );
        assert!(
            !sbpl.contains("/dev/ttys[0-9]+"),
            "arbitrary /dev/ttys* write access must be removed:\n{sbpl}"
        );
        assert!(sbpl.contains("(literal \"/dev/tty\")"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn opus_186_macos_sandbox_exec_blocks_signaling_sibling_process() {
        let sandbox_exec = Path::new(DEFAULT_MACOS_SANDBOX_EXEC_PATH);
        if !is_executable_file(sandbox_exec) {
            return;
        }
        let base = std::env::temp_dir().join(format!(
            "unleash-opus186-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let work = base.join("work");
        let data = base.join("data");
        let sock = base.join("sock");
        let prof = base.join("prof");
        for d in [&work, &data, &sock, &prof] {
            fs::create_dir_all(d).unwrap();
        }
        let spec = StrictIsolationSpec {
            profile_kind: IsolationProfileKind::LocalManagedService,
            assigned_write_roots: vec![work],
            data_root: data,
            socket_dir: sock,
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: None,
            extra_loopback_control_ports: vec![],
            profile_output_dir: prof.clone(),
        };
        let sbpl = render_macos_seatbelt_profile(&spec).unwrap();
        let sbpl_path = prof.join("strict.sb");
        fs::write(&sbpl_path, &sbpl).unwrap();

        let mut sibling = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let sibling_pid = sibling.id();

        let out = Command::new(sandbox_exec)
            .arg("-f")
            .arg(&sbpl_path)
            .arg("/bin/kill")
            .arg("-0")
            .arg(sibling_pid.to_string())
            .stdin(Stdio::null())
            .output()
            .unwrap();

        let _ = sibling.kill();
        let _ = sibling.wait();
        let _ = fs::remove_dir_all(&base);

        assert!(
            !out.status.success(),
            "Seatbelt strict child must NOT be able to signal sibling process pid={sibling_pid} (stderr={})",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn opus_187_home_masking_covers_credential_stores_and_local_managed_service() {
        let base = std::env::temp_dir().join(format!(
            "unleash-opus187-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let home = base.join("home-user");
        let work = home.join("worktree");
        let data = base.join("data");
        let sock = base.join("sock");
        let prof = base.join("prof");
        for d in [&home, &work, &data, &sock, &prof] {
            fs::create_dir_all(d).unwrap();
        }
        let cases = [
            (".cargo/credentials.toml", ".cargo/credentials.toml"),
            (".vault-token", ".vault-token"),
            (".azure/msal_token_cache.json", ".azure"),
            (".terraform.d/credentials.tfrc.json", ".terraform.d"),
            (".pgpass", ".pgpass"),
            (".my.cnf", ".my.cnf"),
            (".bash_history", ".bash_history"),
            (".zsh_history", ".zsh_history"),
            (".m2/settings.xml", ".m2/settings.xml"),
            (".gradle/gradle.properties", ".gradle/gradle.properties"),
            (".yarnrc.yml", ".yarnrc.yml"),
            (".oci/config", ".oci"),
            (".password-store/prod.gpg", ".password-store"),
            (".gem/credentials", ".gem/credentials"),
            (".s3cfg", ".s3cfg"),
            (".boto", ".boto"),
            (".databrickscfg", ".databrickscfg"),
            (".Xauthority", ".Xauthority"),
        ];
        for (rel, _) in cases {
            let p = home.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&p, b"secret-canary").unwrap();
        }

        let ws_spec = StrictIsolationSpec {
            profile_kind: IsolationProfileKind::WorkspaceCommand,
            assigned_write_roots: vec![work.clone()],
            data_root: data,
            socket_dir: sock,
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: None,
            extra_loopback_control_ports: vec![],
            profile_output_dir: prof,
        };
        let ws_plan = build_linux_bwrap_plan_with_context(
            "/bin/echo",
            &[],
            &BTreeMap::new(),
            &ws_spec,
            LinuxSeccompArch::X86_64,
            Some(&home),
            Some(&work),
        )
        .unwrap();
        for (_, expected_sub) in cases {
            let full = home.join(expected_sub).display().to_string();
            assert!(
                ws_plan.bwrap_args.iter().any(|arg| arg == &full),
                "WorkspaceCommand bwrap must mask {expected_sub} ({full}): {:?}",
                ws_plan.bwrap_args
            );
        }

        let ws_sbpl = render_macos_seatbelt_profile(&ws_spec).unwrap();
        for token in [
            "[cC][aA][rR][gG][oO]/[cC][rR][eE][dD][eE][nN][tT][iI][aA][lL][sS][.][tT][oO][mM][lL]",
            "[.][vV][aA][uU][lL][tT]-[tT][oO][kK][eE][nN]",
            "[.][pP][gG][pP][aA][sS][sS]",
            "[.][xX][aA][uU][tT][hH][oO][rR][iI][tT][yY]",
        ] {
            assert!(
                ws_sbpl.contains(token),
                "SBPL must deny sensitive HOME subpath regex {token}"
            );
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn opus_187_local_managed_service_masks_whole_home_and_reallows_write_root() {
        let base = std::env::temp_dir().join(format!(
            "unleash-opus187-svc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let home = base.join("home-user");
        let work = home.join("worktree");
        let data = base.join("data");
        let sock = base.join("sock");
        let prof = base.join("prof");
        for d in [&home, &work, &data, &sock, &prof] {
            fs::create_dir_all(d).unwrap();
        }
        // LocalManagedService doit masquer $HOME entier (tmpfs $HOME avant --bind write_root,
        // et regex ^/Users/[^/]+/ dans SBPL avec ré-autorisation des seules racines assignées).
        let svc_spec = StrictIsolationSpec {
            profile_kind: IsolationProfileKind::LocalManagedService,
            assigned_write_roots: vec![work.clone()],
            data_root: data,
            socket_dir: sock,
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: None,
            extra_loopback_control_ports: vec![],
            profile_output_dir: prof,
        };
        let svc_plan = build_linux_bwrap_plan_with_context(
            "/bin/echo",
            &[],
            &BTreeMap::new(),
            &svc_spec,
            LinuxSeccompArch::X86_64,
            Some(&home),
            Some(&work),
        )
        .unwrap();
        let home_str = home.display().to_string();
        let work_str = work.display().to_string();
        let tmpfs_home_pos = svc_plan
            .bwrap_args
            .windows(2)
            .position(|w| w == ["--tmpfs", &home_str])
            .unwrap_or_else(|| {
                panic!(
                    "LocalManagedService bwrap must mount --tmpfs {home_str}: {:?}",
                    svc_plan.bwrap_args
                )
            });
        let bind_work_pos = svc_plan
            .bwrap_args
            .windows(3)
            .position(|w| w == ["--bind", &work_str, &work_str])
            .expect("assigned write_root must be re-bound after --tmpfs $HOME");
        assert!(tmpfs_home_pos < bind_work_pos);

        let svc_sbpl = render_macos_seatbelt_profile(&svc_spec).unwrap();
        assert!(
            svc_sbpl.contains("(regex #\"^/Users/[^/]+/\")"),
            "LocalManagedService SBPL must deny whole /Users/<user>/ by default:\n{svc_sbpl}"
        );
        assert!(
            svc_sbpl.contains("(regex #\"^/home/[^/]+/\")"),
            "LocalManagedService SBPL must deny whole /home/<user>/ by default:\n{svc_sbpl}"
        );
        assert!(
            svc_sbpl.contains(&format!("(subpath \"{work_str}\")")),
            "LocalManagedService SBPL must re-allow assigned write_root:\n{svc_sbpl}"
        );

        let _ = fs::remove_dir_all(&base);
    }
}
