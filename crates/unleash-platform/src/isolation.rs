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
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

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

const HOME_SENSITIVE_SUBPATHS: [&str; 17] = [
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
    /// Commande, build, test ou terminal interactif borné au worktree/racine assignée.
    WorkspaceCommand,
    /// Profil dédié au moteur navigateur (`BrowserPort`), incluant ports loopback de contrôle.
    BrowserEngine,
}

/// Spécification des frontières à imposer en mode `strict` (`Q-05`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrictIsolationSpec {
    /// Profil demandé (`WorkspaceCommand` ou `BrowserEngine`).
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
                ("bpf", 321),
                ("userfaultfd", 323),
                ("open_by_handle_at", 304),
                ("unshare", 272),
                ("setns", 308),
                ("reboot", 169),
                ("swapon", 167),
                ("swapoff", 168),
                ("process_vm_readv", 310),
                ("process_vm_writev", 311),
                ("add_key", 248),
                ("request_key", 249),
                ("keyctl", 250),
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
                ("open_by_handle_at", 265),
                ("unshare", 97),
                ("setns", 268),
                ("reboot", 142),
                ("swapon", 224),
                ("swapoff", 225),
                ("process_vm_readv", 270),
                ("process_vm_writev", 271),
                ("add_key", 217),
                ("request_key", 218),
                ("keyctl", 219),
            ],
        }
    }
}

/// Filtre `seccomp-bpf` classique généré de manière déterministe en Rust pur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxSeccompFilter {
    /// Architecture ciblée par les numéros d'appels système et `AUDIT_ARCH`.
    pub arch: LinuxSeccompArch,
    /// Noms des appels système bloqués (`EPERM`).
    pub blocked_syscalls: Vec<&'static str>,
    /// Instructions `struct sock_filter` encodées en octets (`[u16 code, u8 jt, u8 jf, u32 k]`).
    pub bpf_instructions: Vec<[u8; 8]>,
    /// Empreinte `SHA-256` du programme BPF généré.
    pub digest: Sha256Digest,
}

