// SPDX-License-Identifier: Apache-2.0
//! Commandes opt-in `unleash worker {bootstrap,claim-start,run,resume,pair}` (`ADR-24`, `ADR-25`).
//!
//! Ne sont invoquées que sur demande explicite de l'opérateur ou d'un Pod worker ; le
//! fonctionnement autonome par défaut d'`unleash` et d'`unleashd` reste inchangé à 100 %.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::Args;
use serde::Deserialize;
use serde_json::Value;
use unleash_aifm_bootstrap::{
    ArtifactInputSpec, BootstrapError, BootstrapOptions, MAX_ARTIFACT_PAYLOAD_BYTES,
    PendingApprovalSpec, RedactedPairingRef, ReviewReportInput, ReviewRunOptions,
    WorkerBootstrapConfig, WorkerPairRequest, WorkerResumeOptions, WorkerStepDecision,
    WorkerStepOutput, WorkerV2RunOptions, read_confined_cli_input_file,
    read_verified_review_report_file, resume_worker_review_with_options,
    run_worker_bootstrap_v2_with_options, run_worker_claim_start_v2_with_options, run_worker_pair,
    run_worker_pipeline_with_options, run_worker_resume_with_options, run_worker_v2_with_options,
    validate_git_revision_40, validate_sanitized_action_payload, validate_step_identifier,
};
use unleash_platform::{SOCKET_FILENAME, assert_not_under_claude};
use unleash_protocol::from_json_str_strict;
use uuid::Uuid;

use crate::CliError;

const MAX_STEP_ACTION_FILE_BYTES: usize = 256 * 1024;

/// Options CLI de `unleash worker bootstrap` et `unleash worker claim-start`.
#[derive(Debug, Clone, Args)]
pub struct WorkerBootstrapArgs {
    /// Chemin du fichier JSON de configuration d'amorçage worker AIFM (`v1` ou `v2`, opt-in explicite).
    #[arg(long)]
    pub aifm_config: PathBuf,
}

/// Options CLI de `unleash worker run` (`commit_review` v1/v2 ou `worker-missions.v2`).
#[derive(Debug, Clone, Args)]
pub struct WorkerRunArgs {
    /// Chemin du fichier JSON de configuration d'amorçage worker AIFM (`v1` ou `v2`, opt-in explicite).
    #[arg(long)]
    pub aifm_config: PathBuf,
    /// Chemin optionnel du journal privé `0600` de revue (défaut : `<state_file_path>.review.json`).
    #[arg(long)]
    pub review_journal: Option<PathBuf>,
    /// Fichier UTF-8 contenant le rapport Markdown produit pour `commit_review`.
    #[arg(
        long,
        required_unless_present_any = ["resume_review", "artifact_file", "step_action_file"],
        conflicts_with = "resume_review"
    )]
    pub review_report_file: Option<PathBuf>,
    /// Fichier d'artefact structuré (> 32 KiB pris en charge jusqu'à 16 MiB) à déposer vers `C07`.
    #[arg(
        long,
        conflicts_with_all = ["review_report_file", "resume_review", "step_action_file"]
    )]
    pub artifact_file: Option<PathBuf>,
    /// Type MIME fermé associé à `--artifact-file` (défaut : `application/json`).
    #[arg(long, requires = "artifact_file", default_value = "application/json")]
    pub artifact_content_type: String,
    /// Identifiant d'étape associé à `--artifact-file` (défaut : `step_1`).
    #[arg(long, requires = "artifact_file", default_value = "step_1")]
    pub artifact_step_id: String,
    /// Descripteur JSON fermé d'étape v2 (`complete` ou `require_approval` checkpoint).
    #[arg(
        long,
        conflicts_with_all = ["review_report_file", "resume_review", "artifact_file"]
    )]
    pub step_action_file: Option<PathBuf>,
    /// Chemin optionnel du journal privé `0600` de checkpoint (défaut : `<state_file_path>.checkpoint.json`).
    #[arg(long, conflicts_with = "resume_review")]
    pub checkpoint_journal: Option<PathBuf>,
    /// Commit Git `[0-9a-f]{40}` examiné (contrôlé face à `review-context.source_commit`).
    #[arg(long, conflicts_with = "resume_review")]
    pub examined_commit: Option<String>,
    /// Identifiant UUID optionnel attendu pour `dispatch_operation_id`.
    #[arg(long)]
    pub expected_dispatch_operation_id: Option<Uuid>,
    /// Réconcilie un journal de revue existant via `/review-report/read` sans relancer la mission.
    #[arg(long, default_value_t = false)]
    pub resume_review: bool,
    /// Déclare que la mission exige un relais LLM externe (`aifm_c14_relay`) — refusée avant
    /// tout appel réseau si `allow_external=false`.
    #[arg(long, default_value_t = false)]
    pub requires_external_llm: bool,
}

