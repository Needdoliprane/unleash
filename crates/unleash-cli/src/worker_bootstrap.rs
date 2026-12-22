// SPDX-License-Identifier: Apache-2.0
//! Commandes opt-in `unleash worker {bootstrap,claim-start,run,resume,pair}` (`ADR-24`, `ADR-25`).
//!
//! Ne sont invoquées que sur demande explicite de l'opérateur ou d'un Pod worker ; le
//! fonctionnement autonome par défaut d'`unleash` et d'`unleashd` reste inchangé à 100 %.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::Args;
use serde::Deserialize;
use serde_json::Value;
use unleash_aifm_bootstrap::{
    ArtifactInputSpec, ArtifactKind, BootstrapError, BootstrapOptions, ItemDisposition,
    LlmRelayCapability, MAX_ARTIFACT_PAYLOAD_BYTES, PendingApprovalSpec, RedactedPairingRef,
    ReviewReportInput, ReviewRunOptions, WorkerBatchOptions, WorkerBootstrapConfig,
    WorkerLlmRelayOptions, WorkerPairRequest, WorkerResumeOptions, WorkerStepDecision,
    WorkerStepOutput, WorkerV2RunOptions, read_confined_cli_input_file, read_hector_intent_file,
    read_hector_intent_stdin, read_verified_review_report_file,
    resume_worker_review_v2_with_options, run_worker_batch_shard,
    run_worker_bootstrap_v2_with_options, run_worker_claim_start_v2_with_options,
    run_worker_llm_relay, run_worker_pair, run_worker_pipeline_with_options,
    run_worker_resume_with_options, run_worker_v2_with_options, validate_artifact_filename,
    validate_git_revision_40, validate_run_observe_timeout_ms, validate_sanitized_action_payload,
    validate_step_identifier, validate_worker_step_completion_state,
};
use unleash_domain::{LeaseId, ModelPolicy, RunId};
use unleash_platform::{
    EgressPolicy, EgressProxy, SOCKET_FILENAME, UpstreamProxyConfig, assert_not_under_claude,
    redact_url_for_audit,
};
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
    /// Délai maximal optionnel (ms) d'observation de l'état terminal du run local (`10..=600_000`).
    #[arg(long, value_name = "MS")]
    pub run_observe_timeout_ms: Option<u64>,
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
        required_unless_present_any = ["resume_review", "artifact_file", "step_action_file", "shard_id", "llm_relay_prompt_file", "web_fetch_url"],
        conflicts_with = "resume_review"
    )]
    pub review_report_file: Option<PathBuf>,
    /// Fichier d'artefact structuré (`<= 4 MiB` inline) à déposer vers `C07`.
    #[arg(
        long,
        conflicts_with_all = ["review_report_file", "resume_review", "step_action_file", "shard_id", "llm_relay_prompt_file", "web_fetch_url"]
    )]
    pub artifact_file: Option<PathBuf>,
    /// Nature fermée de l'artefact (`report`, `patch`, `log_summary`, `dataset_extract`, `web_capture`).
    #[arg(long, requires = "artifact_file", default_value = "report")]
    pub artifact_kind: String,
    /// Nom de fichier sûr exposé à `C07` (défaut : nom du fichier `--artifact-file`).
    #[arg(long, requires = "artifact_file")]
    pub artifact_filename: Option<String>,
    /// Type MIME fermé associé à `--artifact-file` (défaut : `application/json`).
    #[arg(long, requires = "artifact_file", default_value = "application/json")]
    pub artifact_content_type: String,
    /// Identifiant d'étape associé à `--artifact-file` (défaut : `step_1`).
    #[arg(long, requires = "artifact_file", default_value = "step_1")]
    pub artifact_step_id: String,
    /// Descripteur JSON fermé d'étape v2 (`complete` ou `require_approval` checkpoint).
    #[arg(
        long,
        conflicts_with_all = ["review_report_file", "resume_review", "artifact_file", "shard_id", "llm_relay_prompt_file", "web_fetch_url"]
    )]
    pub step_action_file: Option<PathBuf>,
    /// Exécute un shard batch ADR-26 (`/shard-context` -> `/item-commit` -> `/batch-report`)
    /// directement depuis `unleash worker run` (`CDX-UNL-012`).
    #[arg(
        long,
        conflicts_with_all = ["review_report_file", "resume_review", "artifact_file", "step_action_file", "llm_relay_prompt_file", "web_fetch_url"]
    )]
    pub shard_id: Option<Uuid>,
    /// Identifiant `pod_uid` optionnel pour l'exécution shard `--shard-id`.
    #[arg(long, requires = "shard_id")]
    pub pod_uid: Option<String>,
    /// Index local de reprise du shard. Toute avance sur C12 exige une réconciliation.
    #[arg(long, requires = "shard_id")]
    pub resume_after_index: Option<u32>,
    /// Résultats JSON par index. Chaque item à exécuter exige une disposition explicite.
    #[arg(long, requires = "shard_id")]
    pub item_outcomes_file: Option<PathBuf>,
    /// Fichier UTF-8 contenant le prompt à relayer via le relais LLM Zero-Secret C14
    /// au sein du run de mission (`CDX-UNL-011`), avec dépôt corrélé du résultat sur `C07`.
    #[arg(
        long,
        conflicts_with_all = ["review_report_file", "resume_review", "artifact_file", "step_action_file", "shard_id", "web_fetch_url"]
    )]
    pub llm_relay_prompt_file: Option<PathBuf>,
    /// URL HTTP/HTTPS à récupérer par l'exécuteur `web_research` via le proxy egress local chaîné
    /// vers `HTTPS_PROXY` (`OPUS-031`, fail-closed hors `AIGUARD_WORKER_EGRESS_MODE=c12-and-web-permits`).
    #[arg(
        long,
        conflicts_with_all = ["review_report_file", "resume_review", "artifact_file", "step_action_file", "shard_id", "llm_relay_prompt_file"]
    )]
    pub web_fetch_url: Option<String>,
    /// Capacité demandée au relais C14 (`generate`, `embed`, `rerank`, `judge_jev`).
    #[arg(long, requires = "llm_relay_prompt_file", default_value = "generate")]
    pub llm_relay_capability: String,
    /// Plafond optionnel de jetons de sortie pour `--llm-relay-prompt-file`.
    #[arg(long, requires = "llm_relay_prompt_file")]
    pub llm_relay_max_output_tokens: Option<u32>,
    /// Identifiant fournisseur optionnel demandé au relais C14 pour `--llm-relay-prompt-file`.
    #[arg(long, requires = "llm_relay_prompt_file")]
    pub llm_relay_provider_id: Option<String>,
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
    /// Délai maximal optionnel (ms) d'observation de l'état terminal du run local (`10..=600_000`).
    #[arg(long, value_name = "MS")]
    pub run_observe_timeout_ms: Option<u64>,
}

