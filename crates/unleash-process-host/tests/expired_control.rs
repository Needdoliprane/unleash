// SPDX-License-Identifier: Apache-2.0
//! REQ-TERM-003: authenticated expiry reacquires one existing native PTY.
//! The daemon's durable deadline assertion is synthetic here; the binary,
//! socket, anchored child, capability rotation and refusals are real.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use unleash_domain::{
    ActionId, AuthorityGeneration, CommandId, DaemonEpoch, DispatchId, Fence, HostId, LeaseId,
    ProcessId, ProcessRunUuid, Sha256Digest, TerminalId, TimestampMs,
};
use unleash_platform::{ProcessVerification, inspect_process_identity};
use unleash_process_host::{
    CONTROL_SECRET_FILENAME, ControlTransferRequest, ControlTransferResponse, EnvironmentMode,
    FencingGate, HOST_MANIFEST_FILENAME, HOST_READY_PREFIX, HOST_SOCKET_FILENAME,
    HostBootstrapSpec, HostClient, HostControlSecret, HostManifest, HostRequest, HostResponse,
    IsolationMode, ResourceKind, effective_environment_digest_v1, explicit_environment_v1,
    isolated_child_tmp_dir, load_control_secret, store_control_secret,
};
use unleash_protocol::{ErrorCode, ReasonCode, read_frame, write_frame};
use unleash_testkit::{OwnedChild, local_test_dir};

const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const NEXT: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
const BOUND: Duration = Duration::from_secs(10);

struct Fixture<T> {
    host: OwnedChild,
    spec: HostBootstrapSpec,
    _directory: T,
}

impl<T> Fixture<T> {
    fn client(&self, epoch: u64, fence: u64) -> HostClient {
        HostClient::connect(
            &self.spec.runtime_dir.join(HOST_SOCKET_FILENAME),
            self.spec.process_run_uuid,
            self.spec.authority_generation,
            DaemonEpoch::new(epoch),
            Fence::new(fence),
        )
        .unwrap()
    }

    fn wire(&self, request: &Value) -> Value {
        let mut stream =
            UnixStream::connect(self.spec.runtime_dir.join(HOST_SOCKET_FILENAME)).unwrap();
        stream.set_read_timeout(Some(BOUND)).unwrap();
        stream.set_write_timeout(Some(BOUND)).unwrap();
        write_frame(
            &mut stream,
            &serde_json::to_vec(&json!({"op":"transfer_control_v1", "request":request})).unwrap(),
        )
        .unwrap();
        let response = read_frame(&mut stream)
            .expect("a typed response is required")
            .expect("EOF is not evidence of a native refusal");
        serde_json::from_slice(&response).unwrap()
    }

    fn request(&self) -> Value {
        let client = self.client(1, 2);
        json!({
            "header": client.make_header(
                CommandId::from_u128(0xf011_7101),
                ActionId::from_u128(0xf011_7102),
                Sha256Digest::from_bytes(b"writer-certified-expired-control")
            ),
            "dispatch_id": DispatchId::from_u128(0xf011_7103),
            "initial_context_digest": self.spec.allocation_context_digest,
            "current_secret": SECRET,
            "next_secret": NEXT,
            "expired_control": {
                "previous_lease_id": LeaseId::from_u128(0xf011_7104),
                "previous_epoch": self.spec.daemon_epoch,
                "previous_fence": self.spec.resource_fence,
                "expires_at_ms": TimestampMs::new(100),
                "observed_at_ms": TimestampMs::new(100)
            }
        })
    }

    fn assert_secret(&self, expected: &str) {
        let secret = load_control_secret(&self.spec.control_secret_path).unwrap();
        assert!(
            secret.constant_time_eq(expected),
            "only the expected capability remains active"
        );
    }

