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

use std::pin::Pin;
use std::sync::Arc;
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

/// Puits [`EventStreamSink`] borné alimentant une réponse SSE HTTP.
pub(crate) struct SseEventSink {
    tx: mpsc::Sender<GuiStreamNotification>,
}

impl SseEventSink {
    pub(crate) fn pair() -> (Arc<Self>, mpsc::Receiver<GuiStreamNotification>) {
        let (tx, rx) = mpsc::channel(SSE_CHANNEL_CAPACITY);
        (Arc::new(Self { tx }), rx)
    }
}

impl EventStreamSink for SseEventSink {
    fn send(&self, notification: GuiStreamNotification) -> Result<(), String> {
        self.tx
            .try_send(notification)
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
