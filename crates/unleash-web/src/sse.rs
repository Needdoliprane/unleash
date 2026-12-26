// SPDX-License-Identifier: Apache-2.0
//! Flux temps réel Server-Sent Events (`GET /api/v1/events`, `ADR-27`, `INV-032`).
//!
//! - Parse `project_id`, `aggregate_id`, `batch_limit`, `stream_id`, `after_sequence` ainsi que
//!   l'en-tête standard `Last-Event-ID: <stream_id>:<sequence>`.
//! - Émet des trames `id: <stream_id>:<sequence>\ndata: <GuiStreamNotification JSON>\n\n` et un
//!   heartbeat `: keepalive\n\n` toutes les 15 s par défaut (configurable pour les tests).
//! - Détient le [`StreamLease`] de `unleash-gui-core` pendant la durée de la réponse HTTP :
//!   toute déconnexion client ou révocation de session libère immédiatement le quota sans jamais
//!   arrêter `unleashd`.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::HeaderMap;
use http_body_util::BodyExt as _;
use http_body_util::combinators::BoxBody;
use hyper::body::{Body, Frame};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, Sleep};
use unleash_domain::{ProjectId, Sequence, StreamId};
use unleash_gui_core::{EventStreamSink, GuiStreamNotification, GuiSubscribeInput, StreamLease};
use unleash_protocol::EventCursor;
use uuid::Uuid;

use crate::error::HttpApiError;

/// Intervalle par défaut du heartbeat SSE `: keepalive\n\n` (15 secondes).
pub const DEFAULT_SSE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

/// Capacité bornée du tampon de notifications SSE par client connecté.
const SSE_CHANNEL_CAPACITY: usize = 256;

/// Paramètres d'abonnement SSE validés depuis la query string et `Last-Event-ID`.
#[derive(Debug, Clone)]
pub(crate) struct ParsedSseRequest {
    pub(crate) subscribe_input: GuiSubscribeInput,
    pub(crate) resume_cursor: Option<EventCursor>,
}

/// Parse et valide les paramètres query et l'en-tête `Last-Event-ID` de `GET /api/v1/events`.
///
/// # Errors
/// Retourne [`HttpApiError`] (`400 Bad Request`) si un identifiant UUID, `batch_limit` ou un
/// curseur partiel est invalide.
pub(crate) fn parse_sse_request(
    query: Option<&str>,
    headers: &HeaderMap,
) -> Result<ParsedSseRequest, HttpApiError> {
    let mut project_id: Option<ProjectId> = None;
    let mut aggregate_id: Option<Uuid> = None;
    let mut batch_limit: Option<u32> = None;
    let mut query_stream_id: Option<StreamId> = None;
    let mut query_after_seq: Option<Sequence> = None;

    if let Some(q) = query {
        for (key, value) in url::form_urlencoded::parse(q.as_bytes()) {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                continue;
            }
            match key.as_ref() {
                "project_id" => {
                    let parsed = Uuid::parse_str(trimmed).map_err(|_| {
                        HttpApiError::bad_request("Paramètre project_id UUID invalide.")
                    })?;
                    project_id = Some(ProjectId::from_uuid(parsed));
                }
                "aggregate_id" => {
                    let parsed = Uuid::parse_str(trimmed).map_err(|_| {
                        HttpApiError::bad_request("Paramètre aggregate_id UUID invalide.")
                    })?;
                    aggregate_id = Some(parsed);
                }
                "batch_limit" => {
                    let parsed = trimmed.parse::<u32>().map_err(|_| {
                        HttpApiError::bad_request("Paramètre batch_limit entier invalide.")
                    })?;
                    if parsed == 0 || parsed > 200 {
                        return Err(HttpApiError::bad_request(
                            "Paramètre batch_limit hors bornes (1..=200).",
                        ));
                    }
                    batch_limit = Some(parsed);
                }
                "stream_id" => {
                    let parsed = Uuid::parse_str(trimmed).map_err(|_| {
                        HttpApiError::bad_request("Paramètre stream_id UUID invalide.")
                    })?;
                    query_stream_id = Some(StreamId::from_uuid(parsed));
                }
                "after_sequence" => {
                    let parsed = trimmed.parse::<u64>().map_err(|_| {
                        HttpApiError::bad_request("Paramètre after_sequence entier invalide.")
                    })?;
                    query_after_seq = Some(Sequence::new(parsed));
                }
                _ => {}
            }
        }
    }

    let resume_cursor = match (query_stream_id, query_after_seq) {
        (Some(sid), Some(seq)) => Some(EventCursor::new(sid, seq)),
        (Some(_), None) | (None, Some(_)) => {
            return Err(HttpApiError::bad_request(
                "Les paramètres stream_id et after_sequence doivent être fournis ensemble.",
            ));
        }
        (None, None) => parse_last_event_id_header(headers),
    };

    Ok(ParsedSseRequest {
        subscribe_input: GuiSubscribeInput {
            project_id,
            aggregate_id,
            batch_limit,
        },
        resume_cursor,
    })
}