    fn stop_owned_child(&self) {
        let Ok(manifest) =
            HostManifest::load_private(&self.spec.runtime_dir.join(HOST_MANIFEST_FILENAME))
        else {
            return;
        };
        let Ok(secret) = load_control_secret(&self.spec.control_secret_path) else {
            return;
        };
        let Ok(mut client) = HostClient::connect(
            &manifest.socket_path,
            manifest.process_run_uuid,
            manifest.authority_generation,
            manifest.daemon_epoch,
            manifest.highest_fence,
        ) else {
            return;
        };
        let header = client.make_header(
            CommandId::from_u128(0xf011_71ff),
            self.spec.action_id,
            Sha256Digest::from_bytes(b"owned-fixture-cleanup"),
        );
        let _ = client.call(&HostRequest::Stop {
            header: header.clone(),
            secret: secret.expose_secret().into(),
            escalate_to_sigkill: true,
            known_descendant_pids: vec![],
        });
        let _ = client.call(&HostRequest::Shutdown {
            header,
            secret: secret.expose_secret().into(),
        });
    }
}

impl<T> Drop for Fixture<T> {
    fn drop(&mut self) {
        // The native host owns its child. Ask that owner to stop/reap before
        // OwnedChild reaps the host, including during an assertion panic.
        self.stop_owned_child();
        let deadline = Instant::now() + BOUND;
        while self.host.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            std::thread::yield_now();
        }
    }
}

fn fixture() -> Fixture<impl std::fmt::Debug> {
    let directory = local_test_dir("f011-expired-control").unwrap();
    let runtime = directory.path().join("runtime");
    unleash_platform::ensure_private_rendezvous_dir(&runtime).unwrap();
    let runtime = runtime.canonicalize().unwrap();
    let host_id = HostId::from_u128(1);
    let environment = BTreeMap::from([("LANG".into(), "C".into())]);
    let expected = effective_environment_digest_v1(
        &explicit_environment_v1(&environment, &isolated_child_tmp_dir(&runtime, &host_id))
            .unwrap(),
    )
    .unwrap();
    let spec = HostBootstrapSpec {
        protocol_version: FencingGate::PROTOCOL_VERSION,
        environment_mode: EnvironmentMode::ExplicitV1,
        expected_effective_environment_digest: expected,
        allocation_context_digest: Sha256Digest::from_bytes(b"expiry native fixture allocation"),
        runtime_dir: runtime.clone(),
        host_id,
        process_id: ProcessId::from_u128(2),
        terminal_id: Some(TerminalId::from_u128(3)),
        process_run_uuid: ProcessRunUuid::from_u128(4),
        authority_generation: AuthorityGeneration::from_u128(5),
        daemon_epoch: DaemonEpoch::new(1),
        resource_fence: Fence::new(1),
        action_id: ActionId::from_u128(6),
        mission_id: None,
        owner_agent_id: None,
        worktree_id: None,
        cwd: runtime.clone(),
        program: "/bin/cat".into(),
        arguments: vec![],
        explicit_env: environment,
        resource_kind: ResourceKind::Pty { rows: 24, cols: 80 },
        isolation_mode: IsolationMode::Standard,
        strict_spec: None,
        isolation_profile_kind: None,
        control_secret_path: runtime.join(CONTROL_SECRET_FILENAME),
        canaries_secret_path: None,
        max_segment_bytes: 1024,
        max_total_log_bytes: 65536,
        max_volatile_bytes: 4096,
    };
    store_control_secret(
        &spec.control_secret_path,
        &HostControlSecret::new(SECRET).unwrap(),
    )
    .unwrap();
    let bootstrap = runtime.join("bootstrap.json");
    unleash_platform::write_private_file_atomic(&bootstrap, &serde_json::to_vec(&spec).unwrap())
        .unwrap();
    let mut fixture = Fixture {
        host: OwnedChild::new(
            Command::new(env!("CARGO_BIN_EXE_unleash-process-host"))
                .arg("--bootstrap")
                .arg(bootstrap)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        ),
        spec,
        _directory: directory,
    };
    let stdout = fixture.host.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let ready = receiver.recv_timeout(BOUND).unwrap().unwrap();
    assert!(ready.starts_with(HOST_READY_PREFIX), "native host is ready");
    fixture
}

