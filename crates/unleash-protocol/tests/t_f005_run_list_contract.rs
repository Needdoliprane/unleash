// SPDX-License-Identifier: Apache-2.0
//! T-F005-001 / AC-F005-001 / REQ-WF-001 : forme wire de `ListRuns`.
//!
//! Le payload fermé, la page de runs et les fixtures du dossier sont confrontés aux schémas
//! `ipc-query.schema.json` et `ipc-query-response.schema.json`.

#![expect(
    clippy::unwrap_used,
    reason = "Fixtures du dossier et assertions du contrat wire"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde_json::{Value, json};
use unleash_domain::{Revision, RunState, Sequence};
use unleash_protocol::{
    EventCursor, ListRunsPayload, QueryEnvelope, QueryResponse, RunCoverageStatus, RunListEntry,
    RunPage, RunPageCoverage, RunPurpose, from_json_str_strict,
};

const LIST_RUNS_PROJECT: &str = "00000000-0000-4000-8000-000000000010";
const QUERY_FIXTURE: &str = ".claude/examples/ipc-list-runs-query.json";
const RESPONSE_FIXTURE: &str = ".claude/examples/ipc-list-runs-response.json";

fn dossier(relative: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join(relative)).unwrap()
}

fn schema(relative: &str) -> Value {
    serde_json::from_str(&dossier(relative)).unwrap()
}

/// Tous les schémas du dossier, par nom de fichier croissant.
fn dossier_schemas() -> Vec<Value> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.claude/schemas");
    let mut paths: Vec<PathBuf> = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap())
        .collect()
}

/// Validateur du schéma de requête.
fn query_validator() -> jsonschema::Validator {
    build_dossier_validator(&schema(".claude/schemas/ipc-query.schema.json"))
}

/// Validateur d'une définition de la réponse, tous les schémas du dossier étant en registre : la
/// page de runs cite `ipc-query`, et le rapport de validation cite `ipc-command`, `role` et
/// `workflow`.
fn definition_validator(name: &str) -> jsonschema::Validator {
    let response_id = schema(".claude/schemas/ipc-query-response.schema.json")
        .get("$id")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    build_dossier_validator(&json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": format!("{response_id}#/$defs/{name}"),
    }))
}

fn build_dossier_validator(schema: &Value) -> jsonschema::Validator {
    let mut registry = referencing::Registry::new();
    for resource in dossier_schemas() {
        let id = resource
            .get("$id")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        registry = registry.add(id.as_str(), resource).unwrap();
    }
    let registry = registry.prepare().unwrap();
    jsonschema::options()
        .should_validate_formats(true)
        .with_registry(&registry)
        .build(schema)
        .unwrap()
}

/// Enveloppe `ListRuns` du projet et du payload donnés.
fn list_runs(project: &Value, payload: &Value) -> Value {
    json!({
        "protocol_version": "unleash.ipc.v2",
        "request_id": "00000000-0000-4000-8000-000000000001",
        "query_type": "ListRuns",
        "project_id": project,
        "payload": payload,
    })
}

/// Remplace la valeur désignée par un pointeur JSON du document.
fn replace(document: &mut Value, pointer: &str, value: Value) {
    *document.pointer_mut(pointer).unwrap() = value;
}

/// Relit un identifiant de l'exemple du dossier sous sa forme canonique.
fn example_id<Id: FromStr>(text: &str) -> Id
where
    <Id as FromStr>::Err: std::fmt::Debug,
{
    text.parse().unwrap()
}

/// Page de runs de l'exemple de réponse du dossier.
fn example_page() -> RunPage {
    RunPage {
        project_id: example_id("00000000-0000-4000-8000-000000000010"),
        items: vec![RunListEntry {
            run_id: example_id("00000000-0000-4000-8000-000000000021"),
            mission_id: example_id("00000000-0000-4000-8000-000000000031"),
            workflow_version_id: "demo.reconcile.csv:1".to_owned(),
            state: RunState::Prepared,
            revision: Revision::new(1),
            purpose: RunPurpose::Operational,
        }],
        next_cursor: Some("fixture-next-page".to_owned()),
        coverage: RunPageCoverage {
            status: RunCoverageStatus::Complete,
        },
    }
}