/// Options CLI de `unleash worker resume` (Pod 2 après approbation/refus `C15` / `GuardPort v1.1`).
#[derive(Debug, Clone, Args)]
pub struct WorkerResumeArgs {
    /// Chemin du fichier JSON de configuration d'amorçage worker Pod 2 (opt-in explicite).
    #[arg(long)]
    pub aifm_config: PathBuf,
    /// Identifiant `pod_uid` du Pod 2 (`^[A-Za-z0-9._:-]{8,128}$`).
    #[arg(long)]
    pub pod_uid: Option<String>,
    /// Empreinte `sha256:<64hex>` du checkpoint attendu (surcharge la configuration et le journal local).
    #[arg(long)]
    pub checkpoint_digest: Option<String>,
    /// Identifiant fermé du connecteur `C15` (`^[a-z0-9][a-z0-9._-]{0,63}$`) ; doit égaler le connecteur scellé du checkpoint.
    #[arg(long)]
    pub connector_id: Option<String>,
    /// Endpoint HTTPS explicite du Tool Proxy `C15` (défaut : route canonique C12 `/internal/v1/worker-missions/tool-proxy/execute`).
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
    /// Chemin privé (`0600`/`0400`, hors `.claude/`) du fichier contenant la référence ou jeton
    /// court d'appairage émis par Hector (`-` pour lire depuis `stdin`, jamais en argument CLI).
    #[arg(
        long,
        value_name = "PATH",
        required_unless_present = "hector_intent_stdin",
        conflicts_with = "hector_intent_stdin"
    )]
    pub hector_intent_file: Option<PathBuf>,
    /// Lit la référence ou jeton court d'appairage Hector depuis `stdin`.
    #[arg(
        long,
        required_unless_present = "hector_intent_file",
        conflicts_with = "hector_intent_file"
    )]
    pub hector_intent_stdin: bool,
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

/// Options CLI de `unleash worker llm-relay` (Relais LLM Zero-Secret C14, `AUD-UNL-009`).
#[derive(Debug, Clone, Args)]
pub struct WorkerLlmRelayArgs {
    /// Chemin du fichier JSON de configuration d'amorçage worker AIFM v2.
    #[arg(long)]
    pub aifm_config: PathBuf,
    /// Identifiant d'étape fermé (`^[a-zA-Z0-9._:-]{1,64}$`).
    #[arg(long, default_value = "llm-step")]
    pub step_id: String,
    /// Capacité demandée au relais C14 (`generate`, `embed`, `rerank`, `judge_jev`).
    #[arg(long, default_value = "generate")]
    pub capability: String,
    /// Chemin d'un fichier UTF-8 (hors `.claude/`) contenant le prompt à relayer.
    #[arg(long)]
    pub prompt_file: PathBuf,
    /// Plafond optionnel de jetons de sortie (`1..=8192`).
    #[arg(long)]
    pub max_output_tokens: Option<u32>,
    /// Identifiant fournisseur optionnel demandé au relais C14.
    #[arg(long)]
    pub provider_id: Option<String>,
}

/// Options CLI de `unleash worker batch` (pipeline ADR-26 `/shard-context` -> `/item-commit` -> `/batch-report`, `AUD-UNL-011`).
#[derive(Debug, Clone, Args)]
pub struct WorkerBatchArgs {
    /// Chemin du fichier JSON de configuration d'amorçage worker AIFM v2.
    #[arg(long)]
    pub aifm_config: PathBuf,
    /// UUID canonique du shard à traiter.
    #[arg(long)]
    pub shard_id: Uuid,
    /// Identifiant `pod_uid` optionnel du worker (`^[A-Za-z0-9._:-]{8,128}$`).
    #[arg(long)]
    pub pod_uid: Option<String>,
    /// Index local de reprise du shard. Toute avance sur C12 exige une réconciliation.
    #[arg(long)]
    pub resume_after_index: Option<u32>,
    /// Fichier JSON hors `.claude/` par `item_index` décimal. Chaque item à exécuter
    /// exige une disposition explicite. Un succès inclut `result_sha256`.
    #[arg(long)]
    pub item_outcomes_file: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CliRequireApprovalPayload {
    approval_request_id: String,
    action_id: Uuid,
    previous_evaluation_id: String,
    action_canonical_digest: String,
    #[serde(default)]
    guard_approval_digest: Option<String>,
    #[serde(default)]
    approval_expires_at: Option<i64>,
    #[serde(default)]
    connector_id: Option<String>,
    step_id: String,
    action_verb: String,
    target_scope: String,
    action_payload: Value,
    #[serde(default)]
    local_state_cursor: Option<Value>,
}

#[derive(Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
enum CliStepActionDescriptor {
    Complete {
        #[serde(default)]
        step_id: Option<String>,
        #[serde(default)]
        artifact_kind: Option<ArtifactKind>,
        #[serde(default)]
        filename: Option<String>,
        #[serde(default)]
        artifact_json: Option<Value>,
    },
    RequireApproval(Box<CliRequireApprovalPayload>),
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
    let (cfg, options) = load_config_and_options(
        &args.aifm_config,
        explicit_socket,
        timeout,
        args.run_observe_timeout_ms,
    )?;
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
    let (cfg, options) = load_config_and_options(
        &args.aifm_config,
        explicit_socket,
        timeout,
        args.run_observe_timeout_ms,
    )?;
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
    let (cfg, bootstrap_options) = load_config_and_options(
        &args.aifm_config,
        explicit_socket,
        timeout,
        args.run_observe_timeout_ms,
    )?;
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
        // CDX-UNL-029 : la réconciliation de revue interrompue fonctionne sur v1 ET v2 sans
        // relancer claim-start ni le callback métier.
        let outcome =
            resume_worker_review_v2_with_options(&cfg, review_options, current_unix_secs).await?;
        return Ok(serde_json::to_value(&outcome)?);
    }

    if let Some(shard_id) = args.shard_id {
        // CDX-UNL-012 : pilotage du pipeline batch/shards ADR-26 directement depuis `worker run`.
        let batch_args = WorkerBatchArgs {
            aifm_config: args.aifm_config.clone(),
            shard_id,
            pod_uid: args.pod_uid.clone(),
            resume_after_index: args.resume_after_index,
            item_outcomes_file: args.item_outcomes_file.clone(),
        };
        return run_batch(&batch_args, None).await;
    }

