// SPDX-License-Identifier: Apache-2.0
//! T-F007-006 / REQ-SKILL-006 — exact metadata is independent of the retained skill format.

#![expect(
    clippy::unwrap_used,
    reason = "Shared published workflow fixtures assert their deterministic setup"
)]

#[allow(
    dead_code,
    reason = "This suite uses only exact registry preparation from the shared testkit"
)]
#[path = "support/workflow_run.rs"]
mod workflow_run;

use serde_json::json;
use unleash_domain::{ActorId, AgentLevel};
use unleash_store::{StoreConfig, StoreError, WriteCriticality};
use unleash_testkit::local_test_dir;

const DISCOVERY: &str = "00000000-0000-0000-0000-000000007701";
const EVALUATION: &str = "00000000-0000-0000-0000-000000007702";

fn published_skill(
    config: StoreConfig,
    native: bool,
) -> Result<workflow_run::Fixture, Box<dyn std::error::Error>> {
    let (fixture, _, _) = workflow_run::prepare_with_entry_documents(
        config,
        ActorId::new("metadata-reader")?,
        AgentLevel::N,
        |_, _, _| {},
        |skill, _| {
            *skill
                .pointer_mut("/provenance/discovery_receipt_id")
                .unwrap() = json!(DISCOVERY);
            if native {
                skill["schema_version"] = json!("unleash.skill.v2");
                skill["native_executor"] = json!({"kind": "json_sha256", "version": 1});
            }
        },
    );
    // The shared execution fixture has human-readable receipt keys. This reader
    // exercises the strict registry record, whose retained references are UUIDs.
    fixture.store.execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
        tx.execute(
            "INSERT INTO discovery_receipts(discovery_receipt_id,authority_generation,decision,content_hash,created_at_ms)
             SELECT ?1,authority_generation,decision,content_hash,created_at_ms FROM discovery_receipts
             WHERE discovery_receipt_id='skill-v1-discovery'", [DISCOVERY],
        )?;
        tx.execute(
            "INSERT INTO evaluation_reports(evaluation_report_id,subject_kind,subject_id,required_checks,judge_policy,result,content_hash,created_at_ms)
             SELECT ?1,subject_kind,subject_id,required_checks,judge_policy,result,content_hash,created_at_ms
             FROM evaluation_reports WHERE evaluation_report_id='skill-v1-evaluation'", [EVALUATION],
        )?;
        tx.execute(
            "UPDATE registry_versions SET discovery_receipt_id=?1,evaluation_report_id=?2
             WHERE registry_version_id='skill-v1'", [DISCOVERY, EVALUATION],
        )?;
        Ok(())
    })?;
    Ok(fixture)
}

#[test]
fn t_f007_skill_metadata_preserves_exact_native_versions_and_bytes()
-> Result<(), Box<dyn std::error::Error>> {
    for native in [false, true] {
        let directory = local_test_dir("skill-metadata")?;
        let fixture = published_skill(StoreConfig::new(directory.path()), native)?;
        let snapshot = fixture
            .store
            .get_skill_version_metadata("skill-v1".to_owned())?;
        assert_eq!(snapshot.value.entry_id, "skill.fixture");
        assert_eq!(snapshot.value.version, 1);
        let bytes = fixture
            .store
            .read_verified_object_bytes(snapshot.value.content_hash)?;
        let document: serde_json::Value = serde_json::from_slice(&bytes)?;
        assert_eq!(
            document
                .get("schema_version")
                .and_then(serde_json::Value::as_str),
            Some(if native {
                "unleash.skill.v2"
            } else {
                "unleash.skill.v1"
            })
        );
        assert!(document.get("acl").is_some());
        let reread = fixture
            .store
            .get_skill_version_metadata("skill-v1".to_owned())?;
        assert_eq!(
            reread, snapshot,
            "metadata reads are deterministic and write no event"
        );
        assert_eq!(
            fixture
                .store
                .read_verified_object_bytes(snapshot.value.content_hash)?,
            bytes
        );
        assert!(matches!(
            fixture
                .store
                .get_skill_version_metadata("role-v1".to_owned()),
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            fixture
                .store
                .get_skill_version_metadata("skill-v2".to_owned()),
            Err(StoreError::NotFound(_))
        ));
    }
    Ok(())
}

#[test]
fn t_f007_skill_metadata_rejects_missing_and_corrupted_native_cas()
-> Result<(), Box<dyn std::error::Error>> {
    for missing in [false, true] {
        let directory = local_test_dir("skill-cas")?;
        let fixture = published_skill(StoreConfig::new(directory.path()), true)?;
        let record = fixture
            .store
            .get_skill_version_metadata("skill-v1".to_owned())?
            .value;
        let path: String = fixture.store.read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT relative_path FROM object_records WHERE object_hash = ?1",
                [record.content_hash.to_string()],
                |row| row.get(0),
            )
            .map_err(StoreError::from)
        })?;
        let path = fixture.store.config().artifacts_dir.join(path);
        if missing {
            std::fs::remove_file(path)?;
        } else {
            std::fs::write(path, b"corrupted retained skill")?;
        }
        assert!(matches!(
            fixture
                .store
                .get_skill_version_metadata("skill-v1".to_owned()),
            Err(StoreError::EvidenceUnavailable(_))
        ));
    }
    Ok(())
}
