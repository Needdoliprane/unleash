// SPDX-License-Identifier: Apache-2.0
//! Parseur CSV borné conforme à la RFC 4180 et import immuable `AutomationDataRevision` (`REQ-AUTO-005`).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use unleash_domain::Sha256Digest;

use crate::templates::CsvSeparator;

use super::{AutomationError, canonical_jcs_digest};

/// Taille maximale par défaut d'un fichier CSV importé (10 MiB).
pub const MAX_CSV_BYTES: usize = 10 * 1024 * 1024;
/// Nombre maximal de lignes de données d'un import CSV (hors en-tête).
pub const MAX_CSV_ROWS: usize = 10_000;
/// Nombre maximal de colonnes d'un import CSV.
pub const MAX_CSV_COLUMNS: usize = 64;
/// Taille maximale d'une cellule CSV (64 KiB).
pub const MAX_CSV_CELL_BYTES: usize = 64 * 1024;

/// Profil explicite de parsing CSV, sans auto-détection probabiliste.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CsvParseProfile {
    /// Séparateur de champs explicite (`,` ou `;`).
    pub separator: CsvSeparator,
    /// Indique si la première ligne est un en-tête de colonnes.
    pub has_header: bool,
    /// Autorise un fichier contenant uniquement l'en-tête (0 ligne de données).
    pub allow_empty: bool,
    /// Taille maximale brute en octets (`<= 10 MiB`).
    pub max_bytes: usize,
    /// Nombre maximal de lignes de données (`<= 10_000`).
    pub max_rows: usize,
    /// Nombre maximal de colonnes (`<= 64`).
    pub max_columns: usize,
    /// Taille maximale par cellule en octets (`<= 64 KiB`).
    pub max_cell_bytes: usize,
}

impl Default for CsvParseProfile {
    fn default() -> Self {
        Self {
            separator: CsvSeparator::Comma,
            has_header: true,
            allow_empty: true,
            max_bytes: MAX_CSV_BYTES,
            max_rows: MAX_CSV_ROWS,
            max_columns: MAX_CSV_COLUMNS,
            max_cell_bytes: MAX_CSV_CELL_BYTES,
        }
    }
}

/// Type de colonne attendu lors de la validation statique d'une révision CSV.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnType {
    /// Identifiant textuel conservant les zéros initiaux (ex. `"0012"`).
    IdentifierString,
    /// Chaîne de texte inerte (formules/HTML non exécutés).
    Text,
    /// Montant entier signé en unités mineures (centimes, etc.).
    IntegerMinorUnits,
    /// Quantité entière strictement positive (`> 0`).
    PositiveQuantity,
    /// Entier non négatif (`>= 0`).
    NonNegativeInteger,
    /// Code devise ISO ASCII sur 3 majuscules (`EUR`, `USD`).
    CurrencyCode,
}

/// Règle de colonne déclarée dans un schéma CSV.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CsvColumnSchema {
    /// Nom exact de la colonne dans l'en-tête.
    pub name: String,
    /// Type attendu des cellules de la colonne.
    pub column_type: ColumnType,
    /// Exige la colonne et des cellules non vides si `true`.
    pub required: bool,
    /// Rejette les doublons sur cette colonne si `true`.
    pub unique: bool,
}

/// Schéma typé complet appliqué à l'import d'un CSV avant tout effet métier.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CsvSchema {
    /// Colonnes déclarées et contraintes associées.
    pub columns: Vec<CsvColumnSchema>,
    /// Colonne optionnelle portant l'identifiant stable de ligne (`row_id`).
    pub row_id_column: Option<String>,
}

/// Valeur typée normalisée d'une cellule validée.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum TypedCellValue {
    /// Donnée textuelle ou identifiant littéral inerte.
    Text(String),
    /// Entier exact validé (quantité ou unité mineure), sérialisé en chaîne décimale signée.
    Integer(#[serde(with = "super::decimal_i64")] i64),
}

/// Ligne immuable d'une révision CSV importée.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CsvDataRow {
    /// Index base zéro dans la révision.
    pub row_index: usize,
    /// Identifiant stable de la ligne dans cette révision.
    pub row_id: String,
    /// Empreinte SHA-256 RFC 8785 de la ligne normalisée.
    pub row_digest: Sha256Digest,
    /// Cellules brutes indexées par nom de colonne.
    pub raw_cells: BTreeMap<String, String>,
    /// Cellules typées indexées par nom de colonne.
    pub typed_cells: BTreeMap<String, TypedCellValue>,
}

