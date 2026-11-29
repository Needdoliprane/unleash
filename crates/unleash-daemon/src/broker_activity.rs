//! Admission and bounded shutdown of in-process broker work.

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, PoisonError},
};
use tokio::sync::watch;
use unleash_domain::InvocationId;

#[derive(Default)]
struct State {
    closed: bool,
    active: usize,
    assignment_observations: BTreeSet<InvocationId>,
}

pub(crate) struct BrokerActivity {
    state: Mutex<State>,
    active: watch::Sender<usize>,
}

impl BrokerActivity {
    pub(crate) fn new() -> Arc<Self> {
        let (active, _) = watch::channel(0);
        Arc::new(Self {
            state: Mutex::new(State::default()),
            active,
        })
    }

    pub(crate) fn admit(self: &Arc<Self>) -> Option<BrokerActivityGuard> {
        self.admit_work(None)
    }

    pub(crate) fn admit_assignment_observation(
        self: &Arc<Self>,
        invocation: InvocationId,
    ) -> Option<BrokerActivityGuard> {
        self.admit_work(Some(invocation))
    }

    /// Vrai pendant l'observation d'éligibilité propre à une affectation.
    ///
    /// Le tour automatique laisse alors cette invocation à son observateur : la
    /// publication de sa mise en file le réveille avant que cet observateur ait fini.
    pub(crate) fn assignment_observation_pending(&self, invocation: InvocationId) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .assignment_observations
            .contains(&invocation)
    }

    fn admit_work(
        self: &Arc<Self>,
        assignment_observation: Option<InvocationId>,
    ) -> Option<BrokerActivityGuard> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed
            || assignment_observation.is_some_and(|id| !state.assignment_observations.insert(id))
        {
            return None;
        }
        state.active += 1;
        self.active.send_replace(state.active);
        Some(BrokerActivityGuard {
            activity: Arc::clone(self),
            assignment_observation,
        })
    }

    pub(crate) async fn close_and_wait(&self) {
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.closed = true;
        }
        let mut active = self.active.subscribe();
        loop {
            if *active.borrow_and_update() == 0 {
                return;
            }
            if active.changed().await.is_err() {
                return;
            }
        }
    }
}

pub(crate) struct BrokerActivityGuard {
    activity: Arc<BrokerActivity>,
    assignment_observation: Option<InvocationId>,
}

impl Drop for BrokerActivityGuard {
    fn drop(&mut self) {
        let mut state = self
            .activity
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(invocation) = self.assignment_observation {
            state.assignment_observations.remove(&invocation);
        }
        state.active -= 1;
        self.activity.active.send_replace(state.active);
    }
}
