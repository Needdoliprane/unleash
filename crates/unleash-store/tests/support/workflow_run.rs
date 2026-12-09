// SPDX-License-Identifier: Apache-2.0
//! Sources publiées communes aux bancs Store et IPC du run.

#[allow(
    dead_code,
    reason = "Les suites qui partagent cette fixture en utilisent des parties différentes"
)]
#[path = "workflow_task.rs"]
pub(crate) mod workflow_task;

use serde_json::{Value, json};
use unleash_domain::{ActorId, AgentLevel, ProjectId, Revision, RunId, Sha256Digest};
use unleash_protocol::{CommandEnvelope, canonical_sha256, canonicalize_to_vec};
use unleash_store::{CallerAuthority, CallerRole, StoreConfig, UnleashStore, WriteCriticality};

pub(crate) use workflow_task::Fixture;

pub(crate) const RUN: RunId = RunId::from_u128(0x5901);
pub(crate) const PUBLISHED: &str = "fixture.prepared-workflow:v1";

pub(crate) fn prepare(
    config: StoreConfig,
    actor: ActorId,
    role_level: AgentLevel,
    customize: impl FnOnce(&mut Value, &mut Value, ProjectId),
) -> (Fixture, CommandEnvelope, CallerAuthority) {
    prepare_with_role(config, actor, role_level, customize, |_| {})
}

/// Publie la fixture en laissant la suite retoucher le rôle publié.
pub(crate) fn prepare_with_role(
    config: StoreConfig,
    actor: ActorId,
    role_level: AgentLevel,
    customize: impl FnOnce(&mut Value, &mut Value, ProjectId),
    customize_role: impl FnOnce(&mut Value),
) -> (Fixture, CommandEnvelope, CallerAuthority) {
    prepare_fixture(
        config,
        actor,
        role_level,
        customize,
        customize_role,
        |_, _| {},
    )
}

/// Publie la fixture en laissant la suite retoucher le skill d'entrée et le profil de contrat.
#[allow(
    dead_code,
    reason = "Les suites qui partagent cette fixture en utilisent des parties différentes"
)]
pub(crate) fn prepare_with_entry_documents(
    config: StoreConfig,
    actor: ActorId,
    role_level: AgentLevel,
    customize: impl FnOnce(&mut Value, &mut Value, ProjectId),
    customize_entry_documents: impl FnOnce(&mut Value, &mut Value),
) -> (Fixture, CommandEnvelope, CallerAuthority) {
    prepare_fixture(
        config,
        actor,
        role_level,
        customize,
        |_| {},
        customize_entry_documents,
    )
}

/// Publie la fixture en laissant la suite retoucher le rôle publié, le skill d'entrée et le
/// profil de contrat.
#[allow(
    dead_code,
    reason = "Les suites qui partagent cette fixture en utilisent des parties différentes"
)]
pub(crate) fn prepare_with_role_and_entry_documents(
    config: StoreConfig,
    actor: ActorId,
    role_level: AgentLevel,
    customize: impl FnOnce(&mut Value, &mut Value, ProjectId),
    customize_role: impl FnOnce(&mut Value),
    customize_entry_documents: impl FnOnce(&mut Value, &mut Value),
) -> (Fixture, CommandEnvelope, CallerAuthority) {
    prepare_fixture(
        config,
        actor,
        role_level,
        customize,
        customize_role,
        customize_entry_documents,
    )
}

/// Rôle de fixture exécutable sans arbre de travail : seuls ces rôles locaux et fermés de
/// niveau N ont un inventaire d'effets établi (REQ-AGENT-005). Rend faux si le rôle publié ne
/// déclare pas de politique d'arbre de travail ; l'appelant l'affirme.
#[allow(
    dead_code,
    reason = "Les suites qui partagent cette fixture en utilisent des parties différentes"
)]
pub(crate) fn without_worktree(role: &mut Value) -> bool {
    let Some(required) = role.pointer_mut("/scope_policy/worktree_required") else {
        return false;
    };
    *required = json!(false);
    true
}

