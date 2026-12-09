// SPDX-License-Identifier: Apache-2.0
//! Experimental `MySQL` store on a dedicated fixture schema.
//!
//! One server session owns the writer epoch for principal initialization, project
//! creation, daemon recovery, and readback in a common authority stream. A new database
//! receives the current schema. An existing database must match its identity and catalog.
//! Each operation has a five-second monotonic I/O budget. An interrupted operation
//! leaves the session unavailable until it is closed.

mod command;
mod principals;
mod projection;
mod recovery;
mod schema;

use std::{sync::Arc, time::Duration};

use sqlx::mysql::MySqlConnectOptions;
use sqlx::{Connection, MySqlConnection};
use tokio::time::{Instant, timeout, timeout_at};
use unleash_domain::{
    ActorId, AuthorityGeneration, CommandId, DaemonInstanceId, DaemonMode, ProjectId, Sequence,
    StreamId, TimestampMs,
};
use unleash_protocol::{EventCursor, EventEnvelope, MAX_WIRE_REVISION};
use uuid::Uuid;

use crate::{
    CommitCommandRequest, CommitOutcome, CutpointObserver, DaemonStateRow, ProjectRecord,
    ReadEventsOutcome, ReceiptInspectionOutcome, SnapshotProjection, StoreCutpoint, StoreError,
};

const IO_BUDGET: Duration = Duration::from_secs(5);

/// One experimental writer session over a dedicated `MySQL` 8.4 fixture schema.
pub struct MySqlProjectStore {
    connection: MySqlConnection,
    lock_name: String,
    epoch: u64,
    cutpoints: Arc<dyn CutpointObserver>,
    writer_state: WriterState,
}

enum WriterState {
    Ready,
    Unavailable,
    CommitUnknown(CommitEffect),
}

enum CommitEffect {
    Command(CommandId),
    PrincipalInitialization,
    RecoveryEntry(DaemonInstanceId),
    RecoveryCompletion {
        started_event_id: Uuid,
        ready_event_id: Uuid,
    },
}

impl WriterState {
    fn ensure_ready(&self) -> Result<(), StoreError> {
        if matches!(self, Self::Ready) {
            Ok(())
        } else {
            Err(self.interruption("session indisponible"))
        }
    }

    fn interruption(&self, operation: &str) -> StoreError {
        match *self {
            Self::CommitUnknown(CommitEffect::Command(command_id)) => {
                StoreError::CommandCommitOutcomeUnknown { command_id }
            }
            Self::CommitUnknown(CommitEffect::PrincipalInitialization) => {
                StoreError::PrincipalInitializationCommitOutcomeUnknown
            }
            Self::CommitUnknown(CommitEffect::RecoveryEntry(daemon_instance_id)) => {
                StoreError::RecoveryEntryCommitOutcomeUnknown { daemon_instance_id }
            }
            Self::CommitUnknown(CommitEffect::RecoveryCompletion {
                started_event_id,
                ready_event_id,
            }) => StoreError::RecoveryCompletionCommitOutcomeUnknown {
                started_event_id,
                ready_event_id,
            },
            Self::Ready | Self::Unavailable => unavailable(operation),
        }
    }
}

impl MySqlProjectStore {
    /// Connects with TLS identity verification and acquires the schema's writer lock.
    ///
    /// # Errors
    ///
    /// Returns a storage refusal for an unavailable server, writer lock or incompatible fixture.
    pub async fn connect(
        options: MySqlConnectOptions,
        cutpoints: Arc<dyn CutpointObserver>,
    ) -> Result<Self, StoreError> {
        let (connection, lock_name, epoch) = timeout(IO_BUDGET, schema::open(options))
            .await
            .map_err(|_| unavailable("délai de connexion et de qualification dépassé"))??;
        Ok(Self {
            connection,
            lock_name,
            epoch,
            cutpoints,
            writer_state: WriterState::Ready,
        })
    }