#[test]
fn t_f011_003_expired_control_same_epoch_rotates_and_replays_same_child() {
    let fixture = fixture();
    let before =
        HostManifest::load_private(&fixture.spec.runtime_dir.join(HOST_MANIFEST_FILENAME)).unwrap();
    let request = fixture.request();
    let mut old_input = authenticated_old_channel(&fixture, 0xf011_7120);
    let mut old_resize = authenticated_old_channel(&fixture, 0xf011_7121);
    let mut generic = request.clone();
    generic.as_object_mut().unwrap().remove("expired_control");
    let refused = fixture.wire(&generic);
    assert_eq!(refused["kind"], "refused");
    assert_eq!(
        refused["error"]["reason_code"],
        json!(ReasonCode::StaleEpoch)
    );

    let response = fixture.wire(&request);
    assert_eq!(
        response["kind"], "ack",
        "expired control must be reacquired"
    );
    assert_eq!(
        response["ack"]["expired_control"],
        request["expired_control"]
    );
    assert_same_live_child(&fixture, &before, &response);
    fixture.assert_secret(NEXT);
    assert_exact_replay(&fixture, &request, &response);
    assert_revoked_channels(&mut old_input, &mut old_resize);
    assert_stale_native_coordinates(&fixture);
    assert_new_control_input(&fixture);
}

fn authenticated_old_channel<T>(fixture: &Fixture<T>, id: u128) -> HostClient {
    let mut client = fixture.client(1, 1);
    let header = client.make_header(
        CommandId::from_u128(id),
        fixture.spec.action_id,
        Sha256Digest::from_bytes(b"old authenticated native channel"),
    );
    assert!(matches!(
        client
            .call(&HostRequest::Handshake {
                header,
                current_secret: SECRET.into(),
                rotate_to_secret: None,
                require_higher_epoch: false,
            })
            .unwrap(),
        HostResponse::HandshakeAck { .. }
    ));
    client
}

fn assert_same_live_child<T>(fixture: &Fixture<T>, before: &HostManifest, response: &Value) {
    let after =
        HostManifest::load_private(&fixture.spec.runtime_dir.join(HOST_MANIFEST_FILENAME)).unwrap();
    assert_eq!(after.pid, before.pid);
    assert_eq!(after.boot_identity, before.boot_identity);
    assert_eq!(after.start_identity, before.start_identity);
    assert_eq!(after.daemon_epoch, before.daemon_epoch);
    assert_eq!(after.highest_fence, Fence::new(2));
    let identity = inspect_process_identity(before.pid.unwrap()).unwrap();
    assert_eq!(response["ack"]["os_identity"], json!(identity));
    assert!(matches!(
        unleash_platform::verify_process_identity(&identity).unwrap(),
        ProcessVerification::Match
    ));
}

fn assert_exact_replay<T>(fixture: &Fixture<T>, request: &Value, response: &Value) {
    let mut replay = request.clone();
    replay["current_secret"] = json!(NEXT);
    let typed_replay: ControlTransferRequest = serde_json::from_value(replay.clone()).unwrap();
    let expected: ControlTransferResponse = serde_json::from_value(response.clone()).unwrap();
    let mut current = fixture.client(1, 2);
    assert_eq!(current.transfer_control(&typed_replay).unwrap(), expected);
    fixture.assert_secret(NEXT);
    assert_eq!(
        fixture.wire(request)["error"]["code"],
        json!(ErrorCode::AuthenticationFailed)
    );
    // Altering the motive or its source must never retrieve an unrelated ACK.
    for changed in ["previous_lease_id", "expires_at_ms", "observed_at_ms"] {
        let mut divergent = replay.clone();
        divergent["expired_control"][changed] = if changed == "previous_lease_id" {
            json!(LeaseId::from_u128(0xf011_7199))
        } else {
            json!(TimestampMs::new(99))
        };
        assert_eq!(fixture.wire(&divergent)["kind"], "refused", "{changed}");
    }
    let mut changed_motive = replay;
    changed_motive
        .as_object_mut()
        .unwrap()
        .remove("expired_control");
    assert_eq!(fixture.wire(&changed_motive)["kind"], "refused");
    assert_eq!(current.transfer_control(&typed_replay).unwrap(), expected);
}

fn assert_new_control_input<T>(fixture: &Fixture<T>) {
    let mut current = fixture.client(1, 2);
    let header = current.make_header(
        CommandId::from_u128(0xf011_7130),
        fixture.spec.action_id,
        Sha256Digest::from_bytes(b"same child still accepts new control\n"),
    );
    assert!(matches!(
        current
            .call(&HostRequest::SendInput {
                header,
                secret: NEXT.into(),
                input_seq: 1,
                payload_bytes: b"same child still accepts new control\n".to_vec(),
                now_ms: TimestampMs::new(101),
            })
            .unwrap(),
        HostResponse::InputReceipt { .. }
    ));
}

