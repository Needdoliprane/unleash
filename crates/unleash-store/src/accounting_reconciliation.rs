// SPDX-License-Identifier: Apache-2.0
//! Rapprochement durable capacité/budgets (`AccountingMismatch`, `REQ-REC-006`).
//!
//! Vérifie la cohérence entre les compteurs agrégés (`budget_accounts`, `capacity_pools`) et
//! leurs réservations actives (`budget_reservations`, `capacity_reservations`, propriétaires
//! d'exécution et d'allocations). En cas de divergence, gèle uniquement les pools impactés
//! via alerte bloquante `accounting_mismatch` sans effacer de coût inconnu ni libérer
//! arbitrairement de réservation active, et permet une réparation explicite et auditée.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use unleash_domain::{
    ActorId, AuthorityGeneration, CommandId, MicrosAmount, PoolId, ProjectId, RequestId, Revision,
    TimestampMs,
};
use unleash_protocol::{CommandReceipt, ReceiptState, Sensitivity, canonical_sha256};

use crate::budgets::tx_global_execution_pool_id;
use crate::commands::read_daemon_state_tx;
use crate::config::{StoreConfig, WriteCriticality};
use crate::conversations::{TxCommandMeta, check_command_replay_tx, commit_event_and_receipt_tx};
use crate::error::StoreError;
use crate::mechanical_replay::append_internal_event;
use crate::policies_secrets::{
    AlertSeverity, CallerAuthority, CallerRole, NewAlertSpec, record_alert_tx,
    require_human_decider,
};
use crate::store::UnleashStore;

/// Catégorie d'écart comptable détecté lors du rapprochement durable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountingDivergenceKind {
    /// `budget_accounts.reserved_micros` diverge de la somme des réservations `held`/`unknown`.
    BudgetReservedMismatch,
    /// `budget_accounts.spent_micros` diverge de la somme des réservations `settled`.
    BudgetSpentMismatch,
    /// Réservation active dans `capacity_reservations` sans propriétaire actif ou avec propriétaire terminal.
    OrphanCapacityReservation,
    /// Invariant de capacité du pool violé (occupation > limite effective, limite > hard ou non gelée).
    CapacityPoolInvariantMismatch,
}

/// Détail d'une divergence comptable détectée entre agrégat et réservations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountingDivergence {
    /// Catégorie de l'écart détecté.
    pub kind: AccountingDivergenceKind,
    /// Type de sujet (`budget_account`, `capacity_pool` ou `capacity_reservation`).
    pub subject_kind: String,
    /// Identifiant du sujet concerné.
    pub subject_id: String,
    /// Pool impacté devant être gelé le cas échéant.
    pub impacted_pool_id: Option<PoolId>,
    /// Valeur stockée ou occupation observée.
    pub observed_value: i64,
    /// Valeur attendue recalculée depuis les réservations et propriétaires.
    pub expected_value: i64,
    /// Explication diagnostique sans secret.
    pub detail: String,
}

/// Résultat d'inspection du rapprochement capacité/budgets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountingReconciliationReport {
    /// Écarts détectés (vide si le ledger est cohérent).
    pub divergences: Vec<AccountingDivergence>,
    /// Identifiants des pools devant être gelés ou déjà impactés par ces divergences.
    pub impacted_pool_ids: Vec<PoolId>,
    /// Montant total retenu dans les réservations en état `unknown` (jamais effacé sans preuve).
    pub unknown_reserved_micros: MicrosAmount,
    /// Nombre de réservations budgétaires actuellement en état `unknown`.
    pub unknown_reservation_count: u64,
}

