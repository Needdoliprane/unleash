// SPDX-License-Identifier: Apache-2.0
//! Modes et garanties d'isolation OS (`Q-05`, `security-boundaries.md`, `REQ-SEC-005`).
//!
//! Raccorde le prévol réel des primitives OS ([`unleash_platform::isolation`]) et la preuve
//! d'un [`unleash_platform::egress::EgressProxy`] loopback lié pour attester les 5 capacités de
//! [`IsolationRequirements::strict_default`], tout en conservant le refus fail-closed de
//! [`HostIsolationProbe`] nu lorsqu'aucun proxy d'egress n'est qualifié ni lié.

use core::fmt;
use std::collections::BTreeSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use unleash_platform::egress::{EgressProxy, EgressProxyBinding};
use unleash_platform::isolation::{
    HostIsolationCapability, HostIsolationOs, HostIsolationProbeReport, IsolationPreflightPort,
    OsIsolationPreflight, StrictIsolationError, probe_host_isolation, probe_host_isolation_with,
};

use crate::error::ActionBrokerError;

/// Mode d'isolation d'un projet ou d'une exécution (`Q-05`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationMode {
    /// Mode par défaut : outils typés bornés mais exécutions de processus non confinées OS.
    #[default]
    Standard,
    /// Mode strict : exige un confinement OS réel (`sandbox-exec`/`bwrap`/proxy) et échoue fermé sinon.
    Strict,
}

impl IsolationMode {
    /// Chaîne wire canonique (`"standard"` ou `"strict"`).
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Strict => "strict",
        }
    }

    /// Libellé exact exposé aux clients UI (`security-boundaries.md` : jamais « isolé » en `standard`).
    #[must_use]
    pub const fn confinement_label(&self) -> &'static str {
        match self {
            Self::Standard => "non confiné",
            Self::Strict => "confinement OS strict",
        }
    }
}

/// Capacité atomique requise auprès du backend d'isolation OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationCapability {
    /// Restriction des écritures aux seules racines assignées.
    FilesystemWriteScoping,
    /// Interdiction en lecture de `data_root`, socket et trousseaux.
    ForbiddenPathsReadDeny,
    /// Sortie réseau contrainte au proxy d'egress local.
    NetworkEgressProxyOnly,
    /// Environnement épuré sans secrets généraux du parent.
    CleanEnvironment,
    /// Héritage du confinement par tous les processus descendants.
    SubprocessInheritance,
}

/// Exigences d'isolation dérivées de l'autorité effective pour une action donnée.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IsolationRequirements {
    /// Mode d'isolation effectif (`Standard` ou `Strict`).
    pub mode: IsolationMode,
    /// Indique si le confinement OS du processus est strictement exigé avant lancement.
    pub require_process_confinement: bool,
    /// Ensemble des capacités de confinement nécessaires.
    pub required_capabilities: BTreeSet<IsolationCapability>,
}

impl IsolationRequirements {
    /// Construit des exigences standard non confinées (adaptées aux outils typés sans confinement OS strict).
    #[must_use]
    pub fn standard_unconfined() -> Self {
        Self {
            mode: IsolationMode::Standard,
            require_process_confinement: false,
            required_capabilities: BTreeSet::new(),
        }
    }

    /// Construit des exigences strictes avec l'ensemble complet des garanties OS.
    #[must_use]
    pub fn strict_default() -> Self {
        Self {
            mode: IsolationMode::Strict,
            require_process_confinement: true,
            required_capabilities: BTreeSet::from([
                IsolationCapability::FilesystemWriteScoping,
                IsolationCapability::ForbiddenPathsReadDeny,
                IsolationCapability::NetworkEgressProxyOnly,
                IsolationCapability::CleanEnvironment,
                IsolationCapability::SubprocessInheritance,
            ]),
        }
    }

