// SPDX-License-Identifier: Apache-2.0
//! Isolation OS stricte (mode `strict` `Q-05`) appliquée à l'environnement explicite qualifié du
//! lancement (`security-boundaries.md`).
//!
//! Délègue la génération et le prévol réels des profils d'isolation à [`unleash_platform::isolation`] :
//! - Sur macOS : génère un profil Seatbelt `SBPL` v1 appliqué via `/usr/bin/sandbox-exec`, refusant
//!   la lecture de `data_root`, `socket_dir`, `profile_output_dir`, trousseaux, credentials,
//!   `.claude/` et arborescences sensibles de `$HOME`, refusant toute écriture hors des racines
//!   assignées, et limitant le réseau au proxy d'egress et aux ports de contrôle déclarés.
//! - Sur Linux : prépare l'exécution `bubblewrap` (`--unshare-all`, `--unshare-net`, `--ro-bind`,
//!   masquage des racines interdites par `--tmpfs` / `--ro-bind /dev/null`, `--clearenv`, filtre
//!   `seccomp-bpf` déterministe et pont de proxy d'egress borné).
//! - Fail-closed : si le backend requis est absent ou incapable d'imposer les obligations demandées,
//!   retourne explicitement [`ProcessHostError::IsolationBackendMissing`] ou
//!   [`ProcessHostError::IsolationObligationUnenforceable`] (`IsolationUnavailable`), sans jamais
//!   effectuer de repli silencieux vers `standard`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use unleash_domain::Sha256Digest;
#[cfg(any(target_os = "macos", test))]
use unleash_platform::isolation::render_macos_seatbelt_profile_with_program as platform_render_macos_seatbelt_profile_with_program;
#[cfg(any(target_os = "linux", test))]
use unleash_platform::isolation::{
    LinuxSeccompArch, build_linux_bwrap_plan_with_context, resolve_os_home_dir,
};
use unleash_platform::isolation::{
    OsIsolationPreflight, StrictIsolationError,
    build_linux_bwrap_plan as platform_build_linux_bwrap_plan,
    render_macos_seatbelt_profile as platform_render_macos_seatbelt_profile,
};
#[cfg(any(target_os = "macos", test))]
use unleash_platform::{
    assert_not_under_claude, ensure_private_rendezvous_dir, write_private_file_atomic,
};

pub use unleash_platform::isolation::{
    IsolationProfileKind, LinuxBwrapPlan, LinuxEgressBridgePlan, StrictIsolationSpec,
};

use crate::error::ProcessHostError;

/// Mode d'isolation du processus enfant (`Q-05` / `security-boundaries.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationMode {
    /// Mode par défaut : non confiné au niveau OS ; l'environnement de l'enfant est l'environnement
    /// explicite qualifié du lancement, rien de l'hôte n'est hérité.
    Standard,
    /// Mode strict : exige un confinement OS effectif et fail-closed (`IsolationUnavailable` sinon).
    Strict,
}

/// Preuve et artefacts préparés par le backend d'isolation pour le lancement du processus enfant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedLaunchCommand {
    /// Exécutable final à lancer (`program` en `standard`, `/usr/bin/sandbox-exec` ou `bwrap` en `strict`).
    pub executable: PathBuf,
    /// Arguments exacts sans interpolation shell.
    pub args: Vec<String>,
    /// Environnement complet épuré à appliquer après `env_clear()`.
    pub clean_env: BTreeMap<String, String>,
    /// Identifiant du backend d'isolation appliqué (`none_standard`, `macos-seatbelt`, `linux-bubblewrap`).
    pub backend_name: String,
    /// Empreinte `SHA-256` du profil généré en mode `strict`.
    pub profile_digest: Option<Sha256Digest>,
    /// Chemin du fichier profil généré en mode `strict` (mode `0600`).
    pub profile_path: Option<PathBuf>,
    /// Octets bruts du filtre `seccomp-bpf` (`struct sock_filter`) à transmettre via `--seccomp <fd>` sous Linux.
    pub seccomp_bpf: Option<Vec<u8>>,
    /// Plan du pont d'egress UDS<->TCP à démarrer côté hôte avant le lancement `--unshare-net`.
    pub egress_bridge: Option<LinuxEgressBridgePlan>,
}