/// Demande explicite et idempotente de réparation d'un écart comptable (`REQ-REC-006`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairAccountingRequest {
    /// Identifiant d'acteur authentifié portant la décision humaine/admin.
    pub actor_id: ActorId,
    /// Rôle d'autorité (humain ou admin de politique requis).
    pub caller_role: CallerRole,
    /// Identifiant idempotent de commande.
    pub command_id: CommandId,
    /// Identifiant de requête pour corrélation.
    pub request_id: RequestId,
    /// Lignée d'autorité attendue.
    pub authority_generation: AuthorityGeneration,
    /// Justification auditée non vide.
    pub reason: String,
    /// Si vrai, libère les réservations de capacité confirmées orphelines dans `capacity_reservations`.
    /// Les réservations budgétaires `held`/`unknown` ne sont jamais effacées.
    pub release_orphan_capacity_reservations: bool,
}

/// Résultat durable d'une réparation comptable explicite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairAccountingOutcome {
    /// Reçu durable de la commande.
    pub receipt: CommandReceipt,
    /// Vrai si ce résultat provient d'un rejeu idempotent.
    pub replayed: bool,
    /// Nombre de comptes budgétaires recalculés depuis `budget_reservations`.
    pub accounts_recomputed: usize,
    /// Nombre de réservations de capacité orphelines libérées.
    pub orphan_capacity_released: usize,
    /// Nombre d'alertes `accounting_mismatch` résolues.
    pub alerts_resolved: usize,
    /// Pools dégelés après rétablissement de leur cohérence.
    pub pools_unfrozen: Vec<PoolId>,
}

struct BudgetAccountRow {
    account_id: String,
    spent_micros: i64,
    reserved_micros: i64,
    expected_spent: i64,
    expected_reserved: i64,
}

struct CapacityPoolRow {
    pool_id_str: String,
    pool_id: PoolId,
    requested_limit: i64,
    effective_limit: i64,
    hard_limit: i64,
    admissions_frozen: i64,
}

struct ActiveCapacityRow {
    reservation_id: String,
    pool_id_str: String,
    pool_id: PoolId,
    pool_kind: String,
    owner_type: String,
    owner_id: String,
    amount: i64,
}

enum ReconcileTxOutcome {
    Clean(AccountingReconciliationReport),
    Mismatch(String),
}

impl UnleashStore {
    /// Inspecte en lecture seule la cohérence des comptes budgétaires et pools de capacité.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture `SQLite` échoue.
    pub fn inspect_accounting_reconciliation(
        &self,
    ) -> Result<AccountingReconciliationReport, StoreError> {
        self.read_snapshot(|conn, _ctx| inspect_accounting_reconciliation_conn(conn))
    }

    /// Rapproche durablement les comptes budgétaires et pools de capacité (`REQ-REC-006`).
    ///
    /// Lorsqu'aucun écart n'existe, retourne le rapport sain sans aucune mutation.
    /// En présence d'une divergence, gèle uniquement les pools concernés, enregistre les alertes
    /// bloquantes `accounting_mismatch` et émet l'événement `AccountingMismatchDetected` de manière
    /// atomique et durable avant de retourner [`StoreError::AccountingMismatch`].
    ///
    /// # Errors
    /// Retourne [`StoreError::AccountingMismatch`] si une divergence est détectée, ou [`StoreError`]
    /// en cas d'erreur de persistance.
    pub fn reconcile_accounting(&self) -> Result<AccountingReconciliationReport, StoreError> {
        let cfg = self.config().clone();
        let outcome = self
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now_ms| {
                tx_reconcile_accounting(tx, &cfg, now_ms)
            })?;
        match outcome {
            ReconcileTxOutcome::Clean(report) => Ok(report),
            ReconcileTxOutcome::Mismatch(summary) => Err(StoreError::AccountingMismatch(summary)),
        }
    }

    /// Répare explicitement et de manière idempotente une divergence comptable (`REQ-REC-006`).
    ///
    /// Recalcule `budget_accounts` depuis `budget_reservations` sans jamais libérer ni diminuer
    /// les coûts en état `unknown` ou `held`, libère si demandé les réservations de capacité
    /// confirmées orphelines, résout les alertes `accounting_mismatch` devenues saines et dégèle
    /// les pools redevenus cohérents.
    ///
    /// # Errors
    /// Retourne [`StoreError::Unauthorized`], [`StoreError::InvalidArgument`] ou [`StoreError`].
    pub fn repair_accounting_mismatch(
        &self,
        req: RepairAccountingRequest,
    ) -> Result<RepairAccountingOutcome, StoreError> {
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now_ms| {
            tx_repair_accounting_mismatch(tx, &cfg, now_ms, &req)
        })
    }
}