/// Snapshot immuable d'un jeu de données CSV importé et validé (`REQ-AUTO-005`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationDataRevision {
    /// Numéro de révision monotone.
    pub revision: u64,
    /// Référence éventuelle vers la révision précédente en cas de correction.
    pub parent_revision_digest: Option<Sha256Digest>,
    /// Empreinte SHA-256 des octets bruts importés.
    pub source_digest: Sha256Digest,
    /// Empreinte SHA-256 RFC 8785 des en-têtes et lignes normalisés.
    pub normalized_digest: Sha256Digest,
    /// Noms des colonnes dans leur ordre d'en-tête.
    pub headers: Vec<String>,
    /// Lignes validées dans l'ordre du fichier.
    pub rows: Vec<CsvDataRow>,
}

#[derive(Serialize)]
struct NormalizedRevisionPayload<'a> {
    headers: &'a [String],
    rows: &'a [CsvDataRow],
}

/// Neutralise une cellule textuelle commençant par un caractère de formule lors d'un export
/// tableur, sans jamais modifier la révision immuable d'origine (`REQ-AUTO-005`).
#[must_use]
pub fn neutralize_spreadsheet_cell(value: &str) -> String {
    if value
        .trim_start_matches([' ', '\n'])
        .starts_with(['=', '+', '-', '@', '\t', '\r'])
    {
        format!("'{value}")
    } else {
        value.to_owned()
    }
}

/// Importe et valide statiquement des octets CSV RFC 4180 vers une [`AutomationDataRevision`]
/// immuable avant tout effet métier (`REQ-AUTO-005`).
///
/// # Errors
/// Retourne [`AutomationError::BoundExceeded`] si un plafond (octets, lignes, colonnes, cellule)
/// est dépassé, ou [`AutomationError::InputInvalid`] si la syntaxe RFC 4180, l'UTF-8, les en-têtes
/// ou le typage d'une ligne quelconque (y compris la dernière) sont invalides.
pub fn import_csv_revision(
    bytes: &[u8],
    profile: &CsvParseProfile,
    schema: Option<&CsvSchema>,
    revision: u64,
    parent_revision_digest: Option<Sha256Digest>,
) -> Result<AutomationDataRevision, AutomationError> {
    validate_profile_limits(bytes.len(), profile)?;
    let source_digest = Sha256Digest::from_bytes(bytes);
    let text = decode_utf8_no_bom(bytes)?;

    let mut headers: Option<Vec<String>> = None;
    let mut rows = Vec::new();
    let mut unique_trackers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut seen_row_ids: BTreeSet<String> = BTreeSet::new();

    stream_rfc4180_records(text, profile, |record| {
        if headers.is_none() {
            if profile.has_header {
                validate_headers(&record)?;
                validate_schema_headers(&record, schema)?;
                headers = Some(record);
                return Ok(());
            }
            let generated: Vec<String> =
                (0..record.len()).map(|idx| format!("col_{idx}")).collect();
            validate_schema_headers(&generated, schema)?;
            headers = Some(generated);
        }
        let active_headers = headers.as_deref().unwrap_or(&[]);
        if rows.len() >= profile.max_rows {
            return Err(AutomationError::BoundExceeded {
                resource: "csv_rows",
                actual: u64::try_from(rows.len() + 1).unwrap_or(u64::MAX),
                limit: u64::try_from(profile.max_rows).unwrap_or(u64::MAX),
            });
        }
        if record.len() != active_headers.len() {
            return Err(AutomationError::InputInvalid {
                message: format!(
                    "nombre de colonnes incohérent à la ligne {} : attendu {}, observé {}",
                    rows.len() + 1 + usize::from(profile.has_header),
                    active_headers.len(),
                    record.len()
                ),
            });
        }
        let row = build_and_validate_row(
            rows.len(),
            active_headers,
            record,
            schema,
            &mut unique_trackers,
            &mut seen_row_ids,
        )?;
        rows.push(row);
        Ok(())
    })?;

    let headers = match headers {
        Some(h) => h,
        None if profile.has_header => {
            return Err(AutomationError::InputInvalid {
                message: "fichier CSV vide : ligne d'en-tête requise".to_owned(),
            });
        }
        None if profile.allow_empty => Vec::new(),
        None => {
            return Err(AutomationError::InputInvalid {
                message: "fichier CSV vide refusé par le profil".to_owned(),
            });
        }
    };
    if rows.is_empty() && !profile.allow_empty {
        return Err(AutomationError::InputInvalid {
            message: "aucune ligne de données dans le CSV".to_owned(),
        });
    }

    let normalized_digest = canonical_jcs_digest(&NormalizedRevisionPayload {
        headers: &headers,
        rows: &rows,
    })?;

    Ok(AutomationDataRevision {
        revision,
        parent_revision_digest,
        source_digest,
        normalized_digest,
        headers,
        rows,
    })
}

