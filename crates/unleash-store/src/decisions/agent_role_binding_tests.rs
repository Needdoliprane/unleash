#![expect(
    clippy::unwrap_used,
    reason = "Deterministic SQLite fixtures and assertions"
)]

use super::*;

fn catalogue() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE registry_versions(
             registry_version_id TEXT PRIMARY KEY,entry_kind TEXT,publication_state TEXT,
             scope_kind TEXT,scope_owner_key TEXT,content_hash TEXT);
         CREATE TABLE object_records(object_hash TEXT PRIMARY KEY,state TEXT);
         CREATE TABLE object_references(object_hash TEXT,state TEXT,owner_kind TEXT,
             owner_id TEXT,source_field TEXT);",
    )
    .unwrap();
    conn
}

fn publish(conn: &Connection, id: &str, project: Option<ProjectId>, kind: &str, state: &str) {
    let hash = format!("hash-{id}");
    conn.execute(
        "INSERT INTO registry_versions VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            id,
            kind,
            state,
            if project.is_some() {
                "project"
            } else {
                "global"
            },
            project.map_or("global".into(), |id| id.to_string()),
            hash
        ],
    )
    .unwrap();
    conn.execute("INSERT INTO object_records VALUES(?1,'live')", [&hash])
        .unwrap();
    conn.execute(
        "INSERT INTO object_references VALUES(?1,'live','registry_version',?2,'content_hash')",
        params![hash, id],
    )
    .unwrap();
}

// T-F004-002: exact public references retain the same version and scope as the catalogue.
#[test]
fn t_v2_role_reference_resolves_own_and_global_published_versions() {
    let conn = catalogue();
    let project = ProjectId::from_u128(101);
    for (id, scope) in [("role-project", Some(project)), ("role-global", None)] {
        publish(&conn, id, scope, "role", "published");
        let uuid = crate::registry_studio::deterministic_version_uuid(id).to_string();
        assert_eq!(
            resolve_delegation_role_binding_tx(&conn, project, &uuid).unwrap(),
            id
        );
        assert_eq!(
            resolve_delegation_role_binding_tx(&conn, project, id).unwrap(),
            id
        );
    }
}

// T-F004-002: publication, object retention, kind and project are required together.
#[test]
fn t_v2_role_reference_refuses_foreign_revoked_skill_and_unretained() {
    let conn = catalogue();
    let project = ProjectId::from_u128(101);
    let other = ProjectId::from_u128(102);
    for (id, scope, kind, state) in [
        ("foreign", Some(other), "role", "published"),
        ("revoked", Some(project), "role", "revoked"),
        ("deprecated", Some(project), "role", "deprecated"),
        ("skill", Some(project), "skill", "published"),
        ("unretained", Some(project), "role", "published"),
    ] {
        publish(&conn, id, scope, kind, state);
    }
    conn.execute(
        "UPDATE object_references SET state='tombstone' WHERE owner_id='unretained'",
        [],
    )
    .unwrap();
    for id in [
        "foreign",
        "revoked",
        "deprecated",
        "skill",
        "unretained",
        "missing",
    ] {
        let uuid = crate::registry_studio::deterministic_version_uuid(id).to_string();
        assert!(matches!(
            resolve_delegation_role_binding_tx(&conn, project, &uuid),
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                ..
            })
        ));
    }
}

// Two legal representations must never let a client choose between two retained versions.
#[test]
fn t_v2_role_reference_refuses_ambiguous_public_and_internal_representations() {
    let conn = catalogue();
    let project = ProjectId::from_u128(101);
    let first = "role-project";
    let public_id = crate::registry_studio::deterministic_version_uuid(first).to_string();
    publish(&conn, first, Some(project), "role", "published");
    publish(&conn, &public_id, Some(project), "role", "published");
    assert!(matches!(
        resolve_delegation_role_binding_tx(&conn, project, &public_id),
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            ..
        })
    ));
}
