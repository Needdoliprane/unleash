// SPDX-License-Identifier: Apache-2.0
//! CVE Shield backend tests for `unleash-action-broker` (`M296 Phase 1`).
//!
//! Exercises exhaustive fail-closed `ActionBrokerError` -> `ErrorCode`/`ReasonCode`/`RetryClass`/`IpcError`
//! projections, `From` conversions across security boundaries, and `SecretStore` / `ResolvedSecret`
//! ACL and zero-leakage guarantees (`REQ-SEC-003`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::sync::Arc;

use secrecy::SecretString;
use unleash_action_broker::{
    ActionBrokerError, PlatformKeyringSecretStore, ResolvedSecret, SecretStore, SecretStoreError,
};
use unleash_domain::{
    ActionId, ApprovalScopeId, CommandId, DomainTransitionError, FenceError, IdValidationError,
    Revision, SecretRef,
};
use unleash_platform::{KeyringError, LocalSecureKeyring, PlatformError};
use unleash_protocol::{ErrorCode, ReasonCode, RetryClass, from_json_str_strict};

#[test]
fn cve_shield_action_broker_error_mappings_and_ipc_projection() {
    let cmd_id = CommandId::from_u128(0xAA01);
    let act_id = ActionId::from_u128(0xBB02);
    let scope_id = ApprovalScopeId::from_u128(0xCC03);

    let variants: Vec<(ActionBrokerError, Option<ReasonCode>, ErrorCode)> = vec![
        (
            ActionBrokerError::SecretStoreLocked {
                reason: "locked".into(),
            },
            Some(ReasonCode::SecretStoreLocked),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::SecretStoreUnavailable {
                reason: "down".into(),
            },
            Some(ReasonCode::SecretStoreUnavailable),
            ErrorCode::InternalFailure,
        ),
        (
            ActionBrokerError::SecretAccessDenied {
                reason: "acl".into(),
            },
            Some(ReasonCode::SecretAccessDenied),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::SecretRefNotFound {
                reason: "missing".into(),
            },
            Some(ReasonCode::SecretRefNotFound),
            ErrorCode::NotFoundOrHidden,
        ),
        (
            ActionBrokerError::PolicyDenied {
                reason: "blocked".into(),
                limiting_authorities: vec!["org".into()],
            },
            Some(ReasonCode::PolicyDenied),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::EffectsClassUnknown {
                raw_class: "evil".into(),
            },
            Some(ReasonCode::EffectsClassUnknown),
            ErrorCode::InvalidArgument,
        ),
        (
            ActionBrokerError::GuardDenied {
                reason_code: "DENY".into(),
                detail: "nope".into(),
                decision_ref: Some("dec-1".into()),
            },
            Some(ReasonCode::GuardDenied),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::GuardObligationUnsatisfied {
                reason: "obl".into(),
            },
            Some(ReasonCode::GuardObligationUnsatisfied),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::GuardApprovalRequired {
                approval_scope: scope_id,
                decision_ref: "dec-2".into(),
                reason: "human".into(),
            },
            Some(ReasonCode::GuardApprovalRequired),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::GuardApprovalUnsupported {
                reason: "v1".into(),
            },
            Some(ReasonCode::GuardApprovalUnsupported),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::GuardUnavailable {
                reason: "timeout".into(),
            },
            Some(ReasonCode::GuardUnavailable),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::GuardProtocolUnsupported {
                reason: "v0".into(),
            },
            Some(ReasonCode::GuardProtocolUnsupported),
            ErrorCode::ProtocolIncompatible,
        ),
        (
            ActionBrokerError::SubjectSuspended {
                subject: "agent-1".into(),
                reason: "paused".into(),
            },
            Some(ReasonCode::SubjectSuspended),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::SubjectRevoked {
                subject: "agent-2".into(),
                reason: "revoked".into(),
            },
            Some(ReasonCode::SubjectRevoked),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::IsolationBackendMissing {
                backend: "sandbox".into(),
                remediation: "install".into(),
            },
            Some(ReasonCode::IsolationBackendMissing),
            ErrorCode::IsolationUnavailable,
        ),
        (
            ActionBrokerError::IsolationObligationUnenforceable {
                backend: "sandbox".into(),
                reason: "net".into(),
                remediation: "fix".into(),
            },
            Some(ReasonCode::IsolationObligationUnenforceable),
            ErrorCode::IsolationUnavailable,
        ),
        (
            ActionBrokerError::PermissionExpansionDenied {
                reason: "escalate".into(),
                limiting_authority: "policy".into(),
            },
            Some(ReasonCode::PermissionExpansionDenied),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::ScopeDenied {
                reason: "outside".into(),
            },
            Some(ReasonCode::AccessDenied),
            ErrorCode::ScopeDenied,
        ),
        (
            ActionBrokerError::OperationNotAuthorized {
                operation: "op".into(),
                actor: "u".into(),
            },
            Some(ReasonCode::OperationNotAuthorized),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::StaleFence {
                reason: "gen".into(),
                lineage_mismatch: true,
            },
            Some(ReasonCode::StaleAuthorityGeneration),
            ErrorCode::StaleFence,
        ),
        (
            ActionBrokerError::StaleFence {
                reason: "epoch".into(),
                lineage_mismatch: false,
            },
            Some(ReasonCode::StaleEpoch),
            ErrorCode::StaleFence,
        ),
        (
            ActionBrokerError::OutcomeUnknown {
                action_id: act_id,
                reason: "lost".into(),
            },
            Some(ReasonCode::UnresolvedEffect),
            ErrorCode::OutcomeUnknown,
        ),
        (
            ActionBrokerError::ContractViolation {
                reason: "terminal".into(),
                terminal_immutable: true,
            },
            Some(ReasonCode::TerminalImmutable),
            ErrorCode::ContractViolation,
        ),
        (
            ActionBrokerError::ContractViolation {
                reason: "bad".into(),
                terminal_immutable: false,
            },
            Some(ReasonCode::ContractRejected),
            ErrorCode::ContractViolation,
        ),
        (
            ActionBrokerError::ModelCallsForbidden {
                reason: "inv018".into(),
            },
            Some(ReasonCode::ModelCallsForbidden),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::DataLocalityViolation {
                reason: "cloud".into(),
            },
            Some(ReasonCode::DataLocalityViolation),
            ErrorCode::CapabilityDenied,
        ),
        (
            ActionBrokerError::RevisionConflict {
                current_revision: Revision::new(5),
                expected_revision: Revision::new(4),
            },
            None,
            ErrorCode::RevisionConflict,
        ),
        (
            ActionBrokerError::InvalidArgument {
                reason: "bad".into(),
            },
            None,
            ErrorCode::InvalidArgument,
        ),
        (
            ActionBrokerError::NotFound {
                resource: "x".into(),
            },
            None,
            ErrorCode::NotFoundOrHidden,
        ),
    ];

    for (err, expected_reason, expected_code) in variants {
        assert_eq!(err.reason_code(), expected_reason);
        assert_eq!(err.error_code(), expected_code);
        let ipc = err.to_ipc_error(Some(cmd_id));
        assert_eq!(ipc.code, expected_code);
        assert_eq!(ipc.command_id, Some(cmd_id));
        if matches!(err, ActionBrokerError::RevisionConflict { .. }) {
            assert_eq!(err.retry_class(), RetryClass::AfterRefresh);
            assert_eq!(ipc.current_revision, Some(Revision::new(5)));
        }
    }

    // From<KeyringError> -> SecretStoreError -> ActionBrokerError
    for ke in [
        KeyringError::Locked,
        KeyringError::Unavailable { reason: "u".into() },
        KeyringError::AccessDenied { reason: "a".into() },
        KeyringError::NotFound,
        KeyringError::InvalidReference("bad".into()),
        KeyringError::Io(std::io::Error::other("io")),
    ] {
        let sse = SecretStoreError::from(ke);
        let abe = ActionBrokerError::from(sse);
        assert!(!abe.to_string().is_empty());
    }

    // From<DomainTransitionError>, PlatformError, FenceError, ProtocolError, IdValidationError
    for dte in [
        DomainTransitionError::TerminalImmutable {
            entity: "Action",
            state: "denied".into(),
        },
        DomainTransitionError::CannotRetryOutcomeUnknown,
        DomainTransitionError::PolicyViolation { reason: "p".into() },
        DomainTransitionError::GuardUnavailableFailClosed,
        DomainTransitionError::StaleFence { reason: "s".into() },
        DomainTransitionError::IncomparableLineage,
        DomainTransitionError::AttemptIrreversible {
            state: "ended".into(),
        },
    ] {
        let abe = ActionBrokerError::from(dte);
        assert!(!abe.to_string().is_empty());
    }

    for pe in [
        PlatformError::ForbiddenDocumentationPath {
            path: ".claude/x".into(),
        },
        PlatformError::SymlinkNotAllowed {
            path: "/tmp/link".into(),
        },
        PlatformError::InvalidPath {
            path: "/bad".into(),
            reason: "nul".into(),
        },
        PlatformError::PeerUidMismatch {
            expected_uid: 1000,
            actual_uid: 1001,
        },
    ] {
        let abe = ActionBrokerError::from(pe);
        assert!(!abe.to_string().is_empty());
    }

    assert!(matches!(
        ActionBrokerError::from(FenceError::IncomparableLineage),
        ActionBrokerError::StaleFence {
            lineage_mismatch: true,
            ..
        }
    ));
    assert!(matches!(
        ActionBrokerError::from(FenceError::StaleFence {
            expected_min: 2,
            actual: 1,
        }),
        ActionBrokerError::StaleFence {
            lineage_mismatch: false,
            ..
        }
    ));
    assert!(matches!(
        ActionBrokerError::from(IdValidationError::InvalidUuid("x".into())),
        ActionBrokerError::InvalidArgument { .. }
    ));
    let proto_err = from_json_str_strict::<serde_json::Value>("{").expect_err("bad json");
    assert!(matches!(
        ActionBrokerError::from(proto_err),
        ActionBrokerError::InvalidArgument { .. }
    ));
}

#[test]
fn cve_shield_platform_keyring_secret_store_lifecycle_and_redaction() {
    let keyring = Arc::new(LocalSecureKeyring::new());
    let store = PlatformKeyringSecretStore::new(keyring).clone();
    let secret_ref = SecretRef::new("provider/test/cve-shield-key").expect("secret_ref");

    let canary = "super-secret-broker-canary-12345";
    let resolved = ResolvedSecret::new(SecretString::from(canary.to_owned()));
    assert_eq!(resolved.expose_for_transport(), canary);
    assert_eq!(format!("{resolved:?}"), "ResolvedSecret([REDACTED])");

    store
        .store(&secret_ref, SecretString::from(canary.to_owned()))
        .expect("store secret");
    let st = store.status(&secret_ref).expect("status present");
    assert_eq!(format!("{st:?}"), "Present");

    store.revoke(&secret_ref).expect("revoke secret");
    let st_after = store.status(&secret_ref).expect("status missing");
    assert_eq!(format!("{st_after:?}"), "Missing");
}
