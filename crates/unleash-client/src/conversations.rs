// SPDX-License-Identifier: Apache-2.0
//! Lectures conversationnelles communes aux clients GUI, TUI et CLI (REQ-CLI-003).

use serde_json::{Map, json};
use unleash_domain::{ProjectId, RequestId};
use unleash_protocol::dto::{ConversationDetailResponse, GetConversationQuery};
use unleash_protocol::{EventCursor, ProtocolError, ProtocolVersion, QueryEnvelope};

use crate::{ClientError, UnleashClient};

impl UnleashClient {
    /// Lit les messages et tours IA durables d'une conversation avec leur watermark.
    ///
    /// # Errors
    /// Propage un refus du daemon ou une erreur de protocole et de transport.
    ///
    /// # Sûreté à l'annulation
    /// Voir [`Self::query`].
    pub async fn get_conversation(
        &mut self,
        request_id: RequestId,
        project_id: Option<ProjectId>,
        conversation_id: &str,
    ) -> Result<(ConversationDetailResponse, EventCursor), ClientError> {
        let payload = GetConversationQuery {
            conversation_id: conversation_id.to_owned(),
            page_size: None,
            opaque_cursor: None,
        };
        self.get_conversation_page(request_id, project_id, &payload)
            .await
    }

    /// Lit une page de messages, de tours IA et son watermark transactionnel.
    /// Transmet le curseur opaque de la page précédente sans l'interpréter.
    ///
    /// # Errors
    /// Propage un refus du daemon ou une erreur de protocole et de transport.
    ///
    /// # Sûreté à l'annulation
    /// Voir [`Self::query`].
    pub async fn get_conversation_page(
        &mut self,
        request_id: RequestId,
        project_id: Option<ProjectId>,
        payload: &GetConversationQuery,
    ) -> Result<(ConversationDetailResponse, EventCursor), ClientError> {
        let response = self
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id,
                query_type: "GetConversation".into(),
                project_id,
                payload: serde_json::from_value::<Map<String, serde_json::Value>>(json!(payload))
                    .map_err(ProtocolError::Json)?,
            })
            .await?;
        let projection: ConversationDetailResponse =
            serde_json::from_value(response.result).map_err(ProtocolError::Json)?;
        if projection.conversation.conversation_id != payload.conversation_id
            || projection.conversation.project_id != project_id
        {
            return Err(ClientError::UnexpectedResponse {
                expected: "GetConversation",
                detail: "conversation ou projet différent de la requête".into(),
            });
        }
        let watermark = response
            .watermark
            .ok_or_else(|| ClientError::UnexpectedResponse {
                expected: "GetConversation",
                detail: "watermark transactionnel absent".into(),
            })?;
        Ok((projection, watermark))
    }
}
