// SPDX-License-Identifier: Apache-2.0
//! Éditeur intégré de validation et de correction locale CSV pour Automations (`UX-CSV-001`, F019).
//!
//! Principes :
//! - Lecture seule sur le fichier source du projet (le CSV d'origine n'est jamais modifié) ;
//! - Validation déterministe RFC 4180 sans appel modèle ;
//! - Ré-upload segmenté via [`crate::backend::BackendCommand::UploadAndSendCommand`] et
//!   [`ImportAutomationDataPayload`] (`ClientUpload` + `correction_provenance_ref`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use unicode_segmentation::UnicodeSegmentation;
use unleash_client::upload::build_upload_segments;
use unleash_domain::{AuthorityGeneration, CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::dto::{AutomationDataSource, ImportAutomationDataPayload};
use unleash_protocol::{CommandEnvelope, MAX_CLIENT_UPLOAD_BYTES};
use uuid::Uuid;

use super::theme::{Palette, ascii_fold_opt, border_type};
use crate::terminal::TerminalCapabilities;

/// Nombre maximal de lignes de données d'un import CSV (aligné daemon `MAX_CSV_ROWS`).
pub const MAX_CSV_ROWS: usize = 10_000;
/// Nombre maximal de colonnes d'un import CSV (aligné daemon `MAX_CSV_COLUMNS`).
pub const MAX_CSV_COLUMNS: usize = 64;
/// Taille maximale d'une cellule CSV en octets (alignée daemon `MAX_CSV_CELL_BYTES`).
pub const MAX_CSV_CELL_BYTES: usize = 64 * 1024;
/// Taille maximale d'une référence textuelle transmise au daemon (`MAX_TEXT_REF_BYTES`).
pub const MAX_TEXT_REF_BYTES: usize = 4096;

/// Anomalie détectée sur une cellule CSV.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvCellIssue {
    /// Index de ligne de données (0-based, hors en-tête).
    pub row_index: usize,
    /// Index de colonne (0-based).
    pub col_index: usize,
    /// Nom de la colonne d'en-tête.
    pub header: String,
    /// Valeur brute observée.
    pub raw_value: String,
    /// Explication lisible de l'anomalie.
    pub message: String,
}

/// Document CSV analysé et ses anomalies courantes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCsvDocument {
    /// Colonnes d'en-tête.
    pub headers: Vec<String>,
    /// Lignes de données (même largeur que `headers`).
    pub rows: Vec<Vec<String>>,
    /// Liste déterministe d'erreurs cellule par cellule.
    pub issues: Vec<CsvCellIssue>,
}

/// État modal de l'outil intégré de correction CSV (`UX-CSV-001`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvRepairModalState {
    /// Projet cible pour l'import corrigé.
    pub project_id: Option<ProjectId>,
    /// Chemin du fichier d'origine (lu seul, jamais modifié).
    pub source_path: Option<PathBuf>,
    /// Libellé lisible de source pour `correction_provenance_ref`.
    pub source_label: String,
    /// Référence parente éventuelle de révision de données.
    pub parent_data_revision_ref: Option<String>,
    /// Séparateur explicite détecté (`','` -> `"rfc4180"` ou `';'` -> `"csv_semicolon"`).
    pub separator: char,
    /// Colonnes d'en-tête.
    pub headers: Vec<String>,
    /// Lignes éditables en mémoire.
    pub rows: Vec<Vec<String>>,
    /// Anomalies courantes calculées localement.
    pub issues: Vec<CsvCellIssue>,
    /// Ligne de données sélectionnée (0-based).
    pub cursor_row: usize,
    /// Colonne sélectionnée (0-based).
    pub cursor_col: usize,
    /// Édition inline active sur la cellule sélectionnée.
    pub editing: bool,
    /// Tampon d'édition inline.
    pub edit_buf: String,
    /// Curseur en grappes de graphèmes dans `edit_buf`.
    pub edit_cursor: usize,
    /// Invitation de chemin fichier CSV lorsque ouvert sans document préchargé.
    pub path_prompt: bool,
    /// Chemin saisi dans l'invite d'ouverture.
    pub path_buf: String,
    /// Curseur en grappes dans `path_buf`.
    pub path_cursor: usize,
    /// Indique qu'au moins une cellule a été corrigée en mémoire.
    pub dirty: bool,
    /// Dernière erreur locale à afficher dans la modale.
    pub last_error: Option<String>,
    /// Empreinte SHA-256 calculée du dernier envoi.
    pub last_upload_sha256: Option<String>,
    /// Référence de provenance générée au dernier envoi.
    pub last_correction_provenance_ref: Option<String>,
}

/// Issue d'une action clavier dans la modale de correction CSV.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CsvModalAction {
    /// Aucune action réseau, message d'état optionnel.
    Stay(Option<String>),
    /// Fermer la modale sans modifier le fichier d'origine.
    Close(String),
    /// Upload segmenté et commande `ImportAutomationData` prêts à émettre.
    SubmitUpload {
        /// Enveloppe signée `ImportAutomationData` référençant `ClientUpload`.
        envelope: Box<CommandEnvelope>,
        /// Octets CSV RFC 4180 corrigés.
        payload_bytes: Vec<u8>,
        /// Empreinte SHA-256 canonique calculée.
        sha256_hex: String,
        /// Référence de provenance attribuée.
        correction_provenance_ref: String,
    },
}

fn grapheme_len(s: &str) -> usize {
    s.graphemes(true).count()
}

fn byte_index_at_grapheme(s: &str, grapheme_idx: usize) -> usize {
    if grapheme_idx == 0 {
        return 0;
    }
    s.grapheme_indices(true)
        .nth(grapheme_idx)
        .map_or(s.len(), |(idx, _)| idx)
}