    if let Some(ref web_url) = args.web_fetch_url {
        return run_v2_with_web_fetch_url(args, &cfg, review_options, web_url).await;
    }

    if let Some(ref prompt_path) = args.llm_relay_prompt_file {
        return run_v2_with_llm_relay_prompt_file(args, &cfg, review_options, prompt_path).await;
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

    Box::pin(run_commit_review_pipeline(
        args,
        cfg,
        review_options,
        examined_commit,
        report_markdown,
    ))
    .await
}

async fn run_commit_review_pipeline(
    args: &WorkerRunArgs,
    cfg: WorkerBootstrapConfig,
    review_options: ReviewRunOptions,
    examined_commit: Option<String>,
    report_markdown: String,
) -> Result<Value, CliError> {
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
                    validate_worker_step_completion_state(&step_ctx.local_run_state)?;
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

const WEB_RESEARCH_EGRESS_MODE: &str = "c12-and-web-permits";
const WEB_FETCH_ARTIFACT_SCHEMA: &str = "unleash.worker.web-fetch-artifact.v1";

/// Résultat structuré d'un `web_fetch` médié (`OPUS-031`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebFetchOutcome {
    /// `true` si le proxy amont a refusé l'egress (`403`/`407`).
    pub denied: bool,
    /// Code HTTP observé.
    pub http_status: u16,
    /// Artefact JSON `unleash.worker.web-fetch-artifact.v1` (jamais de source inventée).
    pub artifact: Value,
}

struct WebResearchEnvConfig {
    https_url: reqwest::Url,
    proxy_host: String,
    proxy_port: u16,
    policy: EgressPolicy,
    bearer_token: Option<String>,
    extra_ca_pem: Option<Vec<u8>>,
}

fn parse_https_web_research_url(raw_url: &str) -> Result<reqwest::Url, CliError> {
    let parsed = reqwest::Url::parse(raw_url).map_err(|err| {
        CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: format!("URL --web-fetch-url invalide : {err}"),
        })
    })?;
    if parsed.scheme() != "https" {
        return Err(CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: format!(
                "web_research exige HTTPS (schéma '{}' interdit pour --web-fetch-url)",
                parsed.scheme()
            ),
        }));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: String::from("URL --web-fetch-url avec identifiants intégrés interdite"),
        }));
    }
    let host = parsed.host_str().ok_or_else(|| {
        CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: String::from("URL --web-fetch-url sans hôte valide"),
        })
    })?;
    let authority = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    let mut canonical = format!("https://{authority}{}", parsed.path());
    if let Some(query) = parsed.query() {
        canonical.push('?');
        canonical.push_str(query);
    }
    reqwest::Url::parse(&canonical).map_err(|err| {
        CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: format!("URL HTTPS --web-fetch-url invalide : {err}"),
        })
    })
}

fn parse_web_research_env(
    url: &str,
    get_env: &dyn Fn(&str) -> Option<String>,
) -> Result<WebResearchEnvConfig, CliError> {
    let mode = get_env("AIGUARD_WORKER_EGRESS_MODE").unwrap_or_default();
    if mode.trim() != WEB_RESEARCH_EGRESS_MODE {
        return Err(CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: format!(
                "web_research exige AIGUARD_WORKER_EGRESS_MODE={WEB_RESEARCH_EGRESS_MODE} (OPUS-031)"
            ),
        }));
    }
    let raw_proxy = get_env("HTTPS_PROXY")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CliError::Bootstrap(BootstrapError::ConfigValidation {
                reason: String::from(
                    "web_research exige HTTPS_PROXY valide vers le médiateur AI-Guard (OPUS-031)",
                ),
            })
        })?;
    let (proxy_host, proxy_port) = parse_upstream_proxy_host_port(&raw_proxy)?;
    let https_url = parse_https_web_research_url(url)?;
    let policy = EgressPolicy::from_urls(&[https_url.as_str()]).map_err(|err| {
        CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: format!("URL --web-fetch-url refusée : {err}"),
        })
    })?;
    let bearer_token = match get_env("AIGUARD_WEB_EGRESS_TOKEN_FILE")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        Some(path_str) => {
            let path = PathBuf::from(path_str);
            assert_not_under_claude(&path)?;
            let raw =
                read_confined_cli_input_file(&path, 16 * 1024, "AIGUARD_WEB_EGRESS_TOKEN_FILE")?;
            let text = String::from_utf8(raw).map_err(|_| {
                CliError::Bootstrap(BootstrapError::ConfigValidation {
                    reason: String::from("AIGUARD_WEB_EGRESS_TOKEN_FILE UTF-8 invalide"),
                })
            })?;
            Some(text.trim().to_owned())
        }
        None => None,
    };
    let extra_ca_pem = match get_env("AIGUARD_WEB_EGRESS_CA_FILE")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        Some(path_str) => {
            let path = PathBuf::from(path_str);
            assert_not_under_claude(&path)?;
            let raw =
                read_confined_cli_input_file(&path, 128 * 1024, "AIGUARD_WEB_EGRESS_CA_FILE")?;
            Some(raw)
        }
        None => None,
    };
    Ok(WebResearchEnvConfig {
        https_url,
        proxy_host,
        proxy_port,
        policy,
        bearer_token,
        extra_ca_pem,
    })
}

fn parse_upstream_proxy_host_port(raw: &str) -> Result<(String, u16), CliError> {
    let invalid = || {
        CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: String::from("HTTPS_PROXY invalide : origine http(s)://hôte:port attendue"),
        })
    };
    let rest = raw
        .strip_prefix("http://")
        .or_else(|| raw.strip_prefix("https://"))
        .ok_or_else(invalid)?;
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.is_empty()
        || authority.contains('/')
        || authority.contains('@')
        || authority.chars().any(char::is_whitespace)
    {
        return Err(invalid());
    }
    let (host, port_str) = authority.rsplit_once(':').ok_or_else(invalid)?;
    let port: u16 = port_str.parse().map_err(|_| invalid())?;
    if host.is_empty() || port == 0 {
        return Err(invalid());
    }
    Ok((host.trim_matches(['[', ']']).to_owned(), port))
}

