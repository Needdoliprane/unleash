// SPDX-License-Identifier: Apache-2.0
//! Témoin d'intégration ADR-23 : `unleash dev seed` repose un jeu de développement déterministe
//! sur une racine désignée, uniquement par les opérations publiques du daemon, et l'état obtenu
//! se relit par les lectures publiques du produit courant.
//!
//! Les deux tests `#[ignore]` exigent les binaires construits depuis le même arbre : `unleash`
//! par `UNLEASH_TEST_CLI_BIN` (chemin absolu) et `unleashd` par `CARGO_BIN_EXE_unleashd`.
//! Ils sont exécutés par l'étape « tests à binaires de fixture » des gates.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing,
    clippy::similar_names,
    reason = "Témoin d'intégration sur binaires réels"
)]

use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_domain::{CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::{
    ClientKind, CommandEnvelope, OperationName, ProtocolVersion, QueryEnvelope, QueryResponse,
    ReceiptState,
};
use unleash_testkit::{OwnedChild, local_test_dir};
use uuid::Uuid;

const DATASET: &str = "unleash-dev-seed-v1";
const STEPS: usize = 17;
const ALPHA: &str = "0de5eed0-0000-4000-8000-000000000001";
const BETA: &str = "0de5eed0-0000-4000-8000-000000000002";
const MISSION_ALPHA: &str = "0de5eed0-0000-4000-8000-000000000003";
const MISSION_BETA: &str = "0de5eed0-0000-4000-8000-000000000004";
const OLLAMA: &str = "0de5eed0-0000-4000-8000-000000000011";
const LMSTUDIO: &str = "0de5eed0-0000-4000-8000-000000000012";
const LLAMACPP: &str = "0de5eed0-0000-4000-8000-000000000013";
const OLLAMA_ALPHA: &str = "0de5eed0-0000-4000-8000-000000000014";
const WORKFLOW_DRAFT_ALPHA: &str = "0de5eed0-0000-4000-8000-000000000021";
const WORKFLOW_VALIDATION_ALPHA: &str = "0de5eed0-0000-4000-8000-000000000022";
const RUN_ALPHA: &str = "0de5eed0-0000-4000-8000-000000000023";
const EXTRA_PROJECT: &str = "0de5eed0-0000-4000-8000-00000000ffff";
const MARKER: &str = "dev-seed/seed.json";

fn cli_binary() -> PathBuf {
    let binary = PathBuf::from(
        std::env::var_os("UNLEASH_TEST_CLI_BIN").expect("UNLEASH_TEST_CLI_BIN doit être fourni"),
    );
    assert!(
        binary.is_absolute() && binary.is_file(),
        "UNLEASH_TEST_CLI_BIN doit désigner le binaire `unleash` construit depuis le même arbre"
    );
    binary
}

fn id(literal: &str) -> ProjectId {
    ProjectId::from_uuid(Uuid::parse_str(literal).unwrap())
}

fn fresh() -> RequestId {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    RequestId::from_u128(0x0de5_ed00_0000_4000_8000_0000_0001_0000 | u128::from(sequence))
}

struct Sandbox {
    directory: tempfile::TempDir,
    home: PathBuf,
}

impl Sandbox {
    fn new(prefix: &str) -> Self {
        let directory = local_test_dir(prefix).unwrap();
        let home = directory.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        Self { directory, home }
    }

    /// Racine de données absente et répertoire de rendez-vous privé `0700`.
    fn place(&self, name: &str) -> (PathBuf, PathBuf) {
        let root = self.directory.path().join(name);
        let rendezvous = root.join("rdv");
        std::fs::create_dir_all(&rendezvous).unwrap();
        std::fs::set_permissions(&rendezvous, std::fs::Permissions::from_mode(0o700)).unwrap();
        (root.join("base"), rendezvous)
    }

    /// Le binaire réel, avec le seul environnement dont il a besoin : aucun chemin ni secret
    /// de l'hôte ne passe dans l'outil.
    fn command(&self, base: &Path, rendezvous: &Path, reset: bool) -> Command {
        let mut command = Command::new(cli_binary());
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH de l'hôte"))
            .env("HOME", &self.home)
            .args(["--json", "dev", "seed"])
            .arg("--data-root")
            .arg(base)
            .arg("--daemon-bin")
            .arg(env!("CARGO_BIN_EXE_unleashd"))
            .arg("--rendezvous-dir")
            .arg(rendezvous)
            .args(reset.then_some("--reset"))
            .stdin(Stdio::null());
        command
    }

    fn dev_seed(
        &self,
        base: &Path,
        rendezvous: &Path,
        reset: bool,
        extra_env: &[(&str, &str)],
    ) -> Output {
        let mut command = self.command(base, rendezvous, reset);
        for (key, value) in extra_env {
            command.env(key, value);
        }
        command.output().expect("exécution du binaire unleash")
    }
}

/// Un écart observé par un scénario à collecte douce : tous sont rapportés en un passage.
fn record(failures: &mut Vec<String>, context: &str, held: bool, detail: impl Into<String>) {
    if !held {
        failures.push(format!("{context} : {}", detail.into()));
    }
}

/// Le binaire lancé sans attendre sa fin, pour lui adresser un signal ; ses sorties sont drainées
/// chacune par un thread, bornées à la lecture.
struct Spawned {
    child: std::process::Child,
    stdout: Receiver<Vec<u8>>,
    stderr: Receiver<Vec<u8>>,
}

fn drain<R: Read + Send + 'static>(mut pipe: R) -> Receiver<Vec<u8>> {
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        let _ = sender.send(bytes);
    });
    receiver
}

fn spawn(mut command: Command) -> Spawned {
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let mut child = command.spawn().expect("lancement du binaire unleash");
    let stdout = child.stdout.take().expect("stdout");
    let stderr = child.stderr.take().expect("stderr");
    Spawned {
        child,
        stdout: drain(stdout),
        stderr: drain(stderr),
    }
}

impl Spawned {
    /// Adresse un signal au seul binaire `unleash` ; rend faux si le signal n'a pas pu partir.
    fn signal(&self, signal: &str) -> bool {
        Command::new("kill")
            .args(["-s", signal, &self.child.id().to_string()])
            .status()
            .is_ok_and(|status| status.success())
    }

    /// Attend la sortie du binaire, bornée à trente secondes, puis le tue.
    async fn finish(self) -> Output {
        let Spawned {
            mut child,
            stdout,
            stderr,
        } = self;
        tokio::task::spawn_blocking(move || {
            let deadline = Instant::now() + Duration::from_secs(30);
            let status = loop {
                if let Some(status) = child.try_wait().expect("try_wait") {
                    break status;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    break child.wait().expect("wait");
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            // Un daemon qui survit au binaire garde sa sortie ouverte : borne courte.
            Output {
                status,
                stdout: stdout
                    .recv_timeout(Duration::from_secs(1))
                    .unwrap_or_default(),
                stderr: stderr
                    .recv_timeout(Duration::from_secs(1))
                    .unwrap_or_default(),
            }
        })
        .await
        .expect("tâche d'attente")
    }
}

/// Retient l'outil à l'étape de la fixture : le premier appel à `git` signale sa prise, attend
/// l'autorisation du témoin, puis cède au vrai `git`. Les chemins sont inscrits dans le script :
/// l'outil ne transmet à `git` que `PATH`.
struct GitHold {
    entered: PathBuf,
    release: PathBuf,
}

impl GitHold {
    fn install(sandbox: &Sandbox, name: &str) -> (PathBuf, Self) {
        let dir = sandbox.directory.path().join(format!("wrap-{name}"));
        std::fs::create_dir_all(&dir).unwrap();
        let entered = sandbox.directory.path().join(format!("entered-{name}"));
        let release = sandbox.directory.path().join(format!("release-{name}"));
        let real = real_git();
        let script = format!(
            "#!/bin/sh\n: > '{}'\nwhile [ ! -e '{}' ]; do sleep 0.02; done\nexec '{}' \"$@\"\n",
            entered.display(),
            release.display(),
            real.display()
        );
        let path = dir.join("git");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, Self { entered, release })
    }

    async fn wait_entered(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        while !self.entered.exists() {
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        true
    }

    fn release(&self) {
        std::fs::write(&self.release, b"go").unwrap();
    }
}

fn real_git() -> PathBuf {
    std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("git"))
                .find(|candidate| candidate.is_file())
        })
        .expect("git sur le PATH de l'hôte")
}

