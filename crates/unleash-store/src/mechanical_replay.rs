// SPDX-License-Identifier: Apache-2.0
//! Exécution et persistance transactionnelle du replay mécanique sans modèle (`AUTO-01`).
//!
//! Raccorde les runs `model_policy=forbidden` (`WorkflowVersion` mécanique et
//! `AutomationVersion`) à la file d'admission globale (`replay_workers`), aux baux
//! et fences (`resource_leases`), au curseur durable `for_each_cursors` et au journal
//! des effets `actions` (`origin_kind='replay'`), sans aucun appel modèle.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, AuthorityGeneration, CommittedParallelJoin, DaemonEpoch, DaemonMode, Fence,
    GuardTruth, LeaseId, ModelPolicy, ProjectId, ReplayWorkerId, ReservationId, Revision, RunEvent,
    RunId, RunState, Sequence, Sha256Digest, StepId, StoppedForEachLoop, TimestampMs, WaitReason,
    evaluate_workflow_guard_json, transition_run,
};
use unleash_protocol::{EventCursor, ReasonCode, canonical_sha256, canonicalize_to_vec};
use uuid::Uuid;

use crate::admission::{
    AdmissionEligibilityObservation, AdmissionUnit, AdmissionUrgency,
    ExecutionCheckpointObservation,
};
use crate::budgets::tx_release_capacity_reservation_verified;
use crate::commands::{parse_run_state, read_daemon_state_conn, read_daemon_state_tx};
use crate::leases::{FenceAssertion, tx_release_lease, tx_validate_lease_fence};
use crate::objects::{
    read_verified_object_bytes_conn, tx_prepare_object, tx_publish_owned_reference, tx_release_pin,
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
    /// Sorties métier réellement retenues avec `ActionObservedSuccess`.
    pub outputs: Option<Value>,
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

/// Code d'échec observé et, le cas échéant, couple (valeur observée, limite).
pub type ReplayReconciliationFailure = (String, Option<(u32, u32)>);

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
    /// Empreinte SHA-256 de la définition workflow épinglée (`ASTRA-034`).
    pub definition_hash: Sha256Digest,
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
    /// Entrées structurées épinglées dans `effective_bundle_hash` (`CreateRun.inputs`, `CDX-UNL-023`).
    pub pinned_inputs: Option<serde_json::Map<String, Value>>,
    /// Faits/preuves admis résolus sans jamais muter les entrées épinglées (`ASTRA-034`).
    pub admitted_facts: serde_json::Map<String, Value>,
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
    /// Premier curseur `for_each_cursors` (compatibilité lecture simple).
    pub cursor: Option<ForEachCursorProjection>,
    /// Tous les curseurs `for_each_cursors` par activation de boucle (`ASTRA-023`).
    pub cursors: Vec<ForEachCursorProjection>,
    /// Worker de replay du step.
    pub worker: MechanicalReplayWorkerRow,
    /// Réservation et bail actifs du worker le cas échéant.
    pub active_reservation: Option<ActiveMechanicalReservation>,
    /// Actions mécaniques déjà enregistrées pour ce run.
    pub actions: Vec<ReplayActionRecord>,
    /// Décisions durables de jointures `parallel` déjà engagées (`FIAB-1391`).
    pub committed_parallel_joins: BTreeMap<String, CommittedParallelJoin>,
}

/// Options de clôture mécanique d'un run (`FIAB-1392`, `FIAB-1393`, `FIAB-1394`).
#[derive(Debug, Clone)]
pub struct CompleteMechanicalReplayOptions {
    /// Vérité évaluée de `completion.success_when` (`True`, `False`, `Unknown`).
    pub done: GuardTruth,
    /// Détail textuel optionnel de la décision de clôture.
    pub detail: Option<String>,
    /// Indique qu'une boucle préarmée vierge peut être écartée en absence de liste de visites.
    pub skipped_loop: bool,
    /// Liste exacte des activations de boucles `for_each` effectivement visitées.
    pub visited_loops: Option<Vec<String>>,
    /// Boucles `for_each` arrêtées explicitement dans des branches perdantes de jointures gagnées
    /// (`FIAB-1392`), sans jamais avancer artificiellement leur curseur.
    pub stopped_loops: Vec<StoppedForEachLoop>,
    /// Projection immuable des résultats de nœuds capturée à `BodyClosed` pour la résolution
    /// ultérieure d'une garde finale `GUARD_UNKNOWN` (`FIAB-1394`).
    pub body_results: Option<serde_json::Map<String, Value>>,
}

impl Default for CompleteMechanicalReplayOptions {
    fn default() -> Self {
        Self {
            done: GuardTruth::True,
            detail: None,
            skipped_loop: false,
            visited_loops: None,
            stopped_loops: Vec::new(),
            body_results: None,
        }
    }
}

/// Page immuable d'entrées `item_results_ref` lue depuis le magasin d'objets (`ASTRA-035`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForEachItemResultsPage {
    /// Référence immuable exacte (`obj:sha256:...`).
    pub item_results_ref: String,
    /// Identité d'activation de boucle propriétaire.
    pub loop_id: String,
    /// Référence de révision des données source associée.
    pub data_revision_ref: String,
    /// Nombre total d'entrées matérialisées dans l'objet.
    pub total_items: usize,
    /// Décalage demandé.
    pub offset: usize,
    /// Limite demandée.
    pub limit: usize,
    /// Entrées de la page courante.
    pub items: Vec<Value>,
}

/// Requête de suspension d'un run mécanique sur garde intermédiaire inconnue (`ASTRA-034`).
#[derive(Debug, Clone)]
pub struct SuspendReplayForEvidenceRequest {
    /// Run ciblé.
    pub run_id: RunId,
    /// Worker propriétaire.
    pub replay_worker_id: ReplayWorkerId,
    /// Réservation active à checkpointer avant libération.
    pub reservation_id: ReservationId,
    /// Bail actif.
    pub lease_id: LeaseId,
    /// Fence courant.
    pub fence: Fence,
    /// Identifiant du nœud AST (`choice`/`repeat`) suspendu.
    pub node_id: String,
    /// Nature du nœud (`choice` ou `repeat`).
    pub node_kind: String,
    /// Portée d'activation exacte au point de suspension.
    pub activation_scope: String,
    /// Motif structuré de la preuve manquante.
    pub reason: String,
}

/// Requête transactionnelle d'ouverture d'un effet mécanique (`actions.state='dispatching'`).
#[derive(Debug, Clone)]
pub struct BeginMechanicalActionRequest {
    /// Nœud AST exécuté, fourni explicitement par le harness lorsqu’il est connu.
    pub definition_node_id: Option<String>,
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

/// Requête d'enregistrement durable d'une activation de bloc de contrôle mécanique (`FIAB-1266`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordMechanicalBlockActivationRequest {
    /// Identité du run mécanique actif.
    pub run_id: RunId,
    /// Worker replay propriétaire de l'exécution.
    pub replay_worker_id: ReplayWorkerId,
    /// Bail actif du worker.
    pub lease_id: LeaseId,
    /// Fence courant du worker.
    pub fence: Fence,
    /// Identité du nœud AST de contrôle (séquence, choix, parallèle, répétition, boucle, fail).
    pub definition_node_id: String,
    /// Vecteur logique d'itérations imbriquées (`[]`, `[0]`, `[1, 2]`, ...).
    pub iteration_vector: Vec<u32>,
    /// Tentative logique de l'étape (`>= 1`).
    pub step_attempt: u32,
}

/// Issue de l'enregistrement atomique d'une activation de bloc mécanique (`FIAB-1266`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordMechanicalBlockActivationOutcome {
    /// Première activation logique persistée et débitée dans `step_activations_used`.
    Recorded {
        /// Identité durable de l'activation insérée dans `step_instances`.
        step_id: StepId,
        /// Nouveau compteur durable `step_activations_used`.
        activations_used: u64,
    },
    /// Activation logique déjà enregistrée (racine de `StartRun` ou bloc repris après suspension) :
    /// aucun second débit.
    AlreadyRecorded {
        /// Identité durable existante dans `step_instances`.
        step_id: StepId,
        /// Compteur durable inchangé `step_activations_used`.
        activations_used: u64,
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

/// Requête transactionnelle de neutralisation d'un worker de replay `admitted`
/// avant tout démarrage face à `CancelRun` (`cancelling` dans la même époque).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NeutralizeAdmittedReplayBeforeStartRequest {
    /// Run ciblé (attendu dans l'état `cancelling`).
    pub run_id: RunId,
    /// Worker de replay ciblé (attendu dans l'état `admitted`).
    pub replay_worker_id: ReplayWorkerId,
    /// Réservation de capacité active exacte du worker.
    pub reservation_id: ReservationId,
    /// Bail actif exact du worker.
    pub lease_id: LeaseId,
    /// Fence actif attendu (`> 0`).
    pub expected_fence: Fence,
    /// Révision optimiste attendue du run (`workflow_runs.revision`).
    pub expected_run_revision: Revision,
    /// Révision optimiste attendue du worker (`replay_workers.revision`).
    pub expected_worker_revision: Revision,
}

/// Requête transactionnelle de mise en pause avant démarrage d'un worker de replay `admitted`
/// face à `PauseRun` (`blocked` dans la même époque).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PauseAdmittedReplayBeforeStartRequest {
    /// Run ciblé (attendu dans l'état `blocked` sur demande de pause).
    pub run_id: RunId,
    /// Worker de replay ciblé (attendu dans l'état `admitted`).
    pub replay_worker_id: ReplayWorkerId,
    /// Réservation de capacité active exacte du worker.
    pub reservation_id: ReservationId,
    /// Bail actif exact du worker.
    pub lease_id: LeaseId,
    /// Fence actif attendu (`> 0`).
    pub expected_fence: Fence,
    /// Révision optimiste attendue du run (`workflow_runs.revision`).
    pub expected_run_revision: Revision,
    /// Révision optimiste attendue du worker (`replay_workers.revision`).
    pub expected_worker_revision: Revision,
}

