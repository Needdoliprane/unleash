//! Exécution et persistance transactionnelle du replay mécanique sans modèle (`AUTO-01`).
//!
//! Raccorde les runs `model_policy=forbidden` (`WorkflowVersion` mécanique et
//! `AutomationVersion`) à la file d'admission globale (`replay_workers`), aux baux
//! et fences (`resource_leases`), au curseur durable `for_each_cursors` et au journal
//! des effets `actions` (`origin_kind='replay'`), sans aucun appel modèle.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, AuthorityGeneration, DaemonEpoch, DaemonMode, Fence, LeaseId, ModelPolicy, ProjectId,
    ReplayWorkerId, ReservationId, Revision, RunEvent, RunId, Sha256Digest, StepId, TimestampMs,
    WaitReason, transition_run,
};
use unleash_protocol::{EventCursor, canonical_sha256, canonicalize_to_vec};
use uuid::Uuid;

use crate::admission::{
    AdmissionEligibilityObservation, AdmissionUnit, AdmissionUrgency,
    ExecutionCheckpointObservation,
};
use crate::budgets::tx_release_capacity_reservation_verified;
use crate::commands::{parse_run_state, read_daemon_state_conn, read_daemon_state_tx};
use crate::leases::{FenceAssertion, tx_release_lease, tx_validate_lease_fence};
use crate::objects::{
    read_verified_object_bytes_conn, tx_prepare_object, tx_publish_owned_reference,
    verify_object_file_before_publish, write_prepared_object_bytes_to_disk,
};
use crate::policies_secrets::SubjectKind;
use crate::workflow_run_plan::{definition_model_policy, parse_hash};
use crate::workflow_run_projection::ForEachCursorProjection;
use crate::{
    AggregateKind, DaemonStateRow, PrepareObjectRequest, PreparedObjectHandle,
    PublishObjectReferenceRequest, StoreConfig, StoreError, UnleashStore, WriteCriticality,
};

/// Principal interne enregistré par le daemon pour attester l'éligibilité des workers de replay.
pub const REPLAY_ELIGIBILITY_OBSERVER_PRINCIPAL: &str = "system:replay-eligibility";

const MAX_ELIGIBILITY_TTL_MS: i64 = 60_000;
const REPLAY_ELIGIBILITY_SOURCE: &str = "mechanical-replay";

/// Métadonnées de dataset et d'automatisation épinglées à un run mécanique.
#[derive(Debug, Clone)]
pub struct MechanicalAutomationInputs {
    /// Identifiant de la version d'automatisation publiée.
    pub automation_version_id: String,
    /// Identifiant de la révision de données immuable.
    pub data_revision_id: String,
    /// Mode engagé (`replay`).
    pub automation_mode: String,
    /// Politique modèle engagée (`forbidden`).
    pub model_policy: String,
    /// Digest du fichier CSV/données dans le CAS.
    pub data_content_hash: Sha256Digest,
    /// Digest du profil de parsing CSV (`rfc4180`, `csv_comma`, `csv_semicolon`).
    pub parser_profile_hash: Sha256Digest,
    /// Nombre de lignes attesté par la révision de données.
    pub row_count: u64,
    /// Octets bruts vérifiés du dataset.
    pub data_bytes: Vec<u8>,
}

/// État durable du worker de replay attaché à un step mécanique.
#[derive(Debug, Clone)]
pub struct MechanicalReplayWorkerRow {
    /// Identité durable du worker de replay.
    pub replay_worker_id: ReplayWorkerId,
    /// Step activé sur ce run.
    pub step_id: StepId,
    /// Compteur d'essais / réadmissions du worker.
    pub attempt_ordinal: u64,
    /// Lignée d'autorité courante sur le worker.
    pub authority_generation: AuthorityGeneration,
    /// Époque daemon de la dernière activation.
    pub daemon_epoch: DaemonEpoch,
    /// Dernier fence monotone acquis pour ce worker.
    pub fence: Fence,
    /// État durable dans `replay_workers`.
    pub state: String,
    /// Raison d'attente si le worker est stationné en `waiting_durable`.
    pub wait_reason: Option<String>,
    /// Révision optimiste du worker.
    pub revision: Revision,
}

/// Action mécanique durable journalisée dans `actions` (`origin_kind='replay'`).
#[derive(Debug, Clone)]
pub struct ReplayActionRecord {
    /// Identité d'action.
    pub action_id: ActionId,
    /// Step associé.
    pub step_id: StepId,
    /// Worker de replay propriétaire.
    pub replay_worker_id: ReplayWorkerId,
    /// Identifiant de l'opération exécutée.
    pub action_type: String,
    /// Clé idempotente logique de l'effet (`workflow:node:item:occ` ou `batch`).
    pub provider_idempotency_key: Option<String>,
    /// État durable dans `actions`.
    pub state: String,
    /// Fence sous lequel l'action a été ouverte.
    pub fence: Fence,
    /// Disposition explicite éventuelle si `outcome_unknown`.
    pub disposition: Option<String>,
    /// Révision durable de l'action.
    pub revision: Revision,
}

/// Réservation et bail actifs d'un worker de replay admis ou en cours d'exécution.
#[derive(Debug, Clone)]
pub struct ActiveMechanicalReservation {
    /// Réservation de capacité du pool global.
    pub reservation_id: ReservationId,
    /// Bail associé.
    pub lease_id: LeaseId,
    /// Fence monotone du bail courant.
    pub fence: Fence,
}

/// Vue complète d'un run mécanique et de ses curseurs/workers/actions durables.
#[derive(Debug, Clone)]
pub struct MechanicalReplayState {
    /// Identité du run.
    pub run_id: RunId,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// Mission propriétaire.
    pub mission_id: String,
    /// Version de workflow épinglée.
    pub workflow_version_id: String,
    /// État courant du run.
    pub run_state: String,
    /// Révision courante du run.
    pub run_revision: Revision,
    /// Activations déjà consommées.
    pub step_activations_used: u64,
    /// Plafond d'activations du run.
    pub max_step_activations: u64,
    /// Définition workflow JSON épinglée et vérifiée depuis le CAS.
    pub workflow_json: Value,
    /// Métadonnées dataset si issu d'une `AutomationVersion`.
    pub automation: Option<MechanicalAutomationInputs>,
    /// Step actif ou préparé du run mécanique.
    pub step_id: StepId,
    /// Identifiant du nœud racine dans le workflow.
    pub definition_node_id: String,
    /// État du step dans `step_instances`.
    pub step_state: String,
    /// Révision du step.
    pub step_revision: Revision,
    /// Curseur `for_each_cursors` si le workflow contient un `for_each`.
    pub cursor: Option<ForEachCursorProjection>,
    /// Worker de replay du step.
    pub worker: MechanicalReplayWorkerRow,
    /// Réservation et bail actifs du worker le cas échéant.
    pub active_reservation: Option<ActiveMechanicalReservation>,
    /// Actions mécaniques déjà enregistrées pour ce run.
    pub actions: Vec<ReplayActionRecord>,
}

/// Requête transactionnelle d'ouverture d'un effet mécanique (`actions.state='dispatching'`).
#[derive(Debug, Clone)]
pub struct BeginMechanicalActionRequest {
    /// Run ciblé.
    pub run_id: RunId,
    /// Step ciblé.
    pub step_id: StepId,
    /// Worker de replay ciblé.
    pub replay_worker_id: ReplayWorkerId,
    /// Bail d'exécution courant du worker.
    pub lease_id: LeaseId,
    /// Fence attendu du worker et du bail.
    pub fence: Fence,
    /// Type d'action / identifiant d'opération.
    pub action_type: String,
    /// Portée résolue pour l'action.
    pub scope_key: String,
    /// Clé idempotente unique liant workflow, nœud, item et occurrence.
    pub provider_idempotency_key: String,
    /// Empreinte du payload d'action.
    pub payload_hash: Sha256Digest,
}

/// Résultat d'ouverture d'action mécanique : déjà confirmée ou nouvellement ouverte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeginMechanicalActionOutcome {
    /// L'effet possède déjà un état terminal `observed_success` : répétition interdite et évitée.
    AlreadyConfirmed {
        /// Identité de l'action déjà confirmée.
        action_id: ActionId,
    },
    /// Nouvelle action persistée dans l'état durable `dispatching`.
    Dispatched {
        /// Identité allouée à l'action.
        action_id: ActionId,
        /// Révision initiale de l'action.
        revision: Revision,
    },
}

/// Paramètres d'avancement du curseur `for_each_cursors` après confirmation d'un item.
#[derive(Debug, Clone)]
pub struct ItemCursorAdvance {
    /// Index base zéro de l'item qui vient d'être confirmé.
    pub item_index: u64,
    /// Taille de lot déclarée dans le `for_each`.
    pub batch_size: u64,
    /// Vrai si le nœud `for_each` possède un hook `after_batch`.
    pub has_after_batch: bool,
    /// Référence optionnelle d'artefact de résultats de lot.
    pub item_results_ref: Option<String>,
}

/// Requête de clôture d'une action item/feuille mécanique.
#[derive(Debug, Clone)]
pub struct FinishMechanicalItemActionRequest {
    /// Action concernée.
    pub action_id: ActionId,
    /// Worker propriétaire.
    pub replay_worker_id: ReplayWorkerId,
    /// Bail actif.
    pub lease_id: LeaseId,
    /// Fence attendu.
    pub fence: Fence,
    /// État cible (`observed_success`, `observed_failure` ou `outcome_unknown`).
    pub outcome_state: String,
    /// Avancement éventuel du curseur `for_each` si l'item entier est clos avec succès.
    pub advance_item: Option<ItemCursorAdvance>,
}

/// Requête de clôture d'une action `after_batch`.
#[derive(Debug, Clone)]
pub struct FinishMechanicalAfterBatchRequest {
    /// Action concernée.
    pub action_id: ActionId,
    /// Step du curseur `for_each`.
    pub step_id: StepId,
    /// Worker propriétaire.
    pub replay_worker_id: ReplayWorkerId,
    /// Bail actif.
    pub lease_id: LeaseId,
    /// Fence attendu.
    pub fence: Fence,
    /// État cible (`observed_success`, `observed_failure` ou `outcome_unknown`).
    pub outcome_state: String,
    /// Index exclusif de fin de lot attendu si `observed_success`.
    pub end_exclusive: u64,
}

