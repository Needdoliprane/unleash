//! Experimental `MySQL` store for the `CreateProject` transaction on a dedicated fixture schema.
//!
//! The adapter owns one server session and uses a persisted writer epoch. Its schema
//! and operations cover only this transaction and its typed readback.
//! Each operation has a five-second monotonic I/O budget. An interrupted operation
//! leaves the session unavailable until it is closed.

mod command;
mod projection;
mod schema;

use std::{sync::Arc, time::Duration};

use sqlx::mysql::MySqlConnectOptions;
use sqlx::{Connection, MySqlConnection};
use tokio::time::{Instant, timeout, timeout_at};
use unleash_domain::{
    ActorId, AuthorityGeneration, CommandId, ProjectId, Sequence, StreamId, TimestampMs,
};
use unleash_protocol::EventCursor;

use crate::{
    CommitCommandRequest, CommitOutcome, CutpointObserver, ProjectRecord, ReadEventsOutcome,
    ReceiptInspectionOutcome, SnapshotProjection, StoreCutpoint, StoreError,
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
    CommitUnknown(CommandId),
}

impl WriterState {
    fn ensure_ready(&self) -> Result<(), StoreError> {
        match *self {
            Self::Ready => Ok(()),
            Self::Unavailable => Err(unavailable("session indisponible")),
            Self::CommitUnknown(command_id) => {
                Err(StoreError::CommandCommitOutcomeUnknown { command_id })
            }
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

    /// Closes the session and releases its writer lock.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the session cannot be closed cleanly.
    pub async fn shutdown(self) -> Result<(), StoreError> {
        timeout(IO_BUDGET, self.connection.close())
            .await
            .map_err(|_| unavailable("délai de fermeture de session dépassé"))?
            .map_err(|_| unavailable("fermeture de session"))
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
        let (cutpoints, lock_name, epoch) = (&self.cutpoints, self.lock_name.as_str(), self.epoch);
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
                let outcome = command::apply(&mut tx, &state, &request, &params).await?;
                cutpoints.hit(StoreCutpoint::C1BeforeCommandCommit)?;
                Ok::<_, StoreError>(outcome)
            }
            .await;
            let outcome = match applied {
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
            if matches!(outcome, CommitOutcome::Committed(_)) {
                self.writer_state = WriterState::CommitUnknown(command_id);
                tx.commit()
                    .await
                    .map_err(|_| StoreError::CommandCommitOutcomeUnknown { command_id })?;
            } else {
                tx.commit()
                    .await
                    .map_err(|_| unavailable("fermeture du rejeu"))?;
            }
            self.writer_state = WriterState::Ready;
            cutpoints.hit(StoreCutpoint::C2AfterCommandCommit)?;
            Ok(outcome)
        })
        .await;
        drop(request);
        result.map_err(|_| match self.writer_state {
            WriterState::CommitUnknown(command_id) => {
                StoreError::CommandCommitOutcomeUnknown { command_id }
            }
            WriterState::Ready | WriterState::Unavailable => {
                unavailable("délai de transaction dépassé")
            }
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
}

async fn read_state(
    connection: &mut MySqlConnection,
    for_update: bool,
) -> Result<LedgerState, StoreError> {
    let query = if for_update {
        "SELECT authority_generation, writer_epoch, stream_id, last_sequence
         FROM mysql_project_ledger WHERE singleton = 1 FOR UPDATE"
    } else {
        "SELECT authority_generation, writer_epoch, stream_id, last_sequence
         FROM mysql_project_ledger WHERE singleton = 1"
    };
    let (authority, epoch, stream, sequence): (String, u64, String, u64) = sqlx::query_as(query)
        .fetch_one(connection)
        .await
        .map_err(|_| unavailable("lecture de l'autorité"))?;
    Ok(LedgerState {
        authority_generation: authority.parse()?,
        epoch,
        cursor: EventCursor::new(stream.parse()?, Sequence::new(sequence)),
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

fn unavailable(operation: &str) -> StoreError {
    StoreError::StorageUnavailable(format!("MySQL {operation}"))
}

#[cfg(test)]
mod tests {
    use std::{future::pending, time::Duration};

    use tokio::time::timeout;

    use super::{StoreError, WriterState, read_with_deadline};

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
}