fn assert_revoked_channels(old_input: &mut HostClient, old_resize: &mut HostClient) {
    let header = old_input.make_header(
        CommandId::from_u128(0xf011_7140),
        ActionId::from_u128(0xf011_7141),
        Sha256Digest::from_bytes(b"old-channel-effect-must-be-refused"),
    );
    for response in [
        old_input
            .call(&HostRequest::SendInput {
                header: header.clone(),
                secret: NEXT.into(),
                input_seq: 1,
                payload_bytes: b"must-not-enter-pty".to_vec(),
                now_ms: TimestampMs::new(101),
            })
            .unwrap(),
        old_resize
            .call(&HostRequest::Resize {
                header,
                secret: NEXT.into(),
                rows: 31,
                cols: 99,
            })
            .unwrap(),
    ] {
        assert!(matches!(
            response,
            HostResponse::Error { error } if error.code == ErrorCode::AuthenticationFailed
        ));
    }
}

fn assert_stale_native_coordinates<T>(fixture: &Fixture<T>) {
    for (epoch, fence) in [(1, 1), (0, 100)] {
        let mut stale = fixture.client(epoch, fence);
        let header = stale.make_header(
            CommandId::from_u128(0xf011_7150),
            fixture.spec.action_id,
            Sha256Digest::from_bytes(b"stale native coordinates"),
        );
        assert!(matches!(
            stale.call(&HostRequest::SendInput {
                header,
                secret: NEXT.into(),
                input_seq: 1,
                payload_bytes: b"must-not-enter-pty".to_vec(),
                now_ms: TimestampMs::new(101),
            }).unwrap(),
            HostResponse::Error { error } if error.reason_code == Some(ReasonCode::StaleEpoch)
        ));
    }
}

#[test]
fn t_f011_003_expired_control_source_refusals_do_not_rotate_or_advance() {
    let fixture = fixture();
    let manifest = fixture.spec.runtime_dir.join(HOST_MANIFEST_FILENAME);
    let before = std::fs::read(&manifest).unwrap();
    let original = fixture.request();
    let variants = [
        (
            "previous_epoch",
            json!(DaemonEpoch::new(2)),
            ErrorCode::StaleFence,
        ),
        (
            "previous_fence",
            json!(Fence::new(2)),
            ErrorCode::StaleFence,
        ),
        (
            "observed_at_ms",
            json!(TimestampMs::new(99)),
            ErrorCode::InvalidArgument,
        ),
        ("unexpected", json!(true), ErrorCode::ProtocolIncompatible),
        (
            "previous_lease_id",
            json!("malformed-lease"),
            ErrorCode::ProtocolIncompatible,
        ),
    ];
    for (field, value, code) in variants {
        let mut invalid = original.clone();
        invalid["expired_control"][field] = value;
        let response = fixture.wire(&invalid);
        assert_eq!(response["error"]["code"], json!(code), "{field}");
        assert_eq!(std::fs::read(&manifest).unwrap(), before, "{field}");
        fixture.assert_secret(SECRET);
    }
    for (field, value) in [
        ("daemon_epoch", json!(DaemonEpoch::new(2))),
        ("resource_fence", json!(Fence::new(1))),
    ] {
        let mut invalid = original.clone();
        invalid["header"][field] = value;
        let response = fixture.wire(&invalid);
        assert_eq!(
            response["error"]["reason_code"],
            json!(ReasonCode::StaleEpoch),
            "{field}"
        );
        assert_eq!(std::fs::read(&manifest).unwrap(), before);
    }
    let mut unchanged_capability = original.clone();
    unchanged_capability["next_secret"] = json!(SECRET);
    assert_eq!(
        fixture.wire(&unchanged_capability)["error"]["code"],
        json!(ErrorCode::InvalidArgument)
    );
    assert_eq!(
        fixture.wire(&original)["kind"],
        "ack",
        "refusals retain usable source control"
    );
}