impl UnleashStore {
    /// Liste les runs opérationnels `running` éligibles au pilotage mécanique sans modèle.
    ///
    /// Ne retourne que les runs réellement démarrés par `StartRun` dont la définition vérifiée
    /// déclare `model_policy='forbidden'` et au moins un worker de replay non terminé.
    ///
    /// # Errors
    /// Retourne [`StoreError`] en cas d'erreur de lecture `SQLite` ou CAS.
    pub fn list_active_mechanical_replay_runs(&self) -> Result<Vec<RunId>, StoreError> {
        let cfg = self.config().clone();
        self.read_snapshot(|conn, _| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT r.run_id, v.content_hash
                 FROM workflow_runs r
                 JOIN workflow_versions v ON v.workflow_version_id = r.workflow_version_id
                 JOIN replay_workers w ON w.run_id = r.run_id
                 JOIN step_instances s ON s.step_id = w.step_id AND s.run_id = r.run_id
                 WHERE r.state = 'running'
                   AND r.purpose = 'operational'
                   AND s.state IN ('ready', 'queued', 'running')
                   AND w.state IN ('queued', 'admitted', 'running', 'checkpointing', 'reconciling')
                   AND EXISTS(
                       SELECT 1 FROM command_receipts cr
                       WHERE cr.aggregate_id = r.run_id AND cr.command_type = 'StartRun'
                   )
                 ORDER BY r.rowid ASC",
            )?;
            let candidates = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut result = Vec::new();
            for (run_str, def_hash_str) in candidates {
                let Ok(run_id) = run_str.parse::<RunId>() else {
                    continue;
                };
                if is_verified_mechanical_run_conn(conn, &cfg, &run_str, &def_hash_str)? {
                    result.push(run_id);
                }
            }
            Ok(result)
        })
    }

    /// Lit l'état complet d'exécution mécanique d'un run (workflow, dataset, curseur, worker et actions).
    ///
    /// # Errors
    /// Retourne [`StoreError::NotFound`] si le run ou son worker de replay manque, ou une erreur CAS.
    pub fn inspect_mechanical_replay_state(
        &self,
        run_id: RunId,
    ) -> Result<MechanicalReplayState, StoreError> {
        let cfg = self.config().clone();
        self.read_snapshot(|conn, _| read_mechanical_replay_state_conn(conn, &cfg, run_id))
    }

    /// Observe les préconditions réelles d'un worker de replay en file et enregistre la preuve
    /// requise par l'admission globale F003.
    ///
    /// # Errors
    /// Propage toute erreur CAS ou transactionnelle du writer.
    pub fn observe_replay_worker_eligibility(
        &self,
        replay_worker_id: ReplayWorkerId,
    ) -> Result<Option<Uuid>, StoreError> {
        let cfg = self.config().clone();
        let initial = self.read_snapshot(|conn, _| {
            let daemon = read_daemon_state_conn(conn)?;
            if daemon.mode != DaemonMode::Ready {
                return Ok(None);
            }
            read_eligible_worker_snapshot(conn, &daemon, replay_worker_id)
        })?;
        let Some(snap) = initial else {
            return Ok(None);
        };
        let evidence_id = cfg.id_generator.new_uuid();
        let payload = json!({
            "schema_version": 1,
            "source": REPLAY_ELIGIBILITY_SOURCE,
            "replay_worker_id": replay_worker_id,
            "run_id": snap.run_id,
            "step_id": snap.step_id,
            "worker_revision": snap.worker_revision,
            "authority_generation": snap.authority_generation,
            "daemon_epoch": snap.daemon_epoch,
            "source_revision": snap.source_revision,
        });
        let Some(staged) = stage_replay_evidence_object(self, &cfg, evidence_id, &payload, true)?
        else {
            return Ok(None);
        };
        let pin_id = staged.handle.pin_id.clone();
        let commit_res = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx_record_replay_eligibility(tx, &cfg, now, replay_worker_id, &snap, &staged)
        });
        match commit_res {
            Ok(Some(ev)) => Ok(Some(ev)),
            Ok(None) => {
                let _ = self.release_pin(&pin_id);
                Ok(None)
            }
            Err(err) => {
                let _ = self.release_pin(&pin_id);
                Err(err)
            }
        }
    }

    /// Fait transiter un worker de replay admis vers `running` sous contrôle de son bail et fence.
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleFence`] ou [`StoreError::InvalidArgument`] si l'incarnation diverge.
    pub fn start_mechanical_replay_worker(
        &self,
        replay_worker_id: ReplayWorkerId,
        reservation_id: ReservationId,
        lease_id: LeaseId,
        fence: Fence,
    ) -> Result<EventCursor, StoreError> {
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            if daemon.mode != DaemonMode::Ready {
                return Err(StoreError::RecoveryInProgress(
                    "démarrage replay refusé hors mode ready".to_owned(),
                ));
            }
            validate_worker_lease_tx(tx, &daemon, replay_worker_id, lease_id, fence)?;
            tx_start_replay_worker(
                tx,
                &cfg,
                &daemon,
                now,
                replay_worker_id,
                reservation_id,
                lease_id,
                fence,
            )
        })
    }

    /// Ouvre durablement une action mécanique avant dispatch externe (`actions.state='dispatching'`),
    /// en dédupliquant les effets déjà `observed_success` et en bloquant toute action non résolue.
    ///
    /// # Errors
    /// Retourne [`StoreError::ActionOutcomeUnknown`] si un effet reste en attente de réconciliation,
    /// [`StoreError::WorkflowActivationBudgetExhausted`] si `max_step_activations` est atteint, ou
    /// [`StoreError::StaleFence`] si le bail a changé.
    pub fn begin_mechanical_replay_action(
        &self,
        req: BeginMechanicalActionRequest,
    ) -> Result<BeginMechanicalActionOutcome, StoreError> {
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            if daemon.mode != DaemonMode::Ready {
                return Err(StoreError::RecoveryInProgress(
                    "action replay refusée hors mode ready".to_owned(),
                ));
            }
            validate_worker_lease_tx(tx, &daemon, req.replay_worker_id, req.lease_id, req.fence)?;
            tx_begin_replay_action(tx, &cfg, &daemon, now, &req)
        })
    }

    /// Clôt une action item/feuille mécanique et avance `for_each_cursors` atomiquement si confirmée.
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleFence`] ou [`StoreError::InvalidArgument`] si l'état ou le curseur
    /// diverge.
    pub fn finish_mechanical_item_action(
        &self,
        req: FinishMechanicalItemActionRequest,
    ) -> Result<EventCursor, StoreError> {
        validate_terminal_action_outcome(&req.outcome_state)?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            validate_worker_lease_tx(tx, &daemon, req.replay_worker_id, req.lease_id, req.fence)?;
            let meta = tx_mark_replay_action_finished(
                tx,
                &cfg,
                &daemon,
                now,
                req.action_id,
                req.replay_worker_id,
                req.fence,
                &req.outcome_state,
            )?;
            let mut last_cursor = meta.cursor;
            if req.outcome_state == "observed_success"
                && let Some(adv) = &req.advance_item
            {
                last_cursor = advance_cursor_item_tx(
                    tx,
                    &cfg,
                    &daemon,
                    now,
                    meta.project,
                    meta.run_id,
                    meta.step_id,
                    adv,
                )?;
            }
            Ok(last_cursor)
        })
    }

    /// Rattrape l'avancement du curseur `for_each_cursors` lorsqu'une interruption est survenue
    /// après confirmation `observed_success` d'un item mais avant la mise à jour du curseur.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la transaction ou l'état de curseur échoue.
    pub fn advance_confirmed_for_each_cursor(
        &self,
        run_id: RunId,
        step_id: StepId,
        adv: ItemCursorAdvance,
    ) -> Result<Option<EventCursor>, StoreError> {
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            let next_idx: Option<i64> = tx
                .query_row(
                    "SELECT next_index FROM for_each_cursors WHERE step_id = ?1 AND run_id = ?2",
                    params![step_id.to_string(), run_id.to_string()],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(cur_next) = next_idx else {
                return Ok(None);
            };
            if u64::try_from(cur_next).unwrap_or(0) != adv.item_index {
                return Ok(None);
            }
            let proj_s: String = tx.query_row(
                "SELECT m.project_id FROM workflow_runs r JOIN missions m ON m.mission_id = r.mission_id WHERE r.run_id = ?1",
                [run_id.to_string()],
                |r| r.get(0),
            )?;
            let project: ProjectId = proj_s.parse()?;
            let cursor =
                advance_cursor_item_tx(tx, &cfg, &daemon, now, Some(project), run_id, step_id, &adv)?;
            Ok(Some(cursor))
        })
    }

    /// Clôt une action `after_batch` et referme le lot sur `for_each_cursors` uniquement si `observed_success`.
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleFence`] ou [`StoreError::InvalidArgument`] si l'état diverge.
    pub fn finish_mechanical_after_batch_action(
        &self,
        req: FinishMechanicalAfterBatchRequest,
    ) -> Result<EventCursor, StoreError> {
        validate_terminal_action_outcome(&req.outcome_state)?;
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            validate_worker_lease_tx(tx, &daemon, req.replay_worker_id, req.lease_id, req.fence)?;
            let meta = tx_mark_replay_action_finished(
                tx,
                &cfg,
                &daemon,
                now,
                req.action_id,
                req.replay_worker_id,
                req.fence,
                &req.outcome_state,
            )?;
            if req.outcome_state != "observed_success" {
                return Ok(meta.cursor);
            }
            tx_close_after_batch_cursor(
                tx,
                &cfg,
                &daemon,
                now,
                meta.project,
                meta.run_id,
                req.step_id,
                req.end_exclusive,
            )
        })
    }

    /// Checkpointe proprement un worker de replay (`waiting_durable`) et libère sa réservation/bail
    /// en enregistrant les quatre observations durables exigées par F003.
    ///
    /// # Errors
    /// Refuse le checkpoint si une action reste active ou `outcome_unknown`.
    pub fn checkpoint_mechanical_replay_worker(
        &self,
        replay_worker_id: ReplayWorkerId,
        reservation_id: ReservationId,
        lease_id: LeaseId,
        fence: Fence,
        reason: WaitReason,
        pause_requested: bool,
    ) -> Result<EventCursor, StoreError> {
        let cfg = self.config().clone();
        let (worker_rev, run_id, daemon) = self.read_snapshot(|conn, _| {
            let daemon = read_daemon_state_conn(conn)?;
            let (w_rev, run_s): (i64, String) = conn.query_row(
                "SELECT revision, run_id FROM replay_workers WHERE replay_worker_id = ?1",
                [replay_worker_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((
                Revision::new(u64::try_from(w_rev).unwrap_or(0)),
                run_s.parse::<RunId>()?,
                daemon,
            ))
        })?;
        let obs = ExecutionCheckpointObservation {
            reservation_id,
            unit: AdmissionUnit::Replay(replay_worker_id),
            unit_revision: worker_rev,
            lease_id,
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            fence,
            boot_identity: daemon.boot_identity.clone(),
            checkpoint_published: cfg.id_generator.new_uuid(),
            local_model_quiescent: cfg.id_generator.new_uuid(),
            continuation_neutralized: cfg.id_generator.new_uuid(),
            resources_disposed: cfg.id_generator.new_uuid(),
        };
        let payload = json!({
            "schema_version": 1,
            "kind": "mechanical_replay_checkpoint",
            "replay_worker_id": replay_worker_id,
            "run_id": run_id,
            "fence": fence,
        });
        let Some(staged) =
            stage_replay_evidence_object(self, &cfg, obs.checkpoint_published, &payload, false)?
        else {
            return Err(StoreError::RecoveryInProgress(
                "checkpoint replay impossible pendant préparation CAS".to_owned(),
            ));
        };
        let pin_id = staged.handle.pin_id.clone();
        let res = self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            tx_commit_replay_checkpoint(
                tx,
                &cfg,
                now,
                run_id,
                reservation_id,
                reason,
                pause_requested,
                &obs,
                &staged,
            )
        });
        if res.is_err() {
            let _ = self.release_pin(&pin_id);
        }
        res
    }

    /// Répare/remet en file le worker de replay d'un run `running` après un checkpoint coopératif
    /// ou une coupure d'époque daemon, en conservant `for_each_cursors` et en garantissant un
    /// nouveau `fence > ancien fence` à la réadmission.
    ///
    /// # Errors
    /// Refuse toute remise en file si une action du run reste active ou `outcome_unknown`.
    pub fn recover_or_requeue_mechanical_worker(
        &self,
        run_id: RunId,
    ) -> Result<Option<ReplayWorkerId>, StoreError> {
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx_recover_or_requeue_worker(tx, &cfg, now, run_id)
        })
    }

    /// Clôt durablement un run mécanique réussi une fois son curseur achevé et ses effets confirmés,
    /// en libérant bail, capacité et timers et en émettant `RunTerminated`.
    ///
    /// # Errors
    /// Refuse la clôture si le curseur `for_each` n'est pas terminé ou si une action échoue/bloque.
    pub fn complete_mechanical_replay_run(
        &self,
        run_id: RunId,
        replay_worker_id: ReplayWorkerId,
        reservation_id: ReservationId,
        lease_id: LeaseId,
        fence: Fence,
    ) -> Result<EventCursor, StoreError> {
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            validate_worker_lease_tx(tx, &daemon, replay_worker_id, lease_id, fence)?;
            tx_complete_replay_run(
                tx,
                &cfg,
                &daemon,
                now,
                run_id,
                replay_worker_id,
                reservation_id,
                lease_id,
                fence,
            )
        })
    }

    /// Passe un run mécanique en échec (`failed`) ou blocage sur effet inconnu (`blocked`)
    /// sans jamais libérer la réservation lorsqu'une réconciliation reste requise.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la transition ou la mise à jour échoue.
    pub fn fail_or_block_mechanical_replay_run(
        &self,
        run_id: RunId,
        replay_worker_id: ReplayWorkerId,
        reservation_lease: Option<(ReservationId, LeaseId, Fence)>,
        code: &str,
        message: &str,
        block_on_unknown: bool,
    ) -> Result<EventCursor, StoreError> {
        let cfg = self.config().clone();
        let code_s = code.to_owned();
        let msg_s = message.to_owned();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            let row = load_replay_run_worker_row_tx(tx, run_id, replay_worker_id)?;
            if block_on_unknown {
                tx_block_replay_on_unknown(
                    tx,
                    &cfg,
                    &daemon,
                    now,
                    &row,
                    reservation_lease,
                    &code_s,
                    &msg_s,
                )
            } else {
                tx_fail_replay_run(
                    tx,
                    &cfg,
                    &daemon,
                    now,
                    &row,
                    reservation_lease,
                    &code_s,
                    &msg_s,
                )
            }
        })
    }
}

struct StagedReplayEvidence {
    handle: PreparedObjectHandle,
    hash: Sha256Digest,
    staged_daemon: DaemonStateRow,
    pub_req: PublishObjectReferenceRequest,
}

fn stage_replay_evidence_object(
    store: &UnleashStore,
    cfg: &StoreConfig,
    owner_id: Uuid,
    payload_value: &Value,
    ready_only: bool,
) -> Result<Option<StagedReplayEvidence>, StoreError> {
    let payload_bytes = canonicalize_to_vec(payload_value)?;
    let hash = Sha256Digest::from_bytes(&payload_bytes);
    let byte_len = u64::try_from(payload_bytes.len())
        .map_err(|_| invalid("observation replay trop volumineuse"))?;
    let req = PrepareObjectRequest {
        object_hash: hash,
        byte_length: byte_len,
        media_type: "application/json".to_owned(),
        owner_kind: "evidence".to_owned(),
        owner_id: owner_id.to_string(),
    };
    let cfg_prep = cfg.clone();
    let prepared = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let daemon = read_daemon_state_tx(tx)?;
        if ready_only && daemon.mode != DaemonMode::Ready {
            return Ok(None);
        }
        let handle = tx_prepare_object(tx, &cfg_prep, daemon.authority_generation, now, &req)?;
        Ok(Some((handle, daemon)))
    })?;
    let Some((handle, staged_daemon)) = prepared else {
        return Ok(None);
    };
    if !handle.already_live
        && handle.is_physical_writer
        && let Err(err) = (|| -> Result<(), StoreError> {
            write_prepared_object_bytes_to_disk(cfg, &handle, &payload_bytes)?;
            verify_object_file_before_publish(cfg, &handle.relative_path, handle.object_hash)
        })()
    {
        let _ = store.release_pin(&handle.pin_id);
        return Err(err);
    }
    let pub_req = PublishObjectReferenceRequest {
        pin_id: handle.pin_id.clone(),
        object_hash: handle.object_hash,
        object_generation: handle.object_generation,
        owner_kind: "evidence".to_owned(),
        owner_id: owner_id.to_string(),
        source_field: "object_hash".to_owned(),
    };
    Ok(Some(StagedReplayEvidence {
        handle,
        hash,
        staged_daemon,
        pub_req,
    }))
}

fn is_verified_mechanical_run_conn(
    conn: &Connection,
    cfg: &StoreConfig,
    run_str: &str,
    def_hash_str: &str,
) -> Result<bool, StoreError> {
    let is_auto_replay: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM automation_runs WHERE run_id = ?1 AND automation_mode = 'replay')",
        [run_str],
        |r| r.get(0),
    )?;
    if is_auto_replay {
        return Ok(true);
    }
    let Ok(def_hash) = parse_hash(def_hash_str) else {
        return Ok(false);
    };
    let Ok(bytes) = read_verified_object_bytes_conn(conn, cfg, def_hash) else {
        return Ok(false);
    };
    let Ok(def_json) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(false);
    };
    Ok(matches!(
        def_json.get("schema_version").and_then(Value::as_str),
        Some("unleash.workflow.v1.1" | "unleash.workflow.v1.2")
    ) && matches!(
        definition_model_policy(&def_json),
        Ok(ModelPolicy::Forbidden)
    ))
}

fn validate_worker_lease_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    replay_worker_id: ReplayWorkerId,
    lease_id: LeaseId,
    fence: Fence,
) -> Result<(), StoreError> {
    tx_validate_lease_fence(
        tx,
        daemon.authority_generation,
        daemon.daemon_epoch,
        &FenceAssertion {
            lease_id,
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            fence,
            owner_id: replay_worker_id.to_string(),
        },
    )
}

fn validate_terminal_action_outcome(outcome_state: &str) -> Result<(), StoreError> {
    if !matches!(
        outcome_state,
        "observed_success" | "observed_failure" | "outcome_unknown"
    ) {
        return Err(invalid("état terminal d'action mécanique invalide"));
    }
    Ok(())
}

fn tx_record_replay_eligibility(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    replay_worker_id: ReplayWorkerId,
    snap: &EligibleWorkerSnapshot,
    staged: &StagedReplayEvidence,
) -> Result<Option<Uuid>, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if daemon.mode != DaemonMode::Ready
        || daemon.authority_generation != staged.staged_daemon.authority_generation
        || daemon.daemon_epoch != staged.staged_daemon.daemon_epoch
    {
        return Ok(None);
    }
    let Some(current) = read_eligible_worker_snapshot(tx, &daemon, replay_worker_id)? else {
        return Ok(None);
    };
    if &current != snap {
        return Ok(None);
    }
    tx_upsert_system_principal(tx, REPLAY_ELIGIBILITY_OBSERVER_PRINCIPAL, now)?;
    if !staged.handle.already_live {
        tx_publish_owned_reference(
            tx,
            cfg.id_generator.as_ref(),
            now,
            &staged.pub_req,
            daemon.authority_generation,
        )?;
    }
    let evidence_id: Uuid = staged
        .pub_req
        .owner_id
        .parse()
        .map_err(|_| invalid("evidence_id replay invalide"))?;
    let obs = AdmissionEligibilityObservation {
        evidence_id,
        observer_principal_id: REPLAY_ELIGIBILITY_OBSERVER_PRINCIPAL.to_owned(),
        object_hash: staged.hash,
        unit: AdmissionUnit::Replay(replay_worker_id),
        unit_revision: current.worker_revision,
        source_revision: current.source_revision,
        authority_generation: daemon.authority_generation,
        daemon_epoch: daemon.daemon_epoch,
        valid_until: TimestampMs::new(now.as_i64().saturating_add(MAX_ELIGIBILITY_TTL_MS)),
        urgency: AdmissionUrgency::Ordinary,
    };
    crate::admission::record_eligibility(tx, now, &obs)?;
    Ok(Some(evidence_id))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Transition transactionnelle complète queued/admitted -> running"
)]
fn tx_start_replay_worker(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    replay_worker_id: ReplayWorkerId,
    reservation_id: ReservationId,
    lease_id: LeaseId,
    fence: Fence,
) -> Result<EventCursor, StoreError> {
    let row: Option<(String, String, i64, i64, String, String, String)> = tx
        .query_row(
            "SELECT w.run_id, w.step_id, w.revision, w.fence, w.state, r.state, m.project_id
             FROM replay_workers w
             JOIN step_instances s ON s.step_id = w.step_id
             JOIN workflow_runs r ON r.run_id = w.run_id
             JOIN missions m ON m.mission_id = r.mission_id
             JOIN capacity_reservations c ON c.reservation_id = ?2
             WHERE w.replay_worker_id = ?1
               AND c.owner_type = 'replay_worker'
               AND c.owner_id = w.replay_worker_id
               AND c.state = 'held'",
            params![replay_worker_id.to_string(), reservation_id.to_string()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((run_str, step_str, rev_i64, worker_fence, worker_state, run_state, proj_str)) = row
    else {
        return Err(StoreError::StaleFence {
            message: "réservation ou worker de replay introuvable".to_owned(),
        });
    };
    if run_state != "running" {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: format!("run '{run_str}' non running pour démarrage worker"),
        });
    }
    if u64::try_from(worker_fence).unwrap_or(0) != fence.as_u64() {
        return Err(StoreError::StaleFence {
            message: "fence worker divergent au démarrage replay".to_owned(),
        });
    }
    if worker_state != "admitted" {
        return Err(invalid(&format!(
            "worker replay dans l'état '{worker_state}' (attendu 'admitted')"
        )));
    }
    let next_rev = Revision::new(
        u64::try_from(rev_i64)
            .map_err(|_| invalid("révision worker négative"))?
            .saturating_add(1),
    );
    tx.execute(
        "UPDATE replay_workers SET state = 'running', revision = ?1
         WHERE replay_worker_id = ?2 AND revision = ?3 AND state = 'admitted'",
        params![
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            replay_worker_id.to_string(),
            rev_i64
        ],
    )?;
    tx.execute(
        "UPDATE step_instances SET state = 'running', revision = revision + 1
         WHERE step_id = ?1 AND state IN ('ready', 'queued')",
        [&step_str],
    )?;
    let project: ProjectId = proj_str.parse()?;
    append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        "replay_worker",
        replay_worker_id.as_uuid(),
        next_rev,
        Some(project),
        "ReplayWorkerStarted",
        &json!({
            "replay_worker_id": replay_worker_id,
            "run_id": run_str,
            "step_id": step_str,
            "reservation_id": reservation_id,
            "lease_id": lease_id,
            "fence": fence,
        }),
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique d'ouverture/déduplication d'effet mécanique replay"
)]
fn tx_begin_replay_action(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    req: &BeginMechanicalActionRequest,
) -> Result<BeginMechanicalActionOutcome, StoreError> {
    let run_str = req.run_id.to_string();
    let step_str = req.step_id.to_string();
    let worker_str = req.replay_worker_id.to_string();

    let (run_state, run_rev, used, max_acts, worker_state, worker_fence, proj_str): (
        String,
        i64,
        i64,
        i64,
        String,
        i64,
        String,
    ) = tx
        .query_row(
            "SELECT r.state, r.revision, r.step_activations_used, r.max_step_activations,
                    w.state, w.fence, m.project_id
             FROM workflow_runs r
             JOIN missions m ON m.mission_id = r.mission_id
             JOIN replay_workers w ON w.run_id = r.run_id
             WHERE r.run_id = ?1 AND w.replay_worker_id = ?2 AND w.step_id = ?3",
            params![run_str, worker_str, step_str],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound("worker/run de replay introuvable".to_owned()))?;

    if run_state != "running" || worker_state != "running" {
        return Err(invalid(
            "run ou worker replay non running pour dispatch d'action",
        ));
    }
    if u64::try_from(worker_fence).unwrap_or(0) != req.fence.as_u64() {
        return Err(StoreError::StaleFence {
            message: "fence du worker replay obsolète".to_owned(),
        });
    }

    // REQ-AUTO-011 : tout effet en cours ou outcome_unknown sans disposition bloque.
    if let Some((act_id_str, st)) = tx
        .query_row(
            "SELECT action_id, state FROM actions
             WHERE run_id = ?1
               AND state IN ('dispatching', 'in_flight', 'outcome_unknown', 'cancel_requested')
               AND disposition IS NULL
             ORDER BY rowid ASC LIMIT 1",
            [&run_str],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        return Err(StoreError::ActionOutcomeUnknown {
            action_id: act_id_str.parse()?,
            detail: format!(
                "effet '{act_id_str}' encore dans l'état bloquant '{st}' : réconciliation requise"
            ),
        });
    }

    // Déduplication idempotente sur clé métier exacte déjà observée réussie.
    if let Some(existing_id) = tx
        .query_row(
            "SELECT action_id FROM actions
             WHERE run_id = ?1 AND origin_kind = 'replay'
               AND provider_idempotency_key = ?2 AND state = 'observed_success'
             ORDER BY rowid DESC LIMIT 1",
            params![run_str, req.provider_idempotency_key],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        return Ok(BeginMechanicalActionOutcome::AlreadyConfirmed {
            action_id: existing_id.parse()?,
        });
    }

    if used >= max_acts {
        return Err(StoreError::WorkflowActivationBudgetExhausted);
    }

    let action_id = ActionId::from_uuid(cfg.id_generator.new_uuid());
    let auth_ref = format!("replay:{worker_str}:fence:{}", req.fence);
    tx.execute(
        "INSERT INTO actions (
            action_id, origin_kind, control_principal_id, run_id, step_id,
            invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
            authorization_ref, policy_revision, resource_lease_id, authority_generation,
            daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
            revision, created_at_ms, project_id, scope_key, updated_at_ms
         ) VALUES (
            ?1, 'replay', NULL, ?2, ?3,
            NULL, NULL, ?4, ?5, ?6,
            ?7, 1, ?8, ?9,
            ?10, ?11, 'dispatching', 'provider_idempotency', ?12,
            1, ?13, ?14, ?15, ?13
         )",
        params![
            action_id.to_string(),
            run_str,
            step_str,
            worker_str,
            req.action_type,
            req.payload_hash.as_prefixed_str(),
            auth_ref,
            req.lease_id.to_string(),
            daemon.authority_generation.to_string(),
            i64::try_from(daemon.daemon_epoch.as_u64()).unwrap_or(i64::MAX),
            i64::try_from(req.fence.as_u64()).unwrap_or(i64::MAX),
            req.provider_idempotency_key,
            now.as_i64(),
            proj_str,
            req.scope_key,
        ],
    )?;
    let next_run_rev = Revision::new(u64::try_from(run_rev).unwrap_or(0).saturating_add(1).max(1));
    tx.execute(
        "UPDATE workflow_runs
         SET step_activations_used = step_activations_used + 1, revision = ?1
         WHERE run_id = ?2",
        params![
            i64::try_from(next_run_rev.as_u64()).unwrap_or(i64::MAX),
            run_str
        ],
    )?;
    let project: ProjectId = proj_str.parse()?;
    append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        "action",
        action_id.as_uuid(),
        Revision::new(1),
        Some(project),
        "ActionDispatchStarted",
        &json!({
            "action_id": action_id,
            "run_id": req.run_id,
            "step_id": req.step_id,
            "replay_worker_id": req.replay_worker_id,
            "action_type": req.action_type,
            "provider_idempotency_key": req.provider_idempotency_key,
            "fence": req.fence,
        }),
    )?;
    Ok(BeginMechanicalActionOutcome::Dispatched {
        action_id,
        revision: Revision::new(1),
    })
}

struct FinishedActionMeta {
    run_id: RunId,
    step_id: StepId,
    project: Option<ProjectId>,
    cursor: EventCursor,
}

#[expect(
    clippy::too_many_arguments,
    reason = "Clôture commune action item / after_batch sous vérification fence"
)]
fn tx_mark_replay_action_finished(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    action_id: ActionId,
    replay_worker_id: ReplayWorkerId,
    fence: Fence,
    outcome_state: &str,
) -> Result<FinishedActionMeta, StoreError> {
    let (run_str, step_str, state, rev_i64, fence_i64, proj_opt): (
        String,
        String,
        String,
        i64,
        i64,
        Option<String>,
    ) = tx
        .query_row(
            "SELECT run_id, step_id, state, revision, fence, project_id
             FROM actions
             WHERE action_id = ?1 AND origin_kind = 'replay' AND replay_worker_id = ?2",
            params![action_id.to_string(), replay_worker_id.to_string()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(format!("action replay {action_id}")))?;
    if !matches!(state.as_str(), "dispatching" | "in_flight") {
        return Err(invalid(&format!(
            "action '{action_id}' déjà dans l'état '{state}'"
        )));
    }
    if u64::try_from(fence_i64).unwrap_or(0) != fence.as_u64() {
        return Err(StoreError::StaleFence {
            message: "fence d'action replay obsolète".to_owned(),
        });
    }
    let next_rev = Revision::new(u64::try_from(rev_i64).unwrap_or(0).saturating_add(1));
    tx.execute(
        "UPDATE actions SET state = ?1, revision = ?2, updated_at_ms = ?3
         WHERE action_id = ?4",
        params![
            outcome_state,
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            now.as_i64(),
            action_id.to_string(),
        ],
    )?;
    let project = proj_opt
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;
    let event_type = match outcome_state {
        "observed_success" => "ActionObservedSuccess",
        "observed_failure" => "ActionObservedFailure",
        _ => "ActionOutcomeUnknown",
    };
    let cursor = append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        "action",
        action_id.as_uuid(),
        next_rev,
        project,
        event_type,
        &json!({
            "action_id": action_id,
            "run_id": run_str,
            "step_id": step_str,
            "state": outcome_state,
        }),
    )?;
    Ok(FinishedActionMeta {
        run_id: run_str.parse()?,
        step_id: step_str.parse()?,
        project,
        cursor,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Clôture atomique de lot after_batch et émission ForEachBatchCompleted"
)]
fn tx_close_after_batch_cursor(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    project: Option<ProjectId>,
    run_id: RunId,
    step_id: StepId,
    end_exclusive: u64,
) -> Result<EventCursor, StoreError> {
    let (next_index, batch_start, phase, c_rev): (i64, i64, String, i64) = tx.query_row(
        "SELECT next_index, batch_start, phase, revision
         FROM for_each_cursors WHERE step_id = ?1",
        [step_id.to_string()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    if phase != "after_batch" || u64::try_from(next_index).unwrap_or(0) != end_exclusive {
        return Err(invalid(
            "phase ou borne for_each_cursors incohérente à after_batch",
        ));
    }
    tx.execute(
        "UPDATE for_each_cursors
         SET batch_start = next_index, phase = 'body', revision = ?1
         WHERE step_id = ?2",
        params![c_rev.saturating_add(1), step_id.to_string()],
    )?;
    let run_rev = read_and_bump_run_rev_tx(tx, run_id)?;
    append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        run_id.as_uuid(),
        run_rev,
        project,
        "ForEachBatchCompleted",
        &json!({
            "run_id": run_id,
            "step_id": step_id,
            "batch_start": batch_start,
            "end_exclusive": next_index,
        }),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Enregistrement transactionnel des 4 preuves de checkpoint F003 et transition pause/cancel"
)]
fn tx_commit_replay_checkpoint(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    run_id: RunId,
    reservation_id: ReservationId,
    reason: WaitReason,
    pause_requested: bool,
    obs: &ExecutionCheckpointObservation,
    staged: &StagedReplayEvidence,
) -> Result<EventCursor, StoreError> {
    let active_actions: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM actions
            WHERE run_id = ?1
              AND state IN ('dispatching', 'in_flight', 'cancel_requested', 'outcome_unknown')
              AND disposition IS NULL
        )",
        [run_id.to_string()],
        |r| r.get(0),
    )?;
    if active_actions {
        return Err(StoreError::CapacityBlocked(
            "action replay active ou outcome_unknown bloque le checkpoint".to_owned(),
        ));
    }
    tx_upsert_system_principal(tx, REPLAY_ELIGIBILITY_OBSERVER_PRINCIPAL, now)?;
    if !staged.handle.already_live {
        tx_publish_owned_reference(
            tx,
            cfg.id_generator.as_ref(),
            now,
            &staged.pub_req,
            obs.authority_generation,
        )?;
    }
    for (role, ev_id) in [
        ("checkpoint-published", obs.checkpoint_published),
        ("local-model-quiescent", obs.local_model_quiescent),
        ("continuation-neutralized", obs.continuation_neutralized),
        ("resources-disposed", obs.resources_disposed),
    ] {
        tx.execute(
            "INSERT INTO evidence(evidence_id,kind,snapshot_ref,object_hash,producer_id,observed_at_ms,schema_version,availability)
             VALUES(?1,'observation',?2,?3,?4,?5,1,'available')",
            params![
                ev_id.to_string(),
                obs.evidence_binding(role),
                staged.hash.to_string(),
                REPLAY_ELIGIBILITY_OBSERVER_PRINCIPAL,
                now.as_i64(),
            ],
        )?;
    }
    crate::admission::record_checkpoint(tx, now, obs)?;
    let cursor = crate::admission::complete_checkpoint(tx, cfg, now, reservation_id, reason)?;
    tx_transition_checkpoint_run_state(tx, cfg, now, run_id, pause_requested, cursor)
}

fn tx_transition_checkpoint_run_state(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    run_id: RunId,
    pause_requested: bool,
    fallback_cursor: EventCursor,
) -> Result<EventCursor, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    let run_row: (String, i64, String) = tx.query_row(
        "SELECT r.state, r.revision, m.project_id
         FROM workflow_runs r JOIN missions m ON m.mission_id = r.mission_id
         WHERE r.run_id = ?1",
        [run_id.to_string()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let project: ProjectId = run_row.2.parse()?;
    if run_row.0 == "blocked"
        && pause_requested
        && let Ok(paused) = transition_run(
            unleash_domain::RunState::Blocked,
            RunEvent::ResolveBlock {
                resolved_guard: None,
                pause_requested: true,
            },
        )
    {
        let next_rev = Revision::new(u64::try_from(run_row.1).unwrap_or(0).saturating_add(1));
        tx.execute(
            "UPDATE workflow_runs SET state = ?1, revision = ?2 WHERE run_id = ?3",
            params![
                paused.to_string(),
                i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
                run_id.to_string()
            ],
        )?;
        return append_internal_event(
            tx,
            cfg,
            &daemon,
            now,
            AggregateKind::WorkflowRun.as_str(),
            run_id.as_uuid(),
            next_rev,
            Some(project),
            "RunPaused",
            &json!({ "run_id": run_id, "state": "paused", "reason": "pause_requested" }),
        );
    }
    if run_row.0 == "cancelling"
        && let Ok(cancelled) = transition_run(
            unleash_domain::RunState::Cancelling,
            RunEvent::CancellationReconciled,
        )
    {
        let next_rev = Revision::new(u64::try_from(run_row.1).unwrap_or(0).saturating_add(1));
        tx.execute(
            "UPDATE workflow_runs SET state = ?1, revision = ?2, ended_at_ms = ?3 WHERE run_id = ?4",
            params![
                cancelled.to_string(),
                i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
                now.as_i64(),
                run_id.to_string()
            ],
        )?;
        return append_internal_event(
            tx,
            cfg,
            &daemon,
            now,
            AggregateKind::WorkflowRun.as_str(),
            run_id.as_uuid(),
            next_rev,
            Some(project),
            "RunTerminated",
            &json!({ "run_id": run_id, "state": "cancelled", "ended_at_ms": now }),
        );
    }
    Ok(fallback_cursor)
}

fn tx_recover_or_requeue_worker(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    run_id: RunId,
) -> Result<Option<ReplayWorkerId>, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if daemon.mode != DaemonMode::Ready {
        return Ok(None);
    }
    let run_state: String = tx
        .query_row(
            "SELECT state FROM workflow_runs WHERE run_id = ?1",
            [run_id.to_string()],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(format!("run {run_id}")))?;
    if run_state != "running" {
        return Ok(None);
    }
    if let Some(action_str) = tx
        .query_row(
            "SELECT action_id FROM actions
             WHERE run_id = ?1
               AND state IN ('dispatching', 'in_flight', 'cancel_requested', 'outcome_unknown')
               AND disposition IS NULL
             LIMIT 1",
            [run_id.to_string()],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        return Err(StoreError::ActionOutcomeUnknown {
            action_id: action_str.parse()?,
            detail: "effet non résolu : reprise replay bloquée".to_owned(),
        });
    }

    let worker: Option<(String, String, i64, i64, String, Option<String>)> = tx
        .query_row(
            "SELECT w.replay_worker_id, w.step_id, w.daemon_epoch, w.revision, w.state,
                    (SELECT m.project_id FROM missions m JOIN workflow_runs wr ON wr.mission_id = m.mission_id WHERE wr.run_id = w.run_id)
             FROM replay_workers w
             WHERE w.run_id = ?1
             ORDER BY w.rowid DESC LIMIT 1",
            [run_id.to_string()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((worker_str, step_str, worker_epoch, worker_rev, worker_state, proj_str)) = worker
    else {
        return Ok(None);
    };
    let worker_id: ReplayWorkerId = worker_str.parse()?;
    let cur_epoch_i64 = i64::try_from(daemon.daemon_epoch.as_u64()).unwrap_or(i64::MAX);
    if worker_state == "waiting_durable" && worker_epoch == cur_epoch_i64 {
        crate::admission::requeue(
            tx,
            cfg,
            now,
            AdmissionUnit::Replay(worker_id),
            Revision::new(u64::try_from(worker_rev).unwrap_or(0)),
        )?;
        return Ok(Some(worker_id));
    }

    if matches!(
        worker_state.as_str(),
        "queued" | "admitted" | "running" | "checkpointing" | "waiting_durable" | "reconciling"
    ) && (worker_epoch < cur_epoch_i64
        || matches!(worker_state.as_str(), "waiting_durable" | "reconciling"))
    {
        tx_requeue_stale_replay_worker(
            tx,
            cfg,
            &daemon,
            now,
            run_id,
            worker_id,
            &step_str,
            worker_rev,
            proj_str.as_deref(),
        )?;
    }
    Ok(Some(worker_id))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Libération réservations/baux hérités et réenfilement propre d'un worker de replay"
)]
fn tx_requeue_stale_replay_worker(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
    worker_id: ReplayWorkerId,
    step_str: &str,
    worker_rev: i64,
    proj_str: Option<&str>,
) -> Result<(), StoreError> {
    let worker_str = worker_id.to_string();
    let mut res_stmt = tx.prepare(
        "SELECT reservation_id FROM capacity_reservations
         WHERE owner_type = 'replay_worker' AND owner_id = ?1
           AND state IN ('held', 'reconciling')",
    )?;
    let reservations = res_stmt
        .query_map([&worker_str], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(res_stmt);
    for res_s in reservations {
        let res_id: ReservationId = res_s.parse()?;
        tx_release_capacity_reservation_verified(tx, now, res_id)?;
    }
    tx.execute(
        "UPDATE resource_leases SET state = 'revoked'
         WHERE owner_type = 'replay_worker' AND owner_id = ?1
           AND state IN ('held', 'suspect', 'reconciling')",
        [&worker_str],
    )?;
    let next_rev = Revision::new(u64::try_from(worker_rev).unwrap_or(0).saturating_add(1));
    let cur_epoch_i64 = i64::try_from(daemon.daemon_epoch.as_u64()).unwrap_or(i64::MAX);
    tx.execute(
        "UPDATE replay_workers
         SET state = 'queued', wait_reason = NULL, daemon_epoch = ?1,
             attempt_ordinal = attempt_ordinal + 1, fence = 0,
             queued_at_ms = ?2, revision = ?3
         WHERE replay_worker_id = ?4",
        params![
            cur_epoch_i64,
            now.as_i64(),
            i64::try_from(next_rev.as_u64()).unwrap_or(i64::MAX),
            worker_str,
        ],
    )?;
    tx.execute(
        "UPDATE step_instances SET state = 'ready', revision = revision + 1
         WHERE step_id = ?1 AND state = 'running'",
        [step_str],
    )?;
    let project = proj_str.map(str::parse::<ProjectId>).transpose()?;
    let _ = append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        "replay_worker",
        worker_id.as_uuid(),
        next_rev,
        project,
        "ReplayWorkerQueued",
        &json!({
            "replay_worker_id": worker_id,
            "run_id": run_id,
            "recovered_across_epoch": true,
            "new_daemon_epoch": daemon.daemon_epoch,
        }),
    )?;
    Ok(())
}

struct ReplayRunWorkerRow {
    run_id: RunId,
    replay_worker_id: ReplayWorkerId,
    wf_ver_id: String,
    def_hash: String,
    bundle_hash: String,
    run_state: String,
    run_rev: i64,
    proj_str: String,
    step_id: String,
    node_id: String,
    worker_rev: i64,
}

fn load_replay_run_worker_row_tx(
    tx: &Transaction<'_>,
    run_id: RunId,
    replay_worker_id: ReplayWorkerId,
) -> Result<ReplayRunWorkerRow, StoreError> {
    tx.query_row(
        "SELECT r.workflow_version_id, v.content_hash, r.effective_bundle_hash, r.state, r.revision,
                m.project_id, w.step_id, s.definition_node_id, w.revision
         FROM workflow_runs r
         JOIN workflow_versions v ON v.workflow_version_id = r.workflow_version_id
         JOIN missions m ON m.mission_id = r.mission_id
         JOIN replay_workers w ON w.run_id = r.run_id
         JOIN step_instances s ON s.step_id = w.step_id
         WHERE r.run_id = ?1 AND w.replay_worker_id = ?2",
        params![run_id.to_string(), replay_worker_id.to_string()],
        |r| {
            Ok(ReplayRunWorkerRow {
                run_id,
                replay_worker_id,
                wf_ver_id: r.get(0)?,
                def_hash: r.get(1)?,
                bundle_hash: r.get(2)?,
                run_state: r.get(3)?,
                run_rev: r.get(4)?,
                proj_str: r.get(5)?,
                step_id: r.get(6)?,
                node_id: r.get(7)?,
                worker_rev: r.get(8)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| StoreError::NotFound(format!("run replay {run_id}")))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Clôture atomique réussie du run, step, worker, timers, bail et capacité"
)]
fn tx_complete_replay_run(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
    replay_worker_id: ReplayWorkerId,
    reservation_id: ReservationId,
    lease_id: LeaseId,
    fence: Fence,
) -> Result<EventCursor, StoreError> {
    let row = load_replay_run_worker_row_tx(tx, run_id, replay_worker_id)?;
    let run_str = run_id.to_string();
    let worker_str = replay_worker_id.to_string();
    let cur_run_state = parse_run_state(&row.run_state)?;
    let succeeded = transition_run(
        cur_run_state,
        RunEvent::BodyClosed {
            done: unleash_domain::GuardTruth::True,
        },
    )?;
    tx_verify_complete_replay_preconditions(tx, &run_str, &row.step_id)?;

    let next_worker_rev =
        Revision::new(u64::try_from(row.worker_rev).unwrap_or(0).saturating_add(1));
    tx.execute(
        "UPDATE replay_workers SET state = 'ended', revision = ?1 WHERE replay_worker_id = ?2",
        params![
            i64::try_from(next_worker_rev.as_u64()).unwrap_or(i64::MAX),
            worker_str,
        ],
    )?;
    tx.execute(
        "UPDATE step_instances SET state = 'succeeded', revision = revision + 1 WHERE step_id = ?1",
        [&row.step_id],
    )?;
    let next_run_rev = Revision::new(u64::try_from(row.run_rev).unwrap_or(0).saturating_add(1));
    tx.execute(
        "UPDATE workflow_runs SET state = ?1, revision = ?2, ended_at_ms = ?3 WHERE run_id = ?4",
        params![
            succeeded.to_string(),
            i64::try_from(next_run_rev.as_u64()).unwrap_or(i64::MAX),
            now.as_i64(),
            run_str,
        ],
    )?;
    tx.execute(
        "UPDATE workflow_timers SET state = 'cancelled', revision = revision + 1
         WHERE run_id = ?1 AND state = 'armed'",
        [&run_str],
    )?;
    tx_release_lease(tx, lease_id)?;
    tx_release_capacity_reservation_verified(tx, now, reservation_id)?;

    let project: ProjectId = row.proj_str.parse()?;
    let _ = append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        "replay_worker",
        replay_worker_id.as_uuid(),
        next_worker_rev,
        Some(project),
        "ReplayWorkerEnded",
        &json!({
            "replay_worker_id": replay_worker_id,
            "run_id": run_id,
            "step_id": row.step_id,
            "fence": fence,
        }),
    )?;
    append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        run_id.as_uuid(),
        next_run_rev,
        Some(project),
        "RunTerminated",
        &json!({
            "run_id": run_id,
            "workflow_version_id": row.wf_ver_id,
            "definition_hash": row.def_hash,
            "effective_bundle_hash": row.bundle_hash,
            "definition_node_id": row.node_id,
            "state": succeeded.to_string(),
            "ended_at_ms": now,
            "model_dispatch_count": 0,
        }),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Blocage explicite avec maintien de réservation/bail sur effet outcome_unknown"
)]
fn tx_block_replay_on_unknown(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    row: &ReplayRunWorkerRow,
    reservation_lease: Option<(ReservationId, LeaseId, Fence)>,
    code: &str,
    message: &str,
) -> Result<EventCursor, StoreError> {
    let cur_state = parse_run_state(&row.run_state)?;
    let blocked = transition_run(cur_state, RunEvent::EffectUnknown)?;
    let next_run_rev = Revision::new(u64::try_from(row.run_rev).unwrap_or(0).saturating_add(1));
    let next_worker_rev =
        Revision::new(u64::try_from(row.worker_rev).unwrap_or(0).saturating_add(1));
    let project: ProjectId = row.proj_str.parse()?;
    tx.execute(
        "UPDATE workflow_runs SET state = ?1, revision = ?2 WHERE run_id = ?3",
        params![
            blocked.to_string(),
            i64::try_from(next_run_rev.as_u64()).unwrap_or(i64::MAX),
            row.run_id.to_string(),
        ],
    )?;
    tx.execute(
        "UPDATE replay_workers SET state = 'reconciling', revision = ?1 WHERE replay_worker_id = ?2",
        params![
            i64::try_from(next_worker_rev.as_u64()).unwrap_or(i64::MAX),
            row.replay_worker_id.to_string(),
        ],
    )?;
    if let Some((res_id, lease_id, _)) = reservation_lease {
        tx.execute(
            "UPDATE capacity_reservations SET state = 'reconciling' WHERE reservation_id = ?1 AND state = 'held'",
            [res_id.to_string()],
        )?;
        tx.execute(
            "UPDATE resource_leases SET state = 'reconciling' WHERE lease_id = ?1 AND state = 'held'",
            [lease_id.to_string()],
        )?;
    }
    append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        row.run_id.as_uuid(),
        next_run_rev,
        Some(project),
        "RunBlocked",
        &json!({
            "run_id": row.run_id,
            "workflow_version_id": row.wf_ver_id,
            "definition_hash": row.def_hash,
            "effective_bundle_hash": row.bundle_hash,
            "definition_node_id": row.node_id,
            "state": blocked.to_string(),
            "code": code,
            "message": message,
        }),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Clôture échec mécanique avec libération de bail/capacité et RunTerminated"
)]
fn tx_fail_replay_run(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    row: &ReplayRunWorkerRow,
    reservation_lease: Option<(ReservationId, LeaseId, Fence)>,
    code: &str,
    message: &str,
) -> Result<EventCursor, StoreError> {
    let cur_state = parse_run_state(&row.run_state)?;
    let failed = transition_run(
        cur_state,
        RunEvent::UnhandledFailure {
            activities_closed: true,
        },
    )?;
    let next_run_rev = Revision::new(u64::try_from(row.run_rev).unwrap_or(0).saturating_add(1));
    let next_worker_rev =
        Revision::new(u64::try_from(row.worker_rev).unwrap_or(0).saturating_add(1));
    let project: ProjectId = row.proj_str.parse()?;
    let run_str = row.run_id.to_string();
    tx.execute(
        "UPDATE replay_workers SET state = 'failed', revision = ?1 WHERE replay_worker_id = ?2",
        params![
            i64::try_from(next_worker_rev.as_u64()).unwrap_or(i64::MAX),
            row.replay_worker_id.to_string(),
        ],
    )?;
    tx.execute(
        "UPDATE step_instances SET state = 'failed', revision = revision + 1 WHERE step_id = ?1",
        [&row.step_id],
    )?;
    tx.execute(
        "UPDATE workflow_runs SET state = ?1, revision = ?2, ended_at_ms = ?3 WHERE run_id = ?4",
        params![
            failed.to_string(),
            i64::try_from(next_run_rev.as_u64()).unwrap_or(i64::MAX),
            now.as_i64(),
            run_str,
        ],
    )?;
    tx.execute(
        "UPDATE workflow_timers SET state = 'cancelled', revision = revision + 1
         WHERE run_id = ?1 AND state = 'armed'",
        [&run_str],
    )?;
    if let Some((res_id, lease_id, _)) = reservation_lease {
        let _ = tx_release_lease(tx, lease_id);
        let _ = tx_release_capacity_reservation_verified(tx, now, res_id);
    }
    append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        row.run_id.as_uuid(),
        next_run_rev,
        Some(project),
        "RunTerminated",
        &json!({
            "run_id": row.run_id,
            "workflow_version_id": row.wf_ver_id,
            "definition_hash": row.def_hash,
            "effective_bundle_hash": row.bundle_hash,
            "definition_node_id": row.node_id,
            "state": failed.to_string(),
            "code": code,
            "message": message,
            "ended_at_ms": now,
        }),
    )
}

#[derive(Debug, PartialEq, Eq)]
struct EligibleWorkerSnapshot {
    run_id: String,
    step_id: String,
    worker_revision: Revision,
    authority_generation: AuthorityGeneration,
    daemon_epoch: DaemonEpoch,
    source_revision: Revision,
}

fn read_eligible_worker_snapshot(
    conn: &Connection,
    daemon: &DaemonStateRow,
    replay_worker_id: ReplayWorkerId,
) -> Result<Option<EligibleWorkerSnapshot>, StoreError> {
    let source_rev_i64: i64 = conn.query_row(
        "SELECT revision FROM admission_source_clock WHERE singleton = 1",
        [],
        |r| r.get(0),
    )?;
    let source_revision = Revision::new(u64::try_from(source_rev_i64).unwrap_or(0));
    let epoch_i64 = i64::try_from(daemon.daemon_epoch.as_u64()).unwrap_or(i64::MAX);
    let row: Option<(String, String, i64, String)> = conn
        .query_row(
            "SELECT w.run_id, w.step_id, w.revision, m.project_id
             FROM replay_workers w
             JOIN step_instances s ON s.step_id = w.step_id AND s.run_id = w.run_id
             JOIN workflow_runs r ON r.run_id = w.run_id
             JOIN missions m ON m.mission_id = r.mission_id
             JOIN projects p ON p.project_id = m.project_id
             WHERE w.replay_worker_id = ?1
               AND w.state = 'queued'
               AND w.wait_reason IS NULL
               AND w.admission_class = 'work'
               AND w.authority_generation = ?2
               AND w.daemon_epoch = ?3
               AND s.state IN ('ready', 'queued')
               AND r.state = 'running'
               AND p.state = 'active'",
            params![
                replay_worker_id.to_string(),
                daemon.authority_generation.to_string(),
                epoch_i64
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((run_id_str, step_id, w_rev, proj_str)) = row else {
        return Ok(None);
    };
    let project: ProjectId = proj_str.parse()?;
    let run_id: RunId = run_id_str.parse()?;
    if ensure_scope_not_frozen_conn(conn, Some(project), Some(run_id)).is_err()
        || ensure_subject_not_blocked_conn(conn, SubjectKind::Workflow, &run_id_str, Some(project))
            .is_err()
    {
        return Ok(None);
    }
    let has_blocking_action: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM actions
            WHERE run_id = ?1
              AND state IN ('dispatching', 'in_flight', 'outcome_unknown', 'cancel_requested')
              AND disposition IS NULL
        )",
        [&run_id_str],
        |r| r.get(0),
    )?;
    if has_blocking_action {
        return Ok(None);
    }
    Ok(Some(EligibleWorkerSnapshot {
        run_id: run_id_str,
        step_id,
        worker_revision: Revision::new(u64::try_from(w_rev).unwrap_or(0)),
        authority_generation: daemon.authority_generation,
        daemon_epoch: daemon.daemon_epoch,
        source_revision,
    }))
}

fn ensure_scope_not_frozen_conn(
    conn: &Connection,
    project: Option<ProjectId>,
    run: Option<RunId>,
) -> Result<(), StoreError> {
    let proj_s = project.map(|p| p.to_string());
    let run_s = run.map(|r| r.to_string());
    let frozen: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM frozen_scopes
            WHERE state = 'frozen'
              AND (scope_kind = 'global'
                   OR (?1 IS NOT NULL AND scope_kind = 'project' AND scope_id = ?1)
                   OR (?2 IS NOT NULL AND scope_kind = 'workflow_run' AND scope_id = ?2))
        )",
        params![proj_s, run_s],
        |r| r.get(0),
    )?;
    if frozen {
        return Err(StoreError::RecoveryInProgress("portée gelée".to_owned()));
    }
    Ok(())
}

fn ensure_subject_not_blocked_conn(
    conn: &Connection,
    kind: SubjectKind,
    subject_id: &str,
    project_id: Option<ProjectId>,
) -> Result<(), StoreError> {
    let scope_id = project_id.map_or_else(|| "global".to_owned(), |p| p.to_string());
    let blocked: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM subject_suspensions
            WHERE subject_kind = ?1 AND subject_id = ?2
              AND status IN ('suspended', 'revoked')
              AND (scope_kind = 'global' OR (scope_kind = 'project' AND scope_id = ?3))
        )",
        params![kind.as_str(), subject_id, scope_id],
        |r| r.get(0),
    )?;
    if blocked {
        return Err(StoreError::CapabilityDenied {
            reason: unleash_protocol::ReasonCode::SubjectSuspended,
            message: format!("sujet '{subject_id}' suspendu"),
        });
    }
    Ok(())
}

fn read_mechanical_replay_state_conn(
    conn: &Connection,
    cfg: &StoreConfig,
    run_id: RunId,
) -> Result<MechanicalReplayState, StoreError> {
    let run_str = run_id.to_string();
    let header = read_replay_run_header_conn(conn, cfg, &run_str, run_id)?;
    let automation = read_replay_automation_inputs_conn(conn, cfg, &run_str)?;
    let (worker, definition_node_id, step_state, step_revision) =
        read_replay_worker_row_conn(conn, run_id, &run_str)?;
    let cursor = read_for_each_cursor_conn(conn, worker.step_id)?;
    let active_reservation = read_active_reservation_conn(conn, worker.replay_worker_id)?;
    let actions = read_replay_actions_conn(conn, &run_str)?;

    Ok(MechanicalReplayState {
        run_id,
        project_id: header.project_id,
        mission_id: header.mission_id,
        workflow_version_id: header.workflow_version_id,
        run_state: header.run_state,
        run_revision: header.run_revision,
        step_activations_used: header.step_activations_used,
        max_step_activations: header.max_step_activations,
        workflow_json: header.workflow_json,
        automation,
        step_id: worker.step_id,
        definition_node_id,
        step_state,
        step_revision,
        cursor,
        worker,
        active_reservation,
        actions,
    })
}

struct ReplayRunHeader {
    project_id: ProjectId,
    mission_id: String,
    workflow_version_id: String,
    run_state: String,
    run_revision: Revision,
    step_activations_used: u64,
    max_step_activations: u64,
    workflow_json: Value,
}

fn read_replay_run_header_conn(
    conn: &Connection,
    cfg: &StoreConfig,
    run_str: &str,
    run_id: RunId,
) -> Result<ReplayRunHeader, StoreError> {
    let (
        proj_str,
        mission_id,
        workflow_version_id,
        def_hash_str,
        run_state,
        run_rev,
        used_acts,
        max_acts,
    ): (String, String, String, String, String, i64, i64, i64) = conn
        .query_row(
            "SELECT m.project_id, r.mission_id, r.workflow_version_id, v.content_hash, r.state,
                    r.revision, r.step_activations_used, r.max_step_activations
             FROM workflow_runs r
             JOIN missions m ON m.mission_id = r.mission_id
             JOIN workflow_versions v ON v.workflow_version_id = r.workflow_version_id
             WHERE r.run_id = ?1",
            [run_str],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(format!("run {run_id}")))?;
    let def_hash = parse_hash(&def_hash_str)?;
    let def_bytes = read_verified_object_bytes_conn(conn, cfg, def_hash)?;
    Ok(ReplayRunHeader {
        project_id: proj_str.parse()?,
        mission_id,
        workflow_version_id,
        run_state,
        run_revision: Revision::new(u64::try_from(run_rev).unwrap_or(0)),
        step_activations_used: u64::try_from(used_acts).unwrap_or(0),
        max_step_activations: u64::try_from(max_acts).unwrap_or(0),
        workflow_json: serde_json::from_slice(&def_bytes)?,
    })
}

fn read_replay_automation_inputs_conn(
    conn: &Connection,
    cfg: &StoreConfig,
    run_str: &str,
) -> Result<Option<MechanicalAutomationInputs>, StoreError> {
    let auto_row: Option<(String, String, String, String, String, String, i64)> = conn
        .query_row(
            "SELECT ar.automation_version_id, ar.data_revision_id, ar.automation_mode,
                    ar.model_policy, adr.content_hash, adr.parser_profile_hash, adr.row_count
             FROM automation_runs ar
             JOIN automation_data_revisions adr ON adr.data_revision_id = ar.data_revision_id
             WHERE ar.run_id = ?1",
            [run_str],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    auto_row
        .map(
            |(
                automation_version_id,
                data_revision_id,
                automation_mode,
                model_policy,
                data_hash_str,
                profile_hash_str,
                row_count_i64,
            )| {
                let data_content_hash = parse_hash(&data_hash_str)?;
                let data_bytes = read_verified_object_bytes_conn(conn, cfg, data_content_hash)?;
                Ok(MechanicalAutomationInputs {
                    automation_version_id,
                    data_revision_id,
                    automation_mode,
                    model_policy,
                    data_content_hash,
                    parser_profile_hash: parse_hash(&profile_hash_str)?,
                    row_count: u64::try_from(row_count_i64).unwrap_or(0),
                    data_bytes,
                })
            },
        )
        .transpose()
}

fn read_replay_worker_row_conn(
    conn: &Connection,
    run_id: RunId,
    run_str: &str,
) -> Result<(MechanicalReplayWorkerRow, String, String, Revision), StoreError> {
    let (
        worker_str,
        step_str,
        attempt_ord,
        auth_str,
        epoch_i64,
        fence_i64,
        worker_state,
        wait_reason,
        w_rev,
        definition_node_id,
        step_state,
        step_rev,
    ): (
        String,
        String,
        i64,
        String,
        i64,
        i64,
        String,
        Option<String>,
        i64,
        String,
        String,
        i64,
    ) = conn
        .query_row(
            "SELECT w.replay_worker_id, w.step_id, w.attempt_ordinal, w.authority_generation,
                    w.daemon_epoch, w.fence, w.state, w.wait_reason, w.revision,
                    s.definition_node_id, s.state, s.revision
             FROM replay_workers w
             JOIN step_instances s ON s.step_id = w.step_id
             WHERE w.run_id = ?1
             ORDER BY w.rowid DESC LIMIT 1",
            [run_str],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(format!("worker replay absent pour run {run_id}")))?;
    Ok((
        MechanicalReplayWorkerRow {
            replay_worker_id: worker_str.parse()?,
            step_id: step_str.parse()?,
            attempt_ordinal: u64::try_from(attempt_ord).unwrap_or(1),
            authority_generation: auth_str.parse()?,
            daemon_epoch: DaemonEpoch::new(u64::try_from(epoch_i64).unwrap_or(0)),
            fence: Fence::new(u64::try_from(fence_i64).unwrap_or(0)),
            state: worker_state,
            wait_reason,
            revision: Revision::new(u64::try_from(w_rev).unwrap_or(0)),
        },
        definition_node_id,
        step_state,
        Revision::new(u64::try_from(step_rev).unwrap_or(0)),
    ))
}

fn read_for_each_cursor_conn(
    conn: &Connection,
    step_id: StepId,
) -> Result<Option<ForEachCursorProjection>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT step_id, data_digest, item_count, next_index, batch_start, phase, item_results_ref, revision
             FROM for_each_cursors WHERE step_id = ?1",
            [step_id.to_string()],
            |r| {
                Ok(ForEachCursorProjection {
                    step_id: r.get(0)?,
                    data_digest: r.get(1)?,
                    item_count: r.get(2)?,
                    next_index: r.get(3)?,
                    batch_start: r.get(4)?,
                    phase: r.get(5)?,
                    item_results_ref: r.get(6)?,
                    revision: r.get(7)?,
                })
            },
        )
        .optional()?)
}

fn read_active_reservation_conn(
    conn: &Connection,
    replay_worker_id: ReplayWorkerId,
) -> Result<Option<ActiveMechanicalReservation>, StoreError> {
    let active_res_row: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT c.reservation_id, l.lease_id, l.fence
             FROM capacity_reservations c
             JOIN resource_leases l ON l.owner_type = c.owner_type AND l.owner_id = c.owner_id
             WHERE c.owner_type = 'replay_worker'
               AND c.owner_id = ?1
               AND c.state IN ('held', 'reconciling')
               AND l.state IN ('held', 'suspect', 'reconciling')
             ORDER BY c.rowid DESC LIMIT 1",
            [replay_worker_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    active_res_row
        .map(|(res_s, lease_s, f_i64)| {
            Ok(ActiveMechanicalReservation {
                reservation_id: res_s.parse()?,
                lease_id: lease_s.parse()?,
                fence: Fence::new(u64::try_from(f_i64).unwrap_or(0)),
            })
        })
        .transpose()
}

fn read_replay_actions_conn(
    conn: &Connection,
    run_str: &str,
) -> Result<Vec<ReplayActionRecord>, StoreError> {
    let mut act_stmt = conn.prepare(
        "SELECT action_id, COALESCE(step_id, ''), COALESCE(replay_worker_id, ''), action_type,
                provider_idempotency_key, state, fence, disposition, revision
         FROM actions WHERE run_id = ?1 AND origin_kind = 'replay' ORDER BY rowid ASC",
    )?;
    let rows = act_stmt
        .query_map([run_str], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, i64>(8)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(aid, sid, wid, atype, idem, st, f_i64, disp, rev)| {
            Ok(ReplayActionRecord {
                action_id: aid.parse()?,
                step_id: sid.parse()?,
                replay_worker_id: wid.parse()?,
                action_type: atype,
                provider_idempotency_key: idem,
                state: st,
                fence: Fence::new(u64::try_from(f_i64).unwrap_or(0)),
                disposition: disp,
                revision: Revision::new(u64::try_from(rev).unwrap_or(0)),
            })
        })
        .collect()
}

fn tx_verify_complete_replay_preconditions(
    tx: &Transaction<'_>,
    run_str: &str,
    step_id: &str,
) -> Result<(), StoreError> {
    if let Some((item_count, next_index, batch_start, phase)) = tx
        .query_row(
            "SELECT item_count, next_index, batch_start, phase
             FROM for_each_cursors WHERE step_id = ?1",
            [step_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?
        && (next_index != item_count || batch_start != item_count || phase != "body")
    {
        return Err(invalid(
            "clôture du run refusée : le curseur for_each n'est pas terminé",
        ));
    }
    let bad_actions: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM actions
            WHERE run_id = ?1
              AND state IN ('dispatching', 'in_flight', 'cancel_requested', 'outcome_unknown', 'observed_failure')
              AND disposition IS NULL
        )",
        [run_str],
        |r| r.get(0),
    )?;
    if bad_actions {
        return Err(invalid(
            "clôture du run refusée : actions non réussies ou non résolues",
        ));
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Avancement atomique du curseur for_each et émission de ForEachItemCompleted / ForEachBatchCompleted"
)]
fn advance_cursor_item_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    project: Option<ProjectId>,
    run_id: RunId,
    step_id: StepId,
    adv: &ItemCursorAdvance,
) -> Result<EventCursor, StoreError> {
    let step_str = step_id.to_string();
    let (item_count_i64, next_idx_i64, batch_start_i64, phase, c_rev): (
        i64,
        i64,
        i64,
        String,
        i64,
    ) = tx
        .query_row(
            "SELECT item_count, next_index, batch_start, phase, revision
             FROM for_each_cursors WHERE step_id = ?1 AND run_id = ?2",
            params![step_str, run_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::NotFound(format!("curseur for_each absent pour step {step_id}"))
        })?;
    if phase != "body" {
        return Err(invalid(
            "curseur for_each en phase after_batch : clôture du lot requise avant l'item suivant",
        ));
    }
    let item_count = u64::try_from(item_count_i64).unwrap_or(0);
    let next_idx = u64::try_from(next_idx_i64).unwrap_or(0);
    let batch_start = u64::try_from(batch_start_i64).unwrap_or(0);
    if adv.item_index != next_idx || adv.item_index >= item_count {
        return Err(invalid(&format!(
            "index item for_each {} hors séquence (attendu {}, total {})",
            adv.item_index, next_idx, item_count
        )));
    }
    let new_next = adv.item_index.saturating_add(1);
    let batch_len = new_next.saturating_sub(batch_start);
    let batch_complete =
        (adv.batch_size > 0 && batch_len >= adv.batch_size) || new_next == item_count;
    let (new_batch_start, new_phase) = if batch_complete && adv.has_after_batch {
        (batch_start, "after_batch")
    } else if batch_complete {
        (new_next, "body")
    } else {
        (batch_start, "body")
    };
    tx.execute(
        "UPDATE for_each_cursors
         SET next_index = ?1, batch_start = ?2, phase = ?3,
             item_results_ref = COALESCE(?4, item_results_ref), revision = ?5
         WHERE step_id = ?6",
        params![
            i64::try_from(new_next).unwrap_or(i64::MAX),
            i64::try_from(new_batch_start).unwrap_or(i64::MAX),
            new_phase,
            adv.item_results_ref.as_deref(),
            c_rev.saturating_add(1),
            step_str,
        ],
    )?;

    let run_rev = read_and_bump_run_rev_tx(tx, run_id)?;
    let mut cursor = append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        run_id.as_uuid(),
        run_rev,
        project,
        "ForEachItemCompleted",
        &json!({
            "run_id": run_id,
            "step_id": step_id,
            "item_index": adv.item_index,
            "next_index": new_next,
            "item_count": item_count,
            "phase": new_phase,
        }),
    )?;
    if batch_complete && !adv.has_after_batch {
        let batch_rev = read_and_bump_run_rev_tx(tx, run_id)?;
        cursor = append_internal_event(
            tx,
            cfg,
            daemon,
            now,
            AggregateKind::WorkflowRun.as_str(),
            run_id.as_uuid(),
            batch_rev,
            project,
            "ForEachBatchCompleted",
            &json!({
                "run_id": run_id,
                "step_id": step_id,
                "batch_start": batch_start,
                "end_exclusive": new_next,
            }),
        )?;
    }
    Ok(cursor)
}

fn read_and_bump_run_rev_tx(tx: &Transaction<'_>, run_id: RunId) -> Result<Revision, StoreError> {
    let rev_i64: i64 = tx.query_row(
        "SELECT revision FROM workflow_runs WHERE run_id = ?1",
        [run_id.to_string()],
        |r| r.get(0),
    )?;
    let next = Revision::new(u64::try_from(rev_i64).unwrap_or(0).saturating_add(1).max(1));
    tx.execute(
        "UPDATE workflow_runs SET revision = ?1 WHERE run_id = ?2",
        params![
            i64::try_from(next.as_u64()).unwrap_or(i64::MAX),
            run_id.to_string()
        ],
    )?;
    Ok(next)
}

fn tx_upsert_system_principal(
    tx: &Transaction<'_>,
    principal_id: &str,
    now: TimestampMs,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO principals (principal_id, principal_kind, actor_id, state, created_at_ms)
         VALUES (?1, 'system', ?1, 'active', ?2)
         ON CONFLICT(principal_id) DO UPDATE SET state = 'active'",
        params![principal_id, now.as_i64()],
    )?;
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Émission homogène événement + outbox F001 pour les transitions replay"
)]
fn append_internal_event(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    aggregate_type: &str,
    aggregate_id: Uuid,
    aggregate_revision: Revision,
    project_id: Option<ProjectId>,
    event_type: &str,
    payload: &Value,
) -> Result<EventCursor, StoreError> {
    let event_id = cfg.id_generator.new_uuid();
    let agg_rev_i64 = i64::try_from(aggregate_revision.as_u64())
        .unwrap_or(1)
        .max(1);
    let payload_str = serde_json::to_string(payload)?;
    let payload_hash = canonical_sha256(payload)?.to_string();
    let agg_id_str = aggregate_id.to_string();
    let stream_str = daemon.stream_id.to_string();
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
            event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms, recorded_at_ms,
            payload_json, payload_state, payload_hash, sensitivity, causation_kind, causation_id, correlation_id
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            (SELECT COALESCE(MAX(event_ordinal) + 1, 0) FROM events WHERE aggregate_type = ?3 AND aggregate_id = ?4 AND aggregate_revision = ?5),
            ?6, 1, ?7, 'system:scheduler', 'system:scheduler', ?8, ?8,
            ?9, 'full', ?10, ?11, 'external', ?4, ?1
         )",
        params![
            event_id.to_string(),
            stream_str,
            aggregate_type,
            agg_id_str,
            agg_rev_i64,
            event_type,
            project_id.map(|p| p.to_string()),
            now.as_i64(),
            payload_str,
            payload_hash,
            "project",
        ],
    )?;
    let seq_i64 = tx.last_insert_rowid();
    let seq = u64::try_from(seq_i64).map_err(|_| invalid("séquence événement négative"))?;
    for dest in ["clients", "harness"] {
        tx.execute(
            "INSERT INTO outbox (event_id, destination, state, next_attempt_at_ms, authority_generation, consumer_version, delivery_key)
             VALUES (?1, ?2, 'pending', ?3, ?4, ?5, ?6)",
            params![
                event_id.to_string(),
                dest,
                now.as_i64(),
                daemon.authority_generation.to_string(),
                cfg.consumer_version,
                format!("{event_id}:{dest}"),
            ],
        )?;
    }
    Ok(EventCursor::new(
        daemon.stream_id,
        unleash_domain::Sequence::new(seq),
    ))
}

fn invalid(msg: &str) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: msg.to_owned(),
    }
}

#[cfg(test)]
#[allow(dead_code, reason = "Fixture de run partagée")]
#[path = "../tests/support/workflow_run.rs"]
mod test_workflow_run;

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "Tests de replay mécanique sur Store SQLite réel"
)]
mod tests {
    use super::test_workflow_run as workflow_run;
    use super::*;
    use crate::{
        AdmissionDecision, AdmissionOutcome, ExecutionPoolParams, budgets::BudgetReservationRequest,
    };
    use std::collections::BTreeMap;
    use unleash_domain::{ActorId, AgentLevel, PoolId};
    use unleash_testkit::local_test_dir;

    fn admit_replay(
        store: &UnleashStore,
        pool: PoolId,
        worker_id: ReplayWorkerId,
    ) -> crate::AdmissionCommit {
        store
            .observe_replay_worker_eligibility(worker_id)
            .unwrap()
            .expect("eligibility observation recorded");
        let snap = store.execution_admission_snapshot(pool).unwrap();
        let unit = AdmissionUnit::Replay(worker_id);
        let cand = snap
            .queued
            .iter()
            .find(|c| c.unit == unit)
            .expect("replay worker in queued snapshot");
        let mut deltas = BTreeMap::new();
        for other in snap
            .queued
            .iter()
            .filter(|c| c.class == cand.class && c.eligibility_evidence.is_some())
        {
            let key = other.project_id;
            deltas.insert(key, i64::from(snap.fairness.get(&key).map_or(1, |v| v.0)));
        }
        let sum: i64 = deltas.values().sum();
        *deltas.entry(cand.project_id).or_default() -= sum;
        let (outcome, ()) = store
            .commit_execution_admission_with_report(pool, snap.token, |_| {
                Ok((
                    AdmissionDecision::Admit {
                        unit,
                        deficit_deltas: deltas,
                        consecutive_controls: 0,
                        budgets: Vec::<BudgetReservationRequest>::new(),
                    },
                    (),
                ))
            })
            .unwrap();
        let AdmissionOutcome::Admitted(commit) = outcome else {
            panic!("expected Admitted for replay worker");
        };
        *commit
    }

    #[test]
    fn t_auto01_store_zero_agent_for_each_start_interrupt_and_resume_renewed_fence_no_duplicate() {
        let dir = local_test_dir("auto01-store-replay-cycle").unwrap();
        let (f, create, caller) = workflow_run::prepare(
            StoreConfig::new(dir.path()),
            ActorId::new("user:workflow-fixture").unwrap(),
            AgentLevel::N,
            |w, s, p| {
                s["scopes"]["implementation"] = json!({"scope_id": p, "scope_revision": 1});
                w["schema_version"] = json!("unleash.workflow.v1.2");
                w["model_policy"] = json!("forbidden");
                w["bindings"] = json!({});
                w["budget"] = json!({
                    "max_duration_seconds": 86400,
                    "max_step_activations": 20,
                    "max_llm_calls": 0,
                    "max_output_tokens": 0,
                    "max_cost_microusd": 0,
                    "max_agent_executions": 0,
                    "max_concurrent_action_executions": 1
                });
                w["body"] = json!({
                    "id": "rows",
                    "kind": "for_each",
                    "items": {"source": "path", "path": "/input/rows"},
                    "max_items": 10,
                    "batch_size": 1,
                    "body": {
                        "id": "observe-row",
                        "kind": "action",
                        "operation": {"id": "fixture.observe-row", "version": 1},
                        "contract_profile": {"id": "fixture.observation", "version": 1},
                        "scope_key": "implementation",
                        "inputs": {},
                        "timeout_seconds": 30,
                        "max_attempts": 1,
                        "retry_policy": "never"
                    },
                    "after_batch": {
                        "id": "record-batch",
                        "kind": "action",
                        "operation": {"id": "fixture.record-batch", "version": 1},
                        "contract_profile": {"id": "fixture.observation", "version": 1},
                        "scope_key": "implementation",
                        "inputs": {},
                        "timeout_seconds": 30,
                        "max_attempts": 1,
                        "retry_policy": "never"
                    }
                });
                w["completion"] =
                    json!({"success_when": {"op": "exists", "path": "/results/rows/outputs"}});
            },
        );
        let pool = PoolId::from_u128(0xF019_0001);
        f.store
            .configure_execution_pool(ExecutionPoolParams {
                pool_id: pool,
                ..ExecutionPoolParams::default()
            })
            .unwrap();
        let project = create.project_id.unwrap();
        let run_id = workflow_run::RUN;
        f.store
            .create_prepared_workflow_run(create, caller.clone())
            .unwrap();
        let start_rcpt = f
            .store
            .start_prepared_workflow_run(
                f.envelope(23, run_id.as_uuid(), Revision::new(1), "StartRun"),
                caller,
            )
            .unwrap();
        assert_eq!(start_rcpt.receipt().new_revision, Revision::new(2));

        let state = f.store.inspect_mechanical_replay_state(run_id).unwrap();
        assert_eq!(state.run_state, "running");
        assert!(state.cursor.is_some());
        let worker_id = state.worker.replay_worker_id;
        let step_id = state.step_id;

        f.store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                tx.execute(
                    "UPDATE for_each_cursors SET item_count = 2 WHERE step_id = ?1",
                    [step_id.to_string()],
                )?;
                Ok(())
            })
            .unwrap();

        let commit_1 = admit_replay(&f.store, pool, worker_id);
        let fence_1 = commit_1.lease.fence;
        f.store
            .start_mechanical_replay_worker(
                worker_id,
                commit_1.reservation_id,
                commit_1.lease.lease_id,
                fence_1,
            )
            .unwrap();

        let BeginMechanicalActionOutcome::Dispatched { action_id: a0, .. } = f
            .store
            .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                run_id,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_1.lease.lease_id,
                fence: fence_1,
                action_type: "fixture.observe-row".to_owned(),
                scope_key: "implementation".to_owned(),
                provider_idempotency_key: "wf:observe-row:row-0".to_owned(),
                payload_hash: Sha256Digest::from_bytes(b"row0"),
            })
            .unwrap()
        else {
            panic!("expected Dispatched for row 0");
        };
        f.store
            .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
                action_id: a0,
                replay_worker_id: worker_id,
                lease_id: commit_1.lease.lease_id,
                fence: fence_1,
                outcome_state: "observed_success".to_owned(),
                advance_item: Some(ItemCursorAdvance {
                    item_index: 0,
                    batch_size: 1,
                    has_after_batch: true,
                    item_results_ref: None,
                }),
            })
            .unwrap();

        let BeginMechanicalActionOutcome::Dispatched { action_id: ab0, .. } = f
            .store
            .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                run_id,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_1.lease.lease_id,
                fence: fence_1,
                action_type: "fixture.record-batch".to_owned(),
                scope_key: "implementation".to_owned(),
                provider_idempotency_key: "wf:record-batch:batch-0".to_owned(),
                payload_hash: Sha256Digest::from_bytes(b"batch0"),
            })
            .unwrap()
        else {
            panic!("expected Dispatched for batch 0");
        };
        f.store
            .finish_mechanical_after_batch_action(FinishMechanicalAfterBatchRequest {
                action_id: ab0,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_1.lease.lease_id,
                fence: fence_1,
                outcome_state: "observed_success".to_owned(),
                end_exclusive: 1,
            })
            .unwrap();

        f.store
            .checkpoint_mechanical_replay_worker(
                worker_id,
                commit_1.reservation_id,
                commit_1.lease.lease_id,
                fence_1,
                WaitReason::Timer,
                false,
            )
            .unwrap();
        let resumed_id = f
            .store
            .recover_or_requeue_mechanical_worker(run_id)
            .unwrap();
        assert_eq!(resumed_id, Some(worker_id));

        let commit_2 = admit_replay(&f.store, pool, worker_id);
        let fence_2 = commit_2.lease.fence;
        assert!(
            fence_2 > fence_1,
            "renewed fence ({fence_2}) must strictly exceed prior fence ({fence_1})"
        );
        f.store
            .start_mechanical_replay_worker(
                worker_id,
                commit_2.reservation_id,
                commit_2.lease.lease_id,
                fence_2,
            )
            .unwrap();

        assert!(matches!(
            f.store
                .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                    run_id,
                    step_id,
                    replay_worker_id: worker_id,
                    lease_id: commit_1.lease.lease_id,
                    fence: fence_1,
                    action_type: "fixture.observe-row".to_owned(),
                    scope_key: "implementation".to_owned(),
                    provider_idempotency_key: "wf:observe-row:row-1".to_owned(),
                    payload_hash: Sha256Digest::from_bytes(b"row1"),
                }),
            Err(StoreError::StaleFence { .. })
        ));

        assert!(matches!(
            f.store
                .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                    run_id,
                    step_id,
                    replay_worker_id: worker_id,
                    lease_id: commit_2.lease.lease_id,
                    fence: fence_2,
                    action_type: "fixture.observe-row".to_owned(),
                    scope_key: "implementation".to_owned(),
                    provider_idempotency_key: "wf:observe-row:row-0".to_owned(),
                    payload_hash: Sha256Digest::from_bytes(b"row0"),
                }),
            Ok(BeginMechanicalActionOutcome::AlreadyConfirmed { .. })
        ));

        let BeginMechanicalActionOutcome::Dispatched { action_id: a1, .. } = f
            .store
            .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                run_id,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_2.lease.lease_id,
                fence: fence_2,
                action_type: "fixture.observe-row".to_owned(),
                scope_key: "implementation".to_owned(),
                provider_idempotency_key: "wf:observe-row:row-1".to_owned(),
                payload_hash: Sha256Digest::from_bytes(b"row1"),
            })
            .unwrap()
        else {
            panic!("expected Dispatched for row 1");
        };
        f.store
            .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
                action_id: a1,
                replay_worker_id: worker_id,
                lease_id: commit_2.lease.lease_id,
                fence: fence_2,
                outcome_state: "observed_success".to_owned(),
                advance_item: Some(ItemCursorAdvance {
                    item_index: 1,
                    batch_size: 1,
                    has_after_batch: true,
                    item_results_ref: None,
                }),
            })
            .unwrap();
        let BeginMechanicalActionOutcome::Dispatched { action_id: ab1, .. } = f
            .store
            .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                run_id,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_2.lease.lease_id,
                fence: fence_2,
                action_type: "fixture.record-batch".to_owned(),
                scope_key: "implementation".to_owned(),
                provider_idempotency_key: "wf:record-batch:batch-1".to_owned(),
                payload_hash: Sha256Digest::from_bytes(b"batch1"),
            })
            .unwrap()
        else {
            panic!("expected Dispatched for batch 1");
        };
        f.store
            .finish_mechanical_after_batch_action(FinishMechanicalAfterBatchRequest {
                action_id: ab1,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_2.lease.lease_id,
                fence: fence_2,
                outcome_state: "observed_success".to_owned(),
                end_exclusive: 2,
            })
            .unwrap();
        f.store
            .complete_mechanical_replay_run(
                run_id,
                worker_id,
                commit_2.reservation_id,
                commit_2.lease.lease_id,
                fence_2,
            )
            .unwrap();

        let final_proj = f.store.get_run_snapshot(run_id, project, None).unwrap();
        assert_eq!(final_proj.value.state, "succeeded");
        assert_eq!(final_proj.value.for_each_cursors.len(), 1);
        assert_eq!(final_proj.value.for_each_cursors[0].next_index, 2);
        assert_eq!(final_proj.value.for_each_cursors[0].batch_start, 2);
        assert_eq!(final_proj.value.replay_workers.len(), 1);
        assert_eq!(final_proj.value.replay_workers[0].attempt_ordinal, 2);
        assert_eq!(
            final_proj.value.replay_workers[0].fence,
            i64::try_from(fence_2.as_u64()).unwrap()
        );
        assert_eq!(final_proj.value.replay_actions.len(), 4);

        let inv_count: i64 = f
            .store
            .read_snapshot(|db, _| {
                Ok(db.query_row(
                    "SELECT COUNT(*) FROM invocations WHERE run_id = ?1",
                    [run_id.to_string()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(
            inv_count, 0,
            "mechanical replay must emit zero agent invocations"
        );
    }
}