fn validate_schema_headers(
    headers: &[String],
    schema: Option<&CsvSchema>,
) -> Result<(), AutomationError> {
    if let Some(schema) = schema {
        for column in schema.columns.iter().filter(|column| column.required) {
            if !headers.contains(&column.name) {
                return Err(AutomationError::InputInvalid {
                    message: format!("colonne requise `{}` absente du CSV", column.name),
                });
            }
        }
        if let Some(row_id) = &schema.row_id_column
            && !headers.contains(row_id)
        {
            return Err(AutomationError::InputInvalid {
                message: format!("colonne row_id `{row_id}` absente"),
            });
        }
    }
    Ok(())
}

fn validate_profile_limits(
    byte_len: usize,
    profile: &CsvParseProfile,
) -> Result<(), AutomationError> {
    let effective_max_bytes = profile.max_bytes.min(MAX_CSV_BYTES);
    if byte_len > effective_max_bytes {
        return Err(AutomationError::BoundExceeded {
            resource: "csv_bytes",
            actual: u64::try_from(byte_len).unwrap_or(u64::MAX),
            limit: u64::try_from(effective_max_bytes).unwrap_or(u64::MAX),
        });
    }
    if profile.max_rows > MAX_CSV_ROWS {
        return Err(AutomationError::BoundExceeded {
            resource: "csv_max_rows_config",
            actual: u64::try_from(profile.max_rows).unwrap_or(u64::MAX),
            limit: u64::try_from(MAX_CSV_ROWS).unwrap_or(u64::MAX),
        });
    }
    if profile.max_columns == 0 || profile.max_columns > MAX_CSV_COLUMNS {
        return Err(AutomationError::BoundExceeded {
            resource: "csv_max_columns_config",
            actual: u64::try_from(profile.max_columns).unwrap_or(u64::MAX),
            limit: u64::try_from(MAX_CSV_COLUMNS).unwrap_or(u64::MAX),
        });
    }
    if profile.max_cell_bytes == 0 || profile.max_cell_bytes > MAX_CSV_CELL_BYTES {
        return Err(AutomationError::BoundExceeded {
            resource: "csv_max_cell_bytes_config",
            actual: u64::try_from(profile.max_cell_bytes).unwrap_or(u64::MAX),
            limit: u64::try_from(MAX_CSV_CELL_BYTES).unwrap_or(u64::MAX),
        });
    }
    Ok(())
}

fn decode_utf8_no_bom(bytes: &[u8]) -> Result<&str, AutomationError> {
    let text = std::str::from_utf8(bytes).map_err(|err| AutomationError::InputInvalid {
        message: format!("encodage UTF-8 invalide à l'octet {}", err.valid_up_to()),
    })?;
    Ok(text.strip_prefix('\u{FEFF}').unwrap_or(text))
}

struct CsvParserState {
    sep: u8,
    max_records: usize,
    max_columns: usize,
    max_cell_bytes: usize,
    records_emitted: usize,
    current_row: Vec<String>,
    cell: String,
    in_quotes: bool,
    field_start: bool,
    after_closing_quote: bool,
    row_num: usize,
}

