// SPDX-License-Identifier: Apache-2.0
//! REQ-TERM-003: expiry cannot cross uncertain input or an unowned child.
//! The host is served in this process and owns the real PTY child.
use super::*;
use crate::{ControlTransferRequest, ControlTransferResponse, ExpiredControlSource};
use unleash_domain::{DispatchId, LeaseId};

const NEXT: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

fn expiry_client(spec: &HostBootstrapSpec) -> HostClient {
    HostClient::connect(
        &spec.runtime_dir.join(HOST_SOCKET_FILENAME),
        spec.process_run_uuid,
        spec.authority_generation,
        spec.daemon_epoch,
        Fence::new(2),
    )
    .unwrap()
}

fn expired_request(spec: &HostBootstrapSpec) -> ControlTransferRequest {
    let client = expiry_client(spec);
    ControlTransferRequest {
        header: client.make_header(
            CommandId::from_u128(0xf011_7180),
            ActionId::from_u128(0xf011_7181),
            Sha256Digest::from_bytes(b"synthetic writer certified expiry"),
        ),
        dispatch_id: DispatchId::from_u128(0xf011_7182),
        initial_context_digest: spec.allocation_context_digest,
        expired_control: Some(ExpiredControlSource {
            previous_lease_id: LeaseId::from_u128(0xf011_7183),
            previous_epoch: spec.daemon_epoch,
            previous_fence: spec.resource_fence,
            expires_at_ms: TimestampMs::new(100),
            observed_at_ms: TimestampMs::new(100),
        }),
        current_secret: SECRET.into(),
        next_secret: NEXT.into(),
    }
}

#[test]
fn t_f011_003_expired_control_never_reconciles_unknown_native_input() {
    let fixture = fixture();
    let mut client = HostClient::connect(
        &fixture.spec.runtime_dir.join(HOST_SOCKET_FILENAME),
        fixture.spec.process_run_uuid,
        fixture.spec.authority_generation,
        fixture.spec.daemon_epoch,
        fixture.spec.resource_fence,
    )
    .unwrap();
    let header = client.make_header(
        CommandId::from_u128(0xf011_7184),
        ActionId::from_u128(0xf011_7185),
        Sha256Digest::from_bytes(b"actual-C5-write\n"),
    );
    assert!(matches!(
        client
            .call(&HostRequest::SendInput {
                header,
                secret: SECRET.into(),
                input_seq: 1,
                payload_bytes: b"actual-C5-write\n".to_vec(),
                now_ms: TimestampMs::new(1),
            })
            .unwrap(),
        HostResponse::Error { .. }
    ));
    assert_eq!(fixture.server.shared.inputs.summary(), (0, vec![1]));
    let manifest = std::fs::read(&fixture.server.shared.manifest_path).unwrap();
    let journal_path = fixture.spec.runtime_dir.join(crate::INPUT_JOURNAL_FILENAME);
    let journal = std::fs::read(&journal_path).unwrap();
    let request = expired_request(&fixture.spec);
    let response = expiry_client(&fixture.spec)
        .transfer_control(&request)
        .unwrap();
    assert!(matches!(
        response,
        ControlTransferResponse::Refused { error }
            if error.reason_code == Some(unleash_protocol::ReasonCode::LaunchOutcomeUnknown)
    ));
    assert_eq!(fixture.server.shared.inputs.summary(), (0, vec![1]));
    assert_eq!(std::fs::read(journal_path).unwrap(), journal);
    assert_eq!(
        std::fs::read(&fixture.server.shared.manifest_path).unwrap(),
        manifest
    );
    assert_eq!(
        fixture.server.shared.auth_generation.load(Ordering::SeqCst),
        1
    );
    assert!(
        fixture
            .server
            .shared
            .last_transfer
            .lock()
            .unwrap()
            .is_none()
    );
    assert_eq!(
        fixture
            .server
            .shared
            .fencing
            .lock()
            .unwrap()
            .current()
            .fence,
        Fence::new(1)
    );
    verify_secret(&fixture.server.shared, SECRET).unwrap();
}

#[test]
fn t_f011_003_expired_control_requires_a_live_anchored_child() {
    let fixture = fixture_with_observer(None);
    let request = expired_request(&fixture.spec);
    fixture
        .server
        .shared
        .anchor
        .stop_and_observe(true, &[])
        .unwrap();
    let response = expiry_client(&fixture.spec)
        .transfer_control(&request)
        .unwrap();
    assert!(matches!(
        response,
        ControlTransferResponse::Refused { error }
            if error.reason_code == Some(unleash_protocol::ReasonCode::IdentityUnverified)
    ));
    assert_eq!(
        fixture.server.shared.auth_generation.load(Ordering::SeqCst),
        1
    );
    assert!(
        fixture
            .server
            .shared
            .last_transfer
            .lock()
            .unwrap()
            .is_none()
    );
    verify_secret(&fixture.server.shared, SECRET).unwrap();
}

