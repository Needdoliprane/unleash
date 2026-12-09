// SPDX-License-Identifier: Apache-2.0
//! Lecture bornée du JSON avant contrôle de la forme du workflow.

mod number;

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

use crate::profile::{MAX_DEFINITION_BYTES, MAX_JSON_DEPTH};

use super::DecodeError;
use number::{Lexemes, exact_integer, mask_numbers};

pub(super) type Entries<'a> = BTreeMap<String, Json<'a>>;

pub(super) enum Json<'a> {
    Null,
    Bool(bool),
    String(String),
    Number { text: &'a str, offset: usize },
    Array(Vec<Self>),
    Object(Entries<'a>),
}

impl Json<'_> {
    pub(super) fn scalar(self) -> Option<Value> {
        match self {
            Self::Null => Some(Value::Null),
            Self::Bool(value) => Some(Value::Bool(value)),
            Self::String(value) => Some(Value::String(value)),
            Self::Number { text, .. } => {
                exact_integer(text).map(|value| Value::Number(value.into()))
            }
            Self::Array(_) | Self::Object(_) => None,
        }
    }

    pub(super) fn literal(self, source: &[u8]) -> Result<Value, DecodeError> {
        match self {
            Self::Null => Ok(Value::Null),
            Self::Bool(value) => Ok(Value::Bool(value)),
            Self::String(value) => Ok(Value::String(value)),
            Self::Number { text, offset } => serde_json::from_str(text).map_err(|error| {
                syntax_at_offset(source, offset + error.column().saturating_sub(1))
            }),
            Self::Array(elements) => elements
                .into_iter()
                .map(|value| value.literal(source))
                .collect::<Result<_, _>>()
                .map(Value::Array),
            Self::Object(entries) => entries
                .into_iter()
                .map(|(key, value)| value.literal(source).map(|value| (key, value)))
                .collect::<Result<_, _>>()
                .map(Value::Object),
        }
    }
}

pub(super) fn read(bytes: &[u8]) -> Result<Json<'_>, DecodeError> {
    if bytes.len() > MAX_DEFINITION_BYTES {
        return Err(DecodeError::TooLarge {
            actual: bytes.len(),
            limit: MAX_DEFINITION_BYTES,
        });
    }

    let source =
        std::str::from_utf8(bytes).map_err(|error| syntax_at_offset(bytes, error.valid_up_to()))?;
    // Les nombres masqués gardent la longueur des lexèmes d'origine, ce qui
    // conserve les positions Serde. Le visiteur reprend le lexème à chaque
    // occurrence numérique, dans l'ordre du document.
    let masked = mask_numbers(source);
    let mut deserializer = serde_json::Deserializer::from_slice(&masked);
    let mut numbers = Lexemes::new(source);
    let mut rejection = None;
    let value = ReadValue {
        parent_depth: 0,
        path: JsonPath::Root,
        rejection: &mut rejection,
        numbers: &mut numbers,
    }
    .deserialize(&mut deserializer)
    .map_err(|error| match rejection {
        Some(Rejection::DuplicateKey(pointer)) => DecodeError::DuplicateKey {
            pointer,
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

fn syntax_at_offset(source: &[u8], offset: usize) -> DecodeError {
    let mut line = 1;
    let mut column = 1;
    for &byte in source.iter().take(offset) {
        if byte == b'\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    DecodeError::InvalidSyntax { line, column }
}

fn syntax_error(error: &serde_json::Error) -> DecodeError {
    DecodeError::InvalidSyntax {
        line: error.line(),
        column: error.column(),
    }
}

enum Rejection {
    DuplicateKey(String),
    Depth,
}

// Le chemin emprunte les clés lues et ne produit un pointeur qu'au rejet.
enum JsonPath<'a> {
    Root,
    Key(&'a Self, &'a str),
    Index(&'a Self, usize),
}

impl JsonPath<'_> {
    fn append_pointer(&self, pointer: &mut String) {
        match self {
            Self::Root => {}
            Self::Key(parent, key) => {
                parent.append_pointer(pointer);
                pointer.push('/');
                for character in key.chars() {
                    match character {
                        '~' => pointer.push_str("~0"),
                        '/' => pointer.push_str("~1"),
                        _ => pointer.push(character),
                    }
                }
            }
            Self::Index(parent, index) => {
                parent.append_pointer(pointer);
                pointer.push('/');
                pointer.push_str(&index.to_string());
            }
        }
    }
}

struct ReadValue<'a, 'source> {
    parent_depth: usize,
    path: JsonPath<'a>,
    rejection: &'a mut Option<Rejection>,
    numbers: &'a mut Lexemes<'source>,
}

impl<'source> ReadValue<'_, 'source> {
    fn container_depth<E: de::Error>(&mut self) -> Result<usize, E> {
        if self.parent_depth >= MAX_JSON_DEPTH {
            *self.rejection = Some(Rejection::Depth);
            return Err(E::custom("profondeur JSON excessive"));
        }
        Ok(self.parent_depth + 1)
    }

    fn number<E: de::Error>(self) -> Result<Json<'source>, E> {
        let lexeme = self
            .numbers
            .next()
            .ok_or_else(|| E::custom("lexème numérique manquant"))?;
        Ok(Json::Number {
            text: lexeme.text,
            offset: lexeme.offset,
        })
    }
}

impl<'de, 'source> DeserializeSeed<'de> for ReadValue<'_, 'source> {
    type Value = Json<'source>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de, 'source> Visitor<'de> for ReadValue<'_, 'source> {
    type Value = Json<'source>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("une valeur JSON sans clé dupliquée")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
        Ok(Json::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        self.number()
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        self.number()
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        self.number()
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(Json::String(value.to_owned()))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Json::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut source: A) -> Result<Self::Value, A::Error> {
        let parent_depth = self.container_depth()?;
        let mut elements = Vec::new();
        while let Some(value) = source.next_element_seed(ReadValue {
            parent_depth,
            path: JsonPath::Index(&self.path, elements.len()),
            rejection: self.rejection,
            numbers: self.numbers,
        })? {
            elements.push(value);
        }
        Ok(Json::Array(elements))
    }

    fn visit_map<A: MapAccess<'de>>(mut self, mut source: A) -> Result<Self::Value, A::Error> {
        let parent_depth = self.container_depth()?;
        let mut entries = Entries::new();
        while let Some(key) = source.next_key::<String>()? {
            let path = JsonPath::Key(&self.path, &key);
            if entries.contains_key(&key) {
                let mut pointer = String::new();
                path.append_pointer(&mut pointer);
                *self.rejection = Some(Rejection::DuplicateKey(pointer));
                return Err(de::Error::custom("clé JSON dupliquée"));
            }
            let value = source.next_value_seed(ReadValue {
                parent_depth,
                path,
                rejection: self.rejection,
                numbers: self.numbers,
            })?;
            entries.insert(key, value);
        }
        Ok(Json::Object(entries))
    }
}
