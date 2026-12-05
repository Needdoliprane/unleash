// SPDX-License-Identifier: Apache-2.0
//! Spool de logs borné par segments avec redaction de secrets canaris, watermark durable vs
//! octets volatils, empreintes SHA-256 et gaps explicites (`REQ-TERM-008`, `F011`).

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread::ThreadId;

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use unleash_domain::Sha256Digest;
use unleash_platform::{
    assert_not_under_claude, ensure_private_rendezvous_dir, read_private_file_to_string,
    write_private_file_atomic,
};
use zeroize::Zeroize;

use crate::error::ProcessHostError;

/// Nom du fichier d'index durable du spool dans `spool_dir`.
pub const SPOOL_INDEX_FILENAME: &str = "spool-index.json";

const REDACTED_MARKER: &[u8] = b"[REDACTED]";

/// Configuration des bornes mémoire et disque du spool de logs (`REQ-TERM-008`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpoolConfig {
    /// Taille maximale en octets avant scellement d'un segment durable sur disque.
    pub max_segment_bytes: usize,
    /// Plafond total en octets conservés sur disque pour l'ensemble des segments scellés.
    pub max_total_bytes: usize,
    /// Plafond du tampon mémoire volatil (non encore scellé).
    pub max_volatile_bytes: usize,
}

impl Default for SpoolConfig {
    fn default() -> Self {
        Self {
            max_segment_bytes: 256 * 1024,
            max_total_bytes: 32 * 1024 * 1024,
            max_volatile_bytes: 256 * 1024,
        }
    }
}

/// Filtre de masquage des secrets canaris, sûr face aux secrets multi-lignes ou coupés entre
/// deux lectures consécutives du PTY (`security-boundaries.md`).
pub struct SecretRedactor {
    canaries: Vec<Vec<u8>>,
    holdback: Vec<u8>,
    max_canary_len: usize,
    redaction_count: u64,
}

impl Drop for SecretRedactor {
    fn drop(&mut self) {
        for c in &mut self.canaries {
            c.zeroize();
        }
        self.holdback.zeroize();
    }
}

impl std::fmt::Debug for SecretRedactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretRedactor")
            .field("canary_count", &self.canaries.len())
            .field("holdback_len", &self.holdback.len())
            .field("redaction_count", &self.redaction_count)
            .finish_non_exhaustive()
    }
}

const MAX_ANSI_CSI_PER_CANARY: usize = 16;
const MAX_ANSI_CSI_PARAM_BYTES: usize = 48;
const MAX_INDEX_GAPS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CanaryMatch {
    Complete(usize),
    Prefix,
    Mismatch,
}

fn normalize_canary_newlines(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut idx = 0;
    while let Some(&b) = raw.get(idx) {
        if b == b'\r' && raw.get(idx.saturating_add(1)) == Some(&b'\n') {
            out.push(b'\n');
            idx = idx.saturating_add(2);
        } else {
            out.push(b);
            idx = idx.saturating_add(1);
        }
    }
    out
}

enum CsiSkip {
    Skipped(usize),
    Incomplete,
    NotCsi,
}

fn try_skip_ansi_csi(slice: &[u8]) -> CsiSkip {
    if slice == [0x1b] {
        return CsiSkip::Incomplete;
    }
    if slice.get(..2) != Some(&[0x1b, b'['][..]) {
        return CsiSkip::NotCsi;
    }
    let mut offset = 2_usize;
    while offset < 2 + MAX_ANSI_CSI_PARAM_BYTES {
        let Some(&b) = slice.get(offset) else {
            return CsiSkip::Incomplete;
        };
        if (0x20..=0x3f).contains(&b) {
            offset = offset.saturating_add(1);
            continue;
        }
        if (0x40..=0x7e).contains(&b) {
            return CsiSkip::Skipped(offset.saturating_add(1));
        }
        return CsiSkip::NotCsi;
    }
    CsiSkip::NotCsi
}

fn match_canary_streaming(rest: &[u8], needle: &[u8]) -> CanaryMatch {
    let mut ri = 0_usize;
    let mut ni = 0_usize;
    let mut csi_skipped = 0_usize;

    while let Some(&nb) = needle.get(ni) {
        if ni > 0 && csi_skipped < MAX_ANSI_CSI_PER_CANARY && nb != 0x1b {
            match try_skip_ansi_csi(rest.get(ri..).unwrap_or(&[])) {
                CsiSkip::Skipped(step) => {
                    ri = ri.saturating_add(step);
                    csi_skipped = csi_skipped.saturating_add(1);
                    continue;
                }
                CsiSkip::Incomplete => return CanaryMatch::Prefix,
                CsiSkip::NotCsi => {}
            }
        }

        let Some(&rb) = rest.get(ri) else {
            return CanaryMatch::Prefix;
        };

        if nb == b'\n' {
            if rb == b'\n' {
                ri = ri.saturating_add(1);
                ni = ni.saturating_add(1);
                continue;
            }
            if rb == b'\r' {
                match rest.get(ri.saturating_add(1)) {
                    None => return CanaryMatch::Prefix,
                    Some(&b'\n') => {
                        ri = ri.saturating_add(2);
                        ni = ni.saturating_add(1);
                        continue;
                    }
                    Some(&b'\r') => match rest.get(ri.saturating_add(2)) {
                        None => return CanaryMatch::Prefix,
                        Some(&b'\n') => {
                            ri = ri.saturating_add(3);
                            ni = ni.saturating_add(1);
                            continue;
                        }
                        Some(_) => return CanaryMatch::Mismatch,
                    },
                    Some(_) => return CanaryMatch::Mismatch,
                }
            }
            return CanaryMatch::Mismatch;
        }

        if rb == nb {
            ri = ri.saturating_add(1);
            ni = ni.saturating_add(1);
        } else {
            return CanaryMatch::Mismatch;
        }
    }

    CanaryMatch::Complete(ri)
}

