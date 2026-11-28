//! Verified receipt of a pinned entry skill on the V3 worker channel.

use std::{fmt, io::Read, marker::PhantomData};

use serde::{Deserialize, Deserializer, Serialize, de};
use unleash_domain::{ProjectId, Sha256Digest};
use unleash_protocol::canonical_sha256;

use super::{
    WorkerBinding, WorkerChannelError, WorkerReply, WorkerReplyKind, WorkerTask, WorkerWireVersion,
    require_matching_permit, task,
};

// Registry version numbers use the JSON safe integer range in skill.schema.json.
const MAX_SKILL_VERSION: u64 = (1 << 53) - 1;
const MAX_SKILL_ID_BYTES: usize = 128;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkerSkillPermit {
    wire_version: WorkerWireVersion,
    binding: WorkerBinding,
    workflow_task: WorkerTask,
    entry_skill: WireObject<EntrySkill>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntrySkill {
    pin: WireObject<EntrySkillPin>,
    bundle_json: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct EntrySkillPin {
    entry_kind: EntrySkillKind,
    entry_id: String,
    scope: EntrySkillScope,
    version: u64,
    registry_version_id: String,
    #[serde(deserialize_with = "content_hash")]
    content_hash: Sha256Digest,
    byte_length: usize,
}

// Require objects at the V3-specific levels before applying the derived field checks.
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

#[derive(Serialize)]
pub(super) struct WorkerSkillAcknowledgement {
    wire_version: WorkerWireVersion,
    kind: WorkerReplyKind,
    pid: u32,
    binding: WorkerBinding,
    workflow_task_digest: Sha256Digest,
    entry_skill_pin_digest: Sha256Digest,
}

pub(super) fn receive_permit(
    reader: &mut impl Read,
) -> Result<Option<WorkerSkillPermit>, WorkerChannelError> {
    let permit = task::receive_permit::<WireObject<WorkerSkillPermit>>(reader)?;
    Ok(permit.map(|WireObject(permit)| permit))
}

impl WorkerSkillPermit {
    pub(super) fn acknowledge(
        &self,
        ready: WorkerReply,
    ) -> Result<WorkerSkillAcknowledgement, WorkerChannelError> {
        require_matching_permit(&ready, self.wire_version, &self.binding)?;
        let workflow_task_digest = self.workflow_task.digest()?;
        let entry_skill_pin_digest = self.entry_skill.0.verified_pin_digest()?;
        Ok(WorkerSkillAcknowledgement {
            wire_version: ready.wire_version,
            kind: WorkerReplyKind::Activated,
            pid: ready.pid,
            binding: ready.binding,
            workflow_task_digest,
            entry_skill_pin_digest,
        })
    }
}

impl EntrySkill {
    fn verified_pin_digest(&self) -> Result<Sha256Digest, WorkerChannelError> {
        let pin = &self.pin.0;
        let bytes = self.bundle_json.as_bytes();
        let invalid_scope = matches!(
            &pin.scope,
            EntrySkillScope::Project { owner_id } if owner_id.as_uuid().is_nil()
        );
        if invalid_scope
            || !valid_skill_id(&pin.entry_id)
            || !(1..=MAX_SKILL_VERSION).contains(&pin.version)
            || pin.registry_version_id.trim().is_empty()
            || bytes.is_empty()
            || pin.byte_length != bytes.len()
            || pin.content_hash != Sha256Digest::from_bytes(bytes)
        {
            return Err(WorkerChannelError::Message);
        }
        canonical_sha256(pin).map_err(|_| WorkerChannelError::Message)
    }
}

fn content_hash<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Sha256Digest, D::Error> {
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
