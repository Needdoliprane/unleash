// SPDX-License-Identifier: Apache-2.0
//! `unleash worker mission` : superviseur d'un Pod `worker-v2*` lancé par AI-Guard (`OPUS-027`, `ADR-25`).
//!
//! Dérive la configuration stricte `WorkerBootstrapConfigV2` depuis les variables d'environnement
//! injectées par AI-Guard avant tout effet de bord, supervise un `unleashd` éphémère sur UDS privé
//! `0700`, puis exécute le pipeline `initial` ou `resume` avant un arrêt gracieux du daemon.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use clap::Args;
use serde_json::Value;
use unleash_aifm_bootstrap::{
    BootstrapOptions, ReviewRunOptions, SCHEMA_BOOTSTRAP_CONFIG_V2, WorkerBootstrapConfig,
    WorkerBootstrapConfigV2, WorkerEventKind, WorkerResumeOptions, WorkerStepDecision,
    WorkerStepOutput, WorkerV2RunOptions, run_worker_resume_with_options,
    run_worker_v2_with_options, validate_worker_step_completion_state,
};
use unleash_platform::assert_not_under_claude;
use uuid::Uuid;

use crate::{CliError, persistent_ui, worker_bootstrap};

/// Mode d'exécution d'une mission éphémère AI-Guard (`AIGUARD_EXECUTION_MODE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissionMode {
    /// Pod 1 : démarrage initial (`bootstrap` -> `claim-start` -> exécution locale -> clôture).
    Initial,
    /// Pod 2 : reprise après approbation/refus `C15` (`resume-context` -> Tool Proxy au plus une fois).
    Resume,
}

/// Configuration complète dérivée du contrat d'environnement `AIGUARD_*`.
#[derive(Debug)]
pub struct MissionLaunch {
    /// Mode de mission (`initial` ou `resume`).
    pub mode: MissionMode,
    /// Configuration stricte `unleash.aifm-bootstrap-config.v2` prête pour `unleash-aifm-bootstrap`.
    pub cfg: WorkerBootstrapConfigV2,
}

/// Options CLI de `unleash worker mission` (surcharges réservées aux tests et au diagnostic local).
#[derive(Debug, Clone, Default, Args)]
pub struct WorkerMissionArgs {
    /// Répertoire racine d'état confiné (défaut : `/workspace/.unleash-mission`).
    #[arg(long, hide = true)]
    pub state_dir: Option<PathBuf>,
    /// Chemin explicite du binaire `unleashd` (défaut : `UNLEASH_DAEMON_BIN` ou binaire frère).
    #[arg(long, hide = true)]
    pub daemon_bin: Option<PathBuf>,
}

type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

fn req(get: Lookup<'_>, name: &str) -> Result<String, CliError> {
    get(name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            CliError::InvalidArgument(format!(
                "{name} absent : contrat de lancement AI-Guard incomplet (OPUS-027)"
            ))
        })
}

fn req_uuid(get: Lookup<'_>, name: &str) -> Result<Uuid, CliError> {
    Uuid::parse_str(&req(get, name)?)
        .ok()
        .filter(|u| !u.is_nil())
        .ok_or_else(|| CliError::InvalidArgument(format!("{name} invalide (UUID non nul attendu)")))
}

