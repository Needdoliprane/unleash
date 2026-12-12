// SPDX-License-Identifier: Apache-2.0
//! Raccordement daemon du runtime navigateur [`unleash_browser::BrowserPort`] et de son proxy
//! d'egress borné [`unleash_browser::EgressProxy`] (`AUD-UNL-018`).
//!
//! Encapsule :
//! - l'inventaire local des binaires `Chrome for Testing` / `chromedriver` ;
//! - l'instance partagée [`FantocciniBrowserAdapter`] (`WebDriver` W3C + contrôle `ModelPolicy::Forbidden`) ;
//! - l'ouverture bornée d'un [`EgressProxy`] par mandat (`RunId`, `LeaseId`, `ModelPolicy`, `EgressPolicy`)
//!   garantissant le filtrage anti-SSRF et l'interdiction d'egress hors périmètre.

use std::sync::Arc;

use unleash_browser::{
    BrowserContextHandle, BrowserError, BrowserPort, CloseContextResult, CloseReason, EgressPolicy,
    EgressProxy, FantocciniBrowserAdapter, LocalInventorySearchPaths, LocalRuntimeInventory,
    OpenContextRequest, inventory_local_runtimes,
};
use unleash_domain::{LeaseId, ModelPolicy, RunId};

/// Runtime navigateur côté daemon combinant [`FantocciniBrowserAdapter`] et [`EgressProxy`].
#[derive(Debug)]
pub struct DaemonBrowserRuntime {
    adapter: Arc<FantocciniBrowserAdapter>,
    search_paths: LocalInventorySearchPaths,
}

impl DaemonBrowserRuntime {
    /// Construit le runtime navigateur daemon avec un adaptateur `WebDriver` W3C et des chemins
    /// d'inventaire explicites.
    #[must_use]
    pub fn new(search_paths: LocalInventorySearchPaths) -> Self {
        Self {
            adapter: Arc::new(FantocciniBrowserAdapter::default()),
            search_paths,
        }
    }

    /// Accès au port abstrait [`BrowserPort`] porté par le daemon.
    #[must_use]
    pub fn browser_port(&self) -> Arc<dyn BrowserPort> {
        Arc::clone(&self.adapter) as Arc<dyn BrowserPort>
    }

    /// Inventorie les runtimes navigateur locaux disponibles (`Chrome for Testing` + `chromedriver`).
    #[must_use]
    pub fn inventory_runtimes(&self) -> LocalRuntimeInventory {
        inventory_local_runtimes(&self.search_paths)
    }

    /// Démarre un proxy d'egress loopback confiné pour un mandat navigateur (`AUD-UNL-018`).
    ///
    /// # Errors
    /// Retourne [`BrowserError`] si la politique ou le bind loopback échoue.
    pub async fn start_mandate_egress_proxy(
        &self,
        run_id: RunId,
        lease_id: LeaseId,
        model_policy: ModelPolicy,
        policy: EgressPolicy,
    ) -> Result<EgressProxy, BrowserError> {
        EgressProxy::start(run_id, lease_id, model_policy, policy).await
    }

    /// Ouvre un contexte navigateur W3C via [`BrowserPort::open_context`] (exige un runtime épinglé
    /// vérifié et un `EgressProxyBinding` actif).
    ///
    /// # Errors
    /// Retourne [`BrowserError`] si le runtime n'est pas qualifié, si l'egress ou le confinement
    /// échoue, ou si `chromedriver` refuse la session.
    pub async fn open_context(
        &self,
        request: OpenContextRequest,
    ) -> Result<BrowserContextHandle, BrowserError> {
        self.adapter.open_context(request).await
    }

    /// Ferme proprement une session navigateur active via [`BrowserPort::close_context`].
    ///
    /// # Errors
    /// Retourne [`BrowserError`] si la session est inconnue ou échoue à se fermer.
    pub async fn close_context(
        &self,
        handle: BrowserContextHandle,
        reason: CloseReason,
    ) -> Result<CloseContextResult, BrowserError> {
        self.adapter.close_context(handle, reason).await
    }
}
