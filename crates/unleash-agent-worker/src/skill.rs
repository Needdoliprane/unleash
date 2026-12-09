// SPDX-License-Identifier: Apache-2.0
//! Pinned entry skill receipt and native execution on the private worker channel.

use std::{fmt, io::Write, marker::PhantomData};

use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::json;
use unleash_domain::{ProjectId, Sha256Digest, skill::is_supported_skill_format};
use unleash_protocol::{canonical_sha256, parse_json_value_strict};

use super::{
    WorkerBinding, WorkerChannelError, WorkerOutputFrame, WorkerReply, WorkerReplyKind, WorkerTask,
    WorkerWireVersion, require_matching_permit, send,
};

// Registry version numbers use the JSON safe integer range in skill.schema.json.
const MAX_SKILL_VERSION: u64 = (1 << 53) - 1;
const MAX_SKILL_ID_BYTES: usize = 128;

impl WorkerWireVersion {
    /// Select the private skill protocol from the original bytes of a pinned bundle.
    ///
    /// # Errors
    /// Refuses malformed JSON, unknown skill formats and unsupported native executors.
    pub fn for_pinned_skill(bytes: &[u8]) -> Result<Self, WorkerChannelError> {
        let text = std::str::from_utf8(bytes).map_err(|_| WorkerChannelError::Message)?;
        let bundle = parse_json_value_strict(text).map_err(|_| WorkerChannelError::Message)?;
        if !is_supported_skill_format(&bundle) {
            return Err(WorkerChannelError::Message);
        }
        Ok(if bundle.get("native_executor").is_some() {
            Self::V4
        } else {
            Self::V3
        })
    }
}

/// Permit carrying the pinned task and its exact entry skill.
#[derive(Deserialize, Serialize)]
#[serde(transparent)]
pub struct WorkerSkillPermit(WireObject<SkillPermitFields>);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SkillPermitFields {
    wire_version: WorkerWireVersion,
    binding: WorkerBinding,
    workflow_task: WorkerTask,
    entry_skill: WireObject<EntrySkillFields>,
}

/// Retained publication coordinates and original UTF-8 text for a skill permit.
pub struct WorkerEntrySkill(EntrySkillFields);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct EntrySkillFields {
    pin: WireObject<EntrySkillPin>,
    bundle_json: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct EntrySkillPin {
    entry_kind: EntrySkillKind,
    entry_id: WorkerSkillEntryKey,
    scope: EntrySkillScope,
    version: u64,
    registry_version_id: WorkerSkillVersionKey,
    #[serde(deserialize_with = "canonical_digest")]
    content_hash: Sha256Digest,
    byte_length: usize,
}

/// Logical identifier of the entry skill in its registry scope.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct WorkerSkillEntryKey(String);

impl TryFrom<String> for WorkerSkillEntryKey {
    type Error = WorkerChannelError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if valid_skill_id(&value) {
            Ok(Self(value))
        } else {
            Err(WorkerChannelError::Message)
        }
    }
}

impl<'de> Deserialize<'de> for WorkerSkillEntryKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::try_from(String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

/// Opaque key of the published registry version carrying the entry skill.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct WorkerSkillVersionKey(String);

impl TryFrom<String> for WorkerSkillVersionKey {
    type Error = WorkerChannelError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.trim().is_empty() {
            Err(WorkerChannelError::Message)
        } else {
            Ok(Self(value))
        }
    }
}

