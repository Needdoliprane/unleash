// SPDX-License-Identifier: Apache-2.0
//! Closed wire payloads for `ReconcileProcess` and terminal release disposition events.

use serde::{Deserialize, Deserializer, Serialize, de};
use unleash_domain::{
    ActionId, CommandId, DispatchId, ProcessRunUuid, ReceiptId, Sha256Digest, TerminalId,
};

use crate::ProtocolError;

/// Prefix of the `result_ref` emitted by `attest_terminal_release`.
pub const TERMINAL_RELEASE_HISTORY_RESULT_PREFIX: &str = "terminal-release-history:";

/// Prefix of the `result_ref` emitted by `dispose_terminal_release`.
pub const TERMINAL_RELEASE_DISPOSITION_RESULT_PREFIX: &str = "terminal-release-disposition:";

/// Event type recorded on `terminal_control` when a sealed release is disposed.
pub const TERMINAL_RELEASE_DISPOSITION_EVENT: &str = "TerminalReleaseDispositionRecorded";

/// Build the canonical `result_ref` for a historical release attestation receipt.
#[must_use]
pub fn terminal_release_history_result_ref(action_id: ActionId, dispatch_id: DispatchId) -> String {
    format!("{TERMINAL_RELEASE_HISTORY_RESULT_PREFIX}{action_id}:{dispatch_id}")
}

/// Build the canonical `result_ref` for a terminal release disposition receipt.
#[must_use]
pub fn terminal_release_disposition_result_ref(
    action_id: ActionId,
    dispatch_id: DispatchId,
) -> String {
    format!("{TERMINAL_RELEASE_DISPOSITION_RESULT_PREFIX}{action_id}:{dispatch_id}")
}

/// Closed payload of `ReconcileProcess` (`ipc-command.schema.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReconcileProcessPayload {
    /// Inspect and seal the historical native acknowledgement without mutating control.
    AttestTerminalRelease {
        /// Logical terminal matching `aggregate_id`.
        terminal_id: TerminalId,
        /// Retained physical process generation.
        process_run_uuid: ProcessRunUuid,
        /// Original `ReleaseTerminal` action.
        source_action_id: ActionId,
        /// Unique consumed native dispatch of the retirement action.
        source_dispatch_id: DispatchId,
    },
    /// Dispose an `outcome_unknown` release from its sealed historical attestation fact.
    DisposeTerminalRelease {
        /// Logical terminal matching `aggregate_id`.
        terminal_id: TerminalId,
        /// Retained physical process generation.
        process_run_uuid: ProcessRunUuid,
        /// Original `ReleaseTerminal` action.
        source_action_id: ActionId,
        /// Unique consumed native dispatch of the retirement action.
        source_dispatch_id: DispatchId,
        /// Original `Accepted` receipt of `ReleaseTerminal`.
        source_receipt_id: ReceiptId,
        /// Command identifier of the historical attestation.
        history_command_id: CommandId,
        /// `Completed` receipt of the historical attestation.
        history_receipt_id: ReceiptId,
        /// Exact `terminal-release-history:<action_id>:<dispatch_id>` reference of that receipt.
        history_result_ref: String,
        /// SHA-256 digest (`sha256:<hex64>`) of the sealed observation object.
        #[serde(deserialize_with = "deserialize_prefixed_sha256")]
        observation_object_hash: Sha256Digest,
    },
}

impl ReconcileProcessPayload {
    /// Return the logical terminal targeted by this reconciliation payload.
    #[must_use]
    pub const fn terminal_id(&self) -> TerminalId {
        match self {
            Self::AttestTerminalRelease { terminal_id, .. }
            | Self::DisposeTerminalRelease { terminal_id, .. } => *terminal_id,
        }
    }

    /// Validate closed semantic constraints matching `ipc-command.schema.json` and F011.
    ///
    /// # Errors
    /// Returns [`ProtocolError::Validation`] if any identifier is nil or if
    /// `history_result_ref` does not match the exact source action and dispatch.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::AttestTerminalRelease {
                terminal_id,
                process_run_uuid,
                source_action_id,
                source_dispatch_id,
            } => {
                if [
                    terminal_id.as_uuid(),
                    process_run_uuid.as_uuid(),
                    source_action_id.as_uuid(),
                    source_dispatch_id.as_uuid(),
                ]
                .iter()
                .any(uuid::Uuid::is_nil)
                {
                    return Err(ProtocolError::Validation(
                        "attest_terminal_release forbids nil UUIDs".to_owned(),
                    ));
                }
                Ok(())
            }
            Self::DisposeTerminalRelease {
                terminal_id,
                process_run_uuid,
                source_action_id,
                source_dispatch_id,
                source_receipt_id,
                history_command_id,
                history_receipt_id,
                history_result_ref,
                ..
            } => {
                if [
                    terminal_id.as_uuid(),
                    process_run_uuid.as_uuid(),
                    source_action_id.as_uuid(),
                    source_dispatch_id.as_uuid(),
                    source_receipt_id.as_uuid(),
                    history_command_id.as_uuid(),
                    history_receipt_id.as_uuid(),
                ]
                .iter()
                .any(uuid::Uuid::is_nil)
                {
                    return Err(ProtocolError::Validation(
                        "dispose_terminal_release forbids nil UUIDs".to_owned(),
                    ));
                }
                let expected =
                    terminal_release_history_result_ref(*source_action_id, *source_dispatch_id);
                if *history_result_ref != expected {
                    return Err(ProtocolError::Validation(
                        "history_result_ref does not match source_action_id and source_dispatch_id"
                            .to_owned(),
                    ));
                }
                Ok(())
            }
        }
    }
}

/// Closed payload of `TerminalReleaseDispositionRecorded` (`event.schema.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalReleaseDispositionRecordedPayload {
    /// Original `ReleaseTerminal` action reconciled to `observed_success`.
    pub source_action_id: ActionId,
    /// Unique consumed native dispatch of the retirement action.
    pub source_dispatch_id: DispatchId,
    /// Original `Accepted` receipt of `ReleaseTerminal`.
    pub source_receipt_id: ReceiptId,
    /// `Completed` receipt of the historical attestation command.
    pub history_receipt_id: ReceiptId,
    /// SHA-256 digest (`sha256:<hex64>`) of the sealed observation object.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub observation_object_hash: Sha256Digest,
}

fn deserialize_prefixed_sha256<'de, D>(deserializer: D) -> Result<Sha256Digest, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    let hex = raw
        .strip_prefix("sha256:")
        .ok_or_else(|| de::Error::custom("digest must match ^sha256:[0-9a-f]{64}$"))?;
    Sha256Digest::parse_hex(hex).map_err(de::Error::custom)
}
