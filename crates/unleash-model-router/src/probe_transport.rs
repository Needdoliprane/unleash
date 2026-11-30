//! One generation probe to an approved remote destination, through the caller's broker.
//! The caller owns admission, placement evidence, budget and final resource disposition.
//! REQ-MODEL-015 : la destination est celle de la preuve de placement ; le transport n'ajoute
//! ni proxy implicite, ni redirection suivie, ni essai renouvelé.

use std::fmt;

use unleash_action_broker::{ActionBrokerError, ActionReceipt, BoxFuture};
use unleash_domain::{ActionId, DispatchId, SecretRef, Sha256Digest, TimestampMs};
use unleash_protocol::provider_probe::{
    RemoteProbeDialect, RemoteProbePlacement, RemoteProbeRequestBinding,
    admitted_remote_probe_digest,
};

use crate::transport::{BrokerDispatch, ProfileRef, TransportError};

const MAX_BODY: usize = 65_536;
const MAX_MODEL: usize = 256;

/// Limites temporelles d'une sonde admise.
#[derive(Debug, Clone, Copy)]
pub struct ProbeLimits {
    /// Délai maximal d'établissement de la connexion, en millisecondes.
    pub connect_ms: u64,
    /// Délai maximal de l'échange entier, en millisecondes.
    pub total_ms: u64,
}

/// Entrées exactes d'une admission distante que le transport fige.
pub struct AdmittedProbe<'a> {
    /// Placement retenu par l'admission durable.
    pub placement: &'a RemoteProbePlacement,
    /// Dialecte qualifié.
    pub dialect: RemoteProbeDialect,
    /// Hôte autorisé.
    pub host: &'a str,
    /// Fournisseur configuré.
    pub provider: &'a str,
    /// Modèle exact.
    pub model: &'a str,
    /// Identité de version du profil.
    pub profile: ProfileRef,
    /// Bornes temporelles réduites.
    pub limits: ProbeLimits,
    /// Octets canoniques du corps natif.
    pub body: Vec<u8>,
    /// Référence opaque du secret, jamais sa valeur.
    pub secret_ref: SecretRef,
}

/// Immutable native probe request bound to an approved remote placement. It stores only an
/// opaque credential reference.
#[expect(
    dead_code,
    reason = "Témoin rouge T-F012-006/015 : l'exécuteur du transport est implémenté au vert"
)]
#[derive(Clone)]
pub struct FrozenProbeRequest {
    dialect: RemoteProbeDialect,
    url: reqwest::Url,
    host: String,
    port: u16,
    provider: String,
    model: String,
    body: Vec<u8>,
    body_digest: Sha256Digest,
    secret_ref: SecretRef,
    connect_ms: u64,
    total_ms: u64,
    digest: Sha256Digest,
}

impl fmt::Debug for FrozenProbeRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrozenProbeRequest").finish_non_exhaustive()
    }
}

impl FrozenProbeRequest {
    /// Freeze the native request of an admitted probe on its approved remote placement.
    ///
    /// # Errors
    /// Rejects a route, host, port or dialect that differs from the placement, an oversized
    /// body or model, and inconsistent time bounds.
    pub fn from_admitted_body(admitted: AdmittedProbe<'_>) -> Result<Self, TransportError> {
        let AdmittedProbe {
            placement,
            dialect,
            host,
            provider,
            model,
            profile,
            limits,
            body,
            secret_ref,
        } = admitted;
        let url = reqwest::Url::parse(&placement.endpoint).map_err(|_| TransportError::InvalidRequest)?;
        if url.scheme() != "https"
            || url.host_str() != Some(host)
            || host != placement.host
            || url.port_or_known_default() != Some(placement.port)
            || url.path() != dialect.route()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || provider.trim().is_empty()
            || model.trim().is_empty()
            || model.len() > MAX_MODEL
            || body.len() > MAX_BODY
            || !(1..=limits.total_ms).contains(&limits.connect_ms)
        {
            return Err(TransportError::InvalidRequest);
        }
        let body_digest = Sha256Digest::from_bytes(&body);
        let request = RemoteProbeRequestBinding {
            dialect,
            endpoint: url.as_str(),
            host,
            port: placement.port,
            profile_id: profile.id.as_str(),
            profile_version: profile.version,
            profile_digest: profile.digest,
            connect_ms: limits.connect_ms,
            total_ms: limits.total_ms,
            body_digest,
            secret_ref_digest: Sha256Digest::from_bytes(secret_ref.as_opaque_str().as_bytes()),
        }
        .digest()
        .map_err(|_| TransportError::Digest)?;
        let digest =
            admitted_remote_probe_digest(request, placement).map_err(|_| TransportError::Digest)?;
        Ok(Self {
            dialect,
            url,
            host: host.to_owned(),
            port: placement.port,
            provider: provider.to_owned(),
            model: model.to_owned(),
            body,
            body_digest,
            secret_ref,
            connect_ms: limits.connect_ms,
            total_ms: limits.total_ms,
            digest,
        })
    }

