// SPDX-License-Identifier: Apache-2.0
//! Native checks for the exact socket carried by an owned loopback request.

use std::future::Future;
use std::net::SocketAddr;
use std::os::fd::AsFd as _;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::time::Instant;
use unleash_platform::{
    OsProcessIdentity, TcpListenerError, TcpListenerObservation, observe_owned_tcp_connection,
    observe_owned_tcp_listener, verify_owned_tcp_connection,
};

use crate::connect_transport::ConnectError;

/// Pause between two native reads of the same socket. It bounds how often a
/// read-only observation repeats; it never extends the caller's deadline.
const READ_INTERVAL: Duration = Duration::from_millis(10);

/// Result of one native read: the qualified value or the native error.
type Read<T> = Result<T, TcpListenerError>;

/// A native read that establishes nothing yet: the listener has not accepted
/// the connection, or the expected process's descriptor table moved during the
/// read (the platform bounds its own attempts and reports an incomplete list).
/// Such a read is neither a result nor a refusal. It is read again on the same
/// socket; it never qualifies that socket by itself (REQ-MODEL-015).
fn unqualified(error: TcpListenerError) -> bool {
    matches!(
        error,
        TcpListenerError::ConnectionNotFound | TcpListenerError::IncompleteDescriptorList
    )
}

/// Repeat a native read of the same socket while it establishes nothing yet,
/// within the caller's original deadline and without any new connection.
///
/// `read` hands its state back with a qualified value or the native error.
/// A refusal and the end of the deadline end the loop. Neither a repeated
/// read nor its count ever qualifies a socket.
async fn reread<S, T, F, Fut>(
    deadline: Instant,
    mut state: S,
    mut read: F,
) -> Result<T, ConnectError>
where
    F: FnMut(S) -> Fut,
    Fut: Future<Output = (S, Read<T>)>,
{
    loop {
        if Instant::now() >= deadline {
            return Err(ConnectError::DeadlineExpired);
        }
        let (returned, outcome) = read(state).await;
        state = returned;
        if Instant::now() >= deadline {
            return Err(ConnectError::DeadlineExpired);
        }
        match outcome {
            Ok(value) => return Ok(value),
            Err(error) if unqualified(error) => {}
            Err(_) => return Err(ConnectError::OwnershipUnavailable),
        }
        tokio::time::sleep_until((Instant::now() + READ_INTERVAL).min(deadline)).await;
    }
}

pub(crate) async fn listener(
    process: OsProcessIdentity,
    endpoint: SocketAddr,
    deadline: Instant,
) -> Result<TcpListenerObservation, ConnectError> {
    reread(deadline, (), move |()| {
        let process = process.clone();
        async move {
            let observed =
                tokio::task::spawn_blocking(move || observe_owned_tcp_listener(&process, endpoint))
                    .await
                    .unwrap_or(Err(TcpListenerError::Unavailable));
            ((), observed)
        }
    })
    .await
}

/// One native read of the exact client socket: qualified once its accepted
/// counterpart is observed and rechecked, or the native error otherwise.
fn inspect(
    identity: &OsProcessIdentity,
    listener: &TcpListenerObservation,
    socket: &TcpStream,
) -> Read<()> {
    let fact = observe_owned_tcp_connection(identity, listener, socket.as_fd())?;
    match verify_owned_tcp_connection(&fact, socket.as_fd()) {
        Ok(()) => Ok(()),
        // The accepted socket qualified a moment ago no longer exists.
        Err(TcpListenerError::ConnectionNotFound) => Err(TcpListenerError::ConnectionChanged),
        Err(error) => Err(error),
    }
}

/// Hands the client socket back to the loop, with the outcome of its read.
fn carried<T>(socket: Option<T>, outcome: Read<()>) -> (Option<T>, Read<T>) {
    match (socket, outcome) {
        (Some(socket), Ok(())) => (None, Ok(socket)),
        (Some(socket), Err(error)) if unqualified(error) => (Some(socket), Err(error)),
        (_, Err(error)) => (None, Err(error)),
        (None, Ok(())) => (None, Err(TcpListenerError::Unavailable)),
    }
}