    /// Dérive les exigences d'isolation directement depuis une [`crate::EffectiveAuthority`].
    #[must_use]
    pub fn from_authority(authority: &crate::authority::EffectiveAuthority) -> Self {
        if authority.isolation_mode == IsolationMode::Strict || authority.require_action_isolation {
            let mut req = Self::strict_default();
            req.mode = authority.isolation_mode;
            req.require_process_confinement = true;
            req
        } else {
            Self::standard_unconfined()
        }
    }
}

/// Résultat du contrôle d'un backend d'isolation OS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IsolationBackendStatus {
    /// Le backend est présent et supporte toutes les capacités exigées.
    Available {
        /// Nom du backend (`macos-seatbelt`, `linux-bubblewrap`, etc.).
        backend_name: String,
        /// Capacités effectivement supportées.
        supported_capabilities: BTreeSet<IsolationCapability>,
        /// Version ou ABI observée.
        abi_version: String,
    },
    /// Le backend d'isolation requis est absent sur cette machine.
    MissingBackend {
        /// Nom du backend attendu.
        backend_name: String,
        /// Remédiation affichée à l'utilisateur.
        remediation: String,
    },
    /// Le backend est présent mais incapable d'imposer certaines obligations requises.
    Unenforceable {
        /// Nom du backend concerné.
        backend_name: String,
        /// Capacités manquantes.
        missing_capabilities: BTreeSet<IsolationCapability>,
        /// Raison technique.
        reason: String,
        /// Remédiation explicite.
        remediation: String,
    },
}

/// Port d'inspection des capacités du backend d'isolation OS.
pub trait IsolationProbePort: Send + Sync {
    /// Sonde la disponibilité réelle du backend d'isolation pour `req`.
    fn probe_isolation(&self, req: &IsolationRequirements) -> IsolationBackendStatus;
}

/// Sonde d'isolation par défaut sur l'hôte OS local (sans [`EgressProxy`] lié).
///
/// En mode `Standard` sans confinement exigé, rapporte `none_standard`. En mode `Strict`,
/// exécute le prévol réel des primitives OS via [`probe_host_isolation`], sans jamais prétendre
/// prouver [`IsolationCapability::NetworkEgressProxyOnly`] tant qu'un [`EgressProxy`] actif et
/// lié n'est pas fourni via [`HostIsolationProbe::with_egress_proxy`].
#[derive(Debug, Default, Clone, Copy)]
pub struct HostIsolationProbe;

impl HostIsolationProbe {
    /// Construit une sonde qualifiée combinant le prévol OS réel (`probe_host_isolation`)
    /// et la preuve vivante d'un [`EgressProxy`] loopback lié.
    #[must_use]
    pub fn with_egress_proxy(proxy: &EgressProxy) -> QualifiedHostIsolationProbe {
        Self::with_egress_proxy_binding(proxy.binding_proof())
    }

    /// Construit une sonde qualifiée à partir d'une preuve [`EgressProxyBinding`] existante.
    #[must_use]
    pub fn with_egress_proxy_binding(
        proxy_binding: EgressProxyBinding,
    ) -> QualifiedHostIsolationProbe {
        Self::with_egress_proxy_and_preflight(
            proxy_binding,
            Arc::new(OsIsolationPreflight::default()),
        )
    }

    /// Variante injectable de [`HostIsolationProbe::with_egress_proxy`] pour tests déterministes
    /// du prévol OS.
    #[must_use]
    pub fn with_egress_proxy_and_preflight(
        proxy_binding: EgressProxyBinding,
        preflight: Arc<dyn IsolationPreflightPort>,
    ) -> QualifiedHostIsolationProbe {
        QualifiedHostIsolationProbe {
            proxy_binding,
            preflight,
        }
    }
}