impl SecretRedactor {
    /// Construit un filtre de redaction à partir des secrets canaris fournis.
    ///
    /// Normalise les fins de ligne (`\r\n` -> `\n`) et reconnait au fil de l'eau les variantes
    /// LF, CRLF et double-CR (`\r\r\n` sous discipline `ONLCR`), ainsi que les séquences ANSI CSI
    /// insérées au milieu d'un secret.
    #[must_use]
    pub fn new(secrets: &[SecretString]) -> Self {
        let mut canaries: Vec<Vec<u8>> = Vec::new();
        for secret in secrets {
            let norm = normalize_canary_newlines(secret.expose_secret().as_bytes());
            if norm.is_empty() {
                continue;
            }
            canaries.push(norm);
        }
        // Trier du plus long au plus court pour masquer prioritairement le secret le plus complet.
        canaries.sort_by_key(|c| std::cmp::Reverse(c.len()));
        canaries.dedup();
        let max_canary_len = canaries.iter().map(Vec::len).max().unwrap_or(0);
        Self {
            canaries,
            holdback: Vec::new(),
            max_canary_len,
            redaction_count: 0,
        }
    }

    /// Nombre total d'occurrences masquées depuis la création.
    #[must_use]
    pub const fn redaction_count(&self) -> u64 {
        self.redaction_count
    }

    /// Construit un clone vierge conservant uniquement les motifs canaris compilés.
    fn clone_template(&self) -> Self {
        Self {
            canaries: self.canaries.clone(),
            holdback: Vec::new(),
            max_canary_len: self.max_canary_len,
            redaction_count: 0,
        }
    }

    /// Filtre un fragment d'octets entrant et retourne les octets sûrs immédiatement exposables.
    ///
    /// Les octets terminaux correspondant à un préfixe strict d'un canari restent en retenue
    /// jusqu'au fragment suivant ou jusqu'à [`Self::flush`].
    pub fn push_chunk(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.process(chunk, false)
    }

    /// Vide le tampon de retenue en fin de flux (EOF) après ultime masquage.
    pub fn flush(&mut self) -> Vec<u8> {
        self.process(&[], true)
    }

    fn process(&mut self, chunk: &[u8], is_eof: bool) -> Vec<u8> {
        if self.canaries.is_empty() {
            if self.holdback.is_empty() {
                return chunk.to_vec();
            }
            let mut out = std::mem::take(&mut self.holdback);
            out.extend_from_slice(chunk);
            return out;
        }

        let mut work = Vec::with_capacity(self.holdback.len().saturating_add(chunk.len()));
        work.extend_from_slice(&self.holdback);
        work.extend_from_slice(chunk);
        self.holdback.zeroize();
        self.holdback.clear();

        let mut out = Vec::with_capacity(work.len());
        let mut pos = 0_usize;

        while pos < work.len() {
            let Some(rest) = work.get(pos..) else {
                break;
            };

            let mut best_complete: Option<usize> = None;
            let mut any_prefix = false;
            for needle in &self.canaries {
                match match_canary_streaming(rest, needle) {
                    CanaryMatch::Complete(consumed) => {
                        best_complete =
                            Some(best_complete.map_or(consumed, |cur| cur.max(consumed)));
                    }
                    CanaryMatch::Prefix => {
                        any_prefix = true;
                    }
                    CanaryMatch::Mismatch => {}
                }
            }

            if !is_eof && any_prefix {
                self.holdback.extend_from_slice(rest);
                break;
            }

            if let Some(matched_len) = best_complete {
                out.extend_from_slice(REDACTED_MARKER);
                self.redaction_count = self.redaction_count.saturating_add(1);
                pos = pos.saturating_add(matched_len);
                continue;
            }

            if let Some(&b) = work.get(pos) {
                out.push(b);
            }
            pos = pos.saturating_add(1);
        }

        work.zeroize();
        out
    }
}

/// Métadonnées d'un segment durable scellé et synchronisé (`fsync`) sur disque.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogSegmentMeta {
    /// Numéro de séquence monotone (1-based) du segment.
    pub segment_seq: u64,
    /// Nom relatif du fichier segment dans `spool_dir`.
    pub filename: String,
    /// Offset cumulé de début (inclus).
    pub start_offset: u64,
    /// Offset cumulé de fin (exclusif).
    pub end_offset: u64,
    /// Taille du segment en octets.
    pub byte_len: u64,
    /// Empreinte SHA-256 des octets exacts (après redaction) du segment.
    pub sha256: Sha256Digest,
}

/// Trou explicite dans les logs suite à la rotation par saturation de quota (`REQ-TERM-008`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogGap {
    /// Premier segment supprimé.
    pub from_segment_seq: u64,
    /// Dernier segment supprimé (inclus).
    pub to_segment_seq: u64,
    /// Premier offset supprimé (inclus).
    pub from_offset: u64,
    /// Dernier offset supprimé (exclusif).
    pub to_offset: u64,
    /// Nombre d'octets écartés par la rotation.
    pub dropped_bytes: u64,
    /// Raison explicite du gap (`quota_rotation`).
    pub reason: String,
}

/// Index durable persisté dans `spool-index.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpoolIndex {
    /// Version du schéma d'index (`1`).
    pub schema_version: u32,
    /// Prochain numéro de segment à émettre.
    pub next_segment_seq: u64,
    /// Plus haut offset durable synchronisé sur disque (`fsync`).
    pub durable_watermark_offset: u64,
    /// Plus haut numéro de segment durable synchronisé sur disque.
    pub durable_watermark_seq: u64,
    /// Plus petit offset encore disponible sur disque.
    pub oldest_available_offset: u64,
    /// Nombre d'occurrences masquées.
    pub redaction_count: u64,
    /// Liste ordonnée des segments scellés encore présents sur disque.
    pub segments: Vec<LogSegmentMeta>,
    /// Liste ordonnée des gaps enregistrés lors des rotations.
    pub gaps: Vec<LogGap>,
}

/// Tranche de logs renvoyée à un lecteur (`ReadTerminalLog`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogReadSegment {
    /// Numéro de segment (`Some(seq)` si durable, `None` si queue volatile non encore scellée).
    pub segment_seq: Option<u64>,
    /// Offset de début (inclus).
    pub start_offset: u64,
    /// Offset de fin (exclusif).
    pub end_offset: u64,
    /// Empreinte SHA-256 si segment durable scellé (`None` si volatil).
    pub sha256: Option<Sha256Digest>,
    /// Indique explicitement si ces octets sont volatils (non encore `fsync` sur disque).
    pub is_volatile: bool,
    /// Octets déjà nettoyés par redaction (encodés en base64 ou UTF-8 lossy selon vue ; ici octets bruts).
    pub bytes: Vec<u8>,
}

