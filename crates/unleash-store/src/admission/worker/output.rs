//! Observe exact task output from the current owned invocation attempt.

use rusqlite::{Connection, Transaction, params};
use serde_json::Value;
use unleash_domain::{AttemptId, DaemonMode, InvocationId, Sha256Digest};
use unleash_protocol::{EventCursor, MAX_FRAME_BYTES, parse_json_value_strict};

use crate::commands::{DaemonStateRow, read_daemon_state_conn, read_daemon_state_tx};
use crate::objects::{
    PrepareObjectRequest, PublishObjectReferenceRequest, has_owned_preparation_pin,
    read_prepared_evidence_bytes_bounded, read_verified_evidence_bytes_bounded,
    tx_publish_object_reference,
};
use crate::{StoreError, UnleashStore, WorkflowValidationRegistryEntry, WriteCriticality};

use super::super::{check_incarnation, invalid, validate_scope_and_subjects};
use super::continuation::{require_owned_attempt, revisions, stale, start_project};
use super::{WorkerLaunchPreparation, WorkerProcessObservation, workflow_task};

const ATTEMPT_OWNER: &str = "invocation_attempt";
const OUTPUT_FIELD: &str = "output_candidate";

impl UnleashStore {
    /// Retient les octets JSON originaux reçus pour la tentative courante.
    ///
    /// Le curseur de démarrage et la réservation lient l'observation au worker
    /// détenu par le daemon. Cette collecte ne décide pas de la clôture et ne
    /// dispose d'aucune ressource d'exécution.
    ///
    /// # Errors
    /// Refuse un JSON invalide ou trop grand, une tentative qui a changé et
    /// une sortie concurrente différente. Une erreur préserve la référence publiée.
    pub fn record_invocation_output_candidate(
        &self,
        preparation: WorkerLaunchPreparation,
        start: EventCursor,
        identity: WorkerProcessObservation,
        output_json: &[u8],
    ) -> Result<Sha256Digest, StoreError> {
        let output_len = u64::try_from(output_json.len())
            .ok()
            .filter(|_| output_json.len() <= MAX_FRAME_BYTES)
            .ok_or_else(|| invalid("sortie de tentative trop grande"))?;
        let json = std::str::from_utf8(output_json)
            .map_err(|_| invalid("sortie de tentative JSON invalide"))?;
        parse_json_value_strict(json).map_err(|_| invalid("sortie de tentative JSON invalide"))?;

        let digest = Sha256Digest::from_bytes(output_json);
        let owner_id = preparation.attempt_id.to_string();
        let prepared = self.prepare_object(PrepareObjectRequest {
            object_hash: digest,
            byte_length: output_len,
            media_type: "application/json".to_owned(),
            owner_kind: ATTEMPT_OWNER.to_owned(),
            owner_id: owner_id.clone(),
        })?;
        let pin = prepared.pin_id.clone();
        let config = self.config().clone();
        let reference = PublishObjectReferenceRequest {
            pin_id: prepared.pin_id.clone(),
            object_hash: digest,
            object_generation: prepared.object_generation,
            owner_kind: ATTEMPT_OWNER.to_owned(),
            owner_id,
            source_field: OUTPUT_FIELD.to_owned(),
        };
        let written = if prepared.is_physical_writer {
            self.write_prepared_object_bytes(&prepared, output_json)
        } else {
            Ok(())
        };
        let verified = written.and_then(|()| {
            self.read_snapshot(|conn, _ctx| {
                let daemon = read_daemon_state_conn(conn)?;
                read_prepared_evidence_bytes_bounded(
                    conn,
                    &config,
                    &prepared,
                    &reference,
                    daemon.authority_generation,
                    MAX_FRAME_BYTES,
                )?;
                Ok(())
            })
        });
        let preparation = preparation.without_workflow_task();
        let result = verified.and_then(|()| {
            self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let daemon = read_daemon_state_tx(tx)?;
                require_current_start(tx, &daemon, &preparation, start, &identity)?;
                if let Some((prior, state)) = output_reference(tx, preparation.attempt_id)?
                    && (prior != digest || state != "live")
                {
                    return Err(StoreError::EvidenceUnavailable(
                        "sortie de tentative déjà attribuée ou purgée".to_owned(),
                    ));
                }
                if !has_owned_preparation_pin(tx, &reference, daemon.authority_generation)? {
                    return Err(StoreError::EvidenceUnavailable(
                        "pin de préparation de sortie indisponible".to_owned(),
                    ));
                }
                tx_publish_object_reference(tx, config.id_generator.as_ref(), now, &reference)?;
                Ok(digest)
            })
        });
        if result.is_err()
            && let Err(error) = self.release_pin(&pin)
        {
            tracing::warn!(code = %error.error_code(), "Pin de sortie à réconcilier");
        }
        result
    }

    /// Relit la sortie candidate de cette tentative dans la lignée courante.
    /// La relecture après réouverture conserve l'identité de la tentative.
    ///
    /// # Errors
    /// Retourne une erreur si les octets ou la référence ne sont plus vérifiables.
    pub fn read_invocation_output_candidate(
        &self,
        attempt: AttemptId,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        self.read_snapshot(|conn, _ctx| {
            retained_output_digest(conn, attempt, None)?
                .map(|digest| {
                    read_verified_evidence_bytes_bounded(
                        conn,
                        self.config(),
                        digest,
                        MAX_FRAME_BYTES,
                    )
                })
                .transpose()
        })
    }

    /// Lit dans un même snapshot le candidat exact, le pin du contrat et son profil.
    /// Le skill déjà remis au worker est revérifié dans le plan engagé.
    ///
    /// # Errors
    /// Refuse une observation différente ou toute référence du plan devenue indisponible.
    pub fn read_invocation_output_contract_evidence(
        &self,
        preparation: &WorkerLaunchPreparation,
        digest: Sha256Digest,
    ) -> Result<(Vec<u8>, WorkflowValidationRegistryEntry, Value), StoreError> {
        let unavailable = || {
            StoreError::EvidenceUnavailable("pinned worker output evidence unavailable".into())
        };
        let task = preparation.workflow_task().ok_or_else(unavailable)?;
        self.read_snapshot(|conn, _ctx| {
            let retained = retained_output_digest(
                conn,
                preparation.attempt_id,
                Some(preparation.invocation_id),
            )?;
            if retained != Some(digest) {
                return Err(unavailable());
            }
            let bytes =
                read_verified_evidence_bytes_bounded(conn, self.config(), digest, MAX_FRAME_BYTES)?;
            let binding = workflow_task::read_binding(conn, preparation.invocation_id)?
                .ok_or_else(unavailable)?;
            let (pin, profile) = binding.read_output_contract(conn, self.config(), task)?;
            Ok((bytes, pin, profile))
        })
    }
}