impl IsolationProbePort for HostIsolationProbe {
    fn probe_isolation(&self, req: &IsolationRequirements) -> IsolationBackendStatus {
        if !req.require_process_confinement && req.mode == IsolationMode::Standard {
            return standard_available_status();
        }

        let report = match probe_host_isolation() {
            Ok(report) => report,
            Err(err) => return map_strict_error_to_status(err, &req.required_capabilities),
        };

        let supported_capabilities = map_os_capabilities(&report);
        if req
            .required_capabilities
            .contains(&IsolationCapability::NetworkEgressProxyOnly)
        {
            return IsolationBackendStatus::Unenforceable {
                backend_name: report.backend_name,
                missing_capabilities: BTreeSet::from([IsolationCapability::NetworkEgressProxyOnly]),
                reason: String::from(
                    "Prévol OS réussi mais aucun EgressProxy loopback lié n'est prouvé pour NetworkEgressProxyOnly",
                ),
                remediation: String::from(
                    "Lier un EgressProxy actif via HostIsolationProbe::with_egress_proxy(...) ou repasser explicitement le projet en standard",
                ),
            };
        }

        finalize_capability_status(report, supported_capabilities, &req.required_capabilities)
    }
}

/// Sonde d'isolation OS qualifiée combinant le prévol OS réel et un [`EgressProxy`] loopback actif.
#[derive(Clone)]
pub struct QualifiedHostIsolationProbe {
    proxy_binding: EgressProxyBinding,
    preflight: Arc<dyn IsolationPreflightPort>,
}

impl QualifiedHostIsolationProbe {
    /// Construit une sonde qualifiée associant un proxy lié et un port de prévol injectable.
    #[must_use]
    pub fn with_preflight(
        proxy_binding: EgressProxyBinding,
        preflight: Arc<dyn IsolationPreflightPort>,
    ) -> Self {
        Self {
            proxy_binding,
            preflight,
        }
    }
}

impl fmt::Debug for QualifiedHostIsolationProbe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QualifiedHostIsolationProbe")
            .field("proxy_addr", &self.proxy_binding.addr())
            .field("proxy_active", &self.proxy_binding.is_active())
            .finish_non_exhaustive()
    }
}

impl IsolationProbePort for QualifiedHostIsolationProbe {
    fn probe_isolation(&self, req: &IsolationRequirements) -> IsolationBackendStatus {
        if !req.require_process_confinement && req.mode == IsolationMode::Standard {
            return standard_available_status();
        }

        let report = match probe_host_isolation_with(self.preflight.as_ref()) {
            Ok(report) => report,
            Err(err) => return map_strict_error_to_status(err, &req.required_capabilities),
        };

        // Fail-closed sous Linux (E5) : tant que unleash-process-host ne câble pas
        // un véritable relais UDS<->TCP dans --unshare-net et le passage effectif du
        // descripteur --seccomp <fd>, QualifiedHostIsolationProbe refuse strictement
        // de déclarer Available avec NetworkEgressProxyOnly.
        if report.os == HostIsolationOs::Linux {
            return IsolationBackendStatus::Unenforceable {
                backend_name: report.backend_name,
                missing_capabilities: BTreeSet::from([
                    IsolationCapability::NetworkEgressProxyOnly,
                    IsolationCapability::SubprocessInheritance,
                ]),
                reason: String::from(
                    "linux_bwrap_seccomp_and_egress_bridge_not_wired_in_host : le relais UDS<->TCP dans --unshare-net et le passage --seccomp <fd> ne sont pas encore actifs dans unleash-process-host",
                ),
                remediation: String::from(
                    "Exécuter sous macOS Seatbelt qualifié avec EgressProxy actif ou repasser explicitement le projet en standard",
                ),
            };
        }

        let mut supported_capabilities = map_os_capabilities(&report);
        let addr = self.proxy_binding.addr();
        let proxy_valid =
            self.proxy_binding.is_active() && addr.ip().is_loopback() && addr.port() != 0;
        if proxy_valid {
            supported_capabilities.insert(IsolationCapability::NetworkEgressProxyOnly);
        } else if req
            .required_capabilities
            .contains(&IsolationCapability::NetworkEgressProxyOnly)
        {
            return IsolationBackendStatus::Unenforceable {
                backend_name: report.backend_name,
                missing_capabilities: BTreeSet::from([IsolationCapability::NetworkEgressProxyOnly]),
                reason: String::from(
                    "EgressProxy loopback révoqué, arrêté ou hors périmètre loopback",
                ),
                remediation: String::from(
                    "Démarrer un EgressProxy loopback actif avant le lancement strict ou repasser explicitement en standard",
                ),
            };
        }

        let abi_suffix = if proxy_valid { "+egress-proxy" } else { "" };
        let mut adjusted = report;
        adjusted.abi_version.push_str(abi_suffix);
        finalize_capability_status(adjusted, supported_capabilities, &req.required_capabilities)
    }
}