fn insert_graphemes_at(buf: &mut String, cursor: &mut usize, text: &str) {
    if text.is_empty() {
        return;
    }
    let idx = byte_index_at_grapheme(buf, *cursor);
    buf.insert_str(idx, text);
    let insertion_end = idx.saturating_add(text.len());
    *cursor = buf
        .grapheme_indices(true)
        .take_while(|(start, _)| *start < insertion_end)
        .count();
}

fn backspace_grapheme(buf: &mut String, cursor: &mut usize) -> bool {
    if *cursor == 0 {
        return false;
    }
    let end = byte_index_at_grapheme(buf, *cursor);
    let start = byte_index_at_grapheme(buf, cursor.saturating_sub(1));
    if start < end {
        buf.replace_range(start..end, "");
        *cursor = cursor.saturating_sub(1);
        return true;
    }
    false
}

fn delete_grapheme(buf: &mut String, cursor: &mut usize) -> bool {
    let total = grapheme_len(buf);
    if *cursor >= total {
        return false;
    }
    let start = byte_index_at_grapheme(buf, *cursor);
    let end = byte_index_at_grapheme(buf, cursor.saturating_add(1));
    if start < end {
        buf.replace_range(start..end, "");
        return true;
    }
    false
}

/// Analyse une chaîne CSV RFC 4180 (virgule) complète et retourne en-têtes + lignes normalisées.
///
/// # Errors
/// Retourne une erreur si le CSV est vide, comporte des guillemets non fermés ou une ligne sans colonnes.
pub fn parse_rfc4180_csv(raw: &str) -> Result<(Vec<String>, Vec<Vec<String>>), String> {
    parse_csv_with_separator(raw, ',')
}

fn detect_csv_separator(raw: &str) -> char {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut quoted = false;
    let mut semicolon = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                } else {
                    quoted = false;
                }
            }
            continue;
        }
        match ch {
            '"' => quoted = true,
            '\r' | '\n' => break,
            ',' => return ',',
            ';' => semicolon = true,
            _ => {}
        }
    }
    if semicolon { ';' } else { ',' }
}

fn parse_csv_with_separator(
    raw: &str,
    separator: char,
) -> Result<(Vec<String>, Vec<Vec<String>>), String> {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut current_cell = String::new();
    let mut in_quotes = false;
    let mut field_start = true;
    let mut after_closing_quote = false;
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                    current_cell.push('"');
                } else {
                    in_quotes = false;
                    after_closing_quote = true;
                }
            } else {
                current_cell.push(ch);
            }
            continue;
        }

        if ch == '\r' && chars.peek() != Some(&'\n') {
            return Err(String::from(
                "Retour chariot CR isolé interdit hors cellule citée",
            ));
        }
        if after_closing_quote && ch != separator && ch != '\r' && ch != '\n' {
            return Err(String::from("Guillemet CSV suivi de caractères inattendus"));
        }
        match ch {
            '"' => {
                if !field_start {
                    return Err(String::from(
                        "Guillemet CSV inattendu dans une cellule non citée",
                    ));
                }
                in_quotes = true;
                field_start = false;
            }
            c if c == separator => {
                current_row.push(std::mem::take(&mut current_cell));
                field_start = true;
                after_closing_quote = false;
            }
            '\r' => {
                let _ = chars.next();
                push_parsed_record(&mut records, &mut current_row, &mut current_cell);
                field_start = true;
                after_closing_quote = false;
            }
            '\n' => {
                push_parsed_record(&mut records, &mut current_row, &mut current_cell);
                field_start = true;
                after_closing_quote = false;
            }
            other => {
                current_cell.push(other);
                field_start = false;
            }
        }
    }

    if in_quotes {
        return Err(String::from("Guillemet RFC 4180 non refermé dans le CSV"));
    }
    if !field_start || !current_cell.is_empty() || !current_row.is_empty() {
        push_parsed_record(&mut records, &mut current_row, &mut current_cell);
    }

    let Some(headers) = records.first().cloned() else {
        return Err(String::from("Le fichier CSV ne contient aucun en-tête"));
    };
    if headers.is_empty() || headers.iter().any(|h| h.trim().is_empty()) {
        return Err(String::from("En-tête CSV vide"));
    }
    validate_unique_headers(&headers)?;
    let width = headers.len();
    let mut rows = Vec::with_capacity(records.len().saturating_sub(1));
    for (idx, row) in records.into_iter().skip(1).enumerate() {
        if row.len() != width {
            return Err(format!(
                "Nombre de colonnes incohérent à la ligne {} : attendu {}, observé {}",
                idx + 2,
                width,
                row.len()
            ));
        }
        rows.push(row);
    }
    validate_csv_bounds(&headers, &rows)?;
    Ok((headers, rows))
}

fn push_parsed_record(
    records: &mut Vec<Vec<String>>,
    current_row: &mut Vec<String>,
    current_cell: &mut String,
) {
    current_row.push(std::mem::take(current_cell));
    records.push(std::mem::take(current_row));
}

fn validate_unique_headers(headers: &[String]) -> Result<(), String> {
    let mut names = BTreeSet::new();
    if let Some(duplicate) = headers.iter().find(|h| !names.insert(h.as_str())) {
        return Err(format!("Nom de colonne dupliqué `{duplicate}`"));
    }
    Ok(())
}