pub(crate) fn has_active_accounting_mismatch_alert_for_pool(
    conn: &Connection,
    pool_id: &str,
) -> Result<bool, StoreError> {
    conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM alerts
             WHERE kind = 'accounting_mismatch'
               AND state = 'active'
               AND subject_kind = 'capacity_pool'
               AND subject_id = ?1
         )",
        [pool_id],
        |r| r.get(0),
    )
    .map_err(StoreError::from_rusqlite)
}

pub(crate) fn has_active_accounting_mismatch_alert_for_account(
    conn: &Connection,
    account_id: &str,
) -> Result<bool, StoreError> {
    conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM alerts
             WHERE kind = 'accounting_mismatch'
               AND state = 'active'
               AND subject_kind = 'budget_account'
               AND subject_id = ?1
         )",
        [account_id],
        |r| r.get(0),
    )
    .map_err(StoreError::from_rusqlite)
}

fn collect_budget_account_divergences(
    conn: &Connection,
    divergences: &mut Vec<AccountingDivergence>,
    impacted_pools: &mut BTreeSet<PoolId>,
) -> Result<(), StoreError> {
    for acc in load_budget_accounts(conn)? {
        let has_reserved_drift = acc.reserved_micros != acc.expected_reserved;
        let has_spent_drift = acc.spent_micros != acc.expected_spent;
        if !has_reserved_drift && !has_spent_drift {
            continue;
        }
        let impacted = find_impacted_pools_for_budget_account(conn, &acc.account_id)?;
        let primary_pool = impacted.first().copied();
        impacted_pools.extend(impacted);
        if has_reserved_drift {
            divergences.push(AccountingDivergence {
                kind: AccountingDivergenceKind::BudgetReservedMismatch,
                subject_kind: String::from("budget_account"),
                subject_id: acc.account_id.clone(),
                impacted_pool_id: primary_pool,
                observed_value: acc.reserved_micros,
                expected_value: acc.expected_reserved,
                detail: format!(
                    "budget_account '{}' reserved_micros={} attendu={}",
                    acc.account_id, acc.reserved_micros, acc.expected_reserved
                ),
            });
        }
        if has_spent_drift {
            divergences.push(AccountingDivergence {
                kind: AccountingDivergenceKind::BudgetSpentMismatch,
                subject_kind: String::from("budget_account"),
                subject_id: acc.account_id.clone(),
                impacted_pool_id: primary_pool,
                observed_value: acc.spent_micros,
                expected_value: acc.expected_spent,
                detail: format!(
                    "budget_account '{}' spent_micros={} attendu={}",
                    acc.account_id, acc.spent_micros, acc.expected_spent
                ),
            });
        }
    }
    Ok(())
}

