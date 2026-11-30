// SPDX-License-Identifier: Apache-2.0
//! Garde avant toute destruction et tout amorçage : aucun daemon ne doit répondre sur le
//! répertoire de rendez-vous visé (ADR-23).
//!
//! Un daemon en cours tient le verrou d'autorité de son rendez-vous ou répond sur son socket.
//! Vider sa base sous lui, ou en amorcer une seconde à côté, lui ferait continuer sur des
//! fichiers retirés du répertoire. La garde ne crée rien, n'écrit rien et ne tue rien : elle
//! refuse et nomme la remédiation. C'est aussi elle qui, après un `SIGKILL` de la CLI, reconnaît
//! le daemon que l'amorçage a laissé derrière lui.

use std::path::{Path, PathBuf};
use std::time::Duration;

use unleash_client::{ClientConfig, UnleashClient};
use unleash_platform::{SOCKET_FILENAME, authority_lock_held};
use unleash_protocol::ClientKind;

use super::DevSeedError;

/// Délai borné de la tentative de connexion au socket de rendez-vous.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Ce qui occupe le répertoire de rendez-vous visé.
#[derive(Debug)]
pub(super) enum Occupant {
    /// Un processus détient le verrou d'autorité : un daemon démarre ou tourne.
    AuthorityLocked,
    /// Un daemon répond sur le socket de rendez-vous.
    Answers,
}

/// Le daemon qui occupe le répertoire de rendez-vous visé, s'il y en a un.
///
/// # Errors
/// Erreur de la plateforme locale en sondant le verrou d'autorité.
pub(super) async fn occupant(rendezvous: &Path) -> Result<Option<Occupant>, DevSeedError> {
    if authority_lock_held(rendezvous)? {
        return Ok(Some(Occupant::AuthorityLocked));
    }
    let socket = rendezvous.join(SOCKET_FILENAME);
    if !socket.exists() {
        return Ok(None);
    }
    let config = ClientConfig::new(socket, ClientKind::Cli, env!("CARGO_PKG_VERSION"))
        .without_admin_credential()
        .with_timeouts(PROBE_TIMEOUT, PROBE_TIMEOUT);
    Ok(UnleashClient::connect(config)
        .await
        .is_ok()
        .then_some(Occupant::Answers))
}

/// Refus net : rien n'a été détruit ni amorcé, et la remédiation est nommée.
pub(super) fn refusal(data_root: &Path, rendezvous: &Path, occupant: &Occupant) -> DevSeedError {
    let cause = match occupant {
        Occupant::AuthorityLocked => "un processus détient son verrou d'autorité",
        Occupant::Answers => "un daemon y répond",
    };
    let socket: PathBuf = rendezvous.join(SOCKET_FILENAME);
    DevSeedError::RootRefused {
        path: data_root.display().to_string(),
        reason: format!(
            "un daemon est en cours sur le répertoire de rendez-vous {} ({cause}) ; rien n'a \
             été détruit ni amorcé. Arrêter ce daemon avant de rejouer — un daemon laissé par un \
             amorçage interrompu s'arrête par `unleash --socket {} daemon stop` — ou désigner \
             un autre répertoire par --rendezvous-dir",
            rendezvous.display(),
            socket.display()
        ),
    }
}
