// SPDX-License-Identifier: Apache-2.0
//! Gate de parité inter-surfaces V1 : 58 groupes `PAR-*` et 204 opérations (`REQ-UI-012`, `F015`).
//!
//! Charge `.claude/catalog/operations.json` (autorisé en test d'intégration) et vérifie en une
//! seule passe automatisée :
//! 1. Exactement 204 opérations (`1` handshake, `1` stream, `91` queries, `111` commands),
//!    58 groupes `PAR-*`, 200 opérations client exposées et 4 opérations internes exclues
//!    (`Hello`, `RecordClaim`, `RecordObservation`, `RecordJudgment`).
//! 2. `unleash_protocol::OperationName` en bijection exacte 204/204.
//! 3. `unleash_gui::registry` couvre exactement 58/58 `PAR-*` et 200/200 opérations client.
//! 4. `unleash_tui::spaces::parity` couvre exactement 58/58 `PAR-*` et 200/200 opérations client,
//!    avec ensemble identique à `unleash-gui`.
//! 5. `apps/gui-renderer/src/spaces/registry.ts` déclare exactement 58/58 `PAR-*` et 200/200
//!    opérations client en bijection exacte avec `operations.json`.
//! 6. `unleash-cli` (`unleash op`) résout/accepte toutes les 200/200 opérations client
//!    (`command` + `query` + `stream`) et n'expose aucun code de sortie `1` non documenté.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

#[path = "op_harness.rs"]
mod op_harness;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use op_harness::{TestDaemon, run_unleash, single_document, v4};
use serde_json::{Value, json};
use unleash_domain::Sequence;
use unleash_gui::registry::{
    FORBIDDEN_GUI_OPERATIONS, exposed_gui_operations, exposed_gui_parity_groups,
    tauri_command_name, validate_exposed_operation,
};
use unleash_protocol::{EventCursor, OperationKind, OperationName};
use unleash_tui::spaces::parity::{
    EXCLUDED_INTERNAL_OPERATIONS, PARITY_GROUPS as TUI_PARITY_GROUPS, validate_registry_consistency,
};

const EXPECTED_INTERNAL_OPS: [&str; 4] = [
    "Hello",
    "RecordClaim",
    "RecordJudgment",
    "RecordObservation",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn kind_to_str(kind: OperationKind) -> &'static str {
    match kind {
        OperationKind::Command => "command",
        OperationKind::Query => "query",
        OperationKind::Stream => "stream",
        OperationKind::Handshake => "handshake",
        _ => "unknown",
    }
}

/// Parse la déclaration `PARITY_GROUPS` et `SPACE_DEFINITIONS` de
/// `apps/gui-renderer/src/spaces/registry.ts` sans dépendance regex externe.
fn parse_renderer_registry_ts(
    source: &str,
) -> (BTreeMap<String, BTreeMap<String, String>>, BTreeSet<String>) {
    let groups_start = source
        .find("export const PARITY_GROUPS:")
        .expect("export const PARITY_GROUPS absent de registry.ts");
    let groups_end = source[groups_start..]
        .find("export const PARITY_GROUP_REGISTRY")
        .map(|offset| groups_start + offset)
        .expect("export const PARITY_GROUP_REGISTRY absent de registry.ts");
    let groups_slice = &source[groups_start..groups_end];

    let mut groups: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current_group: Option<String> = None;

    for raw_line in groups_slice.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("id: \"")
            && let Some(end_quote) = rest.find('"')
        {
            let group_id = rest[..end_quote].to_owned();
            if group_id.starts_with("PAR-") {
                let inserted = groups.insert(group_id.clone(), BTreeMap::new());
                assert!(
                    inserted.is_none(),
                    "groupe PAR dupliqué dans registry.ts : {group_id}"
                );
                current_group = Some(group_id);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("[\"")
            && let Some(op_end) = rest.find('"')
        {
            let op_name = rest[..op_end].to_owned();
            let after_op = &rest[op_end + 1..];
            if let Some(kind_start) = after_op.find('"') {
                let after_kind_quote = &after_op[kind_start + 1..];
                if let Some(kind_end) = after_kind_quote.find('"') {
                    let op_kind = after_kind_quote[..kind_end].to_owned();
                    let group_id = current_group
                        .as_deref()
                        .expect("opération trouvée avant un groupe PAR dans registry.ts");
                    groups
                        .get_mut(group_id)
                        .expect("groupe courant")
                        .insert(op_name, op_kind);
                }
            }
        }
    }

    let spaces_start = source
        .find("export const SPACE_DEFINITIONS:")
        .expect("export const SPACE_DEFINITIONS absent de registry.ts");
    let spaces_end = source[spaces_start..]
        .find("export function getSpaceDefinition")
        .map(|offset| spaces_start + offset)
        .expect("export function getSpaceDefinition absent de registry.ts");
    let spaces_slice = &source[spaces_start..spaces_end];

    let mut mapped_in_spaces = BTreeSet::new();
    for raw_line in spaces_slice.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("\"PAR-")
            && let Some(end_quote) = rest.find('"')
        {
            let group_id = format!("PAR-{}", &rest[..end_quote]);
            mapped_in_spaces.insert(group_id);
        }
    }

    (groups, mapped_in_spaces)
}

