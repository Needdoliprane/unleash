// SPDX-License-Identifier: Apache-2.0
//! Suite adversaire M58 `unleash-agent-worker` :
//! protocole hérité `v1..v4`, vérification intégrité SHA-256 du manifeste, refus fail-closed
//! sur fence nul / epoch nul / scope vide / permis croisé / champs inconnus et fermeture EOF propre.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::io::Cursor;

use unleash_agent_worker::{
    WorkerActivationReply, WorkerBinding, WorkerBootstrap, WorkerChannelError, WorkerOutputFrame,
    WorkerPermit, WorkerReply, WorkerReplyKind, WorkerWireVersion, run_inherited_channel,
};
use unleash_domain::{
    AgentId, AttemptId, AuthorityGeneration, DaemonEpoch, Fence, InvocationId, LeaseId,
    ReservationId, Revision, SessionId, Sha256Digest,
};
use unleash_protocol::{read_frame, write_frame};
use uuid::Uuid;

fn sample_manifest() -> String {
    String::from(r#"{"schema":"unleash.context-manifest.v1","scope":"project:asterive"}"#)
}

fn sample_binding(manifest_json: &str) -> WorkerBinding {
    WorkerBinding {
        invocation_id: InvocationId::from_u128(1),
        attempt_id: AttemptId::from_u128(2),
        agent_id: AgentId::from_u128(3),
        session_id: SessionId::from_u128(4),
        reservation_id: ReservationId::from_u128(5),
        lease_id: LeaseId::from_u128(6),
        authority_generation: AuthorityGeneration::from_u128(7),
        daemon_epoch: DaemonEpoch::INITIAL,
        fence: Fence::new(1),
        context_manifest_id: Uuid::from_u128(8),
        context_manifest_digest: Sha256Digest::from_bytes(manifest_json.as_bytes()),
        scope_id: String::from("project:asterive"),
        scope_revision: Revision::new(1),
    }
}

fn encode_frame<T: serde::Serialize>(val: &T) -> Vec<u8> {
    let mut buf = Vec::new();
    let bytes = serde_json::to_vec(val).expect("serialize");
    write_frame(&mut buf, &bytes).expect("write_frame");
    buf
}

#[test]
fn m58_01_valid_bootstrap_verify_passes() {
    let manifest = sample_manifest();
    let boot = WorkerBootstrap {
        wire_version: WorkerWireVersion::V1,
        binding: sample_binding(&manifest),
        manifest_json: manifest,
    };
    assert!(boot.verify().is_ok());
}

#[test]
fn m58_02_zero_fence_rejected_as_permit_error() {
    let manifest = sample_manifest();
    let mut binding = sample_binding(&manifest);
    binding.fence = Fence::ZERO;
    let boot = WorkerBootstrap {
        wire_version: WorkerWireVersion::V1,
        binding,
        manifest_json: manifest,
    };
    assert!(matches!(boot.verify(), Err(WorkerChannelError::Permit)));
}

#[test]
fn m58_03_empty_or_whitespace_scope_rejected_as_permit_error() {
    let manifest = sample_manifest();
    let mut binding = sample_binding(&manifest);
    binding.scope_id = String::from("   \t  ");
    let boot = WorkerBootstrap {
        wire_version: WorkerWireVersion::V1,
        binding,
        manifest_json: manifest,
    };
    assert!(matches!(boot.verify(), Err(WorkerChannelError::Permit)));
}

#[test]
fn m58_04_tampered_manifest_digest_rejected_as_manifest_error() {
    let manifest = sample_manifest();
    let boot = WorkerBootstrap {
        wire_version: WorkerWireVersion::V1,
        binding: sample_binding(&manifest),
        manifest_json: String::from(r#"{"schema":"tampered"}"#),
    };
    assert!(matches!(boot.verify(), Err(WorkerChannelError::Manifest)));
}

#[test]
fn m58_05_non_object_manifest_json_rejected_even_with_matching_digest() {
    let manifest = String::from(r#"["not","an","object"]"#);
    let boot = WorkerBootstrap {
        wire_version: WorkerWireVersion::V1,
        binding: sample_binding(&manifest),
        manifest_json: manifest,
    };
    assert!(matches!(boot.verify(), Err(WorkerChannelError::Manifest)));
}

#[test]
fn m58_06_v1_handshake_emits_ready_then_activated_with_real_pid() {
    let manifest = sample_manifest();
    let binding = sample_binding(&manifest);
    let boot = WorkerBootstrap {
        wire_version: WorkerWireVersion::V1,
        binding: binding.clone(),
        manifest_json: manifest,
    };
    let permit = WorkerPermit {
        wire_version: WorkerWireVersion::V1,
        binding: binding.clone(),
    };

    let mut input = encode_frame(&boot);
    input.extend(encode_frame(&permit));
    let mut output = Vec::new();
    run_inherited_channel(Cursor::new(input), &mut output).expect("handshake v1");

    let mut out_cursor = Cursor::new(output);
    let ready_bytes = read_frame(&mut out_cursor)
        .expect("ready frame")
        .expect("some");
    let ready: WorkerReply = serde_json::from_slice(&ready_bytes).expect("ready reply");
    assert_eq!(ready.kind, WorkerReplyKind::Ready);
    assert_eq!(ready.pid, std::process::id());
    assert_eq!(ready.binding, binding);

    let act_bytes = read_frame(&mut out_cursor)
        .expect("act frame")
        .expect("some");
    let act: WorkerActivationReply = serde_json::from_slice(&act_bytes).expect("act reply");
    match act {
        WorkerActivationReply::Ordinary(reply) => {
            assert_eq!(reply.kind, WorkerReplyKind::Activated);
            assert_eq!(reply.pid, std::process::id());
            assert_eq!(reply.binding, binding);
        }
        _ => panic!("expected Ordinary activation reply for v1"),
    }
}

#[test]
fn m58_07_mismatched_permit_attempt_id_rejected_fail_closed() {
    let manifest = sample_manifest();
    let binding = sample_binding(&manifest);
    let mut wrong_binding = binding.clone();
    wrong_binding.attempt_id = AttemptId::from_u128(9999);

    let mut input = encode_frame(&WorkerBootstrap {
        wire_version: WorkerWireVersion::V1,
        binding,
        manifest_json: manifest,
    });
    input.extend(encode_frame(&WorkerPermit {
        wire_version: WorkerWireVersion::V1,
        binding: wrong_binding,
    }));

    let mut output = Vec::new();
    let err = run_inherited_channel(Cursor::new(input), &mut output).unwrap_err();
    assert!(matches!(err, WorkerChannelError::Permit));
}

#[test]
fn m58_08_mismatched_permit_wire_version_rejected_fail_closed() {
    let manifest = sample_manifest();
    let binding = sample_binding(&manifest);
    let mut input = encode_frame(&WorkerBootstrap {
        wire_version: WorkerWireVersion::V1,
        binding: binding.clone(),
        manifest_json: manifest,
    });
    input.extend(encode_frame(&WorkerPermit {
        wire_version: WorkerWireVersion::V2,
        binding,
    }));

    let mut output = Vec::new();
    let err = run_inherited_channel(Cursor::new(input), &mut output).unwrap_err();
    assert!(matches!(err, WorkerChannelError::Permit));
}

#[test]
fn m58_09_immediate_eof_ends_channel_cleanly_without_error() {
    let mut output = Vec::new();
    run_inherited_channel(Cursor::new(Vec::<u8>::new()), &mut output).expect("clean eof");
    assert!(output.is_empty());
}

#[test]
fn m58_10_eof_after_bootstrap_emits_ready_and_exits_without_activation() {
    let manifest = sample_manifest();
    let binding = sample_binding(&manifest);
    let input = encode_frame(&WorkerBootstrap {
        wire_version: WorkerWireVersion::V1,
        binding,
        manifest_json: manifest,
    });
    let mut output = Vec::new();
    run_inherited_channel(Cursor::new(input), &mut output).expect("ready then eof");

    let mut out_cursor = Cursor::new(output);
    let first = read_frame(&mut out_cursor).expect("read").expect("ready");
    let ready: WorkerReply = serde_json::from_slice(&first).expect("parse ready");
    assert_eq!(ready.kind, WorkerReplyKind::Ready);
    assert!(read_frame(&mut out_cursor).expect("eof").is_none());
}

#[test]
fn m58_11_unknown_fields_in_worker_binding_rejected_by_serde() {
    let manifest = sample_manifest();
    let mut val = serde_json::to_value(sample_binding(&manifest)).expect("to_value");
    val["rogue_capability"] = serde_json::json!("root");
    assert!(serde_json::from_value::<WorkerBinding>(val).is_err());
}

#[test]
fn m58_12_worker_output_frame_debug_redacts_payload() {
    let manifest = sample_manifest();
    let frame = WorkerOutputFrame::OutputCandidate {
        wire_version: WorkerWireVersion::V4,
        pid: 42,
        binding: sample_binding(&manifest),
        output_json: String::from(r#"{"secret":"sk-never-appear-in-debug-12345"}"#),
    };
    let dbg = format!("{frame:?}");
    assert!(
        !dbg.contains("sk-never-appear-in-debug"),
        "Debug impl of WorkerOutputFrame must never leak output_json"
    );
}
