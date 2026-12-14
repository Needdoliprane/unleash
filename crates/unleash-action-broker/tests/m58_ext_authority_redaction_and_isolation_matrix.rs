// SPDX-License-Identifier: Apache-2.0
//! Suite adversaire M58 `unleash-action-broker` (`F017`, `ADR-10`, `REQ-SEC-001`..`REQ-SEC-011`) :
//! intersection stricte d'autorité, anti-traversée de scopes et `.claude/` (`INV-046`),
//! isolation `strict` fail-closed, cache de décisions borné (`<= 300 s`), rédaction multi-lignes
//! de canaris (`INV-052`) et garde-fous de rétention/purge.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use secrecy::SecretString;
use unleash_action_broker::{
    AuthorityLayer, DecisionCache, DecisionCacheKey, EffectsClass, GuardDecisionRef,
    HostIsolationProbe, IsolationMode, IsolationRequirements, MAX_DECISION_CACHE_TTL,
    ManagedBackupRef, REDACTED_MARKER, RetentionClass, RetentionItem, RetentionItemState,
    RetentionPolicy, ScopeKind, compute_effective_authority, plan_and_execute_purge,
    redact_canaries, validate_no_permission_expansion, validate_path_within_roots,
    verify_isolation_requirements,
};
use unleash_domain::{
    AuthorizationEvaluationId, BackupId, DataLocality, ModelPolicy, ProjectId, Revision,
    Sha256Digest, TimestampMs,
};
use unleash_testkit::{TestIsolationProbe, local_test_dir};

fn restrictive_layer(name: &str, root: PathBuf) -> AuthorityLayer {
    AuthorityLayer {
        layer_name: name.to_owned(),
        allowed_effects: Some(BTreeSet::from([
            EffectsClass::LocalRead,
            EffectsClass::LocalWrite,
        ])),
        denied_effects: BTreeSet::from([EffectsClass::NetworkEgress, EffectsClass::GitRemote]),
        allowed_verbs: Some(BTreeSet::from([
            String::from("fs.read"),
            String::from("fs.write"),
        ])),
        denied_verbs: BTreeSet::from([String::from("net.fetch"), String::from("git.push")]),
        allowed_roots: Some(vec![root]),
        allowed_network_hosts: Some(BTreeSet::new()),
        allowed_secret_refs: Some(BTreeSet::new()),
        model_policy: ModelPolicy::Forbidden,
        data_locality: DataLocality::LocalOnly,
        isolation_mode: IsolationMode::Standard,
        require_action_isolation: false,
        max_scope_kind: ScopeKind::Project,
        allow_delegation: false,
        allow_cross_repository: false,
    }
}

fn sample_cache_key(subject: &str, verb: &str) -> DecisionCacheKey {
    DecisionCacheKey {
        project_id: Some(ProjectId::from_u128(1)),
        subject_key: subject.to_owned(),
        verb: verb.to_owned(),
        effects_class: EffectsClass::LocalRead,
        payload_digest: Sha256Digest::from_bytes(b"payload-v1"),
        policy_revision: Revision::new(1),
        scope_revision: Revision::new(1),
        mapping_profile_id: String::from("none_accepted"),
    }
}

#[test]
fn m58_01_effective_authority_intersection_never_expands_effects_or_verbs() {
    let root = PathBuf::from("/tmp/unleash-m58-auth");
    let project = restrictive_layer("project", root.clone());
    let mut permissive_skill = restrictive_layer("skill", root);
    permissive_skill.allowed_effects = Some(BTreeSet::from([
        EffectsClass::LocalRead,
        EffectsClass::NetworkEgress,
        EffectsClass::GitRemote,
    ]));
    permissive_skill.denied_effects.clear();
    permissive_skill.model_policy = ModelPolicy::AllowedBounded;
    permissive_skill.data_locality = DataLocality::ApprovedRemote;
    permissive_skill.allow_delegation = true;

    let effective = compute_effective_authority(
        Some(ProjectId::from_u128(1)),
        Revision::new(1),
        Revision::new(1),
        &[project, permissive_skill],
    );
    assert!(effective.allows_effect(EffectsClass::LocalRead));
    assert!(!effective.allows_effect(EffectsClass::NetworkEgress));
    assert!(!effective.allows_effect(EffectsClass::GitRemote));
    assert_eq!(effective.model_policy, ModelPolicy::Forbidden);
    assert_eq!(effective.data_locality, DataLocality::LocalOnly);
    assert!(!effective.allow_delegation);
}