    /// Confirms release of the writer lock on its owning session, then closes it.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the server does not acknowledge the release or the close fails.
    ///
    /// # Cancellation
    ///
    /// A caller interrupted during shutdown has an unconfirmed writer handoff.
    pub async fn shutdown(mut self) -> Result<(), StoreError> {
        timeout(IO_BUDGET, async {
            let release = self.release_writer_lock().await;
            let close = self
                .connection
                .close()
                .await
                .map_err(|_| unavailable("fermeture de session"));
            release.and(close)
        })
        .await
        .map_err(|_| unavailable("délai de fermeture de session dépassé"))?
    }

    async fn release_writer_lock(&mut self) -> Result<(), StoreError> {
        if !matches!(self.writer_state, WriterState::Ready) {
            // An interrupted session may still have an open transaction under this lock.
            sqlx::query("ROLLBACK")
                .execute(&mut self.connection)
                .await
                .map_err(|_| unavailable("annulation de transaction à la fermeture"))?;
        }
        let released: Option<i64> = sqlx::query_scalar("SELECT CAST(RELEASE_LOCK(?) AS SIGNED)")
            .bind(&self.lock_name)
            .fetch_one(&mut self.connection)
            .await
            .map_err(|_| unavailable("libération du verrou d'autorité"))?;
        if released == Some(1) {
            Ok(())
        } else {
            Err(unavailable("libération du verrou d'autorité non confirmée"))
        }
    }

    /// Reads the current lineage from the fixture.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the ledger state cannot be read.
    pub async fn active_authority_generation(&mut self) -> Result<AuthorityGeneration, StoreError> {
        let state = read_with_deadline(
            &mut self.writer_state,
            "délai de lecture de l'autorité dépassé",
            read_state(&mut self.connection, false),
        )
        .await?;
        Ok(state.authority_generation)
    }

    /// Commits a single `CreateProject` decision or returns its retained receipt on exact replay.
    ///
    /// # Errors
    ///
    /// Returns typed lineage, idempotency, revision or storage refusals. An unconfirmed
    /// commit bars further writes on this session. Its caller can close the session and
    /// inspect the receipt on a new connection. The uncertainty latch is session-local.
    pub async fn commit_command(
        &mut self,
        request: CommitCommandRequest,
    ) -> Result<CommitOutcome, StoreError> {
        self.writer_state.ensure_ready()?;
        let params = command::CreateProject::validate(&request)?;
        self.cutpoints.hit(StoreCutpoint::C0BeforeCommandTx)?;
        let command_id = request.envelope.command_id;
        let cutpoints = Arc::clone(&self.cutpoints);
        let outcome = self
            .write_transaction(async |connection, state| {
                let outcome = command::apply(connection, state, &request, &params).await?;
                cutpoints.hit(StoreCutpoint::C1BeforeCommandCommit)?;
                let effect = matches!(outcome, CommitOutcome::Committed(_))
                    .then_some(CommitEffect::Command(command_id));
                Ok((outcome, effect))
            })
            .await?;
        drop(request);
        cutpoints.hit(StoreCutpoint::C2AfterCommandCommit)?;
        Ok(outcome)
    }

    /// Reads the daemon state retained in the fixture's authority ledger.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the state cannot be read or is invalid.
    pub async fn daemon_state(&mut self) -> Result<DaemonStateRow, StoreError> {
        read_with_deadline(
            &mut self.writer_state,
            "délai de lecture de l'état daemon dépassé",
            recovery::read_daemon_state(&mut self.connection),
        )
        .await
    }

    /// Initializes the durable owner's principal and the two internal observer principals.
    ///
    /// The three rows commit together. Existing rows retain their state and creation time.
    ///
    /// # Errors
    /// An actor already bound to another principal returns [`StoreError::InvariantViolation`]
    /// and rolls back all three registrations. An unconfirmed commit returns
    /// [`StoreError::PrincipalInitializationCommitOutcomeUnknown`].
    ///
    /// # Cancellation
    /// Interruption after the write starts and before `COMMIT` leaves this session unavailable.
    /// Once commit starts, an interrupted operation leaves the unknown outcome latched on the
    /// session. Reconcile the retained principals on a new session before proceeding.
    pub async fn initialize_daemon_principals(&mut self) -> Result<(), StoreError> {
        self.write_transaction(async |connection, state| {
            principals::initialize(connection, state.owner_uid).await?;
            Ok(((), Some(CommitEffect::PrincipalInitialization)))
        })
        .await
    }

