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

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, OperationName, ProtocolVersion, QueryEnvelope,
    QueryResponse, ReceiptState,
};
use unleash_testkit::{OwnedChild, local_test_dir};
use uuid::Uuid;

const DATASET: &str = "unleash-dev-seed-v1";
const STEPS: usize = 13;
const ALPHA: &str = "0de5eed0-0000-4000-8000-000000000001";
const BETA: &str = "0de5eed0-0000-4000-8000-000000000002";
const MISSION_ALPHA: &str = "0de5eed0-0000-4000-8000-000000000003";
const MISSION_BETA: &str = "0de5eed0-0000-4000-8000-000000000004";
const OLLAMA: &str = "0de5eed0-0000-4000-8000-000000000011";
const LMSTUDIO: &str = "0de5eed0-0000-4000-8000-000000000012";
const LLAMACPP: &str = "0de5eed0-0000-4000-8000-000000000013";
const OLLAMA_ALPHA: &str = "0de5eed0-0000-4000-8000-000000000014";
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
    fn dev_seed(
        &self,
        base: &Path,
        rendezvous: &Path,
        reset: bool,
        extra_env: &[(&str, &str)],
    ) -> Output {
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
        for (key, value) in extra_env {
            command.env(key, value);
        }
        command.output().expect("exécution du binaire unleash")
    }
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
                let model_policy = step["step"] == json!("policy.model");
                let reference = step["result_ref"].as_str().map(str::to_owned);
                let fields = step.as_object_mut().unwrap();
                fields.remove("receipt_id");
                if model_policy {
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

async fn close(verification: Verification) {
    let Verification {
        mut client,
        mut daemon,
    } = verification;
    let status = query(&mut client, OperationName::GetDaemonStatus, None, json!({})).await;
    let revision = status.result["revision"]
        .as_u64()
        .expect("révision du daemon");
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
        .expect("StopDaemon");
    assert_eq!(receipt.state, ReceiptState::Accepted);
    let exit = tokio::task::spawn_blocking(move || daemon.wait());
    let status = tokio::time::timeout(Duration::from_secs(20), exit)
        .await
        .expect("arrêt du daemon")
        .expect("tâche d'attente")
        .expect("sortie du daemon");
    assert!(
        status.success(),
        "unleashd doit sortir proprement : {status}"
    );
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
    json!({
        "projects": projects,
        "missions_alpha": missions_alpha,
        "missions_beta": missions_beta,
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
}

// ADR-23 — Deux amorçages donnent le même état, lisible par les requêtes publiques ; un rejeu
// sur la même racine rend les mêmes reçus sans effet.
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
}

// ADR-23 — Jamais d'écriture sur une racine non vide sans `--reset` ; jamais sur une racine
// étrangère ; la base utilisateur par défaut n'est jamais une cible ; `--reset` recrée la base
// désignée. Les attentes portent sur des littéraux : aucun fait n'est déduit de l'outil.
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
}

// ADR-23 — Le daemon de cette révision n'expose aucune publication de workflow par une opération
// publique : le jeu d'amorçage ne peut donc comporter aucun run. Ce témoin force à l'ajouter le
// jour où l'opération devient publique.
#[tokio::test]
async fn dev_seed_carries_no_run_until_workflow_publication_becomes_a_public_operation() {
    let rendezvous = local_test_dir("dev-seed-c").unwrap();
    std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("dev-seed-d").unwrap();
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rendezvous.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon attendu");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "dev-seed-witness",
    ))
    .await
    .unwrap();
    let generation = client.hello().authority_generation;
    let error = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: fresh(),
            command_id: CommandId::from_uuid(fresh().as_uuid()),
            authority_generation: generation,
            actor_ref: None,
            project_id: None,
            aggregate_id: fresh().as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: OperationName::PublishWorkflowVersion.as_str().to_owned(),
            payload: serde_json::Map::new(),
        })
        .await
        .expect_err("PublishWorkflowVersion n'est pas une opération publique");
    assert!(
        matches!(&error, ClientError::Remote(refusal)
            if refusal.code == ErrorCode::InvalidArgument
                && refusal.message.contains("non supporté")),
        "PublishWorkflowVersion est devenu une opération publique : ajouter le workflow et le \
         run prêt à démarrer au jeu de `unleash dev seed` ({error})"
    );
    drop(client);
    handle
        .shutdown_graceful("contrat d'amorçage")
        .await
        .unwrap();
}
