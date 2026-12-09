// SPDX-License-Identifier: Apache-2.0
//! Admission and bounded shutdown of in-process broker work.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
};
use tokio::sync::{Semaphore, watch};
use unleash_domain::InvocationId;

#[derive(Default)]
struct State {
    closed: bool,
    active: usize,
    /// Invocations en cours d'observation ; la valeur indique qu'un rejeu
    /// coalescé exige une nouvelle passe si l'essai courant échoue ou s'achève
    /// sans attestation.
    assignment_observations: BTreeMap<InvocationId, bool>,
}

pub(crate) struct BrokerActivity {
    state: Mutex<State>,
    active: watch::Sender<usize>,
    connect_transport_gate: Arc<Semaphore>,
}

impl BrokerActivity {
    pub(crate) fn new() -> Arc<Self> {
        let (active, _) = watch::channel(0);
        Arc::new(Self {
            state: Mutex::new(State::default()),
            active,
            connect_transport_gate: Arc::new(Semaphore::new(1)),
        })
    }

    pub(crate) const fn connect_transport_gate(&self) -> &Arc<Semaphore> {
        &self.connect_transport_gate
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
            .contains_key(&invocation)
    }

    #[cfg(test)]
    pub(crate) async fn wait_until_assignment_observation_finishes(
        &self,
        invocation: InvocationId,
    ) {
        let mut active = self.active.subscribe();
        loop {
            let _ = active.borrow_and_update();
            if !self.assignment_observation_pending(invocation) {
                return;
            }
            if active.changed().await.is_err() {
                return;
            }
        }
    }

    fn admit_work(
        self: &Arc<Self>,
        assignment_observation: Option<InvocationId>,
    ) -> Option<BrokerActivityGuard> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return None;
        }
        if let Some(id) = assignment_observation {
            if let Some(coalesced) = state.assignment_observations.get_mut(&id) {
                *coalesced = true;
                return None;
            }
            state.assignment_observations.insert(id, false);
        }
        state.active += 1;
        self.active.send_replace(state.active);
        Some(BrokerActivityGuard {
            activity: Arc::clone(self),
            assignment_observation,
            released: false,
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
    released: bool,
}

impl BrokerActivityGuard {
    /// Consomme une demande de ré-observation coalescée arrivée pendant l'essai courant.
    pub(crate) fn take_coalesced_retry(&self) -> bool {
        let Some(invocation) = self.assignment_observation else {
            return false;
        };
        let mut state = self
            .activity
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return false;
        }
        state
            .assignment_observations
            .get_mut(&invocation)
            .is_some_and(|retry| std::mem::replace(retry, false))
    }

    /// Libère atomiquement la garde si aucune ré-observation coalescée n'est en attente.
    ///
    /// Renvoie `Some(self)` après avoir consommé le drapeau lorsqu'un rejeu coalescé
    /// est arrivé avant le relâchement, évitant toute perte entre lecture et `Drop`.
    pub(crate) fn release_or_continue(mut self) -> Option<Self> {
        let mut state = self
            .activity
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(invocation) = self.assignment_observation {
            if !state.closed
                && state
                    .assignment_observations
                    .get_mut(&invocation)
                    .is_some_and(|retry| std::mem::replace(retry, false))
            {
                drop(state);
                return Some(self);
            }
            state.assignment_observations.remove(&invocation);
        }
        state.active -= 1;
        self.activity.active.send_replace(state.active);
        drop(state);
        self.released = true;
        None
    }
}

impl Drop for BrokerActivityGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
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
