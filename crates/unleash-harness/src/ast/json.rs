//! Lecture bornée du JSON avant contrôle de la forme du workflow.

use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

use crate::profile::{MAX_DEFINITION_BYTES, MAX_JSON_DEPTH};

use super::DecodeError;

pub(super) fn read(bytes: &[u8]) -> Result<Value, DecodeError> {
    if bytes.len() > MAX_DEFINITION_BYTES {
        return Err(DecodeError::TooLarge {
            actual: bytes.len(),
            limit: MAX_DEFINITION_BYTES,
        });
    }

    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let mut rejection = None;
    let value = ReadValue {
        parent_depth: 0,
        rejection: &mut rejection,
    }
    .deserialize(&mut deserializer)
    .map_err(|error| match rejection {
        Some(Rejection::DuplicateKey) => DecodeError::DuplicateKey {
            line: error.line(),
            column: error.column(),
        },
        Some(Rejection::Depth) => DecodeError::JsonDepth {
            line: error.line(),
            column: error.column(),
        },
        None => syntax_error(&error),
    })?;
    deserializer.end().map_err(|error| syntax_error(&error))?;
    Ok(value)
}

fn syntax_error(error: &serde_json::Error) -> DecodeError {
    DecodeError::InvalidSyntax {
        line: error.line(),
        column: error.column(),
    }
}

enum Rejection {
    DuplicateKey,
    Depth,
}

struct ReadValue<'a> {
    parent_depth: usize,
    rejection: &'a mut Option<Rejection>,
}

impl ReadValue<'_> {
    fn container_depth<E: de::Error>(&mut self) -> Result<usize, E> {
        if self.parent_depth >= MAX_JSON_DEPTH {
            *self.rejection = Some(Rejection::Depth);
            return Err(E::custom("profondeur JSON excessive"));
        }
        Ok(self.parent_depth + 1)
    }
}

impl<'de> DeserializeSeed<'de> for ReadValue<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ReadValue<'_> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("une valeur JSON sans clé dupliquée")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("nombre JSON non représentable"))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut source: A) -> Result<Value, A::Error> {
        let parent_depth = self.container_depth()?;
        let mut elements = Vec::new();
        while let Some(value) = source.next_element_seed(ReadValue {
            parent_depth,
            rejection: self.rejection,
        })? {
            elements.push(value);
        }
        Ok(Value::Array(elements))
    }

    fn visit_map<A: MapAccess<'de>>(mut self, mut source: A) -> Result<Value, A::Error> {
        let parent_depth = self.container_depth()?;
        let mut entries = Map::new();
        while let Some(key) = source.next_key::<String>()? {
            if entries.contains_key(&key) {
                *self.rejection = Some(Rejection::DuplicateKey);
                return Err(de::Error::custom("clé JSON dupliquée"));
            }
            let value = source.next_value_seed(ReadValue {
                parent_depth,
                rejection: self.rejection,
            })?;
            entries.insert(key, value);
        }
        Ok(Value::Object(entries))
    }
}
