// SPDX-License-Identifier: Apache-2.0
//! Trait commun [`DocumentConnector`] et adaptateurs des trois services F013.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use unleash_domain::{ClockPort, TimestampMs};

use crate::policy::{EndpointSecurityPolicy, HttpTimeouts};
use crate::types::{
    ConnectorError, ConnectorGrant, ConnectorProvider, DocumentListPage, DocumentMetadata,
    DocumentPayload, DocumentTargetRequest, ListDocumentsRequest, ReadDocumentRequest,
    WriteDocumentRequest, WriteDocumentResult,
};

pub mod google_drive;
pub mod notion;
pub mod onedrive;

pub use google_drive::GoogleDriveConnector;
pub use notion::NotionConnector;
pub use onedrive::OneDriveConnector;

/// Future boîte et `Send` utilisée par le port objet-safe [`DocumentConnector`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Horloge système par défaut implémentant [`ClockPort`].
#[derive(Debug, Default)]
pub struct SystemConnectorClock;

impl ClockPort for SystemConnectorClock {
    fn now_ms(&self) -> TimestampMs {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0_i64, |duration| {
                i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
            });
        TimestampMs::new(millis)
    }
}

/// Configuration partagée de construction d'un adaptateur de connecteur.
#[derive(Clone)]
pub struct ConnectorConfig {
    /// URL de base de l'API REST du fournisseur.
    pub base_url: String,
    /// URL de base optionnelle dédiée à l'upload (ex. `Google Drive` `/upload/drive/v3`).
    pub upload_base_url: Option<String>,
    /// Politique de sécurité réseau des endpoints.
    pub security_policy: EndpointSecurityPolicy,
    /// Délais bornés HTTP.
    pub timeouts: HttpTimeouts,
    /// Horloge injectée pour la provenance et le contrôle d'expiration.
    pub clock: Arc<dyn ClockPort>,
    /// En-tête `Notion-Version` épinglé pour le connecteur Notion.
    pub notion_version: String,
}

impl std::fmt::Debug for ConnectorConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectorConfig")
            .field("base_url", &self.base_url)
            .field("upload_base_url", &self.upload_base_url)
            .field("security_policy", &self.security_policy)
            .field("timeouts", &self.timeouts)
            .field("notion_version", &self.notion_version)
            .finish_non_exhaustive()
    }
}

impl ConnectorConfig {
    /// Construit une configuration de test loopback (`127.0.0.1` / `[::1]`).
    #[must_use]
    pub fn for_loopback_test(base_url: impl Into<String>, clock: Arc<dyn ClockPort>) -> Self {
        Self {
            base_url: base_url.into(),
            upload_base_url: None,
            security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
            timeouts: HttpTimeouts::default(),
            clock,
            notion_version: "2022-06-28".to_owned(),
        }
    }
}

/// Contrat unifié des adaptateurs documentaires (`Google Drive`, `OneDrive`, `Notion`).
pub trait DocumentConnector: Send + Sync {
    /// Fournisseur servi par cet adaptateur.
    fn provider(&self) -> ConnectorProvider;

    /// Parcourt ou recherche les documents sous une racine autorisée avec pagination opaque.
    fn list_documents<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: ListDocumentsRequest,
    ) -> BoxFuture<'a, Result<DocumentListPage, ConnectorError>>;

    /// Récupère et normalise les métadonnées d'un document précis.
    fn get_metadata<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: DocumentTargetRequest,
    ) -> BoxFuture<'a, Result<DocumentMetadata, ConnectorError>>;

    /// Télécharge ou exporte le document en streaming borné avec `SHA-256` et provenance canonique.
    fn read_document<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: ReadDocumentRequest,
    ) -> BoxFuture<'a, Result<DocumentPayload, ConnectorError>>;

    /// Crée ou met à jour un document ou des blocs sous précondition et clé d'idempotence.
    ///
    /// Ne réessaye jamais automatiquement après envoi : toute interruption post-dispatch
    /// retourne [`ConnectorError::OutcomeUnknown`].
    fn write_document<'a>(
        &'a self,
        grant: &'a ConnectorGrant,
        request: WriteDocumentRequest,
    ) -> BoxFuture<'a, Result<WriteDocumentResult, ConnectorError>>;
}