/// Un daemon répond-il sur ce répertoire de rendez-vous ?
async fn daemon_answers(rendezvous: &Path) -> bool {
    let config = ClientConfig::new(
        rendezvous.join("daemon.sock"),
        ClientKind::Cli,
        "dev-seed-witness",
    )
    .with_timeouts(Duration::from_secs(1), Duration::from_secs(1));
    UnleashClient::connect(config).await.is_ok()
}

/// Les processus lancés avec ce répertoire de rendez-vous pour argument `--rendezvous-dir` :
/// un daemon que l'outil a laissé derrière lui. Zéro hors Linux, où `/proc` n'existe pas.
fn daemons_on(rendezvous: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return 0;
    };
    let mut needle = b"--rendezvous-dir\0".to_vec();
    needle.extend(rendezvous.as_os_str().as_encoded_bytes());
    needle.push(0);
    entries
        .filter_map(|entry| {
            entry
                .ok()
                .and_then(|entry| std::fs::read(entry.path().join("cmdline")).ok())
        })
        .filter(|cmdline| cmdline.windows(needle.len()).any(|window| window == needle))
        .count()
}

/// Arrête par `StopDaemon` tout daemon qui répond sur ce répertoire : un daemon que l'outil a
/// laissé derrière lui. Rend vide s'il n'y en a aucun.
async fn stop_daemon_on(rendezvous: &Path) -> Result<(), String> {
    if !daemon_answers(rendezvous).await {
        return Ok(());
    }
    let config = ClientConfig::new(
        rendezvous.join("daemon.sock"),
        ClientKind::Cli,
        "dev-seed-witness",
    )
    .with_timeouts(Duration::from_secs(2), Duration::from_secs(2));
    let mut client = UnleashClient::connect(config)
        .await
        .map_err(|error| error.to_string())?;
    request_stop(&mut client).await?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while daemon_answers(rendezvous).await {
        if Instant::now() >= deadline {
            return Err(String::from("le daemon survit à StopDaemon"));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

/// Demande l'arrêt du daemon au client connecté, sans jamais paniquer.
async fn request_stop(client: &mut UnleashClient) -> Result<(), String> {
    let status = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: fresh(),
            query_type: OperationName::GetDaemonStatus.as_str().to_owned(),
            project_id: None,
            payload: serde_json::Map::new(),
        })
        .await
        .map_err(|error| error.to_string())?;
    let revision = status.result["revision"]
        .as_u64()
        .ok_or_else(|| String::from("GetDaemonStatus sans révision"))?;
    let generation = client.hello().authority_generation;
    let receipt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: fresh(),
            command_id: CommandId::from_uuid(fresh().as_uuid()),
            authority_generation: generation,
            actor_ref: None,
            project_id: None,
            aggregate_id: generation.as_uuid(),
            expected_revision: Revision::new(revision),
            command_type: OperationName::StopDaemon.as_str().to_owned(),
            payload: serde_json::Map::new(),
        })
        .await
        .map_err(|error| error.to_string())?;
    if receipt.state != ReceiptState::Accepted {
        return Err(format!("StopDaemon rendu {:?}", receipt.state));
    }
    Ok(())
}

fn success_json(output: &Output, context: &str) -> Value {
    assert!(
        output.status.success(),
        "{context} a échoué : {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("sortie JSON de `unleash dev seed`")
}

fn refusal(output: &Output, context: &str) -> String {
    assert!(
        !output.status.success(),
        "{context} devait être refusé : {}",
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Reçus d'un état identique : deux amorçages rendent les mêmes commandes et révisions, hors
/// identifiants de reçus, propres à chaque base. L'empreinte de la politique de modèle couvre
/// aussi le reçu de sa publication : seuls sa référence stable et sa forme sont comparés.
fn without_receipt_ids(report: &Value) -> Value {
    Value::Array(
        report["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| {
                let mut step = step.clone();
                let step_name = step["step"].as_str().map(str::to_owned);
                let reference = step["result_ref"].as_str().map(str::to_owned);
                let fields = step.as_object_mut().unwrap();
                fields.remove("receipt_id");
                if step_name.as_deref() == Some("policy.model") {
                    let reference = reference.expect("référence de la politique de modèle");
                    let (stable, digest) = reference
                        .rsplit_once(':')
                        .expect("empreinte de la politique de modèle");
                    assert_eq!(
                        stable, "model-policy:policy.standard:1:sha256",
                        "{reference}"
                    );
                    assert!(
                        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
                        "{reference}"
                    );
                    fields.insert("result_ref".to_owned(), json!(stable));
                } else if step_name.as_deref() == Some("workflow.alpha.publish") {
                    let reference = reference.expect("référence de version publiée");
                    let (stable, version_id) = reference
                        .split_once(':')
                        .expect("identifiant de version publiée");
                    assert_eq!(stable, "workflow-version", "{reference}");
                    assert!(Uuid::parse_str(version_id).is_ok(), "{reference}");
                    fields.insert("result_ref".to_owned(), json!(stable));
                }
                step
            })
            .collect(),
    )
}

struct Verification {
    daemon: OwnedChild,
    client: UnleashClient,
}

/// Daemon du produit courant ouvert sur une base amorcée, pour la relire par ses requêtes.
async fn open_verification(base: &Path, rendezvous: &Path) -> Verification {
    let mut daemon = OwnedChild::new(
        Command::new(env!("CARGO_BIN_EXE_unleashd"))
            .arg("--data-root")
            .arg(base)
            .arg("--rendezvous-dir")
            .arg(rendezvous)
            .args(["--foreground", "--ready-json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("lancement d'unleashd"),
    );
    let stdout = daemon.stdout.take().expect("stdout du daemon");
    let mut line = String::new();
    let read = BufReader::new(stdout)
        .read_line(&mut line)
        .expect("ligne ready");
    assert!(read > 0, "unleashd s'est arrêté sans ligne ready");
    let ready: Value = serde_json::from_str(line.trim()).expect("JSON ready");
    assert_eq!(ready["status"], json!("ready"), "{ready}");
    let socket = PathBuf::from(ready["socket_path"].as_str().expect("socket_path"));
    let client = UnleashClient::connect(ClientConfig::new(
        socket,
        ClientKind::Cli,
        "dev-seed-witness",
    ))
    .await
    .expect("connexion IPC");
    Verification { daemon, client }
}

/// Arrête le daemon de vérification par `StopDaemon`, attend sa sortie et le tue à l'échéance.
async fn stop(verification: Verification) -> Result<(), String> {
    let Verification {
        mut client,
        mut daemon,
    } = verification;
    let outcome = request_stop(&mut client).await;
    let exit = tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = daemon.try_wait().expect("try_wait") {
                break status;
            }
            if Instant::now() >= deadline {
                return Err(String::from(
                    "le daemon de vérification survit à StopDaemon",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        if status.success() {
            Ok(())
        } else {
            Err(format!("unleashd doit sortir proprement : {status}"))
        }
    })
    .await
    .expect("tâche d'attente");
    outcome?;
    exit
}

async fn close(verification: Verification) {
    stop(verification)
        .await
        .expect("arrêt du daemon de vérification");
}

async fn query(
    client: &mut UnleashClient,
    operation: OperationName,
    project_id: Option<ProjectId>,
    payload: Value,
) -> QueryResponse {
    let payload = payload.as_object().cloned().unwrap_or_default();
    client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: fresh(),
            query_type: operation.as_str().to_owned(),
            project_id,
            payload,
        })
        .await
        .unwrap_or_else(|error| panic!("{operation} doit réussir : {error}"))
}

fn by_id<'a>(items: &'a Value, key: &str, value: &str) -> &'a Value {
    items
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item[key] == value)
        .unwrap_or_else(|| panic!("aucun élément {key}={value} dans {items}"))
}