fn standard_available_status() -> IsolationBackendStatus {
    IsolationBackendStatus::Available {
        backend_name: String::from("none_standard"),
        supported_capabilities: BTreeSet::new(),
        abi_version: String::from("standard-unconfined"),
    }
}

fn map_os_capabilities(report: &HostIsolationProbeReport) -> BTreeSet<IsolationCapability> {
    report
        .supported_capabilities
        .iter()
        .map(|cap| match cap {
            HostIsolationCapability::FilesystemWriteScoping => {
                IsolationCapability::FilesystemWriteScoping
            }
            HostIsolationCapability::ForbiddenPathsReadDeny => {
                IsolationCapability::ForbiddenPathsReadDeny
            }
            HostIsolationCapability::NetworkEgressProxyOnly => {
                IsolationCapability::NetworkEgressProxyOnly
            }
            HostIsolationCapability::CleanEnvironment => IsolationCapability::CleanEnvironment,
            HostIsolationCapability::SubprocessInheritance => {
                IsolationCapability::SubprocessInheritance
            }
        })
        .collect()
}

fn map_strict_error_to_status(
    err: StrictIsolationError,
    required: &BTreeSet<IsolationCapability>,
) -> IsolationBackendStatus {
    match err {
        StrictIsolationError::StrictIsolationUnavailable {
            backend,
            reason,
            backend_missing: true,
            remediation,
        } => IsolationBackendStatus::MissingBackend {
            backend_name: backend,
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
        } => IsolationBackendStatus::Unenforceable {
            backend_name: backend,
            missing_capabilities: required.clone(),
            reason,
            remediation,
        },
        other => IsolationBackendStatus::Unenforceable {
            backend_name: String::from("strict-isolation"),
            missing_capabilities: required.clone(),
            reason: other.to_string(),
            remediation: String::from(
                "Vérifier la disponibilité du backend strict ou repasser explicitement en standard",
            ),
        },
    }
}

fn finalize_capability_status(
    report: HostIsolationProbeReport,
    supported_capabilities: BTreeSet<IsolationCapability>,
    required: &BTreeSet<IsolationCapability>,
) -> IsolationBackendStatus {
    let missing: BTreeSet<IsolationCapability> = required
        .difference(&supported_capabilities)
        .copied()
        .collect();
    if missing.is_empty() {
        IsolationBackendStatus::Available {
            backend_name: report.backend_name,
            supported_capabilities,
            abi_version: report.abi_version,
        }
    } else {
        IsolationBackendStatus::Unenforceable {
            backend_name: report.backend_name,
            missing_capabilities: missing,
            reason: String::from(
                "Capacités OS insuffisantes pour couvrir toutes les exigences strictes",
            ),
            remediation: String::from(
                "Qualifier le backend complet ou repasser explicitement le projet en standard",
            ),
        }
    }
}