fn collect_capacity_divergences(
    conn: &Connection,
    divergences: &mut Vec<AccountingDivergence>,
    impacted_pools: &mut BTreeSet<PoolId>,
) -> Result<(), StoreError> {
    let pools = load_capacity_pools(conn)?;
    let mut active_by_pool: BTreeMap<String, i64> = BTreeMap::new();
    for res in load_active_capacity_reservations(conn)? {
        *active_by_pool.entry(res.pool_id_str.clone()).or_insert(0) += res.amount;
        if !is_capacity_reservation_owner_active(conn, &res)? {
            let _ = impacted_pools.insert(res.pool_id);
            divergences.push(AccountingDivergence {
                kind: AccountingDivergenceKind::OrphanCapacityReservation,
                subject_kind: String::from("capacity_reservation"),
                subject_id: res.reservation_id.clone(),
                impacted_pool_id: Some(res.pool_id),
                observed_value: res.amount,
                expected_value: 0,
                detail: format!(
                    "réservation active '{}' ({}:{}) sans propriétaire actif sur pool {}",
                    res.reservation_id, res.owner_type, res.owner_id, res.pool_id_str
                ),
            });
        }
    }

    for pool in pools {
        let occ = active_by_pool.get(&pool.pool_id_str).copied().unwrap_or(0);
        let draining = pool.requested_limit < pool.effective_limit && pool.admissions_frozen != 0;
        let over_effective = occ > pool.effective_limit || pool.effective_limit > pool.hard_limit;
        let unfrozen_over_requested = !draining && occ > pool.requested_limit;
        if over_effective || unfrozen_over_requested {
            let _ = impacted_pools.insert(pool.pool_id);
            divergences.push(AccountingDivergence {
                kind: AccountingDivergenceKind::CapacityPoolInvariantMismatch,
                subject_kind: String::from("capacity_pool"),
                subject_id: pool.pool_id_str.clone(),
                impacted_pool_id: Some(pool.pool_id),
                observed_value: occ,
                expected_value: pool.effective_limit,
                detail: format!(
                    "pool '{}' occupation={} effective_limit={} requested_limit={} hard_limit={}",
                    pool.pool_id_str,
                    occ,
                    pool.effective_limit,
                    pool.requested_limit,
                    pool.hard_limit
                ),
            });
        }
    }
    Ok(())
}