#[test]
fn m58_02_permission_expansion_detector_blocks_child_superset() {
    let root = PathBuf::from("/tmp/unleash-m58-exp");
    let ceiling = compute_effective_authority(
        Some(ProjectId::from_u128(2)),
        Revision::new(1),
        Revision::new(1),
        &[restrictive_layer("parent", root)],
    );
    let requested_effects = BTreeSet::from([EffectsClass::LocalRead, EffectsClass::NetworkEgress]);
    let requested_verbs = BTreeSet::from([String::from("fs.read")]);
    let requested_hosts = BTreeSet::new();
    assert!(
        validate_no_permission_expansion(
            &requested_effects,
            &requested_verbs,
            &requested_hosts,
            Some(ModelPolicy::AllowedBounded),
            Some(DataLocality::ApprovedRemote),
            &ceiling,
        )
        .is_err()
    );
}

#[test]
fn m58_03_validate_path_within_roots_blocks_parent_traversal_and_claude_dir() {
    let dir = local_test_dir("m58-broker-roots").expect("test dir");
    let root = dir.path().join("workspace");
    let allowed = root.join("src/main.rs");
    let claude = root.join(".claude/state/secret.json");
    fs::create_dir_all(allowed.parent().unwrap()).expect("mkdir src");
    fs::create_dir_all(claude.parent().unwrap()).expect("mkdir .claude");
    fs::write(&allowed, b"fn main() {}").expect("write main");
    fs::write(&claude, b"{}").expect("write claude");

    assert!(validate_path_within_roots(&allowed, std::slice::from_ref(&root)).is_ok());
    assert!(
        validate_path_within_roots(&claude, std::slice::from_ref(&root)).is_err(),
        "INV-046: .claude/ must never be writable/readable as workspace action target"
    );
    let escaped = root.join("../outside.txt");
    assert!(validate_path_within_roots(&escaped, &[root]).is_err());
}

#[cfg(unix)]
#[test]
fn m58_04_validate_path_within_roots_blocks_symlink_escape() {
    use std::os::unix::fs::symlink;

    let dir = local_test_dir("m58-broker-symlink").expect("test dir");
    let root = dir.path().join("sandbox");
    let outside = dir.path().join("outside-secret.txt");
    fs::create_dir_all(&root).expect("mkdir sandbox");
    fs::write(&outside, b"top-secret").expect("write outside");

    let link = root.join("innocent.txt");
    symlink(&outside, &link).expect("symlink");

    assert!(
        validate_path_within_roots(&link, &[root]).is_err(),
        "symlink escaping allowed root must be blocked"
    );
}

#[test]
fn m58_05_host_isolation_probe_refuses_strict_mode_fail_closed() {
    let probe = HostIsolationProbe;
    let strict_req = IsolationRequirements::strict_default();
    assert!(
        verify_isolation_requirements(&strict_req, &probe).is_err(),
        "HostIsolationProbe without qualified sandbox backend must refuse strict isolation"
    );
}

#[test]
fn m58_06_test_isolation_probe_standard_and_unavailable_enforce_strict_boundary() {
    let available = TestIsolationProbe::standard_available();
    let standard = IsolationRequirements::standard_unconfined();
    assert!(verify_isolation_requirements(&standard, &available).is_ok());

    let strict = IsolationRequirements::strict_default();
    assert!(verify_isolation_requirements(&strict, &available).is_ok());

    let unavailable = HostIsolationProbe;
    assert!(verify_isolation_requirements(&standard, &unavailable).is_ok());
    assert!(verify_isolation_requirements(&strict, &unavailable).is_err());
}

#[test]
fn m58_07_decision_cache_enforces_max_ttl_and_expires_entries() {
    // Demander 1h doit être plafonné à MAX_DECISION_CACHE_TTL (300 s).
    let mut cache = DecisionCache::new(32, Duration::from_secs(3600));
    let key = sample_cache_key("agent:worker-1", "fs.read");
    let decision = GuardDecisionRef::new("dec-m58-1").expect("ref");
    let now_utc = TimestampMs::new(1_767_225_600_000);
    let expiry_utc = TimestampMs::new(now_utc.as_i64() + 3_600_000);
    let t0 = Duration::from_secs(10);

    cache.insert(
        key.clone(),
        AuthorizationEvaluationId::from_u128(10),
        decision,
        Vec::new(),
        Some(expiry_utc),
        now_utc,
        t0,
        vec![String::from("agent:worker-1")],
    );

    assert!(
        cache
            .get(
                &key,
                TimestampMs::new(now_utc.as_i64() + 5_000),
                t0 + Duration::from_secs(5),
            )
            .is_some()
    );
    let past_max = t0 + MAX_DECISION_CACHE_TTL + Duration::from_secs(1);
    assert!(
        cache
            .get(&key, TimestampMs::new(now_utc.as_i64() + 301_000), past_max,)
            .is_none(),
        "cache entry must expire strictly after MAX_DECISION_CACHE_TTL"
    );
}

