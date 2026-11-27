// SPDX-License-Identifier: Apache-2.0
//! Lectures de runs et de leurs versions engagées (`REQ-WF-001`).

use serde::Serialize;
use serde_json::{Value, json};
use unleash_domain::{ProjectId, RequestId, RunId};
use unleash_protocol::{
    DEFAULT_RUN_PAGE_SIZE, EventCursor, GetRunPayload, ListRunsPayload, OperationName,
    ProtocolError, ProtocolVersion, QueryEnvelope, RunPage,
};

use crate::{ClientError, UnleashClient};

/// Coordonnées d'une page demandée par [`UnleashClient::list_runs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunPageRequest {
    page_size: u16,
    opaque_cursor: Option<String>,
}

impl RunPageRequest {
    /// Première page, avec la taille par défaut du protocole.
    #[must_use]
    pub const fn first() -> Self {
        Self {
            page_size: DEFAULT_RUN_PAGE_SIZE,
            opaque_cursor: None,
        }
    }

    /// Page qui reprend au curseur opaque renvoyé par le daemon.
    #[must_use]
    pub fn after(opaque_cursor: &str) -> Self {
        Self {
            opaque_cursor: Some(opaque_cursor.to_owned()),
            ..Self::first()
        }
    }

    /// Demande une taille que [`UnleashClient::list_runs`] valide avant l'envoi.
    #[must_use]
    pub const fn with_page_size(mut self, page_size: u16) -> Self {
        self.page_size = page_size;
        self
    }
}

/// Détail d'un run et watermark de sa lecture transactionnelle.
#[derive(Debug)]
pub struct RunDetail {
    /// Projection complète `GetRun` transmise par le daemon.
    pub result: Value,
    /// Curseur d'événement associé à la lecture.
    pub watermark: EventCursor,
}

impl RunDetail {
    /// Identité du run projeté.
    #[must_use]
    pub fn run_id(&self) -> Option<RunId> {
        self.result.get("run_id")?.as_str()?.parse().ok()
    }

    /// Clé de la version engagée par le run.
    #[must_use]
    pub fn workflow_version_id(&self) -> Option<&str> {
        self.result.get("workflow_version_id")?.as_str()
    }

    /// Digest de la définition engagée par le run.
    #[must_use]
    pub fn definition_hash(&self) -> Option<&str> {
        self.result.get("definition_hash")?.as_str()
    }

    /// État durable projeté par le daemon.
    #[must_use]
    pub fn state(&self) -> Option<&str> {
        self.result.get("state")?.as_str()
    }

    /// Révision durable projetée par le daemon.
    #[must_use]
    pub fn revision(&self) -> Option<u64> {
        self.result.get("revision")?.as_u64()
    }
}

impl UnleashClient {
    /// Lit une page de runs pour le projet donné, avec le watermark de cette lecture.
    ///
    /// # Sûreté à l'annulation
    /// Voir [`Self::query`].
    ///
    /// # Errors
    /// Propage les erreurs de validation du payload, de transport et de réponse IPC.
    pub async fn list_runs(
        &mut self,
        request_id: RequestId,
        project_id: ProjectId,
        request: &RunPageRequest,
    ) -> Result<(RunPage, EventCursor), ClientError> {
        let payload: ListRunsPayload = serde_json::from_value(json!({
            "page_size": request.page_size,
            "opaque_cursor": request.opaque_cursor.as_deref(),
        }))
        .map_err(ProtocolError::Json)?;
        let (result, watermark) = self
            .read_run_projection(OperationName::ListRuns, request_id, project_id, payload)
            .await?;
        let page: RunPage = serde_json::from_value(result).map_err(ProtocolError::Json)?;
        if page.project_id != project_id {
            return Err(ClientError::UnexpectedResponse {
                expected: OperationName::ListRuns.as_str(),
                detail: String::from("projet de la page différent du projet demandé"),
            });
        }
        Ok((page, watermark))
    }

    /// Lit le détail d'un run du projet donné, avec les coordonnées de sa version engagée.
    ///
    /// # Sûreté à l'annulation
    /// Voir [`Self::query`].
    ///
    /// # Errors
    /// Propage les erreurs de transport et de réponse IPC, y compris un refus du daemon.
    pub async fn get_run(
        &mut self,
        request_id: RequestId,
        project_id: ProjectId,
        run_id: RunId,
    ) -> Result<RunDetail, ClientError> {
        let (result, watermark) = self
            .read_run_projection(
                OperationName::GetRun,
                request_id,
                project_id,
                GetRunPayload { run_id },
            )
            .await?;
        let returned_project = result
            .get("project_id")
            .and_then(Value::as_str)
            .and_then(|id| id.parse::<ProjectId>().ok());
        let detail = RunDetail { result, watermark };
        if returned_project != Some(project_id) || detail.run_id() != Some(run_id) {
            return Err(ClientError::UnexpectedResponse {
                expected: OperationName::GetRun.as_str(),
                detail: String::from("projet ou run différent de la requête"),
            });
        }
        Ok(detail)
    }

    async fn read_run_projection(
        &mut self,
        operation: OperationName,
        request_id: RequestId,
        project_id: ProjectId,
        payload: impl Serialize,
    ) -> Result<(Value, EventCursor), ClientError> {
        let payload = serde_json::to_value(payload)
            .and_then(serde_json::from_value)
            .map_err(ProtocolError::Json)?;
        let query_type = operation.as_str();
        let response = self
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id,
                query_type: query_type.to_owned(),
                project_id: Some(project_id),
                payload,
            })
            .await?;
        let watermark = response
            .watermark
            .ok_or_else(|| ClientError::UnexpectedResponse {
                expected: query_type,
                detail: String::from("watermark transactionnel absent"),
            })?;
        Ok((response.result, watermark))
    }
}
