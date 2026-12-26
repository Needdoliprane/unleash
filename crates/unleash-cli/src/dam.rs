// SPDX-License-Identifier: Apache-2.0
//! Sous-commandes CLI opt-in `unleash dam` pour le connecteur natif mandaté
//! `Unleash <-> OVPT-DAM` (`INT-015`, `INT-T11`, mTLS + RFC 9421 Ed25519 sur `:3443`).
//!
//! N'expose jamais de secret, clé privée ni credential S3/SMB.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};
use unleash_connectors::{
    ConnectorError, DamActorContext, DamAuthzTuple, DamGrantExecuteInput, DamGrantExecutionLedger,
    DamGrantExecutionOutcome, DamGrantOperation, DamGrantProposal, DamMandatedGrant, OvptDamConfig,
    OvptDamConnector, SystemConnectorClock,
};
use unleash_domain::{ClockPort as _, TimestampMs};
use uuid::Uuid;

use crate::{CliError, DamOperationWithPersistenceFailureError, DamReceiptMissingError};

/// Sous-commandes du connecteur natif mandaté `OVPT-DAM` (`INT-015` / `INT-T11`).
#[derive(Debug, Subcommand)]
pub enum DamCommand {
    /// Interroge `GET /service/v1/integrations/capabilities` (mTLS + RFC 9421 + vérification signature réponse).
    Capabilities(DamBridgeArgs),
    /// Interroge `POST /service/v1/workspaces/{ws}/authorization/check` pour un asset/action.
    CheckAuthz(DamCheckAuthzArgs),
    /// Exécute une action mandatée bornée (`grants/execute`) avec registre durable `INT-T11`.
    ExecuteGrant(Box<DamExecuteGrantArgs>),
    /// Réconcilie une exécution `OutcomeUnknown` après redémarrage (`INT-T11`).
    ReconcileGrant(DamReconcileGrantArgs),
}

/// Arguments communs de localisation du répertoire PKI monté (`Secret/unleash-dam-bridge`).
#[derive(Debug, Clone, Args)]
pub struct DamBridgeArgs {
    /// Répertoire contenant `dam-ca.crt`, `client.crt`, `client.key`, `signing.key`, `dam-response.pub`.
    #[arg(long)]
    pub bridge_dir: Option<PathBuf>,
}

impl DamBridgeArgs {
    /// Résout le répertoire PKI DAM (option CLI -> `UNLEASH_DAM_BRIDGE_DIR` -> `/run/unleashd/dam-bridge`).
    #[must_use]
    pub fn resolve_dir(&self) -> PathBuf {
        self.bridge_dir
            .clone()
            .or_else(|| std::env::var_os("UNLEASH_DAM_BRIDGE_DIR").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/run/unleashd/dam-bridge"))
    }
}

/// Opération CLI autorisée pour `unleash dam`.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum DamCliOperation {
    /// Lecture des métadonnées d'une version immuable.
    ReadMetadata,
    /// Lecture du manifeste de contenu (zéro credential S3/SMB).
    ReadContent,
    /// Proposition de métadonnée soumise à approbation humaine.
    ProposeMetadata,
}

impl From<DamCliOperation> for DamGrantOperation {
    fn from(op: DamCliOperation) -> Self {
        match op {
            DamCliOperation::ReadMetadata => Self::ReadMetadata,
            DamCliOperation::ReadContent => Self::ReadContent,
            DamCliOperation::ProposeMetadata => Self::ProposeMetadata,
        }
    }
}

/// Arguments pour `unleash dam check-authz`.
#[derive(Debug, Clone, Args)]
pub struct DamCheckAuthzArgs {
    /// Options PKI du pont DAM.
    #[command(flatten)]
    pub bridge: DamBridgeArgs,
    /// Identifiant du workspace DAM cible.
    #[arg(long)]
    pub workspace_id: Uuid,
    /// Identifiant de tenant UUID.
    #[arg(long)]
    pub tenant_id: Uuid,
    /// Émetteur OIDC de l'acteur.
    #[arg(long)]
    pub actor_iss: String,
    /// Sujet OIDC de l'acteur.
    #[arg(long)]
    pub actor_sub: String,
    /// Identifiant de l'asset cible.
    #[arg(long)]
    pub asset_id: Uuid,
    /// Version optionnelle de l'asset.
    #[arg(long)]
    pub version_id: Option<Uuid>,
    /// Opération vérifiée.
    #[arg(long, value_enum, default_value_t = DamCliOperation::ReadMetadata)]
    pub operation: DamCliOperation,
}