impl<'de> Deserialize<'de> for WorkerSkillVersionKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::try_from(String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

// Require objects in the skill permit before applying the derived field checks.
#[derive(Debug, Serialize)]
#[serde(transparent)]
struct WireObject<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for WireObject<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for ObjectVisitor<T> {
            type Value = WireObject<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(map)).map(WireObject)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum EntrySkillKind {
    Skill,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum EntrySkillScope {
    // The registry represents the global owner with an explicit JSON null.
    Global { owner_id: () },
    Project { owner_id: ProjectId },
}

/// Both digests expected from the worker after receiving the exact skill permit.
#[derive(Clone, Copy, Debug)]
pub struct WorkerSkillDigests {
    workflow_task: Sha256Digest,
    entry_skill_pin: Sha256Digest,
}

/// Activation acknowledgement for a pinned task and entry skill.
#[derive(Debug, Deserialize, Serialize)]
#[serde(transparent)]
pub struct WorkerSkillAcknowledgement(WireObject<SkillAcknowledgementFields>);

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SkillAcknowledgementFields {
    wire_version: WorkerWireVersion,
    kind: WorkerReplyKind,
    pid: u32,
    binding: WireObject<WorkerBinding>,
    #[serde(deserialize_with = "canonical_digest")]
    workflow_task_digest: Sha256Digest,
    #[serde(deserialize_with = "canonical_digest")]
    entry_skill_pin_digest: Sha256Digest,
}

impl WorkerSkillAcknowledgement {
    pub(super) fn confirm(
        self,
        ready: &WorkerReply,
        expected: WorkerSkillDigests,
    ) -> Option<WorkerReply> {
        let WireObject(fields) = self.0;
        let reply = WorkerReply {
            wire_version: fields.wire_version,
            kind: fields.kind,
            pid: fields.pid,
            binding: fields.binding.0,
        };
        let accepts_skill_permit = matches!(
            reply.wire_version,
            WorkerWireVersion::V3 | WorkerWireVersion::V4
        );
        (accepts_skill_permit
            && reply.confirms_ready(ready)
            && fields.workflow_task_digest == expected.workflow_task
            && fields.entry_skill_pin_digest == expected.entry_skill_pin)
            .then_some(reply)
    }
}

impl WorkerSkillPermit {
    /// Prepare a V3 permit and derive the exact digests expected in its acknowledgement.
    ///
    /// # Errors
    /// Refuses invalid task or skill coordinates, lengths or content digests.
    pub fn new(
        binding: WorkerBinding,
        workflow_task: WorkerTask,
        entry_skill: WorkerEntrySkill,
    ) -> Result<(Self, WorkerSkillDigests), WorkerChannelError> {
        Self::for_wire_version(WorkerWireVersion::V3, binding, workflow_task, entry_skill)
    }

    /// Prepare the skill permit for the version confirmed by the ready worker.
    ///
    /// # Errors
    /// Refuses versions other than V3 or V4, invalid pins and an unsupported V4 executor.
    pub fn for_wire_version(
        wire_version: WorkerWireVersion,
        binding: WorkerBinding,
        workflow_task: WorkerTask,
        entry_skill: WorkerEntrySkill,
    ) -> Result<(Self, WorkerSkillDigests), WorkerChannelError> {
        match wire_version {
            WorkerWireVersion::V3 => {}
            WorkerWireVersion::V4 => entry_skill.0.require_json_sha256_executor()?,
            WorkerWireVersion::V1 | WorkerWireVersion::V2 => {
                return Err(WorkerChannelError::Permit);
            }
        }
        let fields = SkillPermitFields {
            wire_version,
            binding,
            workflow_task,
            entry_skill: WireObject(entry_skill.0),
        };
        let permit = Self(WireObject(fields));
        let digests = permit.digests()?;
        Ok((permit, digests))
    }

    fn digests(&self) -> Result<WorkerSkillDigests, WorkerChannelError> {
        let WireObject(fields) = &self.0;
        Ok(WorkerSkillDigests {
            workflow_task: fields.workflow_task.digest()?,
            entry_skill_pin: fields.entry_skill.0.verified_pin_digest()?,
        })
    }

    pub(super) fn activate(
        &self,
        ready: WorkerReply,
        writer: &mut impl Write,
    ) -> Result<(), WorkerChannelError> {
        let WireObject(fields) = &self.0;
        require_matching_permit(&ready, fields.wire_version, &fields.binding)?;
        let digests = self.digests()?;
        let native = ready.wire_version == WorkerWireVersion::V4;
        if native {
            fields.entry_skill.0.require_json_sha256_executor()?;
        }
        let acknowledgement = WorkerSkillAcknowledgement(WireObject(SkillAcknowledgementFields {
            wire_version: ready.wire_version,
            kind: WorkerReplyKind::Activated,
            pid: ready.pid,
            binding: WireObject(ready.binding),
            workflow_task_digest: digests.workflow_task,
            entry_skill_pin_digest: digests.entry_skill_pin,
        }));
        send(writer, &acknowledgement)?;
        if native {
            let WireObject(activated) = acknowledgement.0;
            let digest = fields.workflow_task.inputs_digest()?;
            let candidate = WorkerOutputFrame::OutputCandidate {
                wire_version: activated.wire_version,
                pid: activated.pid,
                binding: activated.binding.0,
                output_json: json!({"sha256": digest}).to_string(),
            };
            send(writer, &candidate)?;
        }
        Ok(())
    }
}

impl fmt::Debug for WorkerSkillPermit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WorkerSkillPermit")
            .finish_non_exhaustive()
    }
}

