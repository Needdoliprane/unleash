// SPDX-License-Identifier: Apache-2.0
//! Conservation des lexèmes numériques et conversion décimale des entiers sûrs.

use std::borrow::Cow;
use std::iter::Peekable;
use std::str::CharIndices;

use serde_json::value::RawValue;

use crate::values::MAX_SAFE_INTEGER;

pub(super) struct Lexeme<'a> {
    pub(super) offset: usize,
    pub(super) text: &'a str,
}

pub(super) struct Lexemes<'a> {
    source: &'a str,
    chars: Peekable<CharIndices<'a>>,
}

impl<'a> Lexemes<'a> {
    pub(super) fn new(source: &'a str) -> Self {
        Self {
            source,
            chars: source.char_indices().peekable(),
        }
    }

    fn skip_string(&mut self) {
        while let Some((_, character)) = self.chars.next() {
            match character {
                '\\' => {
                    let _ = self.chars.next();
                }
                '"' => break,
                _ => {}
            }
        }
    }
}

impl<'a> Iterator for Lexemes<'a> {
    type Item = Lexeme<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some((offset, character)) = self.chars.next() {
            if character == '"' {
                self.skip_string();
            } else if character == '-' || character.is_ascii_digit() {
                let mut end = offset + 1;
                while let Some((index, _)) = self.chars.next_if(|(_, c)| number_character(*c)) {
                    end = index + 1;
                }
                let text = self.source.get(offset..end)?;
                return Some(Lexeme { offset, text });
            }
        }
        None
    }
}

fn number_character(character: char) -> bool {
    character.is_ascii_digit() || matches!(character, '-' | '+' | '.' | 'e' | 'E')
}

pub(super) fn mask_numbers(source: &str) -> Cow<'_, [u8]> {
    let mut masked = Cow::Borrowed(source.as_bytes());
    for lexeme in Lexemes::new(source) {
        // RawValue valide la grammaire du nombre sans conversion en f64.
        // Le lecteur Serde voit les lexèmes malformés à leur position d'origine.
        if serde_json::from_str::<&RawValue>(lexeme.text).is_err() {
            continue;
        }
        let end = lexeme.offset + lexeme.text.len();
        if let Some((first, rest)) = masked
            .to_mut()
            .get_mut(lexeme.offset..end)
            .and_then(<[u8]>::split_first_mut)
        {
            *first = b'0';
            rest.fill(b' ');
        }
    }
    masked
}

pub(super) fn exact_integer(text: &str) -> Option<i64> {
    let (negative, unsigned) = split_sign(text);
    let (coefficient, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (whole, fraction) = coefficient.split_once('.').unwrap_or((coefficient, ""));
    let digits = whole.bytes().chain(fraction.bytes());
    let Some(first) = digits.clone().position(|digit| digit != b'0') else {
        return Some(0);
    };

    let coefficient_digits = whole.len() + fraction.len();
    let significant_digits = coefficient_digits - first;
    // Un exposant au-delà de cette borne ne peut plus être annulé par le
    // coefficient. La plage sûre contient au plus 16 chiffres décimaux.
    let exponent_limit = i64::try_from(coefficient_digits).ok()? + 16;
    let shift = bounded_exponent(exponent, exponent_limit) - i64::try_from(fraction.len()).ok()?;
    let integer_digits = i64::try_from(significant_digits).ok()? + shift;
    if !(1..=16).contains(&integer_digits) {
        return None;
    }

    let removed = usize::try_from((-shift).max(0)).ok()?;
    if digits
        .clone()
        .rev()
        .take(removed)
        .any(|digit| digit != b'0')
    {
        return None;
    }
    let retained = significant_digits.checked_sub(removed)?;
    let magnitude = digits
        .skip(first)
        .take(retained)
        .fold(0_i64, |value, digit| {
            value * 10 + i64::from(digit) - i64::from(b'0')
        });
    let appended = u32::try_from(shift.max(0)).ok()?;
    let magnitude = magnitude * 10_i64.pow(appended);
    if magnitude > MAX_SAFE_INTEGER.cast_signed() {
        return None;
    }
    Some(if negative { -magnitude } else { magnitude })
}

fn bounded_exponent(text: &str, limit: i64) -> i64 {
    let (negative, digits) = split_sign(text);
    let magnitude = digits.bytes().fold(0_i64, |value, digit| {
        (value * 10 + i64::from(digit) - i64::from(b'0')).min(limit)
    });
    if negative { -magnitude } else { magnitude }
}

fn split_sign(text: &str) -> (bool, &str) {
    if let Some(unsigned) = text.strip_prefix('-') {
        (true, unsigned)
    } else {
        (false, text.strip_prefix('+').unwrap_or(text))
    }
}