/// Construit et valide la configuration de mission v2 depuis le contrat d'environnement `AIGUARD_*`.
///
/// # Errors
/// Retourne [`CliError::InvalidArgument`] (code de sortie `2`) dès qu'une variable obligatoire
/// manque ou viole le format fermé attendu, avant tout effet filesystem ou réseau.
pub fn launch_from_env(get: Lookup<'_>, state_root: &Path) -> Result<MissionLaunch, CliError> {
    let mode = match req(get, "AIGUARD_EXECUTION_MODE")?.as_str() {
        "initial" => MissionMode::Initial,
        "resume" => MissionMode::Resume,
        _ => {
            return Err(CliError::InvalidArgument(String::from(
                "AIGUARD_EXECUTION_MODE invalide (initial|resume)",
            )));
        }
    };
    let mission_id = req_uuid(get, "AIGUARD_MISSION_ID")?;
    let attempt_id = req_uuid(get, "AIGUARD_ATTEMPT_ID")?;
    let base_url = req(get, "AIGUARD_C12_BASE_URL")?;
    if !base_url.strip_prefix("https://").is_some_and(|rest| {
        !rest.is_empty() && !rest.contains('/') && !rest.chars().any(char::is_whitespace)
    }) {
        return Err(CliError::InvalidArgument(String::from(
            "AIGUARD_C12_BASE_URL doit être une origine https://hôte:port",
        )));
    }
    let egress = match req(get, "AIGUARD_WORKER_EGRESS_MODE")?.as_str() {
        "c12-only" => "c12_only",
        "c12-and-web-permits" => "connect_permits",
        _ => {
            return Err(CliError::InvalidArgument(String::from(
                "AIGUARD_WORKER_EGRESS_MODE inconnu",
            )));
        }
    };
    let deadline: u64 = req(get, "AIGUARD_ACTIVE_DEADLINE_SECONDS")?
        .parse()
        .ok()
        .filter(|&secs| secs > 0)
        .ok_or_else(|| {
            CliError::InvalidArgument(String::from("AIGUARD_ACTIVE_DEADLINE_SECONDS invalide"))
        })?;
    let checkpoint_digest = match mode {
        MissionMode::Resume => Some(req(get, "AIGUARD_CHECKPOINT_SHA256")?),
        MissionMode::Initial => None,
    };
    let unleash_revision = get("UNLEASH_GIT_REVISION")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    let cfg = WorkerBootstrapConfigV2 {
        schema_version: SCHEMA_BOOTSTRAP_CONFIG_V2.to_owned(),
        allowed_bootstrap_origins: vec![base_url.clone()],
        base_url,
        server_ca_pem_path: req(get, "AIGUARD_WORKER_MTLS_CA_PATH")?.into(),
        client_cert_pem_path: req(get, "AIGUARD_WORKER_MTLS_CERT_PATH")?.into(),
        client_key_pem_path: req(get, "AIGUARD_WORKER_MTLS_KEY_PATH")?.into(),
        bearer_token_path: Some(req(get, "AIGUARD_BEARER_TOKEN_PATH")?.into()),
        expected_installation_id: req_uuid(get, "AIGUARD_INSTALLATION_ID")?,
        expected_policy_digest: req(get, "AIGUARD_POLICY_DIGEST")?,
        expected_image_digest: req(get, "AIGUARD_IMAGE_DIGEST")?,
        unleash_revision,
        mission_id,
        attempt_id,
        rendezvous_dir: PathBuf::new(), // fixé par le superviseur depuis --ready-json
        data_root: state_root.join("data"),
        state_file_path: Some(state_root.join("worker-state.json")),
        min_free_bytes: None,
        run_observe_timeout_ms: Some(
            deadline
                .saturating_sub(60)
                .saturating_mul(1_000)
                .clamp(10, 600_000),
        ),
        allow_external: true, // plafond local ; le manifeste C12 arbitre (D1)
        model_policy: None,
        egress_profile: Some(egress.to_owned()),
        tool_proxy_url: None,
        account_ref: None,
        tenant_id: Some(req_uuid(get, "AIGUARD_TENANT_ID")?),
        generation: None,
        pod_uid: Some(req(get, "AIGUARD_POD_UID")?),
        checkpoint_digest,
        data_workspace_id: None, // repli env AIGUARD_DATA_WORKSPACE_* (workspace_scope.rs)
        data_workspace_slug: None,
        allow_public_workspace_read: None,
        public_workspace_id: None,
    };
    Ok(MissionLaunch { mode, cfg })
}