/// Arguments pour `unleash dam execute-grant`.
#[derive(Debug, Clone, Args)]
pub struct DamExecuteGrantArgs {
    /// Options PKI du pont DAM.
    #[command(flatten)]
    pub bridge: DamBridgeArgs,
    /// Chemin du registre JSON durable `INT-T11` (créé ou mis à jour atomiquement).
    #[arg(long)]
    pub ledger_file: PathBuf,
    /// Identifiant du workspace DAM cible.
    #[arg(long)]
    pub workspace_id: Uuid,
    /// Identifiant du mandat DAM borné.
    #[arg(long)]
    pub grant_id: Uuid,
    /// Identifiant de run Unleash.
    #[arg(long)]
    pub run_id: String,
    /// Identifiant de tenant UUID.
    #[arg(long)]
    pub tenant_id: Uuid,
    /// Émetteur OIDC de l'acteur.
    #[arg(long)]
    pub actor_iss: String,
    /// Sujet OIDC de l'acteur.
    #[arg(long)]
    pub actor_sub: String,
    /// Identifiant de l'asset cible.
    #[arg(long)]
    pub asset_id: Uuid,
    /// Identifiant de la version immuable cible.
    #[arg(long)]
    pub version_id: Uuid,
    /// Opération mandatée.
    #[arg(long, value_enum)]
    pub operation: DamCliOperation,
    /// Classification déclarée.
    #[arg(long, default_value = "internal")]
    pub classification: String,
    /// Empreinte SHA-256 (64 hex) des paramètres approuvés.
    #[arg(long)]
    pub parameters_hash: String,
    /// Clé d'idempotence obligatoire.
    #[arg(long)]
    pub idempotency_key: String,
    /// Plafond d'actions du mandat local si nouvellement enregistré.
    #[arg(long, default_value_t = 10)]
    pub max_actions: u32,
    /// Plafond d'octets du mandat local.
    #[arg(long, default_value_t = 1_048_576)]
    pub max_bytes: u64,
    /// Durée de validité du mandat en secondes à compter de maintenant.
    #[arg(long, default_value_t = 300)]
    pub ttl_secs: i64,
    /// Volume d'octets de cette exécution.
    #[arg(long, default_value_t = 0)]
    pub bytes: u64,
    /// Identifiant du champ catalogue pour `propose_metadata`.
    #[arg(long)]
    pub proposal_field_id: Option<Uuid>,
    /// Valeur JSON de la proposition pour `propose_metadata`.
    #[arg(long)]
    pub proposal_value_json: Option<String>,
    /// Provenance de la proposition pour `propose_metadata`.
    #[arg(long)]
    pub proposal_provenance: Option<String>,
}

/// Arguments pour `unleash dam reconcile-grant`.
#[derive(Debug, Clone, Args)]
pub struct DamReconcileGrantArgs {
    /// Options PKI du pont DAM.
    #[command(flatten)]
    pub bridge: DamBridgeArgs,
    /// Chemin du registre JSON durable `INT-T11`.
    #[arg(long)]
    pub ledger_file: PathBuf,
    /// Identifiant de tenant UUID.
    #[arg(long)]
    pub tenant_id: Uuid,
    /// Émetteur OIDC de l'acteur.
    #[arg(long)]
    pub actor_iss: String,
    /// Sujet OIDC de l'acteur.
    #[arg(long)]
    pub actor_sub: String,
    /// Clé d'idempotence à réconcilier.
    #[arg(long)]
    pub idempotency_key: String,
}

/// Contexte d'inspection pour finaliser la persistance locale d'une commande `unleash dam`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamReceiptInspectionContext {
    /// Nom canonique de la sous-commande DAM (`execute-grant` ou `reconcile-grant`).
    pub operation: &'static str,
    /// Clé d'idempotence transmise lors de l'opération DAM.
    pub idempotency_key: String,
    /// Identifiant du mandat DAM concerné lorsqu'il est connu.
    pub grant_id: Option<Uuid>,
    /// Chemin du registre JSON local où la persistance atomique est tentée.
    pub ledger_file: PathBuf,
}