fn prepare_fixture(
    config: StoreConfig,
    actor: ActorId,
    role_level: AgentLevel,
    customize: impl FnOnce(&mut Value, &mut Value, ProjectId),
    customize_role: impl FnOnce(&mut Value),
    customize_entry_documents: impl FnOnce(&mut Value, &mut Value),
) -> (Fixture, CommandEnvelope, CallerAuthority) {
    let store = UnleashStore::open(config).unwrap();
    let principal = actor.to_string();
    let fixture = Fixture::on_store(store, &principal, actor.clone(), true);
    let mut command = fixture.envelope(21, RUN.as_uuid(), Revision::INITIAL, "CreateRun");
    let project = command.project_id.unwrap();
    let mut workflow: Value = serde_json::from_str(include_str!(
        "../../../../.claude/examples/merge-only-workflow.json"
    ))
    .unwrap();
    let task = workflow.pointer("/body/steps/0").unwrap().clone();
    let workflow_fields = workflow.as_object_mut().unwrap();
    workflow_fields.insert("bindings".to_owned(), json!({
        "developer": {"mode":"fixed","role":{"id":"role.fixture","version":1}},
        "future": {"mode":"late","level":"N","capability_ceiling":[],"contract_profile":{"id":"contract.fixture","version":1}}
    }));
    workflow_fields.insert("body".to_owned(), task);
    let mut scope_document = json!({
        "schema_version": 1,
        "mission_id": fixture.mission,
        "mission_revision": 1,
        "scopes": {"implementation": {"scope_id":"fixture.restricted","scope_revision":7}},
    });
    customize(&mut workflow, &mut scope_document, project);
    let definition = canonicalize_to_vec(&workflow).unwrap();
    let definition_hash = Sha256Digest::from_bytes(&definition);
    fixture.retain_object(&definition, "workflow_version", PUBLISHED, "content_hash");
    fixture
        .store
        .register_workflow_version(PUBLISHED, "published", definition_hash)
        .unwrap();

    let scope_bytes = canonicalize_to_vec(&scope_document).unwrap();
    let scope_hash = Sha256Digest::from_bytes(&scope_bytes);
    fixture.retain_object(
        &scope_bytes,
        "mission",
        &fixture.mission.to_string(),
        "scope_manifest:1",
    );

    let mut role = workflow_task::fixture_role(
        "role.fixture",
        "role-v1-discovery",
        &role_level.to_string(),
        project,
        &principal,
    );
    customize_role(&mut role);
    publish_fixture_version(
        &fixture,
        &principal,
        "role",
        "role.fixture",
        "role-v1",
        &role,
    );
    publish_entry_skill_and_contract(&fixture, &principal, project, customize_entry_documents);
    command.payload = serde_json::from_value(json!({
        "mission_id": fixture.mission,
        "mission_revision": 1,
        "workflow_version_id": PUBLISHED,
        "scope_manifest_hash": scope_hash,
        "predecessor_run_id": null,
        "selection_reason": "selected exact fixture version",
    }))
    .unwrap();
    let caller = CallerAuthority {
        actor_id: actor,
        role: CallerRole::HumanOperator,
    };
    (fixture, command, caller)
}

/// Publie le skill d'entrée et le profil de contrat du contrat R7 courant (REQ-SKILL-005).
fn publish_entry_skill_and_contract(
    fixture: &Fixture,
    principal: &str,
    project: ProjectId,
    customize_entry_documents: impl FnOnce(&mut Value, &mut Value),
) {
    let input = json!({"type":"object"});
    let output = json!({"type":"object"});
    let rule = json!({
        "id":"output-shape", "validator":"json_schema", "phase":"completion",
        "severity":"required", "on_unknown":"block", "parameters":{"target":"output"}
    });
    let mut profile = json!({
        "schema_version":"unleash.contract-profile.v1", "profile_id":"contract.fixture",
        "version":1, "canonicalization":"RFC8785", "allowed_extension_validators":[],
        "input_schema_sha256":canonical_sha256(&input).unwrap().hex(),
        "output_schema_sha256":canonical_sha256(&output).unwrap().hex(),
        "required_rules":[{"id":"output-shape", "sha256":canonical_sha256(&rule).unwrap().hex()}],
        "execution_versions":{
            "compiler":{"id":"workflow-compiler", "version":1},
            "evaluator":{"id":"contract-evaluator", "version":1},
            "validator_catalog":{"id":"validator-catalog", "version":1}
        }
    });
    let mut skill = json!({
        "schema_version":"unleash.skill.v1", "skill_id":"skill.fixture", "version":1,
        "scope":{"kind":"project", "owner_id":project},
        "name":"Check task output", "description":"Validate the shape of a task result.",
        "instructions":"Return a JSON object.", "input_schema":input, "output_schema":output,
        "requested_capabilities":[], "tools":[], "resources":[],
        "acl":{"read_scopes":["project"], "requested_grants":[]},
        "evaluation_policy":{"required_checks":["schema"], "judge_policy":"none"},
        "contract":{"contract_id":"contract.fixture", "version":1, "rules":[rule]},
        "provenance":{"author":principal, "source_uri":null, "license":"Apache-2.0",
                      "discovery_receipt_id":"skill-v1-discovery", "derived_from":[]}
    });
    customize_entry_documents(&mut skill, &mut profile);
    publish_fixture_version(
        fixture,
        principal,
        "skill",
        "skill.fixture",
        "skill-v1",
        &skill,
    );
    publish_fixture_version(
        fixture,
        principal,
        "contract",
        "contract.fixture",
        "contract-v1",
        &profile,
    );
}