fn inspect_accounting_reconciliation_conn(
    conn: &Connection,
) -> Result<AccountingReconciliationReport, StoreError> {
    let mut divergences = Vec::new();
    let mut impacted_pools = BTreeSet::new();

    collect_budget_account_divergences(conn, &mut divergences, &mut impacted_pools)?;
    collect_capacity_divergences(conn, &mut divergences, &mut impacted_pools)?;

    let (unknown_sum_i64, unknown_cnt_i64): (i64, i64) = conn
        .query_row(
            "SELECT COALESCE(SUM(reserved_micros), 0), COUNT(*)
             FROM budget_reservations
             WHERE state = 'unknown'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(StoreError::from_rusqlite)?;

    Ok(AccountingReconciliationReport {
        divergences,
        impacted_pool_ids: impacted_pools.into_iter().collect(),
        unknown_reserved_micros: MicrosAmount::new(u64::try_from(unknown_sum_i64).unwrap_or(0)),
        unknown_reservation_count: u64::try_from(unknown_cnt_i64).unwrap_or(0),
    })
}

fn tx_reconcile_accounting(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now_ms: TimestampMs,
) -> Result<ReconcileTxOutcome, StoreError> {
    let report = inspect_accounting_reconciliation_conn(tx)?;
    if report.divergences.is_empty() {
        return Ok(ReconcileTxOutcome::Clean(report));
    }

    let account_projects = load_account_project_map(tx)?;
    let mut recorded_subjects = BTreeSet::new();

    for div in &report.divergences {
        if !recorded_subjects.insert((div.subject_kind.clone(), div.subject_id.clone())) {
            continue;
        }
        let project_id = if div.subject_kind == "budget_account" {
            account_projects.get(&div.subject_id).copied().flatten()
        } else {
            None
        };
        record_alert_tx(
            tx,
            now_ms,
            &NewAlertSpec {
                alert_id: format!(
                    "accounting_mismatch:{}:{}",
                    div.subject_kind, div.subject_id
                ),
                kind: String::from("accounting_mismatch"),
                severity: AlertSeverity::Blocking,
                blocking: true,
                project_id,
                subject_kind: div.subject_kind.clone(),
                subject_id: div.subject_id.clone(),
                title: String::from("Divergence comptable détectée"),
                summary: div.detail.clone(),
                reason_code: Some(String::from("ACCOUNTING_MISMATCH")),
                evidence_ref: None,
                allowed_operations: vec![
                    String::from("InspectRecovery"),
                    String::from("RepairAccountingMismatch"),
                ],
            },
        )?;
    }

    for pool_id in &report.impacted_pool_ids {
        freeze_pool_for_accounting_mismatch_tx(tx, *pool_id, now_ms, &report.divergences)?;
    }

    let daemon = read_daemon_state_tx(tx)?;
    let details: Vec<String> = report
        .divergences
        .iter()
        .map(|d| d.detail.clone())
        .collect();
    let summary = details.join("; ");
    let _cursor = append_internal_event(
        tx,
        cfg,
        &daemon,
        now_ms,
        "daemon",
        daemon.authority_generation.as_uuid(),
        Revision::new(1),
        None,
        "AccountingMismatchDetected",
        &json!({
            "divergences": report.divergences,
            "impacted_pool_ids": report.impacted_pool_ids,
            "unknown_reserved_micros": report.unknown_reserved_micros.as_u64(),
            "unknown_reservation_count": report.unknown_reservation_count,
        }),
    )?;

    Ok(ReconcileTxOutcome::Mismatch(summary))
}

fn freeze_pool_for_accounting_mismatch_tx(
    tx: &Transaction<'_>,
    pool_id: PoolId,
    now_ms: TimestampMs,
    divergences: &[AccountingDivergence],
) -> Result<(), StoreError> {
    let pool_str = pool_id.to_string();
    let pool_rev: Option<(i64, i64)> = tx
        .query_row(
            "SELECT admissions_frozen, revision FROM capacity_pools WHERE pool_id = ?1",
            [&pool_str],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?;
    let Some((frozen, rev)) = pool_rev else {
        return Ok(());
    };
    if frozen == 0 {
        tx.execute(
            "UPDATE capacity_pools SET admissions_frozen = 1, revision = ?1 WHERE pool_id = ?2",
            params![rev.saturating_add(1), pool_str],
        )
        .map_err(StoreError::from_rusqlite)?;
    }
    let summary = divergences
        .iter()
        .filter(|d| d.impacted_pool_id == Some(pool_id))
        .map(|d| d.detail.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    let summary = if summary.is_empty() {
        format!("Pool {pool_str} gelé pour divergence comptable")
    } else {
        summary
    };
    record_alert_tx(
        tx,
        now_ms,
        &NewAlertSpec {
            alert_id: format!("accounting_mismatch:capacity_pool:{pool_str}"),
            kind: String::from("accounting_mismatch"),
            severity: AlertSeverity::Blocking,
            blocking: true,
            project_id: None,
            subject_kind: String::from("capacity_pool"),
            subject_id: pool_str,
            title: String::from("Pool gelé pour divergence comptable"),
            summary,
            reason_code: Some(String::from("ACCOUNTING_MISMATCH")),
            evidence_ref: None,
            allowed_operations: vec![
                String::from("InspectRecovery"),
                String::from("RepairAccountingMismatch"),
            ],
        },
    )?;
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "Réparation transactionnelle idempotente budgets/capacité/alertes sans effacement arbitraire"
)]
fn tx_repair_accounting_mismatch(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now_ms: TimestampMs,
    req: &RepairAccountingRequest,
) -> Result<RepairAccountingOutcome, StoreError> {
    let reason = req.reason.trim();
    if reason.is_empty() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("justification de réparation comptable requise"),
        });
    }
    require_human_decider(
        &CallerAuthority {
            actor_id: req.actor_id.clone(),
            role: req.caller_role,
        },
        "repair_accounting_mismatch",
    )?;

    let command_digest = canonical_sha256(&json!({
        "command": "RepairAccountingMismatch",
        "reason": reason,
        "release_orphan_capacity_reservations": req.release_orphan_capacity_reservations,
    }))?;
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        return Ok(RepairAccountingOutcome {
            receipt,
            replayed: true,
            accounts_recomputed: 0,
            orphan_capacity_released: 0,
            alerts_resolved: 0,
            pools_unfrozen: Vec::new(),
        });
    }

    let mut accounts_recomputed = 0_usize;
    for acc in load_budget_accounts(tx)? {
        if acc.reserved_micros != acc.expected_reserved || acc.spent_micros != acc.expected_spent {
            tx.execute(
                "UPDATE budget_accounts
                 SET reserved_micros = ?1, spent_micros = ?2, revision = revision + 1
                 WHERE account_id = ?3",
                params![acc.expected_reserved, acc.expected_spent, acc.account_id],
            )
            .map_err(StoreError::from_rusqlite)?;
            accounts_recomputed += 1;
        }
    }

    let mut orphan_capacity_released = 0_usize;
    if req.release_orphan_capacity_reservations {
        for res in load_active_capacity_reservations(tx)? {
            if !is_capacity_reservation_owner_active(tx, &res)? {
                let updated = tx
                    .execute(
                        "UPDATE capacity_reservations
                         SET state = 'released', released_at_ms = ?1
                         WHERE reservation_id = ?2 AND state IN ('held', 'reconciling')",
                        params![now_ms.as_i64(), res.reservation_id],
                    )
                    .map_err(StoreError::from_rusqlite)?;
                orphan_capacity_released += updated;
            }
        }
    }

    let remaining = inspect_accounting_reconciliation_conn(tx)?;
    let dirty_subjects: BTreeSet<(String, String)> = remaining
        .divergences
        .iter()
        .map(|d| (d.subject_kind.clone(), d.subject_id.clone()))
        .collect();
    let dirty_pools: BTreeSet<String> = remaining
        .impacted_pool_ids
        .iter()
        .map(ToString::to_string)
        .collect();

    let active_alerts: Vec<(String, String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT alert_id, subject_kind, subject_id
                 FROM alerts
                 WHERE kind = 'accounting_mismatch' AND state = 'active'",
            )
            .map_err(StoreError::from_rusqlite)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(StoreError::from_rusqlite)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from_rusqlite)?
    };

    let mut alerts_resolved = 0_usize;
    for (alert_id, subject_kind, subject_id) in active_alerts {
        let still_dirty = if subject_kind == "capacity_pool" {
            dirty_pools.contains(&subject_id)
                || dirty_subjects.contains(&(subject_kind, subject_id.clone()))
        } else {
            dirty_subjects.contains(&(subject_kind, subject_id))
        };
        if !still_dirty {
            let updated = tx
                .execute(
                    "UPDATE alerts
                     SET state = 'resolved',
                         revision = revision + 1,
                         updated_at_ms = ?1,
                         resolved_at_ms = ?1
                     WHERE alert_id = ?2 AND state = 'active'",
                    params![now_ms.as_i64(), alert_id],
                )
                .map_err(StoreError::from_rusqlite)?;
            alerts_resolved += updated;
        }
    }

    let mut pools_unfrozen = Vec::new();
    for pool in load_capacity_pools(tx)? {
        if pool.admissions_frozen == 0
            || dirty_pools.contains(&pool.pool_id_str)
            || has_active_accounting_mismatch_alert_for_pool(tx, &pool.pool_id_str)?
        {
            continue;
        }
        let occ: i64 = tx
            .query_row(
                "SELECT COALESCE(SUM(amount), 0)
                 FROM capacity_reservations
                 WHERE pool_id = ?1 AND state IN ('held', 'reconciling')",
                [&pool.pool_id_str],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite)?;
        if occ <= pool.requested_limit && pool.requested_limit <= pool.hard_limit {
            tx.execute(
                "UPDATE capacity_pools
                 SET effective_limit = requested_limit,
                     admissions_frozen = 0,
                     revision = revision + 1
                 WHERE pool_id = ?1",
                [&pool.pool_id_str],
            )
            .map_err(StoreError::from_rusqlite)?;
            pools_unfrozen.push(pool.pool_id);
        }
    }

    let daemon = read_daemon_state_tx(tx)?;
    let committed = commit_event_and_receipt_tx(
        tx,
        cfg,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            command_type: "RepairAccountingMismatch",
            aggregate_type: "daemon",
            aggregate_id: daemon.authority_generation.as_uuid(),
            project_id: None,
            new_revision: Revision::new(1),
            event_type: "AccountingMismatchRepaired",
            event_payload: json!({
                "reason": reason,
                "accounts_recomputed": accounts_recomputed,
                "orphan_capacity_released": orphan_capacity_released,
                "alerts_resolved": alerts_resolved,
                "pools_unfrozen": pools_unfrozen,
                "remaining_divergences": remaining.divergences.len(),
                "unknown_reserved_micros": remaining.unknown_reserved_micros.as_u64(),
            }),
            sensitivity: Sensitivity::Restricted,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!(
                "repair:accounts={accounts_recomputed},orphans={orphan_capacity_released},alerts={alerts_resolved}"
            )),
        },
    )?;

    Ok(RepairAccountingOutcome {
        receipt: committed.receipt,
        replayed: false,
        accounts_recomputed,
        orphan_capacity_released,
        alerts_resolved,
        pools_unfrozen,
    })
}

