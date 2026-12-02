// SPDX-License-Identifier: Apache-2.0
// SEC-002 / T-F017-005 / REQ-SEC-005 / Q-05
//! Tests dédiés SEC-002 pour `unleash-action-broker` :
//! Qualification dynamique de l'isolation stricte Linux (`bwrap + --seccomp <fd>` + `EgressProxy` actif)
//! sans rejet codé en dur, et maintien du refus fail-closed lorsque le prévol ou le proxy échoue.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::path::Path;
use std::sync::Arc;

use unleash_action_broker::isolation::QualifiedHostIsolationProbe;
use unleash_action_broker::{
    ActionBrokerError, HostIsolationProbe, IsolationBackendStatus, IsolationCapability,
    IsolationProbePort, IsolationRequirements, verify_isolation_requirements,
};
use unleash_domain::{LeaseId, ModelPolicy, RunId};
use unleash_platform::egress::{EgressPolicy, EgressProxy};
use unleash_platform::isolation::{
    HostIsolationOs, IsolationPreflightPort, StrictIsolationError, probe_host_isolation,
};

struct ScriptedLinuxPreflight {
    result: Result<String, StrictIsolationError>,
}

impl IsolationPreflightPort for ScriptedLinuxPreflight {
    fn target_os(&self) -> HostIsolationOs {
        HostIsolationOs::Linux
    }

    fn preflight_macos_seatbelt(
        &self,
        _sandbox_exec: &Path,
    ) -> Result<String, StrictIsolationError> {
        Err(StrictIsolationError::StrictIsolationUnavailable {
            backend: String::from("macos-seatbelt"),
            reason: String::from("not macOS"),
            backend_missing: true,
            remediation: String::from("use Linux"),
        })
    }

    fn preflight_linux_bwrap(&self, _bwrap: &Path) -> Result<String, StrictIsolationError> {
        self.result.clone()
    }
}

async fn start_proxy() -> EgressProxy {
    let policy = EgressPolicy::from_urls(&["https://api.example.com"]).unwrap();
    EgressProxy::start(
        RunId::from_u128(0x5EC0_0210),
        LeaseId::from_u128(0x5EC0_0211),
        ModelPolicy::Forbidden,
        policy,
    )
    .await
    .unwrap()
}

fn linux_probe_with(
    proxy: &EgressProxy,
    result: Result<String, StrictIsolationError>,
) -> QualifiedHostIsolationProbe {
    HostIsolationProbe::with_egress_proxy_and_preflight(
        proxy.binding_proof(),
        Arc::new(ScriptedLinuxPreflight { result }),
    )
}

#[tokio::test]
async fn t_sec_002_qualified_probe_dynamically_qualifies_linux_with_seccomp_and_proxy() {
    let proxy = start_proxy().await;

    // 1. Linux bwrap + --seccomp OK ET proxy actif -> Available (5 capacités).
    let probe = linux_probe_with(
        &proxy,
        Ok(String::from("linux-bwrap-unshare-net-seccomp-v1")),
    );
    match &probe.probe_isolation(&IsolationRequirements::strict_default()) {
        IsolationBackendStatus::Available {
            backend_name,
            supported_capabilities,
            abi_version,
        } => {
            assert_eq!(backend_name, "linux-bubblewrap");
            assert_eq!(supported_capabilities.len(), 5);
            assert!(supported_capabilities.contains(&IsolationCapability::NetworkEgressProxyOnly));
            assert!(supported_capabilities.contains(&IsolationCapability::SubprocessInheritance));
            assert_eq!(
                abi_version,
                "linux-bwrap-unshare-net-seccomp-v1+egress-proxy"
            );
        }
        other => panic!("expected Available for Linux bwrap+seccomp + active proxy, got {other:?}"),
    }
    assert_eq!(
        verify_isolation_requirements(&IsolationRequirements::strict_default(), &probe).unwrap(),
        "linux-bubblewrap"
    );

    // 2. Prévol bwrap+seccomp en échec (userns/AppArmor) avec proxy actif -> Unenforceable fail-closed.
    let probe_fail = linux_probe_with(
        &proxy,
        Err(StrictIsolationError::StrictIsolationUnavailable {
            backend: String::from("linux-bubblewrap"),
            reason: String::from("bwrap --unshare-all --unshare-net --seccomp refusé (EPERM)"),
            backend_missing: false,
            remediation: String::from("Activer user namespaces non privilégiés"),
        }),
    );
    assert!(matches!(
        probe_fail.probe_isolation(&IsolationRequirements::strict_default()),
        IsolationBackendStatus::Unenforceable { ref reason, .. } if reason.contains("--seccomp")
    ));
    assert!(matches!(
        verify_isolation_requirements(&IsolationRequirements::strict_default(), &probe_fail),
        Err(ActionBrokerError::IsolationObligationUnenforceable { .. })
    ));

    // 3. Binaire bwrap absent -> MissingBackend fail-closed.
    let probe_missing = linux_probe_with(
        &proxy,
        Err(StrictIsolationError::StrictIsolationUnavailable {
            backend: String::from("linux-bubblewrap"),
            reason: String::from("bwrap absent"),
            backend_missing: true,
            remediation: String::from("Installer bubblewrap"),
        }),
    );
    assert!(matches!(
        probe_missing.probe_isolation(&IsolationRequirements::strict_default()),
        IsolationBackendStatus::MissingBackend { .. }
    ));
    assert!(matches!(
        verify_isolation_requirements(&IsolationRequirements::strict_default(), &probe_missing),
        Err(ActionBrokerError::IsolationBackendMissing { .. })
    ));

    // 4. Révocation du proxy -> Unenforceable avec NetworkEgressProxyOnly manquant.
    proxy.revoke();
    match probe.probe_isolation(&IsolationRequirements::strict_default()) {
        IsolationBackendStatus::Unenforceable {
            missing_capabilities,
            ..
        } => {
            assert!(missing_capabilities.contains(&IsolationCapability::NetworkEgressProxyOnly));
        }
        other => panic!("expected Unenforceable after proxy.revoke(), got {other:?}"),
    }
    assert!(matches!(
        verify_isolation_requirements(&IsolationRequirements::strict_default(), &probe),
        Err(ActionBrokerError::IsolationObligationUnenforceable { .. })
    ));

    // 5. Cohérence réelle avec probe_host_isolation() : jamais de faux positif.
    let proxy2 = start_proxy().await;
    let real_probe = HostIsolationProbe::with_egress_proxy(&proxy2);
    match (
        probe_host_isolation(),
        verify_isolation_requirements(&IsolationRequirements::strict_default(), &real_probe),
    ) {
        (Ok(report), Ok(backend)) => assert_eq!(backend, report.backend_name),
        (Err(_), Err(err)) => assert!(matches!(
            err,
            ActionBrokerError::IsolationBackendMissing { .. }
                | ActionBrokerError::IsolationObligationUnenforceable { .. }
        )),
        (os_res, qual_res) => panic!(
            "real OS probe ({os_res:?}) diverged from QualifiedHostIsolationProbe ({qual_res:?})"
        ),
    }

    proxy.shutdown().await;
    proxy2.shutdown().await;
}