/// Résultat d'une sonde d'exécution de capacité sur un binaire de sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxProbeOutcome {
    /// Le backend a validé et appliqué le profil test avec succès.
    Supported,
    /// Le binaire du backend est absent ou non exécutable.
    MissingBackend {
        /// Détail d'absence.
        detail: String,
    },
    /// Le backend existe mais ne peut pas imposer l'obligation requise dans cet environnement.
    Unenforceable {
        /// Cause technique précise.
        detail: String,
    },
}

/// Port abstrait permettant de sonder le backend d'isolation OS (injectable en tests négatifs).
pub trait IsolationBackendProbe: Send + Sync {
    /// Retourne le chemin configuré de `/usr/bin/sandbox-exec` sur macOS.
    fn macos_sandbox_exec_path(&self) -> &Path;

    /// Vérifie si `sandbox-exec` sait compiler et appliquer le profil généré (sans effet métier).
    fn probe_macos_seatbelt(&self, sandbox_exec: &Path, profile_path: &Path)
    -> SandboxProbeOutcome;

    /// Retourne le chemin configuré de `bwrap` sur Linux.
    fn linux_bwrap_path(&self) -> &Path;

    /// Vérifie si `bwrap` sait créer un espace de noms isolé (`--unshare-all --unshare-net`).
    fn probe_linux_bwrap(&self, bwrap_path: &Path) -> SandboxProbeOutcome;

    /// Vérifie si `bwrap` sait appliquer exactement les montages, masques, `--clearenv` et
    /// `--seccomp <fd>` du [`LinuxBwrapPlan`] préparé.
    fn probe_linux_bwrap_plan(
        &self,
        bwrap_path: &Path,
        _plan: &LinuxBwrapPlan,
    ) -> SandboxProbeOutcome {
        self.probe_linux_bwrap(bwrap_path)
    }
}

/// Sonde OS réelle de production utilisant [`OsIsolationPreflight`] (`unleash-platform`).
#[derive(Debug, Clone, Default)]
pub struct OsIsolationBackendProbe {
    inner: OsIsolationPreflight,
}

impl OsIsolationBackendProbe {
    /// Crée une sonde pointant vers les emplacements OS standards.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Crée une sonde avec chemins personnalisés (utile pour tester `ISOLATION_BACKEND_MISSING`).
    #[must_use]
    pub const fn with_paths(sandbox_exec_path: PathBuf, bwrap_path: PathBuf) -> Self {
        Self {
            inner: OsIsolationPreflight::with_paths(sandbox_exec_path, bwrap_path),
        }
    }
}

impl IsolationBackendProbe for OsIsolationBackendProbe {
    fn macos_sandbox_exec_path(&self) -> &Path {
        self.inner.sandbox_exec_path()
    }

    fn probe_macos_seatbelt(
        &self,
        sandbox_exec: &Path,
        profile_path: &Path,
    ) -> SandboxProbeOutcome {
        map_preflight_outcome(
            self.inner
                .preflight_macos_seatbelt_profile(sandbox_exec, profile_path),
        )
    }

    fn linux_bwrap_path(&self) -> &Path {
        self.inner.bwrap_path()
    }

    fn probe_linux_bwrap(&self, bwrap_path: &Path) -> SandboxProbeOutcome {
        use unleash_platform::isolation::IsolationPreflightPort as _;
        map_preflight_outcome(self.inner.preflight_linux_bwrap(bwrap_path))
    }

    fn probe_linux_bwrap_plan(
        &self,
        bwrap_path: &Path,
        plan: &LinuxBwrapPlan,
    ) -> SandboxProbeOutcome {
        map_preflight_outcome(self.inner.preflight_linux_bwrap_plan(bwrap_path, plan))
    }
}