fn parse_last_event_id_header(headers: &HeaderMap) -> Option<EventCursor> {
    let raw = headers.get("last-event-id")?.to_str().ok()?.trim();
    let (stream_part, seq_part) = raw.rsplit_once(':')?;
    let stream_uuid = Uuid::parse_str(stream_part.trim()).ok()?;
    let sequence = seq_part.trim().parse::<u64>().ok()?;
    Some(EventCursor::new(
        StreamId::from_uuid(stream_uuid),
        Sequence::new(sequence),
    ))
}

/// Clés de tableaux JSON portant des agrégats ou événements scopés par projet/workspace.
const TENANT_SCOPED_ARRAY_KEYS: &[&str] = &[
    "projects",
    "items",
    "missions",
    "runs",
    "agents",
    "reports",
    "events",
    "goals",
    "decisions",
    "dependencies",
    "alerts",
    "assignments",
    "conversations",
    "invocations",
    "processes",
    "workflows",
    "workflow_drafts",
    "workflow_versions",
    "workspaces",
    "worktrees",
    "results",
    "entries",
    "approvals",
    "actions",
    "automations",
    "drafts",
    "versions",
    "tasks",
    "sessions",
    "artifacts",
    "knowledge",
    "recent_events",
    "guided_setup_drafts",
];

/// Seuls les événements système globaux strictement non-tenant peuvent traverser SSE
/// avec `project_id == None` lorsqu'un périmètre workspace est actif (`RBH-002`).
#[must_use]
pub(crate) fn is_workspace_global_sse_event(event_type: &str) -> bool {
    matches!(
        event_type,
        "DaemonReady"
            | "DaemonStarted"
            | "DaemonRecoveryStarted"
            | "DaemonStopping"
            | "DaemonStopped"
            | "AdmissionStateChanged"
            | "Heartbeat"
    )
}

fn extract_uuid_project_id(value: Option<&serde_json::Value>) -> Option<ProjectId> {
    value
        .and_then(serde_json::Value::as_str)
        .and_then(|raw| Uuid::parse_str(raw.trim()).ok())
        .map(ProjectId::from_uuid)
}

pub(crate) fn extract_value_project_id(value: &serde_json::Value) -> Option<ProjectId> {
    let obj = value.as_object()?;
    extract_uuid_project_id(obj.get("project_id"))
        .or_else(|| extract_uuid_project_id(obj.get("publication_project_id")))
        .or_else(|| {
            obj.get("envelope")
                .and_then(serde_json::Value::as_object)
                .and_then(|env| extract_uuid_project_id(env.get("project_id")))
        })
        .or_else(|| {
            obj.get("project")
                .and_then(serde_json::Value::as_object)
                .and_then(|proj| extract_uuid_project_id(proj.get("project_id")))
        })
        .or_else(|| {
            obj.get("conversation")
                .and_then(serde_json::Value::as_object)
                .and_then(|conv| extract_uuid_project_id(conv.get("project_id")))
        })
}

fn extract_value_event_type(value: &serde_json::Value) -> Option<&str> {
    let obj = value.as_object()?;
    obj.get("event_type")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            obj.get("envelope")
                .and_then(serde_json::Value::as_object)
                .and_then(|env| env.get("event_type"))
                .and_then(serde_json::Value::as_str)
        })
}