/// Valide les exigences d'isolation auprès de `probe` sans jamais effectuer de repli vers `Standard`.
///
/// # Errors
/// Retourne [`ActionBrokerError::IsolationBackendMissing`] ou
/// [`ActionBrokerError::IsolationObligationUnenforceable`] si le confinement requis manque.
pub fn verify_isolation_requirements(
    req: &IsolationRequirements,
    probe: &dyn IsolationProbePort,
) -> Result<String, ActionBrokerError> {
    if req.mode == IsolationMode::Standard && !req.require_process_confinement {
        return Ok(String::from("none_standard"));
    }

    match probe.probe_isolation(req) {
        IsolationBackendStatus::Available {
            backend_name,
            supported_capabilities,
            ..
        } => {
            let missing: Vec<_> = req
                .required_capabilities
                .difference(&supported_capabilities)
                .collect();
            if missing.is_empty() {
                Ok(backend_name)
            } else {
                Err(ActionBrokerError::IsolationObligationUnenforceable {
                    backend: backend_name,
                    reason: format!("Capacités d'isolation manquantes : {missing:?}"),
                    remediation: String::from(
                        "Fournir un backend complet ou repasser explicitement le projet en mode standard",
                    ),
                })
            }
        }
        IsolationBackendStatus::MissingBackend {
            backend_name,
            remediation,
        } => Err(ActionBrokerError::IsolationBackendMissing {
            backend: backend_name,
            remediation,
        }),
        IsolationBackendStatus::Unenforceable {
            backend_name,
            reason,
            remediation,
            ..
        } => Err(ActionBrokerError::IsolationObligationUnenforceable {
            backend: backend_name,
            reason,
            remediation,
        }),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::path::Path;
    use unleash_domain::{LeaseId, ModelPolicy, RunId};
    use unleash_platform::egress::EgressPolicy;
    use unleash_platform::isolation::HostIsolationOs;

    struct FakePreflight {
        os: HostIsolationOs,
        result: Result<String, StrictIsolationError>,
    }

    impl IsolationPreflightPort for FakePreflight {
        fn target_os(&self) -> HostIsolationOs {
            self.os
        }

        fn preflight_macos_seatbelt(
            &self,
            _sandbox_exec: &Path,
        ) -> Result<String, StrictIsolationError> {
            self.result.clone()
        }

        fn preflight_linux_bwrap(&self, _bwrap: &Path) -> Result<String, StrictIsolationError> {
            self.result.clone()
        }
    }

    async fn start_dummy_egress_proxy() -> EgressProxy {
        let policy = EgressPolicy::from_urls(&["https://api.example.com"]).unwrap();
        EgressProxy::start(
            RunId::from_u128(505),
            LeaseId::from_u128(506),
            ModelPolicy::Forbidden,
            policy,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn qualified_probe_with_injected_preflight_attests_five_capabilities_and_fails_on_revoke()
    {
        let proxy = start_dummy_egress_proxy().await;
        let mac_ok_preflight = Arc::new(FakePreflight {
            os: HostIsolationOs::MacOs,
            result: Ok(String::from("macos-seatbelt-sbpl-v1")),
        });
        let probe = HostIsolationProbe::with_egress_proxy_and_preflight(
            proxy.binding_proof(),
            mac_ok_preflight,
        );

        let backend =
            verify_isolation_requirements(&IsolationRequirements::strict_default(), &probe)
                .unwrap();
        assert_eq!(backend, "macos-seatbelt");

        let status = probe.probe_isolation(&IsolationRequirements::strict_default());
        match status {
            IsolationBackendStatus::Available {
                supported_capabilities,
                ..
            } => {
                assert_eq!(supported_capabilities.len(), 5);
                assert!(
                    supported_capabilities
                        .contains(&IsolationCapability::NetworkEgressProxyOnly)
                );
            }
            other => panic!("attendu Available, reçu {other:?}"),
        }

        // Sous Linux, même si bwrap passe le prévol, QualifiedHostIsolationProbe reste fail-closed
        // tant que le relais UDS<->TCP et --seccomp <fd> ne sont pas câblés dans unleash-process-host.
        let linux_preflight = Arc::new(FakePreflight {
            os: HostIsolationOs::Linux,
            result: Ok(String::from("linux-bwrap-unshare-net-v1")),
        });
        let linux_probe = HostIsolationProbe::with_egress_proxy_and_preflight(
            proxy.binding_proof(),
            linux_preflight,
        );
        let linux_err =
            verify_isolation_requirements(&IsolationRequirements::strict_default(), &linux_probe)
                .unwrap_err();
        assert!(matches!(
            linux_err,
            ActionBrokerError::IsolationObligationUnenforceable { ref reason, .. }
                if reason.contains("linux_bwrap_seccomp_and_egress_bridge_not_wired_in_host")
        ));

        // Dès révocation du proxy, la capacité NetworkEgressProxyOnly retombe fail-closed.
        proxy.revoke();
        let revoked_err =
            verify_isolation_requirements(&IsolationRequirements::strict_default(), &probe)
                .unwrap_err();
        assert!(matches!(
            revoked_err,
            ActionBrokerError::IsolationObligationUnenforceable { .. }
        ));
        proxy.shutdown().await;
    }

    #[tokio::test]
    async fn qualified_probe_stays_fail_closed_when_os_preflight_fails() {
        let proxy = start_dummy_egress_proxy().await;
        let failing_userns = Arc::new(FakePreflight {
            os: HostIsolationOs::Linux,
            result: Err(StrictIsolationError::StrictIsolationUnavailable {
                backend: String::from("linux-bubblewrap"),
                reason: String::from("bwrap --unshare-all --unshare-net refusé : userns disabled"),
                backend_missing: false,
                remediation: String::from("Activer userns"),
            }),
        });
        let probe_unenforceable = HostIsolationProbe::with_egress_proxy_and_preflight(
            proxy.binding_proof(),
            failing_userns,
        );
        let err_unenforceable = verify_isolation_requirements(
            &IsolationRequirements::strict_default(),
            &probe_unenforceable,
        )
        .unwrap_err();
        assert!(matches!(
            err_unenforceable,
            ActionBrokerError::IsolationObligationUnenforceable { ref reason, .. }
                if reason.contains("userns disabled")
        ));

        let missing_bin = Arc::new(FakePreflight {
            os: HostIsolationOs::MacOs,
            result: Err(StrictIsolationError::StrictIsolationUnavailable {
                backend: String::from("macos-seatbelt"),
                reason: String::from("sandbox-exec introuvable"),
                backend_missing: true,
                remediation: String::from("Restaurer sandbox-exec"),
            }),
        });
        let probe_missing = HostIsolationProbe::with_egress_proxy_and_preflight(
            proxy.binding_proof(),
            missing_bin,
        );
        let err_missing = verify_isolation_requirements(
            &IsolationRequirements::strict_default(),
            &probe_missing,
        )
        .unwrap_err();
        assert!(matches!(
            err_missing,
            ActionBrokerError::IsolationBackendMissing { .. }
        ));
        proxy.shutdown().await;
    }

    #[tokio::test]
    async fn qualified_probe_matches_real_os_preflight_without_false_positive() {
        let proxy = start_dummy_egress_proxy().await;
        let real_probe = HostIsolationProbe::with_egress_proxy(&proxy);
        let bare_res = verify_isolation_requirements(
            &IsolationRequirements::strict_default(),
            &HostIsolationProbe,
        );
        assert!(bare_res.is_err());

        let expected_os_ok = probe_host_isolation();
        let qualified_res =
            verify_isolation_requirements(&IsolationRequirements::strict_default(), &real_probe);
        match (expected_os_ok, qualified_res) {
            (Ok(report), Ok(backend)) if report.os == HostIsolationOs::MacOs => {
                assert_eq!(backend, report.backend_name);
            }
            (
                Ok(report),
                Err(ActionBrokerError::IsolationObligationUnenforceable { reason, .. }),
            ) if report.os == HostIsolationOs::Linux => {
                assert!(reason.contains("linux_bwrap_seccomp_and_egress_bridge_not_wired_in_host"));
            }
            (Err(_), Err(err)) => assert!(matches!(
                err,
                ActionBrokerError::IsolationBackendMissing { .. }
                    | ActionBrokerError::IsolationObligationUnenforceable { .. }
            )),
            (os_res, qual_res) => panic!(
                "divergence entre prévol OS réel ({os_res:?}) et sonde qualifiée ({qual_res:?})"
            ),
        }
        proxy.shutdown().await;
    }
}