// T-F005-001 / AC-F005-001 / REQ-WF-001 : payload fermé et borné.
#[test]
fn t_f005_001_list_runs_payload_is_closed_and_bounded() {
    let query: QueryEnvelope = from_json_str_strict(&dossier(QUERY_FIXTURE)).unwrap();
    let decoded: ListRunsPayload =
        serde_json::from_value(Value::Object(query.payload.clone())).unwrap();
    assert_eq!((decoded.page_size(), decoded.opaque_cursor()), (1, None));
    let wire = query_validator();
    assert!(wire.is_valid(&serde_json::to_value(&query).unwrap()));

    for (payload, page_size, cursor) in [
        (json!({}), 50, None),
        (json!({"opaque_cursor": null}), 50, None),
        (json!({"page_size": 100}), 100, None),
        (
            json!({"page_size": 1, "opaque_cursor": "fixture-next-page"}),
            1,
            Some("fixture-next-page"),
        ),
        (
            json!({"page_size": 1, "opaque_cursor": "AZaz09-_"}),
            1,
            Some("AZaz09-_"),
        ),
    ] {
        let decoded: ListRunsPayload = serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(
            (decoded.page_size(), decoded.opaque_cursor()),
            (page_size, cursor)
        );
        assert!(wire.is_valid(&list_runs(&json!(LIST_RUNS_PROJECT), &payload)));
        let encoded = serde_json::to_value(&decoded).unwrap();
        let again: ListRunsPayload = serde_json::from_value(encoded).unwrap();
        assert_eq!(again, decoded);
    }

    for (payload, refusal) in [
        (json!({"page_size": 0}), "from 1 to 100"),
        (json!({"page_size": 101}), "from 1 to 100"),
        (json!({"opaque_cursor": ""}), "dashes or underscores"),
        (json!({"opaque_cursor": "a.b"}), "dashes or underscores"),
        (json!({"opaque_cursor": "été"}), "dashes or underscores"),
        (
            json!({"opaque_cursor": "a".repeat(513)}),
            "dashes or underscores",
        ),
    ] {
        let refused = serde_json::from_value::<ListRunsPayload>(payload.clone()).unwrap_err();
        assert!(refused.to_string().contains(refusal), "{refused}");
        assert!(!wire.is_valid(&list_runs(&json!(LIST_RUNS_PROJECT), &payload)));
    }
    for payload in [
        json!({"page_size": null}),
        json!({"page_size": -1}),
        json!({"page_size": "1"}),
        json!({"opaque_cursor": 7}),
        json!({"unknown": 1}),
    ] {
        assert!(serde_json::from_value::<ListRunsPayload>(payload.clone()).is_err());
        assert!(!wire.is_valid(&list_runs(&json!(LIST_RUNS_PROJECT), &payload)));
    }
    // Le projet de la liste est obligatoire et non nul.
    for project in [Value::Null, json!("00000000-0000-0000-0000-000000000000")] {
        assert!(!wire.is_valid(&list_runs(&project, &json!({"page_size": 1}))));
    }
}