fn map_preflight_outcome(res: Result<String, StrictIsolationError>) -> SandboxProbeOutcome {
    match res {
        Ok(_) => SandboxProbeOutcome::Supported,
        Err(StrictIsolationError::StrictIsolationUnavailable {
            reason,
            backend_missing: true,
            ..
        }) => SandboxProbeOutcome::MissingBackend { detail: reason },
        Err(
            StrictIsolationError::StrictIsolationUnavailable {
                reason,
                backend_missing: false,
                ..
            }
            | StrictIsolationError::ObligationUnenforceable { reason, .. },
        ) => SandboxProbeOutcome::Unenforceable { detail: reason },
        Err(other) => SandboxProbeOutcome::Unenforceable {
            detail: other.to_string(),
        },
    }
}

/// Prépare la commande finale du lancement strict : rend le profil, le dépose, le sonde, puis
/// l'applique sans jamais revenir au mode `standard` (`Q-05`, `security-boundaries.md`).
///
/// `clean_env` est l'environnement explicite qualifié du lancement
/// ([`crate::manifest::explicit_environment_v1`]) ; rien n'est hérité ici.
///
/// # Errors
/// - [`ProcessHostError::IsolationBackendMissing`] si le backend requis est absent.
/// - [`ProcessHostError::IsolationObligationUnenforceable`] si une règle ne peut être imposée.
/// - [`ProcessHostError::InvalidArgument`] si le programme est vide ou le profil invalide.
pub(crate) fn prepare_strict_launch_command(
    program: &str,
    args: &[String],
    clean_env: BTreeMap<String, String>,
    spec: &StrictIsolationSpec,
    cwd: Option<&Path>,
    probe: &dyn IsolationBackendProbe,
) -> Result<PreparedLaunchCommand, ProcessHostError> {
    #[cfg(target_os = "macos")]
    {
        let _ = cwd;
        prepare_macos_seatbelt_launch(program, args, clean_env, spec, probe)
    }
    #[cfg(target_os = "linux")]
    {
        prepare_linux_bwrap_launch(program, args, clean_env, spec, cwd, probe)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (program, args, clean_env, spec, cwd, probe);
        Err(ProcessHostError::IsolationBackendMissing {
            backend: String::from("unsupported-os"),
            remediation: String::from(
                "Mode strict non supporté sur cet OS ; repasser explicitement en standard",
            ),
        })
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) const MACOS_SEATBELT_PROFILE_FILENAME: &str = "seatbelt-strict.sb";

#[cfg(any(target_os = "macos", test))]
fn prepare_macos_seatbelt_launch(
    program: &str,
    args: &[String],
    clean_env: BTreeMap<String, String>,
    spec: &StrictIsolationSpec,
    probe: &dyn IsolationBackendProbe,
) -> Result<PreparedLaunchCommand, ProcessHostError> {
    let sandbox_exec = probe.macos_sandbox_exec_path();
    let profile_text = render_macos_seatbelt_profile_with_program(spec, Some(Path::new(program)))?;

    assert_not_under_claude(&spec.profile_output_dir)?;
    ensure_private_rendezvous_dir(&spec.profile_output_dir)?;

    let profile_path = spec
        .profile_output_dir
        .join(MACOS_SEATBELT_PROFILE_FILENAME);
    write_private_file_atomic(&profile_path, profile_text.as_bytes())?;

    let digest = Sha256Digest::from_bytes(profile_text.as_bytes());

    match probe.probe_macos_seatbelt(sandbox_exec, &profile_path) {
        SandboxProbeOutcome::Supported => {}
        SandboxProbeOutcome::MissingBackend { detail } => {
            return Err(ProcessHostError::IsolationBackendMissing {
                backend: String::from("macos-seatbelt"),
                remediation: format!(
                    "{detail} — installer/restaurer /usr/bin/sandbox-exec ou repasser explicitement le projet en mode standard"
                ),
            });
        }
        SandboxProbeOutcome::Unenforceable { detail } => {
            return Err(ProcessHostError::IsolationObligationUnenforceable {
                backend: String::from("macos-seatbelt"),
                reason: detail,
                remediation: String::from(
                    "Corriger les contraintes du profil ou repasser explicitement le projet en mode standard",
                ),
            });
        }
    }

    let mut final_args = Vec::with_capacity(args.len().saturating_add(4));
    final_args.push(String::from("-f"));
    final_args.push(profile_path.display().to_string());
    final_args.push(String::from("--"));
    final_args.push(program.to_owned());
    final_args.extend(args.iter().cloned());

    Ok(PreparedLaunchCommand {
        executable: sandbox_exec.to_path_buf(),
        args: final_args,
        clean_env,
        backend_name: String::from("macos-seatbelt"),
        profile_digest: Some(digest),
        profile_path: Some(profile_path),
        seccomp_bpf: None,
        egress_bridge: None,
    })
}

/// Génère un profil Seatbelt `SBPL` v1 déterministe pour macOS (`Q-05`) via [`unleash_platform::isolation`].
///
/// # Errors
/// Retourne [`ProcessHostError::IsolationObligationUnenforceable`] si les contraintes sont
/// invalides, contiennent `.claude/` / `..`, se chevauchent, ou si les ports/proxy sont invalides.
pub fn render_macos_seatbelt_profile(
    spec: &StrictIsolationSpec,
) -> Result<String, ProcessHostError> {
    platform_render_macos_seatbelt_profile(spec).map_err(map_strict_isolation_error)
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn render_macos_seatbelt_profile_with_program(
    spec: &StrictIsolationSpec,
    program: Option<&Path>,
) -> Result<String, ProcessHostError> {
    platform_render_macos_seatbelt_profile_with_program(spec, program)
        .map_err(map_strict_isolation_error)
}

/// Construit le plan d'isolation Linux `bubblewrap` (`--unshare-all`, `--unshare-net`, `seccomp`,
/// masquage des chemins protégés par `--tmpfs` / `--ro-bind /dev/null`, `--clearenv`, pont proxy
/// d'egress et ports loopback de contrôle bornés) pour `Q-05`.
///
/// # Errors
/// Retourne [`ProcessHostError::IsolationObligationUnenforceable`] si les contraintes ou chemins
/// sont invalides ou violent une frontière `Q-05`.
pub fn build_linux_bwrap_plan(
    program: &str,
    args: &[String],
    clean_env: &BTreeMap<String, String>,
    spec: &StrictIsolationSpec,
) -> Result<LinuxBwrapPlan, ProcessHostError> {
    platform_build_linux_bwrap_plan(program, args, clean_env, spec)
        .map_err(map_strict_isolation_error)
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn build_linux_bwrap_plan_for_cwd(
    program: &str,
    args: &[String],
    clean_env: &BTreeMap<String, String>,
    spec: &StrictIsolationSpec,
    cwd: &Path,
) -> Result<LinuxBwrapPlan, ProcessHostError> {
    let os_home = resolve_os_home_dir();
    build_linux_bwrap_plan_with_context(
        program,
        args,
        clean_env,
        spec,
        LinuxSeccompArch::for_host(),
        os_home.as_deref(),
        Some(cwd),
    )
    .map_err(map_strict_isolation_error)
}

#[cfg(any(target_os = "linux", test))]
fn prepare_linux_bwrap_launch(
    program: &str,
    args: &[String],
    clean_env: BTreeMap<String, String>,
    spec: &StrictIsolationSpec,
    cwd: Option<&Path>,
    probe: &dyn IsolationBackendProbe,
) -> Result<PreparedLaunchCommand, ProcessHostError> {
    let bwrap_path = probe.linux_bwrap_path();
    let plan = match cwd {
        Some(cwd_dir) => build_linux_bwrap_plan_for_cwd(program, args, &clean_env, spec, cwd_dir)?,
        None => build_linux_bwrap_plan(program, args, &clean_env, spec)?,
    };

    match probe.probe_linux_bwrap_plan(bwrap_path, &plan) {
        SandboxProbeOutcome::Supported => {}
        SandboxProbeOutcome::MissingBackend { detail } => {
            return Err(ProcessHostError::IsolationBackendMissing {
                backend: String::from("linux-bubblewrap"),
                remediation: format!(
                    "{detail} — installer bubblewrap (bwrap) ou repasser explicitement le projet en mode standard"
                ),
            });
        }
        SandboxProbeOutcome::Unenforceable { detail } => {
            return Err(ProcessHostError::IsolationObligationUnenforceable {
                backend: String::from("linux-bubblewrap"),
                reason: detail,
                remediation: String::from(
                    "Activer user namespaces ou repasser explicitement le projet en mode standard",
                ),
            });
        }
    }

    let seccomp_bpf = plan.seccomp_filter.to_bpf_bytes();
    if seccomp_bpf.is_empty() || !seccomp_bpf.len().is_multiple_of(8) {
        return Err(ProcessHostError::IsolationObligationUnenforceable {
            backend: String::from("linux-bubblewrap"),
            reason: String::from("filtre seccomp-bpf vide ou mal aligné"),
            remediation: String::from("Régénérer le plan d'isolation Linux"),
        });
    }

    Ok(PreparedLaunchCommand {
        executable: bwrap_path.to_path_buf(),
        args: plan.bwrap_args,
        clean_env,
        backend_name: String::from("linux-bubblewrap"),
        profile_digest: Some(plan.profile_digest),
        profile_path: None,
        seccomp_bpf: Some(seccomp_bpf),
        egress_bridge: plan.egress_bridge,
    })
}

pub(crate) fn map_strict_isolation_error(err: StrictIsolationError) -> ProcessHostError {
    match err {
        StrictIsolationError::StrictIsolationUnavailable {
            backend,
            reason,
            backend_missing: true,
            remediation,
        } => ProcessHostError::IsolationBackendMissing {
            backend,
            remediation: format!("{reason} — {remediation}"),
        },
        StrictIsolationError::StrictIsolationUnavailable {
            backend,
            reason,
            backend_missing: false,
            remediation,
        }
        | StrictIsolationError::ObligationUnenforceable {
            backend,
            reason,
            remediation,
        } => ProcessHostError::IsolationObligationUnenforceable {
            backend,
            reason,
            remediation,
        },
        other => ProcessHostError::IsolationObligationUnenforceable {
            backend: String::from("strict-isolation"),
            reason: other.to_string(),
            remediation: String::from(
                "Corriger les contraintes d'isolation ou repasser explicitement en mode standard",
            ),
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::fs;
    use unleash_testkit::local_test_dir;

    struct FakeProbe {
        outcome: SandboxProbeOutcome,
    }

    impl IsolationBackendProbe for FakeProbe {
        fn macos_sandbox_exec_path(&self) -> &Path {
            Path::new("/nonexistent/sandbox-exec")
        }

        fn probe_macos_seatbelt(
            &self,
            _sandbox_exec: &Path,
            _profile_path: &Path,
        ) -> SandboxProbeOutcome {
            self.outcome.clone()
        }

        fn linux_bwrap_path(&self) -> &Path {
            Path::new("/nonexistent/bwrap")
        }

        fn probe_linux_bwrap(&self, _bwrap_path: &Path) -> SandboxProbeOutcome {
            self.outcome.clone()
        }
    }

    #[test]
    fn strict_refuses_when_backend_missing_never_falls_back_to_standard() {
        let dir = local_test_dir("iso-miss").unwrap();
        let work = dir.path().join("work");
        let data = dir.path().join("data");
        let sock = dir.path().join("sock");
        let prof = dir.path().join("prof");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&sock).unwrap();

        let spec = StrictIsolationSpec {
            profile_kind: IsolationProfileKind::WorkspaceCommand,
            assigned_write_roots: vec![work],
            data_root: data,
            socket_dir: sock,
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: None,
            extra_loopback_control_ports: vec![],
            profile_output_dir: prof,
        };

        let probe = FakeProbe {
            outcome: SandboxProbeOutcome::MissingBackend {
                detail: "binary absent".into(),
            },
        };
        let err = prepare_strict_launch_command(
            "/bin/echo",
            &["hi".into()],
            BTreeMap::new(),
            &spec,
            None,
            &probe,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            ProcessHostError::IsolationBackendMissing { .. }
        ));
        assert_eq!(
            err.to_ipc_error(None).reason_code,
            Some(unleash_protocol::ReasonCode::IsolationBackendMissing)
        );
    }

    #[test]
    fn strict_rejects_overlapping_write_root_over_data_root() {
        let dir = local_test_dir("iso-ovl").unwrap();
        let data = dir.path().join("data");
        let sock = dir.path().join("sock");
        let prof = dir.path().join("prof");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&sock).unwrap();

        let spec = StrictIsolationSpec {
            profile_kind: IsolationProfileKind::WorkspaceCommand,
            assigned_write_roots: vec![dir.path().to_path_buf()],
            data_root: data,
            socket_dir: sock,
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: None,
            extra_loopback_control_ports: vec![],
            profile_output_dir: prof,
        };
        let err = render_macos_seatbelt_profile(&spec).unwrap_err();
        assert!(matches!(
            err,
            ProcessHostError::IsolationObligationUnenforceable { .. }
        ));
    }

    #[test]
    fn linux_bwrap_plan_includes_unshare_net_clearenv_seccomp_and_binds() {
        let dir = local_test_dir("iso-bwrap").unwrap();
        let work = dir.path().join("work");
        let data = dir.path().join("data");
        let sock = dir.path().join("sock");
        let prof = dir.path().join("prof");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&sock).unwrap();

        let spec = StrictIsolationSpec {
            profile_kind: IsolationProfileKind::WorkspaceCommand,
            assigned_write_roots: vec![work],
            data_root: data,
            socket_dir: sock,
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: None,
            extra_loopback_control_ports: vec![],
            profile_output_dir: prof,
        };
        let plan = build_linux_bwrap_plan("/bin/echo", &["hello".into()], &BTreeMap::new(), &spec)
            .unwrap();
        assert!(plan.bwrap_args.contains(&"--unshare-all".to_owned()));
        assert!(plan.bwrap_args.contains(&"--unshare-net".to_owned()));
        assert!(plan.bwrap_args.contains(&"--clearenv".to_owned()));
        assert!(plan.bwrap_args.contains(&"--ro-bind".to_owned()));
        assert!(!plan.seccomp_filter.bpf_instructions.is_empty());
    }

    #[test]
    fn strict_rejects_write_root_nested_inside_socket_keychain_or_credentials() {
        let dir = local_test_dir("iso-nest-forb").unwrap();
        let data = dir.path().join("data");
        let sock = dir.path().join("sock");
        let keychain = dir.path().join("keychain");
        let cred = dir.path().join("creds");
        let prof = dir.path().join("prof");
        let under_sock = sock.join("child");
        let under_kc = keychain.join("sub");
        let under_cred = cred.join("sub");
        for p in [&data, &under_sock, &under_kc, &under_cred] {
            fs::create_dir_all(p).unwrap();
        }

        for forbidden_wr in [under_sock, under_kc, under_cred] {
            let spec = StrictIsolationSpec {
                profile_kind: IsolationProfileKind::WorkspaceCommand,
                assigned_write_roots: vec![forbidden_wr],
                data_root: data.clone(),
                socket_dir: sock.clone(),
                keychain_paths: vec![keychain.clone()],
                declared_credential_paths: vec![cred.clone()],
                egress_proxy_addr: None,
                extra_loopback_control_ports: vec![],
                profile_output_dir: prof.clone(),
            };
            assert!(matches!(
                render_macos_seatbelt_profile(&spec),
                Err(ProcessHostError::IsolationObligationUnenforceable { .. })
            ));
            assert!(matches!(
                build_linux_bwrap_plan("/bin/echo", &[], &BTreeMap::new(), &spec),
                Err(ProcessHostError::IsolationObligationUnenforceable { .. })
            ));
        }
    }

    #[test]
    fn strict_allows_nested_worktree_under_data_root_only() {
        let dir = local_test_dir("iso-wt-data").unwrap();
        let data = dir.path().join("data");
        let wt = data.join("worktrees").join("wt-1");
        let sock = dir.path().join("sock");
        let cred = dir.path().join("creds");
        let prof = dir.path().join("prof");
        for p in [&wt, &sock, &cred] {
            fs::create_dir_all(p).unwrap();
        }

        let spec = StrictIsolationSpec {
            profile_kind: IsolationProfileKind::WorkspaceCommand,
            assigned_write_roots: vec![wt.clone()],
            data_root: data.clone(),
            socket_dir: sock.clone(),
            keychain_paths: vec![],
            declared_credential_paths: vec![cred.clone()],
            egress_proxy_addr: None,
            extra_loopback_control_ports: vec![],
            profile_output_dir: prof,
        };
        let profile = render_macos_seatbelt_profile(&spec).unwrap();
        let wt_canon = fs::canonicalize(&wt).unwrap();
        let data_canon = fs::canonicalize(&data).unwrap();
        let expected_allow = format!("(allow file-read*\n  (subpath \"{}\")\n", wt.display());
        let expected_allow_canon = format!(
            "(allow file-read*\n  (subpath \"{}\")\n",
            wt_canon.display()
        );
        assert!(
            profile.contains(&expected_allow) || profile.contains(&expected_allow_canon),
            "profile={profile}"
        );
        assert!(profile.contains(&data_canon.display().to_string()));
        assert!(profile.contains(&sock.display().to_string()));
        assert!(profile.contains(&cred.display().to_string()));
    }

    #[test]
    fn prepare_platform_strict_launchers_validate_positive_missing_and_unenforceable() {
        let dir = local_test_dir("iso-prep").unwrap();
        let work = dir.path().join("work");
        let data = dir.path().join("data");
        let sock = dir.path().join("sock");
        let prof = dir.path().join("prof");
        for p in [&work, &data, &sock] {
            fs::create_dir_all(p).unwrap();
        }

        let spec = StrictIsolationSpec {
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

        let ok_probe = FakeProbe {
            outcome: SandboxProbeOutcome::Supported,
        };
        let linux_ok = prepare_linux_bwrap_launch(
            "/bin/echo",
            &["hi".into()],
            BTreeMap::new(),
            &spec,
            Some(&work),
            &ok_probe,
        )
        .unwrap();
        assert_eq!(linux_ok.backend_name, "linux-bubblewrap");
        assert!(linux_ok.seccomp_bpf.as_ref().is_some_and(|b| !b.is_empty()));
        assert!(linux_ok.egress_bridge.is_none());

        let mut proxy_spec = spec.clone();
        proxy_spec.egress_proxy_addr = Some("127.0.0.1:18080".parse().unwrap());
        let linux_proxy_ok = prepare_linux_bwrap_launch(
            "/bin/echo",
            &["hi".into()],
            BTreeMap::new(),
            &proxy_spec,
            Some(&work),
            &ok_probe,
        )
        .unwrap();
        assert_eq!(
            linux_proxy_ok
                .egress_bridge
                .as_ref()
                .map(|b| b.host_proxy_addr),
            Some("127.0.0.1:18080".parse().unwrap())
        );

        let mac_ok = prepare_macos_seatbelt_launch(
            "/bin/echo",
            &["hi".into()],
            BTreeMap::new(),
            &spec,
            &ok_probe,
        )
        .unwrap();
        assert_eq!(mac_ok.backend_name, "macos-seatbelt");

        assert_launcher_refuses(&spec, &work);
    }

    fn assert_launcher_refuses(spec: &StrictIsolationSpec, work: &Path) {
        let run_linux = |probe: &dyn IsolationBackendProbe| {
            prepare_linux_bwrap_launch("/bin/echo", &[], BTreeMap::new(), spec, Some(work), probe)
        };
        let miss_probe = FakeProbe {
            outcome: SandboxProbeOutcome::MissingBackend {
                detail: "absent".into(),
            },
        };
        assert!(matches!(
            run_linux(&miss_probe),
            Err(ProcessHostError::IsolationBackendMissing { .. })
        ));
        assert!(matches!(
            prepare_macos_seatbelt_launch("/bin/echo", &[], BTreeMap::new(), spec, &miss_probe),
            Err(ProcessHostError::IsolationBackendMissing { .. })
        ));

        let unenf_probe = FakeProbe {
            outcome: SandboxProbeOutcome::Unenforceable {
                detail: "refus".into(),
            },
        };
        assert!(matches!(
            run_linux(&unenf_probe),
            Err(ProcessHostError::IsolationObligationUnenforceable { .. })
        ));
        assert!(matches!(
            prepare_macos_seatbelt_launch("/bin/echo", &[], BTreeMap::new(), spec, &unenf_probe),
            Err(ProcessHostError::IsolationObligationUnenforceable { .. })
        ));
    }

    #[test]
    fn linux_bwrap_plan_accepts_bounded_proxy_and_rejects_invalid_specs() {
        let dir = local_test_dir("iso-prx").unwrap();
        let work = dir.path().join("work");
        let data = dir.path().join("data");
        let sock = dir.path().join("sock");
        let prof = dir.path().join("prof");
        for p in [&work, &data, &sock] {
            fs::create_dir_all(p).unwrap();
        }

        let spec = StrictIsolationSpec {
            profile_kind: IsolationProfileKind::WorkspaceCommand,
            assigned_write_roots: vec![work],
            data_root: data,
            socket_dir: sock,
            keychain_paths: vec![],
            declared_credential_paths: vec![],
            egress_proxy_addr: Some("127.0.0.1:18080".parse().unwrap()),
            extra_loopback_control_ports: vec![],
            profile_output_dir: prof,
        };

        let mut browser_spec = spec.clone();
        browser_spec.profile_kind = IsolationProfileKind::BrowserEngine;
        browser_spec.extra_loopback_control_ports = vec![9222, 9515];
        let proxy_plan =
            build_linux_bwrap_plan("/bin/echo", &[], &BTreeMap::new(), &browser_spec).unwrap();
        assert!(proxy_plan.bwrap_args.contains(&"--unshare-net".to_owned()));
        assert!(proxy_plan.egress_bridge.is_some());
        assert_eq!(proxy_plan.allowed_loopback_control_ports, vec![9222, 9515]);

        let mut invalid_proxy = spec;
        invalid_proxy.egress_proxy_addr = Some("10.0.0.1:8080".parse().unwrap());
        assert!(matches!(
            build_linux_bwrap_plan("/bin/echo", &[], &BTreeMap::new(), &invalid_proxy),
            Err(ProcessHostError::IsolationObligationUnenforceable { .. })
        ));
        assert!(proxy_plan.args_with_seccomp_fd(-1).is_err());
        assert!(
            proxy_plan
                .args_with_seccomp_fd(7)
                .unwrap()
                .windows(2)
                .any(|w| w == ["--seccomp", "7"])
        );
    }

    #[test]
    fn os_isolation_backend_probe_rejects_missing_paths_without_false_positive() {
        let missing = OsIsolationBackendProbe::with_paths(
            PathBuf::from("/nonexistent/sandbox-exec"),
            PathBuf::from("/nonexistent/bwrap"),
        );
        assert!(matches!(
            missing.probe_macos_seatbelt(
                missing.macos_sandbox_exec_path(),
                Path::new("/nonexistent/profile.sb")
            ),
            SandboxProbeOutcome::MissingBackend { .. }
        ));
        assert!(matches!(
            missing.probe_linux_bwrap(missing.linux_bwrap_path()),
            SandboxProbeOutcome::MissingBackend { .. }
        ));
    }
}