#[test]
fn t_f011_003_expired_control_refuses_natural_exit_without_reaping() {
    let fixture = fixture_with_observer(None);
    let mut client = HostClient::connect(
        &fixture.spec.runtime_dir.join(HOST_SOCKET_FILENAME),
        fixture.spec.process_run_uuid,
        fixture.spec.authority_generation,
        fixture.spec.daemon_epoch,
        fixture.spec.resource_fence,
    )
    .unwrap();
    let header = client.make_header(
        CommandId::from_u128(0xf011_7187),
        fixture.spec.action_id,
        Sha256Digest::from_bytes(&[4]),
    );
    // At an empty canonical input line, VEOF makes cat terminate naturally.
    // No Stop, Release, signal or wait/reap supplies the expiry refusal.
    assert!(matches!(
        client
            .call(&HostRequest::SendInput {
                header,
                secret: SECRET.into(),
                input_seq: 1,
                payload_bytes: vec![4],
                now_ms: TimestampMs::new(1),
            })
            .unwrap(),
        HostResponse::InputReceipt { .. }
    ));
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while fixture
        .server
        .shared
        .anchor
        .poll_exit(false)
        .unwrap()
        .is_none()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "owned cat exits after VEOF"
        );
        std::thread::yield_now();
    }
    assert!(!fixture.server.shared.anchor.is_reaped());
    let manifest = std::fs::read(&fixture.server.shared.manifest_path).unwrap();
    let request = expired_request(&fixture.spec);
    let response = expiry_client(&fixture.spec)
        .transfer_control(&request)
        .unwrap();
    assert!(matches!(
        response,
        ControlTransferResponse::Refused { error }
            if error.reason_code == Some(unleash_protocol::ReasonCode::IdentityUnverified)
    ));
    assert!(!fixture.server.shared.anchor.is_reaped());
    assert!(
        fixture
            .server
            .shared
            .anchor
            .poll_exit(false)
            .unwrap()
            .is_some()
    );
    assert_eq!(fixture.server.shared.inputs.summary(), (1, vec![]));
    assert_eq!(
        std::fs::read(&fixture.server.shared.manifest_path).unwrap(),
        manifest
    );
    assert_eq!(
        fixture.server.shared.auth_generation.load(Ordering::SeqCst),
        1
    );
    assert!(
        fixture
            .server
            .shared
            .last_transfer
            .lock()
            .unwrap()
            .is_none()
    );
}

#[test]
fn t_f011_003_expired_control_rejects_another_launch_context_before_rotation() {
    let fixture = fixture_with_observer(None);
    let mut request = expired_request(&fixture.spec);
    request.initial_context_digest = Sha256Digest::from_bytes(b"another allocation");
    let mut client = expiry_client(&fixture.spec);
    assert!(matches!(
        client.transfer_control(&request).unwrap(),
        ControlTransferResponse::Refused { error }
            if error.reason_code == Some(unleash_protocol::ReasonCode::IdentityUnverified)
    ));
    assert_eq!(
        fixture.server.shared.auth_generation.load(Ordering::SeqCst),
        1
    );
    assert!(
        fixture
            .server
            .shared
            .last_transfer
            .lock()
            .unwrap()
            .is_none()
    );
}

#[test]
fn t_f011_003_expired_control_is_not_a_qualified_retirement() {
    let fixture = fixture_with_observer(None);
    let request = crate::ControlReacquisitionRequest {
        transfer: expired_request(&fixture.spec),
        released_by: DispatchId::from_u128(0xf011_7186),
    };
    let response = expiry_client(&fixture.spec)
        .reacquire_released_control(&request)
        .unwrap();
    assert!(matches!(
        response,
        crate::ControlReacquisitionResponse::Refused { error }
            if error.code == unleash_protocol::ErrorCode::InvalidArgument
    ));
    assert_eq!(
        fixture.server.shared.auth_generation.load(Ordering::SeqCst),
        1
    );
    assert!(
        fixture
            .server
            .shared
            .last_transfer
            .lock()
            .unwrap()
            .is_none()
    );
}
