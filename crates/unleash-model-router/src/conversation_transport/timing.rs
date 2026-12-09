// SPDX-License-Identifier: Apache-2.0
//! Client-observable Chat phases. The server does not expose a reliable load-complete event.
//! Internal server queue, model load, prompt evaluation and time to first text therefore share
//! an opaque startup interval, bounded conservatively by both configured startup ceilings.
//! Headers, heartbeat events and role-only messages are not generated content. Native timing
//! counters are observations and never reconstruct these clocks. Dropping a request closes its
//! channel but provides no acknowledgement that shared-server inference has ceased.
use super::ConversationLimits;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

#[derive(Clone)]
pub(crate) struct PhaseClock {
    inner: Arc<Inner>,
}
struct Inner {
    state: Mutex<State>,
    changed: Notify,
}
struct State {
    total: Instant,
    deadline: Instant,
    generation_ms: u64,
    has_content: bool,
}
impl PhaseClock {
    pub(crate) fn new(limits: ConversationLimits, total: Instant) -> Result<Self, ()> {
        limits.validate().map_err(|_| ())?;
        let now = Instant::now();
        if now >= total {
            return Err(());
        }
        let startup = limits
            .load_ms
            .min(limits.first_token_ms)
            .min(limits.total_ms);
        let deadline = now
            .checked_add(Duration::from_millis(startup))
            .ok_or(())?
            .min(total);
        Ok(Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    total,
                    deadline,
                    generation_ms: limits.generation_ms.min(limits.total_ms),
                    has_content: false,
                }),
                changed: Notify::new(),
            }),
        })
    }
    pub(crate) fn deadline(&self) -> Result<Instant, ()> {
        self.inner.state.lock().map(|s| s.deadline).map_err(|_| ())
    }
    pub(crate) fn ensure_live(&self) -> Result<(), ()> {
        if Instant::now() < self.deadline()? {
            Ok(())
        } else {
            Err(())
        }
    }
    /// Called only after a fully validated native event supplied nonempty assistant text.
    pub(crate) fn content_observed(&self) -> Result<(), ()> {
        let mut state = self.inner.state.lock().map_err(|_| ())?;
        let now = Instant::now();
        if now >= state.deadline {
            return Err(());
        }
        if !state.has_content {
            state.deadline = now
                .checked_add(Duration::from_millis(state.generation_ms))
                .ok_or(())?
                .min(state.total);
            state.has_content = true;
            drop(state);
            self.inner.changed.notify_one();
        }
        Ok(())
    }
    /// Bounds reads, synchronous decoding, adoption and finalization in the same interval.
    pub(crate) async fn bound<F: Future>(&self, future: F) -> Result<F::Output, ()> {
        let never_committed = std::sync::atomic::AtomicBool::new(false);
        self.bound_before_commit(&never_committed, future).await
    }

    /// Bounds reads, synchronous decoding and durable adoption; once `committed` becomes true,
    /// wall-clock deadline ticks no longer cancel or discard the already-persisted response.
    pub(crate) async fn bound_before_commit<F: Future>(
        &self,
        committed: &std::sync::atomic::AtomicBool,
        future: F,
    ) -> Result<F::Output, ()> {
        tokio::pin!(future);
        loop {
            let deadline = self.deadline()?;
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline) => {
                    // First content can retire the startup interval while both
                    // branches are ready. An expired interval never resurrects before commit.
                    if !committed.load(std::sync::atomic::Ordering::SeqCst) {
                        self.ensure_live()?;
                    }
                }
                () = self.inner.changed.notified() => {}
                result = &mut future => {
                    if !committed.load(std::sync::atomic::Ordering::SeqCst) {
                        self.ensure_live()?;
                    }
                    return Ok(result);
                }
            }
        }
    }
}