    /// Digest binding the native request, the placement and the durable admission.
    pub const fn payload_digest(&self) -> Sha256Digest {
        self.digest
    }

    /// Digest of the exact frozen body, bound into the probe's broker intent.
    pub const fn body_digest(&self) -> Sha256Digest {
        self.body_digest
    }
}

/// Exact attribution of a completed remote probe exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeObservation {
    /// Action owning the exchange.
    pub action_id: ActionId,
    /// Transport dispatch actually executed.
    pub dispatch_id: DispatchId,
    /// Admitted request, as recorded by the durable dispatch marker.
    pub request_digest: Sha256Digest,
    /// Bounded response body actually received.
    pub response_digest: Sha256Digest,
    /// Canonical digest of the observed outcome.
    pub outcome_digest: Sha256Digest,
    /// Usage reported by the provider, when reported.
    pub usage: Option<unleash_protocol::provider_probe::ProbeUsage>,
    /// Local time at which the response was observed.
    pub observed_at_ms: TimestampMs,
}

/// Identity the transport must obtain from its owner immediately before any exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeDispatchPermit {
    /// Action whose dispatch was committed.
    pub action_id: ActionId,
    /// Transport dispatch recorded by the writer.
    pub dispatch_id: DispatchId,
    /// Admitted native request.
    pub request_digest: Sha256Digest,
}

/// Adopts the observation before broker success is published.
pub trait ProbeObservationPort: Send + Sync {
    /// Acknowledge exact adoption or preserve an unknown outcome.
    fn persist<'a>(
        &'a self,
        observation: &'a ProbeObservation,
    ) -> BoxFuture<'a, Result<(), ProbeTransportError>>;
}

/// Failure detected before a usable broker result was obtained.
#[derive(Debug, thiserror::Error)]
pub enum ProbeTransportError {
    /// Invalid request or action binding.
    #[error("invalid remote probe request")]
    InvalidRequest,
    /// Unable to build the canonical identity.
    #[error("remote probe digest unavailable")]
    Digest,
    /// The result could not be staged.
    #[error("remote probe staging unavailable")]
    StagingUnavailable,
}

/// Trust roots applied to the TLS validation of a remote probe.
#[derive(Debug, Clone, Default)]
pub struct ProbeTlsRoots {
    #[expect(
        dead_code,
        reason = "Témoin rouge T-F012-006/015 : l'exécuteur du transport est implémenté au vert"
    )]
    pinned: Vec<reqwest::Certificate>,
}

impl ProbeTlsRoots {
    /// Validation of the platform store; no root is added or replaced.
    #[must_use]
    pub const fn platform() -> Self {
        Self { pinned: Vec::new() }
    }

    /// Replace the platform validation by these DER roots only. Reserved for tests and
    /// isolation: the product validates remote providers with the platform store.
    ///
    /// # Errors
    /// Rejects an unreadable DER certificate.
    pub fn pinned(der_roots: &[Vec<u8>]) -> Result<Self, TransportError> {
        let pinned = der_roots
            .iter()
            .map(|der| {
                reqwest::Certificate::from_der(der).map_err(|_| TransportError::InvalidRequest)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { pinned })
    }

    #[expect(
        dead_code,
        reason = "Témoin rouge T-F012-006/015 : l'exécuteur du transport est implémenté au vert"
    )]
    pub(crate) fn apply(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        if self.pinned.is_empty() {
            builder
        } else {
            builder.tls_certs_only(self.pinned.iter().cloned())
        }
    }
}

/// Broker result of one probe exchange.
pub struct ProbeExecution {
    /// Actual broker response; an error may indicate an uncertain durable observation.
    pub receipt: Result<ActionReceipt, ActionBrokerError>,
}

/// Execute one admitted probe through the caller's broker and its journal.
///
/// # Errors
/// Rejects a request or dispatch diverging from the admitted placement.
///
/// # Cancellation safety
/// After the dispatch commit, cancellation requires reconciliation, never another POST.
pub async fn execute_remote_probe(
    request: FrozenProbeRequest,
    dispatch: BrokerDispatch<'_>,
    port: &dyn ProbeObservationPort,
    take_permit: impl FnOnce(ProbeDispatchPermit) -> Result<(), ProbeTransportError> + Send + 'static,
    roots: &ProbeTlsRoots,
) -> Result<ProbeExecution, ProbeTransportError> {
    let _ = (request, dispatch, port, take_permit, roots);
    // TÉMOIN ROUGE (T-F012-006/015) : aucun transport de sonde distante n'est encore exécuté.
    Err(ProbeTransportError::InvalidRequest)
}