#[test]
fn t_v1_parity_58_groups_and_204_operations_cross_surface_gate() {
    let root = repo_root();

    // =========================================================================
    // 1. Catalogue `.claude/catalog/operations.json` : 204 ops, 58 PAR, 200 client, 4 internes
    // =========================================================================
    let catalog_raw = fs::read_to_string(root.join(".claude/catalog/operations.json"))
        .expect("lecture .claude/catalog/operations.json");
    let catalog: Value = serde_json::from_str(&catalog_raw).expect("JSON catalogue valide");
    let ops_array = catalog["operations"]
        .as_array()
        .expect("tableau operations dans operations.json");

    assert_eq!(ops_array.len(), 204, "exactement 204 opérations attendues");

    let mut catalog_ops: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
    let mut catalog_groups: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut handshake_count = 0_usize;
    let mut stream_count = 0_usize;
    let mut query_count = 0_usize;
    let mut command_count = 0_usize;

    for entry in ops_array {
        let name = entry["name"].as_str().expect("name").to_owned();
        let kind = entry["kind"].as_str().expect("kind").to_owned();
        match kind.as_str() {
            "handshake" => handshake_count += 1,
            "stream" => stream_count += 1,
            "query" => query_count += 1,
            "command" => command_count += 1,
            other => panic!("kind inattendu pour {name} : {other}"),
        }
        let pgs: BTreeSet<String> = entry["parity_group_ids"]
            .as_array()
            .expect("parity_group_ids")
            .iter()
            .map(|v| v.as_str().expect("PAR id").to_owned())
            .collect();
        for pg in &pgs {
            assert!(pg.starts_with("PAR-"), "identifiant PAR invalide : {pg}");
            catalog_groups
                .entry(pg.clone())
                .or_default()
                .insert(name.clone(), kind.clone());
        }
        let prev = catalog_ops.insert(name.clone(), (kind, pgs));
        assert!(
            prev.is_none(),
            "opération dupliquée dans catalogue : {name}"
        );
    }

    assert_eq!(handshake_count, 1, "1 handshake");
    assert_eq!(stream_count, 1, "1 stream");
    assert_eq!(query_count, 91, "91 queries");
    assert_eq!(command_count, 111, "111 commands");
    assert_eq!(catalog_groups.len(), 58, "exactement 58 groupes PAR-*");

    let catalog_exposed_ops: BTreeSet<String> = catalog_ops
        .iter()
        .filter(|(_, (_, pgs))| !pgs.is_empty())
        .map(|(name, _)| name.clone())
        .collect();
    let catalog_internal_ops: BTreeSet<String> = catalog_ops
        .iter()
        .filter(|(_, (_, pgs))| pgs.is_empty())
        .map(|(name, _)| name.clone())
        .collect();
    let expected_internal_set: BTreeSet<String> = EXPECTED_INTERNAL_OPS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();

    assert_eq!(catalog_exposed_ops.len(), 200, "200 opérations client");
    assert_eq!(
        catalog_internal_ops, expected_internal_set,
        "4 opérations internes exactes"
    );

    let expected_par_ids: BTreeSet<String> = catalog_groups.keys().cloned().collect();

    // =========================================================================
    // 2. `unleash_protocol::OperationName` : bijection exacte 204/204
    // =========================================================================
    let proto_all = OperationName::all_operations();
    assert_eq!(
        proto_all.len(),
        204,
        "OperationName doit compter 204 variantes"
    );
    let mut proto_names = BTreeSet::new();
    for &op in proto_all {
        let name = op.as_str().to_owned();
        let (expected_kind, expected_pgs) = catalog_ops
            .get(&name)
            .unwrap_or_else(|| panic!("OperationName inconnu du catalogue : {name}"));
        assert_eq!(
            kind_to_str(op.kind()),
            expected_kind.as_str(),
            "kind divergent pour {name}"
        );
        let proto_pgs: BTreeSet<String> = op
            .parity_group_ids()
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(
            proto_pgs, *expected_pgs,
            "parity_group_ids divergents pour {name}"
        );
        assert_eq!(
            op.is_exposed_to_gui(),
            !expected_pgs.is_empty(),
            "is_exposed_to_gui divergent pour {name}"
        );
        assert_eq!(
            name.parse::<OperationName>()
                .expect("FromStr OperationName"),
            op
        );
        assert!(
            proto_names.insert(name),
            "doublon dans OperationName::all_operations"
        );
    }
    let catalog_all_names: BTreeSet<String> = catalog_ops.keys().cloned().collect();
    assert_eq!(
        proto_names, catalog_all_names,
        "bijection exacte 204/204 OperationName <-> operations.json"
    );

    // =========================================================================
    // 3. `unleash_gui::registry` : 58/58 PAR-* et 200/200 ops client, 4 internes exclus
    // =========================================================================
    let gui_ops_vec = exposed_gui_operations();
    assert_eq!(
        gui_ops_vec.len(),
        200,
        "unleash-gui doit exposer 200 opérations"
    );
    let gui_ops_set: BTreeSet<String> = gui_ops_vec
        .iter()
        .map(|op| op.as_str().to_owned())
        .collect();
    assert_eq!(
        gui_ops_set, catalog_exposed_ops,
        "unleash-gui doit couvrir exactement les 200 opérations client"
    );

    let gui_par_groups: BTreeSet<String> = exposed_gui_parity_groups()
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        gui_par_groups.len(),
        58,
        "unleash-gui doit couvrir 58 groupes PAR-*"
    );
    assert_eq!(
        gui_par_groups, expected_par_ids,
        "bijection exacte 58/58 PAR-* dans unleash-gui"
    );

    let gui_forbidden_set: BTreeSet<String> = FORBIDDEN_GUI_OPERATIONS
        .iter()
        .map(|op| op.as_str().to_owned())
        .collect();
    assert_eq!(gui_forbidden_set, expected_internal_set);
    for forbidden in &expected_internal_set {
        assert!(!gui_ops_set.contains(forbidden));
        assert!(validate_exposed_operation(forbidden).is_err());
    }
    for &op in &gui_ops_vec {
        assert_eq!(validate_exposed_operation(op.as_str()).expect("valide"), op);
        assert!(tauri_command_name(op).starts_with("op_"));
    }

    // =========================================================================
    // 4. `unleash_tui::spaces::parity` : 58/58 PAR-* et 200/200 ops client, identique à GUI
    // =========================================================================
    validate_registry_consistency().expect("registre TUI interne cohérent");
    assert_eq!(
        TUI_PARITY_GROUPS.len(),
        58,
        "TUI doit déclarer 58 groupes PAR-*"
    );

    let tui_excluded_set: BTreeSet<String> = EXCLUDED_INTERNAL_OPERATIONS
        .iter()
        .map(|op| op.as_str().to_owned())
        .collect();
    assert_eq!(tui_excluded_set, expected_internal_set);

    let mut tui_groups_map: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut tui_ops_set = BTreeSet::new();
    for group in TUI_PARITY_GROUPS {
        let mut group_ops = BTreeMap::new();
        for po in group.operations {
            let name = po.operation.as_str().to_owned();
            let kind = kind_to_str(po.kind).to_owned();
            assert_eq!(
                po.ipc_name,
                tauri_command_name(po.operation),
                "nom IPC TUI/GUI divergent pour {name}"
            );
            assert!(
                !expected_internal_set.contains(&name),
                "opération interne exposée dans TUI : {name}"
            );
            tui_ops_set.insert(name.clone());
            group_ops.insert(name, kind);
        }
        let prev = tui_groups_map.insert(group.id.to_owned(), group_ops);
        assert!(
            prev.is_none(),
            "groupe PAR dupliqué dans TUI : {}",
            group.id
        );
    }
    assert_eq!(
        tui_ops_set.len(),
        200,
        "TUI doit couvrir 200 opérations client"
    );
    assert_eq!(
        tui_ops_set, gui_ops_set,
        "parité stricte opérations TUI == GUI"
    );
    assert_eq!(
        tui_groups_map, catalog_groups,
        "bijection exacte 58/58 groupes PAR-* et opérations TUI <-> operations.json"
    );

    // =========================================================================
    // 5. `apps/gui-renderer/src/spaces/registry.ts` : 58/58 PAR-* et 200/200 ops client
    // =========================================================================
    let renderer_registry_raw =
        fs::read_to_string(root.join("apps/gui-renderer/src/spaces/registry.ts"))
            .expect("lecture apps/gui-renderer/src/spaces/registry.ts");
    let (renderer_groups_map, renderer_space_par_ids) =
        parse_renderer_registry_ts(&renderer_registry_raw);

    assert_eq!(
        renderer_groups_map.len(),
        58,
        "registry.ts doit déclarer exactement 58 groupes PAR-*"
    );
    assert_eq!(
        renderer_groups_map, catalog_groups,
        "bijection exacte 58/58 PAR-* et opérations registry.ts <-> operations.json"
    );
    assert_eq!(
        renderer_space_par_ids, expected_par_ids,
        "les 10 espaces de SPACE_DEFINITIONS doivent couvrir les 58/58 PAR-*"
    );
    let renderer_ops_set: BTreeSet<String> = renderer_groups_map
        .values()
        .flat_map(|ops| ops.keys().cloned())
        .collect();
    assert_eq!(renderer_ops_set.len(), 200);
    assert_eq!(renderer_ops_set, catalog_exposed_ops);
    for forbidden in &expected_internal_set {
        assert!(!renderer_ops_set.contains(forbidden));
    }

    // =========================================================================
    // 6. `unleash-cli` (`unleash op`) : résout et accepte 200/200 opérations client
    //    et n'expose jamais le code de sortie `1` non documenté.
    // =========================================================================
    let daemon = TestDaemon::start();
    let lineage = daemon.authority_generation().to_string();
    let aggregate_str = v4(0x9999).to_string();

    let mut client_commands: Vec<String> = Vec::new();
    let mut client_queries: Vec<String> = Vec::new();
    let mut client_streams: Vec<String> = Vec::new();
    for op_name in &catalog_exposed_ops {
        let (kind, _) = &catalog_ops[op_name];
        match kind.as_str() {
            "command" => client_commands.push(op_name.clone()),
            "query" => client_queries.push(op_name.clone()),
            "stream" => client_streams.push(op_name.clone()),
            other => panic!("genre client inattendu pour {op_name} : {other}"),
        }
    }
    assert_eq!(client_commands.len(), 108);
    assert_eq!(client_queries.len(), 91);
    assert_eq!(client_streams.len(), 1);
    assert_eq!(client_streams[0], "SubscribeEvents");

    // 6a. Exécuter toutes les 108 commandes client via `unleash op command <Op>`
    let first_cmd_id = v4(0x7000).to_string();
    std::thread::scope(|scope| {
        let chunk_size = client_commands.len().div_ceil(4);
        for (chunk_idx, chunk) in client_commands.chunks(chunk_size).enumerate() {
            let socket_path = daemon.socket_path();
            let lineage = lineage.as_str();
            let aggregate_str = aggregate_str.as_str();
            scope.spawn(move || {
                for (local_idx, op_name) in chunk.iter().enumerate() {
                    let global_idx = chunk_idx * chunk_size + local_idx;
                    let cmd_id = v4(0x7000 + u64::try_from(global_idx).unwrap()).to_string();
                    let res = run_unleash(
                        socket_path,
                        &[
                            "op",
                            "command",
                            op_name,
                            "--aggregate",
                            aggregate_str,
                            "--expected-revision",
                            "0",
                            "--command-id",
                            &cmd_id,
                            "--authority-generation",
                            lineage,
                        ],
                    );
                    assert_eq!(
                        res.code,
                        Some(0),
                        "unleash op command {op_name} a échoué : stderr={}",
                        res.stderr
                    );
                    assert_ne!(res.code, Some(1));
                    let doc = single_document(&res.stdout);
                    assert_eq!(doc.get("operation"), Some(&json!(op_name)));
                }
            });
        }
    });

    // 6b. Exécuter toutes les 91 lectures client via `unleash op query <Op>` (y compris GetCommandReceipt)
    let receipt_payload_file = daemon.dir().join("get_command_receipt_payload.json");
    fs::write(
        &receipt_payload_file,
        format!(r#"{{"command_id":"{first_cmd_id}"}}"#),
    )
    .expect("write receipt payload");
    let receipt_payload_arg = format!("@{}", receipt_payload_file.display());

    std::thread::scope(|scope| {
        let chunk_size = client_queries.len().div_ceil(4);
        for chunk in client_queries.chunks(chunk_size) {
            let socket_path = daemon.socket_path();
            let receipt_payload_arg = receipt_payload_arg.as_str();
            scope.spawn(move || {
                for op_name in chunk {
                    let res = if op_name == "GetCommandReceipt" {
                        run_unleash(
                            socket_path,
                            &["op", "query", op_name, "--payload", receipt_payload_arg],
                        )
                    } else {
                        run_unleash(socket_path, &["op", "query", op_name])
                    };
                    assert_eq!(
                        res.code,
                        Some(0),
                        "unleash op query {op_name} a échoué : stderr={}",
                        res.stderr
                    );
                    assert_ne!(res.code, Some(1));
                    let doc = single_document(&res.stdout);
                    assert_eq!(doc.get("operation"), Some(&json!(op_name)));
                }
            });
        }
    });

    // 6c. Exécuter le flux `SubscribeEvents` via `unleash op watch`
    let _ = daemon.emit_event("ParityGatePing", json!({"ok": true}));
    let cursor_arg =
        serde_json::to_string(&EventCursor::new(daemon.stream_id(), Sequence::new(0))).unwrap();
    let mut watch_child = Command::new(env!("CARGO_BIN_EXE_unleash"))
        .arg("--socket")
        .arg(daemon.socket_path())
        .args(["op", "watch", "--after", &cursor_arg])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn unleash op watch");
    let mut reader = BufReader::new(watch_child.stdout.take().expect("stdout"));
    let mut line = String::new();
    reader.read_line(&mut line).expect("read started");
    let started: Value = serde_json::from_str(&line).expect("started JSON");
    assert_eq!(started.get("kind"), Some(&json!("started")));
    line.clear();
    reader.read_line(&mut line).expect("read event");
    let ev: Value = serde_json::from_str(&line).expect("event JSON");
    assert_eq!(ev.get("kind"), Some(&json!("event")));
    drop(reader);
    let _ = daemon.emit_event("ParityGateClose", json!({}));
    let watch_out = watch_child.wait_with_output().expect("wait watch");
    assert_eq!(watch_out.status.code(), Some(0));
    assert_ne!(watch_out.status.code(), Some(1));

    // 6d. Vérifier l'absence de code de sortie `1` non documenté sur les cas d'erreur CLI
    for args in [
        vec![
            "op",
            "query",
            "GetOverview",
            "--payload",
            "inline_forbidden",
        ],
        vec!["--unknown-flag-parity-gate"],
        vec![
            "update",
            "check",
            "--manifest-url",
            "http://evil.invalid/m.json",
            "--public-key-hex",
            "bad",
        ],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_unleash"))
            .arg("--socket")
            .arg(daemon.socket_path())
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .expect("run error case");
        let code = out.status.code();
        assert_eq!(
            code,
            Some(2),
            "usage invalide doit sortir 2 (jamais 1) pour {args:?}"
        );
        assert_ne!(code, Some(1));
    }

    let missing_sock = daemon.dir().join("absent-parity-gate.sock");
    let unavailable = run_unleash(&missing_sock, &["op", "query", "GetOverview"]);
    assert_eq!(unavailable.code, Some(5));
    assert_ne!(unavailable.code, Some(1));
}