    /// Commits the recovering state and its `DaemonRecoveryStarted` event together.
    ///
    /// The first entry keeps the initial daemon epoch. A later entry advances it.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the entry cannot be committed or verified.
    /// An unconfirmed commit returns [`StoreError::RecoveryEntryCommitOutcomeUnknown`]
    /// and makes this session unusable. Reconcile the instance against the durable
    /// state and journal on a new connection before any retry.
    pub async fn enter_daemon_recovery(
        &mut self,
        boot_identity: &str,
        new_instance_id: DaemonInstanceId,
    ) -> Result<(DaemonStateRow, DaemonMode, EventEnvelope), StoreError> {
        self.write_transaction(async |connection, state| {
            let outcome =
                recovery::enter(connection, state, boot_identity, new_instance_id).await?;
            Ok((outcome, Some(CommitEffect::RecoveryEntry(new_instance_id))))
        })
        .await
    }

    /// Commits `Ready` and its `DaemonReady` event from the durable start of the current recovery.
    ///
    /// # Errors
    ///
    /// Refuses an absent or stale start event, a daemon outside recovery, and a failed write.
    /// An unconfirmed commit returns [`StoreError::RecoveryCompletionCommitOutcomeUnknown`].
    ///
    /// # Cancellation
    ///
    /// An interruption after the write starts and before issuing `COMMIT` leaves the session
    /// unavailable. From the start of `COMMIT` until confirmation, the session retains both
    /// event IDs. A failed confirmation returns the unknown outcome. After cancellation in
    /// this phase, later reads and writes on the same session report that outcome. Reconcile
    /// the exact events by reading the journal on a new session.
    pub async fn finish_daemon_recovery(
        &mut self,
        started_event_id: Uuid,
    ) -> Result<(DaemonStateRow, EventEnvelope), StoreError> {
        self.write_transaction(async |connection, state| {
            let outcome = recovery::finish(connection, state, started_event_id).await?;
            let effect = CommitEffect::RecoveryCompletion {
                started_event_id,
                ready_event_id: outcome.1.event_id,
            };
            Ok((outcome, Some(effect)))
        })
        .await
    }

    async fn write_transaction<T>(
        &mut self,
        apply: impl AsyncFnOnce(
            &mut MySqlConnection,
            &LedgerState,
        ) -> Result<(T, Option<CommitEffect>), StoreError>,
    ) -> Result<T, StoreError> {
        self.writer_state.ensure_ready()?;
        let (lock_name, epoch) = (self.lock_name.as_str(), self.epoch);
        let deadline = Instant::now() + IO_BUDGET;
        // Cancellation can leave the session mid-transaction even during BEGIN.
        self.writer_state = WriterState::Unavailable;
        let result = timeout_at(deadline, async {
            let mut tx = self
                .connection
                .begin()
                .await
                .map_err(|_| unavailable("ouverture de transaction"))?;
            let applied = async {
                let state = lock_state(&mut tx, lock_name, epoch).await?;
                apply(&mut tx, &state).await
            }
            .await;
            let (outcome, effect) = match applied {
                Ok(outcome) => outcome,
                Err(error) => {
                    tx.rollback()
                        .await
                        .map_err(|_| unavailable("annulation de transaction"))?;
                    self.writer_state = WriterState::Ready;
                    return Err(error);
                }
            };
            if Instant::now() >= deadline {
                return Err(unavailable("délai de transaction dépassé avant engagement"));
            }
            self.writer_state = effect.map_or(WriterState::Unavailable, WriterState::CommitUnknown);
            tx.commit()
                .await
                .map_err(|_| self.writer_state.interruption("fermeture du rejeu"))?;
            self.writer_state = WriterState::Ready;
            Ok(outcome)
        })
        .await;
        result.map_err(|_| {
            self.writer_state
                .interruption("délai de transaction dépassé")
        })?
    }

