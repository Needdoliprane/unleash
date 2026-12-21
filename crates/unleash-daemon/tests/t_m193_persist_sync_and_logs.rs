// SPDX-License-Identifier: Apache-2.0
//! Tests de régression `Mandat 193 §1.C` :
//! 1. Un fork de ledger détecté par la boucle de synchronisation périodique `unleashd` ne doit
//!    jamais spammer de `warn` `"Échec transitoire de synchronisation SQLite périodique"` toutes
//!    les N secondes : il émet un unique `error` typé (`error_code = "PERSIST_SYNC_LEDGER_FORK"`)
//!    puis entre en veille longue tant que la divergence persiste.
//! 2. Les `error_code` émis par `unleashd` dans `ipc.query.completed` / `ipc.command.completed`
//!    doivent respecter le format canonique `SCREAMING_SNAKE_CASE` du contrat OVPT Logs v2.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_domain::{DaemonInstanceId, RequestId};
use unleash_protocol::{ClientKind, ProtocolVersion, QueryEnvelope};
use unleash_store::persist_sync::{hydrate_from_persist_root, sync_live_snapshot};
use unleash_store::{StoreConfig, UnleashStore};
use unleash_testkit::local_test_dir;

fn is_screaming_snake_case(code: &str) -> bool {
    !code.is_empty()
        && code.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
        && code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

#[test]
fn t_m193_unleashd_fork_stops_transient_warn_spam_and_ipc_error_code_is_screaming_snake_case() {
    let tmp = local_test_dir("m193-unleashd-logs").unwrap();
    let local_a = tmp.path().join("local-a");
    let local_b = tmp.path().join("local-b");
    let persist = tmp.path().join("persist");
    let rdv = tmp.path().join("rdv");
    std::fs::create_dir_all(&rdv).unwrap();
    std::fs::set_permissions(&rdv, std::fs::Permissions::from_mode(0o700)).unwrap();

    // 1. Seed initial ledger in local_a and publish gen1 to persist.
    let store_a = UnleashStore::open(StoreConfig::new(&local_a)).unwrap();
    let (_, prev0, entered0) = store_a
        .enter_daemon_recovery("m193-seed-0", DaemonInstanceId::from_u128(101))
        .unwrap();
    store_a
        .finish_daemon_recovery(prev0, entered0.event_id, Vec::new())
        .unwrap();
    let _g1 = sync_live_snapshot(&local_a, &persist, 2).unwrap();

    // 2. Hydrate local_b from gen1.
    let _ = hydrate_from_persist_root(&persist, &local_b).unwrap();

    // 3. Launch real `unleashd` on local_b with 1s persist-sync interval and JSON logs.
    let mut child = Command::new(env!("CARGO_BIN_EXE_unleashd"))
        .args([
            "--data-root",
            local_b.to_str().unwrap(),
            "--persist-sync-dir",
            persist.to_str().unwrap(),
            "--persist-sync-interval-secs",
            "1",
            "--rendezvous-dir",
            rdv.to_str().unwrap(),
            "--foreground",
        ])
        .env("UNLEASH_LOG_FORMAT", "json")
        .env("UNLEASH_LOG_SERVICE", "unleashd")
        .env("UNLEASH_LOG_LEVEL", "info")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn unleashd");

    let sock_path = rdv.join("daemon.sock");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !sock_path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        sock_path.exists(),
        "daemon.sock introuvable sous {}",
        sock_path.display()
    );

    // 4. Trigger an IPC error (unknown query type -> InvalidArgument) to verify SCREAMING_SNAKE_CASE error_code.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut client = UnleashClient::connect(
            ClientConfig::new(sock_path.clone(), ClientKind::Cli, "0.1.0")
                .with_timeouts(Duration::from_secs(5), Duration::from_secs(5)),
        )
        .await
        .expect("connect unleashd");
        let bad_query = QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x1930_0001),
            query_type: "UnknownQueryForM193Check".to_owned(),
            project_id: None,
            payload: Map::new(),
        };
        let err = client
            .query(&bad_query)
            .await
            .expect_err("unknown query must fail");
        let _ = err;
    });

    // 5. Advance local_a out-of-band by 1 recovery (same seq/epoch as unleashd's local_b boot,
    //    but different event_id -> exact ledger fork!) and promote on persist.
    std::thread::sleep(Duration::from_millis(1200));
    let (_, prev, entered) = store_a
        .enter_daemon_recovery("m193-external-fork-1", DaemonInstanceId::from_u128(501))
        .unwrap();
    store_a
        .finish_daemon_recovery(prev, entered.event_id, Vec::new())
        .unwrap();
    // Simule une promotion externe divergente sur `persist` (ex. Pod concurrent ayant avancé).
    let persist_staging = tmp.path().join("persist-fork-staging");
    let g_fork = sync_live_snapshot(&local_a, &persist_staging, 2).unwrap();
    drop(store_a);
    let dest_gen = persist.join(&g_fork.generation_name);
    std::fs::rename(&g_fork.generation_dir, &dest_gen).unwrap();
    let tmp_link = persist.join(".current.m193.tmp");
    let _ = std::fs::remove_file(&tmp_link);
    std::os::unix::fs::symlink(&g_fork.generation_name, &tmp_link).unwrap();
    std::fs::rename(&tmp_link, persist.join("current")).unwrap();

    // Trigger a local write on unleashd (via status/recovery or just wait for 4 periodic sync cycles of 1s).
    // Even without new writes, `local_data_fingerprint` vs `last_synced_fp`: wait — `last_synced_fp`
    // already matched if initial sync ran! So perform a small mutation on unleashd via IPC so
    // `local_data_fingerprint` changes and periodic sync runs repeatedly!
    rt.block_on(async {
        let mut client = UnleashClient::connect(
            ClientConfig::new(sock_path.clone(), ClientKind::Cli, "0.1.0")
                .with_timeouts(Duration::from_secs(5), Duration::from_secs(5)),
        )
        .await
        .expect("reconnect unleashd");
        let status_query = QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x1930_0002),
            query_type: "GetDaemonStatus".to_owned(),
            project_id: None,
            payload: Map::new(),
        };
        let _ = client.query(&status_query).await;
    });
    // Touch a file inside local_b/artifacts to force fingerprint drift so the periodic sync loop attempts sync on every cycle!
    std::fs::create_dir_all(local_b.join("artifacts")).unwrap();
    std::fs::write(local_b.join("artifacts/m193-trigger.txt"), b"trigger-1").unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    std::fs::write(local_b.join("artifacts/m193-trigger.txt"), b"trigger-22").unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    std::fs::write(local_b.join("artifacts/m193-trigger.txt"), b"trigger-333").unwrap();
    std::thread::sleep(Duration::from_millis(1500));

    // Gracefully stop unleashd (ignore non-zero exit because final_sync sees the injected fork).
    let _ = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let _ = child.wait();

    let stdout = child.stdout.take().unwrap();
    let mut rows: Vec<Value> = Vec::new();
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            rows.push(v);
        }
    }

    let transient_warns: Vec<&Value> = rows
        .iter()
        .filter(|r| {
            r.get("message").and_then(Value::as_str).is_some_and(|m| {
                m.contains("Échec transitoire de synchronisation SQLite périodique")
            })
        })
        .collect();
    assert!(
        transient_warns.is_empty(),
        "aucun warn 'Échec transitoire' ne doit être émis sur un fork permanent (trouvé {}): {transient_warns:#?}",
        transient_warns.len()
    );

    let fork_errors: Vec<&Value> = rows
        .iter()
        .filter(|r| {
            r.get("level").and_then(Value::as_str) == Some("error")
                && r.get("error_code").and_then(Value::as_str) == Some("PERSIST_SYNC_LEDGER_FORK")
        })
        .collect();
    assert_eq!(
        fork_errors.len(),
        1,
        "un fork permanent doit émettre exactement 1 error PERSIST_SYNC_LEDGER_FORK sur la boucle périodique (trouvé {}) ; logs={rows:#?}",
        fork_errors.len()
    );

    let ipc_err_row = rows
        .iter()
        .find(|r| {
            r.get("message").and_then(Value::as_str) == Some("ipc.query.completed")
                && r.get("operation").and_then(Value::as_str) == Some("UnknownQueryForM193Check")
        })
        .unwrap_or_else(|| panic!("log ipc.query.completed manquant : {rows:#?}"));
    let ipc_code = ipc_err_row
        .get("error_code")
        .and_then(Value::as_str)
        .expect("error_code présent sur ipc.query.completed en erreur");
    assert!(
        is_screaming_snake_case(ipc_code),
        "error_code IPC doit être en SCREAMING_SNAKE_CASE (OVPT Logs v2), observé : {ipc_code:?}"
    );
}