fn validate_csv_bounds(headers: &[String], rows: &[Vec<String>]) -> Result<(), String> {
    if headers.len() > MAX_CSV_COLUMNS {
        return Err(format!(
            "Nombre de colonnes CSV ({}) dépasse la borne {MAX_CSV_COLUMNS}",
            headers.len()
        ));
    }
    if rows.len() > MAX_CSV_ROWS {
        return Err(format!(
            "Nombre de lignes CSV ({}) dépasse la borne {MAX_CSV_ROWS}",
            rows.len()
        ));
    }
    for (col_idx, h) in headers.iter().enumerate() {
        if h.len() > MAX_CSV_CELL_BYTES {
            return Err(format!(
                "En-tête colonne {} dépasse la borne {MAX_CSV_CELL_BYTES} octets",
                col_idx + 1
            ));
        }
    }
    for (row_idx, row) in rows.iter().enumerate() {
        for (col_idx, cell) in row.iter().enumerate() {
            if cell.len() > MAX_CSV_CELL_BYTES {
                return Err(format!(
                    "Cellule L{} C{} dépasse la borne {MAX_CSV_CELL_BYTES} octets",
                    row_idx + 1,
                    col_idx + 1
                ));
            }
        }
    }
    Ok(())
}

fn header_requires_non_negative_number(header: &str) -> bool {
    let norm = header
        .trim()
        .to_ascii_lowercase()
        .replace(['é', 'è', 'ê'], "e");
    [
        "quantite", "quantity", "qty", "qte", "montant", "amount", "price", "prix", "total",
        "budget", "count", "nombre", "stock", "units",
    ]
    .iter()
    .any(|kw| {
        norm.split(|ch: char| !ch.is_alphanumeric())
            .any(|part| part == *kw)
    })
}

fn header_requires_numeric(header: &str) -> bool {
    if header_requires_non_negative_number(header) {
        return true;
    }
    let norm = header.trim().to_ascii_lowercase();
    ["score", "rate", "taux", "ratio", "weight", "poids", "value"]
        .iter()
        .any(|kw| norm == *kw || norm.ends_with(&format!("_{kw}")))
}

/// Valide déterministement toutes les cellules d'un document CSV.
#[must_use]
pub fn validate_csv_cells(headers: &[String], rows: &[Vec<String>]) -> Vec<CsvCellIssue> {
    let mut numeric_cols = BTreeSet::new();
    let mut non_negative_cols = BTreeSet::new();
    for (col_idx, header) in headers.iter().enumerate() {
        if header_requires_non_negative_number(header) {
            numeric_cols.insert(col_idx);
            non_negative_cols.insert(col_idx);
        } else if header_requires_numeric(header) {
            numeric_cols.insert(col_idx);
        } else {
            let mut parsed_count = 0usize;
            let mut non_empty_count = 0usize;
            for row in rows {
                if let Some(cell) = row.get(col_idx) {
                    let trimmed = cell.trim();
                    if !trimmed.is_empty() {
                        non_empty_count = non_empty_count.saturating_add(1);
                        if trimmed.parse::<f64>().is_ok() {
                            parsed_count = parsed_count.saturating_add(1);
                        }
                    }
                }
            }
            if non_empty_count > 1 && parsed_count.saturating_mul(2) > non_empty_count {
                numeric_cols.insert(col_idx);
            }
        }
    }

    let mut issues = Vec::new();
    for (row_idx, row) in rows.iter().enumerate() {
        for (col_idx, header) in headers.iter().enumerate() {
            let raw = row.get(col_idx).map_or("", String::as_str);
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                if numeric_cols.contains(&col_idx) {
                    issues.push(CsvCellIssue {
                        row_index: row_idx,
                        col_index: col_idx,
                        header: header.clone(),
                        raw_value: raw.to_owned(),
                        message: format!(
                            "Ligne {} colonne '{}' : valeur numérique requise (vide)",
                            row_idx + 1,
                            header
                        ),
                    });
                }
                continue;
            }
            if numeric_cols.contains(&col_idx) {
                match trimmed.parse::<f64>() {
                    Err(_) => issues.push(CsvCellIssue {
                        row_index: row_idx,
                        col_index: col_idx,
                        header: header.clone(),
                        raw_value: raw.to_owned(),
                        message: format!(
                            "Ligne {} colonne '{}' : nombre invalide `{}`",
                            row_idx + 1,
                            header,
                            trimmed
                        ),
                    }),
                    Ok(v) if !v.is_finite() => issues.push(CsvCellIssue {
                        row_index: row_idx,
                        col_index: col_idx,
                        header: header.clone(),
                        raw_value: raw.to_owned(),
                        message: format!(
                            "Ligne {} colonne '{}' : nombre non fini `{}`",
                            row_idx + 1,
                            header,
                            trimmed
                        ),
                    }),
                    Ok(v) if non_negative_cols.contains(&col_idx) && v < 0.0 => {
                        issues.push(CsvCellIssue {
                            row_index: row_idx,
                            col_index: col_idx,
                            header: header.clone(),
                            raw_value: raw.to_owned(),
                            message: format!(
                                "Ligne {} colonne '{}' : valeur négative interdite ({})",
                                row_idx + 1,
                                header,
                                trimmed
                            ),
                        });
                    }
                    Ok(_) => {}
                }
            }
        }
    }
    issues
}

/// Analyse et valide un contenu CSV complet (virgule RFC 4180 ou `;` si détecté dans l'en-tête).
///
/// # Errors
/// Propage les erreurs de structure RFC 4180 et bornes daemon.
pub fn parse_and_validate_csv(raw: &str) -> Result<ParsedCsvDocument, String> {
    parse_and_validate_csv_with_separator(raw, ',').map(|(doc, _)| doc)
}

