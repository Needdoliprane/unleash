// SPDX-License-Identifier: Apache-2.0
//! Signaux reçus par la seule CLI : le daemon possédé est arrêté avant de sortir.
//!
//! Le daemon éphémère est lancé dans son propre groupe de processus : un `SIGINT` ou un
//! `SIGHUP` du terminal, comme un `SIGTERM` ciblé sur la seule CLI, ne l'atteint pas. Pris en
//! compte par la CLI, ils arrêtent le daemon au lieu de le laisser orphelin sur son rendez-vous.
//! `SIGKILL` ne se prend pas en compte : la garde de la course suivante reconnaît alors le
//! daemon resté derrière elle.

use tokio::signal::unix::{Signal, SignalKind, signal};

use super::DevSeedError;

/// Les signaux d'interruption, pris dès le début de l'amorçage.
pub(super) struct Interrupts {
    terminate: Signal,
    interrupt: Signal,
    hangup: Signal,
}

impl Interrupts {
    /// Prend la main sur `SIGTERM`, `SIGINT` et `SIGHUP` pour toute la durée du processus.
    ///
    /// # Errors
    /// Erreur système à l'installation d'un handler.
    pub(super) fn install() -> Result<Self, DevSeedError> {
        Ok(Self {
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
            hangup: signal(SignalKind::hangup())?,
        })
    }

    /// Rend le nom du premier signal reçu.
    pub(super) async fn reason(&mut self) -> &'static str {
        tokio::select! {
            _ = self.terminate.recv() => "SIGTERM",
            _ = self.interrupt.recv() => "SIGINT",
            _ = self.hangup.recv() => "SIGHUP",
        }
    }
}