// T-F005-001 / AC-F005-001 / REQ-WF-001 : la page garde la version engagée de chaque run.
#[test]
fn t_f005_001_list_runs_page_matches_the_wire_contract() {
    let fixture: Value = serde_json::from_str(&dossier(RESPONSE_FIXTURE)).unwrap();
    let validator = definition_validator("workflow_run_list_response");
    assert!(validator.is_valid(&fixture));
    let response: QueryResponse = from_json_str_strict(&dossier(RESPONSE_FIXTURE)).unwrap();
    assert_eq!(serde_json::to_value(&response).unwrap(), fixture);

    let page = example_page();
    assert_eq!(
        serde_json::to_value(&page).unwrap(),
        *fixture.get("result").unwrap()
    );
    let built = serde_json::to_value(QueryResponse {
        request_id: example_id("00000000-0000-4000-8000-000000000001"),
        watermark: Some(EventCursor::new(
            example_id("00000000-0000-4000-8000-000000000006"),
            Sequence::new(42),
        )),
        result: serde_json::to_value(&page).unwrap(),
    })
    .unwrap();
    assert_eq!(built, fixture);

    // Le filigrane de la lecture fait partie de la réponse.
    let mut unmarked = built.clone();
    unmarked.as_object_mut().unwrap().remove("watermark");
    assert!(!validator.is_valid(&unmarked));

    // Une page vide termine la liste ; un curseur garde la forme fermée du contrat.
    let mut trailing = built.clone();
    replace(&mut trailing, "/result/items", json!([]));
    assert!(!validator.is_valid(&trailing));
    for cursor in [json!("a.b"), json!(""), json!("a".repeat(513))] {
        let mut deviant = built.clone();
        replace(&mut deviant, "/result/next_cursor", cursor);
        assert!(!validator.is_valid(&deviant));
    }
    // Les états, la finalité, la couverture et les champs sont fermés, pour le schéma et le DTO.
    for (pointer, value) in [
        ("/result/coverage/status", json!("partial")),
        ("/result/items/0/state", json!("unknown")),
        ("/result/items/0/purpose", json!("test")),
        ("/result/items/0/revision", json!(-1)),
    ] {
        let mut deviant = built.clone();
        replace(&mut deviant, pointer, value);
        assert!(!validator.is_valid(&deviant), "champ accepté : {pointer}");
        let page = deviant.get("result").unwrap().clone();
        assert!(
            serde_json::from_value::<RunPage>(page).is_err(),
            "DTO accepté : {pointer}"
        );
    }
    let mut counted = built.clone();
    counted
        .get_mut("result")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .insert("total".to_owned(), json!(1));
    assert!(!validator.is_valid(&counted));
    assert!(serde_json::from_value::<RunPage>(counted.get("result").unwrap().clone()).is_err());

    // La fin de liste est une page vide sans curseur, et elle fait l'aller-retour.
    let ended = RunPage {
        items: Vec::new(),
        next_cursor: None,
        ..example_page()
    };
    let mut expected = built.clone();
    replace(&mut expected, "/result/items", json!([]));
    replace(&mut expected, "/result/next_cursor", Value::Null);
    let ended = serde_json::to_value(QueryResponse {
        request_id: example_id("00000000-0000-4000-8000-000000000001"),
        watermark: Some(EventCursor::new(
            example_id("00000000-0000-4000-8000-000000000006"),
            Sequence::new(42),
        )),
        result: serde_json::to_value(&ended).unwrap(),
    })
    .unwrap();
    assert_eq!(ended, expected);
    assert!(validator.is_valid(&ended));
}

#[test]
fn t_f005_001_list_runs_dto_rejects_invalid_pages() {
    let validator = definition_validator("workflow_run_list_response");
    let mut response: Value = serde_json::from_str(&dossier(RESPONSE_FIXTURE)).unwrap();
    let page = response.get("result").unwrap().clone();
    let entry = page.pointer("/items/0").unwrap();

    let mut missing_cursor = page.clone();
    missing_cursor
        .as_object_mut()
        .unwrap()
        .remove("next_cursor");
    let mut invalid_pages = vec![("curseur absent", missing_cursor)];
    for (case, pointer, value) in [
        ("curseur vide", "/next_cursor", json!("")),
        ("curseur avec ponctuation", "/next_cursor", json!("a.b")),
        ("curseur non ASCII", "/next_cursor", json!("été")),
        (
            "curseur de 513 octets",
            "/next_cursor",
            json!("a".repeat(513)),
        ),
        ("page vide avec curseur", "/items", json!([])),
        (
            "page de 101 entrées",
            "/items",
            json!(vec![entry.clone(); 101]),
        ),
        (
            "projet nul",
            "/project_id",
            json!("00000000-0000-0000-0000-000000000000"),
        ),
        ("version vide", "/items/0/workflow_version_id", json!("")),
        (
            "révision au-delà de la borne",
            "/items/0/revision",
            json!(9_007_199_254_740_992_u64),
        ),
    ] {
        let mut invalid = page.clone();
        replace(&mut invalid, pointer, value);
        invalid_pages.push((case, invalid));
    }

    let mut accepted = Vec::new();
    for (case, invalid) in invalid_pages {
        replace(&mut response, "/result", invalid.clone());
        assert!(!validator.is_valid(&response), "le schéma accepte {case}");
        if serde_json::from_value::<RunPage>(invalid).is_ok() {
            accepted.push(case);
        }
    }
    assert!(
        accepted.is_empty(),
        "le DTO accepte ces cas invalides {accepted:?}"
    );
}

