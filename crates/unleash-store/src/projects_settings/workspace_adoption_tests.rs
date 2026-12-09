// SPDX-License-Identifier: Apache-2.0
//! REQ-CORE-003, REQ-KNOW-001: workspace paths are explicit and canonical.
#![allow(clippy::unwrap_used)]
use super::*;
use std::os::unix::fs::symlink;
use unleash_testkit::local_test_dir;

fn project(root: &str) -> ProjectRevisionSpec {
    ProjectRevisionSpec {
        project_id: ProjectId::from_u128(0xa011),
        name: "workspace".to_owned(),
        description: String::new(),
        weight: 1,
        primary_root_path: None,
        sources: vec![ProjectSourceSpec {
            kind: "directory".to_owned(),
            path_or_uri: root.to_owned(),
            label: "Dossier".to_owned(),
            read_only: false,
        }],
        repositories: Vec::new(),
        settings_json: serde_json::json!({}),
    }
}

#[test]
fn t_v2_workspace_adoption_root_matches_declared_canonical_source() {
    let source = local_test_dir("workspace-unit-source").unwrap();
    let aliases = local_test_dir("workspace-unit-alias").unwrap();
    let link = aliases.path().join("source");
    symlink(source.path(), &link).unwrap();
    let spec = project(source.path().to_str().unwrap());
    assert_eq!(
        validate_workspace_adoption_root(&spec, link.to_str().unwrap()).unwrap(),
        std::fs::canonicalize(source.path())
            .unwrap()
            .to_str()
            .unwrap()
    );
}

#[test]
fn t_v2_workspace_adoption_rejects_undeclared_and_forbidden_root() {
    let source = local_test_dir("workspace-unit-declared").unwrap();
    let other = local_test_dir("workspace-unit-undeclared").unwrap();
    let forbidden = source.path().join(".claude");
    std::fs::create_dir(&forbidden).unwrap();
    let link = source.path().join("hidden");
    symlink(&forbidden, &link).unwrap();
    let spec = project(source.path().to_str().unwrap());
    for path in [
        other.path().to_str().unwrap(),
        "relative",
        forbidden.to_str().unwrap(),
        link.to_str().unwrap(),
    ] {
        assert!(matches!(
            validate_workspace_adoption_root(&spec, path),
            Err(StoreError::InvalidArgument { .. })
        ));
    }
}