/// Options CLI de `unleash worker resume` (Pod 2 après approbation/refus `C15` / `GuardPort v1.1`).
#[derive(Debug, Clone, Args)]
pub struct WorkerResumeArgs {
    /// Chemin du fichier JSON de configuration d'amorçage worker Pod 2 (opt-in explicite).
    #[arg(long)]
    pub aifm_config: PathBuf,
    /// Endpoint HTTPS explicite du Tool Proxy `C15` (surcharge la configuration et `/resume-context`).
    #[arg(long)]
    pub tool_proxy_endpoint: Option<String>,
    /// Chemin optionnel du journal privé `0600` de reprise Pod 2 (défaut : `<state_file_path>.resume.json`).
    #[arg(long)]
    pub resume_journal: Option<PathBuf>,
    /// Chemin optionnel vers le journal checkpoint Pod 1 pour double validation croisée locale.
    #[arg(long)]
    pub checkpoint_journal: Option<PathBuf>,
}

/// Options CLI de `unleash worker pair` (appairage sortant exclusif `Hector Local Pro`).
#[derive(Debug, Clone, Args)]
pub struct WorkerPairArgs {
    /// Référence ou jeton court d'appairage émis par Hector (non journalisé).
    #[arg(long)]
    pub hector_intent: String,
    /// URL HTTPS stricte du endpoint Hector / AIFM (`https://...`).
    #[arg(long)]
    pub endpoint: String,
    /// Répertoire privé d'état (`0700`/`0600`, strictement hors `.claude/`).
    #[arg(long)]
    pub state_dir: PathBuf,
    /// Certificat CA racine PEM optionnel pour épinglage TLS (environnement privé/tests).
    #[arg(long)]
    pub ca_pem: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
enum CliStepActionDescriptor {
    Complete {
        #[serde(default)]
        step_id: Option<String>,
        #[serde(default)]
        summary_message: Option<String>,
        #[serde(default)]
        artifact_json: Option<Value>,
        #[serde(default)]
        source_refs: Vec<String>,
    },
    RequireApproval {
        approval_request_id: String,
        action_id: Uuid,
        action_intent_digest: String,
        step_id: String,
        action_verb: String,
        target_scope: String,
        action_payload: Value,
        #[serde(default)]
        local_state_cursor: Option<Value>,
    },
}

/// Exécute `unleash worker bootstrap --aifm-config <chemin>` sans démarrer de run métier.
///
/// # Errors
/// Retourne [`CliError::Bootstrap`] en cas d'erreur de validation, souveraineté, réseau,
/// d'intégrité, d'incompatibilité `--socket` ou de refus AIFM/`unleashd`.
pub async fn run(
    args: &WorkerBootstrapArgs,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<Value, CliError> {
    let (cfg, options) = load_config_and_options(&args.aifm_config, explicit_socket, timeout)?;
    let outcome = run_worker_bootstrap_v2_with_options(&cfg, options, current_unix_secs).await?;
    Ok(serde_json::to_value(&outcome)?)
}

/// Exécute `unleash worker claim-start --aifm-config <chemin>` (at-most-once + `CreateRun`/`StartRun` épinglé).
///
/// # Errors
/// Retourne [`CliError::Bootstrap`] en cas d'échec de prévol, d'état incertain (`claiming`/
/// `starting`/`finished`/`already_consumed`) ou de refus AIFM/`unleashd`.
pub async fn run_claim_start(
    args: &WorkerBootstrapArgs,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<Value, CliError> {
    let (cfg, options) = load_config_and_options(&args.aifm_config, explicit_socket, timeout)?;
    let outcome = run_worker_claim_start_v2_with_options(&cfg, options, current_unix_secs).await?;
    Ok(serde_json::to_value(&outcome)?)
}

/// Exécute `unleash worker run` (`commit_review` v1/v2 ou `worker-missions.v2`).
///
/// # Errors
/// Retourne [`CliError::Bootstrap`] en cas d'argument, fichier ou souveraineté invalide, d'état
/// incertain, de divergence de commit ou de rejet/conflit AIFM/`unleashd`.
pub async fn run_pipeline(
    args: &WorkerRunArgs,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<Value, CliError> {
    let (cfg, bootstrap_options) =
        load_config_and_options(&args.aifm_config, explicit_socket, timeout)?;
    if let Some(ref journal_path) = args.review_journal {
        assert_not_under_claude(journal_path)?;
    }
    if let Some(ref ckpt_path) = args.checkpoint_journal {
        assert_not_under_claude(ckpt_path)?;
    }

    let review_options = ReviewRunOptions {
        bootstrap: bootstrap_options,
        review_journal_path: args.review_journal.clone(),
        expected_dispatch_operation_id: args.expected_dispatch_operation_id,
    };

    if args.resume_review {
        let WorkerBootstrapConfig::V1(v1_cfg) = cfg else {
            return Err(CliError::Bootstrap(BootstrapError::ConfigValidation {
                reason: String::from(
                    "--resume-review ne s'applique qu'aux configurations v1 commit_review ; utiliser `unleash worker resume` en v2",
                ),
            }));
        };
        let outcome =
            resume_worker_review_with_options(&v1_cfg, review_options, current_unix_secs).await?;
        return Ok(serde_json::to_value(&outcome)?);
    }

    if let Some(ref artifact_path) = args.artifact_file {
        return run_v2_with_artifact_file(args, &cfg, review_options, artifact_path).await;
    }

    if let Some(ref action_path) = args.step_action_file {
        return run_v2_with_step_action_file(args, &cfg, review_options, action_path).await;
    }

    if let Some(ref examined) = args.examined_commit {
        validate_git_revision_40(examined).map_err(|reason| {
            CliError::Bootstrap(BootstrapError::ConfigValidation {
                reason: format!("--examined-commit invalide : {reason}"),
            })
        })?;
    }
    let report_path = args.review_report_file.as_deref().ok_or_else(|| {
        CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: String::from(
                "--review-report-file, --artifact-file ou --step-action-file est requis hors --resume-review",
            ),
        })
    })?;
    let report_markdown = read_verified_review_report_file(report_path)?;
    let examined_commit = args.examined_commit.clone();

    match cfg {
        WorkerBootstrapConfig::V1(v1_cfg) if !args.requires_external_llm => {
            let outcome = run_worker_pipeline_with_options(
                &v1_cfg,
                review_options,
                |context| {
                    Ok(ReviewReportInput {
                        source_commit: examined_commit
                            .unwrap_or_else(|| context.source_commit.clone()),
                        report_markdown,
                    })
                },
                current_unix_secs,
            )
            .await?;
            Ok(serde_json::to_value(&outcome)?)
        }
        unified => {
            let v2_opts = WorkerV2RunOptions {
                review: review_options,
                checkpoint_journal_path: args.checkpoint_journal.clone(),
                requires_external_llm: args.requires_external_llm,
            };
            let outcome = run_worker_v2_with_options(
                &unified,
                v2_opts,
                |step_ctx| async move {
                    let source_commit = match (examined_commit, step_ctx.review_context) {
                        (Some(explicit), _) => explicit,
                        (None, Some(ctx)) => ctx.source_commit,
                        (None, None) => {
                            return Err(BootstrapError::IntegrityViolation {
                                reason: String::from(
                                    "--review-report-file réservé aux missions commit_review ; utiliser --artifact-file ou --step-action-file",
                                ),
                            });
                        }
                    };
                    Ok(WorkerStepDecision::CommitReview(ReviewReportInput {
                        source_commit,
                        report_markdown,
                    }))
                },
                current_unix_secs,
            )
            .await?;
            Ok(serde_json::to_value(&outcome)?)
        }
    }
}

async fn run_v2_with_artifact_file(
    args: &WorkerRunArgs,
    cfg: &WorkerBootstrapConfig,
    review_options: ReviewRunOptions,
    artifact_path: &Path,
) -> Result<Value, CliError> {
    validate_step_identifier(&args.artifact_step_id, "--artifact-step-id")?;
    let payload =
        read_confined_cli_input_file(artifact_path, MAX_ARTIFACT_PAYLOAD_BYTES, "--artifact-file")?;
    let content_type = args.artifact_content_type.clone();
    let step_id = args.artifact_step_id.clone();
    let v2_opts = WorkerV2RunOptions {
        review: review_options,
        checkpoint_journal_path: args.checkpoint_journal.clone(),
        requires_external_llm: args.requires_external_llm,
    };
    let outcome = run_worker_v2_with_options(
        cfg,
        v2_opts,
        |_step_ctx| async move {
            Ok(WorkerStepDecision::Complete(WorkerStepOutput {
                artifacts: vec![ArtifactInputSpec {
                    step_id,
                    content_type,
                    payload,
                    source_refs: Vec::new(),
                }],
                summary_message: Some(String::from("Structured artifact deposited via CLI")),
                llm_calls: 0,
                tool_calls: 0,
                steps_completed: 1,
                steps_total: 1,
            }))
        },
        current_unix_secs,
    )
    .await?;
    Ok(serde_json::to_value(&outcome)?)
}

async fn run_v2_with_step_action_file(
    args: &WorkerRunArgs,
    cfg: &WorkerBootstrapConfig,
    review_options: ReviewRunOptions,
    action_path: &Path,
) -> Result<Value, CliError> {
    let raw_bytes = read_confined_cli_input_file(
        action_path,
        MAX_STEP_ACTION_FILE_BYTES,
        "--step-action-file",
    )?;
    let raw_text = String::from_utf8(raw_bytes).map_err(|_| {
        CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: String::from("--step-action-file doit contenir de l'UTF-8 valide"),
        })
    })?;
    let parsed: CliStepActionDescriptor = from_json_str_strict(&raw_text).map_err(|err| {
        CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: format!("--step-action-file JSON invalide : {err}"),
        })
    })?;
    let decision = match parsed {
        CliStepActionDescriptor::Complete {
            step_id,
            summary_message,
            artifact_json,
            source_refs,
        } => {
            let sid = step_id.unwrap_or_else(|| String::from("step_1"));
            validate_step_identifier(&sid, "step_id")?;
            let artifacts = match artifact_json {
                Some(val) => vec![ArtifactInputSpec {
                    step_id: sid,
                    content_type: String::from("application/json"),
                    payload: serde_json::to_vec(&val)?,
                    source_refs,
                }],
                None => Vec::new(),
            };
            WorkerStepDecision::Complete(WorkerStepOutput {
                artifacts,
                summary_message,
                llm_calls: 0,
                tool_calls: 0,
                steps_completed: 1,
                steps_total: 1,
            })
        }
        CliStepActionDescriptor::RequireApproval {
            approval_request_id,
            action_id,
            action_intent_digest,
            step_id,
            action_verb,
            target_scope,
            action_payload,
            local_state_cursor,
        } => {
            validate_sanitized_action_payload(&action_payload)?;
            WorkerStepDecision::RequireApproval(PendingApprovalSpec {
                approval_request_id,
                action_id,
                action_intent_digest,
                step_id,
                action_verb,
                target_scope,
                action_payload,
                local_state_cursor,
            })
        }
    };
    let v2_opts = WorkerV2RunOptions {
        review: review_options,
        checkpoint_journal_path: args.checkpoint_journal.clone(),
        requires_external_llm: args.requires_external_llm,
    };
    let outcome = run_worker_v2_with_options(
        cfg,
        v2_opts,
        |_step_ctx| async move { Ok(decision) },
        current_unix_secs,
    )
    .await?;
    Ok(serde_json::to_value(&outcome)?)
}