/// Persiste atomiquement le registre DAM local puis finalise le résultat CLI (`BARB2-188`).
///
/// # Errors
/// Retourne [`CliError::DamReceiptMissing`], [`CliError::Connector`] ou
/// [`CliError::DamOperationWithPersistenceFailure`] selon l'issue distante et la persistance locale.
pub fn finalize_dam_grant_command(
    ledger: &DamGrantExecutionLedger,
    ctx: DamReceiptInspectionContext,
    res: Result<DamGrantExecutionOutcome, ConnectorError>,
) -> Result<Value, CliError> {
    let saved = ledger.save_atomic(&ctx.ledger_file);
    match (res, saved) {
        (Ok(outcome), Ok(())) => Ok(json!({
            "outcome": outcome,
            "audit_entries": ledger.audit_log().len(),
        })),
        (Ok(outcome), Err(source)) => {
            let (correlation_id, outcome_kind, outcome_status, evaluation_id, audit_ref) =
                match outcome {
                    DamGrantExecutionOutcome::Executed {
                        status,
                        correlation_id,
                        ..
                    } => (correlation_id, "executed", status, None, None),
                    DamGrantExecutionOutcome::GuardApprovalRequired {
                        correlation_id,
                        evaluation_id,
                        audit_ref,
                        ..
                    } => (
                        correlation_id,
                        "guard_approval_required",
                        409,
                        Some(evaluation_id),
                        Some(audit_ref),
                    ),
                };
            Err(CliError::DamReceiptMissing(Box::new(
                DamReceiptMissingError {
                    operation: ctx.operation,
                    idempotency_key: ctx.idempotency_key,
                    grant_id: ctx.grant_id,
                    correlation_id,
                    outcome_kind,
                    outcome_status,
                    evaluation_id,
                    audit_ref,
                    ledger_file: ctx.ledger_file,
                    source,
                },
            )))
        }
        (Err(primary), Ok(())) => Err(CliError::Connector(primary)),
        (Err(primary), Err(persistence_error)) => {
            Err(CliError::DamOperationWithPersistenceFailure(Box::new(
                DamOperationWithPersistenceFailureError {
                    operation: ctx.operation,
                    idempotency_key: ctx.idempotency_key,
                    grant_id: ctx.grant_id,
                    ledger_file: ctx.ledger_file,
                    primary,
                    persistence_error,
                },
            )))
        }
    }
}

/// Exécute une sous-commande `unleash dam` (mTLS + RFC 9421 Ed25519).
///
/// # Errors
/// Retourne [`CliError::Connector`], [`CliError::DamReceiptMissing`],
/// [`CliError::DamOperationWithPersistenceFailure`] ou [`CliError::InvalidArgument`] en mode
/// fail-closed.
pub async fn run_dam_command(action: &DamCommand) -> Result<Value, CliError> {
    let clock = Arc::new(SystemConnectorClock);
    match action {
        DamCommand::Capabilities(args) => {
            let bridge_dir = args.resolve_dir();
            let cfg = OvptDamConfig::from_env_and_dir(&bridge_dir, clock)?;
            let dam_url = cfg.dam_url().as_str().to_owned();
            let key_id = cfg.key_id().to_owned();
            let connector = OvptDamConnector::new(cfg)?;
            let caps = connector.get_capabilities().await?;
            Ok(json!({
                "status": "ok",
                "dam_url": dam_url,
                "key_id": key_id,
                "response_signature_verified": true,
                "capabilities": caps,
            }))
        }
        DamCommand::CheckAuthz(args) => {
            let bridge_dir = args.bridge.resolve_dir();
            let cfg = OvptDamConfig::from_env_and_dir(&bridge_dir, clock)?;
            let connector = OvptDamConnector::new(cfg)?;
            let actor = DamActorContext::new(&args.actor_iss, &args.actor_sub, args.tenant_id)?;
            let resp = connector
                .authorization_check(
                    args.workspace_id,
                    &actor,
                    &[DamAuthzTuple {
                        asset_id: args.asset_id,
                        version_id: args.version_id,
                        action: args.operation.into(),
                    }],
                )
                .await?;
            Ok(serde_json::to_value(resp)?)
        }
        DamCommand::ExecuteGrant(args) => run_execute_grant(args, clock).await,
        DamCommand::ReconcileGrant(args) => {
            let bridge_dir = args.bridge.resolve_dir();
            let cfg = OvptDamConfig::from_env_and_dir(&bridge_dir, clock)?;
            let connector = OvptDamConnector::new(cfg)?;
            let actor = DamActorContext::new(&args.actor_iss, &args.actor_sub, args.tenant_id)?;
            let mut ledger = DamGrantExecutionLedger::load(&args.ledger_file)?;
            let res = connector
                .reconcile_mandated_grant(&mut ledger, &actor, &args.idempotency_key)
                .await;
            let grant_id = ledger
                .execution(&args.idempotency_key)
                .map(|r| r.input.grant_id);
            finalize_dam_grant_command(
                &ledger,
                DamReceiptInspectionContext {
                    operation: "reconcile-grant",
                    idempotency_key: args.idempotency_key.clone(),
                    grant_id,
                    ledger_file: args.ledger_file.clone(),
                },
                res,
            )
        }
    }
}