/// Résultat complet d'une lecture bornée du spool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogReadResult {
    /// Watermark durable (séquence de segment).
    pub durable_watermark_seq: u64,
    /// Watermark durable (offset cumulé en octets).
    pub durable_watermark_offset: u64,
    /// Plus ancien offset encore présent dans le spool.
    pub oldest_available_offset: u64,
    /// Plus haut offset émis (incluant la queue volatile éventuelle).
    pub volatile_head_offset: u64,
    /// Nombre total de masquages appliqués.
    pub redaction_count: u64,
    /// Gaps couvrant les segments déjà purgés par quota.
    pub gaps: Vec<LogGap>,
    /// Segments/tranches retournés à partir du curseur demandé.
    pub segments: Vec<LogReadSegment>,
}

struct SpoolInner {
    spool_dir: PathBuf,
    index_path: PathBuf,
    config: SpoolConfig,
    redactor_template: SecretRedactor,
    stream_redactors: HashMap<ThreadId, SecretRedactor>,
    index: SpoolIndex,
    volatile_tail: Vec<u8>,
}

/// Spool de logs thread-safe et borné par segments durables (`REQ-TERM-008`).
pub struct LogSpool {
    inner: Mutex<SpoolInner>,
}

impl std::fmt::Debug for LogSpool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("LogSpool")
            .field("spool_dir", &guard.spool_dir)
            .field(
                "durable_watermark_offset",
                &guard.index.durable_watermark_offset,
            )
            .field("durable_watermark_seq", &guard.index.durable_watermark_seq)
            .field("volatile_tail_len", &guard.volatile_tail.len())
            .finish()
    }
}

impl LogSpool {
    /// Ouvre ou initialise un spool dans `spool_dir` (permissions `0700`, hors `.claude/`).
    ///
    /// # Errors
    /// Retourne [`ProcessHostError`] si les bornes sont nulles ou si le répertoire/index est invalide.
    pub fn open(
        spool_dir: impl AsRef<Path>,
        config: SpoolConfig,
        canaries: &[SecretString],
    ) -> Result<Self, ProcessHostError> {
        if config.max_segment_bytes == 0
            || config.max_total_bytes < config.max_segment_bytes
            || config.max_volatile_bytes == 0
        {
            return Err(ProcessHostError::InvalidArgument {
                reason: String::from(
                    "configuration spool invalide (max_segment_bytes > 0, max_total_bytes >= max_segment_bytes, max_volatile_bytes > 0)",
                ),
            });
        }

        let dir = spool_dir.as_ref().to_path_buf();
        assert_not_under_claude(&dir)?;
        ensure_private_rendezvous_dir(&dir)?;

        let index_path = dir.join(SPOOL_INDEX_FILENAME);
        let index = if let Some(raw) = read_private_file_to_string(&index_path)? {
            serde_json::from_str::<SpoolIndex>(&raw)?
        } else {
            let fresh = SpoolIndex {
                schema_version: 1,
                next_segment_seq: 1,
                durable_watermark_offset: 0,
                durable_watermark_seq: 0,
                oldest_available_offset: 0,
                redaction_count: 0,
                segments: Vec::new(),
                gaps: Vec::new(),
            };
            persist_index(&index_path, &fresh)?;
            fresh
        };

        Ok(Self {
            inner: Mutex::new(SpoolInner {
                spool_dir: dir,
                index_path,
                config,
                redactor_template: SecretRedactor::new(canaries),
                stream_redactors: HashMap::new(),
                index,
                volatile_tail: Vec::new(),
            }),
        })
    }

    /// Lit uniquement l'index durable existant sur disque après arrêt/crash du host.
    ///
    /// # Errors
    /// Retourne [`ProcessHostError`] si l'index est absent ou corrompu.
    pub fn load_index_only(spool_dir: impl AsRef<Path>) -> Result<SpoolIndex, ProcessHostError> {
        let dir = spool_dir.as_ref();
        assert_not_under_claude(dir)?;
        let index_path = dir.join(SPOOL_INDEX_FILENAME);
        let raw = read_private_file_to_string(&index_path)?.ok_or_else(|| {
            ProcessHostError::TerminalUnavailable {
                reason: format!("index spool absent dans '{}'", dir.display()),
            }
        })?;
        Ok(serde_json::from_str(&raw)?)
    }

