// SPDX-License-Identifier: Apache-2.0
//! Daemon éphémère de l'amorçage : lancé sur la racine admise, attendu, puis arrêté par
//! l'opération publique `StopDaemon`. L'outil ne touche jamais la base : il parle au daemon.
//!
//! Sans répertoire de rendez-vous explicite, le daemon prend le rendez-vous canonique de l'UID :
//! il devient celui de l'utilisateur le temps de l'amorçage, et le verrou d'autorité refuse tout
//! second daemon. Ce verrou ne protège pas la racine : c'est la garde (`guard`), avant toute
//! destruction et tout amorçage, qui écarte un daemon en cours.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_domain::{CommandId, ProjectId, RequestId, Revision};
use unleash_platform::ensure_private_rendezvous_dir;
use unleash_protocol::{
    ClientKind, CommandEnvelope, OperationName, ProtocolVersion, QueryEnvelope,
};

use super::{DevSeedError, next_uuid};

/// Binaire du daemon attendu à côté du binaire `unleash` courant.
///
/// # Errors
/// Chemin de l'exécutable courant indisponible.
pub(super) fn sibling_daemon() -> Result<PathBuf, DevSeedError> {
    let executable = std::env::current_exe()?;
    let name = format!("unleashd{}", std::env::consts::EXE_SUFFIX);
    Ok(executable.with_file_name(name))
}

/// Daemon éphémère et client administrateur qui lui parle.
pub(super) struct SeedDaemon {
    child: Child,
    /// Sortie du daemon, gardée ouverte : il ne doit jamais écrire sur un tuyau fermé.
    _stdout: BufReader<ChildStdout>,
    client: UnleashClient,
}

impl SeedDaemon {
    /// Lance le daemon, attend sa ligne `--ready-json`, puis connecte le client d'amorçage.
    ///
    /// # Errors
    /// Binaire introuvable, répertoire de rendez-vous refusé, daemon arrêté ou pas prêt dans le
    /// délai, ou connexion IPC refusée. Un daemon lancé sans être rejoint est tué.
    pub(super) async fn start(
        daemon_bin: &Path,
        data_root: &Path,
        rendezvous_dir: Option<&Path>,
        timeout: Duration,
    ) -> Result<Self, DevSeedError> {
        if !daemon_bin.is_file() {
            return Err(DevSeedError::Daemon(format!(
                "binaire `unleashd` introuvable : {}",
                daemon_bin.display()
            )));
        }
        if let Some(dir) = rendezvous_dir {
            ensure_private_rendezvous_dir(dir)?;
        }
        let mut command = Command::new(daemon_bin);
        command
            .arg("--data-root")
            .arg(data_root)
            .args(["--foreground", "--ready-json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        if let Some(dir) = rendezvous_dir {
            command.arg("--rendezvous-dir").arg(dir);
        }
        let mut child = command.spawn().map_err(|error| {
            DevSeedError::Daemon(format!("lancement de {} : {error}", daemon_bin.display()))
        })?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| DevSeedError::Daemon(String::from("sortie du daemon indisponible")))?;
        let mut stdout = BufReader::new(stdout);
        let mut line = String::new();
        let socket = match tokio::time::timeout(timeout, stdout.read_line(&mut line)).await {
            Ok(Ok(count)) if count > 0 => ready_socket(&line)?,
            Ok(_) => {
                return Err(DevSeedError::Daemon(String::from(
                    "le daemon s'est arrêté avant d'être prêt ; lire son erreur ci-dessus. \
                     Sous Linux sans racine runtime `/run/user/<uid>` privée, lui désigner un \
                     répertoire privé par `--rendezvous-dir`",
                )));
            }
            Err(_) => {
                return Err(DevSeedError::Daemon(format!(
                    "le daemon n'a pas signalé sa mise en service en {} ms",
                    timeout.as_millis()
                )));
            }
        };
        let config = ClientConfig::new(socket, ClientKind::Cli, env!("CARGO_PKG_VERSION"))
            .with_timeouts(timeout, timeout);
        let client = UnleashClient::connect(config).await.map_err(|error| {
            DevSeedError::Daemon(format!("connexion au daemon éphémère : {error}"))
        })?;
        Ok(Self {
            child,
            _stdout: stdout,
            client,
        })
    }

    /// Client connecté au daemon éphémère.
    pub(super) const fn client(&mut self) -> &mut UnleashClient {
        &mut self.client
    }

    /// Interroge le daemon et rend le résultat d'une lecture publique.
    ///
    /// # Errors
    /// Lecture refusée ou interrompue.
    pub(super) async fn query(
        &mut self,
        operation: OperationName,
        project_id: Option<ProjectId>,
        payload: Map<String, Value>,
    ) -> Result<Value, DevSeedError> {
        let response = self
            .client
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(next_uuid()),
                query_type: operation.as_str().to_owned(),
                project_id,
                payload,
            })
            .await
            .map_err(|source| DevSeedError::Read {
                operation: operation.as_str(),
                source: Box::new(source),
            })?;
        Ok(response.result)
    }

    /// Arrête le daemon par `StopDaemon` et attend sa sortie ; il est tué s'il ne rend pas la
    /// main dans le délai.
    ///
    /// # Errors
    /// Arrêt refusé, daemon qui ne rend pas la main, ou sortie en échec.
    pub(super) async fn stop(mut self, timeout: Duration) -> Result<(), DevSeedError> {
        // Une connexion fermée par un refus de commande ne doit pas priver le daemon de son arrêt.
        let reconnected = self.client.reconnect().await.map(drop);
        let stopped = match reconnected {
            Err(error) => Err(DevSeedError::Daemon(format!(
                "reconnexion pour l'arrêt : {error}"
            ))),
            Ok(()) => self.request_stop().await,
        };
        let exit = tokio::time::timeout(timeout, self.child.wait()).await;
        match (stopped, exit) {
            (Ok(()), Ok(Ok(status))) if status.success() => Ok(()),
            (stopped, exit) => {
                let _ = self.child.kill().await;
                let _ = self.child.wait().await;
                Err(DevSeedError::Daemon(format!(
                    "arrêt impropre : {stopped:?}, sortie {exit:?}"
                )))
            }
        }
    }

    async fn request_stop(&mut self) -> Result<(), DevSeedError> {
        let status = self
            .query(OperationName::GetDaemonStatus, None, Map::new())
            .await?;
        let revision = status
            .get("revision")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                DevSeedError::Dataset(String::from("GetDaemonStatus sans révision du daemon"))
            })?;
        let mut payload = Map::new();
        payload.insert(
            String::from("reason"),
            Value::String(String::from("unleash dev seed terminé")),
        );
        let generation = self.client.hello().authority_generation;
        self.client
            .send_command(&CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(next_uuid()),
                command_id: CommandId::from_uuid(next_uuid()),
                authority_generation: generation,
                actor_ref: None,
                project_id: None,
                aggregate_id: generation.as_uuid(),
                expected_revision: Revision::new(revision),
                command_type: OperationName::StopDaemon.as_str().to_owned(),
                payload,
            })
            .await?;
        Ok(())
    }
}

fn ready_socket(line: &str) -> Result<PathBuf, DevSeedError> {
    let ready: Value = serde_json::from_str(line.trim())
        .map_err(|error| DevSeedError::Daemon(format!("ligne ready illisible : {error}")))?;
    if ready.get("status").and_then(Value::as_str) != Some("ready") {
        return Err(DevSeedError::Daemon(format!(
            "statut inattendu du daemon : {ready}"
        )));
    }
    ready
        .get("socket_path")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| DevSeedError::Daemon(String::from("ligne ready sans socket_path")))
}