pub(crate) async fn check(
    socket: TcpStream,
    listener: TcpListenerObservation,
    deadline: Instant,
) -> Result<TcpStream, ConnectError> {
    reread(deadline, Some(socket), move |socket: Option<TcpStream>| {
        let current = listener.clone();
        async move {
            let Some(socket) = socket else {
                return carried(None, Err(TcpListenerError::Unavailable));
            };
            // Move the unique socket owner into the native task. If the caller
            // is cancelled, the task can only finish inspection and drop the socket.
            let (socket, outcome) = tokio::task::spawn_blocking(move || {
                let outcome = inspect(current.process_identity(), &current, &socket);
                (Some(socket), outcome)
            })
            .await
            .unwrap_or((None, Err(TcpListenerError::Unavailable)));
            carried(socket, outcome)
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::{ConnectError, Read, TcpListenerError, carried, reread};
    use std::collections::VecDeque;
    use std::error::Error;
    use std::future::Ready;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::time::Instant;

    /// Every native refusal: each one closes the socket on its first read.
    const REFUSALS: [TcpListenerError; 12] = [
        TcpListenerError::InvalidEndpoint,
        TcpListenerError::IdentityChanged,
        TcpListenerError::ListenerNotFound,
        TcpListenerError::ListenerChanged,
        TcpListenerError::ConnectionMismatch,
        TcpListenerError::ConnectionChanged,
        TcpListenerError::AmbiguousConnection,
        TcpListenerError::AmbiguousListener,
        TcpListenerError::AccessDenied,
        TcpListenerError::AbiMismatch,
        TcpListenerError::Unavailable,
        TcpListenerError::UnsupportedPlatform,
    ];

    /// Non-`Copy` witness handle that records when it is dropped.
    struct OwnedHandle {
        id: usize,
        dropped: Arc<AtomicBool>,
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    /// A native read scripted by the witness: one queued result per call, then
    /// a persistent refusal. The counter is the number of reads issued.
    fn scripted(
        results: Vec<Read<()>>,
    ) -> (impl FnMut(()) -> Ready<((), Read<()>)>, Arc<AtomicUsize>) {
        let mut queued = VecDeque::from(results);
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let read = move |()| {
            counter.fetch_add(1, Ordering::SeqCst);
            let next = queued
                .pop_front()
                .unwrap_or(Err(TcpListenerError::Unavailable));
            std::future::ready(((), next))
        };
        (read, calls)
    }

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(2)
    }

    // T-F012-015 / REQ-MODEL-015: the accepted socket can be absent at the
    // first reads. Only that absence is read again, on the same socket.
    #[tokio::test]
    async fn t_f012_015_owned_socket_waits_for_the_accepted_socket() -> Result<(), Box<dyn Error>> {
        let (read, calls) = scripted(vec![
            Err(TcpListenerError::ConnectionNotFound),
            Err(TcpListenerError::ConnectionNotFound),
            Ok(()),
        ]);
        reread(deadline(), (), read).await?;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        Ok(())
    }

    // T-F012-015 / REQ-MODEL-015: a descriptor table that moves during a native
    // read establishes nothing. It must not end the verification of an owned
    // socket: the same socket is read again within the original deadline.
    #[tokio::test]
    async fn t_f012_015_owned_socket_rereads_a_moved_descriptor_table() -> Result<(), Box<dyn Error>>
    {
        let (read, calls) = scripted(vec![
            Err(TcpListenerError::IncompleteDescriptorList),
            Err(TcpListenerError::IncompleteDescriptorList),
            Ok(()),
        ]);
        reread(deadline(), (), read).await?;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        Ok(())
    }

    // T-F012-015 / REQ-MODEL-015: unqualified reads keep the exact owned socket
    // alive until a qualified read succeeds; a qualified refusal drops it on
    // the first read.
    #[tokio::test]
    async fn t_f012_015_owned_socket_keeps_the_same_socket_across_unqualified_reads()
    -> Result<(), Box<dyn Error>> {
        let dropped = Arc::new(AtomicBool::new(false));
        let handle = OwnedHandle {
            id: 42,
            dropped: Arc::clone(&dropped),
        };
        let mut queued = VecDeque::from([
            Err(TcpListenerError::ConnectionNotFound),
            Err(TcpListenerError::IncompleteDescriptorList),
            Ok(()),
        ]);
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let dropped_in_read = Arc::clone(&dropped);
        let read = move |socket: Option<OwnedHandle>| {
            counter.fetch_add(1, Ordering::SeqCst);
            assert!(
                !dropped_in_read.load(Ordering::SeqCst),
                "owned socket dropped before a qualified result"
            );
            let Some(socket) = socket else {
                return std::future::ready(carried(None, Err(TcpListenerError::Unavailable)));
            };
            assert_eq!(socket.id, 42);
            let outcome = queued
                .pop_front()
                .unwrap_or(Err(TcpListenerError::Unavailable));
            std::future::ready(carried(Some(socket), outcome))
        };
        let returned = reread(deadline(), Some(handle), read).await?;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(returned.id, 42);
        assert!(!dropped.load(Ordering::SeqCst));
        drop(returned);
        assert!(dropped.load(Ordering::SeqCst));

        for refusal in REFUSALS {
            let dropped = Arc::new(AtomicBool::new(false));
            let handle = OwnedHandle {
                id: 7,
                dropped: Arc::clone(&dropped),
            };
            let calls = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&calls);
            let dropped_in_read = Arc::clone(&dropped);
            let read = move |socket: Option<OwnedHandle>| {
                counter.fetch_add(1, Ordering::SeqCst);
                let result = carried(socket, Err(refusal));
                assert!(
                    dropped_in_read.load(Ordering::SeqCst),
                    "qualified refusal {refusal:?} kept the owned socket alive"
                );
                std::future::ready(result)
            };
            let outcome = reread(deadline(), Some(handle), read).await;
            assert!(
                matches!(outcome, Err(ConnectError::OwnershipUnavailable)),
                "{refusal:?}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 1, "{refusal:?}");
            assert!(dropped.load(Ordering::SeqCst), "{refusal:?}");
        }
        Ok(())
    }

    // T-F012-015 / REQ-MODEL-015: a qualified refusal is never read again.
    #[tokio::test]
    async fn t_f012_015_owned_socket_closes_on_a_qualified_refusal() -> Result<(), Box<dyn Error>> {
        for refusal in REFUSALS {
            let (read, calls) = scripted(vec![Err(refusal)]);
            let outcome = reread(deadline(), (), read).await;
            assert!(
                matches!(outcome, Err(ConnectError::OwnershipUnavailable)),
                "{refusal:?}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 1, "{refusal:?}");
        }
        Ok(())
    }

    // T-F012-015 / REQ-MODEL-015: reads that never qualify end at the original
    // deadline, not before, and never produce a qualified socket.
    #[tokio::test]
    async fn t_f012_015_owned_socket_ends_at_the_deadline_when_no_read_qualifies()
    -> Result<(), Box<dyn Error>> {
        let window = Duration::from_millis(250);
        let (read, calls) = scripted(vec![Err(TcpListenerError::IncompleteDescriptorList); 64]);
        let started = Instant::now();
        let outcome = reread(started + window, (), read).await;
        assert!(matches!(outcome, Err(ConnectError::DeadlineExpired)));
        assert!(started.elapsed() >= window);
        assert!(calls.load(Ordering::SeqCst) >= 2);
        Ok(())
    }
}
