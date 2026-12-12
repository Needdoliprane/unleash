// SPDX-License-Identifier: Apache-2.0
//! Possession d'un processus lancé par un test : aucun orphelin après un échec.
//!
//! Un `Child` détruit pendant le déroulement d'une panique (délai dépassé, assertion fausse)
//! laisse son processus tourner. Dans un banc partagé, un `unleashd` ainsi oublié fait refuser
//! tous les contrôles suivants. [`OwnedChild`] termine et récolte l'enfant à sa destruction.

use std::ops::{Deref, DerefMut};
use std::process::Child;

/// Processus enfant possédé par un test, terminé et récolté à la destruction s'il vit encore.
///
/// La garde se comporte comme son enfant : `wait`, `kill`, `id` et les flux redirigés s'utilisent
/// directement. À la destruction, un enfant encore vivant reçoit `SIGKILL`, puis il est attendu :
/// ni processus ni zombie ne survit au test.
///
/// # Examples
///
/// ```
/// use std::process::{Command, Stdio};
/// use unleash_testkit::OwnedChild;
///
/// let mut daemon = OwnedChild::new(
///     Command::new("sleep")
///         .arg("60")
///         .stdout(Stdio::piped())
///         .spawn()
///         .unwrap(),
/// );
/// assert!(daemon.id() > 0);
/// // Tant que `daemon` vit, l'enfant vit ; dès qu'il est détruit, l'enfant est terminé.
/// ```
#[derive(Debug)]
pub struct OwnedChild {
    child: Child,
}

impl OwnedChild {
    /// Prend possession d'un enfant déjà lancé.
    pub fn new(child: Child) -> Self {
        Self { child }
    }
}

impl Deref for OwnedChild {
    type Target = Child;

    fn deref(&self) -> &Child {
        &self.child
    }
}

impl DerefMut for OwnedChild {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        // `try_wait` récolte un enfant déjà terminé ; un enfant vivant est terminé puis attendu.
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

/// Attend l’adresse mTLS publiée sur stdout par AI-Guard et draine les événements suivants.
///
/// # Errors
/// La sortie doit être capturée et annoncer un listener local sous 15 secondes.
pub fn wait_for_aiguard_listener(
    child: &mut Child,
) -> std::io::Result<(std::net::SocketAddr, std::thread::JoinHandle<()>)> {
    use std::io::{BufRead, BufReader, Error, ErrorKind, Read};
    use std::sync::mpsc;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::other("stdout AI-Guard absent"))?;
    let (tx, rx) = mpsc::sync_channel(1);
    let drain = std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        for line in reader.by_ref().lines().map_while(Result::ok) {
            let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            if event.get("service").and_then(serde_json::Value::as_str) == Some("ai-guard-gateway")
                && event.get("message").and_then(serde_json::Value::as_str)
                    == Some("service.started")
                && event
                    .get("guard_v1_enabled")
                    .and_then(serde_json::Value::as_bool)
                    == Some(true)
                && let Some(addr) = event
                    .get("listen")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
                && addr.ip() == std::net::Ipv4Addr::LOCALHOST
                && addr.port() != 0
            {
                let _ = tx.send(addr);
                break;
            }
        }
        drop(tx);
        let _ = std::io::copy(&mut reader, &mut std::io::sink());
    });
    let addr = rx
        .recv_timeout(std::time::Duration::from_secs(15))
        .map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => {
                Error::new(ErrorKind::TimedOut, "écoute AI-Guard non annoncée")
            }
            mpsc::RecvTimeoutError::Disconnected => {
                Error::new(ErrorKind::UnexpectedEof, "arrêt avant écoute AI-Guard")
            }
        })?;
    Ok((addr, drain))
}

#[cfg(test)]
mod tests {
    use super::OwnedChild;
    use std::process::Command;

    fn sleeper() -> OwnedChild {
        OwnedChild::new(Command::new("sleep").arg("60").spawn().unwrap())
    }

    fn is_running(pid: u32) -> bool {
        Command::new("ps")
            .args(["-o", "pid=", "-p", &pid.to_string()])
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }

    #[test]
    fn test_owned_child_ends_and_reaps_a_live_child_on_drop() {
        let child = sleeper();
        let pid = child.id();
        assert!(is_running(pid));
        drop(child);
        assert!(
            !is_running(pid),
            "l'enfant survit à la destruction de sa garde"
        );
    }

    #[test]
    fn test_owned_child_kills_and_waits_on_request() {
        let mut child = sleeper();
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
    }

    #[test]
    fn test_owned_child_wait_reports_a_finished_child() {
        let mut child = OwnedChild::new(Command::new("sleep").arg("0").spawn().unwrap());
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn test_owned_child_drop_of_an_already_reaped_child_sends_no_signal() {
        let mut child = sleeper();
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        // Déjà récolté : la garde se contente de relire le statut mémorisé.
        drop(child);
    }
}