impl LinuxSeccompFilter {
    /// Construit le filtre `seccomp-bpf` déterministe pour `arch`.
    #[must_use]
    pub fn for_arch(arch: LinuxSeccompArch) -> Self {
        const BPF_LD_W_ABS: u16 = 0x20;
        const BPF_JMP_JEQ_K: u16 = 0x15;
        const BPF_RET_K: u16 = 0x06;
        const SECCOMP_RET_KILL_THREAD: u32 = 0x0000_0000;
        const SECCOMP_RET_ERRNO_EPERM: u32 = 0x0005_0001;
        const SECCOMP_RET_ALLOW: u32 = 0x7FFF_0000;

        let table = arch.blocked_syscall_table();
        let count = table.len();
        let mut insns = Vec::with_capacity(count + 6);
        insns.push(encode_sock_filter(BPF_LD_W_ABS, 0, 0, 4));
        insns.push(encode_sock_filter(BPF_JMP_JEQ_K, 1, 0, arch.audit_arch()));
        insns.push(encode_sock_filter(
            BPF_RET_K,
            0,
            0,
            SECCOMP_RET_KILL_THREAD,
        ));
        insns.push(encode_sock_filter(BPF_LD_W_ABS, 0, 0, 0));

        let mut blocked_syscalls = Vec::with_capacity(count);
        for (idx, &(name, nr)) in table.iter().enumerate() {
            let jump_to_deny = u8::try_from(count.saturating_sub(idx)).unwrap_or(1);
            insns.push(encode_sock_filter(BPF_JMP_JEQ_K, jump_to_deny, 0, nr));
            blocked_syscalls.push(name);
        }
        insns.push(encode_sock_filter(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW));
        insns.push(encode_sock_filter(BPF_RET_K, 0, 0, SECCOMP_RET_ERRNO_EPERM));

        let mut flat = Vec::with_capacity(insns.len() * 8);
        for insn in &insns {
            flat.extend_from_slice(insn);
        }
        let digest = Sha256Digest::from_bytes(&flat);

        Self {
            arch,
            blocked_syscalls,
            bpf_instructions: insns,
            digest,
        }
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
    let [c0, c1] = code.to_ne_bytes();
    let [k0, k1, k2, k3] = k.to_ne_bytes();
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
    #[must_use]
    pub fn args_with_seccomp_fd(&self, fd: i32) -> Vec<String> {
        let mut out = Vec::with_capacity(self.bwrap_args.len() + 2);
        let mut inserted = false;
        for arg in &self.bwrap_args {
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
        out
    }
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
    fn preflight_macos_seatbelt(&self, sandbox_exec: &Path) -> Result<String, StrictIsolationError>;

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

fn run_linux_bwrap_preflight(bwrap_path: &Path) -> Result<String, StrictIsolationError> {
    if !is_executable_file(bwrap_path) {
        return Err(StrictIsolationError::StrictIsolationUnavailable {
            backend: String::from("linux-bubblewrap"),
            reason: format!(
                "exécutable bubblewrap '{}' introuvable ou non exécutable",
                bwrap_path.display()
            ),
            backend_missing: true,
            remediation: String::from(
                "Installer bubblewrap (bwrap) ou repasser explicitement le projet en mode standard",
            ),
        });
    }

    let probe_target = if Path::new("/bin/true").exists() {
        "/bin/true"
    } else {
        "/usr/bin/true"
    };

    let output = Command::new(bwrap_path)
        .args([
            "--unshare-all",
            "--unshare-net",
            "--ro-bind",
            "/",
            "/",
            "--die-with-parent",
            probe_target,
        ])
        .env_clear()
        .output();

    match output {
        Ok(out) if out.status.success() => Ok(String::from("linux-bwrap-unshare-net-v1")),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            let reason = if stderr.is_empty() {
                format!(
                    "bwrap --unshare-all --unshare-net refusé ({})",
                    out.status
                )
            } else {
                format!(
                    "bwrap --unshare-all --unshare-net refusé ({}) : {stderr}",
                    out.status
                )
            };
            Err(StrictIsolationError::StrictIsolationUnavailable {
                backend: String::from("linux-bubblewrap"),
                reason,
                backend_missing: false,
                remediation: String::from(
                    "Activer les espaces de noms utilisateur/réseau ou repasser explicitement le projet en mode standard",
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
            reason: format!("impossible d'exécuter bwrap : {err}"),
            backend_missing: false,
            remediation: String::from(
                "Activer les espaces de noms utilisateur/réseau ou repasser explicitement le projet en mode standard",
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
    const BACKEND: &str = "macos-seatbelt";
    let ports = validate_network_spec(spec, BACKEND)?;
    let validated = resolve_and_validate_isolation_paths(spec, BACKEND)?;

    let mut sbpl = String::new();
    sbpl.push_str("(version 1)\n");
    sbpl.push_str("(allow default)\n");

    append_seatbelt_read_denials(&mut sbpl, spec.profile_kind, &validated.deny_reads, BACKEND)?;
    append_nested_worktree_read_allows(&mut sbpl, &validated, BACKEND)?;
    append_seatbelt_write_rules(&mut sbpl, &validated.write_roots, BACKEND)?;
    append_sbpl_network_rules(&mut sbpl, &ports);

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
    build_linux_bwrap_plan_for_arch(
        program,
        args,
        clean_env,
        spec,
        LinuxSeccompArch::for_host(),
    )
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
    const BACKEND: &str = "linux-bubblewrap";
    if program.trim().is_empty() || program.contains('\0') {
        return Err(StrictIsolationError::ObligationUnenforceable {
            backend: String::from(BACKEND),
            reason: String::from("programme enfant vide ou contenant un octet nul"),
            remediation: String::from("Fournir un binaire cible valide"),
        });
    }
    let _ports = validate_network_spec(spec, BACKEND)?;
    let validated = resolve_and_validate_isolation_paths(spec, BACKEND)?;
    let control_ports = dedup_sorted_ports(&spec.extra_loopback_control_ports);

    let egress_bridge = spec.egress_proxy_addr.map(|host_proxy_addr| LinuxEgressBridgePlan {
        host_proxy_addr,
        host_bridge_dir: spec.profile_output_dir.join("egress-bridge"),
        container_socket_path: PathBuf::from(CONTAINER_EGRESS_BRIDGE_SOCKET),
    });

    let mut bwrap_args = build_base_bwrap_args(clean_env, &validated);
    if let Some(ref bridge) = egress_bridge {
        append_bwrap_egress_env(&mut bwrap_args, bridge);
        if bridge.host_bridge_dir.is_dir() {
            bwrap_args.push(String::from("--dir"));
            bwrap_args.push(String::from(CONTAINER_EGRESS_BRIDGE_DIR));
            bwrap_args.push(String::from("--bind"));
            bwrap_args.push(bridge.host_bridge_dir.display().to_string());
            bwrap_args.push(String::from(CONTAINER_EGRESS_BRIDGE_DIR));
        }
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

    let seccomp_filter = LinuxSeccompFilter::for_arch(arch);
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

fn build_base_bwrap_args(
    clean_env: &BTreeMap<String, String>,
    validated: &ValidatedIsolationPaths,
) -> Vec<String> {
    let mut bwrap_args = vec![
        String::from("--unshare-all"),
        String::from("--unshare-net"),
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

    for (key, val) in clean_env {
        bwrap_args.push(String::from("--setenv"));
        bwrap_args.push(key.clone());
        bwrap_args.push(val.clone());
    }

    for denied in &validated.deny_reads {
        if denied.is_file() {
            bwrap_args.push(String::from("--ro-bind"));
            bwrap_args.push(String::from("/dev/null"));
            bwrap_args.push(denied.display().to_string());
        } else if denied.is_dir() {
            bwrap_args.push(String::from("--tmpfs"));
            bwrap_args.push(denied.display().to_string());
        }
    }

    for wr in &validated.write_roots {
        let s = wr.display().to_string();
        bwrap_args.push(String::from("--bind"));
        bwrap_args.push(s.clone());
        bwrap_args.push(s);
    }

    bwrap_args
}

fn append_bwrap_egress_env(bwrap_args: &mut Vec<String>, bridge: &LinuxEgressBridgePlan) {
    let proxy_url = format!("http://{}", bridge.host_proxy_addr);
    for (key, val) in [
        ("UNLEASH_EGRESS_PROXY_ADDR", bridge.host_proxy_addr.to_string()),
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
    if spec.profile_kind == IsolationProfileKind::WorkspaceCommand
        && !spec.extra_loopback_control_ports.is_empty()
    {
        return Err(StrictIsolationError::ObligationUnenforceable {
            backend: backend.to_owned(),
            reason: String::from("extra_loopback_control_ports réservé au profil browser_engine"),
            remediation: String::from("Retirer les ports loopback de contrôle du profil commande"),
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
    ports.iter().copied().collect::<BTreeSet<_>>().into_iter().collect()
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
    sbpl.push_str("  (subpath \"/Library/Keychains\")\n");
    sbpl.push_str("  (subpath \"/System/Library/Keychains\")\n");
    sbpl.push_str("  (subpath \"/private/var/root/.ssh\")\n");
    sbpl.push_str("  (subpath \"/private/var/root/Library/Keychains\")\n");
    sbpl.push_str("  (regex #\"/\\.claude$\")\n");
    sbpl.push_str("  (regex #\"/\\.claude/\")\n");

    for sub in HOME_SENSITIVE_SUBPATHS {
        append_home_regex_denials(sbpl, sub);
    }
    if profile_kind == IsolationProfileKind::BrowserEngine {
        for sub in BROWSER_SENSITIVE_HOME_SUBPATHS {
            append_home_regex_denials(sbpl, sub);
        }
    }
    sbpl.push_str(")\n");
    Ok(())
}

fn append_home_regex_denials(sbpl: &mut String, subpath: &str) {
    use std::fmt::Write as _;

    let escaped = escape_ere_literal(subpath);
    for home_prefix in ["^/Users/[^/]+/", "^/home/[^/]+/"] {
        let _ = writeln!(sbpl, "  (regex #\"{home_prefix}{escaped}$\")");
        let _ = writeln!(sbpl, "  (regex #\"{home_prefix}{escaped}/\")");
    }
}

fn escape_ere_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for ch in raw.chars() {
        if matches!(
            ch,
            '.' | '+' | '*' | '?' | '^' | '$' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn append_nested_worktree_read_allows(
    sbpl: &mut String,
    validated: &ValidatedIsolationPaths,
    backend: &'static str,
) -> Result<(), StrictIsolationError> {
    use std::fmt::Write as _;

    let nested: Vec<&PathBuf> = validated
        .write_roots
        .iter()
        .filter(|wr| {
            validated
                .data_root_variants
                .iter()
                .any(|dr| wr.starts_with(dr) && *wr != dr)
        })
        .collect();
    if nested.is_empty() {
        return Ok(());
    }
    sbpl.push_str("(allow file-read*\n");
    for path in nested {
        let escaped = escape_sbpl_path(path, backend)?;
        let _ = writeln!(sbpl, "  (subpath \"{escaped}\")");
    }
    sbpl.push_str(")\n");
    Ok(())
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
    sbpl.push_str("  (regex #\"^/dev/ttys[0-9]+$\")\n");
    sbpl.push_str(")\n");
    sbpl.push_str("(deny file-write*\n");
    sbpl.push_str("  (regex #\"/\\.claude$\")\n");
    sbpl.push_str("  (regex #\"/\\.claude/\")\n");
    sbpl.push_str(")\n");
    Ok(())
}

fn append_sbpl_network_rules(sbpl: &mut String, allowed_ports: &[u16]) {
    use std::fmt::Write as _;

    sbpl.push_str("(deny network*)\n");
    sbpl.push_str("(allow network-bind (local ip \"localhost:*\"))\n");
    sbpl.push_str("(allow network-inbound (local ip \"localhost:*\"))\n");
    for port in allowed_ports {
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
    if s.contains(['\0', '\n', '\r']) {
        return Err(StrictIsolationError::ObligationUnenforceable {
            backend: backend.to_owned(),
            reason: format!("caractère de contrôle interdit dans le chemin '{s}'"),
            remediation: String::from("Nettoyer les caractères de contrôle des chemins"),
        });
    }
    for comp in path.components() {
        if let Component::Normal(segment) = comp
            && segment == CLAUDE_DIR_NAME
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
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn seccomp_filter_bytecode_is_valid_and_deterministic() {
        let f1 = LinuxSeccompFilter::for_arch(LinuxSeccompArch::X86_64);
        let f2 = LinuxSeccompFilter::for_arch(LinuxSeccompArch::X86_64);
        assert_eq!(f1, f2);
        assert_eq!(f1.to_bpf_bytes().len(), f1.bpf_instructions.len() * 8);
        assert!(f1.bpf_instructions.len() >= 20);
        // Première instruction : LD W ABS k=4 (seccomp_data.arch)
        assert_eq!(f1.bpf_instructions.first().copied(), Some(encode_sock_filter(0x20, 0, 0, 4)));
        // Avant-dernière : SECCOMP_RET_ALLOW, dernière : SECCOMP_RET_ERRNO(EPERM)
        let len = f1.bpf_instructions.len();
        assert_eq!(
            f1.bpf_instructions.get(len - 2).copied(),
            Some(encode_sock_filter(0x06, 0, 0, 0x7FFF_0000))
        );
        assert_eq!(
            f1.bpf_instructions.get(len - 1).copied(),
            Some(encode_sock_filter(0x06, 0, 0, 0x0005_0001))
        );
    }

    #[test]
    fn ere_escaping_escapes_dots_and_metacharacters() {
        assert_eq!(escape_ere_literal(".claude"), "\\.claude");
        assert_eq!(
            escape_ere_literal(".local/share"),
            "\\.local/share"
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
}