fn retained_output_digest(
    conn: &Connection,
    attempt: AttemptId,
    invocation: Option<InvocationId>,
) -> Result<Option<Sha256Digest>, StoreError> {
    let in_lineage: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM invocation_attempts a
         JOIN daemon_state d ON d.singleton=1 AND d.authority_generation=a.authority_generation
         WHERE a.attempt_id=?1 AND (?2 IS NULL OR a.invocation_id=?2))",
        params![attempt.to_string(), invocation.map(|id| id.to_string())],
        |row| row.get(0),
    )?;
    if !in_lineage {
        return Ok(None);
    }
    let Some((digest, state)) = output_reference(conn, attempt)? else {
        return Ok(None);
    };
    if state != "live" {
        return Err(StoreError::EvidenceUnavailable(
            "sortie de tentative purgée".to_owned(),
        ));
    }
    Ok(Some(digest))
}

fn require_current_start(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    preparation: &WorkerLaunchPreparation,
    start: EventCursor,
    identity: &WorkerProcessObservation,
) -> Result<(), StoreError> {
    let lease = &preparation.admission.lease;
    check_incarnation(daemon, lease.authority_generation, lease.daemon_epoch)?;
    if !matches!(
        daemon.mode,
        DaemonMode::Ready | DaemonMode::Draining | DaemonMode::Degraded
    ) || start.stream_id != daemon.stream_id
        || start.sequence <= preparation.event_cursor.sequence
        || identity.boot_identity != daemon.boot_identity
        || identity.owner_uid != daemon.owner_uid
    {
        return Err(stale());
    }
    let (running_revision, _) = revisions(preparation.prepared_revision)?;
    let project = start_project(tx, preparation, start, identity, running_revision)?;
    validate_scope_and_subjects(tx, preparation.admission.unit, project)?;
    require_owned_attempt(tx, daemon, preparation)?;
    let running: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM invocations
         WHERE invocation_id=?1 AND state='running' AND revision=?2)",
        params![preparation.invocation_id.to_string(), running_revision],
        |row| row.get(0),
    )?;
    if !running {
        return Err(stale());
    }
    Ok(())
}

fn output_reference(
    conn: &Connection,
    attempt: AttemptId,
) -> Result<Option<(Sha256Digest, String)>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT object_hash,state FROM object_references
         WHERE owner_kind=?1 AND owner_id=?2 AND source_field=?3 LIMIT 2",
    )?;
    let mut rows = statement.query(params![ATTEMPT_OWNER, attempt.to_string(), OUTPUT_FIELD])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let digest: String = row.get(0)?;
    let state = row.get(1)?;
    if rows.next()?.is_some() {
        return Err(StoreError::EvidenceUnavailable(
            "plusieurs sorties pour la même tentative".to_owned(),
        ));
    }
    Ok(Some((digest.parse()?, state)))
}