async fn start_chained_web_proxy(cfg: WebResearchEnvConfig) -> Result<EgressProxy, CliError> {
    let upstream_addr = match format!("{}:{}", cfg.proxy_host, cfg.proxy_port).parse::<SocketAddr>()
    {
        Ok(addr) => addr,
        Err(_) => tokio::net::lookup_host((cfg.proxy_host.as_str(), cfg.proxy_port))
            .await
            .ok()
            .and_then(|mut it| it.next())
            .ok_or_else(|| {
                CliError::Bootstrap(BootstrapError::ConfigValidation {
                    reason: String::from("HTTPS_PROXY irrésoluble"),
                })
            })?,
    };
    let mut upstream = UpstreamProxyConfig::new(upstream_addr);
    if let Some(ref token) = cfg.bearer_token {
        upstream = upstream.with_bearer_token(token).map_err(|err| {
            CliError::Bootstrap(BootstrapError::ConfigValidation {
                reason: format!("Jeton web egress invalide : {err}"),
            })
        })?;
    }
    EgressProxy::start_with_upstream(
        RunId::from_u128(Uuid::new_v4().as_u128()),
        LeaseId::from_u128(Uuid::new_v4().as_u128()),
        ModelPolicy::Forbidden,
        cfg.policy,
        Some(upstream),
    )
    .await
    .map_err(|err| {
        CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: format!("Démarrage EgressProxy local impossible : {err}"),
        })
    })
}

/// Exécute un `web_fetch` médié via [`EgressProxy::start_with_upstream`] (`OPUS-031`).
///
/// Fail-closed avant toute I/O si `AIGUARD_WORKER_EGRESS_MODE != "c12-and-web-permits"` ou si
/// `HTTPS_PROXY` est absent/invalide.
///
/// # Errors
/// Retourne [`CliError::Bootstrap`] en cas d'environnement invalide ou d'échec transport.
pub async fn execute_web_research_fetch_with_env(
    url: &str,
    get_env: &dyn Fn(&str) -> Option<String>,
) -> Result<WebFetchOutcome, CliError> {
    let cfg = parse_web_research_env(url, get_env)?;
    let https_url = cfg.https_url.clone();
    let extra_ca_pem = cfg.extra_ca_pem.clone();
    let local_proxy = start_chained_web_proxy(cfg).await?;
    let proxy = reqwest::Proxy::all(local_proxy.proxy_url_string()).map_err(|err| {
        CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: format!("Configuration client proxy local impossible : {err}"),
        })
    })?;
    let mut client_builder = reqwest::Client::builder()
        .proxy(proxy)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15));
    if let Some(ca_pem) = extra_ca_pem {
        let cert = reqwest::Certificate::from_pem(&ca_pem).map_err(|err| {
            CliError::Bootstrap(BootstrapError::ConfigValidation {
                reason: format!("Certificat CA AIGUARD_WEB_EGRESS_CA_FILE invalide : {err}"),
            })
        })?;
        client_builder = client_builder.add_root_certificate(cert);
    }
    let client = client_builder.build().map_err(|err| {
        CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: format!("Initialisation client HTTP web_fetch impossible : {err}"),
        })
    })?;

    let safe_url = redact_url_for_audit(https_url.as_str());
    let resp_res = client.get(https_url).send().await;
    let connect_denied = local_proxy
        .audit_events()
        .iter()
        .any(|e| e.reason == "upstream_connect_denied");
    local_proxy.shutdown().await;

    let denied_outcome = |code: u16| WebFetchOutcome {
        denied: true,
        http_status: code,
        artifact: serde_json::json!({
            "schema_version": WEB_FETCH_ARTIFACT_SCHEMA,
            "status": "egress_denied",
            "http_status": code,
            "url": safe_url,
            "sources": [],
        }),
    };

    let resp = match resp_res {
        Ok(r) => r,
        Err(_) if connect_denied => return Ok(denied_outcome(403)),
        Err(err) => {
            return Err(CliError::Bootstrap(BootstrapError::ConfigValidation {
                reason: format!("Échec web_fetch via proxy local chaîné : {err}"),
            }));
        }
    };
    let status = resp.status().as_u16();
    if status == 403 || status == 407 {
        return Ok(denied_outcome(status));
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let body_text = resp.text().await.unwrap_or_default();
    let excerpt: String = body_text.chars().take(4096).collect();
    Ok(WebFetchOutcome {
        denied: false,
        http_status: status,
        artifact: serde_json::json!({
            "schema_version": WEB_FETCH_ARTIFACT_SCHEMA,
            "status": if (200..300).contains(&status) { "ok" } else { "http_error" },
            "http_status": status,
            "url": safe_url,
            "sources": if (200..300).contains(&status) {
                serde_json::json!([{
                    "url": safe_url,
                    "content_type": content_type,
                    "excerpt": excerpt,
                }])
            } else {
                serde_json::json!([])
            },
        }),
    })
}

async fn run_v2_with_web_fetch_url(
    args: &WorkerRunArgs,
    cfg: &WorkerBootstrapConfig,
    review_options: ReviewRunOptions,
    web_url: &str,
) -> Result<Value, CliError> {
    let env_lookup = |k: &str| std::env::var(k).ok();
    // Fail-closed avant toute I/O (C12, daemon ou réseau).
    let _ = parse_web_research_env(web_url, &env_lookup)?;
    let url_owned = web_url.to_owned();
    let v2_opts = WorkerV2RunOptions {
        review: review_options,
        checkpoint_journal_path: args.checkpoint_journal.clone(),
        requires_external_llm: args.requires_external_llm,
    };
    let outcome = run_worker_v2_with_options(
        cfg,
        v2_opts,
        |step_ctx| async move {
            validate_worker_step_completion_state(&step_ctx.local_run_state)?;
            let fetch = execute_web_research_fetch_with_env(&url_owned, &|k| std::env::var(k).ok())
                .await
                .map_err(|err| BootstrapError::ConfigValidation {
                    reason: err.to_string(),
                })?;
            let payload = serde_json::to_vec(&fetch.artifact).map_err(|err| {
                BootstrapError::IntegrityViolation {
                    reason: format!("sérialisation artefact web_fetch impossible : {err}"),
                }
            })?;
            Ok(WorkerStepDecision::Complete(WorkerStepOutput {
                artifacts: vec![ArtifactInputSpec {
                    step_id: String::from("web_research_step"),
                    artifact_kind: ArtifactKind::WebCapture,
                    filename: String::from("web-fetch-result.json"),
                    mime_type: String::from("application/json"),
                    payload,
                    provenance: None,
                }],
                llm_calls: 0,
                tool_calls: 1,
                steps_completed: step_ctx.dag_actions_completed,
                steps_total: step_ctx.dag_actions_total,
                callback_operations_completed: 1,
            }))
        },
        current_unix_secs,
    )
    .await?;
    Ok(serde_json::to_value(&outcome)?)
}