fn parse_and_validate_csv_with_separator(
    raw: &str,
    default_sep: char,
) -> Result<(ParsedCsvDocument, char), String> {
    let sep = if default_sep == ',' {
        detect_csv_separator(raw)
    } else {
        default_sep
    };
    let (headers, rows) = parse_csv_with_separator(raw, sep)?;
    let issues = validate_csv_cells(&headers, &rows);
    Ok((
        ParsedCsvDocument {
            headers,
            rows,
            issues,
        },
        sep,
    ))
}

/// Sérialise les en-têtes et lignes au format canonique RFC 4180 (LF, séparateur `,`).
#[must_use]
pub fn serialize_rfc4180_csv(headers: &[String], rows: &[Vec<String>]) -> Vec<u8> {
    serialize_csv_with_separator(headers, rows, ',')
}

fn serialize_csv_with_separator(
    headers: &[String],
    rows: &[Vec<String>],
    separator: char,
) -> Vec<u8> {
    fn write_cell(out: &mut String, cell: &str, separator: char) {
        let needs_quote = cell.contains([separator, '"', '\n', '\r']);
        if !needs_quote {
            out.push_str(cell);
            return;
        }
        out.push('"');
        for ch in cell.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    }

    let mut out = String::new();
    for (idx, h) in headers.iter().enumerate() {
        if idx > 0 {
            out.push(separator);
        }
        write_cell(&mut out, h, separator);
    }
    out.push('\n');
    for row in rows {
        for (idx, cell) in row.iter().enumerate() {
            if idx > 0 {
                out.push(separator);
            }
            write_cell(&mut out, cell, separator);
        }
        out.push('\n');
    }
    out.into_bytes()
}

fn bounded_provenance_ref(source_label: &str, prefix: &str) -> String {
    let head = "tui:csv-repair:";
    let tail = format!(":{prefix}");
    let max_label_bytes = MAX_TEXT_REF_BYTES.saturating_sub(head.len() + tail.len());
    let mut trimmed = String::new();
    for ch in source_label.chars() {
        if trimmed.len().saturating_add(ch.len_utf8()) > max_label_bytes {
            break;
        }
        trimmed.push(ch);
    }
    format!("{head}{trimmed}{tail}")
}

impl CsvRepairModalState {
    /// Ouvre une modale pré-remplie par un inviteur de chemin fichier CSV (lecture seule).
    #[must_use]
    pub fn open_path_prompt(
        project_id: Option<ProjectId>,
        initial_path: &str,
        parent_data_revision_ref: Option<String>,
    ) -> Self {
        let trimmed = initial_path.trim().to_owned();
        let cursor = grapheme_len(&trimmed);
        Self {
            project_id,
            source_path: None,
            source_label: String::from("fichier-csv"),
            parent_data_revision_ref,
            separator: ',',
            headers: Vec::new(),
            rows: Vec::new(),
            issues: Vec::new(),
            cursor_row: 0,
            cursor_col: 0,
            editing: false,
            edit_buf: String::new(),
            edit_cursor: 0,
            path_prompt: true,
            path_buf: trimmed,
            path_cursor: cursor,
            dirty: false,
            last_error: None,
            last_upload_sha256: None,
            last_correction_provenance_ref: None,
        }
    }

    /// Charge et analyse un contenu CSV brut en mémoire sans toucher aucun fichier disque.
    ///
    /// # Errors
    /// Retourne une erreur si le CSV n'est pas valide selon RFC 4180.
    pub fn from_csv_str(
        project_id: Option<ProjectId>,
        source_label: impl Into<String>,
        raw_csv: &str,
        parent_data_revision_ref: Option<String>,
    ) -> Result<Self, String> {
        let (doc, sep) = parse_and_validate_csv_with_separator(raw_csv, ',')?;
        let mut st = Self {
            project_id,
            source_path: None,
            source_label: source_label.into(),
            parent_data_revision_ref,
            separator: sep,
            headers: doc.headers,
            rows: doc.rows,
            issues: doc.issues,
            cursor_row: 0,
            cursor_col: 0,
            editing: false,
            edit_buf: String::new(),
            edit_cursor: 0,
            path_prompt: false,
            path_buf: String::new(),
            path_cursor: 0,
            dirty: false,
            last_error: None,
            last_upload_sha256: None,
            last_correction_provenance_ref: None,
        };
        st.focus_first_issue();
        Ok(st)
    }

    /// Charge et analyse un contenu CSV brut en mémoire avec un séparateur explicite (`','` ou `';'`).
    ///
    /// # Errors
    /// Retourne une erreur si le CSV n'est pas valide selon RFC 4180 ou dépasse les bornes daemon.
    pub fn from_csv_str_with_separator(
        project_id: Option<ProjectId>,
        source_label: impl Into<String>,
        raw_csv: &str,
        separator: char,
        parent_data_revision_ref: Option<String>,
    ) -> Result<Self, String> {
        let (headers, rows) = parse_csv_with_separator(raw_csv, separator)?;
        let issues = validate_csv_cells(&headers, &rows);
        let mut st = Self {
            project_id,
            source_path: None,
            source_label: source_label.into(),
            parent_data_revision_ref,
            separator,
            headers,
            rows,
            issues,
            cursor_row: 0,
            cursor_col: 0,
            editing: false,
            edit_buf: String::new(),
            edit_cursor: 0,
            path_prompt: false,
            path_buf: String::new(),
            path_cursor: 0,
            dirty: false,
            last_error: None,
            last_upload_sha256: None,
            last_correction_provenance_ref: None,
        };
        st.focus_first_issue();
        Ok(st)
    }

