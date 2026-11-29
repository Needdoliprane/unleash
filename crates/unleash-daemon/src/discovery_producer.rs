// SPDX-License-Identifier: Apache-2.0
//! Producteur de découverte sur le socket (F009) : `DeclareWorkIntent`, `DiscoverResources`,
//! `RecordDiscoveryDecision`, la page de recherche relue par `GetCommandReceipt` et la lecture
//! `GetDiscoveryReceipt` (`REQ-KNOW-005`, `REQ-KNOW-008`).
//!
//! Le daemon ne décide rien à la place du métier : il valide les charges utiles fermées,
//! résout l'acteur depuis la session et confie au store l'engagement et ses gardes de portée.
//! Une cible absente, masquée ou hors de la portée de la commande ne révèle rien.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::Value;
use unleash_domain::{CommandId, ProjectId, RequestId};
use unleash_protocol::{
    CommandEnvelope, DeclareWorkIntentPayload, DiscoverResourcesPayload, ErrorCode,
    GetDiscoveryReceiptPayload, IpcError, QueryEnvelope, QueryResponse, ReasonCode,
    ReceiptState, RecordDiscoveryDecisionPayload, RetryClass, from_json_str_strict,
};
use unleash_store::{
    AggregateKind, CallerAuthority, CallerRole, CommandMutation, CommitCommandRequest,
    DiscoveryMutation, QUERY_RESULT_PREFIX, StoreError, UnleashStore,
};

use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use crate::ipc::DaemonRuntimeState;

fn invalid_command(command: CommandId) -> IpcError {
    IpcError::new(
        ErrorCode::InvalidArgument,
        None,
        "Commande de découverte invalide : projet, agrégat ou charge utile fermée",
        RetryClass::Never,
    )
    .with_command_id(command)
}

fn invalid_query() -> IpcError {
    IpcError::new(
        ErrorCode::InvalidArgument,
        None,
        "GetDiscoveryReceipt exige son projet et une charge utile fermée",
        RetryClass::Never,
    )
}

fn with_command(message: &str, code: ErrorCode, command: Option<CommandId>) -> IpcError {
    let mut error = IpcError::new(code, None, message, RetryClass::Never);
    if let Some(command) = command {
        error = error.with_command_id(command);
    }
    error
}

fn hidden(command: Option<CommandId>) -> IpcError {
    with_command(
        "Ressource de découverte introuvable ou masquée",
        ErrorCode::NotFoundOrHidden,
        command,
    )
}

fn interrupted(command: Option<CommandId>) -> IpcError {
    with_command(
        "Lecture de découverte interrompue",
        ErrorCode::InternalFailure,
        command,
    )
}

fn decode<T: DeserializeOwned>(payload: Value, command: CommandId) -> Result<T, IpcError> {
    from_json_str_strict(&payload.to_string()).map_err(|_| invalid_command(command))
}

/// Décision du daemon pour une commande de découverte : mutation, agrégat et référence de
/// résultat du reçu.
struct Prepared {
    mutation: DiscoveryMutation,
    aggregate: AggregateKind,
    result_ref: Option<String>,
}

fn declare(payload: Value, command: &CommandEnvelope) -> Result<Prepared, IpcError> {
    let project = project_of(command)?;
    let payload: DeclareWorkIntentPayload = decode(payload, command.command_id)?;
    payload
        .validate()
        .map_err(|_| invalid_command(command.command_id))?;
    Ok(Prepared {
        mutation: DiscoveryMutation::DeclareIntent {
            intent_id: command.aggregate_id,
            project_id: project,
            payload,
        },
        aggregate: AggregateKind::DiscoveryIntent,
        result_ref: None,
    })
}

fn discover(payload: Value, command: &CommandEnvelope) -> Result<Prepared, IpcError> {
    let project = project_of(command)?;
    let payload: DiscoverResourcesPayload = decode(payload, command.command_id)?;
    payload
        .validate(project)
        .map_err(|_| invalid_command(command.command_id))?;
    // Plus petite étape honnête : aucune collecte n'est conservée pour servir une page suivante ;
    // le contrat la déclare périmée avant engagement.
    if payload.opaque_cursor.is_some() {
        return Err(IpcError::from_reason(
            ReasonCode::DiscoveryCursorExpired,
            "Collecte de découverte indisponible ; recommencer par une nouvelle première page",
        )
        .with_command_id(command.command_id));
    }
    Ok(Prepared {
        mutation: DiscoveryMutation::Discover {
            query_id: command.aggregate_id,
            project_id: project,
            payload,
        },
        aggregate: AggregateKind::DiscoveryQuery,
        result_ref: Some(format!(
            "{QUERY_RESULT_PREFIX}{}",
            command.aggregate_id
        )),
    })
}

fn decide(
    store: &UnleashStore,
    payload: Value,
    command: &CommandEnvelope,
) -> Result<Prepared, IpcError> {
    let project = project_of(command)?;
    let payload: RecordDiscoveryDecisionPayload = decode(payload, command.command_id)?;
    payload
        .validate()
        .map_err(|_| invalid_command(command.command_id))?;
    // L'identité n'est engagée qu'avec la commande qui l'emporte ; un essai refusé laisse un
    // identifiant simplement inutilisé.
    let receipt_id = store.config().id_generator.new_uuid();
    Ok(Prepared {
        mutation: DiscoveryMutation::Decide {
            receipt_id,
            project_id: project,
            payload,
        },
        aggregate: AggregateKind::DiscoveryReceipt,
        result_ref: Some(receipt_id.to_string()),
    })
}