/// Exécute `unleash worker resume --aifm-config <chemin>` (Pod 2 après décision `C15` / `GuardPort v1.1`).
///
/// # Errors
/// Retourne [`CliError::Bootstrap`] en cas d'état incertain (`UncertainStartState` -> exit `7`),
/// de violation cryptographique ou de configuration invalide.
pub async fn run_resume(
    args: &WorkerResumeArgs,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<Value, CliError> {
    let (cfg, bootstrap_options) =
        load_config_and_options(&args.aifm_config, explicit_socket, timeout)?;
    if let Some(ref resume_path) = args.resume_journal {
        assert_not_under_claude(resume_path)?;
    }
    if let Some(ref ckpt_path) = args.checkpoint_journal {
        assert_not_under_claude(ckpt_path)?;
    }
    let resume_options = WorkerResumeOptions {
        bootstrap: bootstrap_options,
        tool_proxy_endpoint: args.tool_proxy_endpoint.clone(),
        resume_journal_path: args.resume_journal.clone(),
        checkpoint_journal_path: args.checkpoint_journal.clone(),
    };
    let outcome = run_worker_resume_with_options(&cfg, resume_options, current_unix_secs).await?;
    Ok(serde_json::to_value(&outcome)?)
}

/// Exécute `unleash worker pair --hector-intent <ref> --endpoint <url> --state-dir <dir>`.
///
/// strictement sortant (`0` socket d'écoute), refuse `.claude/` et persiste en `0600`.
///
/// # Errors
/// Retourne [`CliError::InvalidArgument`] si `--socket` est fourni, ou [`CliError::Bootstrap`]
/// en cas d'argument, chemin `.claude/` ou réponse d'appairage invalide.
pub async fn run_pair(
    args: &WorkerPairArgs,
    explicit_socket: Option<&Path>,
) -> Result<Value, CliError> {
    if explicit_socket.is_some() {
        return Err(CliError::InvalidArgument(String::from(
            "--socket ne s'applique pas à `unleash worker pair` (appairage HTTPS sortant uniquement)",
        )));
    }
    assert_not_under_claude(&args.state_dir)?;
    if let Some(ref ca_path) = args.ca_pem {
        assert_not_under_claude(ca_path)?;
    }
    let pairing_ref = RedactedPairingRef::parse(&args.hector_intent)?;
    let req = WorkerPairRequest {
        pairing_ref,
        endpoint_url: args.endpoint.clone(),
        state_dir: args.state_dir.clone(),
        server_ca_pem_path: args.ca_pem.clone(),
    };
    let outcome = run_worker_pair(&req, current_unix_secs).await?;
    Ok(serde_json::to_value(&outcome)?)
}

fn load_config_and_options(
    aifm_config: &Path,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<(WorkerBootstrapConfig, BootstrapOptions), CliError> {
    assert_not_under_claude(aifm_config)?;
    let cfg = WorkerBootstrapConfig::load_from_path(aifm_config)?;
    if let Some(socket_path) = explicit_socket {
        validate_socket_matches_rendezvous(socket_path, cfg.rendezvous_dir())?;
    }
    let options = BootstrapOptions {
        ipc_timeout: timeout,
        ..BootstrapOptions::default()
    };
    Ok((cfg, options))
}

fn validate_socket_matches_rendezvous(
    socket_path: &Path,
    rendezvous_dir: &Path,
) -> Result<(), CliError> {
    assert_not_under_claude(socket_path)?;
    if socket_path.file_name() != Some(OsStr::new(SOCKET_FILENAME)) {
        return Err(CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: format!(
                "--socket doit viser '{SOCKET_FILENAME}' dans rendezvous_dir, reçu '{}'",
                socket_path.display()
            ),
        }));
    }
    let Some(parent) = socket_path.parent() else {
        return Err(CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: String::from("--socket sans répertoire parent"),
        }));
    };
    let canon_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let canon_rdv =
        std::fs::canonicalize(rendezvous_dir).unwrap_or_else(|_| rendezvous_dir.to_path_buf());
    if canon_parent != canon_rdv {
        return Err(CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: format!(
                "--socket ('{}') diffère de rendezvous_dir ('{}')",
                socket_path.display(),
                rendezvous_dir.display()
            ),
        }));
    }
    Ok(())
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}
