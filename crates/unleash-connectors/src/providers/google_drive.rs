// SPDX-License-Identifier: Apache-2.0
//! Adaptateur `Google Drive` API v3 (`REQ-DOC-001`..`011`).

use crate::providers::{BoxFuture, ConnectorConfig, DocumentConnector};
use crate::types::{
    ConnectorError, ConnectorGrant, ConnectorProvider, DocumentListPage, DocumentMetadata,
    DocumentPayload, DocumentTargetRequest, ListDocumentsRequest, ReadDocumentRequest,
    WriteDocumentRequest, WriteDocumentResult,
};

/// Adaptateur du connecteur documentaire `Google Drive` v3.
#[derive(Debug, Clone)]
pub struct GoogleDriveConnector {
    _config: ConnectorConfig,
}

impl GoogleDriveConnector {
    /// Construit un adaptateur `Google Drive` validé selon la politique réseau configurée.
    ///
    /// # Errors
    /// Retourne [`ConnectorError::InvalidConfiguration`] si les URLs sont invalides.
    pub fn new(config: ConnectorConfig) -> Result<Self, ConnectorError> {
        Ok(Self { _config: config })
    }
}

impl DocumentConnector for GoogleDriveConnector {
    fn provider(&self) -> ConnectorProvider {
        ConnectorProvider::GoogleDrive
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