fn load_budget_accounts(conn: &Connection) -> Result<Vec<BudgetAccountRow>, StoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT a.account_id,
                    a.spent_micros,
                    a.reserved_micros,
                    COALESCE((
                        SELECT SUM(COALESCE(r.settled_micros, 0))
                        FROM budget_reservations r
                        WHERE r.account_id = a.account_id AND r.state = 'settled'
                    ), 0),
                    COALESCE((
                        SELECT SUM(r.reserved_micros)
                        FROM budget_reservations r
                        WHERE r.account_id = a.account_id AND r.state IN ('held', 'unknown')
                    ), 0)
             FROM budget_accounts a
             ORDER BY a.account_id ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |r| {
            Ok(BudgetAccountRow {
                account_id: r.get(0)?,
                spent_micros: r.get(1)?,
                reserved_micros: r.get(2)?,
                expected_spent: r.get(3)?,
                expected_reserved: r.get(4)?,
            })
        })
        .map_err(StoreError::from_rusqlite)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from_rusqlite)
}

fn load_account_project_map(
    conn: &Connection,
) -> Result<BTreeMap<String, Option<ProjectId>>, StoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT a.account_id, a.scope_type, a.scope_id,
                    EXISTS(SELECT 1 FROM projects p WHERE p.project_id = a.scope_id)
             FROM budget_accounts a",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, bool>(3)?,
            ))
        })
        .map_err(StoreError::from_rusqlite)?;
    let mut map = BTreeMap::new();
    for item in rows {
        let (acc_id, scope_type, scope_id, project_exists) =
            item.map_err(StoreError::from_rusqlite)?;
        let project_id = if scope_type == "project" && project_exists {
            scope_id.parse::<ProjectId>().ok()
        } else {
            None
        };
        let _ = map.insert(acc_id, project_id);
    }
    Ok(map)
}