    /// Inspects the command receipt for the exact actor and command.
    ///
    /// # Errors
    ///
    /// Returns `NotFound` for an absent receipt or a storage error for an unreadable snapshot.
    pub async fn inspect_command_receipt(
        &mut self,
        actor: &ActorId,
        id: CommandId,
    ) -> Result<ReceiptInspectionOutcome, StoreError> {
        read_with_deadline(
            &mut self.writer_state,
            "délai de lecture du reçu dépassé",
            projection::inspect_receipt(&mut self.connection, actor, id),
        )
        .await
    }

    /// Reads a project's projection and the journal watermark in one snapshot.
    ///
    /// # Errors
    ///
    /// Returns `NotFound` for an absent project or a storage error for an unreadable snapshot.
    pub async fn get_project_snapshot(
        &mut self,
        id: ProjectId,
    ) -> Result<SnapshotProjection<ProjectRecord>, StoreError> {
        read_with_deadline(
            &mut self.writer_state,
            "délai de lecture du projet dépassé",
            projection::get_project(&mut self.connection, id),
        )
        .await
    }

    /// Reads all projects and the journal watermark in one snapshot.
    /// Projects are ordered by creation time, then by project ID.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the snapshot cannot be read.
    pub async fn list_projects_snapshot(
        &mut self,
    ) -> Result<SnapshotProjection<Vec<ProjectRecord>>, StoreError> {
        read_with_deadline(
            &mut self.writer_state,
            "délai de lecture des projets dépassé",
            projection::list_projects(&mut self.connection),
        )
        .await
    }

    /// Reads a page of the retained journal for the requested stream and cursor.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the journal cannot be read.
    pub async fn read_events(
        &mut self,
        stream: StreamId,
        after: Sequence,
        limit: u32,
        cursor_recorded_at: Option<TimestampMs>,
    ) -> Result<ReadEventsOutcome, StoreError> {
        read_with_deadline(
            &mut self.writer_state,
            "délai de lecture du journal dépassé",
            projection::read_events(
                &mut self.connection,
                stream,
                after,
                limit,
                cursor_recorded_at,
            ),
        )
        .await
    }
}

async fn read_with_deadline<T>(
    writer_state: &mut WriterState,
    deadline_error: &str,
    read: impl Future<Output = Result<T, StoreError>>,
) -> Result<T, StoreError> {
    writer_state.ensure_ready()?;
    *writer_state = WriterState::Unavailable;
    let result = timeout(IO_BUDGET, read)
        .await
        .map_err(|_| unavailable(deadline_error))?;
    if !matches!(result, Err(StoreError::StorageUnavailable(_))) {
        *writer_state = WriterState::Ready;
    }
    result
}

struct LedgerState {
    authority_generation: AuthorityGeneration,
    epoch: u64,
    cursor: EventCursor,
    owner_uid: u32,
}

async fn read_state(
    connection: &mut MySqlConnection,
    for_update: bool,
) -> Result<LedgerState, StoreError> {
    let query = if for_update {
        "SELECT authority_generation, writer_epoch, stream_id, last_sequence, owner_uid
         FROM mysql_project_ledger WHERE singleton = 1 FOR UPDATE"
    } else {
        "SELECT authority_generation, writer_epoch, stream_id, last_sequence, owner_uid
         FROM mysql_project_ledger WHERE singleton = 1"
    };
    let (authority, epoch, stream, sequence, owner_uid): (String, u64, String, u64, u32) =
        sqlx::query_as(query)
            .fetch_one(connection)
            .await
            .map_err(|_| unavailable("lecture de l'autorité"))?;
    Ok(LedgerState {
        authority_generation: authority.parse()?,
        epoch,
        cursor: EventCursor::new(stream.parse()?, Sequence::new(sequence)),
        owner_uid,
    })
}