async fn run_v2_with_llm_relay_prompt_file(
    args: &WorkerRunArgs,
    cfg: &WorkerBootstrapConfig,
    review_options: ReviewRunOptions,
    prompt_path: &Path,
) -> Result<Value, CliError> {
    assert_not_under_claude(prompt_path)?;
    let capability = parse_llm_relay_capability(&args.llm_relay_capability)?;
    let raw_bytes =
        read_confined_cli_input_file(prompt_path, 256 * 1024, "--llm-relay-prompt-file")?;
    let prompt = String::from_utf8(raw_bytes).map_err(|_| {
        CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: String::from("--llm-relay-prompt-file doit contenir de l'UTF-8 valide"),
        })
    })?;
    let max_output_tokens = args.llm_relay_max_output_tokens;
    let provider_id = args.llm_relay_provider_id.clone();
    let v2_opts = WorkerV2RunOptions {
        review: review_options,
        checkpoint_journal_path: args.checkpoint_journal.clone(),
        requires_external_llm: true,
    };
    let outcome = run_worker_v2_with_options(
        cfg,
        v2_opts,
        |step_ctx| async move {
            validate_worker_step_completion_state(&step_ctx.local_run_state)?;
            let relay_resp = step_ctx
                .relay_llm(
                    "llm_relay_step",
                    capability,
                    &prompt,
                    None,
                    max_output_tokens,
                    provider_id,
                )
                .await?;
            let artifact_doc = serde_json::json!({
                "schema_version": "unleash.worker.llm-relay-artifact.v2",
                "receipt_id": relay_resp.receipt_id,
                "provider_id": relay_resp.provider_id,
                "egress_class": relay_resp.egress_class,
                "accounting_status": relay_resp.accounting_status,
                "output_text": relay_resp.output_text,
            });
            let payload = serde_json::to_vec(&artifact_doc).map_err(|err| {
                BootstrapError::IntegrityViolation {
                    reason: format!("sérialisation artefact relais C14 impossible : {err}"),
                }
            })?;
            Ok(WorkerStepDecision::Complete(WorkerStepOutput {
                artifacts: vec![ArtifactInputSpec {
                    step_id: String::from("llm_relay_step"),
                    artifact_kind: ArtifactKind::Report,
                    filename: String::from("llm-relay-result.json"),
                    mime_type: String::from("application/json"),
                    payload,
                    provenance: None,
                }],
                llm_calls: 1,
                tool_calls: 0,
                steps_completed: step_ctx.dag_actions_completed,
                steps_total: step_ctx.dag_actions_total,
                callback_operations_completed: 1,
            }))
        },
        current_unix_secs,
    )
    .await?;
    Ok(serde_json::to_value(&outcome)?)
}

fn parse_llm_relay_capability(raw: &str) -> Result<LlmRelayCapability, CliError> {
    match raw {
        "generate" => Ok(LlmRelayCapability::Generate),
        "embed" => Ok(LlmRelayCapability::Embed),
        "rerank" => Ok(LlmRelayCapability::Rerank),
        "judge_jev" => Ok(LlmRelayCapability::JudgeJev),
        other => Err(CliError::InvalidArgument(format!(
            "capacité relais C14 inconnue '{other}' (attendu: generate, embed, rerank, judge_jev)"
        ))),
    }
}