    /// Ajoute un fragment brut lu du processus enfant : applique immédiatement la redaction des
    /// secrets canaris avant toute exposition volatile ou écriture segment, puis scelle un ou
    /// plusieurs segments durables dès que la borne configurée est atteinte.
    ///
    /// # Errors
    /// Retourne [`ProcessHostError`] si l'écriture ou la synchronisation disque échoue.
    pub fn append_raw_chunk(&self, raw_bytes: &[u8]) -> Result<(), ProcessHostError> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tid = std::thread::current().id();
        let (redacted, delta) = {
            let inner = &mut *guard;
            let template = &inner.redactor_template;
            let redactor = inner
                .stream_redactors
                .entry(tid)
                .or_insert_with(|| template.clone_template());
            let before = redactor.redaction_count();
            let redacted = redactor.push_chunk(raw_bytes);
            let delta = redactor.redaction_count().saturating_sub(before);
            (redacted, delta)
        };
        guard.index.redaction_count = guard.index.redaction_count.saturating_add(delta);
        if !redacted.is_empty() {
            guard.volatile_tail.extend_from_slice(&redacted);
        }
        seal_full_segments_locked(&mut guard)
    }

    /// Vide le tampon de retenue du redacteur du flux appelant uniquement et synchronise
    /// durablement les octets en attente sur disque (`fsync`).
    ///
    /// Ne vide JAMAIS les tampons de retenue des autres threads lecteurs afin qu'un `EOF` (y compris
    /// sur un flux `stdout` de 0 octet) ne libère pas prématurément un préfixe canari retenu sur
    /// `stderr` (ou inversement). Pour le drainage final après jonction de tous les threads
    /// lecteurs, utiliser [`Self::flush_all_and_sync_durable`].
    ///
    /// # Errors
    /// Retourne [`ProcessHostError`] si le scellement ou `sync_all` échoue.
    pub fn flush_and_sync_durable(&self) -> Result<u64, ProcessHostError> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tid = std::thread::current().id();
        if let Some(redactor) = guard.stream_redactors.remove(&tid) {
            flush_single_redactor_locked(&mut guard, redactor);
        }
        seal_all_pending_locked(&mut guard)?;
        Ok(guard.index.durable_watermark_offset)
    }

    /// Vide tous les tampons de retenue restants après jonction de tous les threads lecteurs et
    /// synchronise durablement sur disque (`fsync`).
    ///
    /// # Errors
    /// Retourne [`ProcessHostError`] si le scellement ou `sync_all` échoue.
    pub fn flush_all_and_sync_durable(&self) -> Result<u64, ProcessHostError> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let remaining = std::mem::take(&mut guard.stream_redactors);
        for (_tid, redactor) in remaining {
            flush_single_redactor_locked(&mut guard, redactor);
        }
        seal_all_pending_locked(&mut guard)?;
        Ok(guard.index.durable_watermark_offset)
    }

    /// Synchronise immédiatement sur disque les octets volatils accumulés jusqu'ici sans clore le flux.
    ///
    /// # Errors
    /// Retourne [`ProcessHostError`] en cas d'erreur d'écriture ou de `sync_all`.
    pub fn sync_durable_now(&self) -> Result<u64, ProcessHostError> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        seal_all_pending_locked(&mut guard)?;
        Ok(guard.index.durable_watermark_offset)
    }

    /// Retourne les métadonnées courantes du spool sans lire les octets.
    #[must_use]
    pub fn snapshot_index(&self) -> SpoolIndex {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.index.clone()
    }

    /// Lit les segments disponibles à partir d'un offset donné, dans un budget maximal d'octets.
    ///
    /// Si `strict_cursor` vaut `true` et que `after_offset < oldest_available_offset`, retourne
    /// [`ProcessHostError::LogCursorExpired`]. Sinon, retourne les `gaps` explicites puis les
    /// segments disponibles (durables puis queue volatile marquée `is_volatile: true`).
    ///
    /// # Errors
    /// Retourne [`ProcessHostError::LogCursorExpired`] ou erreur I/O si la relecture échoue.
    pub fn read_log(
        &self,
        after_offset: u64,
        max_bytes: usize,
        strict_cursor: bool,
    ) -> Result<LogReadResult, ProcessHostError> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        read_log_page(
            &guard.spool_dir,
            &guard.index,
            &guard.volatile_tail,
            after_offset,
            max_bytes,
            strict_cursor,
        )
    }

    /// Read and verify retained durable output without opening a writer,
    /// creating files, flushing an index or requiring a live process-host.
    ///
    /// # Errors
    /// Refuses corrupt/missing segments and reports expired cursors as usual.
    pub fn read_durable_log(
        spool_dir: impl AsRef<Path>,
        after_offset: u64,
        max_bytes: usize,
        strict_cursor: bool,
    ) -> Result<LogReadResult, ProcessHostError> {
        let spool_dir = spool_dir.as_ref();
        let index = Self::verify_durable_segments(spool_dir)?;
        read_log_page(
            spool_dir,
            &index,
            &[],
            after_offset,
            max_bytes,
            strict_cursor,
        )
    }

    /// Relit chaque segment durable encore enregistré et vérifie l'intégrité SHA-256 sur disque.
    ///
    /// # Errors
    /// Retourne [`ProcessHostError::TerminalUnavailable`] si un segment manque ou diverge en SHA-256.
    pub fn verify_durable_segments(
        spool_dir: impl AsRef<Path>,
    ) -> Result<SpoolIndex, ProcessHostError> {
        let dir = spool_dir.as_ref();
        let index = Self::load_index_only(dir)?;
        for seg in &index.segments {
            let path = dir.join(&seg.filename);
            let bytes = fs::read(&path)?;
            let actual = Sha256Digest::from_bytes(&bytes);
            if actual != seg.sha256 {
                return Err(ProcessHostError::TerminalUnavailable {
                    reason: format!(
                        "corruption SHA-256 sur segment {} : attendu {}, observé {}",
                        seg.filename, seg.sha256, actual
                    ),
                });
            }
        }
        Ok(index)
    }
}