fn inside(root: &Path, value: &Value) -> Value {
    json!(
        value
            .as_str()
            .is_some_and(|path| Path::new(path).starts_with(root))
    )
}

fn profile_facts(page: &Value) -> Value {
    json!(
        page["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|profile| {
                json!({
                    "profile_id": profile["profile_id"],
                    "profile_version": profile["profile_version"],
                    "provider_kind": profile["provider_kind"],
                    "model": profile["model"],
                    "qualification": profile["qualification"],
                })
            })
            .collect::<Vec<_>>()
    )
}

fn reference_facts(references: &Value) -> Value {
    json!(
        references
            .as_array()
            .unwrap()
            .iter()
            .map(|reference| {
                json!({
                    "profile_id": reference["profile_id"],
                    "profile_version": reference["profile_version"],
                })
            })
            .collect::<Vec<_>>()
    )
}

fn policy_fact(policy: &Value) -> Value {
    json!({
        "scope_kind": policy["scope_kind"],
        "scope_id": policy["scope_id"],
        "isolation_mode": policy["isolation_mode"],
        "policy_version": policy["policy_version"],
        "reason": policy["reason"],
        "revision": policy["revision"],
    })
}

fn missions(snapshot: &Value) -> Value {
    json!(
        snapshot["missions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|mission| {
                json!({"mission_id": mission["mission_id"], "state": mission["state"]})
            })
            .collect::<Vec<_>>()
    )
}

fn references_exact_profiles(version: &Value, known: &[Value]) -> bool {
    ["allowed_profiles", "fallback_profiles"]
        .iter()
        .all(|field| {
            version[*field].as_array().unwrap().iter().all(|reference| {
                known.iter().any(|profile| {
                    profile["profile_id"] == reference["profile_id"]
                        && profile["profile_version"] == reference["profile_version"]
                        && profile["digest"] == reference["digest"]
                })
            })
        })
}