#[test]
fn m58_08_decision_cache_invalidates_immediately_on_epoch_advance() {
    let mut cache = DecisionCache::new(32, Duration::from_secs(120));
    let key_a = sample_cache_key("agent:revoked", "fs.write");
    let now_utc = TimestampMs::new(1_767_225_600_000);
    let expiry_utc = TimestampMs::new(now_utc.as_i64() + 60_000);
    let t0 = Duration::from_secs(10);

    cache.insert_with_epoch(
        key_a.clone(),
        AuthorizationEvaluationId::from_u128(11),
        GuardDecisionRef::new("dec-epoch-1").expect("ref"),
        Vec::new(),
        Some(expiry_utc),
        now_utc,
        t0,
        vec![String::from("agent:revoked")],
        1,
    );
    assert!(cache.get_for_epoch(&key_a, now_utc, t0, 1).is_some());
    assert!(
        cache.get_for_epoch(&key_a, now_utc, t0, 2).is_none(),
        "epoch increment must evict cached decision immediately"
    );
}

#[test]
fn m58_09_redact_canaries_scrubs_split_and_repeated_secrets() {
    let s1 = SecretString::from("sk-proj-m58-canary-alpha-987654321".to_owned());
    let s2 = SecretString::from("AIzaSyM58CanaryGeminiSecretKey999".to_owned());
    let raw = "req1=sk-proj-m58-canary-alpha-987654321\nreq2=AIzaSyM58Canary\nGeminiSecretKey999\nreq3=sk-proj-m58-canary-alpha-987654321";

    let out = redact_canaries(raw, &[&s1, &s2]);
    assert!(out.redaction_applied);
    assert!(out.redacted_zones_count >= 3);
    assert!(!out.redacted_text.contains("sk-proj-m58-canary"));
    assert!(!out.redacted_text.contains("AIzaSyM58Canary"));
    assert!(!out.redacted_text.contains("GeminiSecretKey999"));
    assert!(out.redacted_text.contains(REDACTED_MARKER));
}

#[test]
fn m58_10_redact_canaries_leaves_clean_text_byte_exact() {
    let s1 = SecretString::from("sk-unused-secret-canary-0000".to_owned());
    let clean = "Astérive Systèmes — audit conformité sans secret.";
    let out = redact_canaries(clean, &[&s1]);
    assert!(!out.redaction_applied);
    assert!(out.is_byte_exact);
    assert_eq!(out.redacted_text, clean);
}

#[test]
fn m58_11_retention_purge_protects_active_and_unknown_outcome_items() {
    let policy = RetentionPolicy::unleash_default_v1();
    let now = TimestampMs::new(1_767_225_600_000 + 60 * 86_400_000);
    let old = TimestampMs::new(1_767_225_600_000);

    let items = vec![
        RetentionItem {
            id: String::from("active-run"),
            class: RetentionClass::ToolAndProcessLogs,
            state: RetentionItemState::ActiveNonTerminal,
            byte_size: 2048,
            contains_sensitive_canaries: false,
        },
        RetentionItem {
            id: String::from("unknown-outcome-action"),
            class: RetentionClass::ModelPayload,
            state: RetentionItemState::OutcomeUnknown,
            byte_size: 2048,
            contains_sensitive_canaries: false,
        },
        RetentionItem {
            id: String::from("pinned-evidence"),
            class: RetentionClass::SealedReports,
            state: RetentionItemState::Pinned,
            byte_size: 4096,
            contains_sensitive_canaries: false,
        },
        RetentionItem {
            id: String::from("expired-diag"),
            class: RetentionClass::DiagnosticLogs,
            state: RetentionItemState::TerminalEligible {
                terminal_at_ms: old,
            },
            byte_size: 1024,
            contains_sensitive_canaries: true,
        },
    ];
    let report = plan_and_execute_purge(&policy, &items, &[], now, "m58 retention test");
    assert_eq!(report.purged_item_ids, vec![String::from("expired-diag")]);
    assert!(
        report
            .preserved_item_ids
            .iter()
            .any(|(id, _)| id == "active-run")
    );
    assert!(
        report
            .preserved_item_ids
            .iter()
            .any(|(id, _)| id == "unknown-outcome-action")
    );
    assert!(
        report
            .preserved_item_ids
            .iter()
            .any(|(id, _)| id == "pinned-evidence")
    );
}

#[test]
fn m58_12_retention_policy_discloses_managed_backup_rotation_window() {
    let policy = RetentionPolicy::unleash_default_v1();
    let now = TimestampMs::new(1_767_225_600_000 + 40 * 86_400_000);
    let bkp_id = BackupId::from_u128(42);
    let backup = ManagedBackupRef {
        backup_id: bkp_id,
        created_at_ms: TimestampMs::new(1_767_225_600_000),
        contains_purged_bytes: true,
    };
    let report = plan_and_execute_purge(&policy, &[], &[backup], now, "m58 backup disclosure");
    assert_eq!(report.affected_managed_backups, vec![bkp_id]);
    assert!(!report.explicit_limits.is_empty());
}
