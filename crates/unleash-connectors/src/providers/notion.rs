// SPDX-License-Identifier: Apache-2.0
//! Adaptateur `Notion` REST API v1 (`REQ-DOC-001`..`011`).

use crate::providers::{BoxFuture, ConnectorConfig, DocumentConnector};
use crate::types::{
    ConnectorError, ConnectorGrant, ConnectorProvider, DocumentListPage, DocumentMetadata,
    DocumentPayload, DocumentTargetRequest, ListDocumentsRequest, ProviderPrincipalBinding,
    ReadDocumentRequest, WriteDocumentRequest, WriteDocumentResult,
};

/// Adaptateur du connecteur documentaire `Notion` REST v1.
#[derive(Debug, Clone)]
pub struct NotionConnector {
    _config: ConnectorConfig,
}

impl NotionConnector {
    /// Construit un adaptateur `Notion` validé selon la politique réseau configurée.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] si la configuration est invalide.
    pub fn new(config: ConnectorConfig) -> Result<Self, ConnectorError> {
        Ok(Self { _config: config })
    }

    /// Vérifie l'identité du bot d'intégration via `GET /users/me` et construit la liaison
    /// [`ProviderPrincipalBinding`] (`AC-F013-008`, `R6`).
    ///
    /// # Errors
    /// Retourne [`ConnectorError`] en cas de refus d'authentification ou de réponse invalide.
    pub async fn verify_integration_identity(
        &self,
        _grant: &ConnectorGrant,
    ) -> Result<ProviderPrincipalBinding, ConnectorError> {
        Err(ConnectorError::InvalidConfiguration {
            reason: "unimplemented".to_owned(),
        })
    }
}

impl DocumentConnector for NotionConnector {
    fn provider(&self) -> ConnectorProvider {
        ConnectorProvider::Notion
    }

    fn list_documents<'a>(
        &'a self,
        _grant: &'a ConnectorGrant,
        _request: ListDocumentsRequest,
    ) -> BoxFuture<'a, Result<DocumentListPage, ConnectorError>> {
        Box::pin(async {
            Err(ConnectorError::InvalidConfiguration {
                reason: "unimplemented".to_owned(),
            })
        })
    }

    fn get_metadata<'a>(
        &'a self,
        _grant: &'a ConnectorGrant,
        _request: DocumentTargetRequest,
    ) -> BoxFuture<'a, Result<DocumentMetadata, ConnectorError>> {
        Box::pin(async {
            Err(ConnectorError::InvalidConfiguration {
                reason: "unimplemented".to_owned(),
            })
        })
    }

    fn read_document<'a>(
        &'a self,
        _grant: &'a ConnectorGrant,
        _request: ReadDocumentRequest,
    ) -> BoxFuture<'a, Result<DocumentPayload, ConnectorError>> {
        Box::pin(async {
            Err(ConnectorError::InvalidConfiguration {
                reason: "unimplemented".to_owned(),
            })
        })
    }

    fn write_document<'a>(
        &'a self,
        _grant: &'a ConnectorGrant,
        _request: WriteDocumentRequest,
    ) -> BoxFuture<'a, Result<WriteDocumentResult, ConnectorError>> {
        Box::pin(async {
            Err(ConnectorError::InvalidConfiguration {
                reason: "unimplemented".to_owned(),
            })
        })
    }
}
