// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour les rôles, skills, contrats, claims/observations/judgments,
//! découverte/connaissances, rapports/bundles et intégration/publication.

use std::sync::Arc;

use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, IpcError, QueryEnvelope, QueryResponse, ReasonCode,
    ReceiptState, RetryClass,
};
use unleash_store::{AggregateKind, CommandMutation, CommitOutcome, UnleashStore};

use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;

use super::{
    DaemonRuntimeState, DispatchRequest, DispatchResponse, PreparedCommand, decode_command_payload,
    finish_direct_command, run_prepared_command, simple_prepared_command,
};

pub(super) async fn try_dispatch(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    req: DispatchRequest<'_>,
) -> Option<Result<DispatchResponse, IpcError>> {
    match req {
        DispatchRequest::Query(query) => try_dispatch_query(state, session, query)
            .await
            .map(|res| res.map(DispatchResponse::Query)),
        DispatchRequest::Command { cmd, .. } => try_dispatch_command(state, session, cmd)
            .await
            .map(|res| res.map(DispatchResponse::Command)),
    }
}

async fn try_dispatch_query(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Option<Result<QueryResponse, IpcError>> {
    match query.query_type.as_str() {
        "GetDiscoveryReceipt" => Some(
            crate::discovery_receipt_service::get(Arc::clone(&state.store), session, query.clone())
                .await,
        ),
        "ReadArtifact" => Some(
            crate::discovery_receipt_service::read(
                Arc::clone(&state.store),
                session,
                query.clone(),
            )
            .await,
        ),
        _ => None,
    }
}

async fn try_dispatch_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Option<Result<CommandReceipt, IpcError>> {
    match cmd.command_type.as_str() {
        "RecordDiscoveryDecision" => Some(
            match commit_discovery_decision(Arc::clone(&state.store), session, cmd.clone()).await {
                Ok(outcome) => Ok(finish_direct_command(state, outcome, 1, false).await),
                Err(err) => Err(err),
            },
        ),
        "PrepareIntegration" => Some(
            match crate::prepare_integration_service::commit(state, session, cmd.clone()).await {
                Ok(outcome) => Ok(finish_direct_command(state, outcome, 1, false).await),
                Err(err) => Err(err),
            },
        ),
        "DeclareWorkIntent" => Some(match prepare_declare_work_intent(session, cmd.clone()) {
            Ok(prepared) => run_prepared_command(state, session, prepared).await,
            Err(err) => Err(err),
        }),
        "DiscoverResources" => Some(match prepare_discover_resources(session, cmd.clone()) {
            Ok(prepared) => run_prepared_command(state, session, prepared).await,
            Err(err) => Err(err),
        }),
        _ => None,
    }
}

fn prepare_declare_work_intent(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let command_id = cmd.command_id;
    let invalid = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "DeclareWorkIntent requiert un projet, un agrégat et une proposition valides",
            RetryClass::Never,
        )
        .with_command_id(command_id)
    };
    if cmd
        .project_id
        .is_none_or(|project| project.as_uuid().is_nil())
        || cmd.aggregate_id.is_nil()
    {
        return Err(invalid());
    }
    let payload: unleash_protocol::DeclareWorkIntentPayload = decode_command_payload(
        &cmd,
        "DeclareWorkIntent requiert un projet, un agrégat et une proposition valides",
    )?;
    Ok(simple_prepared_command(
        session,
        cmd,
        AggregateKind::DiscoveryIntent,
        ReceiptState::Completed,
        None,
        CommandMutation::DeclareWorkIntent(Box::new(payload)),
        Vec::new(),
    ))
}

async fn commit_discovery_decision(
    store: Arc<UnleashStore>,
    session: &AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<CommitOutcome, IpcError> {
    let command_id = command.command_id;
    let actor = session.actor_id.clone();
    tokio::task::spawn_blocking(move || store.record_discovery_decision(command, actor))
        .await
        .map_err(|_| {
            IpcError::new(
                ErrorCode::InternalFailure,
                None,
                "Engagement interrompu, inspecter le reçu de décision de découverte",
                RetryClass::AfterReconciliation,
            )
            .with_command_id(command_id)
        })?
        .map_err(|error| store_error_to_ipc_error(&error, Some(command_id)))
}

fn prepare_discover_resources(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let command_id = cmd.command_id;
    let invalid = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "DiscoverResources requiert un agrégat distinct et la portée du projet de la commande",
            RetryClass::Never,
        )
        .with_command_id(command_id)
    };
    let payload: unleash_protocol::DiscoverResourcesPayload = decode_command_payload(
        &cmd,
        "DiscoverResources requiert un agrégat distinct et la portée du projet de la commande",
    )?;
    if cmd.project_id != Some(payload.scope.project_id)
        || cmd.aggregate_id.is_nil()
        || cmd.aggregate_id == payload.intent_id
    {
        return Err(invalid());
    }
    // Aucune collecte n'est conservée pour servir une page suivante : un curseur bien formé, dont
    // la forme est garantie par la charge utile fermée, désigne une collecte qui n'est plus
    // servie (REQ-KNOW-005, interfaces.md « DiscoverResources »). Le refus précède tout
    // engagement et la reprise passe par une nouvelle première page.
    if payload.opaque_cursor.is_some() {
        return Err(IpcError::from_reason(
            ReasonCode::DiscoveryCursorExpired,
            "La collecte du curseur de découverte n'est plus servie",
        )
        .with_command_id(command_id));
    }
    let result_ref = unleash_protocol::discovery_query_result_ref(cmd.aggregate_id);
    Ok(simple_prepared_command(
        session,
        cmd,
        AggregateKind::DiscoveryQuery,
        ReceiptState::Completed,
        Some(result_ref),
        CommandMutation::DiscoverResources(Box::new(payload)),
        Vec::new(),
    ))
}