impl CsvParserState {
    fn commit_record<F>(&mut self, on_record: &mut F) -> Result<(), AutomationError>
    where
        F: FnMut(Vec<String>) -> Result<(), AutomationError>,
    {
        push_field(&mut self.current_row, &mut self.cell, self.max_columns)?;
        if self.records_emitted >= self.max_records {
            return Err(AutomationError::BoundExceeded {
                resource: "csv_rows",
                actual: u64::try_from(self.records_emitted + 1).unwrap_or(u64::MAX),
                limit: u64::try_from(self.max_records).unwrap_or(u64::MAX),
            });
        }
        let row = std::mem::take(&mut self.current_row);
        self.records_emitted += 1;
        on_record(row)?;
        self.field_start = true;
        self.after_closing_quote = false;
        self.row_num += 1;
        Ok(())
    }

    fn step_quoted(
        &mut self,
        ch: char,
        chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    ) -> Result<(), AutomationError> {
        if ch == '"' {
            if chars.peek() == Some(&'"') {
                let _ = chars.next();
                push_cell_char(&mut self.cell, '"', self.max_cell_bytes)?;
            } else {
                self.in_quotes = false;
                self.after_closing_quote = true;
            }
        } else {
            push_cell_char(&mut self.cell, ch, self.max_cell_bytes)?;
        }
        Ok(())
    }

    fn step_after_quote<F>(
        &mut self,
        ch: char,
        chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
        on_record: &mut F,
    ) -> Result<(), AutomationError>
    where
        F: FnMut(Vec<String>) -> Result<(), AutomationError>,
    {
        if u8::try_from(ch).ok() == Some(self.sep) {
            push_field(&mut self.current_row, &mut self.cell, self.max_columns)?;
            self.field_start = true;
            self.after_closing_quote = false;
            return Ok(());
        }
        if ch == '\r' && chars.peek() == Some(&'\n') {
            let _ = chars.next();
            return self.commit_record(on_record);
        }
        if ch == '\n' {
            return self.commit_record(on_record);
        }
        Err(AutomationError::InputInvalid {
            message: format!(
                "caractère inattendu `{ch}` après guillemet fermant à la ligne {}",
                self.row_num
            ),
        })
    }

    fn step_unquoted<F>(
        &mut self,
        ch: char,
        chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
        on_record: &mut F,
    ) -> Result<(), AutomationError>
    where
        F: FnMut(Vec<String>) -> Result<(), AutomationError>,
    {
        if self.field_start && ch == '"' {
            self.in_quotes = true;
            self.field_start = false;
            return Ok(());
        }
        if ch == '"' {
            return Err(AutomationError::InputInvalid {
                message: format!(
                    "guillemet non échappé dans un champ non cité à la ligne {}",
                    self.row_num
                ),
            });
        }
        if u8::try_from(ch).ok() == Some(self.sep) {
            push_field(&mut self.current_row, &mut self.cell, self.max_columns)?;
            self.field_start = true;
            return Ok(());
        }
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
                return self.commit_record(on_record);
            }
            return Err(AutomationError::InputInvalid {
                message: format!("retour chariot CR nu interdit à la ligne {}", self.row_num),
            });
        }
        if ch == '\n' {
            return self.commit_record(on_record);
        }
        self.field_start = false;
        push_cell_char(&mut self.cell, ch, self.max_cell_bytes)
    }
}

fn stream_rfc4180_records<F>(
    text: &str,
    profile: &CsvParseProfile,
    mut on_record: F,
) -> Result<(), AutomationError>
where
    F: FnMut(Vec<String>) -> Result<(), AutomationError>,
{
    if text.is_empty() {
        return Ok(());
    }
    let mut state = CsvParserState {
        sep: profile.separator.as_byte(),
        max_records: profile.max_rows + usize::from(profile.has_header),
        max_columns: profile.max_columns,
        max_cell_bytes: profile.max_cell_bytes,
        records_emitted: 0,
        current_row: Vec::new(),
        cell: String::new(),
        in_quotes: false,
        field_start: true,
        after_closing_quote: false,
        row_num: 1,
    };
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if state.in_quotes {
            state.step_quoted(ch, &mut chars)?;
        } else if state.after_closing_quote {
            state.step_after_quote(ch, &mut chars, &mut on_record)?;
        } else {
            state.step_unquoted(ch, &mut chars, &mut on_record)?;
        }
    }
    if state.in_quotes {
        return Err(AutomationError::InputInvalid {
            message: format!(
                "guillemet non fermé à la fin du CSV (ligne {})",
                state.row_num
            ),
        });
    }
    // Une fin de fichier juste après `\n` ou `\r\n` ne crée pas de ligne fantôme.
    if !state.field_start || !state.current_row.is_empty() || !state.cell.is_empty() {
        state.commit_record(&mut on_record)?;
    }
    Ok(())
}