/// Faits du jeu lus par les requêtes publiques, sans chemin ni horodatage propre à une base.
async fn seeded_facts(client: &mut UnleashClient, base: &Path) -> Value {
    let root = base.canonicalize().unwrap();
    let alpha = Some(id(ALPHA));
    let beta = Some(id(BETA));
    let projects = query(client, OperationName::ListProjects, None, json!({}))
        .await
        .result;
    let projects: Vec<Value> = projects
        .as_array()
        .unwrap()
        .iter()
        .map(|project| {
            json!({
                "project_id": project["project_id"],
                "name": project["name"],
                "description": project["description"],
                "weight": project["weight"],
                "state": project["state"],
                "revision": project["revision"],
                "rooted_inside": inside(&root, &project["primary_root_path"]),
                "repositories": project["repositories"].as_array().unwrap().iter()
                    .map(|repository| json!({
                        "repo_id": repository["repo_id"],
                        "default_branch": repository["default_branch"],
                        "inside_root": inside(&root, &repository["root_path"]),
                    })).collect::<Vec<_>>(),
                "sources": project["sources"].as_array().unwrap().iter()
                    .map(|source| json!({
                        "kind": source["kind"],
                        "label": source["label"],
                        "read_only": source["read_only"],
                        "inside_root": inside(&root, &source["path_or_uri"]),
                    })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let global_profiles = profile_facts(
        &query(
            client,
            OperationName::ListProviderProfiles,
            None,
            json!({"limit": 10}),
        )
        .await
        .result,
    );
    let alpha_profiles = profile_facts(
        &query(
            client,
            OperationName::ListProviderProfiles,
            alpha,
            json!({"limit": 10}),
        )
        .await
        .result,
    );
    let policy_global = query(client, OperationName::ReadPolicySummary, None, json!({}))
        .await
        .result;
    let policy_beta = query(client, OperationName::ReadPolicySummary, beta, json!({}))
        .await
        .result;
    let settings = query(
        client,
        OperationName::ReadSettings,
        None,
        json!({"scope_kind": "user", "scope_id": "default"}),
    )
    .await
    .result;
    let mut known = Vec::new();
    for profile in [OLLAMA, LMSTUDIO, LLAMACPP] {
        let view = query(
            client,
            OperationName::GetProviderProfile,
            None,
            json!({"profile_id": profile, "profile_version": 1}),
        )
        .await
        .result;
        known.push(json!({
            "profile_id": view["profile_id"],
            "profile_version": view["profile_version"],
            "digest": view["configuration_digest"],
        }));
    }
    let versions = settings["model_policy_versions"].as_array().unwrap();
    let references_exact_profiles = versions
        .iter()
        .all(|version| references_exact_profiles(version, &known));
    let missions_alpha = missions(
        &query(client, OperationName::GetStateSnapshot, alpha, json!({}))
            .await
            .result,
    );
    let missions_beta = missions(
        &query(client, OperationName::GetStateSnapshot, beta, json!({}))
            .await
            .result,
    );
    let draft = query(
        client,
        OperationName::GetWorkflowDraft,
        alpha,
        json!({"draft_id": WORKFLOW_DRAFT_ALPHA}),
    )
    .await
    .result;
    let validation = query(
        client,
        OperationName::GetWorkflowValidation,
        alpha,
        json!({"validation_report_id": WORKFLOW_VALIDATION_ALPHA}),
    )
    .await
    .result;
    let runs_page = query(client, OperationName::ListRuns, alpha, json!({}))
        .await
        .result;
    let run_alpha = query(
        client,
        OperationName::GetRun,
        alpha,
        json!({"run_id": RUN_ALPHA}),
    )
    .await
    .result;
    let list_items: Vec<Value> = runs_page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            json!({
                "run_id": item["run_id"],
                "mission_id": item["mission_id"],
                "state": item["state"],
                "revision": item["revision"],
                "purpose": item["purpose"],
                "has_workflow_version_id": item["workflow_version_id"]
                    .as_str()
                    .is_some_and(|id| Uuid::parse_str(id).is_ok()),
            })
        })
        .collect();
    let matches_listed_version = runs_page["items"].as_array().is_some_and(|items| {
        items.len() == 1
            && items[0]["workflow_version_id"] == run_alpha["workflow_version_id"]
            && !run_alpha["workflow_version_id"]
                .as_str()
                .unwrap_or("")
                .is_empty()
    });
    let plan_matches_run = run_alpha["plan"].as_object().is_some_and(|plan| {
        plan["workflow_version_id"] == run_alpha["workflow_version_id"]
            && plan["definition_hash"] == run_alpha["definition_hash"]
            && plan["mission_id"] == json!(MISSION_ALPHA)
            && plan["mission_revision"] == json!(1)
            && plan["scopes"]["implementation"] == json!({"scope_id": ALPHA, "scope_revision": 2})
    });
    json!({
        "projects": projects,
        "missions_alpha": missions_alpha,
        "missions_beta": missions_beta,
        "workflow_draft": {
            "project_id": draft["project_id"],
            "draft_id": draft["draft_id"],
            "revision": draft["revision"],
            "text_hash": draft["text_hash"],
            "has_text": draft["text"].as_str().is_some_and(|text| text.contains("devseed.alpha.ready")),
        },
        "workflow_validation": {
            "schema_version": validation["schema_version"],
            "project_id": validation["project_id"],
            "validation_report_id": validation["validation_report_id"],
            "draft_id": validation["draft_id"],
            "draft_revision": validation["draft_revision"],
            "draft_digest": validation["draft_digest"],
            "workflow_profile": validation["workflow_profile"],
            "status": validation["status"],
            "bounds": validation["bounds"],
            "required_capabilities": validation["required_capabilities"],
            "normalized_digest": validation["normalized_digest"],
        },
        "runs_list": {
            "project_id": runs_page["project_id"],
            "items": list_items,
            "next_cursor": runs_page["next_cursor"],
            "coverage": runs_page["coverage"],
        },
        "run_alpha": {
            "run_id": run_alpha["run_id"],
            "project_id": run_alpha["project_id"],
            "mission_id": run_alpha["mission_id"],
            "state": run_alpha["state"],
            "revision": run_alpha["revision"],
            "purpose": run_alpha["purpose"],
            "definition_hash": run_alpha["definition_hash"],
            "matches_validation_digest": run_alpha["definition_hash"] == validation["normalized_digest"],
            "has_workflow_version_id": run_alpha["workflow_version_id"]
                .as_str()
                .is_some_and(|id| Uuid::parse_str(id).is_ok()),
            "has_effective_bundle_hash": run_alpha["effective_bundle_hash"]
                .as_str()
                .is_some_and(|hash| hash.starts_with("sha256:") && hash.len() == 71),
            "matches_listed_version": matches_listed_version,
            "plan_matches_run": plan_matches_run,
        },
        "global_profiles": global_profiles,
        "alpha_profiles": alpha_profiles,
        "policy_global": {
            "global_policy": policy_fact(&policy_global["global_policy"]),
            "project_policy": policy_fact(&policy_global["project_policy"]),
            "effective_isolation_mode": policy_global["effective_isolation_mode"],
        },
        "policy_beta": {
            "project_policy": policy_fact(&policy_beta["project_policy"]),
            "effective_isolation_mode": policy_beta["effective_isolation_mode"],
        },
        "model_policies": versions.iter().map(|version| json!({
            "policy_id": version["policy_id"],
            "version": version["version"],
            "allowed_capabilities": version["allowed_capabilities"],
            "allowed_profiles": reference_facts(&version["allowed_profiles"]),
            "fallback_profiles": reference_facts(&version["fallback_profiles"]),
            "limits": version["limits"],
            "revocation": version["revocation"],
        })).collect::<Vec<_>>(),
        "references_exact_profiles": references_exact_profiles,
        "settings_revision": settings["revision"],
    })
}

async fn project_names(base: &Path, rendezvous: &Path) -> Vec<String> {
    let mut verification = open_verification(base, rendezvous).await;
    let projects = query(
        &mut verification.client,
        OperationName::ListProjects,
        None,
        json!({}),
    )
    .await
    .result;
    let mut names: Vec<String> = projects
        .as_array()
        .unwrap()
        .iter()
        .map(|project| project["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    close(verification).await;
    names
}

fn base_files(base: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(base)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().unwrap().is_file())
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    files.sort();
    files
}

fn assert_seeded_facts(facts: &Value) {
    assert_eq!(
        facts["projects"].as_array().map(Vec::len),
        Some(2),
        "{}",
        facts["projects"]
    );
    let alpha = by_id(&facts["projects"], "project_id", ALPHA);
    assert_eq!(alpha["name"], json!("devseed-alpha"));
    assert_eq!(
        alpha["description"],
        json!("Projet de développement avec dépôt Git de fixture.")
    );
    assert_eq!(alpha["weight"], json!(2));
    assert_eq!(alpha["revision"], json!(2));
    assert_eq!(alpha["rooted_inside"], json!(true));
    assert_eq!(
        alpha["repositories"],
        json!([{
            "repo_id": "alpha",
            "default_branch": "main",
            "inside_root": true,
        }])
    );
    assert_eq!(
        alpha["sources"],
        json!([{
            "kind": "directory",
            "label": "sources",
            "read_only": false,
            "inside_root": true,
        }])
    );
    let beta = by_id(&facts["projects"], "project_id", BETA);
    assert_eq!(beta["name"], json!("devseed-beta"));
    assert_eq!(
        beta["description"],
        json!("Projet de développement sans dépôt ni racine.")
    );
    assert_eq!(beta["weight"], json!(1));
    assert_eq!(beta["revision"], json!(2));
    assert_eq!(beta["rooted_inside"], json!(false));
    assert_eq!(beta["repositories"], json!([]));
    assert_eq!(beta["sources"], json!([]));
    assert_eq!(alpha["state"], beta["state"]);

    assert_eq!(
        facts["missions_alpha"],
        json!([{"mission_id": MISSION_ALPHA, "state": "active"}])
    );
    assert_eq!(
        facts["missions_beta"],
        json!([{"mission_id": MISSION_BETA, "state": "proposed"}])
    );

    assert_eq!(
        facts["global_profiles"].as_array().map(Vec::len),
        Some(3),
        "{}",
        facts["global_profiles"]
    );
    for (profile, kind, model) in [
        (OLLAMA, "ollama", "devseed-ollama"),
        (LMSTUDIO, "lmstudio", "devseed-lmstudio"),
        (LLAMACPP, "llama_cpp", "devseed-llamacpp"),
    ] {
        assert_eq!(
            by_id(&facts["global_profiles"], "profile_id", profile),
            &json!({
                "profile_id": profile,
                "profile_version": 1,
                "provider_kind": kind,
                "model": model,
                "qualification": "required",
            })
        );
    }
    assert_eq!(
        facts["alpha_profiles"].as_array().map(Vec::len),
        Some(1),
        "{}",
        facts["alpha_profiles"]
    );
    let scoped = by_id(&facts["alpha_profiles"], "profile_id", OLLAMA_ALPHA);
    assert_eq!(scoped["provider_kind"], json!("ollama"));
    assert_eq!(scoped["model"], json!("devseed-ollama-alpha"));

    assert_eq!(
        facts["policy_global"]["effective_isolation_mode"],
        json!("standard")
    );
    assert_eq!(
        facts["policy_global"]["global_policy"],
        json!({
            "scope_kind": "global",
            "scope_id": "global",
            "isolation_mode": "standard",
            "policy_version": "devseed-global-1",
            "reason": "Politique standard de la base de développement.",
            "revision": 1,
        })
    );
    assert_eq!(
        facts["policy_global"]["project_policy"]["scope_kind"],
        Value::Null
    );
    assert_eq!(
        facts["policy_beta"]["effective_isolation_mode"],
        json!("strict")
    );
    assert_eq!(
        facts["policy_beta"]["project_policy"],
        json!({
            "scope_kind": "project",
            "scope_id": BETA,
            "isolation_mode": "strict",
            "policy_version": "devseed-beta-1",
            "reason": "Politique stricte du projet de développement.",
            "revision": 1,
        })
    );

    let policies = facts["model_policies"].as_array().unwrap();
    assert_eq!(policies.len(), 1, "{}", facts["model_policies"]);
    let policy = &policies[0];
    assert_eq!(policy["policy_id"], json!("policy.standard"));
    assert_eq!(policy["version"], json!(1));
    assert_eq!(policy["allowed_capabilities"], json!(["text"]));
    let mut allowed: Vec<String> = policy["allowed_profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|reference| {
            assert_eq!(reference["profile_version"], json!(1));
            reference["profile_id"].as_str().unwrap().to_owned()
        })
        .collect();
    allowed.sort();
    assert_eq!(allowed, [OLLAMA, LMSTUDIO, LLAMACPP]);
    assert_eq!(
        policy["fallback_profiles"],
        json!([{"profile_id": LMSTUDIO, "profile_version": 1}])
    );
    assert_eq!(
        policy["limits"],
        json!({
            "max_llm_calls": 1000,
            "max_output_tokens": 100_000,
            "max_cost_microusd": 0,
            "max_duration_seconds": 3600,
        })
    );
    assert_eq!(policy["revocation"], Value::Null);
    assert_eq!(facts["references_exact_profiles"], json!(true));
    assert_eq!(facts["settings_revision"], json!(1));

    let draft = &facts["workflow_draft"];
    assert_eq!(draft["project_id"], json!(ALPHA));
    assert_eq!(draft["draft_id"], json!(WORKFLOW_DRAFT_ALPHA));
    assert_eq!(draft["revision"], json!(1));
    assert_eq!(draft["has_text"], json!(true));
    assert!(
        draft["text_hash"]
            .as_str()
            .is_some_and(|hash| hash.starts_with("sha256:") && hash.len() == 71),
        "{draft}"
    );

    let validation = &facts["workflow_validation"];
    assert_eq!(validation["schema_version"], json!(1));
    assert_eq!(validation["project_id"], json!(ALPHA));
    assert_eq!(
        validation["validation_report_id"],
        json!(WORKFLOW_VALIDATION_ALPHA)
    );
    assert_eq!(validation["draft_id"], json!(WORKFLOW_DRAFT_ALPHA));
    assert_eq!(validation["draft_revision"], json!(1));
    assert_eq!(
        validation["workflow_profile"],
        json!("unleash.workflow.v1.1")
    );
    assert_eq!(validation["status"], json!("valid"));
    assert_eq!(
        validation["bounds"],
        json!({
            "activation_upper_bound": 1,
            "max_step_activations": 1,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 0,
        })
    );
    assert_eq!(validation["required_capabilities"], json!([]));
    assert!(
        validation["normalized_digest"]
            .as_str()
            .is_some_and(|hash| hash.starts_with("sha256:") && hash.len() == 71),
        "{validation}"
    );

    assert_eq!(
        facts["runs_list"],
        json!({
            "project_id": ALPHA,
            "items": [{
                "run_id": RUN_ALPHA,
                "mission_id": MISSION_ALPHA,
                "state": "prepared",
                "revision": 1,
                "purpose": "operational",
                "has_workflow_version_id": true,
            }],
            "next_cursor": Value::Null,
            "coverage": {"status": "complete"},
        })
    );

    let run = &facts["run_alpha"];
    assert_eq!(run["run_id"], json!(RUN_ALPHA));
    assert_eq!(run["project_id"], json!(ALPHA));
    assert_eq!(run["mission_id"], json!(MISSION_ALPHA));
    assert_eq!(run["state"], json!("prepared"));
    assert_eq!(run["revision"], json!(1));
    assert_eq!(run["purpose"], json!("operational"));
    assert_eq!(run["matches_validation_digest"], json!(true));
    assert_eq!(run["has_workflow_version_id"], json!(true));
    assert_eq!(run["has_effective_bundle_hash"], json!(true));
    assert_eq!(run["matches_listed_version"], json!(true));
    assert_eq!(run["plan_matches_run"], json!(true));
}

/// Les entrées d'un répertoire ; zéro s'il n'existe pas.
fn entries(directory: &Path) -> usize {
    std::fs::read_dir(directory).map_or(0, std::iter::Iterator::count)
}

async fn project_names_of(client: &mut UnleashClient) -> Result<Vec<String>, String> {
    let projects = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: fresh(),
            query_type: OperationName::ListProjects.as_str().to_owned(),
            project_id: None,
            payload: serde_json::Map::new(),
        })
        .await
        .map_err(|error| error.to_string())?
        .result;
    let Some(projects) = projects.as_array() else {
        return Ok(Vec::new());
    };
    Ok(projects
        .iter()
        .filter_map(|project| project["name"].as_str().map(str::to_owned))
        .collect())
}

/// Garde-fou : un chemin relatif n'est jamais une racine, rien n'est créé dans le répertoire courant.
fn relative_root_is_refused(sandbox: &Sandbox, failures: &mut Vec<String>) {
    let (.., rendezvous) = sandbox.place("rdv-rel");
    let mut command = sandbox.command(Path::new("relative/base"), &rendezvous, false);
    command.current_dir(sandbox.directory.path());
    let output = command.output().expect("exécution du binaire unleash");
    let stderr = String::from_utf8_lossy(&output.stderr);
    record(
        failures,
        "chemin relatif",
        !output.status.success(),
        "l'outil a accepté un chemin relatif",
    );
    record(
        failures,
        "chemin relatif",
        stderr.contains("absolu"),
        format!("message sans motif : {stderr}"),
    );
    record(
        failures,
        "chemin relatif",
        !sandbox.directory.path().join("relative").exists(),
        "un chemin relatif a été créé dans le répertoire courant",
    );
}

/// Garde-fou : la base par défaut, ses ancêtres, ses autres orthographes et les répertoires de
/// configuration, de journaux et de caches de la plateforme ne sont jamais des cibles. Un `HOME`
/// vierge isole le scénario de tout effet d'un daemon.
fn platform_roots_are_refused(failures: &mut Vec<String>) {
    let sandbox = Sandbox::new("dev-seed-p");
    let (.., rendezvous) = sandbox.place("rdv");
    let paths = unleash_platform::PlatformPaths::resolve_for(
        unleash_platform::PlatformOsKind::current(),
        &unleash_platform::EnvSnapshot {
            home: Some(sandbox.home.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let data_name = PathBuf::from(paths.data_dir.file_name().unwrap());
    let sibling = paths.data_dir.with_file_name("autre");
    let alias_parent = unleash_testkit::local_test_dir("dev-seed-alias").unwrap();
    let dir_alias = alias_parent.path().join("sandbox-link");
    std::os::unix::fs::symlink(sandbox.directory.path(), &dir_alias).unwrap();
    let relative_data = paths
        .data_dir
        .strip_prefix(sandbox.directory.path())
        .unwrap();
    let cases = [
        (
            "ancêtre de la base par défaut",
            paths.data_dir.parent().unwrap().to_path_buf(),
            "plateforme",
        ),
        (
            "base par défaut sous une autre orthographe (..)",
            sibling.join("..").join(&data_name),
            "non canonique",
        ),
        (
            "base par défaut par lien symbolique",
            dir_alias.join(relative_data),
            "plateforme",
        ),
        (
            "répertoire de configuration",
            paths.config_dir.clone(),
            "plateforme",
        ),
        (
            "répertoire des journaux",
            paths.logs_dir.clone(),
            "plateforme",
        ),
        (
            "descendant des répertoires de caches",
            paths.cache_dir.join("dev"),
            "plateforme",
        ),
    ];
    for (family, root, expected_reason) in cases {
        for reset in [false, true] {
            let output = sandbox.dev_seed(&root, &rendezvous, reset, &[]);
            let stderr = String::from_utf8_lossy(&output.stderr);
            record(
                failures,
                family,
                !output.status.success() && stderr.contains(expected_reason),
                format!(
                    "--reset={reset} : attendu un refus contenant `{expected_reason}`, \
                     obtenu {stderr}"
                ),
            );
            record(
                failures,
                family,
                !root.exists(),
                format!("--reset={reset} : {} a été créé", root.display()),
            );
            record(
                failures,
                family,
                !sibling.exists(),
                format!("--reset={reset} : {} a été créé", sibling.display()),
            );
        }
    }
}

/// Garde-fou : la racine d'un dépôt, son dossier `.claude` et tout ce qui s'y trouve ne sont
/// jamais des cibles, avec ou sans `--reset`.
fn repository_roots_are_refused(sandbox: &Sandbox, failures: &mut Vec<String>) {
    let (.., rendezvous) = sandbox.place("rdv-repo");
    let repository = sandbox.directory.path().join("repository");
    std::fs::create_dir_all(repository.join(".git")).unwrap();
    std::fs::create_dir_all(repository.join(".claude")).unwrap();
    std::fs::write(repository.join("Cargo.toml"), "[workspace]\n").unwrap();
    for reset in [false, true] {
        let output = sandbox.dev_seed(&repository, &rendezvous, reset, &[]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        record(
            failures,
            "racine du dépôt",
            !output.status.success() && stderr.contains(".claude"),
            format!(
                "--reset={reset} : attendu un refus nommant le dépôt ou `.claude`, obtenu {stderr}"
            ),
        );
        record(
            failures,
            "racine du dépôt",
            entries(&repository) == 3 && repository.join("Cargo.toml").is_file(),
            format!("--reset={reset} : le contenu du dépôt a changé"),
        );
    }
    let under = repository.join(".claude").join("dev");
    let output = sandbox.dev_seed(&under, &rendezvous, false, &[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    record(
        failures,
        "sous .claude",
        !output.status.success() && stderr.contains(".claude"),
        format!("attendu un refus nommant `.claude`, obtenu {stderr}"),
    );
    record(
        failures,
        "sous .claude",
        entries(&repository.join(".claude")) == 0,
        "l'outil a écrit sous `.claude`",
    );
}

/// Condition de revue : un daemon en cours sur le rendez-vous visé — ni `--reset` ni un amorçage
/// ne touchent sa base ; l'outil refuse avant toute destruction et dit comment s'y prendre.
async fn daemon_live_is_refused(sandbox: &Sandbox, failures: &mut Vec<String>) {
    let (base, rendezvous) = sandbox.place("live");
    let output = sandbox.dev_seed(&base, &rendezvous, false, &[]);
    let seeded = output.status.success();
    record(
        failures,
        "daemon en cours",
        seeded,
        format!(
            "amorçage préalable : {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    if !seeded {
        return;
    }
    let marker = base.join(MARKER);
    let marker_before = std::fs::read_to_string(&marker).unwrap_or_default();
    let mut verification = open_verification(&base, &rendezvous).await;
    for reset in [false, true] {
        let output = sandbox.dev_seed(&base, &rendezvous, reset, &[]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        record(
            failures,
            "daemon en cours",
            !output.status.success(),
            format!("--reset={reset} : l'outil a réussi sur un rendez-vous occupé"),
        );
        record(
            failures,
            "daemon en cours",
            stderr.contains("daemon") && stderr.contains(&rendezvous.display().to_string()),
            format!(
                "--reset={reset} : attendu un refus nommant le daemon et le rendez-vous {}, \
                 obtenu {stderr}",
                rendezvous.display()
            ),
        );
        let marker_now = std::fs::read_to_string(&marker).unwrap_or_default();
        record(
            failures,
            "daemon en cours",
            marker_now == marker_before,
            format!("--reset={reset} : le marqueur a changé ou disparu"),
        );
        let names = project_names_of(&mut verification.client).await;
        record(
            failures,
            "daemon en cours",
            names.as_ref().is_ok_and(|names| names.len() == 2),
            format!("--reset={reset} : le daemon en cours ne relit plus le jeu ({names:?})"),
        );
    }
    if let Err(error) = stop(verification).await {
        record(failures, "daemon en cours", false, error);
    }
}

/// Condition de revue : un pas refusé par le daemon est rapporté — pas, opération, commande — et
/// ne laisse aucun daemon derrière l'outil. Le projet du premier pas existe déjà, posé par le
/// daemon lui-même ; le marqueur vient d'une base amorcée par le même jeu.
async fn refused_step_leaves_no_daemon(sandbox: &Sandbox, failures: &mut Vec<String>) {
    let (donor, donor_rendezvous) = sandbox.place("donor");
    let output = sandbox.dev_seed(&donor, &donor_rendezvous, false, &[]);
    let seeded = output.status.success();
    record(
        failures,
        "pas refusé",
        seeded,
        format!(
            "amorçage du donneur : {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    if !seeded {
        return;
    }
    let (base, rendezvous) = sandbox.place("stepn");
    std::fs::create_dir_all(base.join("dev-seed")).unwrap();
    std::fs::copy(donor.join(MARKER), base.join(MARKER)).unwrap();
    let mut verification = open_verification(&base, &rendezvous).await;
    let project = id(ALPHA);
    let generation = verification.client.hello().authority_generation;
    let created = verification
        .client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: fresh(),
            command_id: CommandId::from_uuid(fresh().as_uuid()),
            authority_generation: generation,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: project.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: OperationName::CreateProject.as_str().to_owned(),
            payload: serde_json::from_value(json!({"name": "occupé", "weight": 1})).unwrap(),
        })
        .await;
    record(
        failures,
        "pas refusé",
        created.is_ok(),
        format!("CreateProject préparatoire : {created:?}"),
    );
    close(verification).await;
    let output = sandbox.dev_seed(&base, &rendezvous, false, &[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    record(
        failures,
        "pas refusé",
        !output.status.success(),
        "l'outil a réussi alors que son premier pas devait être refusé",
    );
    let report = serde_json::from_str::<Value>(&stderr);
    record(
        failures,
        "pas refusé",
        report.as_ref().is_ok_and(|report| {
            report["step"] == json!("project.alpha.create")
                && report["operation"] == json!("CreateProject")
                && report["command_id"] == json!("0de5eed0-0000-4000-8000-000000001002")
        }),
        format!("rapport d'échec sans le pas refusé : {stderr}"),
    );
    record(
        failures,
        "pas refusé",
        !daemon_answers(&rendezvous).await,
        "un unleashd survit à un pas refusé",
    );
    record(
        failures,
        "pas refusé",
        daemons_on(&rendezvous) == 0,
        "un unleashd reste lancé sur le rendez-vous",
    );
    if let Err(error) = stop_daemon_on(&rendezvous).await {
        record(failures, "pas refusé", false, error);
    }
}

/// Condition de revue : le marqueur porte l'empreinte canonique du plan ; une base posée par un
/// autre plan n'est pas rejouée en silence — refus, remédiation `--reset`, rien touché.
fn stale_plan_is_refused(sandbox: &Sandbox, failures: &mut Vec<String>) {
    let (base, rendezvous) = sandbox.place("stale");
    let output = sandbox.dev_seed(&base, &rendezvous, false, &[]);
    let report = serde_json::from_slice::<Value>(&output.stdout);
    record(
        failures,
        "marqueur",
        report
            .as_ref()
            .is_ok_and(|report| report["mode"] == json!("seeded")),
        format!(
            "amorçage préalable : {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    if !output.status.success() {
        return;
    }
    let marker = base.join(MARKER);
    let text = std::fs::read_to_string(&marker).unwrap_or_default();
    let mut document: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let plan = document["plan"].as_str().unwrap_or("");
    record(
        failures,
        "marqueur",
        document["dataset"] == json!(DATASET),
        format!(
            "le marqueur nomme {} au lieu de {DATASET}",
            document["dataset"]
        ),
    );
    record(
        failures,
        "marqueur",
        plan.starts_with("sha256:") && plan.len() == 71,
        format!("le marqueur ne porte pas l'empreinte du plan : {text}"),
    );
    document["plan"] = json!(format!("sha256:{}", "0".repeat(64)));
    let altered = format!("{document}\n");
    std::fs::write(&marker, &altered).unwrap();
    let before = base_files(&base);
    let output = sandbox.dev_seed(&base, &rendezvous, false, &[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    record(
        failures,
        "autre plan",
        !output.status.success(),
        "l'outil a rejoué en silence une base posée par un autre plan",
    );
    record(
        failures,
        "autre plan",
        stderr.contains("--reset") && stderr.contains("plan"),
        format!("message sans remédiation : {stderr}"),
    );
    record(
        failures,
        "autre plan",
        base_files(&base) == before,
        "un refus d'un autre plan a modifié la base",
    );
    record(
        failures,
        "autre plan",
        std::fs::read_to_string(&marker).unwrap_or_default() == altered,
        "un refus d'un autre plan a modifié le marqueur",
    );
    let reset = sandbox.dev_seed(&base, &rendezvous, true, &[]);
    record(
        failures,
        "autre plan, --reset",
        reset.status.success(),
        format!(
            "recréation refusée : {}",
            String::from_utf8_lossy(&reset.stderr)
        ),
    );
    record(
        failures,
        "autre plan, --reset",
        std::fs::read_to_string(&marker).unwrap_or_default() == text,
        "--reset n'a pas reposé le marqueur du plan courant",
    );
}

/// Condition de revue : un signal reçu par la seule CLI — `SIGTERM`, `SIGINT`, `SIGHUP` — arrête
/// le daemon possédé. L'outil est tenu à l'étape de la fixture, son daemon vivant, par un `git`
/// qui attend le témoin.
async fn interrupted_cli_leaves_no_daemon(sandbox: &Sandbox, failures: &mut Vec<String>) {
    for signal in ["TERM", "INT", "HUP"] {
        let context = format!("SIG{signal}");
        let (base, rendezvous) = sandbox.place(&format!("sig-{signal}").to_lowercase());
        let (wrapper, hold) = GitHold::install(sandbox, signal);
        let path = format!(
            "{}:{}",
            wrapper.display(),
            std::env::var_os("PATH")
                .unwrap_or_default()
                .to_string_lossy()
        );
        let mut command = sandbox.command(&base, &rendezvous, false);
        command.env("PATH", path).args(["--timeout-ms", "5000"]);
        let spawned = spawn(command);
        let entered = hold.wait_entered(Duration::from_secs(30)).await;
        let alive = daemon_answers(&rendezvous).await;
        record(
            failures,
            &context,
            entered,
            "l'outil n'a jamais atteint la fixture (délai de trente secondes)",
        );
        record(
            failures,
            &context,
            alive,
            "précondition non tenue : aucun daemon vivant quand l'outil est tenu à la fixture",
        );
        if entered {
            let signalled = spawned.signal(signal);
            record(failures, &context, signalled, "le signal n'est pas parti");
        } else {
            let _ = spawned.signal("KILL");
        }
        hold.release();
        let output = spawned.finish().await;
        let stderr = String::from_utf8_lossy(&output.stderr);
        record(
            failures,
            &context,
            !output.status.success(),
            "l'outil a terminé son amorçage malgré le signal",
        );
        record(
            failures,
            &context,
            stderr.contains(&context),
            format!("sortie sans motif d'interruption : {stderr}"),
        );
        record(
            failures,
            &context,
            !daemon_answers(&rendezvous).await,
            "un unleashd survit à la CLI",
        );
        record(
            failures,
            &context,
            daemons_on(&rendezvous) == 0,
            "un unleashd reste lancé sur le rendez-vous",
        );
        if let Err(error) = stop_daemon_on(&rendezvous).await {
            record(failures, &context, false, error);
        }
    }
}

/// Condition de revue : `SIGKILL` ne s'intercepte pas. À la course suivante, l'outil détecte le
/// daemon qui répond sur le rendez-vous visé, le dit et le laisse vivre : il ne le tue pas
/// lui-même.
async fn killed_cli_is_detected_on_the_next_run(sandbox: &Sandbox, failures: &mut Vec<String>) {
    let context = "SIGKILL";
    let (base, rendezvous) = sandbox.place("sig-kill");
    let (wrapper, hold) = GitHold::install(sandbox, "KILL");
    let path = format!(
        "{}:{}",
        wrapper.display(),
        std::env::var_os("PATH")
            .unwrap_or_default()
            .to_string_lossy()
    );
    let mut command = sandbox.command(&base, &rendezvous, false);
    command.env("PATH", path).args(["--timeout-ms", "5000"]);
    let spawned = spawn(command);
    let entered = hold.wait_entered(Duration::from_secs(30)).await;
    let orphan = entered && daemon_answers(&rendezvous).await;
    record(
        failures,
        context,
        entered,
        "l'outil n'a jamais atteint la fixture (délai de trente secondes)",
    );
    record(
        failures,
        context,
        orphan,
        "précondition non tenue : aucun daemon vivant quand l'outil est tenu à la fixture",
    );
    let _ = spawned.signal("KILL");
    let _ = spawned.finish().await;
    hold.release();
    if !orphan {
        return;
    }
    let output = sandbox.dev_seed(&base, &rendezvous, false, &[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    record(
        failures,
        context,
        !output.status.success(),
        "la course suivante a amorcé sous un daemon orphelin",
    );
    record(
        failures,
        context,
        stderr.contains("daemon") && stderr.contains(&rendezvous.display().to_string()),
        format!(
            "attendu un refus nommant le daemon et le rendez-vous {}, obtenu {stderr}",
            rendezvous.display()
        ),
    );
    record(
        failures,
        context,
        daemon_answers(&rendezvous).await,
        "l'outil a tué le daemon qu'il ne possédait plus",
    );
    if let Err(error) = stop_daemon_on(&rendezvous).await {
        record(failures, context, false, error);
    }
}

// ADR-23 — Deux amorçages donnent le même état, lisible par les requêtes publiques ; un rejeu
// sur la même racine rend les mêmes reçus sans effet. Conditions de revue : le marqueur porte
// l'empreinte du plan ; un signal reçu par la seule CLI, ou sa mort brutale, ne laissent rien
// derrière elles. Chaque scénario enregistre ses écarts : tous sont observés en un passage.
#[tokio::test]
#[ignore = "fournir UNLEASH_TEST_CLI_BIN construit depuis le même arbre que unleashd"]
async fn dev_seed_reproduces_one_deterministic_dataset_through_public_operations() {
    let sandbox = Sandbox::new("dev-seed-a");
    let (base_a, rendezvous_a) = sandbox.place("a");
    let (base_b, rendezvous_b) = sandbox.place("b");

    let first = sandbox.dev_seed(&base_a, &rendezvous_a, false, &[]);
    let report_a = success_json(&first, "premier amorçage");
    let second = sandbox.dev_seed(&base_b, &rendezvous_b, false, &[]);
    let report_b = success_json(&second, "second amorçage");
    assert_eq!(report_a["dataset"], json!(DATASET));
    assert_eq!(report_a["mode"], json!("seeded"));
    assert_eq!(report_a["data_root"], json!(base_a.canonicalize().unwrap()));
    assert_eq!(report_a["steps"].as_array().map(Vec::len), Some(STEPS));
    assert_eq!(report_a["applied"].as_array().map(Vec::len), Some(STEPS));
    assert_eq!(report_a["replayed"], json!([]));
    assert_eq!(
        without_receipt_ids(&report_a),
        without_receipt_ids(&report_b),
        "deux amorçages donnent le même état"
    );
    assert_eq!(
        report_a["fixture"]["commit"], report_b["fixture"]["commit"],
        "le dépôt de fixture est reproductible"
    );
    let commit = report_a["fixture"]["commit"]
        .as_str()
        .expect("commit du dépôt de fixture");
    assert_eq!(commit.len(), 40, "{commit}");

    let mut verification = open_verification(&base_a, &rendezvous_a).await;
    let facts_a = seeded_facts(&mut verification.client, &base_a).await;
    close(verification).await;
    assert_seeded_facts(&facts_a);

    let mut verification = open_verification(&base_b, &rendezvous_b).await;
    let facts_b = seeded_facts(&mut verification.client, &base_b).await;
    close(verification).await;
    assert_eq!(facts_a, facts_b, "deux bases amorcées portent le même état");

    let replay = success_json(
        &sandbox.dev_seed(&base_a, &rendezvous_a, false, &[]),
        "rejeu",
    );
    assert_eq!(replay["mode"], json!("replayed"));
    assert_eq!(replay["applied"], json!([]));
    assert_eq!(replay["replayed"].as_array().map(Vec::len), Some(STEPS));
    assert_eq!(
        replay["steps"], report_a["steps"],
        "le rejeu rend les reçus enregistrés"
    );

    let mut verification = open_verification(&base_a, &rendezvous_a).await;
    let facts_again = seeded_facts(&mut verification.client, &base_a).await;
    close(verification).await;
    assert_eq!(facts_again, facts_a, "le rejeu ne change aucun fait");

    let mut failures = Vec::new();
    stale_plan_is_refused(&sandbox, &mut failures);
    interrupted_cli_leaves_no_daemon(&sandbox, &mut failures).await;
    killed_cli_is_detected_on_the_next_run(&sandbox, &mut failures).await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// ADR-23 — Jamais d'écriture sur une racine non vide sans `--reset` ; jamais sur une racine
// étrangère ; la base utilisateur par défaut n'est jamais une cible ; `--reset` recrée la base
// désignée. Les attentes portent sur des littéraux : aucun fait n'est déduit de l'outil.
// Conditions de revue : garde-fous de racine (chemin relatif, emplacements de la plateforme,
// dépôt et `.claude`), refus sous daemon en cours, pas refusé sans daemon résiduel. Chaque
// scénario enregistre ses écarts : tous sont observés en un passage.
#[tokio::test]
#[ignore = "fournir UNLEASH_TEST_CLI_BIN construit depuis le même arbre que unleashd"]
async fn dev_seed_never_writes_a_foreign_root_and_recreates_only_on_explicit_reset() {
    let sandbox = Sandbox::new("dev-seed-b");

    // 1. Répertoire étranger : refusé avec ou sans `--reset`, contenu intact.
    let foreign = sandbox.directory.path().join("foreign");
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(foreign.join("notes.txt"), "donnée utilisateur").unwrap();
    let (.., rendezvous) = sandbox.place("rdv");
    let stderr = refusal(
        &sandbox.dev_seed(&foreign, &rendezvous, false, &[]),
        "répertoire étranger",
    );
    assert!(stderr.contains("non vide"), "{stderr}");
    let stderr = refusal(
        &sandbox.dev_seed(&foreign, &rendezvous, true, &[]),
        "répertoire étranger avec --reset",
    );
    assert!(stderr.contains("étranger"), "{stderr}");
    assert_eq!(
        std::fs::read(foreign.join("notes.txt")).unwrap(),
        "donnée utilisateur".as_bytes()
    );
    assert_eq!(
        std::fs::read_dir(&foreign).unwrap().count(),
        1,
        "aucun fichier ne s'ajoute au répertoire refusé"
    );

    // 2. Base Unleash sans marqueur d'amorçage : elle ressemble à une base utilisateur.
    let (base, rendezvous) = sandbox.place("base");
    let seeded = success_json(
        &sandbox.dev_seed(&base, &rendezvous, false, &[]),
        "amorçage",
    );
    let mut verification = open_verification(&base, &rendezvous).await;
    let project = id(EXTRA_PROJECT);
    let generation = verification.client.hello().authority_generation;
    verification
        .client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: fresh(),
            command_id: CommandId::from_uuid(fresh().as_uuid()),
            authority_generation: generation,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: project.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: OperationName::CreateProject.as_str().to_owned(),
            payload: serde_json::from_value(json!({"name": "extra", "weight": 1})).unwrap(),
        })
        .await
        .expect("CreateProject");
    close(verification).await;
    assert_eq!(
        project_names(&base, &rendezvous).await,
        [
            "devseed-alpha".to_owned(),
            "devseed-beta".to_owned(),
            "extra".to_owned(),
        ]
    );
    let marker = base.join(MARKER);
    let marker_text = std::fs::read_to_string(&marker).unwrap();
    std::fs::remove_file(&marker).unwrap();
    let before = base_files(&base);
    assert!(
        before
            .iter()
            .any(|(name, _)| name == "unleash-authority.db"),
        "la base amorcée contient la base SQLite : {before:?}"
    );
    let stderr = refusal(
        &sandbox.dev_seed(&base, &rendezvous, false, &[]),
        "base non vide sans --reset",
    );
    assert!(stderr.contains("non vide"), "{stderr}");
    assert!(!marker.exists(), "aucun marqueur ne se pose sur un refus");
    assert_eq!(base_files(&base), before, "un refus ne modifie pas la base");

    // 3. La base utilisateur par défaut de la plateforme n'est jamais une cible.
    let xdg_data = sandbox.directory.path().join("xdg-data");
    let default_base = unleash_platform::PlatformPaths::resolve_for(
        unleash_platform::PlatformOsKind::current(),
        &unleash_platform::EnvSnapshot {
            home: Some(sandbox.home.clone()),
            xdg_data_home: Some(xdg_data.to_string_lossy().into_owned()),
            ..Default::default()
        },
    )
    .unwrap()
    .data_dir;
    let stderr = refusal(
        &sandbox.dev_seed(
            &default_base,
            &rendezvous,
            true,
            &[(
                "XDG_DATA_HOME",
                xdg_data.to_str().expect("chemin du bac XDG"),
            )],
        ),
        "base utilisateur par défaut",
    );
    assert!(stderr.contains("base utilisateur"), "{stderr}");
    assert!(
        !default_base.exists(),
        "rien n'est créé à l'emplacement refusé"
    );

    // 4. `--reset` recrée la base désignée : le projet ajouté disparaît, le jeu revient à
    //    l'identique, dépôt de fixture compris.
    let reset = success_json(&sandbox.dev_seed(&base, &rendezvous, true, &[]), "--reset");
    assert_eq!(reset["mode"], json!("seeded"));
    assert_eq!(
        reset["fixture"]["commit"], seeded["fixture"]["commit"],
        "le dépôt de fixture est recréé à l'identique"
    );
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), marker_text);
    assert_eq!(
        project_names(&base, &rendezvous).await,
        ["devseed-alpha".to_owned(), "devseed-beta".to_owned()]
    );

    let mut failures = Vec::new();
    relative_root_is_refused(&sandbox, &mut failures);
    platform_roots_are_refused(&mut failures);
    repository_roots_are_refused(&sandbox, &mut failures);
    daemon_live_is_refused(&sandbox, &mut failures).await;
    refused_step_leaves_no_daemon(&sandbox, &mut failures).await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// ADR-23 — Les opérations publiques de workflow et de run sont exposées : `unleash dev seed` pose
// un brouillon validé, une version publiée et un run opérationnel prêt à démarrer (`prepared`),
// tous relus via l'IPC public et vérifiés démarrables par `StartRun`.
#[tokio::test]
async fn dev_seed_carries_published_workflow_and_prepared_run_ready_to_start() {
    let sandbox = Sandbox::new("dev-seed-run");
    let (base, rendezvous) = sandbox.place("seeded");
    std::fs::create_dir_all(&base).unwrap();
    let mut verification = open_verification(&base, &rendezvous).await;
    let report = unleash_cli::dev_seed::seed_connected(&mut verification.client, &base)
        .await
        .expect("le jeu dev seed doit poser le workflow publié et le run préparé");
    assert_eq!(report["mode"], json!("seeded"));
    assert_eq!(report["steps"].as_array().map(Vec::len), Some(STEPS));

    let facts = seeded_facts(&mut verification.client, &base).await;
    assert_seeded_facts(&facts);

    let alpha = id(ALPHA);
    let run_id = Uuid::parse_str(RUN_ALPHA).unwrap();
    let run_before = query(
        &mut verification.client,
        OperationName::GetRun,
        Some(alpha),
        json!({"run_id": RUN_ALPHA}),
    )
    .await
    .result;
    assert_eq!(run_before["state"], json!("prepared"));

    let generation = verification.client.hello().authority_generation;
    let start = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: fresh(),
        command_id: CommandId::from_uuid(fresh().as_uuid()),
        authority_generation: generation,
        actor_ref: None,
        project_id: Some(alpha),
        aggregate_id: run_id,
        expected_revision: Revision::new(1),
        command_type: OperationName::StartRun.as_str().to_owned(),
        payload: serde_json::Map::new(),
    };
    let started = verification
        .client
        .send_command(&start)
        .await
        .expect("StartRun démarre le run préparé par dev seed");
    assert_eq!(started.state, ReceiptState::Completed);
    assert_eq!(started.new_revision, Revision::new(2));

    let run_after = query(
        &mut verification.client,
        OperationName::GetRun,
        Some(alpha),
        json!({"run_id": RUN_ALPHA}),
    )
    .await
    .result;
    assert_eq!(run_after["state"], json!("failed"));
    assert_eq!(run_after["revision"], json!(2));
    assert_eq!(
        run_after["workflow_version_id"],
        run_before["workflow_version_id"]
    );
    close(verification).await;
}