fn read_log_page(
    spool_dir: &Path,
    index: &SpoolIndex,
    volatile_tail: &[u8],
    after_offset: u64,
    max_bytes: usize,
    strict_cursor: bool,
) -> Result<LogReadResult, ProcessHostError> {
    if strict_cursor && after_offset < index.oldest_available_offset {
        return Err(ProcessHostError::LogCursorExpired {
            requested_seq: after_offset,
            oldest_available_seq: index.oldest_available_offset,
        });
    }

    let mut remaining = max_bytes;
    let mut segments_out = Vec::new();
    let effective_start = after_offset.max(index.oldest_available_offset);

    for seg in &index.segments {
        if remaining == 0 {
            break;
        }
        if seg.end_offset <= effective_start {
            continue;
        }
        let seg_path = spool_dir.join(&seg.filename);
        let raw_bytes = fs::read(&seg_path)?;
        let skip =
            usize::try_from(effective_start.saturating_sub(seg.start_offset)).unwrap_or(usize::MAX);
        let available = raw_bytes.get(skip..).unwrap_or(&[]);
        let take = available.len().min(remaining);
        if take == 0 {
            continue;
        }
        let slice = available.get(..take).unwrap_or(&[]);
        let start_off = seg
            .start_offset
            .saturating_add(u64::try_from(skip).unwrap_or(u64::MAX));
        let end_off = start_off.saturating_add(u64::try_from(slice.len()).unwrap_or(u64::MAX));
        segments_out.push(LogReadSegment {
            segment_seq: Some(seg.segment_seq),
            start_offset: start_off,
            end_offset: end_off,
            sha256: Some(seg.sha256),
            is_volatile: false,
            bytes: slice.to_vec(),
        });
        remaining = remaining.saturating_sub(take);
    }

    let durable_head = index.durable_watermark_offset;
    let volatile_len_u64 = u64::try_from(volatile_tail.len()).unwrap_or(u64::MAX);
    let volatile_head = durable_head.saturating_add(volatile_len_u64);

    if remaining > 0 && !volatile_tail.is_empty() && effective_start < volatile_head {
        let skip = usize::try_from(effective_start.saturating_sub(durable_head)).unwrap_or(0);
        let available = volatile_tail.get(skip..).unwrap_or(&[]);
        let take = available.len().min(remaining);
        if take > 0 {
            let slice = available.get(..take).unwrap_or(&[]);
            let start_off = durable_head.saturating_add(u64::try_from(skip).unwrap_or(0));
            let end_off = start_off.saturating_add(u64::try_from(slice.len()).unwrap_or(u64::MAX));
            segments_out.push(LogReadSegment {
                segment_seq: None,
                start_offset: start_off,
                end_offset: end_off,
                sha256: None,
                is_volatile: true,
                bytes: slice.to_vec(),
            });
        }
    }

    let relevant_gaps: Vec<LogGap> = index
        .gaps
        .iter()
        .filter(|g| g.to_offset > after_offset)
        .cloned()
        .collect();

    Ok(LogReadResult {
        durable_watermark_seq: index.durable_watermark_seq,
        durable_watermark_offset: index.durable_watermark_offset,
        oldest_available_offset: index.oldest_available_offset,
        volatile_head_offset: volatile_head,
        redaction_count: index.redaction_count,
        gaps: relevant_gaps,
        segments: segments_out,
    })
}

impl Drop for LogSpool {
    fn drop(&mut self) {
        let _ = self.flush_all_and_sync_durable();
    }
}

fn flush_single_redactor_locked(guard: &mut SpoolInner, mut redactor: SecretRedactor) {
    let before = redactor.redaction_count();
    let flushed = redactor.flush();
    let delta = redactor.redaction_count().saturating_sub(before);
    guard.index.redaction_count = guard.index.redaction_count.saturating_add(delta);
    if !flushed.is_empty() {
        guard.volatile_tail.extend_from_slice(&flushed);
    }
}

fn seal_full_segments_locked(guard: &mut SpoolInner) -> Result<(), ProcessHostError> {
    let seal_threshold = guard
        .config
        .max_segment_bytes
        .min(guard.config.max_volatile_bytes);
    while guard.volatile_tail.len() >= seal_threshold {
        let chunk_len = guard
            .config
            .max_segment_bytes
            .min(guard.volatile_tail.len());
        let bytes: Vec<u8> = guard.volatile_tail.drain(..chunk_len).collect();
        write_and_record_segment_locked(guard, &bytes)?;
    }
    Ok(())
}

fn seal_all_pending_locked(guard: &mut SpoolInner) -> Result<(), ProcessHostError> {
    while !guard.volatile_tail.is_empty() {
        let chunk_len = guard
            .config
            .max_segment_bytes
            .min(guard.volatile_tail.len());
        let bytes: Vec<u8> = guard.volatile_tail.drain(..chunk_len).collect();
        write_and_record_segment_locked(guard, &bytes)?;
    }
    Ok(())
}

fn write_and_record_segment_locked(
    guard: &mut SpoolInner,
    bytes: &[u8],
) -> Result<(), ProcessHostError> {
    if bytes.is_empty() {
        return Ok(());
    }

    let seg_seq = guard.index.next_segment_seq;
    let filename = format!("seg-{seg_seq:06}.log");
    let seg_path = guard.spool_dir.join(&filename);
    assert_not_under_claude(&seg_path)?;

    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&seg_path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);

    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let sha256 = Sha256Digest::from_raw_bytes(hasher.finalize().into());

    let start_offset = guard.index.durable_watermark_offset;
    let byte_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let end_offset = start_offset.saturating_add(byte_len);

    guard.index.segments.push(LogSegmentMeta {
        segment_seq: seg_seq,
        filename,
        start_offset,
        end_offset,
        byte_len,
        sha256,
    });
    guard.index.next_segment_seq = seg_seq.saturating_add(1);
    guard.index.durable_watermark_offset = end_offset;
    guard.index.durable_watermark_seq = seg_seq;

    enforce_total_quota_locked(guard);
    persist_index(&guard.index_path, &guard.index)?;
    Ok(())
}

fn enforce_total_quota_locked(guard: &mut SpoolInner) {
    let max_total = u64::try_from(guard.config.max_total_bytes).unwrap_or(u64::MAX);
    let mut total_bytes: u64 = guard.index.segments.iter().map(|s| s.byte_len).sum();
    if total_bytes <= max_total {
        return;
    }

    let mut dropped_from_seq = None;
    let mut dropped_to_seq = 0_u64;
    let mut dropped_from_off = 0_u64;
    let mut dropped_to_off = 0_u64;
    let mut dropped_sum = 0_u64;

    while total_bytes > max_total && guard.index.segments.len() > 1 {
        let oldest = guard.index.segments.remove(0);
        let path = guard.spool_dir.join(&oldest.filename);
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        if dropped_from_seq.is_none() {
            dropped_from_seq = Some(oldest.segment_seq);
            dropped_from_off = oldest.start_offset;
        }
        dropped_to_seq = oldest.segment_seq;
        dropped_to_off = oldest.end_offset;
        dropped_sum = dropped_sum.saturating_add(oldest.byte_len);
        total_bytes = total_bytes.saturating_sub(oldest.byte_len);
        guard.index.oldest_available_offset = oldest.end_offset;
    }

    if let Some(from_seq) = dropped_from_seq {
        if let Some(last) = guard.index.gaps.last_mut()
            && last.reason == "quota_rotation"
            && last.to_segment_seq.saturating_add(1) == from_seq
            && last.to_offset == dropped_from_off
        {
            last.to_segment_seq = dropped_to_seq;
            last.to_offset = dropped_to_off;
            last.dropped_bytes = last.dropped_bytes.saturating_add(dropped_sum);
        } else {
            guard.index.gaps.push(LogGap {
                from_segment_seq: from_seq,
                to_segment_seq: dropped_to_seq,
                from_offset: dropped_from_off,
                to_offset: dropped_to_off,
                dropped_bytes: dropped_sum,
                reason: String::from("quota_rotation"),
            });
        }
        while guard.index.gaps.len() > MAX_INDEX_GAPS {
            let second = guard.index.gaps.remove(1);
            if let Some(first) = guard.index.gaps.first_mut() {
                first.from_segment_seq = first.from_segment_seq.min(second.from_segment_seq);
                first.to_segment_seq = first.to_segment_seq.max(second.to_segment_seq);
                first.from_offset = first.from_offset.min(second.from_offset);
                first.to_offset = first.to_offset.max(second.to_offset);
                first.dropped_bytes = first.dropped_bytes.saturating_add(second.dropped_bytes);
            }
        }
    }
}