impl WorkerEntrySkill {
    /// Preserve the publication identifiers and exact JSON text for permit preparation.
    /// A project owner qualifies its scope. An absent owner selects the global scope.
    pub fn new(
        entry_id: WorkerSkillEntryKey,
        registry_version_id: WorkerSkillVersionKey,
        version: u64,
        project: Option<ProjectId>,
        content_hash: Sha256Digest,
        bundle_json: &str,
    ) -> Self {
        let scope = match project {
            Some(owner_id) => EntrySkillScope::Project { owner_id },
            None => EntrySkillScope::Global { owner_id: () },
        };
        Self(EntrySkillFields {
            pin: WireObject(EntrySkillPin {
                entry_kind: EntrySkillKind::Skill,
                entry_id,
                scope,
                version,
                registry_version_id,
                content_hash,
                byte_length: bundle_json.len(),
            }),
            bundle_json: bundle_json.to_owned(),
        })
    }
}

impl EntrySkillFields {
    fn require_json_sha256_executor(&self) -> Result<(), WorkerChannelError> {
        let version = WorkerWireVersion::for_pinned_skill(self.bundle_json.as_bytes())?;
        if version == WorkerWireVersion::V4 {
            Ok(())
        } else {
            Err(WorkerChannelError::Message)
        }
    }

    fn verified_pin_digest(&self) -> Result<Sha256Digest, WorkerChannelError> {
        let pin = &self.pin.0;
        let bytes = self.bundle_json.as_bytes();
        let invalid_scope = matches!(
            &pin.scope,
            EntrySkillScope::Project { owner_id } if owner_id.as_uuid().is_nil()
        );
        if invalid_scope
            || !(1..=MAX_SKILL_VERSION).contains(&pin.version)
            || bytes.is_empty()
            || pin.byte_length != bytes.len()
            || pin.content_hash != Sha256Digest::from_bytes(bytes)
        {
            return Err(WorkerChannelError::Message);
        }
        canonical_sha256(pin).map_err(|_| WorkerChannelError::Message)
    }
}

impl fmt::Debug for WorkerEntrySkill {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WorkerEntrySkill")
            .finish_non_exhaustive()
    }
}

fn canonical_digest<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Sha256Digest, D::Error> {
    let value = String::deserialize(deserializer)?;
    let hex = value
        .strip_prefix("sha256:")
        .ok_or_else(|| de::Error::custom("expected a sha256: digest"))?;
    Sha256Digest::parse_hex(hex).map_err(de::Error::custom)
}

fn valid_skill_id(id: &str) -> bool {
    id.len() <= MAX_SKILL_ID_BYTES
        && id.split(['.', '_', '-']).all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}