async fn lock_state(
    connection: &mut MySqlConnection,
    lock_name: &str,
    epoch: u64,
) -> Result<LedgerState, StoreError> {
    let held: i64 =
        sqlx::query_scalar("SELECT CAST(COALESCE(IS_USED_LOCK(?) = CONNECTION_ID(), 0) AS SIGNED)")
            .bind(lock_name)
            .fetch_one(&mut *connection)
            .await
            .map_err(|_| unavailable("contrôle du verrou d'autorité"))?;
    let state = read_state(connection, true).await?;
    if held != 1 || state.epoch != epoch {
        return Err(StoreError::StaleFence {
            message: "autorité d'écriture MySQL perdue".into(),
        });
    }
    Ok(state)
}

fn next_event_sequence(current: Sequence) -> Result<Sequence, StoreError> {
    let current = current.as_u64();
    // Event envelopes use the same exact JSON integer limit as wire revisions.
    if current >= MAX_WIRE_REVISION {
        return Err(StoreError::InvariantViolation(
            "séquence MySQL saturée".into(),
        ));
    }
    Ok(Sequence::new(current + 1))
}

async fn advance_event_sequence(
    connection: &mut MySqlConnection,
    state: &LedgerState,
    sequence: Sequence,
) -> Result<(), StoreError> {
    let update = sqlx::query(
        "UPDATE mysql_project_ledger SET last_sequence = ?
         WHERE singleton = 1 AND writer_epoch = ? AND last_sequence = ?",
    )
    .bind(sequence.as_u64())
    .bind(state.epoch)
    .bind(state.cursor.sequence.as_u64())
    .execute(connection)
    .await
    .map_err(|_| unavailable("mise à jour de la séquence"))?;
    if update.rows_affected() != 1 {
        return Err(StoreError::StaleFence {
            message: "séquence ou époque MySQL divergente".into(),
        });
    }
    Ok(())
}

fn unavailable(operation: &str) -> StoreError {
    StoreError::StorageUnavailable(format!("MySQL {operation}"))
}

#[cfg(test)]
mod tests {
    use std::{future::pending, time::Duration};

    use tokio::time::timeout;
    use unleash_domain::DaemonInstanceId;
    use unleash_protocol::{ErrorCode, RetryClass};

    use super::{CommitEffect, StoreError, WriterState, read_with_deadline};

    #[tokio::test]
    async fn cancelled_read_leaves_the_session_unavailable() {
        let mut state = WriterState::Ready;
        let read = read_with_deadline(
            &mut state,
            "délai de fixture dépassé",
            pending::<Result<(), StoreError>>(),
        );
        assert!(timeout(Duration::ZERO, read).await.is_err());
        assert!(matches!(state, WriterState::Unavailable));
    }

    #[test]
    fn blocked_recovery_session_keeps_the_unconfirmed_instance() {
        let instance = DaemonInstanceId::from_u128(8);
        let state = WriterState::CommitUnknown(CommitEffect::RecoveryEntry(instance));

        for error in [
            state.interruption("fermeture de transaction"),
            state.interruption("délai de transaction dépassé"),
        ] {
            assert!(matches!(
                error,
                StoreError::RecoveryEntryCommitOutcomeUnknown { daemon_instance_id }
                    if daemon_instance_id == instance
            ));
        }
        assert!(matches!(
            state.ensure_ready(),
            Err(StoreError::RecoveryEntryCommitOutcomeUnknown { daemon_instance_id })
                if daemon_instance_id == instance
        ));
        assert!(matches!(
            WriterState::Unavailable.interruption("délai de transaction dépassé"),
            StoreError::StorageUnavailable(_)
        ));
    }

    #[test]
    fn unconfirmed_principal_initialization_bars_the_session_without_retry() {
        let state = WriterState::CommitUnknown(CommitEffect::PrincipalInitialization);
        assert!(matches!(
            state.ensure_ready(),
            Err(StoreError::PrincipalInitializationCommitOutcomeUnknown)
        ));
        let ipc = state
            .interruption("délai de transaction dépassé")
            .to_ipc_error();
        assert_eq!(ipc.code, ErrorCode::OutcomeUnknown);
        assert_eq!(ipc.retry_class, RetryClass::Never);
        assert_eq!(ipc.reason_code, None);
        assert_eq!(ipc.command_id, None);
    }
}