fn push_cell_char(
    cell: &mut String,
    ch: char,
    max_cell_bytes: usize,
) -> Result<(), AutomationError> {
    let next_len = cell.len() + ch.len_utf8();
    if next_len > max_cell_bytes {
        return Err(AutomationError::BoundExceeded {
            resource: "csv_cell_bytes",
            actual: u64::try_from(next_len).unwrap_or(u64::MAX),
            limit: u64::try_from(max_cell_bytes).unwrap_or(u64::MAX),
        });
    }
    cell.push(ch);
    Ok(())
}

fn push_field(
    row: &mut Vec<String>,
    cell: &mut String,
    max_columns: usize,
) -> Result<(), AutomationError> {
    if row.len() >= max_columns {
        return Err(AutomationError::BoundExceeded {
            resource: "csv_columns",
            actual: u64::try_from(row.len() + 1).unwrap_or(u64::MAX),
            limit: u64::try_from(max_columns).unwrap_or(u64::MAX),
        });
    }
    row.push(std::mem::take(cell));
    Ok(())
}

fn validate_headers(headers: &[String]) -> Result<(), AutomationError> {
    if headers.is_empty() {
        return Err(AutomationError::InputInvalid {
            message: "en-tête CSV vide".to_owned(),
        });
    }
    let mut seen = BTreeSet::new();
    for (idx, header) in headers.iter().enumerate() {
        let trimmed = header.trim();
        if trimmed.is_empty() {
            return Err(AutomationError::InputInvalid {
                message: format!("nom de colonne vide à l'index {idx}"),
            });
        }
        if !seen.insert(header.as_str()) {
            return Err(AutomationError::InputInvalid {
                message: format!("nom de colonne dupliqué `{header}`"),
            });
        }
    }
    Ok(())
}

fn build_and_validate_row(
    row_index: usize,
    headers: &[String],
    cells: Vec<String>,
    schema: Option<&CsvSchema>,
    unique_trackers: &mut BTreeMap<String, BTreeSet<String>>,
    seen_row_ids: &mut BTreeSet<String>,
) -> Result<CsvDataRow, AutomationError> {
    let mut raw_cells = BTreeMap::new();
    for (header, value) in headers.iter().zip(cells) {
        let _ = raw_cells.insert(header.clone(), value);
    }

    let mut typed_cells = BTreeMap::new();
    if let Some(schema) = schema {
        for col_rule in &schema.columns {
            let Some(raw) = raw_cells.get(&col_rule.name) else {
                // Required columns were checked in the header, even for an empty dataset.
                continue;
            };
            if col_rule.required && raw.trim().is_empty() {
                return Err(AutomationError::InputInvalid {
                    message: format!(
                        "valeur obligatoire manquante (ligne {}, colonne `{}`)",
                        row_index + 1,
                        col_rule.name
                    ),
                });
            }
            if col_rule.unique {
                let tracker = unique_trackers.entry(col_rule.name.clone()).or_default();
                if !tracker.insert(raw.clone()) {
                    return Err(AutomationError::InputInvalid {
                        message: format!(
                            "doublon détecté sur la colonne unique `{}` (valeur `{raw}`, ligne {})",
                            col_rule.name,
                            row_index + 1
                        ),
                    });
                }
            }
            let typed = parse_typed_cell(raw, col_rule.column_type, row_index, &col_rule.name)?;
            let _ = typed_cells.insert(col_rule.name.clone(), typed);
        }
    } else {
        for (col, val) in &raw_cells {
            let _ = typed_cells.insert(col.clone(), TypedCellValue::Text(val.clone()));
        }
    }

    let row_id = match schema.and_then(|s| s.row_id_column.as_deref()) {
        Some(col_name) => {
            let id = raw_cells
                .get(col_name)
                .ok_or_else(|| AutomationError::InputInvalid {
                    message: format!("colonne row_id `{col_name}` absente"),
                })?
                .clone();
            if id.trim().is_empty() {
                return Err(AutomationError::InputInvalid {
                    message: format!("row_id vide à la ligne {}", row_index + 1),
                });
            }
            if !seen_row_ids.insert(id.clone()) {
                return Err(AutomationError::InputInvalid {
                    message: format!("row_id dupliqué `{id}` à la ligne {}", row_index + 1),
                });
            }
            id
        }
        None => format!("row-{row_index:06}"),
    };

    let row_digest = canonical_jcs_digest(&(&row_id, &raw_cells, &typed_cells))?;

    Ok(CsvDataRow {
        row_index,
        row_id,
        row_digest,
        raw_cells,
        typed_cells,
    })
}