async fn run_execute_grant(
    args: &DamExecuteGrantArgs,
    clock: Arc<SystemConnectorClock>,
) -> Result<Value, CliError> {
    let now_ms = clock.now_ms();
    let bridge_dir = args.bridge.resolve_dir();
    let cfg = OvptDamConfig::from_env_and_dir(&bridge_dir, clock)?;
    let connector = OvptDamConnector::new(cfg)?;
    let actor = DamActorContext::new(&args.actor_iss, &args.actor_sub, args.tenant_id)?;
    let op: DamGrantOperation = args.operation.into();

    let mut ledger = if args.ledger_file.exists() {
        DamGrantExecutionLedger::load(&args.ledger_file)?
    } else {
        DamGrantExecutionLedger::default()
    };
    if ledger.grant(args.grant_id).is_none() {
        let expires_at = TimestampMs::new(
            now_ms
                .as_i64()
                .saturating_add(args.ttl_secs.saturating_mul(1_000)),
        );
        let grant = DamMandatedGrant::new(
            args.grant_id,
            args.workspace_id,
            &args.run_id,
            BTreeSet::from([op]),
            BTreeSet::from([args.asset_id]),
            args.max_actions,
            args.max_bytes,
            expires_at,
            false,
        )?;
        ledger.register_grant(grant);
    }

    let (fields, proposal) = if op == DamGrantOperation::ProposeMetadata {
        let field_id = args.proposal_field_id.ok_or_else(|| {
            CliError::InvalidArgument(
                "--proposal-field-id est requis pour propose-metadata".to_owned(),
            )
        })?;
        let val_raw = args.proposal_value_json.as_deref().ok_or_else(|| {
            CliError::InvalidArgument(
                "--proposal-value-json est requis pour propose-metadata".to_owned(),
            )
        })?;
        let value: Value = serde_json::from_str(val_raw)?;
        let provenance = args
            .proposal_provenance
            .clone()
            .unwrap_or_else(|| format!("unleash:{}", args.run_id));
        (
            vec![field_id.to_string()],
            Some(DamGrantProposal {
                field_id,
                value,
                provenance,
            }),
        )
    } else {
        (Vec::new(), None)
    };

    let input = DamGrantExecuteInput {
        workspace_id: args.workspace_id,
        grant_id: args.grant_id,
        run_id: args.run_id.clone(),
        asset_id: args.asset_id,
        version_id: args.version_id,
        operation: op,
        fields,
        classification: args.classification.clone(),
        parameters_hash: args.parameters_hash.clone(),
        bytes: args.bytes,
        proposal,
        idempotency_key: args.idempotency_key.clone(),
    };
    let res = connector
        .execute_mandated_grant(&mut ledger, &actor, &input)
        .await;
    finalize_dam_grant_command(
        &ledger,
        DamReceiptInspectionContext {
            operation: "execute-grant",
            idempotency_key: args.idempotency_key.clone(),
            grant_id: Some(args.grant_id),
            ledger_file: args.ledger_file.clone(),
        },
        res,
    )
}