fn find_impacted_pools_for_budget_account(
    conn: &Connection,
    account_id: &str,
) -> Result<Vec<PoolId>, StoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT c.pool_id
             FROM budget_reservations b
             JOIN actions a ON a.action_id = b.action_id
             JOIN execution_reservation_owners o
               ON (a.invocation_id IS NOT NULL AND o.invocation_id = a.invocation_id)
               OR (a.replay_worker_id IS NOT NULL AND o.replay_worker_id = a.replay_worker_id)
             JOIN capacity_reservations c ON c.reservation_id = o.reservation_id
             WHERE b.account_id = ?1
               AND b.state IN ('held', 'unknown')
               AND c.state IN ('held', 'reconciling')",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([account_id], |r| r.get::<_, String>(0))
        .map_err(StoreError::from_rusqlite)?;
    let mut out = Vec::new();
    for row in rows {
        let raw = row.map_err(StoreError::from_rusqlite)?;
        out.push(raw.parse::<PoolId>()?);
    }
    if out.is_empty()
        && let Some(exec_pool) = tx_global_execution_pool_id(conn)?
    {
        out.push(exec_pool);
    }
    Ok(out)
}

fn load_capacity_pools(conn: &Connection) -> Result<Vec<CapacityPoolRow>, StoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT pool_id, requested_limit, effective_limit, hard_limit, admissions_frozen
             FROM capacity_pools
             ORDER BY pool_id ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })
        .map_err(StoreError::from_rusqlite)?;
    let mut out = Vec::new();
    for item in rows {
        let (pool_id_str, requested_limit, effective_limit, hard_limit, admissions_frozen) =
            item.map_err(StoreError::from_rusqlite)?;
        let pool_id = pool_id_str.parse::<PoolId>()?;
        out.push(CapacityPoolRow {
            pool_id_str,
            pool_id,
            requested_limit,
            effective_limit,
            hard_limit,
            admissions_frozen,
        });
    }
    Ok(out)
}