fn parse_typed_cell(
    raw: &str,
    col_type: ColumnType,
    row_index: usize,
    col_name: &str,
) -> Result<TypedCellValue, AutomationError> {
    match col_type {
        ColumnType::IdentifierString | ColumnType::Text => Ok(TypedCellValue::Text(raw.to_owned())),
        ColumnType::IntegerMinorUnits => {
            parse_i64_strict(raw, row_index, col_name).map(TypedCellValue::Integer)
        }
        ColumnType::PositiveQuantity => {
            let val = parse_i64_strict(raw, row_index, col_name)?;
            if val <= 0 {
                return Err(AutomationError::InputInvalid {
                    message: format!(
                        "quantité strictement positive attendue à la ligne {}, colonne `{col_name}` (reçu `{raw}`)",
                        row_index + 1
                    ),
                });
            }
            Ok(TypedCellValue::Integer(val))
        }
        ColumnType::NonNegativeInteger => {
            let val = parse_i64_strict(raw, row_index, col_name)?;
            if val < 0 {
                return Err(AutomationError::InputInvalid {
                    message: format!(
                        "entier >= 0 attendu à la ligne {}, colonne `{col_name}` (reçu `{raw}`)",
                        row_index + 1
                    ),
                });
            }
            Ok(TypedCellValue::Integer(val))
        }
        ColumnType::CurrencyCode => {
            if raw.len() != 3 || !raw.bytes().all(|b| b.is_ascii_uppercase()) {
                return Err(AutomationError::InputInvalid {
                    message: format!(
                        "code devise ISO 3 majuscules attendu à la ligne {}, colonne `{col_name}` (reçu `{raw}`)",
                        row_index + 1
                    ),
                });
            }
            Ok(TypedCellValue::Text(raw.to_owned()))
        }
    }
}

fn parse_i64_strict(raw: &str, row_index: usize, col_name: &str) -> Result<i64, AutomationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AutomationError::InputInvalid {
            message: format!(
                "entier requis manquant à la ligne {}, colonne `{col_name}`",
                row_index + 1
            ),
        });
    }
    trimmed
        .parse::<i64>()
        .map_err(|_| AutomationError::InputInvalid {
            message: format!(
                "entier invalide `{raw}` à la ligne {}, colonne `{col_name}`",
                row_index + 1
            ),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t_m46_hyp_unl_030_single_pass_streaming_fails_fast_before_tail_rows() {
        // Row 1 has an invalid PositiveQuantity AND the tail exceeds max_rows=2.
        // Single-pass incremental streaming must fail immediately on row 1 (`InputInvalid`)
        // without pre-materializing the tail records into memory (`BoundExceeded`).
        let profile = CsvParseProfile {
            max_rows: 2,
            ..CsvParseProfile::default()
        };
        let schema = CsvSchema {
            columns: vec![CsvColumnSchema {
                name: String::from("qty"),
                column_type: ColumnType::PositiveQuantity,
                required: true,
                unique: false,
            }],
            row_id_column: None,
        };
        let csv = b"qty\nnot_a_number\n1\n2\n3\n4\n";
        let err = import_csv_revision(csv, &profile, Some(&schema), 1, None)
            .expect_err("row 1 invalid quantity must fail fast during streaming");
        assert!(
            matches!(err, AutomationError::InputInvalid { .. }),
            "expected InputInvalid on row 1 (streaming fail-fast), got {err:?}"
        );
    }
}
