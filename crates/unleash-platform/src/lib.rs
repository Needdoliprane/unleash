// SPDX-License-Identifier: Apache-2.0
//! # unleash-platform
//!
//! Responsabilité exclusive : Adaptateurs OS locaux d'OVPT Unleash (`F001`, `F011`, `F017`, `ADR-14`).
//!
//! ## Capacités fournies
//! - Résolution des chemins canoniques `ADR-14` (macOS / Linux) et garde stricte interdisant
//!   toute écriture runtime dans `.claude/` (`REQ-CORE-008`, `INV-046`).
//! - Validation de sécurité du répertoire de rendez-vous (`0700`, propriétaire = UID effectif,
//!   pas de lien symbolique) et du socket Unix (`0600`, limite `SUN_LEN <= 103` octets).
//! - Rendez-vous canonique à un seul candidat par OS, dérivé de l'UID sans lire l'état du disque ;
//!   sous Linux, la racine runtime `/run/user/<uid>` est qualifiée avant toute création, sinon
//!   refus explicite sans repli (`REQ-CORE-001`, `RuntimeRootUnavailable`).
//! - Verrou exclusif d'autorité OS (`flock`) par UID effectif, indépendant de `data_root`, profil
//!   et surcharges `XDG_RUNTIME_DIR`/`TMPDIR` (`REQ-CORE-001`, `AuthorityAlreadyActive`).
//! - Extraction de l'identité noyau du pair Unix (`LOCAL_PEERCRED` macOS / `SO_PEERCRED` Linux).
//! - Observation d'identité OS de boot (`boot_identity`) et de processus (`start_identity`)
//!   via `proc_pidinfo` (macOS) et `/proc` (Linux).
//! - Observation du listener TCP loopback (par identité attendue ou propriétaire UID sur
//!   macOS et Linux `/proc`), avec identité complète et génération socket revérifiées ; sans preuve
//!   de pair ou de confinement.
//! - Abstraction du coffre de secrets OS ([`KeyringPort`]) et adaptateur local sécurisé de test
//!   utilisant `secrecy` et `zeroize`.
//! - Proxy d'egress HTTP/`CONNECT` partagé ([`EgressProxy`], [`EgressPolicy`]) avec garde `SSRF`,
//!   filtrage des redirections `3xx` et blocage des canaris modèles (`Q-05`, `F017`, `F019`).
//! - Générateurs d'isolation stricte (`Q-05`) macOS Seatbelt ([`MacOsSeatbeltProfile`]) et Linux
//!   `bwrap` + `--unshare-net` + `seccomp` ([`LinuxBwrapPlan`]), et prévol OS réel fail-closed
//!   ([`probe_host_isolation`]).
//! - Abstraction de saisie native masquée de secret sur `TTY` ([`SecretPromptPort`],
//!   [`TtySecretPrompt`], [`ScriptedSecretPrompt`]) avec rédaction et zéroïsation mémoire.
//!
//! ## Politique `unsafe`
//! Le workspace impose `unsafe_code = "deny"`. Seuls les appels FFI OS strictement ciblés
//! (`confstr`, `getsockopt(LOCAL_PEERCRED/LOCAL_PEERPID/SO_PEERCRED)`, `sysctl(KERN_BOOTTIME)`,
//! `proc_listpids`, `proc_pidpath`, `proc_pidinfo(PROC_PIDTBSDINFO/PROC_PIDLISTFDS)` et
//! `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)`) utilisent `#[allow(unsafe_code)]` local avec
//! justification `// SAFETY:`. Sous Linux, l'inspection `/proc` n'utilise aucun code `unsafe`.

#![warn(missing_docs)]

pub mod authority;
pub mod egress;
pub mod errors;
pub mod fs_qualify;
pub mod isolation;
pub mod keyring;
pub mod logging;
pub mod paths;
pub mod peer_cred;
pub mod process_identity;
pub mod rendezvous;
pub mod secret_prompt;
pub mod tcp_listener;