pub(crate) fn publish_fixture_version(
    fixture: &Fixture,
    principal: &str,
    kind: &str,
    entry: &str,
    version: &str,
    document: &Value,
) {
    let project = fixture
        .envelope(22, RUN.as_uuid(), Revision::INITIAL, "CreateRun")
        .project_id
        .unwrap();
    publish_scoped_fixture_version(
        fixture,
        principal,
        kind,
        ("project", &project.to_string()),
        entry,
        (version, 1),
        document,
    );
}

pub(crate) fn publish_scoped_fixture_version(
    fixture: &Fixture,
    principal: &str,
    kind: &str,
    scope: (&str, &str),
    entry: &str,
    identity: (&str, u32),
    document: &Value,
) -> Sha256Digest {
    let (version_id, version) = identity;
    publish_scoped_fixture_version_with_references(
        fixture,
        principal,
        kind,
        scope,
        entry,
        &FixtureRegistryVersion {
            version_id,
            version,
            discovery_receipt_id: &format!("{version_id}-discovery"),
            evaluation_report_id: &format!("{version_id}-evaluation"),
        },
        document,
    )
}

pub(crate) struct FixtureRegistryVersion<'a> {
    pub(crate) version_id: &'a str,
    pub(crate) version: u32,
    pub(crate) discovery_receipt_id: &'a str,
    pub(crate) evaluation_report_id: &'a str,
}

/// Installe les références synthétiques de la fixture avec leurs identifiants wire.
pub(crate) fn publish_scoped_fixture_version_with_references(
    fixture: &Fixture,
    principal: &str,
    kind: &str,
    scope: (&str, &str),
    entry: &str,
    identity: &FixtureRegistryVersion<'_>,
    document: &Value,
) -> Sha256Digest {
    let FixtureRegistryVersion {
        version_id,
        version,
        discovery_receipt_id,
        evaluation_report_id,
    } = *identity;
    let bytes = canonicalize_to_vec(document).unwrap();
    let digest = Sha256Digest::from_bytes(&bytes);
    fixture.retain_object(&bytes, "registry_version", version_id, "content_hash");
    let lineage = fixture.store.active_authority_generation().unwrap();
    let (scope_kind, scope_owner) = (scope.0.to_owned(), scope.1.to_owned());
    let (kind, entry, version_id) = (kind.to_owned(), entry.to_owned(), version_id.to_owned());
    let principal = principal.to_owned();
    let discovery = discovery_receipt_id.to_owned();
    let evaluation = evaluation_report_id.to_owned();
    fixture.store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, time| {
        tx.execute(
            "INSERT INTO discovery_receipts
              (discovery_receipt_id,authority_generation,decision,content_hash,created_at_ms)
             VALUES (?1,?2,'reuse',?3,?4)",
            rusqlite::params![discovery,lineage.to_string(),digest.to_string(),time.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO evaluation_reports
              (evaluation_report_id,subject_kind,subject_id,required_checks,judge_policy,result,
               content_hash,created_at_ms)
             VALUES (?1,?2,?3,'[]','fixture','passed',?4,?5)",
            rusqlite::params![evaluation,kind,version_id,digest.to_string(),time.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO registry_entries (entry_kind,scope_kind,scope_owner_key,entry_id,state,revision)
             VALUES (?1,?2,?3,?4,'active',1)
             ON CONFLICT(entry_kind,scope_kind,scope_owner_key,entry_id) DO NOTHING",
            rusqlite::params![kind,scope_kind,scope_owner,entry],
        )?;
        tx.execute(
            "INSERT INTO registry_versions
              (registry_version_id,entry_kind,scope_kind,scope_owner_key,entry_id,version,
               schema_version,content_hash,publication_state,author_principal_id,
               discovery_receipt_id,evaluation_report_id,published_at_ms)
             VALUES (?1,?2,?3,?4,?5,?6,1,?7,'published',?8,?9,?10,?11)",
            rusqlite::params![version_id,kind,scope_kind,scope_owner,entry,version,digest.to_string(),
                              principal,discovery,evaluation,time.as_i64()],
        )?;
        Ok(())
    }).unwrap();
    digest
}