fn load_active_capacity_reservations(
    conn: &Connection,
) -> Result<Vec<ActiveCapacityRow>, StoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT c.reservation_id, c.pool_id, p.pool_kind, c.owner_type, c.owner_id, c.amount
             FROM capacity_reservations c
             JOIN capacity_pools p ON p.pool_id = c.pool_id
             WHERE c.state IN ('held', 'reconciling')
             ORDER BY c.created_at_ms ASC, c.reservation_id ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })
        .map_err(StoreError::from_rusqlite)?;
    let mut out = Vec::new();
    for item in rows {
        let (reservation_id, pool_id_str, pool_kind, owner_type, owner_id, amount) =
            item.map_err(StoreError::from_rusqlite)?;
        let pool_id = pool_id_str.parse::<PoolId>()?;
        out.push(ActiveCapacityRow {
            reservation_id,
            pool_id_str,
            pool_id,
            pool_kind,
            owner_type,
            owner_id,
            amount,
        });
    }
    Ok(out)
}

fn is_capacity_reservation_owner_active(
    conn: &Connection,
    res: &ActiveCapacityRow,
) -> Result<bool, StoreError> {
    match (res.pool_kind.as_str(), res.owner_type.as_str()) {
        ("execution", "agent_invocation") => conn
            .query_row(
                "SELECT EXISTS(
                     SELECT 1
                     FROM execution_reservation_owners o
                     JOIN invocations i ON i.invocation_id = o.invocation_id
                     WHERE o.reservation_id = ?1
                       AND o.invocation_id = ?2
                       AND i.state NOT IN ('completed', 'failed', 'cancelled')
                 )",
                params![res.reservation_id, res.owner_id],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite),
        ("execution", "replay_worker") => conn
            .query_row(
                "SELECT EXISTS(
                     SELECT 1
                     FROM execution_reservation_owners o
                     JOIN replay_workers w ON w.replay_worker_id = o.replay_worker_id
                     WHERE o.reservation_id = ?1
                       AND o.replay_worker_id = ?2
                       AND w.state NOT IN ('ended', 'failed', 'fenced')
                 )",
                params![res.reservation_id, res.owner_id],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite),
        ("execution", "provider_probe") => conn
            .query_row(
                "SELECT EXISTS(
                     SELECT 1
                     FROM execution_reservation_owners o
                     JOIN provider_probes p ON p.probe_id = o.provider_probe_id
                     WHERE o.reservation_id = ?1
                       AND o.provider_probe_id = ?2
                       AND p.state NOT IN ('ended', 'failed', 'cancelled')
                 )",
                params![res.reservation_id, res.owner_id],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite),
        ("terminal", "terminal") => conn
            .query_row(
                "SELECT EXISTS(
                     SELECT 1
                     FROM terminal_allocations t
                     WHERE t.terminal_id = ?1
                       AND t.state != 'retired'
                 )",
                [&res.owner_id],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite),
        ("execution" | "terminal", _) => Ok(false),
        _ => Ok(true),
    }
}
