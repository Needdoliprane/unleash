// SPDX-License-Identifier: Apache-2.0
use std::{fmt, marker::PhantomData};

use serde::{Deserialize, Deserializer, de};

/// Largest revision represented exactly by every supported JSON client.
pub const MAX_WIRE_REVISION: u64 = (1_u64 << 53) - 1;

// Serde's struct derive also accepts positional sequences. Decode through a map
// to require a JSON object while preserving the derived field checks.
pub(crate) struct WireObject<T>(pub(crate) T);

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