    /// Charge en lecture seule un fichier CSV depuis le disque (jamais modifié).
    ///
    /// # Errors
    /// Retourne une erreur sur I/O, dépassement de 10 MiB ou CSV invalide.
    pub fn load_from_path(&mut self, path: &Path) -> Result<(), String> {
        let meta = std::fs::metadata(path)
            .map_err(|e| format!("Impossible de lire `{}` : {e}", path.display()))?;
        if meta.len() > MAX_CLIENT_UPLOAD_BYTES {
            return Err(format!(
                "Fichier CSV trop volumineux ({} octets > 10 MiB)",
                meta.len()
            ));
        }
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("Lecture UTF-8 de `{}` impossible : {e}", path.display()))?;
        let (doc, sep) = parse_and_validate_csv_with_separator(&raw, ',')?;
        self.source_path = Some(path.to_path_buf());
        self.source_label = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        self.separator = sep;
        self.headers = doc.headers;
        self.rows = doc.rows;
        self.issues = doc.issues;
        self.path_prompt = false;
        self.dirty = false;
        self.last_error = None;
        self.focus_first_issue();
        Ok(())
    }

    /// Retourne le nom de profil parser attendu par le daemon (`"rfc4180"` ou `"csv_semicolon"`).
    #[must_use]
    pub const fn parser_profile_name(&self) -> &'static str {
        if self.separator == ';' {
            "csv_semicolon"
        } else {
            "rfc4180"
        }
    }

    /// Place le curseur sur la première cellule en anomalie s'il en existe.
    pub fn focus_first_issue(&mut self) {
        if let Some(first) = self.issues.first() {
            self.cursor_row = first.row_index;
            self.cursor_col = first.col_index;
        }
    }

    /// Revalide toutes les cellules après une correction locale.
    pub fn revalidate(&mut self) {
        self.issues = validate_csv_cells(&self.headers, &self.rows);
    }

    /// Indique si la cellule sélectionnée présente actuellement une anomalie.
    #[must_use]
    pub fn issue_at(&self, row_idx: usize, col_idx: usize) -> Option<&CsvCellIssue> {
        self.issues
            .iter()
            .find(|it| it.row_index == row_idx && it.col_index == col_idx)
    }

    /// Traite un événement clavier dans la modale de correction CSV.
    pub fn handle_key(&mut self, key: KeyEvent) -> CsvModalAction {
        if self.path_prompt {
            return self.handle_path_prompt_key(key);
        }
        if self.editing {
            return self.handle_cell_edit_key(key);
        }
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => CsvModalAction::Close(String::from(
                "Édition CSV fermée (fichier d'origine inchangé)",
            )),
            (KeyCode::Up | KeyCode::Char('k'), KeyModifiers::NONE) => {
                self.cursor_row = self.cursor_row.saturating_sub(1);
                CsvModalAction::Stay(None)
            }
            (KeyCode::Down | KeyCode::Char('j'), KeyModifiers::NONE) => {
                if self.cursor_row.saturating_add(1) < self.rows.len() {
                    self.cursor_row = self.cursor_row.saturating_add(1);
                }
                CsvModalAction::Stay(None)
            }
            (KeyCode::Left | KeyCode::Char('h'), KeyModifiers::NONE) => {
                self.cursor_col = self.cursor_col.saturating_sub(1);
                CsvModalAction::Stay(None)
            }
            (KeyCode::Right | KeyCode::Char('l'), KeyModifiers::NONE) => {
                if self.cursor_col.saturating_add(1) < self.headers.len() {
                    self.cursor_col = self.cursor_col.saturating_add(1);
                }
                CsvModalAction::Stay(None)
            }
            (KeyCode::Tab, _) => {
                if !self.issues.is_empty() {
                    let pos = self
                        .issues
                        .iter()
                        .position(|i| {
                            (i.row_index, i.col_index) > (self.cursor_row, self.cursor_col)
                        })
                        .unwrap_or(0);
                    if let Some(target) = self.issues.get(pos) {
                        self.cursor_row = target.row_index;
                        self.cursor_col = target.col_index;
                    }
                }
                CsvModalAction::Stay(None)
            }
            (KeyCode::Enter, _) | (KeyCode::Char('e'), KeyModifiers::NONE) => {
                if let Some(row) = self.rows.get(self.cursor_row)
                    && let Some(val) = row.get(self.cursor_col)
                {
                    self.editing = true;
                    self.edit_buf = val.clone();
                    self.edit_cursor = grapheme_len(&self.edit_buf);
                    self.last_error = None;
                }
                CsvModalAction::Stay(None)
            }
            (KeyCode::Char('s'), KeyModifiers::CONTROL)
            | (KeyCode::Char('w'), KeyModifiers::NONE) => self.prepare_upload_action(),
            _ => CsvModalAction::Stay(None),
        }
    }

    /// Gère un collage terminal (`Event::Paste`) selon le sous-mode actif.
    pub fn handle_paste(&mut self, pasted: &str) {
        if self.path_prompt {
            let single_line = pasted.replace(['\r', '\n'], "");
            insert_graphemes_at(&mut self.path_buf, &mut self.path_cursor, &single_line);
        } else if self.editing {
            insert_graphemes_at(&mut self.edit_buf, &mut self.edit_cursor, pasted);
        }
    }

    fn handle_path_prompt_key(&mut self, key: KeyEvent) -> CsvModalAction {
        match key.code {
            KeyCode::Esc => CsvModalAction::Close(String::from("Ouverture CSV annulée")),
            KeyCode::Enter => {
                let candidate = self.path_buf.trim().to_owned();
                if candidate.is_empty() {
                    self.last_error = Some(String::from("Chemin CSV requis"));
                    return CsvModalAction::Stay(None);
                }
                if let Err(err) = self.load_from_path(Path::new(&candidate)) {
                    self.last_error = Some(err);
                    return CsvModalAction::Stay(None);
                }
                let summary = if self.issues.is_empty() {
                    format!(
                        "CSV chargé ({}, {} lignes valides)",
                        self.source_label,
                        self.rows.len()
                    )
                } else {
                    format!(
                        "CSV chargé ({}) : {} anomalie(s) détectée(s) localement",
                        self.source_label,
                        self.issues.len()
                    )
                };
                CsvModalAction::Stay(Some(summary))
            }
            KeyCode::Backspace => {
                backspace_grapheme(&mut self.path_buf, &mut self.path_cursor);
                CsvModalAction::Stay(None)
            }
            KeyCode::Delete => {
                delete_grapheme(&mut self.path_buf, &mut self.path_cursor);
                CsvModalAction::Stay(None)
            }
            KeyCode::Left => {
                self.path_cursor = self.path_cursor.saturating_sub(1);
                CsvModalAction::Stay(None)
            }
            KeyCode::Right => {
                if self.path_cursor < grapheme_len(&self.path_buf) {
                    self.path_cursor = self.path_cursor.saturating_add(1);
                }
                CsvModalAction::Stay(None)
            }
            KeyCode::Home => {
                self.path_cursor = 0;
                CsvModalAction::Stay(None)
            }
            KeyCode::End => {
                self.path_cursor = grapheme_len(&self.path_buf);
                CsvModalAction::Stay(None)
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL) && !c.is_control() =>
            {
                let mut tmp = [0u8; 4];
                insert_graphemes_at(
                    &mut self.path_buf,
                    &mut self.path_cursor,
                    c.encode_utf8(&mut tmp),
                );
                self.last_error = None;
                CsvModalAction::Stay(None)
            }
            _ => CsvModalAction::Stay(None),
        }
    }

    fn handle_cell_edit_key(&mut self, key: KeyEvent) -> CsvModalAction {
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => {
                self.editing = false;
                self.edit_buf.clear();
                self.edit_cursor = 0;
                CsvModalAction::Stay(None)
            }
            (KeyCode::Enter, _) => {
                if let Some(row) = self.rows.get_mut(self.cursor_row)
                    && let Some(cell) = row.get_mut(self.cursor_col)
                {
                    self.edit_buf.trim().clone_into(cell);
                    self.dirty = true;
                }
                self.editing = false;
                self.edit_buf.clear();
                self.edit_cursor = 0;
                self.revalidate();
                if let Some(err) = self.issue_at(self.cursor_row, self.cursor_col) {
                    self.last_error = Some(err.message.clone());
                } else {
                    self.last_error = None;
                }
                CsvModalAction::Stay(Some(if self.issues.is_empty() {
                    String::from(
                        "Cellule corrigée — CSV valide, Ctrl+S pour téléverser vers le daemon",
                    )
                } else {
                    format!(
                        "Cellule mise à jour — {} anomalie(s) restante(s)",
                        self.issues.len()
                    )
                }))
            }
            (KeyCode::Backspace, _) => {
                backspace_grapheme(&mut self.edit_buf, &mut self.edit_cursor);
                CsvModalAction::Stay(None)
            }
            (KeyCode::Delete, _) => {
                delete_grapheme(&mut self.edit_buf, &mut self.edit_cursor);
                CsvModalAction::Stay(None)
            }
            (KeyCode::Left, _) => {
                self.edit_cursor = self.edit_cursor.saturating_sub(1);
                CsvModalAction::Stay(None)
            }
            (KeyCode::Right, _) => {
                if self.edit_cursor < grapheme_len(&self.edit_buf) {
                    self.edit_cursor = self.edit_cursor.saturating_add(1);
                }
                CsvModalAction::Stay(None)
            }
            (KeyCode::Home, _) => {
                self.edit_cursor = 0;
                CsvModalAction::Stay(None)
            }
            (KeyCode::End, _) => {
                self.edit_cursor = grapheme_len(&self.edit_buf);
                CsvModalAction::Stay(None)
            }
            (KeyCode::Char(c), mod_k)
                if !mod_k.contains(KeyModifiers::CONTROL) && !c.is_control() =>
            {
                let mut tmp = [0u8; 4];
                insert_graphemes_at(
                    &mut self.edit_buf,
                    &mut self.edit_cursor,
                    c.encode_utf8(&mut tmp),
                );
                CsvModalAction::Stay(None)
            }
            _ => CsvModalAction::Stay(None),
        }
    }

    fn prepare_upload_action(&mut self) -> CsvModalAction {
        self.revalidate();
        if let Some(first) = self.issues.first() {
            self.cursor_row = first.row_index;
            self.cursor_col = first.col_index;
            let msg = format!(
                "Envoi bloqué : {} anomalie(s) restante(s) ({})",
                self.issues.len(),
                first.message
            );
            self.last_error = Some(msg.clone());
            return CsvModalAction::Stay(Some(msg));
        }

        let Some(project_id) = self.project_id else {
            let msg = String::from(
                "Envoi bloqué : sélectionnez d'abord un projet cible avant d'importer les données corrigées",
            );
            self.last_error = Some(msg.clone());
            return CsvModalAction::Stay(Some(msg));
        };

        if let Err(err) = validate_unique_headers(&self.headers) {
            self.last_error = Some(err.clone());
            return CsvModalAction::Stay(Some(err));
        }
        if let Err(err) = validate_csv_bounds(&self.headers, &self.rows) {
            self.last_error = Some(err.clone());
            return CsvModalAction::Stay(Some(err));
        }
        if let Some(parent_ref) = &self.parent_data_revision_ref
            && parent_ref.len() > MAX_TEXT_REF_BYTES
        {
            let msg = format!(
                "Envoi bloqué : parent_data_revision_ref dépasse {MAX_TEXT_REF_BYTES} octets"
            );
            self.last_error = Some(msg.clone());
            return CsvModalAction::Stay(Some(msg));
        }

        let payload_bytes = serialize_csv_with_separator(&self.headers, &self.rows, self.separator);
        let command_id = CommandId::from_uuid(crate::backend::fresh_uuid());
        let (_segs, summary) =
            match build_upload_segments(command_id, &payload_bytes, 1_048_576, 262_144) {
                Ok(pair) => pair,
                Err(err) => {
                    let msg = format!("Upload CSV refusé localement : {err}");
                    self.last_error = Some(msg.clone());
                    return CsvModalAction::Stay(Some(msg));
                }
            };

        let sha256_hex = summary.sha256.to_string();
        let prefix: String = sha256_hex.chars().take(12).collect();
        let correction_provenance_ref = bounded_provenance_ref(&self.source_label, &prefix);
        let row_limit = u64::from(
            u32::try_from(self.rows.len().max(1))
                .unwrap_or_else(|_| u32::try_from(MAX_CSV_ROWS).unwrap_or(10_000)),
        );

        let payload = ImportAutomationDataPayload {
            source: AutomationDataSource::ClientUpload {
                byte_length: summary.byte_length,
                sha256: summary.sha256,
            },
            source_binding_id: None,
            parent_data_revision_ref: self.parent_data_revision_ref.clone(),
            correction_provenance_ref: Some(correction_provenance_ref.clone()),
            schema_ref: None,
            parser_profile: Some(String::from(self.parser_profile_name())),
            max_rows: Some(row_limit),
        };

        let Ok(serde_json::Value::Object(payload_map)) = serde_json::to_value(&payload) else {
            self.last_error = Some(String::from(
                "Sérialisation ImportAutomationData impossible",
            ));
            return CsvModalAction::Stay(None);
        };

        let envelope = Box::new(CommandEnvelope {
            protocol_version: unleash_protocol::ProtocolVersion,
            command_id,
            request_id: RequestId::from_uuid(crate::backend::fresh_uuid()),
            authority_generation: AuthorityGeneration::from_uuid(Uuid::nil()),
            actor_ref: None,
            command_type: String::from("ImportAutomationData"),
            project_id: Some(project_id),
            aggregate_id: crate::backend::fresh_uuid(),
            expected_revision: Revision::INITIAL,
            payload: payload_map,
        });

        self.last_upload_sha256 = Some(sha256_hex.clone());
        self.last_correction_provenance_ref = Some(correction_provenance_ref.clone());
        self.last_error = None;

        CsvModalAction::SubmitUpload {
            envelope,
            payload_bytes,
            sha256_hex,
            correction_provenance_ref,
        }
    }

    /// Dessine la modale intégrée de correction CSV au-dessus de l'écran actif.
    pub fn render(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        caps: &TerminalCapabilities,
        palette: &Palette,
    ) {
        let width = area.width.saturating_sub(4).clamp(40, 108);
        let height = area.height.saturating_sub(4).clamp(12, 26);
        let x = area.x + area.width.saturating_sub(width) / 2;
        let y = area.y + area.height.saturating_sub(height) / 2;
        let popup = Rect::new(x, y, width, height);

        let a = caps.ascii_only;
        frame.render_widget(Clear, popup);

        let title = ascii_fold_opt(
            a,
            &format!(
                " Correction CSV locale ({}) — source originale non modifiee ",
                self.source_label
            ),
        );
        let block = Block::bordered()
            .title(title)
            .border_type(border_type(a))
            .border_style(Style::default().fg(palette.accent))
            .style(Style::default().bg(palette.surface).fg(palette.fg));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);

        if inner.height < 4 || inner.width < 20 {
            return;
        }

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Min(3),
                Constraint::Length(3),
            ])
            .split(inner);

        let (Some(head_area), Some(body_area), Some(foot_area)) = (
            chunks.first().copied(),
            chunks.get(1).copied(),
            chunks.get(2).copied(),
        ) else {
            return;
        };

        let status_summary = self.render_status_summary(a);
        frame.render_widget(
            Paragraph::new(status_summary).wrap(Wrap { trim: false }),
            head_area,
        );

        let body_lines = self.render_body_lines(body_area.height, palette);
        frame.render_widget(
            Paragraph::new(body_lines).wrap(Wrap { trim: false }),
            body_area,
        );

        let err_or_issue = self
            .last_error
            .clone()
            .or_else(|| {
                self.issue_at(self.cursor_row, self.cursor_col)
                    .map(|i| i.message.clone())
            })
            .unwrap_or_else(|| {
                if self.editing {
                    ascii_fold_opt(a, "Entree : valider cellule | Esc : annuler edition")
                } else {
                    ascii_fold_opt(
                        a,
                        "Fleches/hjkl : deplacer | Tab : anomalie suiv. | Entree/e : editer | Ctrl+S : envoyer | Esc : fermer",
                    )
                }
            });
        frame.render_widget(
            Paragraph::new(err_or_issue)
                .style(Style::default().fg(
                    if self.last_error.is_some() || !self.issues.is_empty() {
                        palette.warning
                    } else {
                        palette.ok
                    },
                ))
                .wrap(Wrap { trim: false }),
            foot_area,
        );
    }

    fn render_status_summary(&self, ascii: bool) -> String {
        if self.path_prompt {
            ascii_fold_opt(
                ascii,
                "Saisissez le chemin du fichier CSV du projet a inspecter (lecture seule) puis Entree :",
            )
        } else if self.issues.is_empty() {
            ascii_fold_opt(
                ascii,
                &format!(
                    "[OK] {} lignes valides | Ctrl+S : televerser ClientUpload + ImportAutomationData",
                    self.rows.len()
                ),
            )
        } else {
            ascii_fold_opt(
                ascii,
                &format!(
                    "[BLOQUE] {} anomalie(s) | Tab : cellule fautive | Entree : corriger | Ctrl+S : importer",
                    self.issues.len()
                ),
            )
        }
    }

    fn render_body_lines(&self, body_height: u16, palette: &Palette) -> Vec<Line<'static>> {
        if self.path_prompt {
            return vec![Line::from(Span::styled(
                format!("Chemin CSV : {}_", self.path_buf),
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ))];
        }
        let mut lines: Vec<Line<'static>> = Vec::new();
        let header_line = self
            .headers
            .iter()
            .enumerate()
            .map(|(i, h)| format!("[{i}] {h}"))
            .collect::<Vec<_>>()
            .join(" | ");
        lines.push(Line::from(Span::styled(
            header_line,
            Style::default().add_modifier(Modifier::BOLD),
        )));

        let max_rows_vis = usize::from(body_height.saturating_sub(2)).max(1);
        let start_row = self.cursor_row.saturating_sub(max_rows_vis / 2);
        for (r_idx, row) in self
            .rows
            .iter()
            .enumerate()
            .skip(start_row)
            .take(max_rows_vis)
        {
            let mut spans = vec![Span::raw(format!("L{}: ", r_idx + 1))];
            for (c_idx, cell) in row.iter().enumerate() {
                if c_idx > 0 {
                    spans.push(Span::raw(" | "));
                }
                let is_cur = r_idx == self.cursor_row && c_idx == self.cursor_col;
                let is_bad = self.issue_at(r_idx, c_idx).is_some();
                let label = if is_cur && self.editing {
                    format!(">{}_<", self.edit_buf)
                } else if is_cur {
                    format!(">{cell}<")
                } else {
                    cell.clone()
                };
                let style = match (is_cur, is_bad) {
                    (true, true) => Style::default()
                        .fg(palette.danger)
                        .add_modifier(Modifier::BOLD | Modifier::REVERSED),
                    (true, false) => Style::default()
                        .fg(palette.accent)
                        .add_modifier(Modifier::BOLD | Modifier::REVERSED),
                    (false, true) => Style::default()
                        .fg(palette.danger)
                        .add_modifier(Modifier::BOLD),
                    (false, false) => Style::default().fg(palette.fg),
                };
                spans.push(Span::styled(label, style));
            }
            lines.push(Line::from(spans));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use unleash_testkit::local_test_dir;

    use super::{
        CsvModalAction, CsvRepairModalState, parse_and_validate_csv, parse_rfc4180_csv,
        serialize_rfc4180_csv,
    };

    #[test]
    fn csv_001_rejects_short_wide_and_malformed_quote_rows_without_padding() {
        assert!(parse_rfc4180_csv("id,qty\n0012,1,PERDU\n").is_err());
        assert!(parse_rfc4180_csv("id,qty\n0012\n").is_err());
        assert!(parse_rfc4180_csv("id,qty\nabc\"x,1\n").is_err());
        assert!(parse_rfc4180_csv("id,qty\n\"abc\"x,1\n").is_err());
        assert!(parse_rfc4180_csv("id,qty\n\"\"x,1\n").is_err());
        assert!(parse_and_validate_csv("id;qty\n0012\n").is_err());
        assert!(parse_and_validate_csv("id,,qty\n0012,1,2\n").is_err());
    }

    #[test]
    fn csv_002_rejects_bare_cr_outside_quotes_for_comma_and_semicolon() {
        for sep in [',', ';'] {
            let err = parse_and_validate_csv(&format!("id{sep}qty\r0012{sep}1\n"))
                .expect_err("CR isolé hors guillemets doit être refusé");
            assert!(err.contains("CR"), "{err}");
        }
        let err_after_quote = parse_rfc4180_csv("id,qty\n\"0012\"\r1,2\n")
            .expect_err("CR isolé après guillemet fermant doit être refusé");
        assert!(err_after_quote.contains("CR"), "{err_after_quote}");
    }

    #[test]
    fn preserves_bom_crlf_doubled_quotes_and_quoted_cr() {
        let raw = "\u{feff}id,qty,note\r\n0012,2,\"avant\raprès, dit \"\"oui\"\"\"\r\n";
        let (headers, rows) = parse_rfc4180_csv(raw).unwrap();
        assert_eq!(headers, vec!["id", "qty", "note"]);
        assert_eq!(
            rows,
            vec![vec![
                String::from("0012"),
                String::from("2"),
                String::from("avant\raprès, dit \"oui\"")
            ]]
        );
        let serialized = String::from_utf8(serialize_rfc4180_csv(&headers, &rows)).unwrap();
        let (rt_headers, rt_rows) = parse_rfc4180_csv(&serialized).unwrap();
        assert_eq!(rt_headers, headers);
        assert_eq!(rt_rows, rows);
    }

    #[test]
    fn malformed_csv_keeps_raw_file_and_path_prompt_open_for_repair() {
        let dir = local_test_dir("tui-csv-malformed").unwrap();
        let path = dir.path().join("bad.csv");
        let raw = "id,qty\n0012\n";
        std::fs::write(&path, raw).unwrap();

        let mut modal =
            CsvRepairModalState::open_path_prompt(None, &path.display().to_string(), None);
        let action = modal.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(matches!(action, CsvModalAction::Stay(None)));
        assert!(modal.path_prompt);
        assert!(modal.last_error.is_some());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        let _: &Path = &path;
    }
}