impl UnleashStore {
    /// Liste les runs opérationnels éligibles au pilotage ou à la reprise mécanique sans modèle.
    ///
    /// Inclut les runs `running`, ainsi que les runs `blocked` (pause ou barrière inter-run)
    /// et `cancelling` ayant encore un worker de replay non terminé.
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
                 WHERE r.state IN ('running', 'blocked', 'cancelling')
                   AND r.purpose = 'operational'
                   AND s.state IN ('ready', 'queued', 'running', 'blocked')
                   AND w.state IN ('queued', 'admitted', 'running', 'checkpointing', 'reconciling', 'waiting_durable')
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
            let Some(snap) = read_eligible_worker_snapshot(conn, &cfg, &daemon, replay_worker_id)?
            else {
                return Ok(None);
            };
            let existing = find_current_replay_eligibility_conn(
                conn,
                replay_worker_id,
                &snap,
                cfg.clock.now_ms(),
            )?;
            Ok(Some((snap, existing)))
        })?;
        let Some((snap, existing)) = initial else {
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
        });
        let expected_hash = Sha256Digest::from_bytes(&canonicalize_to_vec(&payload)?);
        if let Some((existing_id, existing_hash)) = existing
            && existing_hash == expected_hash
        {
            return Ok(Some(existing_id));
        }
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
            if let Some(cursor) = tx_expire_replay_worker_if_due(tx, &cfg, now, replay_worker_id)? {
                return Ok(Err(StoreError::ReplayExpired { cursor }));
            }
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
            .map(Ok)
        })?
    }

    // L’expiration est un résultat durable. Les autres erreurs doivent annuler la transaction.
    fn with_live_replay<T, F>(
        &self,
        worker: ReplayWorkerId,
        lease: LeaseId,
        fence: Fence,
        operation: F,
    ) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(
                &Transaction<'_>,
                TimestampMs,
                DaemonStateRow,
                StoreConfig,
            ) -> Result<T, StoreError>
            + Send
            + 'static,
    {
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            validate_worker_lease_tx(tx, &daemon, worker, lease, fence)?;
            if let Some(cursor) = tx_expire_replay_worker_if_due(tx, &cfg, now, worker)? {
                return Ok(Err(StoreError::ReplayExpired { cursor }));
            }
            let value = operation(tx, now, daemon, cfg)?;
            Ok(Ok(value))
        })?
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
        self.begin_timed_replay_action(req, None)
    }

    /// Arme le délai de la feuille épinglée à partir de son dispatch effectif.
    ///
    /// # Errors
    /// Refuse une échéance dépassée ou une ouverture invalide sans engager l'action.
    pub fn begin_timed_replay_action(
        &self,
        req: BeginMechanicalActionRequest,
        timeout_seconds: Option<u64>,
    ) -> Result<BeginMechanicalActionOutcome, StoreError> {
        self.with_live_replay(
            req.replay_worker_id,
            req.lease_id,
            req.fence,
            move |tx, now, daemon, cfg| {
                if daemon.mode != DaemonMode::Ready {
                    return Err(StoreError::RecoveryInProgress(
                        "action replay refusée hors mode ready".to_owned(),
                    ));
                }
                require_live_replay(tx, req.run_id, now)?;
                let outcome = tx_begin_replay_action(tx, &cfg, &daemon, now, &req)?;
                if let (BeginMechanicalActionOutcome::Dispatched { action_id, .. }, Some(seconds)) =
                    (&outcome, timeout_seconds)
                {
                    let seconds =
                        u32::try_from(seconds).map_err(|_| invalid("timeout hors limites"))?;
                    let due = crate::workflow_run_start::deadline(now, seconds)?;
                    tx.execute(
                        "INSERT INTO workflow_timers
                        (timer_id,run_id,step_id,timer_kind,due_at_ms,state,revision)
                     VALUES (?1,?2,?3,'action_timeout',?4,'armed',1)",
                        params![
                            action_id.to_string(),
                            req.run_id.to_string(),
                            req.step_id.to_string(),
                            due
                        ],
                    )?;
                }
                Ok(outcome)
            },
        )
    }

    /// Enregistre de manière atomique et idempotente l'entrée dans un bloc de contrôle
    /// intermédiaire (`FIAB-1266`) : vérifie le bail/fence, le plafond `max_step_activations`,
    /// déduplique par `(run_id, definition_node_id, iteration_vector, step_attempt)` dans
    /// `step_instances`, et n'incrémente `workflow_runs.step_activations_used` qu'une seule fois
    /// par identité logique.
    ///
    /// # Errors
    /// Retourne [`StoreError::WorkflowActivationBudgetExhausted`] si le plafond est atteint,
    /// [`StoreError::StaleFence`] / [`StoreError::ReplayExpired`] / [`StoreError::InvalidArgument`]
    /// si le bail, le worker ou le run ne sont plus actifs.
    pub fn record_mechanical_block_activation(
        &self,
        req: RecordMechanicalBlockActivationRequest,
    ) -> Result<RecordMechanicalBlockActivationOutcome, StoreError> {
        self.with_live_replay(
            req.replay_worker_id,
            req.lease_id,
            req.fence,
            move |tx, now, daemon, cfg| {
                if daemon.mode != DaemonMode::Ready {
                    return Err(StoreError::RecoveryInProgress(
                        "activation de bloc replay refusée hors mode ready".to_owned(),
                    ));
                }
                require_live_replay(tx, req.run_id, now)?;
                tx_record_mechanical_block_activation(tx, &cfg, &req)
            },
        )
    }

    /// Promeut atomiquement une action mécanique en `outcome_unknown` sous chemin critique (`Critical`)
    /// lorsqu'une clôture post-dispatch échoue (ex. arrêt WAL, timeout ou indisponibilité transitoire).
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleFence`] si le bail diverge ou [`StoreError`] si la transaction échoue.
    pub fn mark_mechanical_action_outcome_unknown(
        &self,
        action_id: ActionId,
        replay_worker_id: ReplayWorkerId,
        lease_id: LeaseId,
        fence: Fence,
    ) -> Result<EventCursor, StoreError> {
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            validate_worker_lease_tx(tx, &daemon, replay_worker_id, lease_id, fence)?;
            let current_state: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT state, disposition FROM actions
                     WHERE action_id = ?1 AND origin_kind = 'replay' AND replay_worker_id = ?2",
                    params![action_id.to_string(), replay_worker_id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match current_state {
                Some((ref st, None)) if st == "outcome_unknown" => {
                    read_action_latest_cursor_tx(tx, &daemon, action_id)
                }
                _ => Ok(tx_mark_replay_action_finished(
                    tx,
                    &cfg,
                    &daemon,
                    now,
                    action_id,
                    replay_worker_id,
                    fence,
                    "outcome_unknown",
                    None,
                )?
                .cursor),
            }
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
        self.finish_mechanical_item_action_result(req, None)
    }

    /// Retrouve un échec observé pour la reprise du rapprochement, même sans diagnostic ancien.
    ///
    /// # Errors
    /// Retourne une erreur de lecture du journal.
    pub fn replay_reconciliation_failure(
        &self,
        run: RunId,
        key: &str,
    ) -> Result<Option<ReplayReconciliationFailure>, StoreError> {
        self.read_snapshot(|conn, _| Ok(conn.query_row(
            "SELECT COALESCE(json_extract(e.payload_json, '$.outputs.failure_code'), 'CONTRACT_REJECTED'),
                    json_extract(e.payload_json, '$.outputs.actual'), json_extract(e.payload_json, '$.outputs.limit')
             FROM actions a LEFT JOIN events e ON e.aggregate_id=a.action_id
               AND e.aggregate_type='action' AND e.event_type='ActionObservedFailure' AND e.payload_state='full'
             WHERE a.run_id=?1 AND a.provider_idempotency_key=?2 AND a.origin_kind='replay'
               AND a.action_type='demo.data.reconcile' AND a.state='observed_failure'
             ORDER BY a.rowid DESC, e.sequence DESC LIMIT 1",
            params![run.to_string(), key], |row| {
                Ok((row.get(0)?, row.get::<_, Option<u32>>(1)?.zip(row.get(2)?)))
            },
        ).optional()?))
    }

    /// Conserve les sorties d'un succès ou le diagnostic d'un échec sans artefact implicite.
    ///
    /// # Errors
    /// Refuse une sortie non objet, hors borne ou un bail/fence obsolète.
    pub fn finish_mechanical_item_action_with_outputs(
        &self,
        req: FinishMechanicalItemActionRequest,
        outputs: Value,
    ) -> Result<EventCursor, StoreError> {
        let state = req.outcome_state.as_str();
        if !matches!(state, "observed_success" | "observed_failure") || !outputs.is_object() {
            return Err(invalid(
                "des sorties de replay exigent une observation finale et un objet",
            ));
        }
        if canonicalize_to_vec(&outputs)?.len() > 64 * 1024 {
            return Err(invalid("sorties mécaniques au-delà de 64 KiB"));
        }
        self.finish_mechanical_item_action_result(req, Some((outputs, None)))
    }

    /// Publie le rapport CAS et ses sorties dans la même transaction que le succès de l'action.
    ///
    /// # Errors
    /// Refuse une sortie non objet, un rapport hors borne, un bail obsolète ou un objet corrompu.
    pub fn finish_mechanical_item_action_with_report(
        &self,
        req: FinishMechanicalItemActionRequest,
        mut outputs: Value,
        report: &Value,
    ) -> Result<EventCursor, StoreError> {
        if req.outcome_state != "observed_success" || !outputs.is_object() {
            return Err(invalid(
                "un rapport exige une observation de succès et des sorties objet",
            ));
        }
        let bytes = canonicalize_to_vec(report)?;
        if bytes.len() > 32 * 1024 * 1024 {
            return Err(invalid("rapport mécanique au-delà de 32 MiB"));
        }
        let hash = Sha256Digest::from_bytes(&bytes);
        let object = outputs
            .as_object_mut()
            .ok_or_else(|| invalid("les sorties du rapport exigent un objet"))?;
        object.insert("report_content_hash".to_owned(), json!(hash));
        if canonicalize_to_vec(&outputs)?.len() > 64 * 1024 {
            return Err(invalid("sorties mécaniques au-delà de 64 KiB"));
        }
        let prepared = self.prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: u64::try_from(bytes.len())
                .map_err(|_| invalid("taille de rapport invalide"))?,
            media_type: "application/json".to_owned(),
            owner_kind: "action".to_owned(),
            owner_id: req.action_id.to_string(),
        })?;
        if let Err(error) = self.write_prepared_object_bytes(&prepared, &bytes) {
            let _ = self.release_pin(&prepared.pin_id);
            return Err(error);
        }
        self.finish_mechanical_item_action_result(req, Some((outputs, Some(prepared))))
    }

    fn finish_mechanical_item_action_result(
        &self,
        req: FinishMechanicalItemActionRequest,
        result: Option<(Value, Option<PreparedObjectHandle>)>,
    ) -> Result<EventCursor, StoreError> {
        validate_terminal_action_outcome(&req.outcome_state)?;
        let cfg = self.config().clone();
        if let Some((_, Some(handle))) = result.as_ref()
            && let Err(error) =
                verify_object_file_before_publish(&cfg, &handle.relative_path, handle.object_hash)
        {
            let _ = self.release_pin(&handle.pin_id);
            return Err(error);
        }
        let pin = result
            .as_ref()
            .and_then(|(_, handle)| handle.as_ref().map(|handle| handle.pin_id.clone()));
        let outcome = self.with_live_replay(
            req.replay_worker_id,
            req.lease_id,
            req.fence,
            move |tx, now, daemon, cfg| {
                if let Some((_, Some(handle))) = result.as_ref() {
                    tx_publish_owned_reference(
                        tx,
                        cfg.id_generator.as_ref(),
                        now,
                        &PublishObjectReferenceRequest {
                            pin_id: handle.pin_id.clone(),
                            object_hash: handle.object_hash,
                            object_generation: handle.object_generation,
                            owner_kind: "action".to_owned(),
                            owner_id: req.action_id.to_string(),
                            source_field: "outputs.report_content_hash".to_owned(),
                        },
                        daemon.authority_generation,
                    )?;
                }
                let meta = tx_mark_replay_action_finished(
                    tx,
                    &cfg,
                    &daemon,
                    now,
                    req.action_id,
                    req.replay_worker_id,
                    req.fence,
                    &req.outcome_state,
                    result.as_ref().map(|(outputs, _)| outputs),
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
            },
        );
        if outcome.is_err()
            && let Some(pin) = pin
        {
            let _ = self.release_pin(&pin);
        }
        outcome
    }

    /// Rattrape l'avancement du curseur `for_each_cursors` lorsqu'une interruption est survenue
    /// après confirmation `observed_success` d'un item mais avant la mise à jour du curseur.
    ///
    /// Exige que le daemon soit `ready` et que le worker détienne un bail et un fence actifs.
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleFence`] si le bail ou fence est obsolète, ou [`StoreError`] si la transaction échoue.
    pub fn advance_confirmed_for_each_cursor(
        &self,
        run_id: RunId,
        step_id: StepId,
        replay_worker_id: ReplayWorkerId,
        lease_id: LeaseId,
        fence: Fence,
        adv: ItemCursorAdvance,
    ) -> Result<Option<EventCursor>, StoreError> {
        self.advance_confirmed_for_each_cursor_for_loop(
            run_id,
            step_id,
            None,
            replay_worker_id,
            lease_id,
            fence,
            adv,
        )
    }

    /// Variante ciblant explicitement l'identité d'activation de boucle (`ASTRA-023`).
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleFence`] si le bail ou fence est obsolète, ou [`StoreError`] si la transaction échoue.
    #[expect(
        clippy::too_many_arguments,
        reason = "Avancement de curseur identifié par activation de boucle sous fence"
    )]
    pub fn advance_confirmed_for_each_cursor_for_loop(
        &self,
        run_id: RunId,
        step_id: StepId,
        loop_id: Option<&str>,
        replay_worker_id: ReplayWorkerId,
        lease_id: LeaseId,
        fence: Fence,
        adv: ItemCursorAdvance,
    ) -> Result<Option<EventCursor>, StoreError> {
        let cfg = self.config().clone();
        let loop_owned = loop_id.map(ToOwned::to_owned);
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            if daemon.mode != DaemonMode::Ready {
                return Err(StoreError::RecoveryInProgress(
                    "avancement curseur replay refusé hors mode ready".to_owned(),
                ));
            }
            validate_running_worker_step_fence_tx(
                tx,
                &daemon,
                run_id,
                step_id,
                replay_worker_id,
                lease_id,
                fence,
            )?;
            let Some((resolved_loop_id, cur_next)) =
                resolve_cursor_next_index_tx(tx, step_id, run_id, loop_owned.as_deref())?
            else {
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
            let cursor = advance_cursor_item_for_loop_tx(
                tx,
                &cfg,
                &daemon,
                now,
                Some(project),
                run_id,
                step_id,
                &resolved_loop_id,
                &adv,
            )?;
            Ok(Some(cursor))
        })
    }

    /// Enregistre de façon idempotente un curseur `for_each_cursors` pour une activation
    /// dynamique (boucle imbriquée ou branche `choice`, `ASTRA-023` / `ASTRA-035`).
    ///
    /// # Errors
    /// Refuse toute divergence de `data_digest` ou `item_count` sur une activation déjà créée.
    #[expect(
        clippy::too_many_arguments,
        reason = "Enregistrement transactionnel d'activation for_each sous bail et fence"
    )]
    pub fn ensure_for_each_cursor(
        &self,
        run_id: RunId,
        step_id: StepId,
        loop_id: &str,
        replay_worker_id: ReplayWorkerId,
        lease_id: LeaseId,
        fence: Fence,
        data_digest: &str,
        data_revision_ref: &str,
        item_count: u64,
    ) -> Result<(), StoreError> {
        let loop_owned = loop_id.to_owned();
        let digest_owned = data_digest.to_owned();
        let rev_ref_owned = data_revision_ref.to_owned();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _now| {
            let daemon = read_daemon_state_tx(tx)?;
            if daemon.mode != DaemonMode::Ready {
                return Err(StoreError::RecoveryInProgress(
                    "création curseur replay refusée hors mode ready".to_owned(),
                ));
            }
            validate_running_worker_step_fence_tx(
                tx,
                &daemon,
                run_id,
                step_id,
                replay_worker_id,
                lease_id,
                fence,
            )?;
            let existing: Option<(String, i64)> = tx
                .query_row(
                    "SELECT data_digest, item_count FROM for_each_cursors
                     WHERE step_id = ?1 AND loop_id = ?2 AND run_id = ?3",
                    params![step_id.to_string(), &loop_owned, run_id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let expected_count = i64::try_from(item_count).map_err(|_| {
                StoreError::InvariantViolation("for_each item_count overflow".to_owned())
            })?;
            if let Some((cur_digest, cur_count)) = existing {
                if cur_digest != digest_owned || cur_count != expected_count {
                    return Err(invalid(&format!(
                        "source divergente pour l'activation for_each `{loop_owned}`"
                    )));
                }
                tx.execute(
                    "UPDATE for_each_cursors SET data_revision_ref = COALESCE(data_revision_ref, ?1)
                     WHERE step_id = ?2 AND loop_id = ?3",
                    params![&rev_ref_owned, step_id.to_string(), &loop_owned],
                )?;
                return Ok(());
            }
            tx.execute(
                "INSERT INTO for_each_cursors
                  (step_id,loop_id,run_id,data_digest,data_revision_ref,item_count,next_index,batch_start,phase,item_results_ref,revision)
                 VALUES (?1,?2,?3,?4,?5,?6,0,0,'body',NULL,1)",
                params![
                    step_id.to_string(),
                    &loop_owned,
                    run_id.to_string(),
                    &digest_owned,
                    &rev_ref_owned,
                    expected_count,
                ],
            )?;
            Ok(())
        })
    }

    /// Publie l'objet immuable des résultats d'items (`ASTRA-035`) dans le CAS et avance
    /// atomiquement le curseur `for_each_cursors` de l'activation exacte dans la même transaction.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la préparation CAS, la validation du fence ou la transaction échoue.
    #[expect(
        clippy::too_many_arguments,
        reason = "Publication atomique CAS + avancement de curseur for_each par activation"
    )]
    pub fn publish_for_each_item_results_and_advance(
        &self,
        run_id: RunId,
        step_id: StepId,
        loop_id: &str,
        data_revision_ref: &str,
        replay_worker_id: ReplayWorkerId,
        lease_id: LeaseId,
        fence: Fence,
        mut adv: ItemCursorAdvance,
        batch_start: usize,
        entries: &[Value],
    ) -> Result<(String, Option<EventCursor>), StoreError> {
        let cfg = self.config().clone();
        let artifact_doc = json!({
            "schema_version": "unleash.for-each-item-results.v1",
            "run_id": run_id,
            "step_id": step_id,
            "loop_id": loop_id,
            "data_revision_ref": data_revision_ref,
            "batch_start": batch_start,
            "items": entries,
        });
        let Some(staged) =
            stage_replay_evidence_object(self, &cfg, run_id.as_uuid(), &artifact_doc, true)?
        else {
            return Err(StoreError::RecoveryInProgress(
                "publication item_results_ref refusée hors mode ready".to_owned(),
            ));
        };
        let item_results_ref = format!("obj:{}", staged.hash.as_prefixed_str());
        adv.item_results_ref = Some(item_results_ref.clone());
        let pin_id = staged.handle.pin_id.clone();
        let loop_owned = loop_id.to_owned();
        let res = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            if daemon.mode != DaemonMode::Ready {
                return Err(StoreError::RecoveryInProgress(
                    "avancement curseur replay refusé hors mode ready".to_owned(),
                ));
            }
            validate_running_worker_step_fence_tx(
                tx,
                &daemon,
                run_id,
                step_id,
                replay_worker_id,
                lease_id,
                fence,
            )?;
            let (resolved_loop_id, cur_next) =
                resolve_cursor_next_index_tx(tx, step_id, run_id, Some(&loop_owned))?
                    .ok_or_else(|| invalid("curseur de publication absent"))?;
            let next = u64::try_from(cur_next).map_err(|_| invalid("index du curseur négatif"))?;
            if adv.item_index > next {
                return Err(invalid("résultats reçus avant la confirmation des lignes précédentes"));
            }
            if adv.item_index == next {
                validate_batch_snapshot(tx, &cfg, step_id, &resolved_loop_id, next, &artifact_doc)?;
            }
            let _ = tx_publish_owned_reference(
                tx,
                cfg.id_generator.as_ref(),
                now,
                &staged.pub_req,
                daemon.authority_generation,
            )?;
            if adv.item_index < next {
                // Reprise idempotente sur un item déjà commité : ne pas régresser, mettre à jour
                // la référence uniquement si elle était absente.
                tx.execute(
                    "UPDATE for_each_cursors
                     SET item_results_ref = COALESCE(item_results_ref, ?1)
                     WHERE step_id = ?2 AND loop_id = ?3 AND run_id = ?4",
                    params![
                        adv.item_results_ref.as_deref(),
                        step_id.to_string(),
                        &resolved_loop_id,
                        run_id.to_string(),
                    ],
                )?;
                return Ok(None);
            }
            let proj_s: String = tx.query_row(
                "SELECT m.project_id FROM workflow_runs r JOIN missions m ON m.mission_id = r.mission_id WHERE r.run_id = ?1",
                [run_id.to_string()],
                |r| r.get(0),
            )?;
            let project: ProjectId = proj_s.parse()?;
            let cursor = advance_cursor_item_for_loop_tx(
                tx,
                &cfg,
                &daemon,
                now,
                Some(project),
                run_id,
                step_id,
                &resolved_loop_id,
                &adv,
            )?;
            Ok(Some(cursor))
        });
        if res.is_err() {
            let _ = self.release_pin(&pin_id);
        }
        Ok((item_results_ref, res?))
    }

    /// Relit les références observées pour chaque élément déjà confirmé d’une boucle (`FIAB-1434`).
    ///
    /// # Errors
    /// Propage une erreur de lecture du journal.
    pub fn confirmed_item_refs(
        &self,
        run_id: RunId,
        step_id: StepId,
        loop_id: &str,
    ) -> Result<std::collections::BTreeMap<u64, String>, StoreError> {
        self.read_snapshot(|conn, _| {
            let mut query = conn.prepare(
                "SELECT json_extract(payload_json,'$.item_index'),
                        json_extract(payload_json,'$.item_results_ref')
                 FROM events
                 WHERE aggregate_type='workflow_run' AND aggregate_id=?1
                   AND event_type='ForEachItemCompleted' AND payload_state='full'
                   AND json_extract(payload_json,'$.step_id')=?2
                   AND json_extract(payload_json,'$.loop_id')=?3
                   AND json_type(payload_json,'$.item_results_ref')='text'
                 ORDER BY sequence ASC",
            )?;
            let rows = query.query_map(
                params![run_id.to_string(), step_id.to_string(), loop_id],
                |r| Ok((u64::from(r.get::<_, u32>(0)?), r.get::<_, String>(1)?)),
            )?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// Relit l'entrée `ForEachItemCompleted` par index (y compris `None` si l'item a été avancé
    /// explicitement sans artefact `item_results_ref`, distingué d'un événement absent/élagué).
    ///
    /// # Errors
    /// Propage une erreur de lecture du journal.
    pub fn confirmed_item_ref_entries(
        &self,
        run_id: RunId,
        step_id: StepId,
        loop_id: &str,
    ) -> Result<std::collections::BTreeMap<u64, Option<String>>, StoreError> {
        self.read_snapshot(|conn, _| {
            let mut query = conn.prepare(
                "SELECT json_extract(payload_json,'$.item_index'),
                        json_extract(payload_json,'$.item_results_ref')
                 FROM events
                 WHERE aggregate_type='workflow_run' AND aggregate_id=?1
                   AND event_type='ForEachItemCompleted' AND payload_state='full'
                   AND json_extract(payload_json,'$.step_id')=?2
                   AND json_extract(payload_json,'$.loop_id')=?3
                 ORDER BY sequence ASC",
            )?;
            let rows = query.query_map(
                params![run_id.to_string(), step_id.to_string(), loop_id],
                |r| {
                    Ok((
                        u64::from(r.get::<_, u32>(0)?),
                        r.get::<_, Option<String>>(1)?,
                    ))
                },
            )?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// Publie la référence finale immuable `item_results_ref` d'une boucle `for_each` close
    /// (y compris pour une collection vide `[]`, `ASTRA-035`) et la rattache au curseur durable.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la publication CAS ou la validation du fence échoue.
    #[expect(
        clippy::too_many_arguments,
        reason = "Publication finale atomique item_results_ref par activation for_each"
    )]
    pub fn publish_for_each_final_item_results(
        &self,
        run_id: RunId,
        step_id: StepId,
        loop_id: &str,
        data_revision_ref: &str,
        replay_worker_id: ReplayWorkerId,
        lease_id: LeaseId,
        fence: Fence,
        all_entries: &[Value],
    ) -> Result<String, StoreError> {
        let count = validated_final_item_count(all_entries, data_revision_ref)?;
        let source = data_revision_ref.to_owned();
        let cfg = self.config().clone();
        let artifact_doc = json!({
            "schema_version": "unleash.for-each-item-results.v1",
            "run_id": run_id,
            "step_id": step_id,
            "loop_id": loop_id,
            "data_revision_ref": data_revision_ref,
            "final": true,
            "items": all_entries,
        });
        let Some(staged) =
            stage_replay_evidence_object(self, &cfg, run_id.as_uuid(), &artifact_doc, true)?
        else {
            return Err(StoreError::RecoveryInProgress(
                "publication item_results_ref finale refusée hors mode ready".to_owned(),
            ));
        };
        let item_results_ref = format!("obj:{}", staged.hash.as_prefixed_str());
        let ref_for_tx = item_results_ref.clone();
        let pin_id = staged.handle.pin_id.clone();
        let loop_owned = loop_id.to_owned();
        let res = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            if daemon.mode != DaemonMode::Ready {
                return Err(StoreError::RecoveryInProgress(
                    "publication item_results_ref finale refusée hors mode ready".to_owned(),
                ));
            }
            validate_running_worker_step_fence_tx(
                tx,
                &daemon,
                run_id,
                step_id,
                replay_worker_id,
                lease_id,
                fence,
            )?;
            let previous: Option<String> = tx
                .query_row(
                    "SELECT item_results_ref FROM for_each_cursors
                 WHERE step_id=?1 AND loop_id=?2 AND run_id=?3 AND data_revision_ref=?4
                   AND item_count=?5 AND next_index=item_count AND batch_start=item_count
                   AND phase='body'",
                    params![
                        step_id.to_string(),
                        &loop_owned,
                        run_id.to_string(),
                        source,
                        count
                    ],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| invalid("curseur absent, incomplet ou résultats incohérents"))?;
            if let Some(previous) = previous {
                if previous == ref_for_tx {
                    return tx_release_pin(tx, now, &staged.handle.pin_id);
                }
                // A batch result may be replaced by the final report, but a
                // subsequent callback must never replace a committed final report.
                let hash = previous
                    .strip_prefix("obj:")
                    .ok_or_else(|| invalid("référence de lot invalide"))?;
                let bytes = read_verified_object_bytes_conn(tx, &cfg, hash.parse()?)?;
                let doc: Value = serde_json::from_slice(&bytes)?;
                if doc.get("final").and_then(Value::as_bool) == Some(true) {
                    return Err(invalid("résultats finaux déjà publiés pour cette boucle"));
                }
            }
            let _ = tx_publish_owned_reference(
                tx,
                cfg.id_generator.as_ref(),
                now,
                &staged.pub_req,
                daemon.authority_generation,
            )?;
            tx.execute(
                "UPDATE for_each_cursors
                 SET item_results_ref = ?1, revision = revision + 1
                 WHERE step_id = ?2 AND loop_id = ?3 AND run_id = ?4",
                params![
                    &ref_for_tx,
                    step_id.to_string(),
                    &loop_owned,
                    run_id.to_string()
                ],
            )?;
            Ok(())
        });
        if res.is_err() {
            let _ = self.release_pin(&pin_id);
        }
        res?;
        Ok(item_results_ref)
    }

    /// Lit une page déterministe des résultats d'items publiés sous `item_results_ref` (`ASTRA-035`),
    /// en vérifiant l'appartenance au `run_id` et l'intégrité SHA-256 dans le magasin d'objets.
    ///
    /// # Errors
    /// Retourne [`StoreError::EvidenceUnavailable`] si l'objet est purgé, absent ou hors portée du run.
    pub fn read_for_each_item_results_page(
        &self,
        run_id: RunId,
        item_results_ref: &str,
        offset: usize,
        limit: usize,
    ) -> Result<ForEachItemResultsPage, StoreError> {
        let hash_str = item_results_ref
            .strip_prefix("obj:")
            .ok_or_else(|| invalid("référence item_results_ref invalide (préfixe obj: requis)"))?;
        let hash: Sha256Digest = hash_str.parse()?;
        let cfg = self.config().clone();
        let ref_owned = item_results_ref.to_owned();
        let bounded_limit = limit.clamp(1, 500);
        self.read_snapshot(move |conn, _| {
            let owned: bool = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM object_references
                    WHERE object_hash = ?1 AND owner_id = ?2 AND state = 'live'
                )",
                params![hash.as_prefixed_str(), run_id.to_string()],
                |r| r.get(0),
            )?;
            if !owned {
                return Err(StoreError::EvidenceUnavailable(format!(
                    "référence item_results_ref `{ref_owned}` indisponible ou hors portée du run {run_id}"
                )));
            }
            let bytes = read_verified_object_bytes_conn(conn, &cfg, hash).map_err(|_| {
                StoreError::EvidenceUnavailable(format!(
                    "objet item_results_ref `{ref_owned}` indisponible ou purgé"
                ))
            })?;
            let doc: Value = serde_json::from_slice(&bytes).map_err(|_| {
                StoreError::StorageCorrupt(format!(
                    "JSON corrompu pour item_results_ref `{ref_owned}`"
                ))
            })?;
            let doc_run = doc.get("run_id").and_then(Value::as_str).unwrap_or("");
            if doc_run != run_id.to_string() {
                return Err(StoreError::EvidenceUnavailable(format!(
                    "objet item_results_ref `{ref_owned}` rattaché à un autre run"
                )));
            }
            let loop_id = doc
                .get("loop_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let data_revision_ref = doc
                .get("data_revision_ref")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let all_items = doc
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .ok_or_else(|| {
                    StoreError::StorageCorrupt(format!(
                        "champ items absent dans item_results_ref `{ref_owned}`"
                    ))
                })?;
            let total_items = all_items.len();
            let page_items = all_items
                .into_iter()
                .skip(offset)
                .take(bounded_limit)
                .collect();
            Ok(ForEachItemResultsPage {
                item_results_ref: ref_owned,
                loop_id,
                data_revision_ref,
                total_items,
                offset,
                limit: bounded_limit,
                items: page_items,
            })
        })
    }

    /// Clôt une action `after_batch` sans refermer prématurément `for_each_cursors`
    /// (`close_confirmed_after_batch_cursor` referme le lot une fois le sous-arbre `after_batch` complet achevé).
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleFence`] ou [`StoreError::InvalidArgument`] si l'état diverge.
    pub fn finish_mechanical_after_batch_action(
        &self,
        req: FinishMechanicalAfterBatchRequest,
    ) -> Result<EventCursor, StoreError> {
        validate_terminal_action_outcome(&req.outcome_state)?;
        self.with_live_replay(
            req.replay_worker_id,
            req.lease_id,
            req.fence,
            move |tx, now, daemon, cfg| {
                let meta = tx_mark_replay_action_finished(
                    tx,
                    &cfg,
                    &daemon,
                    now,
                    req.action_id,
                    req.replay_worker_id,
                    req.fence,
                    &req.outcome_state,
                    None,
                )?;
                if meta.step_id != req.step_id {
                    return Err(invalid(
                        "step_id incoherent lors de la clôture d'action after_batch",
                    ));
                }
                Ok(meta.cursor)
            },
        )
    }

    /// Referme durablement `for_each_cursors` (`phase = 'body'`, `batch_start = next_index`)
    /// après achèvement complet du sous-arbre `after_batch` sous bail/fence valides.
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleFence`] si le bail/fence est obsolète, ou [`StoreError`] si la phase diverge.
    pub fn close_confirmed_after_batch_cursor(
        &self,
        run_id: RunId,
        step_id: StepId,
        replay_worker_id: ReplayWorkerId,
        lease_id: LeaseId,
        fence: Fence,
        end_exclusive: u64,
    ) -> Result<Option<EventCursor>, StoreError> {
        self.close_confirmed_after_batch_cursor_for_loop(
            run_id,
            step_id,
            None,
            replay_worker_id,
            lease_id,
            fence,
            end_exclusive,
        )
    }

    /// Variante ciblant l'identité d'activation de boucle (`ASTRA-023`).
    ///
    /// # Errors
    /// Retourne [`StoreError::StaleFence`] si le bail/fence est obsolète, ou [`StoreError`] si la phase diverge.
    #[expect(
        clippy::too_many_arguments,
        reason = "Clôture after_batch identifiée par activation de boucle sous bail et fence"
    )]
    pub fn close_confirmed_after_batch_cursor_for_loop(
        &self,
        run_id: RunId,
        step_id: StepId,
        loop_id: Option<&str>,
        replay_worker_id: ReplayWorkerId,
        lease_id: LeaseId,
        fence: Fence,
        end_exclusive: u64,
    ) -> Result<Option<EventCursor>, StoreError> {
        let cfg = self.config().clone();
        let loop_owned = loop_id.map(ToOwned::to_owned);
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            if daemon.mode != DaemonMode::Ready {
                return Err(StoreError::RecoveryInProgress(
                    "clôture curseur after_batch refusée hors mode ready".to_owned(),
                ));
            }
            validate_running_worker_step_fence_tx(
                tx,
                &daemon,
                run_id,
                step_id,
                replay_worker_id,
                lease_id,
                fence,
            )?;
            let cursor_row: Option<(String, i64, i64, String)> = match loop_owned.as_deref() {
                Some(lid) => tx
                    .query_row(
                        "SELECT loop_id, next_index, batch_start, phase
                         FROM for_each_cursors WHERE step_id = ?1 AND run_id = ?2 AND loop_id = ?3",
                        params![step_id.to_string(), run_id.to_string(), lid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?,
                None => tx
                    .query_row(
                        "SELECT loop_id, next_index, batch_start, phase
                         FROM for_each_cursors WHERE step_id = ?1 AND run_id = ?2 ORDER BY rowid ASC LIMIT 1",
                        params![step_id.to_string(), run_id.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?,
            };
            let Some((resolved_loop_id, next_index, batch_start, phase)) = cursor_row else {
                return Ok(None);
            };
            if u64::try_from(batch_start).unwrap_or(0) >= end_exclusive {
                return Ok(None);
            }
            if phase != "after_batch" || u64::try_from(next_index).unwrap_or(0) != end_exclusive {
                return Err(invalid(
                    "phase ou borne for_each_cursors incohérente à after_batch",
                ));
            }
            let proj_s: String = tx.query_row(
                "SELECT m.project_id FROM workflow_runs r JOIN missions m ON m.mission_id = r.mission_id WHERE r.run_id = ?1",
                [run_id.to_string()],
                |r| r.get(0),
            )?;
            let project: ProjectId = proj_s.parse()?;
            let cursor = tx_close_after_batch_cursor_for_loop(
                tx,
                &cfg,
                &daemon,
                now,
                Some(project),
                run_id,
                step_id,
                &resolved_loop_id,
                end_exclusive,
            )?;
            Ok(Some(cursor))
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
        self.complete_mechanical_replay_run_with_guard(
            run_id,
            replay_worker_id,
            reservation_id,
            lease_id,
            fence,
            GuardTruth::True,
            None,
        )
    }

    /// Clôt durablement le corps d'un run mécanique selon la vérité évaluée de `completion.success_when`
    /// (`True -> succeeded`, `False -> failed (DONE_NOT_MET)`, `Unknown -> blocked (GUARD_UNKNOWN)`),
    /// en libérant bail, capacité et worker.
    ///
    /// # Errors
    /// Refuse la clôture si le curseur `for_each` n'est pas terminé ou si une action échoue/bloque.
    #[expect(
        clippy::too_many_arguments,
        reason = "Clôture atomique mécanique portant la garde finale évaluée"
    )]
    pub fn complete_mechanical_replay_run_with_guard(
        &self,
        run_id: RunId,
        replay_worker_id: ReplayWorkerId,
        reservation_id: ReservationId,
        lease_id: LeaseId,
        fence: Fence,
        done: GuardTruth,
        detail: Option<&str>,
    ) -> Result<EventCursor, StoreError> {
        self.complete_mechanical_replay_run_with_guard_options(
            run_id,
            replay_worker_id,
            reservation_id,
            lease_id,
            fence,
            done,
            detail,
            false,
        )
    }

    /// Clôture avec attestation du pilote sur la branche effectivement visitée.
    ///
    /// # Errors
    /// Même contrat de clôture. Seul un curseur préarmé vierge peut être écarté.
    #[expect(
        clippy::too_many_arguments,
        reason = "Clôture du run avec le constat du pilote"
    )]
    pub fn complete_mechanical_replay_run_with_guard_options(
        &self,
        run_id: RunId,
        replay_worker_id: ReplayWorkerId,
        reservation_id: ReservationId,
        lease_id: LeaseId,
        fence: Fence,
        done: GuardTruth,
        detail: Option<&str>,
        skipped_loop: bool,
    ) -> Result<EventCursor, StoreError> {
        self.complete_mechanical_replay_run_with_visited_loops(
            run_id,
            replay_worker_id,
            reservation_id,
            lease_id,
            fence,
            done,
            detail,
            skipped_loop,
            None,
        )
    }

    /// Enregistre durablement la décision d'une jointure `parallel` ayant atteint son seuil
    /// (`FIAB-1391`, `REQ-WF-003`, `REQ-WF-005`) de manière idempotente sur
    /// `(run_id, join_activation_key)`.
    ///
    /// # Errors
    /// Refuse si le worker ou le fence est obsolète ou si le run a expiré.
    pub fn record_mechanical_parallel_join_committed(
        &self,
        run_id: RunId,
        replay_worker_id: ReplayWorkerId,
        lease_id: LeaseId,
        fence: Fence,
        decision: &CommittedParallelJoin,
    ) -> Result<bool, StoreError> {
        let decision_owned = decision.clone();
        self.with_live_replay(
            replay_worker_id,
            lease_id,
            fence,
            move |tx, now, daemon, cfg| {
                tx_record_mechanical_parallel_join_committed(
                    tx,
                    &cfg,
                    &daemon,
                    now,
                    run_id,
                    replay_worker_id,
                    &decision_owned,
                )
            },
        )
    }

    /// Clôture avec attestation exacte des boucles visitées (`ASTRA-023`) : seuls les curseurs
    /// préarmés vierges de branches non visitées sont écartés ; toutes les activations visitées
    /// doivent être intégralement terminées avant clôture.
    ///
    /// # Errors
    /// Même contrat de clôture ; refuse si une boucle visitée reste inachevée.
    #[expect(
        clippy::too_many_arguments,
        reason = "Clôture du run avec attestation exacte des boucles visitées"
    )]
    pub fn complete_mechanical_replay_run_with_visited_loops(
        &self,
        run_id: RunId,
        replay_worker_id: ReplayWorkerId,
        reservation_id: ReservationId,
        lease_id: LeaseId,
        fence: Fence,
        done: GuardTruth,
        detail: Option<&str>,
        skipped_loop: bool,
        visited_loops: Option<&[String]>,
    ) -> Result<EventCursor, StoreError> {
        self.complete_mechanical_replay_run_with_options(
            run_id,
            replay_worker_id,
            reservation_id,
            lease_id,
            fence,
            CompleteMechanicalReplayOptions {
                done,
                detail: detail.map(str::to_owned),
                skipped_loop,
                visited_loops: visited_loops.map(<[String]>::to_vec),
                stopped_loops: Vec::new(),
                body_results: None,
            },
        )
    }

    /// Clôture complète d'un run mécanique avec boucles visitées, boucles perdantes arrêtées
    /// explicitement (`FIAB-1392`) et projection finale de `BodyClosed` (`FIAB-1394`).
    ///
    /// # Errors
    /// Refuse si une boucle active reste inachevée ou si une action reste ouverte/inconnue.
    pub fn complete_mechanical_replay_run_with_options(
        &self,
        run_id: RunId,
        replay_worker_id: ReplayWorkerId,
        reservation_id: ReservationId,
        lease_id: LeaseId,
        fence: Fence,
        options: CompleteMechanicalReplayOptions,
    ) -> Result<EventCursor, StoreError> {
        self.with_live_replay(
            replay_worker_id,
            lease_id,
            fence,
            move |tx, now, daemon, cfg| {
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
                    &options,
                )
            },
        )
    }

    /// Suspend un run mécanique sur une garde intermédiaire (`choice`/`repeat`) indéterminée
    /// (`ASTRA-034`, `RunEvent::NeedEvidence`) : conserve les curseurs et actions, laisse
    /// `step_instances.state = 'waiting_evidence'` (jamais `'succeeded'`), maintient le timer
    /// `run_deadline`, et ne libère la capacité qu'après checkpoint F003 sûr.
    ///
    /// # Errors
    /// Refuse la suspension si une action reste active/inconnue, si le run a expiré ou si le fence est obsolète.
    pub fn suspend_mechanical_replay_for_evidence(
        &self,
        req: SuspendReplayForEvidenceRequest,
    ) -> Result<EventCursor, StoreError> {
        let cfg = self.config().clone();
        let (worker_rev, daemon) = self.read_snapshot(|conn, _| {
            let daemon = read_daemon_state_conn(conn)?;
            let w_rev: i64 = conn.query_row(
                "SELECT revision FROM replay_workers WHERE replay_worker_id = ?1",
                [req.replay_worker_id.to_string()],
                |r| r.get(0),
            )?;
            Ok((Revision::new(u64::try_from(w_rev).unwrap_or(0)), daemon))
        })?;
        let obs = ExecutionCheckpointObservation {
            reservation_id: req.reservation_id,
            unit: AdmissionUnit::Replay(req.replay_worker_id),
            unit_revision: worker_rev,
            lease_id: req.lease_id,
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            fence: req.fence,
            boot_identity: daemon.boot_identity.clone(),
            checkpoint_published: cfg.id_generator.new_uuid(),
            local_model_quiescent: cfg.id_generator.new_uuid(),
            continuation_neutralized: cfg.id_generator.new_uuid(),
            resources_disposed: cfg.id_generator.new_uuid(),
        };
        let payload = json!({
            "schema_version": 1,
            "kind": "mechanical_replay_need_evidence_checkpoint",
            "replay_worker_id": req.replay_worker_id,
            "run_id": req.run_id,
            "fence": req.fence,
            "suspended_node_id": req.node_id,
            "suspended_node_kind": req.node_kind,
            "activation_scope": req.activation_scope,
        });
        let Some(staged) =
            stage_replay_evidence_object(self, &cfg, obs.checkpoint_published, &payload, false)?
        else {
            return Err(StoreError::RecoveryInProgress(
                "suspension need_evidence impossible pendant préparation CAS".to_owned(),
            ));
        };
        let pin_id = staged.handle.pin_id.clone();
        let res = self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            tx_suspend_replay_for_evidence(tx, &cfg, now, &req, &obs, &staged)
        });
        if res.is_err() {
            let _ = self.release_pin(&pin_id);
        }
        res
    }

    /// Résout une suspension `NeedEvidence` (`ASTRA-034`) après contrôle de la définition épinglée
    /// et de l'époque courante, enregistre les faits admis sans muter les entrées épinglées et
    /// remet en file le worker en conservant tous les curseurs et actions confirmées.
    ///
    /// # Errors
    /// Refuse si le run n'est pas `blocked`, si l'étape n'est pas `waiting_evidence`, si la
    /// définition ou l'époque diverge, ou si le run a expiré.
    pub fn resolve_mechanical_replay_need_evidence(
        &self,
        run_id: RunId,
        expected_definition_hash: Sha256Digest,
        expected_daemon_epoch: DaemonEpoch,
        admitted_facts: serde_json::Map<String, Value>,
    ) -> Result<EventCursor, StoreError> {
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            ensure_ready_epoch_for_evidence(&daemon, expected_daemon_epoch)?;
            if replay_expired(tx, run_id, now)? {
                if let Some((_, cursor)) =
                    tx_expire_due_workflow_timers(tx, &cfg, now, Some(run_id))?.pop()
                {
                    return Ok(Err(StoreError::ReplayExpired { cursor }));
                }
                return Err(invalid("échéance du replay dépassée"));
            }
            tx_resolve_mechanical_replay_need_evidence(
                tx,
                &cfg,
                &daemon,
                now,
                run_id,
                expected_definition_hash,
                expected_daemon_epoch,
                admitted_facts,
            )
            .map(Ok)
        })?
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
        let criticality = if block_on_unknown {
            WriteCriticality::Critical
        } else {
            WriteCriticality::Normal
        };
        self.execute_in_writer_tx(criticality, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            let row = load_replay_run_worker_row_tx(tx, run_id, replay_worker_id)?;
            validate_optional_worker_res_lease_tx(
                tx,
                &daemon,
                replay_worker_id,
                reservation_lease,
            )?;
            if let Some((_, cursor)) =
                tx_expire_due_workflow_timers(tx, &cfg, now, Some(run_id))?.pop()
            {
                return Ok(cursor);
            }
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

    /// Neutralise dans la même époque un worker de replay `admitted` qui n'a jamais démarré
    /// lorsque son run est passé à `cancelling` (`CancelRun`).
    ///
    /// Vérifie atomiquement l'absence d'action non résolue, l'absence d'autre activité active
    /// sur le run et l'identité exacte `(worker, réservation, bail, fence, révisions, époque)`,
    /// puis libère la réservation, révoque le bail, termine le worker (`ended`) et passe le run
    /// à `cancelled` en émettant `RunTerminated` sans `recovered_across_epoch`.
    ///
    /// # Errors
    /// Refuse toute finalisation si le worker a déjà démarré, si le fence/bail/révision/époque
    /// diverge, si une portée mécanique est gelée, ou si une action/activité reste active.
    pub fn neutralize_admitted_replay_before_start(
        &self,
        req: NeutralizeAdmittedReplayBeforeStartRequest,
    ) -> Result<EventCursor, StoreError> {
        let cfg = self.config().clone();
        let guard = BeforeStartGuard::from(&req);
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            tx_neutralize_admitted_replay_before_start(tx, &cfg, now, &guard)
        })
    }

    /// Met en pause dans la même époque un worker de replay `admitted` qui n'a jamais démarré
    /// lorsque son run est passé à `blocked` sur demande explicite de pause (`PauseRun`).
    ///
    /// Enregistre les observations de checkpoint sur l'état `admitted`, libère la réservation,
    /// révoque le bail exact, passe le worker en `waiting_durable` (`waiting_owner`, `fence = 0`)
    /// et le run en `paused` afin que `ResumeRun` puisse le réenfiler avec un nouveau fence.
    ///
    /// # Errors
    /// Refuse la transition si le blocage n'est pas dû à une pause, si le worker a démarré,
    /// si le fence/bail/révision/époque diverge ou si une action/activité reste active.
    pub fn pause_admitted_replay_before_start(
        &self,
        req: PauseAdmittedReplayBeforeStartRequest,
    ) -> Result<EventCursor, StoreError> {
        let cfg = self.config().clone();
        let guard = BeforeStartGuard::from(&req);
        let precheck = self.read_snapshot(|conn, _| {
            verify_admitted_replay_before_start_conn(conn, &cfg, &guard, BeforeStartKind::Pause)
        })?;
        let (daemon, status) = precheck;
        if let Ok(cursor) = status {
            return Ok(cursor);
        }

        let obs = ExecutionCheckpointObservation {
            reservation_id: guard.reservation_id,
            unit: AdmissionUnit::Replay(guard.replay_worker_id),
            unit_revision: guard.expected_worker_revision,
            lease_id: guard.lease_id,
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            fence: guard.expected_fence,
            boot_identity: daemon.boot_identity,
            checkpoint_published: cfg.id_generator.new_uuid(),
            local_model_quiescent: cfg.id_generator.new_uuid(),
            continuation_neutralized: cfg.id_generator.new_uuid(),
            resources_disposed: cfg.id_generator.new_uuid(),
        };
        let payload = json!({
            "schema_version": 1,
            "kind": "mechanical_replay_neutralized_before_start",
            "reason": "pause_requested",
            "replay_worker_id": guard.replay_worker_id,
            "run_id": guard.run_id,
            "fence": guard.expected_fence,
        });
        let Some(staged) =
            stage_replay_evidence_object(self, &cfg, obs.checkpoint_published, &payload, true)?
        else {
            return Err(StoreError::RecoveryInProgress(
                "pause avant démarrage replay refusée hors mode ready".to_owned(),
            ));
        };
        let pin_id = staged.handle.pin_id.clone();
        let res = self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            tx_pause_admitted_replay_before_start(tx, &cfg, now, &guard, &obs, &staged)
        });
        if res.is_err() {
            let _ = self.release_pin(&pin_id);
        }
        res
    }

    /// Consomme les échéances `workflow_timers` armées et dépassées (`due_at_ms <= now`) dans une
    /// transition unique par run (`CDX-UNL-013`).
    ///
    /// - Sans effet externe incertain en cours (`activities_closed = true`), le run transite via
    ///   `RunEvent::DeadlineExceeded { activities_closed: true }` vers `failed`, libère ses workers
    ///   et réservations de capacité, marque le timer déclenché `'fired'` avec `fired_event_id`
    ///   et annule les autres timers armés du run (aucune prolongation ni succès fictif).
    /// - En présence d'une action ouverte/inconnue (`activities_closed = false`), le run transite
    ///   vers `blocked` en préservant la réconciliation obligatoire des effets engagés.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la transaction `SQLite` échoue.
    pub fn expire_due_workflow_timers(&self) -> Result<Vec<(RunId, EventCursor)>, StoreError> {
        let cfg = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx_expire_due_workflow_timers(tx, &cfg, now, None)
        })
    }
}

struct DueWorkflowTimerRow {
    timer_id: String,
    run_id_str: String,
    timer_kind: String,
    due_at_ms: i64,
    run_state: String,
    run_rev: i64,
    workflow_version_id: String,
    def_hash: String,
    bundle_hash: String,
    project_id_str: String,
}

fn validate_batch_snapshot(
    db: &Connection,
    cfg: &StoreConfig,
    step_id: StepId,
    loop_id: &str,
    next: u64,
    doc: &Value,
) -> Result<(), StoreError> {
    let bad = || invalid("résultats du lot incompatibles avec les lignes déjà confirmées");
    let (start, source, prior): (i64, Option<String>, Option<String>) = db.query_row(
        "SELECT batch_start, data_revision_ref, item_results_ref FROM for_each_cursors
         WHERE step_id=?1 AND loop_id=?2",
        params![step_id.to_string(), loop_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let start = u64::try_from(start).map_err(|_| bad())?;
    let rows = doc.get("items").and_then(Value::as_array).ok_or_else(bad)?;
    let source = source.as_deref().ok_or_else(bad)?;
    if doc.get("batch_start").and_then(Value::as_u64) != Some(start)
        || doc.get("data_revision_ref").and_then(Value::as_str) != Some(source)
        || next.checked_sub(start).and_then(|n| n.checked_add(1)) != u64::try_from(rows.len()).ok()
    {
        return Err(bad());
    }
    for (offset, row) in rows.iter().enumerate() {
        let index = start
            .checked_add(u64::try_from(offset).map_err(|_| bad())?)
            .ok_or_else(bad)?;
        if row.get("item_index").and_then(Value::as_u64) != Some(index)
            || row.get("data_revision_ref").and_then(Value::as_str) != Some(source)
        {
            return Err(bad());
        }
    }
    if next > start {
        let hash = prior
            .as_deref()
            .and_then(|r| r.strip_prefix("obj:"))
            .ok_or_else(bad)?;
        let bytes = read_verified_object_bytes_conn(db, cfg, hash.parse()?)?;
        let previous: Value = serde_json::from_slice(&bytes)?;
        let (_, prefix) = rows.split_last().ok_or_else(bad)?;
        if previous
            .get("items")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            != Some(prefix)
        {
            return Err(bad());
        }
    }
    Ok(())
}

fn validated_final_item_count(
    all_entries: &[Value],
    data_revision_ref: &str,
) -> Result<i64, StoreError> {
    let count = i64::try_from(all_entries.len()).map_err(|_| invalid("trop de résultats"))?;
    for (index, item) in all_entries.iter().enumerate() {
        if item.get("item_index").and_then(Value::as_u64) != u64::try_from(index).ok()
            || item.get("data_revision_ref").and_then(Value::as_str) != Some(data_revision_ref)
        {
            return Err(invalid(
                "résultats finaux hors séquence ou de source différente",
            ));
        }
    }
    Ok(count)
}

fn require_live_replay(
    tx: &Transaction<'_>,
    run_id: RunId,
    now: TimestampMs,
) -> Result<(), StoreError> {
    if replay_expired(tx, run_id, now)? {
        return Err(invalid("échéance du replay dépassée"));
    }
    Ok(())
}

pub(crate) fn tx_expire_replay_worker_if_due(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    worker: ReplayWorkerId,
) -> Result<Option<EventCursor>, StoreError> {
    let run: String = tx.query_row(
        "SELECT run_id FROM replay_workers WHERE replay_worker_id = ?1",
        [worker.to_string()],
        |row| row.get(0),
    )?;
    let run_id = run.parse()?;
    if !replay_expired(tx, run_id, now)? {
        return Ok(None);
    }
    tx_expire_due_workflow_timers(tx, cfg, now, Some(run_id))?
        .pop()
        .map(|(_, cursor)| Some(cursor))
        .ok_or_else(|| invalid("échéance du replay dépassée"))
}

pub(crate) fn replay_expired(
    tx: &Transaction<'_>,
    run_id: RunId,
    now: TimestampMs,
) -> Result<bool, StoreError> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM workflow_timers
        WHERE run_id=?1 AND (state='fired' OR (state='armed' AND due_at_ms<=?2)))",
        params![run_id.to_string(), now.as_i64()],
        |r| r.get(0),
    )?)
}

#[expect(
    clippy::too_many_lines,
    reason = "Expiration atomique des workflow_timers avec transition unique et libération des workers/baux"
)]
fn tx_expire_due_workflow_timers(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    only_run: Option<RunId>,
) -> Result<Vec<(RunId, EventCursor)>, StoreError> {
    let daemon = read_daemon_state_conn(tx)?;
    if daemon.mode != DaemonMode::Ready {
        return Ok(Vec::new());
    }
    let due_rows: Vec<DueWorkflowTimerRow> = {
        let mut stmt = tx.prepare(
            "SELECT t.timer_id, t.run_id, t.timer_kind, t.due_at_ms,
                    r.state, r.revision, r.workflow_version_id, v.content_hash,
                    r.effective_bundle_hash, m.project_id
             FROM workflow_timers t
             JOIN workflow_runs r ON r.run_id = t.run_id
             JOIN missions m ON m.mission_id = r.mission_id
             JOIN workflow_versions v ON v.workflow_version_id = r.workflow_version_id
             WHERE (t.state = 'armed' OR (t.state='fired' AND r.state='blocked'
                    AND NOT EXISTS(SELECT 1 FROM actions a WHERE a.run_id=r.run_id
                        AND a.state IN ('dispatching','in_flight','cancel_requested','outcome_unknown') AND a.disposition IS NULL)))
               AND t.due_at_ms <= ?1 AND (?2 IS NULL OR r.run_id=?2)
               AND r.state IN ('running', 'blocked')
             ORDER BY t.due_at_ms ASC, (t.timer_kind = 'run_deadline') DESC, t.timer_id ASC",
        )?;
        let rows = stmt.query_map(
            params![now.as_i64(), only_run.map(|id| id.to_string())],
            |r| {
                Ok(DueWorkflowTimerRow {
                    timer_id: r.get(0)?,
                    run_id_str: r.get(1)?,
                    timer_kind: r.get(2)?,
                    due_at_ms: r.get(3)?,
                    run_state: r.get(4)?,
                    run_rev: r.get(5)?,
                    workflow_version_id: r.get(6)?,
                    def_hash: r.get(7)?,
                    bundle_hash: r.get(8)?,
                    project_id_str: r.get(9)?,
                })
            },
        )?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let mut seen_runs = std::collections::HashSet::new();
    let mut emitted = Vec::new();

    for due in due_rows {
        if !seen_runs.insert(due.run_id_str.clone()) {
            continue;
        }
        let run_id: RunId = due.run_id_str.parse()?;
        let project_id: ProjectId = due.project_id_str.parse()?;
        let cur_state = parse_run_state(&due.run_state)?;
        let activities_closed = has_unresolved_actions_for_run_tx(tx, run_id)?.is_none();
        let target_state =
            transition_run(cur_state, RunEvent::DeadlineExceeded { activities_closed })?;
        let next_run_rev = Revision::new(u64::try_from(due.run_rev).unwrap_or(0).saturating_add(1));

        // Un effet ouvert conserve sa place et son bail jusqu’à réconciliation.
        let active_workers: Vec<(String, Option<String>, Option<String>)> = {
            let mut wstmt = tx.prepare(
                "SELECT rw.replay_worker_id, cr.reservation_id, rl.lease_id
                 FROM replay_workers rw
                 LEFT JOIN capacity_reservations cr
                   ON cr.owner_type = 'replay_worker'
                  AND cr.owner_id = rw.replay_worker_id
                  AND cr.state IN ('held','reconciling')
                 LEFT JOIN resource_leases rl
                   ON rl.owner_type = 'replay_worker'
                  AND rl.owner_id = rw.replay_worker_id
                  AND rl.state IN ('held', 'suspect', 'reconciling')
                 WHERE rw.run_id = ?1
                   AND rw.state IN ('queued','admitted','running','checkpointing','waiting_durable','reconciling')",
            )?;
            let wrows =
                wstmt.query_map([&due.run_id_str], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            wrows.collect::<Result<Vec<_>, _>>()?
        };
        let worker_target = if activities_closed {
            "failed"
        } else {
            "reconciling"
        };
        for (worker_id_str, res_opt, lease_opt) in active_workers {
            tx.execute(
                "UPDATE replay_workers SET state = ?1, revision = revision + 1
                 WHERE replay_worker_id = ?2",
                params![worker_target, worker_id_str],
            )?;
            if !activities_closed {
                let row = load_replay_run_worker_row_tx(tx, run_id, worker_id_str.parse()?)?;
                tx_promote_open_run_actions_to_unknown(tx, cfg, &daemon, now, &row)?;
                tx.execute(
                    "UPDATE resource_leases SET state='reconciling' WHERE lease_id=?1",
                    [lease_opt],
                )?;
                tx.execute(
                    "UPDATE capacity_reservations SET state='reconciling' WHERE reservation_id=?1",
                    [res_opt],
                )?;
                continue;
            }
            if let Some(lease_str) = lease_opt {
                let lease_id: LeaseId = lease_str.parse()?;
                tx_release_lease(tx, lease_id)?;
            }
            if let Some(res_str) = res_opt {
                let res_id: ReservationId = res_str.parse()?;
                tx_release_capacity_reservation_verified(tx, now, res_id)?;
            }
        }

        if activities_closed {
            crate::workflow_simulations::close_unstarted_tasks_tx(
                tx,
                cfg,
                &daemon,
                now,
                run_id,
                project_id,
                (unleash_domain::StepState::Failed, "DEADLINE_EXCEEDED"),
            )?;
            tx.execute(
                "UPDATE step_instances SET state = 'failed', revision = revision + 1
                 WHERE run_id = ?1 AND state IN ('queued','ready','running','waiting_evidence','awaiting_decision','blocked')",
                [&due.run_id_str],
            )?;
            tx.execute(
                "UPDATE workflow_runs SET state = ?1, revision = ?2, ended_at_ms = ?3
                 WHERE run_id = ?4",
                params![
                    target_state.to_string(),
                    i64::try_from(next_run_rev.as_u64()).unwrap_or(i64::MAX),
                    now.as_i64(),
                    &due.run_id_str,
                ],
            )?;
        } else {
            tx.execute(
                "UPDATE workflow_runs SET state = ?1, revision = ?2
                 WHERE run_id = ?3",
                params![
                    target_state.to_string(),
                    i64::try_from(next_run_rev.as_u64()).unwrap_or(i64::MAX),
                    &due.run_id_str,
                ],
            )?;
        }

        let event_type = if activities_closed {
            "RunTerminated"
        } else {
            "RunBlocked"
        };
        let cursor = append_internal_event(
            tx,
            cfg,
            &daemon,
            now,
            AggregateKind::WorkflowRun.as_str(),
            run_id.as_uuid(),
            next_run_rev,
            Some(project_id),
            event_type,
            &json!({
                "run_id": run_id,
                "workflow_version_id": due.workflow_version_id,
                "definition_hash": due.def_hash,
                "effective_bundle_hash": due.bundle_hash,
                "state": target_state.to_string(),
                "code": "DEADLINE_EXCEEDED",
                "message": format!("Échéance workflow `{}` dépassée (due_at_ms={})", due.timer_kind, due.due_at_ms),
                "timer_id": due.timer_id,
                "timer_kind": due.timer_kind,
                "due_at_ms": due.due_at_ms,
                "expired_at_ms": now,
                "activities_closed": activities_closed,
                "ended_at_ms": activities_closed.then_some(now),
            }),
        )?;
        let fired_event_id: Option<String> = tx
            .query_row(
                "SELECT event_id FROM events WHERE stream_id = ?1 AND sequence = ?2",
                params![
                    cursor.stream_id.to_string(),
                    i64::try_from(cursor.sequence.as_u64()).unwrap_or(i64::MAX),
                ],
                |r| r.get(0),
            )
            .optional()?;
        tx.execute(
            "UPDATE workflow_timers
             SET state = 'fired', fired_event_id = ?1, revision = revision + 1
             WHERE timer_id = ?2 AND state='armed'",
            params![fired_event_id, &due.timer_id],
        )?;
        tx.execute(
            "UPDATE workflow_timers
             SET state = 'cancelled', revision = revision + 1
             WHERE run_id = ?1 AND state = 'armed'",
            [&due.run_id_str],
        )?;
        emitted.push((run_id, cursor));
    }

    Ok(emitted)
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

fn validate_running_worker_step_fence_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    run_id: RunId,
    step_id: StepId,
    replay_worker_id: ReplayWorkerId,
    lease_id: LeaseId,
    fence: Fence,
) -> Result<(), StoreError> {
    validate_worker_lease_tx(tx, daemon, replay_worker_id, lease_id, fence)?;
    let valid_worker: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM replay_workers
             WHERE replay_worker_id = ?1 AND run_id = ?2 AND step_id = ?3
               AND state = 'running' AND fence = ?4
        )",
        params![
            replay_worker_id.to_string(),
            run_id.to_string(),
            step_id.to_string(),
            i64::try_from(fence.as_u64()).unwrap_or(i64::MAX),
        ],
        |r| r.get(0),
    )?;
    if !valid_worker {
        return Err(StoreError::StaleFence {
            message: "worker replay inactif ou fence obsolète pour mise à jour du curseur"
                .to_owned(),
        });
    }
    Ok(())
}

fn validate_optional_worker_res_lease_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    replay_worker_id: ReplayWorkerId,
    reservation_lease: Option<(ReservationId, LeaseId, Fence)>,
) -> Result<(), StoreError> {
    let Some((res_id, lease_id, fence)) = reservation_lease else {
        return Ok(());
    };
    validate_worker_lease_tx(tx, daemon, replay_worker_id, lease_id, fence)?;
    let valid_res_and_fence: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM capacity_reservations c
            JOIN replay_workers w ON w.replay_worker_id = c.owner_id
             WHERE c.reservation_id = ?1
               AND c.owner_type = 'replay_worker'
               AND c.owner_id = ?2
               AND c.state = 'held'
               AND w.fence = ?3
        )",
        params![
            res_id.to_string(),
            replay_worker_id.to_string(),
            i64::try_from(fence.as_u64()).unwrap_or(i64::MAX),
        ],
        |r| r.get(0),
    )?;
    if !valid_res_and_fence {
        return Err(StoreError::StaleFence {
            message: "réservation ou fence worker replay obsolète".to_owned(),
        });
    }
    Ok(())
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
    let Some(current) = read_eligible_worker_snapshot(tx, cfg, &daemon, replay_worker_id)? else {
        return Ok(None);
    };
    if &current != snap {
        return Ok(None);
    }
    tx_upsert_system_principal(tx, REPLAY_ELIGIBILITY_OBSERVER_PRINCIPAL, now)?;
    tx_publish_owned_reference(
        tx,
        cfg.id_generator.as_ref(),
        now,
        &staged.pub_req,
        daemon.authority_generation,
    )?;
    let source_rev_i64: i64 = tx.query_row(
        "SELECT revision FROM admission_source_clock WHERE singleton = 1",
        [],
        |r| r.get(0),
    )?;
    let source_revision = Revision::new(u64::try_from(source_rev_i64).unwrap_or(0));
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
        source_revision,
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
    if req
        .definition_node_id
        .as_deref()
        .is_some_and(|id| id.trim().is_empty())
    {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "Une identité de nœud observée ne peut être vide".to_owned(),
        });
    }
    let run_str = req.run_id.to_string();
    let step_str = req.step_id.to_string();
    let worker_str = req.replay_worker_id.to_string();

    let (run_state, _run_rev, used, max_acts, worker_state, worker_fence, proj_str): (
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

    // REQ-AUTO-011 (barrière inter-run par projet) : tout effet unresolved sur la même clé
    // dans un autre run du même projet interdit le dispatch et nomme l'action d'origine.
    if let Some((orig_act_id_str, orig_st)) = tx
        .query_row(
            "SELECT action_id, state FROM actions
             WHERE project_id = ?1
               AND run_id IS NOT ?2
               AND provider_idempotency_key = ?3
               AND state IN ('dispatching', 'in_flight', 'outcome_unknown', 'cancel_requested')
               AND disposition IS NULL
             ORDER BY rowid ASC LIMIT 1",
            params![proj_str, run_str, req.provider_idempotency_key],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        return Err(StoreError::ActionOutcomeUnknown {
            action_id: orig_act_id_str.parse()?,
            detail: format!(
                "effet '{orig_act_id_str}' d'un autre run du projet encore dans l'état bloquant '{orig_st}' pour la clé '{}' : réconciliation requise",
                req.provider_idempotency_key
            ),
        });
    }

    // Effets explicitement abandonnés : aucun re-dispatch ni confirmation silencieuse autorisé.
    if let Some(abandoned_id) = tx
        .query_row(
            "SELECT action_id FROM actions
             WHERE run_id = ?1 AND origin_kind = 'replay'
               AND provider_idempotency_key = ?2
               AND disposition = 'abandon_effect'
             ORDER BY rowid DESC LIMIT 1",
            params![run_str, req.provider_idempotency_key],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!(
                "effet '{abandoned_id}' abandonné par décision abandon_effect : re-dispatch interdit"
            ),
        });
    }

    // Déduplication idempotente sur clé métier exacte déjà observée réussie ou confirmée par preuve.
    if let Some(existing_id) = tx
        .query_row(
            "SELECT action_id FROM actions
             WHERE run_id = ?1 AND origin_kind = 'replay'
               AND provider_idempotency_key = ?2
               AND (state = 'observed_success'
                    OR (state = 'outcome_unknown'
                        AND disposition = 'external_effect_confirmed_by_evidence'))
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
    // B8-AUTO-PAUSE-ACTIVE : le décompte d'activations d'action n'incrémente pas la révision
    // de contrôle (`PauseRun` / `CancelRun`) de `workflow_runs`.
    tx.execute(
        "UPDATE workflow_runs
         SET step_activations_used = step_activations_used + 1
         WHERE run_id = ?1",
        [&run_str],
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
            "definition_node_id": req.definition_node_id,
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
    outputs: Option<&Value>,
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
    let transition_allowed = matches!(state.as_str(), "dispatching" | "in_flight")
        || (outcome_state == "outcome_unknown" && state == "cancel_requested");
    if !transition_allowed {
        return Err(invalid(&format!(
            "action '{action_id}' déjà dans l'état '{state}'"
        )));
    }
    if u64::try_from(fence_i64).unwrap_or(0) != fence.as_u64() {
        return Err(StoreError::StaleFence {
            message: "fence d'action replay obsolète".to_owned(),
        });
    }
    if outcome_state != "outcome_unknown" {
        require_live_replay(tx, run_str.parse()?, now)?;
        tx.execute(
            "UPDATE workflow_timers SET state='cancelled', revision=revision+1
            WHERE timer_id=?1 AND timer_kind='action_timeout' AND state='armed'",
            [action_id.to_string()],
        )?;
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
    let mut payload = json!({
        "action_id": action_id, "run_id": run_str, "step_id": step_str, "state": outcome_state,
    });
    if let Some(outputs) = outputs {
        let object = payload
            .as_object_mut()
            .ok_or_else(|| invalid("observation d'action attendue comme objet"))?;
        object.insert("outputs".to_owned(), outputs.clone());
    }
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
        &payload,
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
    reason = "Clôture atomique de lot after_batch par activation de boucle et émission ForEachBatchCompleted"
)]
fn tx_close_after_batch_cursor_for_loop(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    project: Option<ProjectId>,
    run_id: RunId,
    step_id: StepId,
    loop_id: &str,
    end_exclusive: u64,
) -> Result<EventCursor, StoreError> {
    let (next_index, batch_start, phase, c_rev, item_results_ref): (
        i64,
        i64,
        String,
        i64,
        Option<String>,
    ) = tx.query_row(
        "SELECT next_index, batch_start, phase, revision, item_results_ref
         FROM for_each_cursors WHERE step_id = ?1 AND loop_id = ?2",
        params![step_id.to_string(), loop_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    if phase != "after_batch" || u64::try_from(next_index).unwrap_or(0) != end_exclusive {
        return Err(invalid(
            "phase ou borne for_each_cursors incohérente à after_batch",
        ));
    }
    tx.execute(
        "UPDATE for_each_cursors
         SET batch_start = next_index, phase = 'body', revision = ?1
         WHERE step_id = ?2 AND loop_id = ?3",
        params![c_rev.saturating_add(1), step_id.to_string(), loop_id],
    )?;
    let run_rev = read_run_rev_tx(tx, run_id)?;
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
            "loop_id": loop_id,
            "batch_start": batch_start,
            "end_exclusive": next_index,
            "item_results_ref": item_results_ref,
        }),
    )
}

fn tx_suspend_replay_for_evidence(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    req: &SuspendReplayForEvidenceRequest,
    obs: &ExecutionCheckpointObservation,
    staged: &StagedReplayEvidence,
) -> Result<EventCursor, StoreError> {
    require_live_replay(tx, req.run_id, now)?;
    let daemon = read_daemon_state_tx(tx)?;
    let row = load_replay_run_worker_row_tx(tx, req.run_id, req.replay_worker_id)?;
    let active_actions: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM actions
            WHERE run_id = ?1
              AND state IN ('dispatching', 'in_flight', 'cancel_requested', 'outcome_unknown')
              AND disposition IS NULL
        )",
        [req.run_id.to_string()],
        |r| r.get(0),
    )?;
    if active_actions {
        return Err(StoreError::CapacityBlocked(
            "action replay active ou outcome_unknown bloque la suspension need_evidence".to_owned(),
        ));
    }
    let cur_run_state = parse_run_state(&row.run_state)?;
    let target_run_state = transition_run(cur_run_state, RunEvent::NeedEvidence)?;
    tx_record_replay_checkpoint_evidence(tx, cfg, now, obs, staged)?;
    let _checkpoint_cursor = crate::admission::complete_checkpoint(
        tx,
        cfg,
        now,
        req.reservation_id,
        WaitReason::WaitingOwner,
    )?;
    let next_run_rev = Revision::new(u64::try_from(row.run_rev).unwrap_or(0).saturating_add(1));
    tx.execute(
        "UPDATE step_instances SET state = 'waiting_evidence', revision = revision + 1 WHERE step_id = ?1",
        [&row.step_id],
    )?;
    tx.execute(
        "UPDATE workflow_runs SET state = ?1, revision = ?2 WHERE run_id = ?3",
        params![
            target_run_state.to_string(),
            i64::try_from(next_run_rev.as_u64()).unwrap_or(i64::MAX),
            req.run_id.to_string(),
        ],
    )?;
    let project: ProjectId = row.proj_str.parse()?;
    append_internal_event(
        tx,
        cfg,
        &daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        req.run_id.as_uuid(),
        next_run_rev,
        Some(project),
        "RunBlocked",
        &json!({
            "run_id": req.run_id,
            "workflow_version_id": row.wf_ver_id,
            "definition_hash": row.def_hash,
            "effective_bundle_hash": row.bundle_hash,
            "definition_node_id": row.node_id,
            "step_id": row.step_id,
            "state": target_run_state.to_string(),
            "code": "NEED_EVIDENCE",
            "reason": "NEED_EVIDENCE",
            "suspended_node_id": req.node_id,
            "suspended_node_kind": req.node_kind,
            "activation_scope": req.activation_scope,
            "message": req.reason,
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
    if pause_requested {
        require_live_replay(tx, run_id, now)?;
    }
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
    tx_record_replay_checkpoint_evidence(tx, cfg, now, obs, staged)?;
    let cursor = crate::admission::complete_checkpoint(tx, cfg, now, reservation_id, reason)?;
    tx_transition_checkpoint_run_state(tx, cfg, now, run_id, pause_requested, cursor)
}

fn tx_record_replay_checkpoint_evidence(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    obs: &ExecutionCheckpointObservation,
    staged: &StagedReplayEvidence,
) -> Result<(), StoreError> {
    tx_upsert_system_principal(tx, REPLAY_ELIGIBILITY_OBSERVER_PRINCIPAL, now)?;
    tx_publish_owned_reference(
        tx,
        cfg.id_generator.as_ref(),
        now,
        &staged.pub_req,
        obs.authority_generation,
    )?;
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
    crate::admission::record_checkpoint(tx, now, obs)
}

#[derive(Clone, Copy)]
struct BeforeStartGuard {
    run_id: RunId,
    replay_worker_id: ReplayWorkerId,
    reservation_id: ReservationId,
    lease_id: LeaseId,
    expected_fence: Fence,
    expected_run_revision: Revision,
    expected_worker_revision: Revision,
}

impl From<&NeutralizeAdmittedReplayBeforeStartRequest> for BeforeStartGuard {
    fn from(req: &NeutralizeAdmittedReplayBeforeStartRequest) -> Self {
        Self {
            run_id: req.run_id,
            replay_worker_id: req.replay_worker_id,
            reservation_id: req.reservation_id,
            lease_id: req.lease_id,
            expected_fence: req.expected_fence,
            expected_run_revision: req.expected_run_revision,
            expected_worker_revision: req.expected_worker_revision,
        }
    }
}

impl From<&PauseAdmittedReplayBeforeStartRequest> for BeforeStartGuard {
    fn from(req: &PauseAdmittedReplayBeforeStartRequest) -> Self {
        Self {
            run_id: req.run_id,
            replay_worker_id: req.replay_worker_id,
            reservation_id: req.reservation_id,
            lease_id: req.lease_id,
            expected_fence: req.expected_fence,
            expected_run_revision: req.expected_run_revision,
            expected_worker_revision: req.expected_worker_revision,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BeforeStartKind {
    Cancel,
    Pause,
}

impl BeforeStartKind {
    const fn expected_run_state(self) -> &'static str {
        match self {
            Self::Cancel => "cancelling",
            Self::Pause => "blocked",
        }
    }

    const fn target_run_state(self) -> &'static str {
        match self {
            Self::Cancel => "cancelled",
            Self::Pause => "paused",
        }
    }

    const fn target_worker_state(self) -> &'static str {
        match self {
            Self::Cancel => "ended",
            Self::Pause => "waiting_durable",
        }
    }

    const fn target_event_type(self) -> &'static str {
        match self {
            Self::Cancel => "RunTerminated",
            Self::Pause => "RunPaused",
        }
    }
}

struct VerifiedBeforeStartContext {
    project_id: ProjectId,
    step_id: String,
    cur_epoch_i64: i64,
    next_run_rev: Revision,
    next_worker_rev: Revision,
}

fn rev_next_i64(rev: Revision) -> Result<(Revision, i64, i64), StoreError> {
    let cur_i64 = i64::try_from(rev.as_u64()).map_err(|_| invalid("révision hors bornes"))?;
    let next = rev
        .as_u64()
        .checked_add(1)
        .map(Revision::new)
        .ok_or_else(|| invalid("révision épuisée"))?;
    let next_i64 =
        i64::try_from(next.as_u64()).map_err(|_| invalid("révision suivante hors bornes"))?;
    Ok((next, cur_i64, next_i64))
}

fn find_before_start_idempotent_cursor_conn(
    conn: &Connection,
    daemon: &DaemonStateRow,
    guard: &BeforeStartGuard,
    kind: BeforeStartKind,
) -> Result<Option<EventCursor>, StoreError> {
    let Ok((_next_run_rev, _cur_run_i64, next_run_rev_i64)) =
        rev_next_i64(guard.expected_run_revision)
    else {
        return Ok(None);
    };
    let Ok((_next_worker_rev, _cur_worker_i64, next_worker_rev_i64)) =
        rev_next_i64(guard.expected_worker_revision)
    else {
        return Ok(None);
    };
    let cur_epoch_i64 =
        i64::try_from(daemon.daemon_epoch.as_u64()).map_err(|_| invalid("époque hors bornes"))?;
    let expected_fence_i64 =
        i64::try_from(guard.expected_fence.as_u64()).map_err(|_| invalid("fence hors bornes"))?;
    let auth_str = daemon.authority_generation.to_string();
    let run_str = guard.run_id.to_string();
    let worker_str = guard.replay_worker_id.to_string();
    let res_str = guard.reservation_id.to_string();
    let lease_str = guard.lease_id.to_string();

    let post_state_matches: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM workflow_runs r
            JOIN replay_workers w ON w.run_id = r.run_id
            JOIN capacity_reservations c ON c.owner_type = 'replay_worker' AND c.owner_id = w.replay_worker_id
            JOIN resource_leases l ON l.owner_type = 'replay_worker' AND l.owner_id = w.replay_worker_id
            WHERE r.run_id = ?1
              AND r.state = ?2
              AND r.revision = ?3
              AND w.replay_worker_id = ?4
              AND w.state = ?5
              AND w.revision = ?6
              AND w.fence = 0
              AND w.daemon_epoch = ?7
              AND w.authority_generation = ?8
              AND c.reservation_id = ?9
              AND c.state = 'released'
              AND c.daemon_epoch = ?7
              AND c.authority_generation = ?8
              AND l.lease_id = ?10
              AND l.state = 'revoked'
              AND l.fence = ?11
              AND l.daemon_epoch = ?7
              AND l.authority_generation = ?8
        )",
        params![
            run_str,
            kind.target_run_state(),
            next_run_rev_i64,
            worker_str,
            kind.target_worker_state(),
            next_worker_rev_i64,
            cur_epoch_i64,
            auth_str,
            res_str,
            lease_str,
            expected_fence_i64,
        ],
        |r| r.get(0),
    )?;
    if !post_state_matches {
        return Ok(None);
    }
    if kind == BeforeStartKind::Pause {
        let has_obs: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM execution_checkpoint_observations WHERE reservation_id = ?1)",
            [&res_str],
            |r| r.get(0),
        )?;
        if !has_obs {
            return Ok(None);
        }
    }
    let seq_opt: Option<i64> = conn
        .query_row(
            "SELECT sequence FROM events
             WHERE stream_id = ?1
               AND aggregate_type = 'workflow_run'
               AND aggregate_id = ?2
               AND aggregate_revision = ?3
               AND event_type = ?4
               AND json_extract(payload_json, '$.neutralized_before_start') = 1
               AND json_extract(payload_json, '$.worker_id') = ?5
               AND json_extract(payload_json, '$.recovered_across_epoch') IS NULL
             ORDER BY sequence DESC LIMIT 1",
            params![
                daemon.stream_id.to_string(),
                run_str,
                next_run_rev_i64,
                kind.target_event_type(),
                worker_str,
            ],
            |r| r.get(0),
        )
        .optional()?;
    let Some(seq_i64) = seq_opt else {
        return Ok(None);
    };
    let seq = u64::try_from(seq_i64).map_err(|_| invalid("séquence événement négative"))?;
    Ok(Some(EventCursor::new(daemon.stream_id, Sequence::new(seq))))
}

fn verify_before_start_pause_block_conn(
    conn: &Connection,
    run_str: &str,
) -> Result<(), StoreError> {
    let blocked: Option<(Option<String>, Option<i64>)> = conn
        .query_row(
            "SELECT json_extract(payload_json, '$.code'),
                    json_extract(payload_json, '$.has_active_activities')
             FROM events
             WHERE aggregate_type = 'workflow_run'
               AND aggregate_id = ?1
               AND event_type = 'RunBlocked'
             ORDER BY sequence DESC LIMIT 1",
            [run_str],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((code_opt, has_active_flag)) = blocked else {
        return Err(invalid(
            "événement RunBlocked introuvable pour pause avant démarrage",
        ));
    };
    if code_opt.is_some() || has_active_flag != Some(1) {
        return Err(invalid(
            "run bloqué hors intention PauseRun : pause avant démarrage refusée",
        ));
    }
    Ok(())
}

fn verify_before_start_no_blockers_conn(
    conn: &Connection,
    run_id: RunId,
    worker_id: ReplayWorkerId,
) -> Result<(), StoreError> {
    let run_str = run_id.to_string();
    let worker_str = worker_id.to_string();
    let pending_action: Option<(String, String)> = conn
        .query_row(
            "SELECT action_id, state FROM actions
             WHERE (run_id = ?1
                    OR replay_worker_id = ?2
                    OR step_id IN (SELECT step_id FROM step_instances WHERE run_id = ?1)
                    OR invocation_id IN (SELECT invocation_id FROM invocations WHERE run_id = ?1))
               AND (state NOT IN ('observed_success', 'observed_failure', 'denied', 'cancelled', 'outcome_unknown')
                    OR (state = 'outcome_unknown' AND disposition IS NULL))
             ORDER BY rowid ASC LIMIT 1",
            params![run_str, worker_str],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((action_id, state)) = pending_action {
        return Err(StoreError::CapacityBlocked(format!(
            "action '{action_id}' dans l'état '{state}' interdit la neutralisation avant démarrage"
        )));
    }
    let other_active: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM replay_workers
            WHERE run_id = ?1 AND replay_worker_id != ?2
              AND state IN ('admitted', 'running', 'checkpointing', 'reconciling')
        )
        OR EXISTS(
            SELECT 1 FROM invocations
            WHERE run_id = ?1
              AND state IN ('admitted', 'running', 'checkpointing', 'reconciling')
        )
        OR EXISTS(
            SELECT 1 FROM invocation_attempts a
            JOIN invocations i ON i.invocation_id = a.invocation_id
            WHERE i.run_id = ?1
              AND a.state IN ('admitted', 'running', 'checkpointing', 'reconciling')
        )
        OR EXISTS(
            SELECT 1 FROM provider_probes
            WHERE source_run_id = ?1
              AND state IN ('admitted', 'running', 'reconciling')
        )",
        params![run_str, worker_str],
        |r| r.get(0),
    )?;
    if other_active {
        return Err(StoreError::CapacityBlocked(
            "autre activité active présente sur le run : neutralisation avant démarrage refusée"
                .to_owned(),
        ));
    }
    Ok(())
}

fn verify_admitted_replay_before_start_conn(
    conn: &Connection,
    cfg: &StoreConfig,
    guard: &BeforeStartGuard,
    kind: BeforeStartKind,
) -> Result<
    (
        DaemonStateRow,
        Result<EventCursor, VerifiedBeforeStartContext>,
    ),
    StoreError,
> {
    let daemon = read_daemon_state_conn(conn)?;
    if daemon.mode != DaemonMode::Ready {
        return Err(StoreError::RecoveryInProgress(
            "neutralisation replay avant démarrage refusée hors mode ready".to_owned(),
        ));
    }
    if guard.expected_fence.as_u64() == 0 {
        return Err(StoreError::StaleFence {
            message: "fence nul interdit pour la neutralisation avant démarrage".to_owned(),
        });
    }
    let run_str = guard.run_id.to_string();
    let run_row: Option<(String, i64, String)> = conn
        .query_row(
            "SELECT r.state, r.revision, m.project_id
             FROM workflow_runs r
             JOIN missions m ON m.mission_id = r.mission_id
             WHERE r.run_id = ?1",
            [&run_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((run_state, run_rev_i64, proj_str)) = run_row else {
        return Err(StoreError::NotFound(format!("run replay {}", guard.run_id)));
    };
    let project_id: ProjectId = proj_str.parse()?;
    ensure_mechanical_scopes_not_frozen_tx(conn, cfg, Some(project_id), guard.run_id)?;

    if let Some(cursor) = find_before_start_idempotent_cursor_conn(conn, &daemon, guard, kind)? {
        return Ok((daemon, Ok(cursor)));
    }

    if run_state != kind.expected_run_state() {
        return Err(invalid(&format!(
            "run '{}' dans l'état '{run_state}' (attendu '{}')",
            guard.run_id,
            kind.expected_run_state()
        )));
    }
    if kind == BeforeStartKind::Pause {
        verify_before_start_pause_block_conn(conn, &run_str)?;
    }
    let actual_run_rev =
        Revision::new(u64::try_from(run_rev_i64).map_err(|_| invalid("révision run négative"))?);
    if actual_run_rev != guard.expected_run_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: actual_run_rev,
            expected_revision: guard.expected_run_revision,
            command_id: None,
        });
    }

    let worker_str = guard.replay_worker_id.to_string();
    let cur_epoch_i64 =
        i64::try_from(daemon.daemon_epoch.as_u64()).map_err(|_| invalid("époque hors bornes"))?;
    let auth_str = daemon.authority_generation.to_string();

    let step_id = verify_before_start_worker_conn(
        conn,
        guard,
        &run_str,
        &worker_str,
        cur_epoch_i64,
        &auth_str,
    )?;
    verify_before_start_res_and_lease_conn(conn, guard, &worker_str, cur_epoch_i64, &auth_str)?;
    verify_before_start_no_blockers_conn(conn, guard.run_id, guard.replay_worker_id)?;

    let (next_run_rev, _, _) = rev_next_i64(guard.expected_run_revision)?;
    let (next_worker_rev, _, _) = rev_next_i64(guard.expected_worker_revision)?;
    Ok((
        daemon,
        Err(VerifiedBeforeStartContext {
            project_id,
            step_id,
            cur_epoch_i64,
            next_run_rev,
            next_worker_rev,
        }),
    ))
}

fn verify_before_start_worker_conn(
    conn: &Connection,
    guard: &BeforeStartGuard,
    run_str: &str,
    worker_str: &str,
    cur_epoch_i64: i64,
    auth_str: &str,
) -> Result<String, StoreError> {
    let worker_row: Option<(String, String, String, i64, String, i64, i64)> = conn
        .query_row(
            "SELECT run_id, step_id, state, daemon_epoch, authority_generation, revision, fence
             FROM replay_workers WHERE replay_worker_id = ?1",
            [worker_str],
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
    let Some((w_run, step_id, w_state, w_epoch, w_auth, w_rev_i64, w_fence_i64)) = worker_row
    else {
        return Err(StoreError::NotFound(format!(
            "worker replay {}",
            guard.replay_worker_id
        )));
    };
    if w_run != run_str {
        return Err(StoreError::StaleFence {
            message: "worker replay n'appartient pas au run ciblé".to_owned(),
        });
    }
    if w_auth != auth_str || w_epoch != cur_epoch_i64 {
        return Err(StoreError::StaleFence {
            message: "époque ou lignée du worker replay différente de l'incarnation courante"
                .to_owned(),
        });
    }
    if w_state != "admitted" {
        return Err(invalid(&format!(
            "worker replay dans l'état '{w_state}' (attendu 'admitted')"
        )));
    }
    if u64::try_from(w_fence_i64).unwrap_or(0) != guard.expected_fence.as_u64() {
        return Err(StoreError::StaleFence {
            message: "fence du worker replay divergent avant démarrage".to_owned(),
        });
    }
    let w_rev =
        Revision::new(u64::try_from(w_rev_i64).map_err(|_| invalid("révision worker négative"))?);
    if w_rev != guard.expected_worker_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: w_rev,
            expected_revision: guard.expected_worker_revision,
            command_id: None,
        });
    }
    Ok(step_id)
}

fn verify_before_start_res_and_lease_conn(
    conn: &Connection,
    guard: &BeforeStartGuard,
    worker_str: &str,
    cur_epoch_i64: i64,
    auth_str: &str,
) -> Result<(), StoreError> {
    let cap_row: Option<(String, String, String, String, i64)> = conn
        .query_row(
            "SELECT owner_type, owner_id, state, authority_generation, daemon_epoch
             FROM capacity_reservations WHERE reservation_id = ?1",
            [guard.reservation_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((c_owner_type, c_owner_id, c_state, c_auth, c_epoch)) = cap_row else {
        return Err(StoreError::StaleFence {
            message: "réservation replay introuvable avant démarrage".to_owned(),
        });
    };
    if c_owner_type != "replay_worker"
        || c_owner_id != worker_str
        || c_state != "held"
        || c_auth != auth_str
        || c_epoch != cur_epoch_i64
    {
        return Err(StoreError::StaleFence {
            message: "réservation de capacité replay non détenue ou propriétaire divergent"
                .to_owned(),
        });
    }

    let lease_row: Option<(String, String, String, i64, i64, String)> = conn
        .query_row(
            "SELECT owner_type, owner_id, state, fence, daemon_epoch, authority_generation
             FROM resource_leases WHERE lease_id = ?1",
            [guard.lease_id.to_string()],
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
    let Some((l_owner_type, l_owner_id, l_state, l_fence_i64, l_epoch, l_auth)) = lease_row else {
        return Err(StoreError::StaleFence {
            message: "bail replay introuvable avant démarrage".to_owned(),
        });
    };
    if l_owner_type != "replay_worker"
        || l_owner_id != worker_str
        || l_state != "held"
        || u64::try_from(l_fence_i64).unwrap_or(0) != guard.expected_fence.as_u64()
        || l_epoch != cur_epoch_i64
        || l_auth != auth_str
    {
        return Err(StoreError::StaleFence {
            message: "bail replay invalide, révoqué, expiré d'époque ou de mauvais fence"
                .to_owned(),
        });
    }
    Ok(())
}

fn tx_release_and_revoke_before_start(
    tx: &Transaction<'_>,
    now: TimestampMs,
    daemon: &DaemonStateRow,
    guard: &BeforeStartGuard,
    cur_epoch_i64: i64,
) -> Result<(), StoreError> {
    tx_release_capacity_reservation_verified(tx, now, guard.reservation_id)?;
    let fence_i64 =
        i64::try_from(guard.expected_fence.as_u64()).map_err(|_| invalid("fence hors bornes"))?;
    let lease_changed = tx.execute(
        "UPDATE resource_leases
         SET state = 'revoked'
         WHERE lease_id = ?1
           AND owner_type = 'replay_worker'
           AND owner_id = ?2
           AND state = 'held'
           AND fence = ?3
           AND daemon_epoch = ?4
           AND authority_generation = ?5",
        params![
            guard.lease_id.to_string(),
            guard.replay_worker_id.to_string(),
            fence_i64,
            cur_epoch_i64,
            daemon.authority_generation.to_string(),
        ],
    )?;
    if lease_changed != 1 {
        return Err(StoreError::StaleFence {
            message: "bail replay modifié concurremment avant révocation".to_owned(),
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Mise à jour atomique commune worker+run avant démarrage pour CancelRun et PauseRun"
)]
fn tx_update_worker_and_run_before_start(
    tx: &Transaction<'_>,
    now: TimestampMs,
    daemon: &DaemonStateRow,
    guard: &BeforeStartGuard,
    ctx: &VerifiedBeforeStartContext,
    kind: BeforeStartKind,
    target_run_state: RunState,
    checkpoint_hash: Option<&str>,
) -> Result<(), StoreError> {
    let (_, cur_worker_i64, next_worker_i64) = rev_next_i64(guard.expected_worker_revision)?;
    let (_, cur_run_i64, next_run_i64) = rev_next_i64(guard.expected_run_revision)?;
    let fence_i64 =
        i64::try_from(guard.expected_fence.as_u64()).map_err(|_| invalid("fence hors bornes"))?;
    let run_str = guard.run_id.to_string();
    let clear_admission_class = i64::from(kind == BeforeStartKind::Cancel);
    let wait_reason_target = (kind == BeforeStartKind::Pause).then_some("waiting_owner");

    let worker_changed = tx.execute(
        "UPDATE replay_workers
         SET state = ?1,
             wait_reason = ?2,
             admission_class = CASE WHEN ?3 = 1 THEN NULL ELSE admission_class END,
             fence = 0,
             checkpoint_hash = COALESCE(?4, checkpoint_hash),
             revision = ?5
         WHERE replay_worker_id = ?6
           AND run_id = ?7
           AND state = 'admitted'
           AND fence = ?8
           AND revision = ?9
           AND daemon_epoch = ?10
           AND authority_generation = ?11",
        params![
            kind.target_worker_state(),
            wait_reason_target,
            clear_admission_class,
            checkpoint_hash,
            next_worker_i64,
            guard.replay_worker_id.to_string(),
            run_str,
            fence_i64,
            cur_worker_i64,
            ctx.cur_epoch_i64,
            daemon.authority_generation.to_string(),
        ],
    )?;
    if worker_changed != 1 {
        return Err(StoreError::StaleFence {
            message: "worker replay modifié concurremment avant transition".to_owned(),
        });
    }

    match kind {
        BeforeStartKind::Cancel => {
            tx.execute(
                "UPDATE step_instances SET state = 'cancelled', revision = revision + 1
                 WHERE run_id = ?1 AND state NOT IN ('succeeded', 'failed', 'cancelled')",
                [&run_str],
            )?;
            tx.execute(
                "UPDATE workflow_timers SET state = 'cancelled', revision = revision + 1
                 WHERE run_id = ?1 AND state = 'armed'",
                [&run_str],
            )?;
        }
        BeforeStartKind::Pause => {
            tx.execute(
                "UPDATE step_instances SET state = 'ready', revision = revision + 1
                 WHERE step_id = ?1 AND run_id = ?2 AND state IN ('running', 'queued')",
                params![ctx.step_id, run_str],
            )?;
        }
    }

    let ended_at_opt = (kind == BeforeStartKind::Cancel).then_some(now.as_i64());
    let run_changed = tx.execute(
        "UPDATE workflow_runs
         SET state = ?1,
             revision = ?2,
             ended_at_ms = CASE WHEN ?3 IS NOT NULL THEN COALESCE(ended_at_ms, ?3) ELSE ended_at_ms END
         WHERE run_id = ?4
           AND state = ?5
           AND revision = ?6",
        params![
            target_run_state.to_string(),
            next_run_i64,
            ended_at_opt,
            run_str,
            kind.expected_run_state(),
            cur_run_i64,
        ],
    )?;
    if run_changed != 1 {
        return Err(StoreError::RevisionConflict {
            current_revision: ctx.next_run_rev,
            expected_revision: guard.expected_run_revision,
            command_id: None,
        });
    }
    Ok(())
}

fn tx_neutralize_admitted_replay_before_start(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    guard: &BeforeStartGuard,
) -> Result<EventCursor, StoreError> {
    let (daemon, status) =
        verify_admitted_replay_before_start_conn(tx, cfg, guard, BeforeStartKind::Cancel)?;
    let ctx = match status {
        Ok(cursor) => return Ok(cursor),
        Err(ctx) => ctx,
    };
    let cancelled = transition_run(RunState::Cancelling, RunEvent::CancellationReconciled)?;
    tx_release_and_revoke_before_start(tx, now, &daemon, guard, ctx.cur_epoch_i64)?;
    tx_update_worker_and_run_before_start(
        tx,
        now,
        &daemon,
        guard,
        &ctx,
        BeforeStartKind::Cancel,
        cancelled,
        None,
    )?;

    append_internal_event(
        tx,
        cfg,
        &daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        guard.run_id.as_uuid(),
        ctx.next_run_rev,
        Some(ctx.project_id),
        "RunTerminated",
        &json!({
            "run_id": guard.run_id,
            "state": "cancelled",
            "ended_at_ms": now,
            "neutralized_before_start": true,
            "worker_id": guard.replay_worker_id,
        }),
    )
}

fn tx_pause_admitted_replay_before_start(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    now: TimestampMs,
    guard: &BeforeStartGuard,
    obs: &ExecutionCheckpointObservation,
    staged: &StagedReplayEvidence,
) -> Result<EventCursor, StoreError> {
    let (daemon, status) =
        verify_admitted_replay_before_start_conn(tx, cfg, guard, BeforeStartKind::Pause)?;
    let ctx = match status {
        Ok(cursor) => {
            tx_release_pin(tx, now, &staged.handle.pin_id)?;
            return Ok(cursor);
        }
        Err(ctx) => ctx,
    };
    let paused = transition_run(
        RunState::Blocked,
        RunEvent::ResolveBlock {
            resolved_guard: None,
            pause_requested: true,
        },
    )?;
    tx_record_replay_checkpoint_evidence(tx, cfg, now, obs, staged)?;
    tx_release_and_revoke_before_start(tx, now, &daemon, guard, ctx.cur_epoch_i64)?;
    let checkpoint_hash_str = staged.hash.to_string();
    tx_update_worker_and_run_before_start(
        tx,
        now,
        &daemon,
        guard,
        &ctx,
        BeforeStartKind::Pause,
        paused,
        Some(checkpoint_hash_str.as_str()),
    )?;

    let _ = append_internal_event(
        tx,
        cfg,
        &daemon,
        now,
        "replay_worker",
        guard.replay_worker_id.as_uuid(),
        ctx.next_worker_rev,
        Some(ctx.project_id),
        "ReplayWorkerCheckpointed",
        &json!({
            "reservation_id": guard.reservation_id,
            "checkpoint_evidence": obs.checkpoint_published,
            "neutralization_evidence": obs.continuation_neutralized,
            "wait_reason": WaitReason::WaitingOwner,
            "neutralized_before_start": true,
        }),
    )?;
    append_internal_event(
        tx,
        cfg,
        &daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        guard.run_id.as_uuid(),
        ctx.next_run_rev,
        Some(ctx.project_id),
        "RunPaused",
        &json!({
            "run_id": guard.run_id,
            "state": "paused",
            "reason": "pause_requested",
            "neutralized_before_start": true,
            "worker_id": guard.replay_worker_id,
        }),
    )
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
        crate::workflow_simulations::cancel_run_children_tx(
            tx,
            cfg,
            &daemon,
            now,
            run_id,
            project,
            "mechanical cancellation reconciled",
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

pub(crate) fn ensure_mechanical_scopes_not_frozen_tx(
    conn: &Connection,
    config: &StoreConfig,
    project_id: Option<ProjectId>,
    run_id: RunId,
) -> Result<(), StoreError> {
    crate::commands::ensure_scope_not_frozen_tx(conn, project_id, None, Some(run_id))?;
    for scope_id in crate::workflow_run_plan::read_mechanical_run_scope_ids(conn, config, run_id)? {
        crate::commands::ensure_scope_not_frozen_tx(
            conn,
            project_id,
            Some(scope_id.as_str()),
            Some(run_id),
        )?;
    }
    Ok(())
}

pub(crate) fn requeue_paused_replay_worker_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
) -> Result<bool, StoreError> {
    Ok(tx_requeue_worker_for_run(tx, cfg, daemon, now, run_id)?.is_some())
}

/// Récupère au démarrage daemon les runs mécaniques figés en `blocked` (intention pause) ou
/// `cancelling` après disparition de l'incarnation précédente sans action non résolue.
///
/// # Errors
/// Retourne [`StoreError`] en cas d'erreur transactionnelle ou de transition invalide.
pub(crate) fn recover_stuck_paused_or_cancelling_runs_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
) -> Result<(), StoreError> {
    let mut stmt = tx.prepare(
        "SELECT DISTINCT r.run_id, v.content_hash
         FROM workflow_runs r
         JOIN workflow_versions v ON v.workflow_version_id = r.workflow_version_id
         JOIN replay_workers w ON w.run_id = r.run_id
         WHERE r.state IN ('blocked', 'cancelling')
           AND r.purpose = 'operational'
           AND w.state IN ('queued', 'admitted', 'running', 'checkpointing', 'reconciling', 'waiting_durable')
         ORDER BY r.rowid ASC",
    )?;
    let candidates = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    for (run_str, def_hash_str) in candidates {
        let Ok(run_id) = run_str.parse::<RunId>() else {
            continue;
        };
        if !is_verified_mechanical_run_conn(tx, cfg, &run_str, &def_hash_str)? {
            continue;
        }
        let _ = tx_recover_stuck_non_running_mechanical(tx, cfg, daemon, now, run_id)?;
    }
    Ok(())
}

fn has_unresolved_actions_for_run_tx(
    tx: &Transaction<'_>,
    run_id: RunId,
) -> Result<Option<ActionId>, StoreError> {
    let action_str = tx
        .query_row(
            "SELECT action_id FROM actions
             WHERE run_id = ?1
               AND state IN ('dispatching', 'in_flight', 'cancel_requested', 'outcome_unknown')
               AND disposition IS NULL
             ORDER BY rowid ASC LIMIT 1",
            [run_id.to_string()],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    Ok(action_str.map(|s| s.parse::<ActionId>()).transpose()?)
}

fn release_replay_worker_resources_tx(
    tx: &Transaction<'_>,
    now: TimestampMs,
    worker_id: ReplayWorkerId,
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
    Ok(())
}

struct StuckReplayWorkerMeta {
    run_id: RunId,
    run_rev: i64,
    project: ProjectId,
    worker_id: ReplayWorkerId,
    step_id: String,
    worker_epoch: i64,
    worker_rev: i64,
    worker_state: String,
    cur_epoch: i64,
}

fn tx_finalize_stuck_cancelling_mechanical(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    meta: &StuckReplayWorkerMeta,
) -> Result<(), StoreError> {
    let run_str = meta.run_id.to_string();
    let worker_str = meta.worker_id.to_string();
    release_replay_worker_resources_tx(tx, now, meta.worker_id)?;
    let cancelled = transition_run(RunState::Cancelling, RunEvent::CancellationReconciled)?;
    let next_run_rev = Revision::new(u64::try_from(meta.run_rev).unwrap_or(0).saturating_add(1));
    let next_worker_rev = Revision::new(
        u64::try_from(meta.worker_rev)
            .unwrap_or(0)
            .saturating_add(1),
    );
    tx.execute(
        "UPDATE replay_workers
         SET state = 'ended', wait_reason = NULL, admission_class = NULL,
             fence = 0, revision = ?1
         WHERE replay_worker_id = ?2
           AND state NOT IN ('ended', 'failed', 'fenced')",
        params![
            i64::try_from(next_worker_rev.as_u64()).unwrap_or(i64::MAX),
            worker_str
        ],
    )?;
    tx.execute(
        "UPDATE step_instances SET state = 'cancelled', revision = revision + 1
         WHERE run_id = ?1 AND state NOT IN ('succeeded', 'failed', 'cancelled')",
        [&run_str],
    )?;
    tx.execute(
        "UPDATE workflow_timers SET state = 'cancelled', revision = revision + 1
         WHERE run_id = ?1 AND state = 'armed'",
        [&run_str],
    )?;
    tx.execute(
        "UPDATE workflow_runs
         SET state = ?1, revision = ?2, ended_at_ms = COALESCE(ended_at_ms, ?3)
         WHERE run_id = ?4",
        params![
            cancelled.to_string(),
            i64::try_from(next_run_rev.as_u64()).unwrap_or(i64::MAX),
            now.as_i64(),
            run_str,
        ],
    )?;
    let _ = append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        meta.run_id.as_uuid(),
        next_run_rev,
        Some(meta.project),
        "RunTerminated",
        &json!({
            "run_id": meta.run_id,
            "state": "cancelled",
            "ended_at_ms": now,
            "recovered_across_epoch": true,
        }),
    )?;
    Ok(())
}

fn tx_finalize_stuck_paused_mechanical(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    meta: &StuckReplayWorkerMeta,
) -> Result<(), StoreError> {
    let run_str = meta.run_id.to_string();
    let worker_str = meta.worker_id.to_string();
    release_replay_worker_resources_tx(tx, now, meta.worker_id)?;
    let paused = transition_run(
        RunState::Blocked,
        RunEvent::ResolveBlock {
            resolved_guard: None,
            pause_requested: true,
        },
    )?;
    let next_run_rev = Revision::new(u64::try_from(meta.run_rev).unwrap_or(0).saturating_add(1));
    let next_worker_rev = Revision::new(
        u64::try_from(meta.worker_rev)
            .unwrap_or(0)
            .saturating_add(1),
    );
    // Conserver `daemon_epoch` si le worker vient d'une incarnation précédente afin que
    // `tx_requeue_worker_for_run` passe par `tx_requeue_stale_replay_worker` au ResumeRun.
    let target_worker_state = if meta.worker_epoch < meta.cur_epoch {
        "waiting_durable"
    } else {
        meta.worker_state.as_str()
    };
    tx.execute(
        "UPDATE replay_workers
         SET state = ?1,
             wait_reason = CASE WHEN ?1 = 'waiting_durable' THEN 'waiting_owner' ELSE wait_reason END,
             fence = 0,
             revision = ?2
         WHERE replay_worker_id = ?3",
        params![
            target_worker_state,
            i64::try_from(next_worker_rev.as_u64()).unwrap_or(i64::MAX),
            worker_str,
        ],
    )?;
    tx.execute(
        "UPDATE step_instances SET state = 'ready', revision = revision + 1
         WHERE step_id = ?1 AND state IN ('running', 'queued')",
        [&meta.step_id],
    )?;
    tx.execute(
        "UPDATE workflow_runs SET state = ?1, revision = ?2 WHERE run_id = ?3",
        params![
            paused.to_string(),
            i64::try_from(next_run_rev.as_u64()).unwrap_or(i64::MAX),
            run_str,
        ],
    )?;
    let _ = append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        meta.run_id.as_uuid(),
        next_run_rev,
        Some(meta.project),
        "RunPaused",
        &json!({
            "run_id": meta.run_id,
            "state": "paused",
            "reason": "pause_requested",
            "recovered_across_epoch": true,
        }),
    )?;
    Ok(())
}

fn tx_unblock_resolved_unknown_mechanical(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    meta: &StuckReplayWorkerMeta,
    blocker_id_str: &str,
) -> Result<Option<ReplayWorkerId>, StoreError> {
    let still_unresolved: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM actions
            WHERE action_id = ?1
              AND state IN ('dispatching', 'in_flight', 'cancel_requested', 'outcome_unknown')
              AND disposition IS NULL
        )",
        [blocker_id_str],
        |r| r.get(0),
    )?;
    if still_unresolved {
        return Ok(None);
    }
    let running = transition_run(
        RunState::Blocked,
        RunEvent::ResolveBlock {
            resolved_guard: None,
            pause_requested: false,
        },
    )?;
    let next_run_rev = Revision::new(u64::try_from(meta.run_rev).unwrap_or(0).saturating_add(1));
    tx.execute(
        "UPDATE workflow_runs SET state = ?1, revision = ?2 WHERE run_id = ?3",
        params![
            running.to_string(),
            i64::try_from(next_run_rev.as_u64()).unwrap_or(i64::MAX),
            meta.run_id.to_string(),
        ],
    )?;
    let _ = append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        meta.run_id.as_uuid(),
        next_run_rev,
        Some(meta.project),
        "EffectOutcomeResolved",
        &json!({
            "action_id": blocker_id_str,
            "resolution_kind": "cross_run_blocker_cleared",
            "remaining_unresolved_actions": 0,
            "new_run_state": "running",
        }),
    )?;
    tx_requeue_worker_for_run(tx, cfg, daemon, now, meta.run_id)
}

fn tx_recover_stuck_non_running_mechanical(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
) -> Result<Option<ReplayWorkerId>, StoreError> {
    let run_str = run_id.to_string();
    let run_meta: Option<(String, i64, String)> = tx
        .query_row(
            "SELECT r.state, r.revision, m.project_id
             FROM workflow_runs r
             JOIN missions m ON m.mission_id = r.mission_id
             WHERE r.run_id = ?1",
            [&run_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((run_state, run_rev, proj_str)) = run_meta else {
        return Ok(None);
    };
    if !matches!(run_state.as_str(), "blocked" | "cancelling") {
        return Ok(None);
    }
    if has_unresolved_actions_for_run_tx(tx, run_id)?.is_some() {
        return Ok(None);
    }

    let worker: Option<(String, String, i64, i64, String)> = tx
        .query_row(
            "SELECT replay_worker_id, step_id, daemon_epoch, revision, state
             FROM replay_workers WHERE run_id = ?1 ORDER BY rowid DESC LIMIT 1",
            [&run_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((worker_str, step_id, worker_epoch, worker_rev, worker_state)) = worker else {
        return Ok(None);
    };
    let worker_id: ReplayWorkerId = worker_str.parse()?;
    let cur_epoch = i64::try_from(daemon.daemon_epoch.as_u64()).unwrap_or(i64::MAX);
    let worker_dead_or_idle = worker_epoch < cur_epoch
        || matches!(
            worker_state.as_str(),
            "queued" | "waiting_durable" | "reconciling" | "ended" | "failed" | "fenced"
        );
    if !worker_dead_or_idle {
        return Ok(None);
    }

    let meta = StuckReplayWorkerMeta {
        run_id,
        run_rev,
        project: proj_str.parse()?,
        worker_id,
        step_id,
        worker_epoch,
        worker_rev,
        worker_state,
        cur_epoch,
    };
    if run_state == "cancelling" {
        tx_finalize_stuck_cancelling_mechanical(tx, cfg, daemon, now, &meta)?;
        return Ok(None);
    }

    let blocked_code: Option<(Option<String>, Option<i64>)> = tx
        .query_row(
            "SELECT json_extract(payload_json, '$.code'),
                    json_extract(payload_json, '$.has_active_activities')
             FROM events
             WHERE aggregate_type = 'workflow_run'
               AND aggregate_id = ?1
               AND event_type = 'RunBlocked'
             ORDER BY sequence DESC LIMIT 1",
            [&run_str],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((code_opt, has_active_flag)) = blocked_code else {
        return Ok(None);
    };

    if code_opt.is_none() || has_active_flag == Some(1) {
        tx_finalize_stuck_paused_mechanical(tx, cfg, daemon, now, &meta)?;
        return Ok(None);
    }

    if let Some(blocker_id_str) = code_opt
        .as_deref()
        .and_then(|c| c.strip_prefix("ACTION_OUTCOME_UNKNOWN:"))
    {
        return tx_unblock_resolved_unknown_mechanical(tx, cfg, daemon, now, &meta, blocker_id_str);
    }

    Ok(None)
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
    let run_row: Option<(String, String)> = tx
        .query_row(
            "SELECT r.state, m.project_id
             FROM workflow_runs r
             JOIN missions m ON m.mission_id = r.mission_id
             WHERE r.run_id = ?1",
            [run_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((run_state, proj_str)) = run_row else {
        return Err(StoreError::NotFound(format!("run {run_id}")));
    };
    if matches!(run_state.as_str(), "blocked" | "cancelling") {
        return tx_recover_stuck_non_running_mechanical(tx, cfg, &daemon, now, run_id);
    }
    if run_state != "running" {
        return Ok(None);
    }
    let project_id: ProjectId = proj_str.parse()?;
    match ensure_mechanical_scopes_not_frozen_tx(tx, cfg, Some(project_id), run_id) {
        Ok(()) => {}
        Err(StoreError::RecoveryInProgress(_)) => return Ok(None),
        Err(err) => return Err(err),
    }
    if let Some(action_id) = has_unresolved_actions_for_run_tx(tx, run_id)? {
        return Err(StoreError::ActionOutcomeUnknown {
            action_id,
            detail: "effet non résolu : reprise replay bloquée".to_owned(),
        });
    }

    tx_requeue_worker_for_run(tx, cfg, &daemon, now, run_id)
}

fn tx_requeue_worker_for_run(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
) -> Result<Option<ReplayWorkerId>, StoreError> {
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
        tx.execute(
            "UPDATE step_instances SET state = 'ready', revision = revision + 1
             WHERE step_id = ?1 AND state IN ('running', 'queued')",
            [&step_str],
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
            daemon,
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
         WHERE step_id = ?1 AND state IN ('running', 'queued')",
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
    reason = "Émission de l'événement terminal du run mécanique selon GuardTruth"
)]
fn append_replay_run_completion_event_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
    project: ProjectId,
    next_run_rev: Revision,
    target_run_state: RunState,
    row: &ReplayRunWorkerRow,
    done: GuardTruth,
    detail: Option<&str>,
    stopped_loops_audit: &[Value],
    body_results: Option<&serde_json::Map<String, Value>>,
) -> Result<EventCursor, StoreError> {
    let (event_type, mut payload) = match done {
        GuardTruth::True => (
            "RunTerminated",
            json!({
                "run_id": run_id,
                "workflow_version_id": row.wf_ver_id,
                "definition_hash": row.def_hash,
                "effective_bundle_hash": row.bundle_hash,
                "definition_node_id": row.node_id,
                "state": target_run_state.to_string(),
                "ended_at_ms": now,
                "model_dispatch_count": 0,
            }),
        ),
        GuardTruth::False => (
            "RunTerminated",
            json!({
                "run_id": run_id,
                "workflow_version_id": row.wf_ver_id,
                "definition_hash": row.def_hash,
                "effective_bundle_hash": row.bundle_hash,
                "definition_node_id": row.node_id,
                "state": target_run_state.to_string(),
                "code": "DONE_NOT_MET",
                "reason": "DONE_NOT_MET",
                "message": detail.unwrap_or("condition finale success_when non satisfaite"),
                "ended_at_ms": now,
                "model_dispatch_count": 0,
            }),
        ),
        GuardTruth::Unknown => (
            "RunBlocked",
            json!({
                "run_id": run_id,
                "workflow_version_id": row.wf_ver_id,
                "definition_hash": row.def_hash,
                "effective_bundle_hash": row.bundle_hash,
                "definition_node_id": row.node_id,
                "state": target_run_state.to_string(),
                "code": "GUARD_UNKNOWN",
                "reason": "GUARD_UNKNOWN",
                "message": detail.unwrap_or("condition finale success_when indéterminée"),
            }),
        ),
    };
    if let Some(obj) = payload.as_object_mut() {
        if !stopped_loops_audit.is_empty() {
            let _ = obj.insert(
                "stopped_loops".to_owned(),
                Value::Array(stopped_loops_audit.to_vec()),
            );
        }
        if done == GuardTruth::Unknown
            && let Some(results) = body_results
        {
            let _ = obj.insert("body_results".to_owned(), Value::Object(results.clone()));
        }
    }
    append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        run_id.as_uuid(),
        next_run_rev,
        Some(project),
        event_type,
        &payload,
    )
}

fn prune_virgin_for_each_cursors_tx(
    tx: &Transaction<'_>,
    run_str: &str,
    step_id: &str,
    options: &CompleteMechanicalReplayOptions,
    stopped_loops: &BTreeMap<String, StoppedForEachLoop>,
) -> Result<(), StoreError> {
    if let Some(visited) = options.visited_loops.as_deref() {
        let mut stmt = tx.prepare(
            "SELECT loop_id FROM for_each_cursors
             WHERE step_id=?1 AND run_id=?2
               AND next_index=0 AND batch_start=0 AND phase='body'
               AND item_results_ref IS NULL AND revision=1",
        )?;
        let virgin_loops: Vec<String> = stmt
            .query_map(params![step_id, run_str], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        for loop_id in virgin_loops {
            if !visited.iter().any(|v| v == &loop_id) && !stopped_loops.contains_key(&loop_id) {
                tx.execute(
                    "DELETE FROM for_each_cursors WHERE step_id=?1 AND loop_id=?2 AND run_id=?3",
                    params![step_id, loop_id, run_str],
                )?;
            }
        }
    } else if options.skipped_loop {
        // Seule la boucle préarmée, jamais visitée, non arrêtée et sans progression, peut être écartée.
        let mut stmt = tx.prepare(
            "SELECT loop_id FROM for_each_cursors
             WHERE step_id=?1 AND run_id=?2
               AND item_count>0 AND next_index=0 AND batch_start=0 AND phase='body'
               AND item_results_ref IS NULL AND revision=1",
        )?;
        let virgin_loops: Vec<String> = stmt
            .query_map(params![step_id, run_str], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        for loop_id in virgin_loops {
            if !stopped_loops.contains_key(&loop_id) {
                tx.execute(
                    "DELETE FROM for_each_cursors WHERE step_id=?1 AND loop_id=?2 AND run_id=?3",
                    params![step_id, loop_id, run_str],
                )?;
            }
        }
    }
    Ok(())
}

fn collect_effective_stopped_loops_tx(
    tx: &Transaction<'_>,
    run_str: &str,
    explicit: &[StoppedForEachLoop],
) -> Result<BTreeMap<String, StoppedForEachLoop>, StoreError> {
    let committed_joins = read_committed_parallel_joins_conn(tx, run_str)?;
    let mut effective = BTreeMap::new();
    for join in committed_joins.values() {
        for stopped in &join.stopped_loops {
            let _ = effective.insert(stopped.loop_id.clone(), stopped.clone());
        }
    }
    for stopped in explicit {
        let _ = effective.insert(stopped.loop_id.clone(), stopped.clone());
    }
    Ok(effective)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Clôture atomique du corps mécanique selon GuardTruth avec libération de bail/capacité"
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
    options: &CompleteMechanicalReplayOptions,
) -> Result<EventCursor, StoreError> {
    require_live_replay(tx, run_id, now)?;
    let row = load_replay_run_worker_row_tx(tx, run_id, replay_worker_id)?;
    let run_str = run_id.to_string();
    let worker_str = replay_worker_id.to_string();
    let cur_run_state = parse_run_state(&row.run_state)?;
    let done = options.done;
    let target_run_state = transition_run(cur_run_state, RunEvent::BodyClosed { done })?;
    let effective_stopped_loops =
        collect_effective_stopped_loops_tx(tx, &run_str, &options.stopped_loops)?;
    prune_virgin_for_each_cursors_tx(
        tx,
        &run_str,
        &row.step_id,
        options,
        &effective_stopped_loops,
    )?;
    let stopped_loops_audit = tx_verify_complete_replay_preconditions(
        tx,
        &run_str,
        &row.step_id,
        &effective_stopped_loops,
    )?;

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
        "UPDATE step_instances SET state = 'succeeded', revision = revision + 1
         WHERE run_id = ?1 AND (step_id = ?2 OR state = 'running')",
        params![run_str, row.step_id],
    )?;
    let next_run_rev = Revision::new(u64::try_from(row.run_rev).unwrap_or(0).saturating_add(1));
    let terminal = target_run_state.is_terminal();
    let ended_at = terminal.then_some(now.as_i64());
    tx.execute(
        "UPDATE workflow_runs SET state = ?1, revision = ?2, ended_at_ms = COALESCE(?3, ended_at_ms) WHERE run_id = ?4",
        params![
            target_run_state.to_string(),
            i64::try_from(next_run_rev.as_u64()).unwrap_or(i64::MAX),
            ended_at,
            run_str,
        ],
    )?;
    tx.execute(
        "UPDATE workflow_timers SET state = 'cancelled', revision = revision + 1
         WHERE run_id = ?1 AND state = 'armed'
           AND (step_id = ?2 OR (?3 AND timer_kind = 'run_deadline' AND step_id IS NULL))",
        params![run_str, row.step_id, terminal],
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
    append_replay_run_completion_event_tx(
        tx,
        cfg,
        daemon,
        now,
        run_id,
        project,
        next_run_rev,
        target_run_state,
        &row,
        done,
        options.detail.as_deref(),
        &stopped_loops_audit,
        options.body_results.as_ref(),
    )
}

fn read_action_latest_cursor_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    action_id: ActionId,
) -> Result<EventCursor, StoreError> {
    let seq_opt: Option<i64> = tx
        .query_row(
            "SELECT MAX(sequence) FROM events
             WHERE stream_id = ?1 AND aggregate_type = 'action' AND aggregate_id = ?2",
            params![daemon.stream_id.to_string(), action_id.to_string()],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let seq = match seq_opt {
        Some(v) => u64::try_from(v).unwrap_or(0),
        None => u64::try_from(tx.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
            [daemon.stream_id.to_string()],
            |r| r.get::<_, i64>(0),
        )?)
        .unwrap_or(0),
    };
    Ok(EventCursor::new(daemon.stream_id, Sequence::new(seq)))
}

fn tx_promote_open_run_actions_to_unknown(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    row: &ReplayRunWorkerRow,
) -> Result<Option<ActionId>, StoreError> {
    let run_str = row.run_id.to_string();
    let mut stmt = tx.prepare(
        "SELECT action_id, state
         FROM actions
         WHERE run_id = ?1 AND replay_worker_id = ?2
           AND state IN ('dispatching', 'in_flight', 'cancel_requested', 'outcome_unknown')
           AND disposition IS NULL
         ORDER BY rowid ASC",
    )?;
    let open_rows: Vec<(String, String)> = stmt
        .query_map(params![run_str, row.replay_worker_id.to_string()], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let Some((first_id_str, _)) = open_rows.first() else {
        return Ok(None);
    };
    let first_action_id: ActionId = first_id_str.parse()?;

    let worker_fence: i64 = tx.query_row(
        "SELECT fence FROM replay_workers WHERE replay_worker_id = ?1",
        [row.replay_worker_id.to_string()],
        |r| r.get(0),
    )?;
    let fence = Fence::new(u64::try_from(worker_fence).unwrap_or(0));

    for (act_id_str, st) in open_rows {
        if matches!(
            st.as_str(),
            "dispatching" | "in_flight" | "cancel_requested"
        ) {
            let act_id: ActionId = act_id_str.parse()?;
            let _ = tx_mark_replay_action_finished(
                tx,
                cfg,
                daemon,
                now,
                act_id,
                row.replay_worker_id,
                fence,
                "outcome_unknown",
                None,
            )?;
        }
    }
    Ok(Some(first_action_id))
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
    let _ = tx_promote_open_run_actions_to_unknown(tx, cfg, daemon, now, row)?;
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
        let cap_changed = tx.execute(
            "UPDATE capacity_reservations SET state = 'reconciling' WHERE reservation_id = ?1 AND state = 'held'",
            [res_id.to_string()],
        )?;
        let lease_changed = tx.execute(
            "UPDATE resource_leases SET state = 'reconciling' WHERE lease_id = ?1 AND state = 'held'",
            [lease_id.to_string()],
        )?;
        if cap_changed != 1 || lease_changed != 1 {
            return Err(StoreError::StaleFence {
                message: "réservation ou bail replay déjà libéré lors du blocage".to_owned(),
            });
        }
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
    // REQ-AUTO-011 / Q15 : interdiction absolue de terminer en failed ni de libérer
    // la place tant qu'une action du run reste ouverte ou outcome_unknown sans disposition.
    if let Some(open_action_id) = tx_promote_open_run_actions_to_unknown(tx, cfg, daemon, now, row)?
    {
        tracing::warn!(
            run_id = %row.run_id,
            action_id = %open_action_id,
            original_code = code,
            "refus de clôture failed sur run contenant une action ouverte : bascule vers blocked + outcome_unknown"
        );
        return tx_block_replay_on_unknown(
            tx,
            cfg,
            daemon,
            now,
            row,
            reservation_lease,
            &format!("ACTION_OUTCOME_UNKNOWN:{open_action_id}"),
            message,
        );
    }
    let cur_state = parse_run_state(&row.run_state)?;
    let fail_event = if matches!(
        code,
        "BUDGET_EXHAUSTED" | "WORKFLOW_ACTIVATION_BUDGET_EXHAUSTED"
    ) {
        RunEvent::BudgetExhausted {
            activities_closed: true,
        }
    } else {
        RunEvent::UnhandledFailure {
            activities_closed: true,
        }
    };
    let failed = transition_run(cur_state, fail_event)?;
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
        "UPDATE step_instances SET state = 'failed', revision = revision + 1
         WHERE run_id = ?1 AND (step_id = ?2 OR state = 'running')",
        params![run_str, row.step_id],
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
        tx_release_lease(tx, lease_id)?;
        tx_release_capacity_reservation_verified(tx, now, res_id)?;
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
            "step_id": row.step_id,
            "replay_worker_id": row.replay_worker_id,
            "fence": reservation_lease.map(|(_, _, fence)| fence),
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
}

fn find_current_replay_eligibility_conn(
    conn: &Connection,
    replay_worker_id: ReplayWorkerId,
    snap: &EligibleWorkerSnapshot,
    now: TimestampMs,
) -> Result<Option<(Uuid, Sha256Digest)>, StoreError> {
    let source_rev_i64: i64 = conn.query_row(
        "SELECT revision FROM admission_source_clock WHERE singleton = 1",
        [],
        |r| r.get(0),
    )?;
    let source_rev = Revision::new(u64::try_from(source_rev_i64).unwrap_or(0));
    let binding = format!(
        "execution-eligibility:v1:replay_worker:{replay_worker_id}:{}:{}:{}:{source_rev}",
        snap.worker_revision, snap.authority_generation, snap.daemon_epoch
    );
    let row: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT e.evidence_id, e.object_hash, a.valid_until_ms
             FROM evidence e
             JOIN admission_eligibility_observations a USING(evidence_id)
             JOIN object_references r
               ON r.owner_kind = 'evidence'
              AND r.owner_id = e.evidence_id
              AND r.object_hash = e.object_hash
              AND r.state = 'live'
             WHERE e.snapshot_ref = ?1
             ORDER BY a.observation_seq DESC
             LIMIT 1",
            [binding],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((ev_str, hash_str, _)) = row.filter(|(_, _, u)| *u > now.as_i64()) else {
        return Ok(None);
    };
    let ev_id = ev_str
        .parse()
        .map_err(|_| invalid("evidence_id replay existant invalide"))?;
    let hash = parse_hash(&hash_str)?;
    Ok(Some((ev_id, hash)))
}

fn read_eligible_worker_snapshot(
    conn: &Connection,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    replay_worker_id: ReplayWorkerId,
) -> Result<Option<EligibleWorkerSnapshot>, StoreError> {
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
    match ensure_mechanical_scopes_not_frozen_tx(conn, cfg, Some(project), run_id) {
        Ok(()) => {}
        Err(StoreError::RecoveryInProgress(_)) => return Ok(None),
        Err(err) => return Err(err),
    }
    match crate::policies_secrets::ensure_subject_not_blocked_tx(
        conn,
        SubjectKind::Workflow,
        &run_id_str,
        Some(project),
    ) {
        Ok(()) => {}
        Err(StoreError::CapabilityDenied { .. }) => return Ok(None),
        Err(err) => return Err(err),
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
    }))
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
    let cursors = read_for_each_cursors_conn(conn, worker.step_id)?;
    let cursor = cursors.first().cloned();
    let admitted_facts = read_admitted_facts_conn(conn, &run_str)?;
    let committed_parallel_joins = read_committed_parallel_joins_conn(conn, &run_str)?;
    let active_reservation = read_active_reservation_conn(conn, worker.replay_worker_id)?;
    let actions = read_replay_actions_conn(conn, &run_str)?;

    Ok(MechanicalReplayState {
        run_id,
        project_id: header.project_id,
        mission_id: header.mission_id,
        workflow_version_id: header.workflow_version_id,
        definition_hash: header.definition_hash,
        run_state: header.run_state,
        run_revision: header.run_revision,
        step_activations_used: header.step_activations_used,
        max_step_activations: header.max_step_activations,
        workflow_json: header.workflow_json,
        pinned_inputs: header.pinned_inputs,
        admitted_facts,
        automation,
        step_id: worker.step_id,
        definition_node_id,
        step_state,
        step_revision,
        cursor,
        cursors,
        worker,
        active_reservation,
        actions,
        committed_parallel_joins,
    })
}

struct ReplayRunHeader {
    project_id: ProjectId,
    mission_id: String,
    workflow_version_id: String,
    definition_hash: Sha256Digest,
    run_state: String,
    run_revision: Revision,
    step_activations_used: u64,
    max_step_activations: u64,
    workflow_json: Value,
    pinned_inputs: Option<serde_json::Map<String, Value>>,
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
        bundle_hash_str,
        run_state,
        run_rev,
        used_acts,
        max_acts,
    ): (
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        i64,
        i64,
    ) = conn
        .query_row(
            "SELECT m.project_id, r.mission_id, r.workflow_version_id, v.content_hash,
                    r.effective_bundle_hash, r.state, r.revision, r.step_activations_used,
                    r.max_step_activations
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
                    r.get(8)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(format!("run {run_id}")))?;
    let def_hash = parse_hash(&def_hash_str)?;
    let def_bytes = read_verified_object_bytes_conn(conn, cfg, def_hash)?;
    let bundle_hash = parse_hash(&bundle_hash_str)?;
    let bytes = read_verified_object_bytes_conn(conn, cfg, bundle_hash)?;
    let bundle: Value = serde_json::from_slice(&bytes).map_err(|_| {
        StoreError::StorageCorrupt("JSON du manifeste de replay invalide".to_owned())
    })?;
    let bundle = bundle
        .as_object()
        .ok_or_else(|| StoreError::StorageCorrupt("manifeste de replay non objet".to_owned()))?;
    let pinned_inputs = match bundle.get("inputs") {
        Some(Value::Object(inputs)) => Some(inputs.clone()),
        Some(Value::Null) | None => None,
        _ => {
            return Err(StoreError::StorageCorrupt(
                "entrées du manifeste de replay non objet".to_owned(),
            ));
        }
    };
    Ok(ReplayRunHeader {
        project_id: proj_str.parse()?,
        mission_id,
        workflow_version_id,
        definition_hash: def_hash,
        run_state,
        run_revision: Revision::new(u64::try_from(run_rev).unwrap_or(0)),
        step_activations_used: u64::try_from(used_acts).unwrap_or(0),
        max_step_activations: u64::try_from(max_acts).unwrap_or(0),
        workflow_json: serde_json::from_slice(&def_bytes)?,
        pinned_inputs,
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

fn read_for_each_cursors_conn(
    conn: &Connection,
    step_id: StepId,
) -> Result<Vec<ForEachCursorProjection>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT step_id, loop_id, data_digest, data_revision_ref, item_count, next_index,
                batch_start, phase, item_results_ref, revision
         FROM for_each_cursors WHERE step_id = ?1 ORDER BY rowid ASC",
    )?;
    let rows = stmt
        .query_map([step_id.to_string()], |r| {
            Ok(ForEachCursorProjection {
                step_id: r.get(0)?,
                loop_id: r.get(1)?,
                data_digest: r.get(2)?,
                data_revision_ref: r.get(3)?,
                item_count: r.get(4)?,
                next_index: r.get(5)?,
                batch_start: r.get(6)?,
                phase: r.get(7)?,
                item_results_ref: r.get(8)?,
                revision: r.get(9)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn merge_fact_fields(
    aggregate: &mut serde_json::Map<String, Value>,
    additions: &serde_json::Map<String, Value>,
) {
    for (field, value) in additions {
        if let (Some(Value::Object(nested)), Value::Object(delta)) =
            (aggregate.get_mut(field), value)
        {
            merge_fact_fields(nested, delta);
        } else {
            let _ = aggregate.insert(field.clone(), value.clone());
        }
    }
}

fn tx_record_mechanical_block_activation(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    req: &RecordMechanicalBlockActivationRequest,
) -> Result<RecordMechanicalBlockActivationOutcome, StoreError> {
    if req.definition_node_id.trim().is_empty() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "Une identité de bloc de contrôle ne peut être vide".to_owned(),
        });
    }
    if req.step_attempt < 1 {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "step_attempt doit être supérieur ou égal à 1".to_owned(),
        });
    }
    let run_str = req.run_id.to_string();
    let worker_str = req.replay_worker_id.to_string();
    let (run_state, used, max_acts, worker_state, worker_fence): (String, i64, i64, String, i64) =
        tx.query_row(
            "SELECT r.state, r.step_activations_used, r.max_step_activations, w.state, w.fence
             FROM workflow_runs r
             JOIN replay_workers w ON w.run_id = r.run_id
             WHERE r.run_id = ?1 AND w.replay_worker_id = ?2",
            params![run_str, worker_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound("worker/run de replay introuvable".to_owned()))?;

    if run_state != "running" || worker_state != "running" {
        return Err(invalid(
            "run ou worker replay non running pour activation de bloc",
        ));
    }
    if u64::try_from(worker_fence).unwrap_or(0) != req.fence.as_u64() {
        return Err(StoreError::StaleFence {
            message: "fence du worker replay obsolète".to_owned(),
        });
    }

    let vector_json = serde_json::to_string(&req.iteration_vector)?;
    let attempt_i64 = i64::from(req.step_attempt);
    if let Some(existing_id) = tx
        .query_row(
            "SELECT step_id FROM step_instances
             WHERE run_id = ?1 AND definition_node_id = ?2
               AND iteration_vector = ?3 AND step_attempt = ?4",
            params![run_str, req.definition_node_id, vector_json, attempt_i64],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        return Ok(RecordMechanicalBlockActivationOutcome::AlreadyRecorded {
            step_id: existing_id.parse()?,
            activations_used: u64::try_from(used).unwrap_or(0),
        });
    }

    if used >= max_acts {
        return Err(StoreError::WorkflowActivationBudgetExhausted);
    }

    let step_id = StepId::from_uuid(cfg.id_generator.new_uuid());
    tx.execute(
        "INSERT INTO step_instances
         (step_id, run_id, iteration_id, definition_node_id, iteration_vector, step_attempt, state, revision)
         VALUES (?1, ?2, NULL, ?3, ?4, ?5, 'running', 1)",
        params![
            step_id.to_string(),
            run_str,
            req.definition_node_id,
            vector_json,
            attempt_i64,
        ],
    )?;
    tx.execute(
        "UPDATE workflow_runs
         SET step_activations_used = step_activations_used + 1
         WHERE run_id = ?1",
        [&run_str],
    )?;
    Ok(RecordMechanicalBlockActivationOutcome::Recorded {
        step_id,
        activations_used: u64::try_from(used.saturating_add(1)).unwrap_or(u64::MAX),
    })
}

fn tx_record_mechanical_parallel_join_committed(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
    replay_worker_id: ReplayWorkerId,
    decision: &CommittedParallelJoin,
) -> Result<bool, StoreError> {
    if decision.join_activation_key.trim().is_empty() || decision.node_id.trim().is_empty() {
        return Err(invalid(
            "clé d'activation ou nœud de jointure parallel vide",
        ));
    }
    require_live_replay(tx, run_id, now)?;
    let row = load_replay_run_worker_row_tx(tx, run_id, replay_worker_id)?;
    let run_str = run_id.to_string();
    let already_recorded: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM events
            WHERE aggregate_type = 'workflow_run'
              AND aggregate_id = ?1
              AND event_type = 'ParallelJoinCommitted'
              AND payload_state = 'full'
              AND json_extract(payload_json, '$.join_activation_key') = ?2
        )",
        params![run_str, decision.join_activation_key],
        |r| r.get(0),
    )?;
    if already_recorded {
        return Ok(false);
    }
    let project: ProjectId = row.proj_str.parse()?;
    let run_rev = Revision::new(u64::try_from(row.run_rev).unwrap_or(1).max(1));
    let payload = serde_json::to_value(decision)?;
    let _ = append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        run_id.as_uuid(),
        run_rev,
        Some(project),
        "ParallelJoinCommitted",
        &payload,
    )?;
    Ok(true)
}

fn read_committed_parallel_joins_conn(
    conn: &Connection,
    run_str: &str,
) -> Result<BTreeMap<String, CommittedParallelJoin>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT payload_json FROM events
         WHERE aggregate_type = 'workflow_run' AND aggregate_id = ?1
           AND event_type = 'ParallelJoinCommitted' AND payload_state = 'full'
         ORDER BY sequence ASC",
    )?;
    let mut joins = BTreeMap::new();
    let payloads = stmt
        .query_map([run_str], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for raw in payloads {
        if let Ok(decision) = serde_json::from_str::<CommittedParallelJoin>(&raw) {
            let _ = joins
                .entry(decision.join_activation_key.clone())
                .or_insert(decision);
        }
    }
    Ok(joins)
}

fn read_admitted_facts_conn(
    conn: &Connection,
    run_str: &str,
) -> Result<serde_json::Map<String, Value>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT payload_json FROM events
         WHERE aggregate_type = 'workflow_run' AND aggregate_id = ?1
           AND event_type = 'RunEvidenceResolved'
         ORDER BY sequence ASC",
    )?;
    let mut merged = serde_json::Map::new();
    let payloads = stmt
        .query_map([run_str], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for raw in payloads {
        if let Ok(val) = serde_json::from_str::<Value>(&raw)
            && let Some(facts) = val.get("admitted_facts").and_then(Value::as_object)
        {
            merge_fact_fields(&mut merged, facts);
        }
    }
    Ok(merged)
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
                outputs: read_replay_action_outputs_conn(conn, &aid)?,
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
    stopped_loops: &BTreeMap<String, StoppedForEachLoop>,
) -> Result<Vec<Value>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT loop_id, item_count, next_index, batch_start, phase, item_results_ref
         FROM for_each_cursors WHERE step_id = ?1 ORDER BY rowid ASC",
    )?;
    let rows = stmt
        .query_map([step_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for stopped in stopped_loops.values() {
        if stopped.reason.trim().is_empty()
            || stopped.parallel_node_id.trim().is_empty()
            || stopped.branch_id.trim().is_empty()
        {
            return Err(invalid(
                "motif d'arrêt de branche perdante incomplet lors de la clôture",
            ));
        }
        if !rows.iter().any(|(lid, ..)| lid == &stopped.loop_id) {
            return Err(invalid(&format!(
                "clôture du run refusée : boucle arrêtée `{}` introuvable",
                stopped.loop_id
            )));
        }
    }

    let mut stopped_audit = Vec::new();
    for (loop_id, item_count, next_index, batch_start, phase, item_results_ref) in rows {
        let completed = next_index == item_count && batch_start == item_count && phase == "body";
        if completed {
            continue;
        }
        if let Some(stopped) = stopped_loops.get(&loop_id)
            && phase == "body"
            && next_index >= 0
            && next_index <= item_count
            && batch_start >= 0
            && batch_start <= item_count
        {
            stopped_audit.push(json!({
                "loop_id": loop_id,
                "parallel_node_id": stopped.parallel_node_id,
                "branch_id": stopped.branch_id,
                "reason": stopped.reason,
                "confirmed_items": next_index,
                "item_count": item_count,
                "item_results_ref": item_results_ref,
            }));
            continue;
        }
        return Err(invalid(&format!(
            "clôture du run refusée : le curseur for_each `{loop_id}` n'est pas terminé"
        )));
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
    Ok(stopped_audit)
}

fn resolve_cursor_next_index_tx(
    tx: &Transaction<'_>,
    step_id: StepId,
    run_id: RunId,
    loop_id: Option<&str>,
) -> Result<Option<(String, i64)>, StoreError> {
    match loop_id {
        Some(lid) => Ok(tx
            .query_row(
                "SELECT loop_id, next_index FROM for_each_cursors
                 WHERE step_id = ?1 AND run_id = ?2 AND loop_id = ?3",
                params![step_id.to_string(), run_id.to_string(), lid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?),
        None => Ok(tx
            .query_row(
                "SELECT loop_id, next_index FROM for_each_cursors
                 WHERE step_id = ?1 AND run_id = ?2 ORDER BY rowid ASC LIMIT 1",
                params![step_id.to_string(), run_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Avancement atomique du curseur for_each par défaut et émission d'événements"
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
    let Some((loop_id, _)) = resolve_cursor_next_index_tx(tx, step_id, run_id, None)? else {
        return Err(StoreError::NotFound(format!(
            "curseur for_each absent pour step {step_id}"
        )));
    };
    advance_cursor_item_for_loop_tx(
        tx, cfg, daemon, now, project, run_id, step_id, &loop_id, adv,
    )
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Avancement atomique du curseur for_each par activation de boucle et émission d'événements"
)]
fn advance_cursor_item_for_loop_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    project: Option<ProjectId>,
    run_id: RunId,
    step_id: StepId,
    loop_id: &str,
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
             FROM for_each_cursors WHERE step_id = ?1 AND run_id = ?2 AND loop_id = ?3",
            params![step_str, run_id.to_string(), loop_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::NotFound(format!(
                "curseur for_each absent pour step {step_id} / loop `{loop_id}`"
            ))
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
         WHERE step_id = ?6 AND loop_id = ?7",
        params![
            i64::try_from(new_next).unwrap_or(i64::MAX),
            i64::try_from(new_batch_start).unwrap_or(i64::MAX),
            new_phase,
            adv.item_results_ref.as_deref(),
            c_rev.saturating_add(1),
            step_str,
            loop_id,
        ],
    )?;

    let run_rev = read_run_rev_tx(tx, run_id)?;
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
            "loop_id": loop_id,
            "item_index": adv.item_index,
            "next_index": new_next,
            "item_count": item_count,
            "phase": new_phase,
            "item_results_ref": adv.item_results_ref,
        }),
    )?;
    if batch_complete && !adv.has_after_batch {
        let batch_rev = read_run_rev_tx(tx, run_id)?;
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
                "loop_id": loop_id,
                "batch_start": batch_start,
                "end_exclusive": new_next,
                "item_results_ref": adv.item_results_ref,
            }),
        )?;
    }
    Ok(cursor)
}

fn read_run_rev_tx(tx: &Transaction<'_>, run_id: RunId) -> Result<Revision, StoreError> {
    let rev_i64: i64 = tx.query_row(
        "SELECT revision FROM workflow_runs WHERE run_id = ?1",
        [run_id.to_string()],
        |r| r.get(0),
    )?;
    Ok(Revision::new(u64::try_from(rev_i64).unwrap_or(1).max(1)))
}

fn tx_upsert_system_principal(
    tx: &Transaction<'_>,
    principal_id: &str,
    now: TimestampMs,
) -> Result<(), StoreError> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM principals
             WHERE principal_id = ?1
               AND principal_kind = 'system'
               AND actor_id = ?1
               AND state = 'active'
         )",
        [principal_id],
        |r| r.get(0),
    )?;
    if exists {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO principals (principal_id, principal_kind, actor_id, state, created_at_ms)
         VALUES (?1, 'system', ?1, 'active', ?2)
         ON CONFLICT(principal_id) DO UPDATE SET
           principal_kind = 'system',
           actor_id = ?1,
           state = 'active'",
        params![principal_id, now.as_i64()],
    )?;
    Ok(())
}

/// Rafraîchit, dans la même transaction writer et au `admission_source_clock` courant,
/// l'éligibilité d'un worker replay en file dont l'objet CAS d'éligibilité est déjà `live`.
pub(crate) fn refresh_queued_replay_worker_eligibility_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    replay_worker_id: ReplayWorkerId,
) -> Result<bool, StoreError> {
    if daemon.mode != DaemonMode::Ready {
        return Ok(false);
    }
    let Some(snap) = read_eligible_worker_snapshot(tx, cfg, daemon, replay_worker_id)? else {
        return Ok(false);
    };
    if find_current_replay_eligibility_conn(tx, replay_worker_id, &snap, now)?.is_some() {
        return Ok(false);
    }
    let payload = json!({
        "schema_version": 1,
        "source": REPLAY_ELIGIBILITY_SOURCE,
        "replay_worker_id": replay_worker_id,
        "run_id": snap.run_id,
        "step_id": snap.step_id,
        "worker_revision": snap.worker_revision,
        "authority_generation": snap.authority_generation,
        "daemon_epoch": snap.daemon_epoch,
    });
    let expected_hash = Sha256Digest::from_bytes(&canonicalize_to_vec(&payload)?);
    let obj_live: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM object_records o
            JOIN object_references r ON r.object_hash = o.object_hash AND r.state = 'live'
            WHERE o.object_hash = ?1 AND o.state = 'live'
        )",
        [expected_hash.to_string()],
        |r| r.get(0),
    )?;
    if !obj_live {
        return Ok(false);
    }
    tx_upsert_system_principal(tx, REPLAY_ELIGIBILITY_OBSERVER_PRINCIPAL, now)?;
    let source_rev_i64: i64 = tx.query_row(
        "SELECT revision FROM admission_source_clock WHERE singleton = 1",
        [],
        |r| r.get(0),
    )?;
    let source_revision = Revision::new(u64::try_from(source_rev_i64).unwrap_or(0));
    let evidence_id = cfg.id_generator.new_uuid();
    let obs = AdmissionEligibilityObservation {
        evidence_id,
        observer_principal_id: REPLAY_ELIGIBILITY_OBSERVER_PRINCIPAL.to_owned(),
        object_hash: expected_hash,
        unit: AdmissionUnit::Replay(replay_worker_id),
        unit_revision: snap.worker_revision,
        source_revision,
        authority_generation: daemon.authority_generation,
        daemon_epoch: daemon.daemon_epoch,
        valid_until: TimestampMs::new(now.as_i64().saturating_add(MAX_ELIGIBILITY_TTL_MS)),
        urgency: AdmissionUrgency::Ordinary,
    };
    crate::admission::record_eligibility(tx, now, &obs)?;
    Ok(true)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Émission homogène événement + outbox F001 pour les transitions replay"
)]
pub(crate) fn append_internal_event(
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

fn ensure_ready_epoch_for_evidence(
    daemon: &crate::commands::DaemonStateRow,
    expected_daemon_epoch: DaemonEpoch,
) -> Result<(), StoreError> {
    if daemon.mode != DaemonMode::Ready {
        return Err(StoreError::RecoveryInProgress(
            "résolution need_evidence refusée hors mode ready".to_owned(),
        ));
    }
    if daemon.daemon_epoch != expected_daemon_epoch {
        return Err(StoreError::StaleFence {
            message: format!(
                "époque divergente pour résolution need_evidence (attendu {}, courant {})",
                expected_daemon_epoch.as_u64(),
                daemon.daemon_epoch.as_u64()
            ),
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Helper transactionnel interne partagé entre resolve_mechanical_replay_need_evidence et AcceptStep"
)]
pub(crate) fn tx_resolve_mechanical_replay_need_evidence(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &crate::commands::DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
    expected_definition_hash: Sha256Digest,
    expected_daemon_epoch: DaemonEpoch,
    admitted_facts: serde_json::Map<String, Value>,
) -> Result<EventCursor, StoreError> {
    ensure_ready_epoch_for_evidence(daemon, expected_daemon_epoch)?;
    require_live_replay(tx, run_id, now)?;
    let run_str = run_id.to_string();
    let (run_state, run_rev, def_hash_s, proj_s): (String, i64, String, String) = tx
        .query_row(
            "SELECT r.state, r.revision, v.content_hash, m.project_id
             FROM workflow_runs r
             JOIN workflow_versions v ON v.workflow_version_id = r.workflow_version_id
             JOIN missions m ON m.mission_id = r.mission_id
             WHERE r.run_id = ?1",
            [&run_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(format!("run {run_id}")))?;
    if parse_hash(&def_hash_s)? != expected_definition_hash {
        return Err(invalid(
            "empreinte de définition divergente lors de la résolution need_evidence",
        ));
    }
    let (step_id, step_state): (String, String) = tx
        .query_row(
            "SELECT step_id, state FROM step_instances WHERE run_id = ?1 ORDER BY rowid ASC LIMIT 1",
            [&run_str],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(format!("étape introuvable pour run {run_id}")))?;
    if run_state == "blocked" && step_state == "succeeded" {
        return tx_resolve_mechanical_replay_final_guard(
            tx,
            cfg,
            daemon,
            now,
            run_id,
            run_rev,
            expected_definition_hash,
            &proj_s,
            &step_id,
            admitted_facts,
        );
    }
    if run_state != "blocked" || step_state != "waiting_evidence" {
        return Err(invalid(&format!(
            "résolution need_evidence exige run=blocked et step=waiting_evidence (observé {run_state}/{step_state})"
        )));
    }
    let running = transition_run(
        RunState::Blocked,
        RunEvent::ResolveBlock {
            resolved_guard: None,
            pause_requested: false,
        },
    )?;
    let next_run_rev = Revision::new(u64::try_from(run_rev).unwrap_or(0).saturating_add(1));
    tx.execute(
        "UPDATE workflow_runs SET state = ?1, revision = ?2 WHERE run_id = ?3",
        params![
            running.to_string(),
            i64::try_from(next_run_rev.as_u64()).unwrap_or(i64::MAX),
            &run_str,
        ],
    )?;
    tx.execute(
        "UPDATE step_instances SET state = 'ready', revision = revision + 1 WHERE step_id = ?1",
        [&step_id],
    )?;
    let project: ProjectId = proj_s.parse()?;
    let cursor = append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        run_id.as_uuid(),
        next_run_rev,
        Some(project),
        "RunEvidenceResolved",
        &json!({
            "run_id": run_id,
            "step_id": step_id,
            "definition_hash": expected_definition_hash.as_prefixed_str(),
            "daemon_epoch": daemon.daemon_epoch.as_u64(),
            "admitted_facts": Value::Object(admitted_facts),
        }),
    )?;
    let _ = tx_requeue_worker_for_run(tx, cfg, daemon, now, run_id)?;
    Ok(cursor)
}

fn load_final_guard_blocked_payload_tx(
    tx: &Transaction<'_>,
    run_str: &str,
) -> Result<Value, StoreError> {
    let worker_state: Option<String> = tx
        .query_row(
            "SELECT state FROM replay_workers WHERE run_id = ?1 ORDER BY rowid DESC LIMIT 1",
            [run_str],
            |r| r.get(0),
        )
        .optional()?;
    if worker_state.as_deref() != Some("ended") {
        return Err(invalid(
            "résolution de garde finale exige un worker replay déjà clos (ended)",
        ));
    }
    let blocked_payload_raw: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM events
             WHERE aggregate_type = 'workflow_run' AND aggregate_id = ?1
               AND event_type = 'RunBlocked' AND payload_state = 'full'
             ORDER BY sequence DESC LIMIT 1",
            [run_str],
            |r| r.get(0),
        )
        .optional()?;
    let Some(blocked_payload_raw) = blocked_payload_raw else {
        return Err(invalid(
            "résolution de garde finale refusée : aucun blocage GUARD_UNKNOWN enregistré",
        ));
    };
    let blocked_payload: Value = serde_json::from_str(&blocked_payload_raw)?;
    if blocked_payload.get("reason").and_then(Value::as_str) != Some("GUARD_UNKNOWN")
        && blocked_payload.get("code").and_then(Value::as_str) != Some("GUARD_UNKNOWN")
    {
        return Err(invalid(
            "résolution de garde finale réservée aux blocages GUARD_UNKNOWN",
        ));
    }
    let open_actions: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM actions
            WHERE run_id = ?1
              AND state IN ('dispatching', 'in_flight', 'cancel_requested', 'outcome_unknown')
              AND disposition IS NULL
        )",
        [run_str],
        |r| r.get(0),
    )?;
    if open_actions {
        return Err(invalid(
            "résolution de garde finale refusée : actions encore ouvertes ou inconnues",
        ));
    }
    Ok(blocked_payload)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Émission de RunTerminated après résolution d'une garde finale GUARD_UNKNOWN"
)]
fn append_final_guard_terminated_event_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &crate::commands::DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
    run_str: &str,
    step_id: &str,
    project: ProjectId,
    final_rev: Revision,
    target_run_state: RunState,
    resolved_guard: GuardTruth,
) -> Result<EventCursor, StoreError> {
    let (wf_ver_id, def_hash, bundle_hash, node_id): (String, String, String, String) = tx
        .query_row(
            "SELECT r.workflow_version_id, v.content_hash, r.effective_bundle_hash, s.definition_node_id
             FROM workflow_runs r
             JOIN workflow_versions v ON v.workflow_version_id = r.workflow_version_id
             JOIN step_instances s ON s.step_id = ?2
             WHERE r.run_id = ?1",
            params![run_str, step_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    let term_payload = match resolved_guard {
        GuardTruth::True => json!({
            "run_id": run_id,
            "workflow_version_id": wf_ver_id,
            "definition_hash": def_hash,
            "effective_bundle_hash": bundle_hash,
            "definition_node_id": node_id,
            "state": target_run_state.to_string(),
            "ended_at_ms": now,
            "model_dispatch_count": 0,
        }),
        GuardTruth::False => json!({
            "run_id": run_id,
            "workflow_version_id": wf_ver_id,
            "definition_hash": def_hash,
            "effective_bundle_hash": bundle_hash,
            "definition_node_id": node_id,
            "state": target_run_state.to_string(),
            "code": "DONE_NOT_MET",
            "reason": "DONE_NOT_MET",
            "message": "condition finale success_when réfutée après apport de preuve",
            "ended_at_ms": now,
            "model_dispatch_count": 0,
        }),
        GuardTruth::Unknown => unreachable!("seul un verdict terminal émet RunTerminated"),
    };
    append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        run_id.as_uuid(),
        final_rev,
        Some(project),
        "RunTerminated",
        &term_payload,
    )
}

fn evaluate_final_guard_for_run_tx(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    run_id: RunId,
    run_str: &str,
    step_id: &str,
    admitted_facts: &serde_json::Map<String, Value>,
) -> Result<GuardTruth, StoreError> {
    let blocked_payload = load_final_guard_blocked_payload_tx(tx, run_str)?;
    let header = read_replay_run_header_conn(tx, cfg, run_str, run_id)?;
    let success_when = header
        .workflow_json
        .pointer("/completion/success_when")
        .ok_or_else(|| {
            StoreError::StorageCorrupt(
                "clause completion.success_when absente de la définition engagée".to_owned(),
            )
        })?;
    let mut merged_facts = read_admitted_facts_conn(tx, run_str)?;
    merge_fact_fields(&mut merged_facts, admitted_facts);
    let body_results = if let Some(frozen) = blocked_payload
        .get("body_results")
        .and_then(Value::as_object)
    {
        frozen.clone()
    } else {
        reconstruct_fallback_body_results_conn(tx, run_str, step_id)?
    };
    evaluate_workflow_guard_json(
        success_when,
        header.pinned_inputs.as_ref(),
        Some(&merged_facts),
        Some(&body_results),
        Some(&[]),
    )
    .map_err(|msg| {
        invalid(&format!(
            "échec de réévaluation de completion.success_when : {msg}"
        ))
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Résolution transactionnelle atomique d'une garde finale GUARD_UNKNOWN après BodyClosed"
)]
fn tx_resolve_mechanical_replay_final_guard(
    tx: &Transaction<'_>,
    cfg: &StoreConfig,
    daemon: &crate::commands::DaemonStateRow,
    now: TimestampMs,
    run_id: RunId,
    run_rev: i64,
    expected_definition_hash: Sha256Digest,
    proj_s: &str,
    step_id: &str,
    admitted_facts: serde_json::Map<String, Value>,
) -> Result<EventCursor, StoreError> {
    let run_str = run_id.to_string();
    let resolved_guard =
        evaluate_final_guard_for_run_tx(tx, cfg, run_id, &run_str, step_id, &admitted_facts)?;

    let target_run_state = transition_run(
        RunState::Blocked,
        RunEvent::ResolveBlock {
            resolved_guard: Some(resolved_guard),
            pause_requested: false,
        },
    )?;
    let terminal = target_run_state.is_terminal();
    let rev_evidence = Revision::new(u64::try_from(run_rev).unwrap_or(0).saturating_add(1));
    let final_rev = if terminal {
        Revision::new(rev_evidence.as_u64().saturating_add(1))
    } else {
        rev_evidence
    };
    let ended_at = terminal.then_some(now.as_i64());
    tx.execute(
        "UPDATE workflow_runs SET state = ?1, revision = ?2, ended_at_ms = COALESCE(?3, ended_at_ms) WHERE run_id = ?4",
        params![
            target_run_state.to_string(),
            i64::try_from(final_rev.as_u64()).unwrap_or(i64::MAX),
            ended_at,
            &run_str,
        ],
    )?;
    if terminal {
        tx.execute(
            "UPDATE workflow_timers SET state = 'cancelled', revision = revision + 1
             WHERE run_id = ?1 AND state = 'armed'
               AND timer_kind = 'run_deadline' AND step_id IS NULL",
            [&run_str],
        )?;
    }

    let project: ProjectId = proj_s.parse()?;
    let guard_label = match resolved_guard {
        GuardTruth::True => "true",
        GuardTruth::False => "false",
        GuardTruth::Unknown => "unknown",
    };
    let evidence_cursor = append_internal_event(
        tx,
        cfg,
        daemon,
        now,
        AggregateKind::WorkflowRun.as_str(),
        run_id.as_uuid(),
        rev_evidence,
        Some(project),
        "RunEvidenceResolved",
        &json!({
            "run_id": run_id,
            "step_id": step_id,
            "definition_hash": expected_definition_hash.as_prefixed_str(),
            "daemon_epoch": daemon.daemon_epoch.as_u64(),
            "resolution_kind": "final_guard",
            "resolved_guard": guard_label,
            "admitted_facts": Value::Object(admitted_facts),
        }),
    )?;
    if !terminal {
        return Ok(evidence_cursor);
    }
    append_final_guard_terminated_event_tx(
        tx,
        cfg,
        daemon,
        now,
        run_id,
        &run_str,
        step_id,
        project,
        final_rev,
        target_run_state,
        resolved_guard,
    )
}

fn reconstruct_fallback_body_results_conn(
    conn: &Connection,
    run_str: &str,
    step_id: &str,
) -> Result<serde_json::Map<String, Value>, StoreError> {
    let mut results = serde_json::Map::new();
    let actions = read_replay_actions_conn(conn, run_str)?;
    for action in actions {
        if action.state == "observed_success"
            && let Some(key) = action.provider_idempotency_key.as_deref()
            && let Some(node_id) = key.split(':').nth(1)
            && !node_id.is_empty()
        {
            let _ = results.insert(
                node_id.to_owned(),
                json!({
                    "status": "succeeded",
                    "outputs": action.outputs.unwrap_or_else(|| json!({})),
                }),
            );
        }
    }
    if let Ok(parsed_step) = step_id.parse::<StepId>() {
        for cursor in read_for_each_cursors_conn(conn, parsed_step)? {
            let mut outputs = json!({
                "item_count": cursor.item_count,
                "completed_count": cursor.next_index,
                "all_items_completed": cursor.next_index == cursor.item_count,
            });
            if let Some(ref r) = cursor.item_results_ref
                && let Some(obj) = outputs.as_object_mut()
            {
                let _ = obj.insert("item_results_ref".to_owned(), Value::String(r.clone()));
            }
            let _ = results.insert(
                cursor.loop_id,
                json!({
                    "status": "succeeded",
                    "outputs": outputs,
                }),
            );
        }
    }
    Ok(results)
}

/// Retained exact outputs; absence never reconstructs a business result from an action status.
pub(crate) fn read_replay_action_outputs_conn(
    conn: &Connection,
    action_id: &str,
) -> Result<Option<Value>, StoreError> {
    let json: Option<String> = conn
        .query_row(
            "SELECT json_extract(payload_json,'$.outputs') FROM events
         WHERE aggregate_type='action' AND aggregate_id=?1
           AND event_type='ActionObservedSuccess' AND payload_state='full'
           AND json_type(payload_json,'$.outputs')='object'
         ORDER BY sequence DESC LIMIT 1",
            [action_id],
            |row| row.get(0),
        )
        .optional()?;
    json.map(|text| serde_json::from_str(&text).map_err(StoreError::from))
        .transpose()
}