/// Périmètre d'isolation serveur par workspace appliqué aux projections et au flux SSE
/// (`AUD-P5-UNLEASH-002`, `RBH-002`, `ovpt.workspaces.v1`).
#[derive(Clone)]
pub(crate) struct WorkspaceSseScope {
    pub(crate) active_workspace: String,
    pub(crate) project_workspaces: Arc<RwLock<HashMap<ProjectId, String>>>,
}

impl WorkspaceSseScope {
    /// Retourne `true` uniquement si `project_id` est rattaché au workspace actif de la session.
    #[must_use]
    pub(crate) fn allows_project(&self, project_id: ProjectId) -> bool {
        let guard = self
            .project_workspaces
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&project_id)
            .is_some_and(|owner| owner == &self.active_workspace)
    }

    /// Retourne `true` si un objet racine de résultat désigne explicitement un `project_id`
    /// étranger au workspace actif (`RBH-002` : rejet fail-closed 403 sur `GetRun`/`GetMission`...).
    #[must_use]
    pub(crate) fn is_foreign_project_object(&self, value: &serde_json::Value) -> bool {
        extract_value_project_id(value).is_some_and(|pid| !self.allows_project(pid))
    }

    /// Compte le nombre de projets appartenant au workspace actif (`RBH-002`).
    #[must_use]
    pub(crate) fn count_owned_projects(&self) -> u64 {
        let guard = self
            .project_workspaces
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        u64::try_from(
            guard
                .values()
                .filter(|owner| *owner == &self.active_workspace)
                .count(),
        )
        .unwrap_or(u64::MAX)
    }

    /// Indique s'il existe au moins un projet rattaché à un autre workspace (`RBH-002`).
    #[must_use]
    pub(crate) fn has_foreign_projects(&self) -> bool {
        let guard = self
            .project_workspaces
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.values().any(|owner| owner != &self.active_workspace)
    }

    /// Défense en profondeur pour les réponses déjà scopées sur un `project_id` autorisé :
    /// retire uniquement les éléments portant explicitement un `project_id` étranger, sans
    /// écraser les projections projet qui ne répètent pas `project_id` sur chaque ligne
    /// (`ListWorkflows`, `ListRuns`, `ListReports`, `GetOverview.tasks/alerts`, etc. — `RBH-002`).
    pub(crate) fn strip_foreign_project_items(&self, value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Array(items) => {
                items.retain_mut(|item| {
                    if self.is_foreign_project_object(item) {
                        return false;
                    }
                    self.strip_foreign_project_items(item);
                    true
                });
            }
            serde_json::Value::Object(map) => {
                for child in map.values_mut() {
                    self.strip_foreign_project_items(child);
                }
            }
            _ => {}
        }
    }

    /// Indique si un objet mixte (rôle, skill, référence secrète) est scopé projet/dépôt
    /// pour un projet n'appartenant pas au workspace actif (`RBH-002` BLOCKER-1).
    #[must_use]
    pub(crate) fn is_foreign_mixed_scope_object(&self, value: &serde_json::Value) -> bool {
        let Some(obj) = value.as_object() else {
            return false;
        };
        if self.is_foreign_project_object(value) {
            return true;
        }
        let scope_kind = obj
            .get("scope_kind")
            .and_then(serde_json::Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase());
        if let Some(ref sk) = scope_kind {
            if matches!(sk.as_str(), "project" | "repository") {
                let scoped_pid = extract_uuid_project_id(obj.get("project_id"))
                    .or_else(|| extract_uuid_project_id(obj.get("scope_id")))
                    .or_else(|| extract_uuid_project_id(obj.get("scope_owner_key")))
                    .or_else(|| extract_uuid_project_id(obj.get("namespace")));
                return !scoped_pid.is_some_and(|pid| self.allows_project(pid));
            }
            for key in ["scope_id", "scope_owner_key"] {
                if let Some(pid) = extract_uuid_project_id(obj.get(key))
                    && !self.allows_project(pid)
                {
                    return true;
                }
            }
            return false;
        }
        for key in ["scope_id", "scope_owner_key"] {
            if let Some(pid) = extract_uuid_project_id(obj.get(key))
                && !self.allows_project(pid)
            {
                return true;
            }
        }
        if let Some(ns) = obj
            .get("namespace")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if matches!(
                ns.to_ascii_lowercase().as_str(),
                "global" | "builtin" | "system" | "default" | "user"
            ) {
                return false;
            }
            if let Ok(uuid) = Uuid::parse_str(ns) {
                return !self.allows_project(ProjectId::from_uuid(uuid));
            }
            // Portée repository ou propriétaire non-global sans project_id explicite : fail-closed.
            return true;
        }
        false
    }

    /// Filtre une réponse mixte (global/user + project/repository) en conservant les entrées
    /// globales/utilisateur/builtin tout en bloquant/retirant toute entrée scopée sur un
    /// projet étranger (`RBH-002` BLOCKER-1). Retourne `false` si la racine elle-même est
    /// étrangère (à rejeter en HTTP 403).
    pub(crate) fn filter_mixed_scope_value(&self, value: &mut serde_json::Value) -> bool {
        if self.is_foreign_mixed_scope_object(value) {
            return false;
        }
        match value {
            serde_json::Value::Array(items) => {
                items.retain_mut(|item| self.filter_mixed_scope_value(item));
            }
            serde_json::Value::Object(map) => {
                for child in map.values_mut() {
                    match child {
                        serde_json::Value::Array(items) => {
                            items.retain_mut(|item| self.filter_mixed_scope_value(item));
                        }
                        serde_json::Value::Object(_) => {
                            if !self.filter_mixed_scope_value(child) {
                                return false;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn filter_tenant_array(&self, items: &mut Vec<serde_json::Value>) {
        items.retain_mut(|item| {
            if !item.is_object() {
                return false;
            }
            if let Some(pid) = extract_value_project_id(item) {
                if !self.allows_project(pid) {
                    return false;
                }
                self.filter_nested_object(item);
                return true;
            }
            // Seuls les événements système globaux explicitement autorisés passent sans project_id.
            extract_value_event_type(item).is_some_and(is_workspace_global_sse_event)
        });
    }

    fn filter_nested_object(&self, value: &mut serde_json::Value) {
        if let serde_json::Value::Object(map) = value {
            for (key, child) in map.iter_mut() {
                if TENANT_SCOPED_ARRAY_KEYS.contains(&key.as_str()) {
                    if let serde_json::Value::Array(items) = child {
                        self.filter_tenant_array(items);
                    } else if child.is_object() {
                        self.filter_nested_object(child);
                    }
                } else if child.is_object() {
                    self.filter_nested_object(child);
                } else if let serde_json::Value::Array(items) = child {
                    // Tout sous-tableau d'objets portant un `project_id` est aussi filtré fail-closed.
                    let has_project_scoped_item = items
                        .iter()
                        .any(|el| extract_value_project_id(el).is_some());
                    if has_project_scoped_item {
                        self.filter_tenant_array(items);
                    }
                }
            }
        }
    }

    /// Filtre récursivement les tableaux et projections JSON en mode fail-closed pour ne
    /// conserver que les ressources appartenant au workspace actif (`RBH-002`).
    pub(crate) fn filter_projects_value(&self, value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Array(items) => self.filter_tenant_array(items),
            serde_json::Value::Object(_) => self.filter_nested_object(value),
            _ => {}
        }
    }
}

/// Puits [`EventStreamSink`] borné alimentant une réponse SSE HTTP.
pub(crate) struct SseEventSink {
    tx: mpsc::Sender<GuiStreamNotification>,
    workspace_scope: Option<WorkspaceSseScope>,
}

impl SseEventSink {
    pub(crate) fn pair_scoped(
        workspace_scope: Option<WorkspaceSseScope>,
    ) -> (Arc<Self>, mpsc::Receiver<GuiStreamNotification>) {
        let (tx, rx) = mpsc::channel(SSE_CHANNEL_CAPACITY);
        (
            Arc::new(Self {
                tx,
                workspace_scope,
            }),
            rx,
        )
    }
}

impl EventStreamSink for SseEventSink {
    fn send(&self, notification: GuiStreamNotification) -> Result<(), String> {
        let filtered = if let Some(ref scope) = self.workspace_scope {
            match notification {
                GuiStreamNotification::Events { mut events, cursor } => {
                    events.retain(|ev| match ev.project_id {
                        Some(pid) => scope.allows_project(pid),
                        None => is_workspace_global_sse_event(&ev.event_type),
                    });
                    if events.is_empty() {
                        return Ok(());
                    }
                    GuiStreamNotification::Events { events, cursor }
                }
                GuiStreamNotification::SnapshotLoaded {
                    watermark,
                    mut snapshot,
                    resync_reason,
                } => {
                    scope.filter_projects_value(&mut snapshot);
                    GuiStreamNotification::SnapshotLoaded {
                        watermark,
                        snapshot,
                        resync_reason,
                    }
                }
                other @ GuiStreamNotification::Disconnected { .. } => other,
            }
        } else {
            notification
        };
        self.tx
            .try_send(filtered)
            .map_err(|err| format!("canal SSE fermé ou saturé : {err}"))
    }

    fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

/// Formate une notification [`GuiStreamNotification`] en trame SSE conforme WHATWG.
#[must_use]
pub(crate) fn format_sse_frame(notification: &GuiStreamNotification) -> Bytes {
    let id_line = match notification {
        GuiStreamNotification::SnapshotLoaded { watermark, .. } => Some(format!(
            "id: {}:{}\n",
            watermark.stream_id,
            watermark.sequence.as_u64()
        )),
        GuiStreamNotification::Events { cursor, .. } => Some(format!(
            "id: {}:{}\n",
            cursor.stream_id,
            cursor.sequence.as_u64()
        )),
        GuiStreamNotification::Disconnected { .. } => None,
    };

    let json = serde_json::to_string(notification).unwrap_or_else(|_| {
        String::from("{\"kind\":\"disconnected\",\"reason\":\"Erreur sérialisation SSE\"}")
    });

    let mut out = String::with_capacity(json.len() + 64);
    if let Some(id) = id_line {
        out.push_str(&id);
    }
    out.push_str("data: ");
    out.push_str(&json);
    out.push_str("\n\n");
    Bytes::from(out)
}

/// Corps HTTP streaming SSE propriétaire du [`StreamLease`].
pub(crate) struct SseBody {
    rx: mpsc::Receiver<GuiStreamNotification>,
    heartbeat: Pin<Box<Sleep>>,
    heartbeat_interval: Duration,
    shutdown_rx: watch::Receiver<bool>,
    _lease: StreamLease,
    finished: bool,
}

impl SseBody {
    pub(crate) fn into_boxed(
        rx: mpsc::Receiver<GuiStreamNotification>,
        lease: StreamLease,
        heartbeat_interval: Duration,
        shutdown_rx: watch::Receiver<bool>,
    ) -> BoxBody<Bytes, std::io::Error> {
        let interval = heartbeat_interval.max(Duration::from_millis(10));
        let body = Self {
            rx,
            heartbeat: Box::pin(tokio::time::sleep(interval)),
            heartbeat_interval: interval,
            shutdown_rx,
            _lease: lease,
            finished: false,
        };
        body.boxed()
    }
}

impl Body for SseBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        if this.finished || *this.shutdown_rx.borrow() {
            this.finished = true;
            return Poll::Ready(None);
        }

        match this.rx.poll_recv(cx) {
            Poll::Ready(Some(notif)) => {
                let is_disconnect = matches!(notif, GuiStreamNotification::Disconnected { .. });
                let bytes = format_sse_frame(&notif);
                this.heartbeat
                    .as_mut()
                    .reset(Instant::now() + this.heartbeat_interval);
                if is_disconnect {
                    this.finished = true;
                }
                return Poll::Ready(Some(Ok(Frame::data(bytes))));
            }
            Poll::Ready(None) => {
                this.finished = true;
                return Poll::Ready(None);
            }
            Poll::Pending => {}
        }

        if this.heartbeat.as_mut().poll(cx).is_ready() {
            this.heartbeat
                .as_mut()
                .reset(Instant::now() + this.heartbeat_interval);
            return Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(
                b": keepalive\n\n",
            )))));
        }

        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, RwLock};

    use chrono::Utc;
    use serde_json::{Map, json};
    use unleash_domain::{ProjectId, ReceiptId, Revision, Sequence, Sha256Digest, StreamId};
    use unleash_gui_core::{EventStreamSink as _, GuiStreamNotification};
    use unleash_protocol::{EventCausation, EventCursor, EventEnvelope, Sensitivity};
    use uuid::Uuid;

    use super::{SseEventSink, WorkspaceSseScope};

    fn make_test_event(
        stream_id: StreamId,
        seq: u64,
        project_id: Option<ProjectId>,
    ) -> EventEnvelope {
        EventEnvelope {
            event_id: Uuid::new_v4(),
            stream_id,
            sequence: Sequence::new(seq),
            event_type: format!("TestEvent{seq}"),
            schema_version: 1,
            occurred_at: Utc::now(),
            recorded_at: Utc::now(),
            project_id,
            aggregate_id: Uuid::new_v4(),
            aggregate_revision: Revision::new(seq),
            actor_ref: String::from("oidc:test"),
            correlation_id: Uuid::new_v4(),
            causation: EventCausation::from_command_receipt(ReceiptId::from_u128(1)),
            command_id: None,
            payload_hash: Sha256Digest::from_bytes(b"sse-ws-test"),
            payload: Map::new(),
            sensitivity: Sensitivity::Public,
        }
    }

    #[test]
    fn aud_p5_unleash_002_sse_sink_filters_cross_workspace_events_and_snapshots() {
        let p_alpha = ProjectId::from_uuid(Uuid::new_v4());
        let p_beta = ProjectId::from_uuid(Uuid::new_v4());
        let mut owners = HashMap::new();
        owners.insert(p_alpha, String::from("ws-alpha"));
        owners.insert(p_beta, String::from("ws-beta"));

        let scope = WorkspaceSseScope {
            active_workspace: String::from("ws-alpha"),
            project_workspaces: Arc::new(RwLock::new(owners)),
        };
        let (sink, mut rx) = SseEventSink::pair_scoped(Some(scope));
        let stream_id = StreamId::from_uuid(Uuid::new_v4());

        // 1. Pure cross-workspace batch (ws-beta only) MUST be dropped completely (0 frame queued).
        let beta_only = GuiStreamNotification::Events {
            events: vec![make_test_event(stream_id, 1, Some(p_beta))],
            cursor: EventCursor::new(stream_id, Sequence::new(1)),
        };
        assert!(sink.send(beta_only).is_ok());
        assert!(
            rx.try_recv().is_err(),
            "cross-workspace SSE batch MUST NOT be delivered to ws-alpha"
        );

        // 2. Mixed batch MUST strip ws-beta events and keep ONLY ws-alpha events.
        let mixed = GuiStreamNotification::Events {
            events: vec![
                make_test_event(stream_id, 2, Some(p_beta)),
                make_test_event(stream_id, 3, Some(p_alpha)),
            ],
            cursor: EventCursor::new(stream_id, Sequence::new(3)),
        };
        assert!(sink.send(mixed).is_ok());
        let received = rx.try_recv().ok();
        match received {
            Some(GuiStreamNotification::Events { events, .. }) => {
                assert_eq!(events.len(), 1);
                assert_eq!(events.first().and_then(|ev| ev.project_id), Some(p_alpha));
            }
            other => panic!("expected Events notification, got {other:?}"),
        }

        // 3. SnapshotLoaded MUST strip ws-beta projects from snapshot.projects.
        let snap = GuiStreamNotification::SnapshotLoaded {
            watermark: EventCursor::new(stream_id, Sequence::new(4)),
            snapshot: json!({
                "projects": [
                    { "project_id": p_alpha.to_string(), "name": "Alpha" },
                    { "project_id": p_beta.to_string(), "name": "Beta" }
                ]
            }),
            resync_reason: None,
        };
        assert!(sink.send(snap).is_ok());
        let received_snap = rx.try_recv().ok();
        match received_snap {
            Some(GuiStreamNotification::SnapshotLoaded { snapshot, .. }) => {
                let projects = snapshot
                    .get("projects")
                    .and_then(serde_json::Value::as_array);
                assert_eq!(projects.map(Vec::len), Some(1));
                assert_eq!(
                    projects
                        .and_then(|rows| rows.first())
                        .and_then(|row| row.get("name"))
                        .and_then(serde_json::Value::as_str),
                    Some("Alpha")
                );
            }
            other => panic!("expected SnapshotLoaded, got {other:?}"),
        }
    }

    #[test]
    fn rbh_002_fail_closed_sse_and_nested_tenant_arrays() {
        let p_alpha = ProjectId::from_uuid(Uuid::new_v4());
        let p_beta = ProjectId::from_uuid(Uuid::new_v4());
        let owners = HashMap::from([
            (p_alpha, String::from("ws-alpha")),
            (p_beta, String::from("ws-beta")),
        ]);
        let scope = WorkspaceSseScope {
            active_workspace: String::from("ws-alpha"),
            project_workspaces: Arc::new(RwLock::new(owners)),
        };
        let (sink, mut rx) = SseEventSink::pair_scoped(Some(scope.clone()));
        let stream_id = StreamId::from_uuid(Uuid::new_v4());

        // 1. RBH-002: Events with project_id: None MUST be dropped unless system-allowlisted.
        let mut non_tenant_event = make_test_event(stream_id, 5, None);
        non_tenant_event.event_type = String::from("SecretRotated");
        let mut global_ready_event = make_test_event(stream_id, 6, None);
        global_ready_event.event_type = String::from("DaemonReady");
        let none_batch = GuiStreamNotification::Events {
            events: vec![non_tenant_event, global_ready_event],
            cursor: EventCursor::new(stream_id, Sequence::new(6)),
        };
        assert!(sink.send(none_batch).is_ok());
        match rx.try_recv().ok() {
            Some(GuiStreamNotification::Events { events, .. }) => {
                assert_eq!(events.len(), 1);
                assert_eq!(
                    events.first().map(|ev| ev.event_type.as_str()),
                    Some("DaemonReady")
                );
            }
            other => panic!("expected allowlisted DaemonReady only, got {other:?}"),
        }

        // 2. RBH-002: Items missing project_id in tenant arrays MUST be dropped fail-closed,
        //    and nested envelope.project_id arrays (SearchEvents/ListMissions/ListRuns) filtered.
        let mut payload = json!({
            "missions": [
                { "mission_id": "m1", "project_id": p_alpha.to_string() },
                { "mission_id": "m2", "project_id": p_beta.to_string() },
                { "mission_id": "m3" }
            ],
            "events": [
                { "envelope": { "event_type": "RunCreated", "project_id": p_alpha.to_string() } },
                { "envelope": { "event_type": "RunCreated", "project_id": p_beta.to_string() } },
                { "envelope": { "event_type": "SecretRotated" } },
                { "envelope": { "event_type": "DaemonReady" } }
            ]
        });
        scope.filter_projects_value(&mut payload);
        let missions = payload
            .get("missions")
            .and_then(serde_json::Value::as_array);
        assert_eq!(missions.map(Vec::len), Some(1));
        assert_eq!(
            missions
                .and_then(|rows| rows.first())
                .and_then(|row| row.get("mission_id")),
            Some(&json!("m1"))
        );
        assert_eq!(
            payload
                .get("events")
                .and_then(serde_json::Value::as_array)
                .map(Vec::len),
            Some(2)
        );
        assert!(scope.is_foreign_project_object(&json!({
            "run_id": "r1",
            "project_id": p_beta.to_string()
        })));
        assert!(!scope.is_foreign_project_object(&json!({
            "run_id": "r2",
            "project_id": p_alpha.to_string()
        })));
    }
}