fn project_of(command: &CommandEnvelope) -> Result<ProjectId, IpcError> {
    match (command.project_id, command.aggregate_id.is_nil()) {
        (Some(project), false) => Ok(project),
        _ => Err(invalid_command(command.command_id)),
    }
}

/// Prépare une commande de découverte : charge utile fermée validée, projet obligatoire,
/// agrégat non nul, reçu de découverte attribué à la décision.
///
/// # Errors
/// Retourne [`IpcError`] pour une commande inconnue ou invalide, et
/// `ContractViolation/DISCOVERY_CURSOR_EXPIRED` pour un curseur dont aucune collecte n'est
/// conservée.
pub(crate) fn prepare(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<CommitCommandRequest, IpcError> {
    let payload = Value::Object(cmd.payload.clone());
    let prepared = match cmd.command_type.as_str() {
        "DeclareWorkIntent" => declare(payload, &cmd)?,
        "DiscoverResources" => discover(payload, &cmd)?,
        "RecordDiscoveryDecision" => decide(store, payload, &cmd)?,
        _ => return Err(invalid_command(cmd.command_id)),
    };
    Ok(CommitCommandRequest {
        actor_id: session.actor_id.clone(),
        envelope: cmd,
        target_aggregate: prepared.aggregate,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: prepared.result_ref,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::Discovery(Box::new(prepared.mutation)),
        events: Vec::new(),
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    })
}

/// Relit la page de recherche engagée par une commande, pour l'acteur, le projet et la référence
/// de résultat exacts.
///
/// # Errors
/// Retourne `NotFoundOrHidden` si la commande, sa page ou la référence ne concordent pas.
pub(crate) async fn query_page(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    request_id: RequestId,
    command: CommandId,
    query_id: &str,
    project: ProjectId,
) -> Result<QueryResponse, IpcError> {
    let caller = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::PolicyAdmin,
    };
    let store = Arc::clone(&state.store);
    let owned_query = query_id.to_owned();
    let outcome = tokio::task::spawn_blocking(move || {
        store.inspect_discovery_query_page(&caller, command, &owned_query, project)
    })
    .await;
    match outcome {
        Ok(Ok(snapshot)) => Ok(QueryResponse {
            request_id,
            watermark: Some(snapshot.cursor),
            result: snapshot.value,
        }),
        Ok(Err(StoreError::NotFound(_))) => Err(hidden(Some(command))),
        Ok(Err(error)) => Err(store_error_to_ipc_error(&error, Some(command))),
        Err(_) => Err(interrupted(Some(command))),
    }
}

/// Sert `GetDiscoveryReceipt` : le reçu immuable engagé, sa fraîcheur courante et une page de
/// son historique visible, sous watermark.
///
/// # Errors
/// Retourne `InvalidArgument` pour une requête mal formée, `ResyncRequired/CURSOR_EXPIRED` pour
/// un curseur dont aucune collecte n'est conservée, `NotFoundOrHidden` pour un reçu absent du
/// projet et `ResourceBusy/LOCAL_RESOURCE_EXHAUSTED` pour un historique trop volumineux.
pub(crate) async fn query_receipt(
    state: &Arc<DaemonRuntimeState>,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let project = query.project_id.ok_or_else(invalid_query)?;
    let payload: GetDiscoveryReceiptPayload =
        from_json_str_strict(&Value::Object(query.payload).to_string())
            .map_err(|_| invalid_query())?;
    payload.validate().map_err(|_| invalid_query())?;
    // Aucune collecte d'historique n'est conservée pour servir une page suivante.
    if payload.opaque_cursor.is_some() {
        return Err(IpcError::from_reason(
            ReasonCode::CursorExpired,
            "Collecte de l'historique indisponible ; recommencer par une nouvelle première page",
        ));
    }
    let store = Arc::clone(&state.store);
    let owned_receipt = payload.receipt_id;
    let page_size = payload.effective_page_size();
    let outcome = tokio::task::spawn_blocking(move || {
        store.inspect_discovery_receipt(project, &owned_receipt, page_size)
    })
    .await;
    match outcome {
        Ok(Ok(snapshot)) if snapshot.value.history_truncated => Err(IpcError::from_reason(
            ReasonCode::LocalResourceExhausted,
            "Historique du reçu trop volumineux pour une page ; aucune suite de lecture n'est servie",
        )),
        Ok(Ok(snapshot)) => Ok(QueryResponse {
            request_id: query.request_id,
            watermark: Some(snapshot.cursor),
            result: snapshot.value.result,
        }),
        Ok(Err(StoreError::NotFound(_))) => Err(hidden(None)),
        Ok(Err(error)) => Err(store_error_to_ipc_error(&error, None)),
        Err(_) => Err(interrupted(None)),
    }
}