pub use authority::{
    AUTHORITY_LOCK_FILENAME, AuthorityLock, AuthorityLockMetadata, SOCKET_FILENAME,
    authority_lock_held,
};
pub use egress::{
    EgressAuditEvent, EgressError, EgressPolicy, EgressProxy, EgressProxyBinding,
    UpstreamProxyConfig, normalize_origin, redact_url_for_audit,
};
pub use errors::PlatformError;
pub use fs_qualify::{
    FilesystemQualifier, MountInfo, OsFilesystemQualifier, SimulatedFilesystemQualifier,
    qualify_local_filesystem, qualify_local_filesystem_with,
};
pub use isolation::{
    CONTAINER_EGRESS_BRIDGE_DIR, CONTAINER_EGRESS_BRIDGE_SOCKET, DEFAULT_LINUX_BWRAP_PATH,
    DEFAULT_MACOS_SANDBOX_EXEC_PATH, HostIsolationCapability, HostIsolationOs,
    HostIsolationProbeReport, IsolationPreflightPort, IsolationProfileKind, LinuxBwrapPlan,
    LinuxEgressBridgePlan, LinuxSeccompArch, LinuxSeccompFilter, MacOsSeatbeltProfile,
    OsIsolationPreflight, StrictIsolationError, StrictIsolationSpec, build_linux_bwrap_plan,
    build_linux_bwrap_plan_for_arch, build_linux_bwrap_plan_with_context,
    build_macos_seatbelt_profile, build_macos_seatbelt_profile_with_program, probe_host_isolation,
    probe_host_isolation_with, render_macos_seatbelt_profile,
    render_macos_seatbelt_profile_with_program,
};
pub use keyring::{
    KeyringBackendKind, KeyringError, KeyringPort, LocalSecureKeyring, SecretStatus,
    UnavailableOsKeyring,
};
pub use paths::{
    CLAUDE_DIR_NAME, EnvSnapshot, PlatformOsKind, PlatformPaths, assert_not_under_claude,
    canonical_rendezvous_dir, canonical_rendezvous_dir_with, effective_uid,
    prepare_canonical_rendezvous_dir, prepare_canonical_rendezvous_dir_with,
    prepare_rendezvous_dir_in_runtime_root,
};
pub use peer_cred::{
    PeerCredentials, extract_peer_credentials, verify_peer_uid, verify_same_uid_peer,
};
pub use process_identity::{
    BootIdentity, IdentityBackend, OsProcessIdentity, ProcessVerification, StartIdentity,
    current_boot_identity, current_process_identity, inspect_process_executable,
    inspect_process_identity, verify_process_identity, verify_process_termination,
};
pub use rendezvous::{
    ADMIN_PROOF_FILENAME, MACOS_SUN_LEN, MAX_UNIX_SOCKET_PATH_BYTES, bind_private_unix_listener,
    ensure_private_rendezvous_dir, read_admin_credential, read_private_file_to_string,
    validate_rendezvous_dir, validate_socket_file, validate_unix_socket_path_len,
    write_private_file_atomic,
};
pub use secret_prompt::{
    DEFAULT_MAX_SECRET_BYTES, MAX_SECRET_PROMPT_BYTES, RedactedSecretInput, ScriptedSecretPrompt,
    SecretBufferOutcome, SecretPromptError, SecretPromptOutcome, SecretPromptPort,
    SecretPromptRequest, TtySecretPrompt, evaluate_tty_key_event, evaluate_tty_paste,
};
pub use tcp_listener::{
    TcpConnectionObservation, TcpListenerError, TcpListenerObservation,
    observe_loopback_listener_owner, observe_owned_tcp_listener, verify_owned_tcp_listener,
};
#[cfg(unix)]
pub use tcp_listener::{observe_owned_tcp_connection, verify_owned_tcp_connection};