fn persist_index(index_path: &Path, index: &SpoolIndex) -> Result<(), ProcessHostError> {
    let bytes = serde_json::to_vec_pretty(index)?;
    write_private_file_atomic(index_path, &bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use unleash_testkit::local_test_dir;

    #[test]
    fn redactor_masks_split_chunk_and_multiline_canaries_without_delaying_ordinary_text() {
        let canaries = vec![
            SecretString::from("sk-live-CANARY-SPLIT-9876"),
            SecretString::from("BEGIN_MULTI\nLINE_SECRET\nEND_MULTI"),
        ];
        let mut redactor = SecretRedactor::new(&canaries);

        // Texte ordinaire non préfixe : émis immédiatement sans retenue
        assert_eq!(redactor.push_chunk(b"prompt$ "), b"prompt$ ");

        // Canari coupé en 3 morceaux
        let o1 = redactor.push_chunk(b"tok=sk-live-");
        assert_eq!(o1, b"tok=");
        let o2 = redactor.push_chunk(b"CANARY-SPLIT");
        assert_eq!(o2, b"");
        let o3 = redactor.push_chunk(b"-9876 done\n");
        assert_eq!(o3, b"[REDACTED] done\n");

        // Canari multi-ligne coupé au milieu du saut de ligne
        let m1 = redactor.push_chunk(b"hdr BEGIN_MULTI\nLINE_");
        assert_eq!(m1, b"hdr ");
        let m2 = redactor.push_chunk(b"SECRET\nEND_MULTI tail");
        assert_eq!(m2, b"[REDACTED] tail");

        // Variante PTY ONLCR (\n converti en \r\n) sur canari multi-ligne
        let c1 = redactor.push_chunk(b"pty BEGIN_MULTI\r\nLINE_");
        assert_eq!(c1, b"pty ");
        let c2 = redactor.push_chunk(b"SECRET\r\nEND_MULTI ok");
        assert_eq!(c2, b"[REDACTED] ok");

        assert_eq!(redactor.flush(), b"");
        assert_eq!(redactor.redaction_count(), 3);
    }

    #[test]
    fn spool_separates_volatile_from_durable_and_records_explicit_gap_on_quota() {
        let dir = local_test_dir("ph-spool").unwrap();
        let spool_dir = dir.path().join("spool");
        let cfg = SpoolConfig {
            max_segment_bytes: 32,
            max_total_bytes: 64,
            max_volatile_bytes: 64,
        };
        let canaries = vec![SecretString::from("CANARY_XYZ")];
        let spool = LogSpool::open(&spool_dir, cfg, &canaries).unwrap();

        // 1. Octets volatils avant scellement (< 32 octets)
        spool.append_raw_chunk(b"hello CANARY_XYZ").unwrap();
        let read1 = spool.read_log(0, 1024, false).unwrap();
        assert_eq!(read1.durable_watermark_offset, 0);
        assert_eq!(read1.segments.len(), 1);
        let seg0 = read1.segments.first().unwrap();
        assert!(seg0.is_volatile);
        let text1 = String::from_utf8_lossy(&seg0.bytes);
        assert!(!text1.contains("CANARY_XYZ"));
        assert!(text1.contains("[REDACTED]"));

        // 2. Flood dépassant max_total_bytes (64) -> rotation + gap explicite
        for i in 0..6 {
            let line = format!("segment-payload-line-{i:02}-0123456789\n");
            spool.append_raw_chunk(line.as_bytes()).unwrap();
        }
        spool.flush_and_sync_durable().unwrap();

        let verified = LogSpool::verify_durable_segments(&spool_dir).unwrap();
        assert!(!verified.gaps.is_empty());
        assert!(verified.oldest_available_offset > 0);
        assert!(verified.durable_watermark_offset > verified.oldest_available_offset);

        // Curseur strict sur offset expiré -> LogCursorExpired (ResyncRequired/CURSOR_EXPIRED)
        let err = spool.read_log(0, 1024, true).unwrap_err();
        assert!(matches!(err, ProcessHostError::LogCursorExpired { .. }));

        // Lecture tolérante expose le gap explicite + segments encore présents
        let read2 = spool.read_log(0, 4096, false).unwrap();
        assert!(!read2.gaps.is_empty());
        assert!(!read2.segments.is_empty());
        assert!(read2.segments.iter().all(|s| !s.is_volatile));
    }

    proptest::proptest! {
        #[test]
        fn prop_redactor_masks_arbitrary_chunk_splits_and_newlines(
            part1 in "[A-Za-z0-9]{6,12}",
            part2 in "[A-Za-z0-9]{6,12}",
            prefix in "[a-z0-9 ]{0,16}",
            suffix in "[a-z0-9 ]{0,16}",
            use_crlf in proptest::prelude::any::<bool>(),
            split_step in 1_usize..=7,
        ) {
            let canary = format!("{part1}\n{part2}");
            let line_end = if use_crlf { "\r\n" } else { "\n" };
            let rendered_secret = format!("{part1}{line_end}{part2}");
            let stream = format!("{prefix}{rendered_secret}{suffix}");
            let mut redactor = SecretRedactor::new(&[SecretString::from(canary.clone())]);
            let mut out = Vec::new();
            for chunk in stream.as_bytes().chunks(split_step) {
                out.extend_from_slice(&redactor.push_chunk(chunk));
            }
            out.extend_from_slice(&redactor.flush());
            let text = String::from_utf8_lossy(&out);
            proptest::prop_assert!(!text.contains(&rendered_secret));
            proptest::prop_assert!(!text.contains(&canary));
            proptest::prop_assert!(text.contains("[REDACTED]"));
            proptest::prop_assert!(redactor.redaction_count() >= 1);
        }
    }

    #[test]
    fn spool_isolates_concurrent_stdout_and_stderr_redactors_and_independent_eofs() {
        let dir = local_test_dir("ph-spool-dual-stream").unwrap();
        let spool_dir = dir.path().join("spool");
        let cfg = SpoolConfig {
            max_segment_bytes: 256,
            max_total_bytes: 4096,
            max_volatile_bytes: 256,
        };
        let canary = "CANARY_DUAL_STREAM_SECRET_999";
        let spool = std::sync::Arc::new(
            LogSpool::open(&spool_dir, cfg, &[SecretString::from(canary.to_owned())]).unwrap(),
        );

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let sp_out = std::sync::Arc::clone(&spool);
        let bar_out = std::sync::Arc::clone(&barrier);
        let t_out = std::thread::spawn(move || {
            sp_out.append_raw_chunk(b"out-prefix:").unwrap();
            sp_out.append_raw_chunk(b"CANARY_DUAL_").unwrap();
            bar_out.wait();
            // Stdout sends a normal line then reaches EOF while stderr still holds a partial canary!
            sp_out.append_raw_chunk(b"ok\n").unwrap();
            sp_out.flush_and_sync_durable().unwrap();
        });

        let sp_err = std::sync::Arc::clone(&spool);
        let bar_err = std::sync::Arc::clone(&barrier);
        let t_err = std::thread::spawn(move || {
            sp_err.append_raw_chunk(b"err-start:CANARY_DUAL_").unwrap();
            bar_err.wait();
            // Let stdout interleave + flush first; stderr completes its canary byte-by-byte afterwards
            std::thread::sleep(std::time::Duration::from_millis(20));
            for &b in b"STREAM_SECRET_999:tail\n" {
                sp_err.append_raw_chunk(&[b]).unwrap();
            }
            sp_err.flush_and_sync_durable().unwrap();
        });

        t_out.join().unwrap();
        t_err.join().unwrap();
        spool.flush_all_and_sync_durable().unwrap();

        let read = spool.read_log(0, 8192, false).unwrap();
        let bytes: Vec<u8> = read
            .segments
            .into_iter()
            .flat_map(|s| s.bytes.into_iter())
            .collect();
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains(canary),
            "dual-stream spool leaked complete canary: {text}"
        );
        assert!(
            !text.contains("CANARY_DUAL_STREAM"),
            "dual-stream spool leaked partial canary holdback on premature flush: {text}"
        );
        assert!(text.contains("[REDACTED]:tail"));
    }

    #[test]
    fn spool_zero_byte_stdout_eof_does_not_flush_stderr_holdback() {
        let dir = local_test_dir("ph-spool-zero-stdout").unwrap();
        let spool_dir = dir.path().join("spool");
        let cfg = SpoolConfig {
            max_segment_bytes: 256,
            max_total_bytes: 4096,
            max_volatile_bytes: 256,
        };
        let canary = "CANARY_ZERO_BYTE_STDOUT_EOF_999";
        let spool = std::sync::Arc::new(
            LogSpool::open(&spool_dir, cfg, &[SecretString::from(canary.to_owned())]).unwrap(),
        );

        let bar = std::sync::Arc::new(std::sync::Barrier::new(2));
        let bar_err_done = std::sync::Arc::new(std::sync::Barrier::new(2));

        let sp_err = std::sync::Arc::clone(&spool);
        let b_err = std::sync::Arc::clone(&bar);
        let b_err_done = std::sync::Arc::clone(&bar_err_done);
        let t_err = std::thread::spawn(move || {
            // Write prefix of canary on stderr so stderr holds back "CANARY_ZERO_BYTE_"
            sp_err.append_raw_chunk(b"err:CANARY_ZERO_BYTE_").unwrap();
            b_err.wait();
            // Wait until zero-byte stdout thread has hit EOF and flushed on its thread!
            b_err_done.wait();
            sp_err.append_raw_chunk(b"STDOUT_EOF_999:end\n").unwrap();
            sp_err.flush_and_sync_durable().unwrap();
        });

        let sp_out = std::sync::Arc::clone(&spool);
        let b_out = std::sync::Arc::clone(&bar);
        let t_out = std::thread::spawn(move || {
            b_out.wait();
            // Zero bytes ever written on stdout before EOF! Must NOT flush stderr holdback!
            sp_out.flush_and_sync_durable().unwrap();
        });

        t_out.join().unwrap();
        // Verify BEFORE stderr completes that partial canary holdback has NOT been leaked!
        let mid_read = spool.read_log(0, 8192, false).unwrap();
        let mid_bytes: Vec<u8> = mid_read
            .segments
            .into_iter()
            .flat_map(|s| s.bytes.into_iter())
            .collect();
        let mid_text = String::from_utf8_lossy(&mid_bytes);
        assert!(
            !mid_text.contains("CANARY_ZERO_BYTE_"),
            "zero-byte stdout EOF prematurely flushed stderr holdback: {mid_text}"
        );
        assert_eq!(mid_text, "err:");

        bar_err_done.wait();
        t_err.join().unwrap();
        spool.flush_all_and_sync_durable().unwrap();

        let final_read = spool.read_log(0, 8192, false).unwrap();
        let final_bytes: Vec<u8> = final_read
            .segments
            .into_iter()
            .flat_map(|s| s.bytes.into_iter())
            .collect();
        let final_text = String::from_utf8_lossy(&final_bytes);
        assert!(!final_text.contains("CANARY_ZERO_BYTE_"));
        assert!(!final_text.contains("STDOUT_EOF_999"));
        assert_eq!(final_text, "err:[REDACTED]:end\n");
    }

    #[test]
    fn redactor_normalizes_lone_lf_mixed_with_crlf_under_pty_onlcr() {
        let canary = SecretString::from("hdr\r\nmid\nfoot".to_owned());
        let mut redactor = SecretRedactor::new(&[canary]);
        let mut out = redactor.push_chunk(b"pty hdr\r\nmid\r\nfoot done");
        out.extend_from_slice(&redactor.flush());
        assert_eq!(String::from_utf8_lossy(&out), "pty [REDACTED] done");
    }

    #[test]
    fn redactor_masks_mixed_crlf_lf_and_onlcr_double_cr_multiline_canaries() {
        // S10 / K3b: LF secret emitted with mixed CRLF and LF across line breaks, chunked byte-by-byte
        let lf_secret = SecretString::from("LINE_A\nLINE_B\nLINE_C".to_owned());
        let mut red_lf = SecretRedactor::new(&[lf_secret]);
        let mixed_stream = b"out=LINE_A\r\nLINE_B\nLINE_C ok";
        let mut out_lf = Vec::new();
        for ch in mixed_stream.chunks(2) {
            out_lf.extend_from_slice(&red_lf.push_chunk(ch));
        }
        out_lf.extend_from_slice(&red_lf.flush());
        assert_eq!(String::from_utf8_lossy(&out_lf), "out=[REDACTED] ok");

        // K4: CRLF secret passed through ONLCR PTY (\r\n -> \r\r\n)
        let crlf_secret = SecretString::from("K4_A\r\nK4_B\r\nK4_C".to_owned());
        let mut red_k4 = SecretRedactor::new(&[crlf_secret]);
        let onlcr_stream = b"pre K4_A\r\r\nK4_B\r\r\nK4_C post";
        let mut out_k4 = Vec::new();
        for ch in onlcr_stream.chunks(1) {
            out_k4.extend_from_slice(&red_k4.push_chunk(ch));
        }
        out_k4.extend_from_slice(&red_k4.flush());
        assert_eq!(String::from_utf8_lossy(&out_k4), "pre [REDACTED] post");
    }

    #[test]
    fn redactor_masks_ansi_csi_split_canaries_without_corrupting_normal_ansi() {
        let canary = SecretString::from("CANARI_ANSI_998877".to_owned());
        // K1/K2: grep --color CSI sequences inside + around secret, chunked at 1..=3 bytes
        let colored = b"\x1b[32mnorm\x1b[0m \x1b[01;31m\x1b[KCANARI_\x1b[0mANSI_\x1b[01;31m\x1b[K998877\x1b[m\x1b[K tail";
        for chunk_sz in [1_usize, 2, 3] {
            let mut red = SecretRedactor::new(std::slice::from_ref(&canary));
            let mut out = Vec::new();
            for ch in colored.chunks(chunk_sz) {
                out.extend_from_slice(&red.push_chunk(ch));
            }
            out.extend_from_slice(&red.flush());
            let text = String::from_utf8_lossy(&out);
            assert!(
                !text.contains("CANARI") && !text.contains("998877"),
                "chunk_sz={chunk_sz} leaked fragment: {text:?}"
            );
            assert!(
                text.contains("\x1b[32mnorm\x1b[0m ") && text.contains("[REDACTED]"),
                "chunk_sz={chunk_sz} corrupted normal ANSI or missed redaction: {text:?}"
            );
        }
    }

    #[test]
    fn redactor_holds_prefix_canary_until_longer_canary_resolves_across_chunks() {
        let canaries = vec![
            SecretString::from("CANARY_PREFIX".to_owned()),
            SecretString::from("CANARY_PREFIX_LONGER_999".to_owned()),
        ];

        // S13: short canary ends chunk 1 while full longer canary finishes in chunk 2
        let mut r1 = SecretRedactor::new(&canaries);
        let mut out1 = Vec::new();
        out1.extend_from_slice(&r1.push_chunk(b"val=CANARY_PREFIX"));
        out1.extend_from_slice(&r1.push_chunk(b"_LONGER_999 end"));
        out1.extend_from_slice(&r1.flush());
        assert_eq!(String::from_utf8_lossy(&out1), "val=[REDACTED] end");

        // Short canary alone followed by unrelated bytes must still redact short canary cleanly
        let mut r2 = SecretRedactor::new(&canaries);
        let mut out2 = Vec::new();
        out2.extend_from_slice(&r2.push_chunk(b"val=CANARY_PREFIX"));
        out2.extend_from_slice(&r2.push_chunk(b" end"));
        out2.extend_from_slice(&r2.flush());
        assert_eq!(String::from_utf8_lossy(&out2), "val=[REDACTED] end");
    }

    #[test]
    fn spool_bounds_gaps_index_growth_across_many_rotations() {
        let dir = local_test_dir("ph-spool-gap-cap").unwrap();
        let spool_dir = dir.path().join("spool");
        let cfg = SpoolConfig {
            max_segment_bytes: 32,
            max_total_bytes: 96,
            max_volatile_bytes: 64,
        };
        let spool = LogSpool::open(&spool_dir, cfg, &[]).unwrap();
        for i in 0..400_u32 {
            let line = format!("rotation-flood-line-{i:04}-abcdefghijkl\n");
            spool.append_raw_chunk(line.as_bytes()).unwrap();
        }
        spool.flush_and_sync_durable().unwrap();

        let verified = LogSpool::verify_durable_segments(&spool_dir).unwrap();
        assert!(
            verified.gaps.len() <= 16,
            "SpoolIndex.gaps grew unbounded across rotations: {}",
            verified.gaps.len()
        );
        assert!(verified.oldest_available_offset > 0);
        assert_eq!(
            verified.gaps.first().unwrap().from_offset,
            0,
            "first gap must still anchor dropped history from byte 0"
        );
        assert_eq!(
            verified.gaps.last().unwrap().to_offset,
            verified.oldest_available_offset,
            "coalesced gaps must remain contiguous up to oldest_available_offset"
        );
        assert!(matches!(
            spool.read_log(0, 1024, true),
            Err(ProcessHostError::LogCursorExpired { .. })
        ));
    }
}