async fn run_v2_with_artifact_file(
    args: &WorkerRunArgs,
    cfg: &WorkerBootstrapConfig,
    review_options: ReviewRunOptions,
    artifact_path: &Path,
) -> Result<Value, CliError> {
    validate_step_identifier(&args.artifact_step_id, "--artifact-step-id")?;
    let artifact_kind = ArtifactKind::parse_str(&args.artifact_kind)?;
    let filename = match args.artifact_filename {
        Some(ref name) => name.clone(),
        None => artifact_path
            .file_name()
            .and_then(|n| n.to_str())
            .map_or_else(|| String::from("artifact.json"), ToOwned::to_owned),
    };
    validate_artifact_filename(&filename)?;
    let payload =
        read_confined_cli_input_file(artifact_path, MAX_ARTIFACT_PAYLOAD_BYTES, "--artifact-file")?;
    let mime_type = args.artifact_content_type.clone();
    let step_id = args.artifact_step_id.clone();
    let v2_opts = WorkerV2RunOptions {
        review: review_options,
        checkpoint_journal_path: args.checkpoint_journal.clone(),
        requires_external_llm: args.requires_external_llm,
    };
    let outcome = run_worker_v2_with_options(
        cfg,
        v2_opts,
        |step_ctx| async move {
            validate_worker_step_completion_state(&step_ctx.local_run_state)?;
            Ok(WorkerStepDecision::Complete(WorkerStepOutput {
                artifacts: vec![ArtifactInputSpec {
                    step_id,
                    artifact_kind,
                    filename,
                    mime_type,
                    payload,
                    provenance: None,
                }],
                llm_calls: 0,
                tool_calls: 0,
                steps_completed: step_ctx.dag_actions_completed,
                steps_total: step_ctx.dag_actions_total,
                callback_operations_completed: 1,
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
            artifact_kind,
            filename,
            artifact_json,
        } => {
            let sid = step_id.unwrap_or_else(|| String::from("step_1"));
            validate_step_identifier(&sid, "step_id")?;
            let artifacts = match artifact_json {
                Some(val) => {
                    let fname = filename.unwrap_or_else(|| String::from("artifact.json"));
                    validate_artifact_filename(&fname)?;
                    vec![ArtifactInputSpec {
                        step_id: sid,
                        artifact_kind: artifact_kind.unwrap_or(ArtifactKind::Report),
                        filename: fname,
                        mime_type: String::from("application/json"),
                        payload: serde_json::to_vec(&val)?,
                        provenance: None,
                    }]
                }
                None => Vec::new(),
            };
            WorkerStepDecision::Complete(WorkerStepOutput {
                artifacts,
                llm_calls: 0,
                tool_calls: 0,
                steps_completed: 0,
                steps_total: 0,
                callback_operations_completed: 1,
            })
        }
        CliStepActionDescriptor::RequireApproval(req) => {
            validate_sanitized_action_payload(&req.action_payload)?;
            WorkerStepDecision::RequireApproval(Box::new(PendingApprovalSpec {
                approval_request_id: req.approval_request_id,
                action_id: req.action_id,
                previous_evaluation_id: req.previous_evaluation_id,
                action_canonical_digest: req.action_canonical_digest,
                guard_approval_digest: req.guard_approval_digest,
                approval_expires_at: req.approval_expires_at,
                connector_id: req.connector_id,
                step_id: req.step_id,
                action_verb: req.action_verb,
                target_scope: req.target_scope,
                action_payload: req.action_payload,
                local_state_cursor: req.local_state_cursor,
            }))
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
        |step_ctx| async move {
            let mut decision = decision;
            if let WorkerStepDecision::Complete(ref mut output) = decision {
                validate_worker_step_completion_state(&step_ctx.local_run_state)?;
                output.steps_completed = step_ctx.dag_actions_completed;
                output.steps_total = step_ctx.dag_actions_total;
                output.callback_operations_completed = 1;
            }
            Ok(decision)
        },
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
        load_config_and_options(&args.aifm_config, explicit_socket, timeout, None)?;
    if let Some(ref resume_path) = args.resume_journal {
        assert_not_under_claude(resume_path)?;
    }
    if let Some(ref ckpt_path) = args.checkpoint_journal {
        assert_not_under_claude(ckpt_path)?;
    }
    let resume_options = WorkerResumeOptions {
        bootstrap: bootstrap_options,
        pod_uid: args.pod_uid.clone(),
        checkpoint_digest: args.checkpoint_digest.clone(),
        connector_id: args.connector_id.clone(),
        tool_proxy_endpoint: args.tool_proxy_endpoint.clone(),
        resume_journal_path: args.resume_journal.clone(),
        checkpoint_journal_path: args.checkpoint_journal.clone(),
    };
    let outcome = run_worker_resume_with_options(&cfg, resume_options, current_unix_secs).await?;
    Ok(serde_json::to_value(&outcome)?)
}

/// Exécute `unleash worker pair (--hector-intent-file <path|-> | --hector-intent-stdin) --endpoint <url> --state-dir <dir>`.
///
/// Strictement sortant (`0` socket d'écoute), refuse `.claude/` et persiste en `0600`.
///
/// # Errors
/// Retourne [`CliError::InvalidArgument`] si `--socket` est fourni, ou [`CliError::Bootstrap`]
/// en cas d'argument, chemin `.claude/`, permissions non `0600`/`0400` ou réponse d'appairage invalide.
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
    let pairing_ref: RedactedPairingRef = if args.hector_intent_stdin {
        read_hector_intent_stdin()?
    } else if let Some(ref path) = args.hector_intent_file {
        if path == Path::new("-") {
            read_hector_intent_stdin()?
        } else {
            assert_not_under_claude(path)?;
            read_hector_intent_file(path)?
        }
    } else {
        return Err(CliError::InvalidArgument(String::from(
            "`unleash worker pair` requiert --hector-intent-file <path|-> ou --hector-intent-stdin",
        )));
    };
    let req = WorkerPairRequest {
        pairing_ref,
        endpoint_url: args.endpoint.clone(),
        state_dir: args.state_dir.clone(),
        server_ca_pem_path: args.ca_pem.clone(),
    };
    let outcome = run_worker_pair(&req, current_unix_secs).await?;
    Ok(serde_json::to_value(&outcome)?)
}

/// Exécute `unleash worker llm-relay` (`POST /internal/v1/worker-missions/llm-relay`, `AUD-UNL-009`).
///
/// # Errors
/// Retourne [`CliError::InvalidArgument`] si `capability` ou le fichier prompt est invalide, ou
/// [`CliError::Bootstrap`] en cas d'interdiction souveraine (`allow_external=false`), d'erreur
/// transport ou de violation d'intégrité.
pub async fn run_llm_relay(
    args: &WorkerLlmRelayArgs,
    explicit_socket: Option<&Path>,
) -> Result<Value, CliError> {
    if explicit_socket.is_some() {
        return Err(CliError::InvalidArgument(String::from(
            "--socket ne s'applique pas à `unleash worker llm-relay` (relais HTTPS mTLS C14 uniquement)",
        )));
    }
    assert_not_under_claude(&args.aifm_config)?;
    assert_not_under_claude(&args.prompt_file)?;
    let capability = match args.capability.as_str() {
        "generate" => LlmRelayCapability::Generate,
        "embed" => LlmRelayCapability::Embed,
        "rerank" => LlmRelayCapability::Rerank,
        "judge_jev" => LlmRelayCapability::JudgeJev,
        other => {
            return Err(CliError::InvalidArgument(format!(
                "capability llm-relay invalide '{other}' (attendu : generate|embed|rerank|judge_jev)"
            )));
        }
    };
    let prompt_bytes = read_confined_cli_input_file(
        &args.prompt_file,
        unleash_aifm_bootstrap::MAX_LLM_RELAY_REQUEST_BYTES,
        "prompt_file",
    )?;
    let prompt = String::from_utf8(prompt_bytes).map_err(|_| {
        CliError::InvalidArgument(String::from(
            "prompt_file doit être un fichier UTF-8 valide",
        ))
    })?;
    let cfg = WorkerBootstrapConfig::load_from_path(&args.aifm_config)?;
    let outcome = run_worker_llm_relay(
        &cfg,
        WorkerLlmRelayOptions {
            step_id: args.step_id.clone(),
            capability,
            prompt,
            documents: None,
            max_output_tokens: args.max_output_tokens,
            provider_id: args.provider_id.clone(),
        },
    )
    .await?;
    Ok(serde_json::to_value(&outcome)?)
}

fn batch_disposition(
    outcomes: &BTreeMap<u32, ItemDisposition>,
    index: u32,
) -> Result<ItemDisposition, BootstrapError> {
    outcomes
        .get(&index)
        .cloned()
        .ok_or_else(|| BootstrapError::IntegrityViolation {
            reason: format!("résultat absent pour item_index={index} dans --item-outcomes-file"),
        })
}

#[test]
fn m37_batch_requires_a_result_for_each_executed_item() {
    let result = ItemDisposition::Succeeded {
        result_sha256: format!("sha256:{}", "b".repeat(64)),
    };
    let mut outcomes = BTreeMap::new();
    assert!(batch_disposition(&outcomes, 0).is_err());
    outcomes.insert(0, result.clone());
    assert_eq!(batch_disposition(&outcomes, 0).unwrap(), result);
    assert!(batch_disposition(&outcomes, 1).is_err());
    let unknown = ItemDisposition::OutcomeUnknown {
        action_id: "action-1".into(),
        reconciliation_ref: "receipt-1".into(),
    };
    outcomes.insert(1, unknown.clone());
    assert_eq!(batch_disposition(&outcomes, 1).unwrap(), unknown);
}

#[tokio::test]
async fn astra_026_cli_rejects_a_circuit_breaker_skip_in_outcomes_file() {
    let dir = unleash_testkit::local_test_dir("astra-026").unwrap();
    let file = dir.path().join("outcomes.json");
    std::fs::write(&file, br#"{"0":{"status":"skipped_circuit_open"}}"#).unwrap();
    let err = run_batch(
        &WorkerBatchArgs {
            aifm_config: dir.path().join("unused-config.json"),
            shard_id: Uuid::from_u128(1),
            pod_uid: None,
            resume_after_index: None,
            item_outcomes_file: Some(file),
        },
        None,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, CliError::InvalidArgument(ref message) if message.contains("skipped_circuit_open")),
        "unexpected CLI error: {err}"
    );
}

/// Exécute `unleash worker batch` (`ADR-26` : `/shard-context` -> `/item-commit` -> `/batch-report`, `AUD-UNL-011`).
///
/// # Errors
/// Retourne [`CliError::InvalidArgument`] si un argument ou fichier d'issues est invalide, ou
/// [`CliError::Bootstrap`] en cas d'échec réseau ou contractuel.
pub async fn run_batch(
    args: &WorkerBatchArgs,
    explicit_socket: Option<&Path>,
) -> Result<Value, CliError> {
    if explicit_socket.is_some() {
        return Err(CliError::InvalidArgument(String::from(
            "--socket ne s'applique pas à `unleash worker batch` (pipeline HTTPS mTLS C12 uniquement)",
        )));
    }
    assert_not_under_claude(&args.aifm_config)?;
    let outcomes_map: BTreeMap<u32, ItemDisposition> = match args.item_outcomes_file {
        Some(ref path) => {
            assert_not_under_claude(path)?;
            let raw = read_confined_cli_input_file(
                path,
                MAX_STEP_ACTION_FILE_BYTES,
                "item_outcomes_file",
            )?;
            let text = String::from_utf8(raw).map_err(|_| {
                CliError::InvalidArgument(String::from(
                    "item_outcomes_file doit être un JSON UTF-8 valide",
                ))
            })?;
            let parsed: BTreeMap<String, ItemDisposition> =
                from_json_str_strict(&text).map_err(|err| {
                    CliError::InvalidArgument(format!("item_outcomes_file invalide : {err}"))
                })?;
            let mut mapped = BTreeMap::new();
            for (k, v) in parsed {
                let idx = k.parse::<u32>().map_err(|_| {
                    CliError::InvalidArgument(format!(
                        "clé item_index invalide dans item_outcomes_file : '{k}'"
                    ))
                })?;
                if k != idx.to_string() {
                    return Err(CliError::InvalidArgument(String::from(
                        "item_index doit être un entier décimal canonique",
                    )));
                }
                v.validate_executor_outcome()
                    .map_err(|error| CliError::InvalidArgument(error.to_string()))?;
                mapped.insert(idx, v);
            }
            mapped
        }
        None => BTreeMap::new(),
    };

    let cfg = WorkerBootstrapConfig::load_from_path(&args.aifm_config)?;
    let outcome = run_worker_batch_shard(
        &cfg,
        WorkerBatchOptions {
            shard_id: args.shard_id,
            pod_uid: args.pod_uid.clone(),
            resume_after_index: args.resume_after_index,
        },
        |item| batch_disposition(&outcomes_map, item.item_index),
        current_unix_secs,
    )
    .await?;
    Ok(serde_json::to_value(&outcome)?)
}

fn load_config_and_options(
    aifm_config: &Path,
    explicit_socket: Option<&Path>,
    timeout: Duration,
    cli_run_observe_timeout_ms: Option<u64>,
) -> Result<(WorkerBootstrapConfig, BootstrapOptions), CliError> {
    assert_not_under_claude(aifm_config)?;
    let cli_observe = cli_run_observe_timeout_ms
        .map(validate_run_observe_timeout_ms)
        .transpose()?;
    let cfg = WorkerBootstrapConfig::load_from_path(aifm_config)?;
    if let Some(socket_path) = explicit_socket {
        validate_socket_matches_rendezvous(socket_path, cfg.rendezvous_dir())?;
    }
    let mut options = BootstrapOptions {
        ipc_timeout: timeout,
        ..BootstrapOptions::default()
    };
    if let Some(dur) = cli_observe.or_else(|| cfg.run_observe_timeout()) {
        options.run_observe_timeout = dur;
    }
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

pub(crate) fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod opus_031_web_research_tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn opus_031_web_research_refuses_missing_https_proxy_without_io() {
        let env = |k: &str| match k {
            "AIGUARD_WORKER_EGRESS_MODE" => Some(String::from("c12-and-web-permits")),
            _ => None,
        };
        let err = execute_web_research_fetch_with_env("https://docs.example.org/guide", &env)
            .await
            .unwrap_err();
        assert!(
            matches!(err, CliError::Bootstrap(BootstrapError::ConfigValidation { ref reason }) if reason.contains("HTTPS_PROXY")),
            "expected ConfigValidation for missing HTTPS_PROXY, got: {err}"
        );
    }

    #[tokio::test]
    async fn opus_031_web_research_refuses_non_web_egress_mode_without_io() {
        let env = |k: &str| match k {
            "AIGUARD_WORKER_EGRESS_MODE" => Some(String::from("c12-only")),
            "HTTPS_PROXY" => Some(String::from("http://127.0.0.1:3128")),
            _ => None,
        };
        let err = execute_web_research_fetch_with_env("https://docs.example.org/guide", &env)
            .await
            .unwrap_err();
        assert!(
            matches!(err, CliError::Bootstrap(BootstrapError::ConfigValidation { ref reason }) if reason.contains("c12-and-web-permits")),
            "expected ConfigValidation for wrong egress mode, got: {err}"
        );
    }

    #[tokio::test]
    async fn opus_031_web_research_upstream_403_produces_egress_denied_artifact_with_empty_sources()
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 13\r\nConnection: close\r\n\r\negress_denied",
                    )
                    .await;
            }
        });

        let proxy_url = format!("http://{addr}");
        let env = |k: &str| match k {
            "AIGUARD_WORKER_EGRESS_MODE" => Some(String::from("c12-and-web-permits")),
            "HTTPS_PROXY" => Some(proxy_url.clone()),
            _ => None,
        };
        let outcome = execute_web_research_fetch_with_env("https://blocked.example.org/doc", &env)
            .await
            .unwrap();
        assert!(outcome.denied);
        assert_eq!(
            outcome.artifact.get("schema_version"),
            Some(&serde_json::json!("unleash.worker.web-fetch-artifact.v1"))
        );
        assert_eq!(
            outcome.artifact.get("status"),
            Some(&serde_json::json!("egress_denied"))
        );
        assert_eq!(
            outcome.artifact.get("http_status"),
            Some(&serde_json::json!(403))
        );
        assert_eq!(
            outcome.artifact.get("sources"),
            Some(&serde_json::json!([]))
        );
        task.abort();
    }

    fn generate_test_docs_cert(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
        use std::process::Command;

        let openssl = if Path::new("/usr/bin/openssl").is_file() {
            "/usr/bin/openssl"
        } else {
            "openssl"
        };
        std::fs::write(
            dir.join("ext.cnf"),
            "[req]\ndistinguished_name=dn\n[dn]\n\
             [ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n\
             [v3_srv]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:docs.example.org\n",
        )
        .unwrap();
        let run_ssl = |args: &[&str]| {
            let out = Command::new(openssl)
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_ssl(&[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            "ca.key",
        ]);
        run_ssl(&[
            "req",
            "-new",
            "-x509",
            "-key",
            "ca.key",
            "-out",
            "ca.crt",
            "-days",
            "1",
            "-subj",
            "/CN=Unleash-OPUS031-Test-CA",
            "-config",
            "ext.cnf",
            "-extensions",
            "ca",
        ]);
        run_ssl(&[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            "srv.key",
        ]);
        run_ssl(&[
            "req",
            "-new",
            "-key",
            "srv.key",
            "-out",
            "srv.csr",
            "-subj",
            "/CN=docs.example.org",
            "-config",
            "ext.cnf",
        ]);
        run_ssl(&[
            "x509",
            "-req",
            "-in",
            "srv.csr",
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            "srv.crt",
            "-days",
            "1",
            "-sha256",
            "-extfile",
            "ext.cnf",
            "-extensions",
            "v3_srv",
        ]);
        (dir.join("ca.crt"), dir.join("srv.crt"), dir.join("srv.key"))
    }

    fn spawn_test_https_connect_proxy(
        dir: &Path,
    ) -> (unleash_testkit::OwnedChild, u16, PathBuf, PathBuf) {
        use std::io::BufRead as _;
        use std::process::{Command, Stdio};

        let (ca_path, crt_path, key_path) = generate_test_docs_cert(dir);
        let seen_file = dir.join("seen.txt");
        let py_script = dir.join("connect_proxy.py");
        std::fs::write(
            &py_script,
            concat!(
                "import socket, ssl, sys\n",
                "cert, key, seen_path = sys.argv[1], sys.argv[2], sys.argv[3]\n",
                "srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)\n",
                "srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n",
                "srv.bind(('127.0.0.1', 0))\n",
                "srv.listen(4)\n",
                "print(srv.getsockname()[1], flush=True)\n",
                "conn, _ = srv.accept()\n",
                "head = b''\n",
                "while b'\\r\\n\\r\\n' not in head:\n",
                "    chunk = conn.recv(4096)\n",
                "    if not chunk:\n",
                "        break\n",
                "    head += chunk\n",
                "open(seen_path, 'wb').write(head)\n",
                "conn.sendall(b'HTTP/1.1 200 Connection Established\\r\\n\\r\\n')\n",
                "ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)\n",
                "ctx.minimum_version = ssl.TLSVersion.TLSv1_2\n",
                "ctx.load_cert_chain(cert, key)\n",
                "tls = ctx.wrap_socket(conn, server_side=True)\n",
                "req = b''\n",
                "while b'\\r\\n\\r\\n' not in req:\n",
                "    chunk = tls.recv(4096)\n",
                "    if not chunk:\n",
                "        break\n",
                "    req += chunk\n",
                "tls.sendall(b'HTTP/1.1 200 OK\\r\\nContent-Type: text/plain\\r\\nContent-Length: 21\\r\\nConnection: close\\r\\n\\r\\nmediated-web-response')\n",
                "try:\n",
                "    tls.unwrap()\n",
                "except Exception:\n",
                "    pass\n",
                "tls.close()\n",
                "srv.close()\n",
            ),
        )
        .unwrap();
        let child = Command::new("python3")
            .args([
                py_script.to_str().unwrap(),
                crt_path.to_str().unwrap(),
                key_path.to_str().unwrap(),
                seen_file.to_str().unwrap(),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut owned = unleash_testkit::OwnedChild::new(child);
        let mut line = String::new();
        let mut reader = std::io::BufReader::new(owned.stdout.take().unwrap());
        reader.read_line(&mut line).unwrap();
        let port: u16 = line.trim().parse().unwrap();
        (owned, port, ca_path, seen_file)
    }

    #[tokio::test]
    async fn opus_031_web_research_upstream_200_fetches_via_chained_local_proxy_without_direct_dial()
     {
        let dir = unleash_testkit::local_test_dir("opus-031-https-200").unwrap();
        let (owned, port, crt_path, seen_file) = spawn_test_https_connect_proxy(dir.path());
        let proxy_url = format!("http://127.0.0.1:{port}");
        let ca_path = crt_path.display().to_string();
        let env = |k: &str| match k {
            "AIGUARD_WORKER_EGRESS_MODE" => Some(String::from("c12-and-web-permits")),
            "HTTPS_PROXY" => Some(proxy_url.clone()),
            "AIGUARD_WEB_EGRESS_CA_FILE" => Some(ca_path.clone()),
            _ => None,
        };
        let outcome = execute_web_research_fetch_with_env("https://docs.example.org/article", &env)
            .await
            .unwrap();
        assert!(!outcome.denied);
        assert_eq!(
            outcome.artifact.get("status"),
            Some(&serde_json::json!("ok"))
        );
        assert_eq!(
            outcome.artifact.get("http_status"),
            Some(&serde_json::json!(200))
        );
        assert_eq!(
            outcome.artifact.pointer("/sources/0/excerpt"),
            Some(&serde_json::json!("mediated-web-response"))
        );
        let seen_head = std::fs::read_to_string(&seen_file).unwrap();
        assert!(
            seen_head.starts_with("CONNECT docs.example.org:443 "),
            "expected CONNECT tunnel, observed: {seen_head:?}"
        );
        drop(owned);
    }
}
