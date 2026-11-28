// SPDX-License-Identifier: Apache-2.0
//! T-F002-001 / REQ-PERSIST-001.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "Fixture setup and assertions"
)]

use std::sync::Arc;
use std::time::Duration;

use unleash_domain::DaemonMode;
use unleash_platform::{AuthorityLock, PlatformError};
use unleash_store::{StoreConfig, UnleashStore, WriteCriticality};
use unleash_testkit::local_test_dir;

use super::{open_local_store, prepare_local_recovery};

#[tokio::test(flavor = "current_thread")]
async fn cancelled_open_retains_authority_until_opened_store_closes() {
    let limit = Duration::from_secs(5);
    let directory = local_test_dir("startup-cancelled-open").unwrap();
    let data = directory.path().join("data");
    let rendezvous = directory.path().join("rdv");
    let lock = AuthorityLock::acquire_in(&rendezvous, &data).unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (opened_tx, opened_rx) = tokio::sync::oneshot::channel();
    let opening = tokio::spawn(open_local_store(lock, StoreConfig::new(&data), move |cfg| {
        entered_tx.send(()).unwrap();
        release_rx.recv_timeout(limit).unwrap();
        let store = Arc::new(UnleashStore::open_classified(cfg)?);
        assert!(opened_tx.send(Arc::clone(&store)).is_ok());
        Ok(store)
    }));
    tokio::time::timeout(limit, entered_rx).await.unwrap().unwrap();
    opening.abort();
    assert!(matches!(
        tokio::time::timeout(limit, opening).await.unwrap(),
        Err(error) if error.is_cancelled()
    ));
    let held_while_opening = matches!(
        AuthorityLock::acquire_in(&rendezvous, &data),
        Err(PlatformError::DaemonAlreadyRunning { .. }
            | PlatformError::AuthorityAlreadyActive { .. })
    );
    release_tx.send(()).unwrap();
    let opened = tokio::time::timeout(limit, opened_rx).await.unwrap().unwrap();
    let weak = Arc::downgrade(&opened);
    let held_while_store_alive = matches!(
        AuthorityLock::acquire_in(&rendezvous, &data),
        Err(PlatformError::DaemonAlreadyRunning { .. }
            | PlatformError::AuthorityAlreadyActive { .. })
    );
    tokio::task::spawn_blocking(move || drop(opened)).await.unwrap();
    let _successor = tokio::time::timeout(limit, async {
        loop {
            if weak.strong_count() == 0 {
                match AuthorityLock::acquire_in(&rendezvous, &data) {
                    Ok(successor) => break successor,
                    Err(
                        PlatformError::DaemonAlreadyRunning { .. }
                        | PlatformError::AuthorityAlreadyActive { .. },
                    ) => {}
                    Err(error) => panic!("unexpected authority error: {error:?}"),
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(held_while_opening, "cancelled startup released authority during SQLite open");
    assert!(held_while_store_alive, "opened Store outlived its authority");
}

#[tokio::test(flavor = "current_thread")]
async fn cancelled_startup_retains_authority_until_store_closes() {
    let limit = Duration::from_secs(5);
    let directory = local_test_dir("startup-cancelled-owner").unwrap();
    let data = directory.path().join("data");
    let rendezvous = directory.path().join("rdv");
    let lock = AuthorityLock::acquire_in(&rendezvous, &data).unwrap();
    let config = StoreConfig::new(&data);
    let retained = Arc::new(
        tokio::task::spawn_blocking(move || UnleashStore::open(config))
            .await
            .unwrap()
            .unwrap(),
    );
    let weak = Arc::downgrade(&retained);
    let writer = Arc::clone(&retained);
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let gate = tokio::task::spawn_blocking(move || {
        writer.execute_in_writer_tx(WriteCriticality::Normal, move |_, _| {
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(limit).unwrap();
            Ok(())
        })
    });
    tokio::time::timeout(limit, entered_rx)
        .await
        .unwrap()
        .unwrap();

    let mut startup = Box::pin(prepare_local_recovery(
        Arc::clone(&retained),
        lock,
        "fixture-cancelled-startup".into(),
        rendezvous.clone(),
    ));
    tokio::select! {
        biased;
        _ = &mut startup => panic!("startup completed before the writer was released"),
        () = std::future::ready(()) => {}
    }
    drop(startup);
    release_tx.send(()).unwrap();
    tokio::time::timeout(limit, gate)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    // The current-thread runtime has finished the detached preparation once its Store
    // reference is gone. Only the fixture and the closing owner can still hold it.
    tokio::time::timeout(limit, async {
        while weak.strong_count() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let observed = Arc::clone(&retained);
    let state = tokio::task::spawn_blocking(move || observed.daemon_state())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.mode, DaemonMode::Recovering);
    assert_eq!(state.boot_identity, "fixture-cancelled-startup");
    let protected = matches!(
        AuthorityLock::acquire_in(&rendezvous, &data),
        Err(PlatformError::DaemonAlreadyRunning { .. }
            | PlatformError::AuthorityAlreadyActive { .. })
    );
    drop(retained);

    let _successor = tokio::time::timeout(limit, async {
        loop {
            if weak.strong_count() == 0 {
                match AuthorityLock::acquire_in(&rendezvous, &data) {
                    Ok(successor) => break successor,
                    Err(
                        PlatformError::DaemonAlreadyRunning { .. }
                        | PlatformError::AuthorityAlreadyActive { .. },
                    ) => {}
                    Err(error) => panic!("unexpected authority error: {error:?}"),
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        protected,
        "startup released authority while the Store was retained"
    );
}