fn spawn_mission_daemon(
    args: &WorkerMissionArgs,
    state: &Path,
    data_dir: &Path,
    rdv: &Path,
) -> Result<tokio::process::Child, CliError> {
    let daemon_bin = match (&args.daemon_bin, std::env::var_os("UNLEASH_DAEMON_BIN")) {
        (Some(p), _) => p.clone(),
        (None, Some(p)) => PathBuf::from(p),
        (None, None) => persistent_ui::sibling_daemon_bin()?,
    };
    tokio::process::Command::new(&daemon_bin)
        .arg("--data-root")
        .arg(data_dir)
        .arg("--rendezvous-dir")
        .arg(rdv)
        .args(["--foreground", "--ready-json", "--verify-integrity-on-boot"])
        .env("HOME", state.join("home"))
        .env("XDG_CONFIG_HOME", state.join("config"))
        .env("XDG_STATE_HOME", state.join("state"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| {
            CliError::InvalidArgument(format!("démarrage de unleashd impossible : {err}"))
        })
}

/// Supervise un daemon `unleashd` confiné et exécute la mission AI-Guard (`initial` ou `resume`).
///
/// # Errors
/// Retourne [`CliError::InvalidArgument`] si le contrat `AIGUARD_*` est incomplet, si `--socket`
/// est fourni, si le répertoire d'état pointe sous `.claude/` ou si `unleashd` ne démarre pas ;
/// retourne [`CliError::Bootstrap`] en cas d'échec ou d'état incertain du pipeline C12/IPC.
pub async fn run_mission(
    args: &WorkerMissionArgs,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<Value, CliError> {
    if explicit_socket.is_some() {
        return Err(CliError::InvalidArgument(String::from(
            "--socket ne s'applique pas à `unleash worker mission` : la commande supervise son propre daemon",
        )));
    }
    let state = args
        .state_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("/workspace/.unleash-mission"));
    // Validation complète du contrat d'environnement AVANT tout effet de bord (répertoire ou processus).
    let mut launch = launch_from_env(&|k: &str| std::env::var(k).ok(), &state)?;
    persistent_ui::enforce_zero_secret_env(std::env::vars())?;
    assert_not_under_claude(&state)?;
    let data_dir = persistent_ui::prepare_confined_state_dirs(&state)?;
    let rdv = persistent_ui::create_ephemeral_rdv_dir()?;
    let mut child = spawn_mission_daemon(args, &state, &data_dir, &rdv)?;
    let socket = persistent_ui::wait_daemon_ready(&mut child, timeout).await?;
    tracing::info!(
        guard_mode = "broker_only",
        mode = ?launch.mode,
        mission_id = %launch.cfg.mission_id,
        attempt_id = %launch.cfg.attempt_id,
        "worker.mission.daemon_ready"
    );
    launch.cfg.rendezvous_dir = socket.parent().map_or(rdv, Path::to_path_buf);
    let cfg = WorkerBootstrapConfig::V2(launch.cfg);
    let mut bootstrap = BootstrapOptions {
        ipc_timeout: timeout,
        ..BootstrapOptions::default()
    };
    if let Some(dur) = cfg.run_observe_timeout() {
        bootstrap.run_observe_timeout = dur;
    }
    let result = match launch.mode {
        MissionMode::Initial => run_worker_v2_with_options(
            &cfg,
            WorkerV2RunOptions {
                review: ReviewRunOptions {
                    bootstrap,
                    ..Default::default()
                },
                ..Default::default()
            },
            |ctx| async move {
                // Décision D3 (OPUS-027) : journaliser la posture BrokerOnly dans le flux `/events`
                // jusqu'à l'arbitrage U-5 (GuardRequired via relais C12 / GuardPort v1.1).
                ctx.publish_milestone(
                    WorkerEventKind::StepProgress,
                    "guard_mode",
                    "broker_only",
                    50,
                    None,
                    None,
                )
                .await?;
                // RC4(a) : clôture autonome dès l'état terminal réussi du run local.
                validate_worker_step_completion_state(&ctx.local_run_state)?;
                Ok(WorkerStepDecision::Complete(WorkerStepOutput {
                    artifacts: Vec::new(),
                    llm_calls: 0,
                    tool_calls: 0,
                    steps_completed: ctx.dag_actions_completed,
                    steps_total: ctx.dag_actions_total,
                    callback_operations_completed: 0,
                }))
            },
            worker_bootstrap::current_unix_secs,
        )
        .await
        .map_err(CliError::from)
        .and_then(|o| Ok(serde_json::to_value(&o)?)),
        MissionMode::Resume => run_worker_resume_with_options(
            &cfg,
            WorkerResumeOptions {
                bootstrap,
                ..Default::default()
            },
            worker_bootstrap::current_unix_secs,
        )
        .await
        .map_err(CliError::from)
        .and_then(|o| Ok(serde_json::to_value(&o)?)),
    };
    persistent_ui::stop_daemon_gracefully(&socket, &mut child).await;
    result
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;

    use unleash_protocol::from_json_str_strict;

    use super::*;

    fn valid_env(mode: &str) -> HashMap<String, String> {
        let mut env = HashMap::from([
            ("AIGUARD_EXECUTION_MODE".into(), mode.into()),
            (
                "AIGUARD_MISSION_ID".into(),
                "11111111-1111-4111-8111-111111111111".into(),
            ),
            (
                "AIGUARD_ATTEMPT_ID".into(),
                "22222222-2222-4222-8222-222222222222".into(),
            ),
            (
                "AIGUARD_TENANT_ID".into(),
                "33333333-3333-4333-8333-333333333333".into(),
            ),
            (
                "AIGUARD_INSTALLATION_ID".into(),
                "44444444-4444-4444-8444-444444444444".into(),
            ),
            (
                "AIGUARD_C12_BASE_URL".into(),
                "https://c12-orchestrator.ovpt-aifm.svc.cluster.local:8446".into(),
            ),
            ("AIGUARD_WORKER_EGRESS_MODE".into(), "c12-only".into()),
            ("AIGUARD_ACTIVE_DEADLINE_SECONDS".into(), "600".into()),
            (
                "AIGUARD_WORKER_MTLS_CA_PATH".into(),
                "/var/run/secrets/mtls/ca.crt".into(),
            ),
            (
                "AIGUARD_WORKER_MTLS_CERT_PATH".into(),
                "/var/run/secrets/mtls/tls.crt".into(),
            ),
            (
                "AIGUARD_WORKER_MTLS_KEY_PATH".into(),
                "/var/run/secrets/mtls/tls.key".into(),
            ),
            (
                "AIGUARD_BEARER_TOKEN_PATH".into(),
                "/var/run/secrets/tokens/aifm-worker".into(),
            ),
            (
                "AIGUARD_POLICY_DIGEST".into(),
                format!("sha256:{}", "a".repeat(64)),
            ),
            (
                "AIGUARD_IMAGE_DIGEST".into(),
                format!("sha256:{}", "b".repeat(64)),
            ),
            ("AIGUARD_POD_UID".into(), "pod-uid-worker-v2-0001".into()),
        ]);
        if mode == "resume" {
            env.insert(
                "AIGUARD_CHECKPOINT_SHA256".into(),
                format!("sha256:{}", "c".repeat(64)),
            );
        }
        env
    }

    #[test]
    fn opus_027_initial_env_maps_to_strict_v2_config() {
        let env = valid_env("initial");
        let launch = launch_from_env(
            &|k| env.get(k).cloned(),
            Path::new("/workspace/.unleash-mission"),
        )
        .expect("initial env valid");
        assert_eq!(launch.mode, MissionMode::Initial);
        assert_eq!(
            launch.cfg.base_url,
            "https://c12-orchestrator.ovpt-aifm.svc.cluster.local:8446"
        );
        assert_eq!(
            launch.cfg.allowed_bootstrap_origins,
            vec![launch.cfg.base_url.clone()]
        );
        assert_eq!(launch.cfg.egress_profile.as_deref(), Some("c12_only"));
        assert_eq!(launch.cfg.run_observe_timeout_ms, Some(540_000));
        assert_eq!(launch.cfg.checkpoint_digest, None);
        assert!(launch.cfg.allow_external);
        let serialized = serde_json::to_string(&launch.cfg).expect("serialize");
        let parsed: WorkerBootstrapConfigV2 =
            from_json_str_strict(&serialized).expect("strict deny_unknown_fields roundtrip");
        assert_eq!(parsed, launch.cfg);
    }

    #[test]
    fn opus_027_resume_requires_checkpoint_digest() {
        let mut env = valid_env("resume");
        let ckpt = env.remove("AIGUARD_CHECKPOINT_SHA256").unwrap();
        let err = launch_from_env(
            &|k| env.get(k).cloned(),
            Path::new("/workspace/.unleash-mission"),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("AIGUARD_CHECKPOINT_SHA256"),
            "unexpected error: {err}"
        );
        env.insert("AIGUARD_CHECKPOINT_SHA256".into(), ckpt.clone());
        let launch = launch_from_env(
            &|k| env.get(k).cloned(),
            Path::new("/workspace/.unleash-mission"),
        )
        .expect("resume env valid");
        assert_eq!(launch.mode, MissionMode::Resume);
        assert_eq!(launch.cfg.checkpoint_digest.as_deref(), Some(ckpt.as_str()));
    }

    #[test]
    fn opus_027_each_required_var_is_fail_closed() {
        for mode in ["initial", "resume"] {
            let base = valid_env(mode);
            let expected_count = if mode == "resume" { 16 } else { 15 };
            assert_eq!(base.len(), expected_count);
            for key in base.keys() {
                let mut missing = base.clone();
                missing.remove(key);
                let err = launch_from_env(
                    &|k| missing.get(k).cloned(),
                    Path::new("/workspace/.unleash-mission"),
                )
                .unwrap_err();
                assert!(
                    err.to_string().contains(key),
                    "mode={mode}, missing={key}, got={err}"
                );
            }
        }
    }

    #[test]
    fn opus_027_c12_origin_must_be_https_without_path() {
        for bad in ["http://c12:8446", "https://c12:8446/x", "https://"] {
            let mut env = valid_env("initial");
            env.insert("AIGUARD_C12_BASE_URL".into(), bad.into());
            let err = launch_from_env(
                &|k| env.get(k).cloned(),
                Path::new("/workspace/.unleash-mission"),
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("AIGUARD_C12_BASE_URL"),
                "bad={bad}, err={err}"
            );
        }
    }
}