#[test]
fn t_f005_001_list_runs_dto_preserves_valid_page_boundaries() {
    let validator = definition_validator("workflow_run_list_response");
    let mut response: Value = serde_json::from_str(&dossier(RESPONSE_FIXTURE)).unwrap();
    let mut first = response.pointer("/result/items/0").unwrap().clone();
    replace(&mut first, "/revision", json!(0));
    let mut last = first.clone();
    replace(&mut last, "/revision", json!(9_007_199_254_740_991_u64));

    for (case, items, cursor) in [
        ("page de fin vide", json!([]), Value::Null),
        ("page de fin non vide", json!([first.clone()]), Value::Null),
        ("curseur d'un octet", json!([first]), json!("_")),
        (
            "page de taille maximale",
            json!(vec![last; 100]),
            json!("AZaz09-_".repeat(64)),
        ),
    ] {
        replace(&mut response, "/result/items", items);
        replace(&mut response, "/result/next_cursor", cursor);
        assert!(validator.is_valid(&response), "le schéma refuse {case}");
        let expected = response.get("result").unwrap();
        let decoded: RunPage = serde_json::from_value(expected.clone()).unwrap();
        assert_eq!(&serde_json::to_value(decoded).unwrap(), expected, "{case}");
    }
}

#[test]
fn t_f005_001_list_runs_dto_requires_objects() {
    let validator = definition_validator("workflow_run_list_response");
    let fixture: Value = serde_json::from_str(&dossier(RESPONSE_FIXTURE)).unwrap();
    let page = fixture.get("result").unwrap();
    let entry = page.pointer("/items/0").unwrap();
    let page_array = json!([
        page.get("project_id").unwrap(),
        page.get("items").unwrap(),
        page.get("next_cursor").unwrap(),
        page.get("coverage").unwrap(),
    ]);
    let entry_array = json!([
        entry.get("run_id").unwrap(),
        entry.get("mission_id").unwrap(),
        entry.get("workflow_version_id").unwrap(),
        entry.get("state").unwrap(),
        entry.get("revision").unwrap(),
        entry.get("purpose").unwrap(),
    ]);
    let coverage_array = json!([page.pointer("/coverage/status").unwrap()]);

    let mut accepted = Vec::new();
    for (pointer, array, accepted_alone) in [
        ("/result", page_array, false),
        (
            "/result/items/0",
            entry_array.clone(),
            serde_json::from_value::<RunListEntry>(entry_array).is_ok(),
        ),
        (
            "/result/coverage",
            coverage_array.clone(),
            serde_json::from_value::<RunPageCoverage>(coverage_array).is_ok(),
        ),
    ] {
        let mut response = fixture.clone();
        replace(&mut response, pointer, array);
        assert!(
            !validator.is_valid(&response),
            "le schéma accepte {pointer}"
        );
        let result = response.get("result").unwrap().clone();
        let accepted_in_page = serde_json::from_value::<RunPage>(result).is_ok();
        if accepted_alone || accepted_in_page {
            accepted.push(pointer);
        }
    }
    assert!(
        accepted.is_empty(),
        "le DTO accepte ces tableaux positionnels {accepted:?}"
    );
}
