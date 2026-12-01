// SPDX-License-Identifier: Apache-2.0
//! Validation fermée et bornée des paramètres utilisateur des templates Q-20.

use core::fmt;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use crate::values::Identifier;

fn serialize_identifier<S: Serializer>(id: &Identifier, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(id.as_str())
}

use super::{GuidedTemplateId, TemplateError};

/// Taille maximale des paramètres textuels longs.
pub const MAX_PARAM_TEXT_LEN: usize = 4096;
/// Taille maximale d'un chemin de ressource validé.
pub const MAX_RESOURCE_PATH_LEN: usize = 1024;
/// Taille maximale d'un nom de colonne ou d'identifiant court.
pub const MAX_COLUMN_NAME_LEN: usize = 128;
/// Nombre maximal de colonnes énumérées dans un paramètre.
pub const MAX_COLUMN_LIST_LEN: usize = 64;
/// Plafond absolu d'éléments `for_each` / lignes CSV (V1).
pub const MAX_TEMPLATE_ITEMS: u32 = 10_000;
/// Plafond absolu de taille d'un lot `for_each`.
pub const MAX_TEMPLATE_BATCH_SIZE: u32 = 1_000;
/// Plafond absolu d'import CSV (10 MiB).
pub const MAX_TEMPLATE_BYTES: usize = 10 * 1024 * 1024;
/// Plafond monétaire par défaut pour `template.supervised-report` (1 USD).
pub const MAX_SUPERVISED_REPORT_COST_MICROUSD: u64 = 1_000_000;
/// Plafond monétaire par défaut pour `template.learn-browser` (2 USD).
pub const MAX_LEARN_BROWSER_COST_MICROUSD: u64 = 2_000_000;

/// Séparateur explicite admis pour les imports CSV (`REQ-AUTO-005`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CsvSeparator {
    /// Virgule ASCII (`,`).
    Comma,
    /// Point-virgule ASCII (`;`).
    Semicolon,
}

impl CsvSeparator {
    /// Octet séparateur correspondant.
    #[must_use]
    pub const fn as_byte(self) -> u8 {
        match self {
            Self::Comma => b',',
            Self::Semicolon => b';',
        }
    }

    /// Libellé sérialisé canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Comma => "comma",
            Self::Semicolon => "semicolon",
        }
    }
}

/// Politique sur clés primaires dupliquées lors du rapprochement CSV.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplicateKeyPolicy {
    /// Bloque l'import/rapprochement avant tout effet dès le premier doublon.
    Block,
    /// Consigne les doublons comme écarts dans le rapport structuré sans interrompre.
    Report,
}

impl DuplicateKeyPolicy {
    /// Libellé sérialisé canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Report => "report",
        }
    }
}

/// Chemin relatif sous racine de projet validé, interdit de préfixe `/`, de traversée `..`,
/// de `.claude/`, de `.env*` et de caractères de format Unicode `Cf` (`F019/interfaces.md:15`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ValidatedResourcePath(String);

impl ValidatedResourcePath {
    /// Construit un chemin de ressource relatif sous racine de projet validé.
    ///
    /// # Errors
    /// Retourne [`TemplateError::InvalidParameter`] si le chemin est vide, trop long,
    /// absolu, contient `\\`, `:`, un segment `.` / `..` / `.claude` / `.env*`, un caractère
    /// de format Unicode `Cf`, ou un secret.
    pub fn new(raw: impl Into<String>) -> Result<Self, TemplateError> {
        let value = raw.into();
        validate_no_control_or_secret("path", &value, 1, MAX_RESOURCE_PATH_LEN)?;
        if value.contains('\\') || value.contains(':') {
            return Err(TemplateError::InvalidParameter {
                field: "path".to_owned(),
                reason: "les séparateurs '\\' et préfixes ':' sont refusés".to_owned(),
            });
        }
        if value.starts_with('/') || value.ends_with('/') {
            return Err(TemplateError::InvalidParameter {
                field: "path".to_owned(),
                reason: "chemin relatif sous racine projet requis sans '/' initial ni final"
                    .to_owned(),
            });
        }
        for segment in value.split('/') {
            if segment.is_empty() {
                return Err(TemplateError::InvalidParameter {
                    field: "path".to_owned(),
                    reason: "segments vides '//' interdits dans un chemin canonique".to_owned(),
                });
            }
            if segment == "." || segment == ".." {
                return Err(TemplateError::InvalidParameter {
                    field: "path".to_owned(),
                    reason: "traversée de chemin '.' ou '..' interdite".to_owned(),
                });
            }
            let lower = segment.to_ascii_lowercase();
            if lower == ".claude" || lower.starts_with(".claude.") {
                return Err(TemplateError::InvalidParameter {
                    field: "path".to_owned(),
                    reason: "accès à `.claude/` interdit à l'exécution (INV-046)".to_owned(),
                });
            }
            if lower.starts_with(".env") {
                return Err(TemplateError::InvalidParameter {
                    field: "path".to_owned(),
                    reason: "accès à un fichier `.env` interdit (INV-052)".to_owned(),
                });
            }
        }
        Ok(Self(value))
    }

    /// Valeur textuelle du chemin validé.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ValidatedResourcePath {
    type Error = TemplateError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl fmt::Display for ValidatedResourcePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Origine HTTP/HTTPS validée pour une cible navigateur, sans identifiants embarqués.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ValidatedOrigin(String);

impl ValidatedOrigin {
    /// Valide une origine cible stricte `scheme://host[:port]` (`https://...`, ou `http://`
    /// uniquement pour `localhost`, `127.0.0.1` ou `[::1]`).
    ///
    /// # Errors
    /// Retourne [`TemplateError::InvalidParameter`] si le schéma, l'autorité, le port,
    /// les identifiants URL ou un chemin/query/fragment sont présents.
    pub fn new(raw: impl Into<String>) -> Result<Self, TemplateError> {
        let value = raw.into();
        validate_no_control_or_secret("target_origin", &value, 8, 512)?;
        if value.contains(char::is_whitespace)
            || value.contains('@')
            || value.contains('\\')
            || value.contains('?')
            || value.contains('#')
        {
            return Err(TemplateError::InvalidParameter {
                field: "target_origin".to_owned(),
                reason: "origine cible invalide, porteuse d'identifiants ou de query/fragment"
                    .to_owned(),
            });
        }
        let (is_http, authority) = if let Some(rest) = value.strip_prefix("https://") {
            (false, rest)
        } else if let Some(rest) = value.strip_prefix("http://") {
            (true, rest)
        } else {
            return Err(TemplateError::InvalidParameter {
                field: "target_origin".to_owned(),
                reason: "origine HTTPS requise (ou http://localhost / 127.0.0.1 / [::1])"
                    .to_owned(),
            });
        };
        if authority.is_empty() || authority.contains('/') {
            return Err(TemplateError::InvalidParameter {
                field: "target_origin".to_owned(),
                reason: "autorité `host[:port]` pure requise sans chemin ni slash".to_owned(),
            });
        }
        let host = parse_origin_authority_host(authority)?;
        if is_http
            && !(host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]")
        {
            return Err(TemplateError::InvalidParameter {
                field: "target_origin".to_owned(),
                reason:
                    "HTTP clair limité strictement aux hôtes locaux localhost, 127.0.0.1 et [::1]"
                        .to_owned(),
            });
        }
        Ok(Self(value))
    }

    /// Chaîne de l'origine validée.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn parse_origin_authority_host(authority: &str) -> Result<&str, TemplateError> {
    if authority.starts_with('[') {
        let Some((before, suffix)) = authority.split_once(']') else {
            return Err(TemplateError::InvalidParameter {
                field: "target_origin".to_owned(),
                reason: "littéral IPv6 non fermé".to_owned(),
            });
        };
        let inner = before.strip_prefix('[').unwrap_or("");
        if inner.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(TemplateError::InvalidParameter {
                field: "target_origin".to_owned(),
                reason: "adresse IPv6 invalide dans l'origine".to_owned(),
            });
        }
        if !suffix.is_empty() {
            let Some(port_str) = suffix.strip_prefix(':') else {
                return Err(TemplateError::InvalidParameter {
                    field: "target_origin".to_owned(),
                    reason: "suffixe invalide après l'hôte IPv6".to_owned(),
                });
            };
            validate_origin_port(port_str)?;
        }
        let host =
            authority
                .get(..=before.len())
                .ok_or_else(|| TemplateError::InvalidParameter {
                    field: "target_origin".to_owned(),
                    reason: "hôte IPv6 invalide".to_owned(),
                })?;
        return Ok(host);
    }

    if authority.contains('[') || authority.contains(']') {
        return Err(TemplateError::InvalidParameter {
            field: "target_origin".to_owned(),
            reason: "crochets inattendus dans le nom d'hôte".to_owned(),
        });
    }
    let host = match authority.split_once(':') {
        Some((h, port_str)) => {
            validate_origin_port(port_str)?;
            h
        }
        None => authority,
    };
    if !is_valid_ascii_hostname(host) {
        return Err(TemplateError::InvalidParameter {
            field: "target_origin".to_owned(),
            reason: "nom d'hôte invalide dans l'origine".to_owned(),
        });
    }
    Ok(host)
}

fn validate_origin_port(port_str: &str) -> Result<(), TemplateError> {
    if port_str.is_empty()
        || !port_str.bytes().all(|b| b.is_ascii_digit())
        || port_str.parse::<u16>().ok().is_none_or(|port| port == 0)
    {
        return Err(TemplateError::InvalidParameter {
            field: "target_origin".to_owned(),
            reason: "port d'origine invalide (1..=65535 requis)".to_owned(),
        });
    }
    Ok(())
}

fn is_valid_ascii_hostname(host: &str) -> bool {
    if host.is_empty()
        || host.starts_with(['.', '-'])
        || host.ends_with(['.', '-'])
        || host.contains("..")
    {
        return false;
    }
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

impl TryFrom<String> for ValidatedOrigin {
    type Error = TemplateError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

/// Référence de branche Git bornée pour les templates de développement.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct GitRefName(String);

impl GitRefName {
    /// Valide une référence Git de type `refs/heads/...`.
    ///
    /// # Errors
    /// Retourne [`TemplateError::InvalidParameter`] si la référence est invalide ou contient `..`.
    pub fn new(raw: impl Into<String>) -> Result<Self, TemplateError> {
        let value = raw.into();
        validate_no_control_or_secret("target_ref", &value, 12, 256)?;
        if !value.starts_with("refs/heads/")
            || value.contains("..")
            || value.contains(char::is_whitespace)
            || value.contains('\\')
            || value.ends_with('/')
        {
            return Err(TemplateError::InvalidParameter {
                field: "target_ref".to_owned(),
                reason: "référence `refs/heads/...` sûre requise".to_owned(),
            });
        }
        Ok(Self(value))
    }

    /// Valeur de la référence Git.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for GitRefName {
    type Error = TemplateError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

/// Paramètres fermés de `template.reconcile-csv`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconcileCsvParams {
    /// Chemin validé de l'export CSV de référence (gauche).
    pub left_source: ValidatedResourcePath,
    /// Chemin validé de l'export CSV comparé (droite).
    pub right_source: ValidatedResourcePath,
    /// Colonne clé primaire servant à rapprocher les deux fichiers.
    pub join_key: String,
    /// Colonnes textuelles à comparer (vide = toutes les colonnes communes).
    #[serde(default)]
    pub compare_columns: Vec<String>,
    /// Colonnes de montants entiers en unités mineures à comparer et sommer.
    #[serde(default)]
    pub amount_columns: Vec<String>,
    /// Séparateur CSV explicite.
    #[serde(default = "default_comma")]
    pub separator: CsvSeparator,
    /// Politique sur doublons de `join_key`.
    #[serde(default = "default_block")]
    pub duplicate_policy: DuplicateKeyPolicy,
    /// Plafond de lignes importées (`1..=10_000`).
    #[serde(default = "default_max_items")]
    pub max_items: u32,
    /// Plafond de taille en octets par fichier CSV (`1..=10 MiB`).
    #[serde(default = "default_max_bytes")]
    pub max_bytes: usize,
}

const fn default_comma() -> CsvSeparator {
    CsvSeparator::Comma
}

const fn default_block() -> DuplicateKeyPolicy {
    DuplicateKeyPolicy::Block
}

const fn default_max_items() -> u32 {
    MAX_TEMPLATE_ITEMS
}

const fn default_max_bytes() -> usize {
    MAX_TEMPLATE_BYTES
}

impl ReconcileCsvParams {
    /// Contrôle toutes les bornes et invariants des paramètres.
    ///
    /// # Errors
    /// Retourne [`TemplateError::InvalidParameter`] en cas de champ ou borne invalide.
    pub fn validate(&self) -> Result<(), TemplateError> {
        validate_column_name("join_key", &self.join_key)?;
        validate_column_list("compare_columns", &self.compare_columns)?;
        validate_column_list("amount_columns", &self.amount_columns)?;
        if !(1..=MAX_TEMPLATE_ITEMS).contains(&self.max_items) {
            return Err(TemplateError::InvalidParameter {
                field: "max_items".to_owned(),
                reason: format!("doit être compris entre 1 et {MAX_TEMPLATE_ITEMS}"),
            });
        }
        if !(1..=MAX_TEMPLATE_BYTES).contains(&self.max_bytes) {
            return Err(TemplateError::InvalidParameter {
                field: "max_bytes".to_owned(),
                reason: format!("doit être compris entre 1 et {MAX_TEMPLATE_BYTES}"),
            });
        }
        Ok(())
    }
}

/// Paramètres fermés de `template.replay-rows`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayRowsParams {
    /// Identifiant de la procédure publiée à rejouer.
    #[serde(serialize_with = "serialize_identifier")]
    pub procedure_id: Identifier,
    /// Version exacte de la procédure publiée.
    pub procedure_version: u64,
    /// Source de données CSV validée.
    pub data_source: ValidatedResourcePath,
    /// Clé de scope cible (`Identifier` conforme au DSL v1.2).
    #[serde(serialize_with = "serialize_identifier")]
    pub target_scope: Identifier,
    /// Nombre maximal d'éléments (`1..=10_000`).
    pub max_items: u32,
    /// Taille de lot (`1..=1_000`).
    pub batch_size: u32,
}

impl ReplayRowsParams {
    /// Contrôle les bornes et identifiants des paramètres.
    ///
    /// # Errors
    /// Retourne [`TemplateError::InvalidParameter`] si une borne ou référence est invalide.
    pub fn validate(&self) -> Result<(), TemplateError> {
        if self.procedure_version == 0 || self.procedure_version > crate::values::MAX_SAFE_INTEGER {
            return Err(TemplateError::InvalidParameter {
                field: "procedure_version".to_owned(),
                reason: "version hors plage JSON sûre".to_owned(),
            });
        }
        if !(1..=MAX_TEMPLATE_ITEMS).contains(&self.max_items) {
            return Err(TemplateError::InvalidParameter {
                field: "max_items".to_owned(),
                reason: format!("doit être compris entre 1 et {MAX_TEMPLATE_ITEMS}"),
            });
        }
        if !(1..=MAX_TEMPLATE_BATCH_SIZE).contains(&self.batch_size) {
            return Err(TemplateError::InvalidParameter {
                field: "batch_size".to_owned(),
                reason: format!("doit être compris entre 1 et {MAX_TEMPLATE_BATCH_SIZE}"),
            });
        }
        Ok(())
    }
}

/// Paramètres fermés de `template.supervised-report`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisedReportParams {
    /// Source de données observée.
    pub data_source: ValidatedResourcePath,
    /// Titre du rapport déterministe.
    pub report_title: String,
    /// Taille d'un lot entre deux revues.
    pub checkpoint_batch_size: u32,
    /// Nombre maximal d'appels de supervision autorisés (`1..=1`, `guided-automation-experience.md:85`).
    pub max_llm_calls: u32,
    /// Plafond monétaire en micro-USD (`1..=1_000_000`, `<= 1.0 USD`).
    pub max_cost_microusd: u64,
}

impl SupervisedReportParams {
    /// Contrôle les bornes de supervision et l'absence de secrets.
    ///
    /// # Errors
    /// Retourne [`TemplateError::InvalidParameter`] si les bornes ou le texte sont invalides.
    pub fn validate(&self) -> Result<(), TemplateError> {
        validate_no_control_or_secret("report_title", &self.report_title, 1, 256)?;
        if !(1..=MAX_TEMPLATE_BATCH_SIZE).contains(&self.checkpoint_batch_size) {
            return Err(TemplateError::InvalidParameter {
                field: "checkpoint_batch_size".to_owned(),
                reason: format!("doit être compris entre 1 et {MAX_TEMPLATE_BATCH_SIZE}"),
            });
        }
        if self.max_llm_calls != 1 {
            return Err(TemplateError::InvalidParameter {
                field: "max_llm_calls".to_owned(),
                reason: "doit valoir exactement 1 (plafond 1 appel / 1 USD de supervised-report)"
                    .to_owned(),
            });
        }
        if !(1..=MAX_SUPERVISED_REPORT_COST_MICROUSD).contains(&self.max_cost_microusd) {
            return Err(TemplateError::InvalidParameter {
                field: "max_cost_microusd".to_owned(),
                reason: format!(
                    "doit être compris entre 1 et {MAX_SUPERVISED_REPORT_COST_MICROUSD}"
                ),
            });
        }
        Ok(())
    }
}

/// Paramètres fermés de `template.learn-browser`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LearnBrowserParams {
    /// Origine cible autorisée pour la démonstration ou l'observation.
    pub target_origin: ValidatedOrigin,
    /// Description de l'objectif métier à apprendre.
    pub objective: String,
    /// Jeu de données d'exemple optionnel.
    #[serde(default)]
    pub sample_data_source: Option<ValidatedResourcePath>,
    /// Budget de conception maximal en micro-USD (`1..=2_000_000`).
    pub max_cost_microusd: u64,
}

impl LearnBrowserParams {
    /// Contrôle les paramètres d'apprentissage navigateur.
    ///
    /// # Errors
    /// Retourne [`TemplateError::InvalidParameter`] si les bornes ou chaînes sont invalides.
    pub fn validate(&self) -> Result<(), TemplateError> {
        validate_no_control_or_secret("objective", &self.objective, 1, 1024)?;
        if !(1..=MAX_LEARN_BROWSER_COST_MICROUSD).contains(&self.max_cost_microusd) {
            return Err(TemplateError::InvalidParameter {
                field: "max_cost_microusd".to_owned(),
                reason: format!("doit être compris entre 1 et {MAX_LEARN_BROWSER_COST_MICROUSD}"),
            });
        }
        Ok(())
    }
}

/// Paramètres fermés de `template.dev-merge-only`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevMergeOnlyParams {
    /// Identifiant du dépôt enregistré.
    #[serde(serialize_with = "serialize_identifier")]
    pub repository_id: Identifier,
    /// Demande de modification bornée.
    pub change_request: String,
    /// Référence de snapshot de base.
    pub base_snapshot: String,
    /// Branche cible d'intégration (`refs/heads/...`).
    pub target_ref: GitRefName,
}

impl DevMergeOnlyParams {
    /// Contrôle les paramètres du template Dev → Merge.
    ///
    /// # Errors
    /// Retourne [`TemplateError::InvalidParameter`] si un texte dépasse les bornes ou expose un secret.
    pub fn validate(&self) -> Result<(), TemplateError> {
        validate_no_control_or_secret(
            "change_request",
            &self.change_request,
            1,
            MAX_PARAM_TEXT_LEN,
        )?;
        validate_no_control_or_secret("base_snapshot", &self.base_snapshot, 1, 256)?;
        Ok(())
    }
}

/// Paramètres fermés de `template.dev-feature`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevFeatureParams {
    /// Identifiant du dépôt enregistré.
    #[serde(serialize_with = "serialize_identifier")]
    pub repository_id: Identifier,
    /// Demande de modification côté API.
    pub api_change_request: String,
    /// Demande de modification côté interface.
    pub ui_change_request: String,
    /// Référence de snapshot de base.
    pub base_snapshot: String,
    /// Branche cible d'intégration (`refs/heads/...`).
    pub target_ref: GitRefName,
}

impl DevFeatureParams {
    /// Contrôle les paramètres du template Feature parallèle.
    ///
    /// # Errors
    /// Retourne [`TemplateError::InvalidParameter`] si un texte dépasse les bornes ou expose un secret.
    pub fn validate(&self) -> Result<(), TemplateError> {
        validate_no_control_or_secret(
            "api_change_request",
            &self.api_change_request,
            1,
            MAX_PARAM_TEXT_LEN,
        )?;
        validate_no_control_or_secret(
            "ui_change_request",
            &self.ui_change_request,
            1,
            MAX_PARAM_TEXT_LEN,
        )?;
        validate_no_control_or_secret("base_snapshot", &self.base_snapshot, 1, 256)?;
        Ok(())
    }
}

/// Paramètres typés validés pour l'un des six templates Q-20.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuidedTemplateParams {
    /// Paramètres de `template.reconcile-csv`.
    ReconcileCsv(ReconcileCsvParams),
    /// Paramètres de `template.replay-rows`.
    ReplayRows(ReplayRowsParams),
    /// Paramètres de `template.supervised-report`.
    SupervisedReport(SupervisedReportParams),
    /// Paramètres de `template.learn-browser`.
    LearnBrowser(LearnBrowserParams),
    /// Paramètres de `template.dev-merge-only`.
    DevMergeOnly(DevMergeOnlyParams),
    /// Paramètres de `template.dev-feature`.
    DevFeature(DevFeatureParams),
}

impl GuidedTemplateParams {
    /// Identifiant de template correspondant à cette variante.
    #[must_use]
    pub const fn template_id(&self) -> GuidedTemplateId {
        match self {
            Self::ReconcileCsv(_) => GuidedTemplateId::ReconcileCsv,
            Self::ReplayRows(_) => GuidedTemplateId::ReplayRows,
            Self::SupervisedReport(_) => GuidedTemplateId::SupervisedReport,
            Self::LearnBrowser(_) => GuidedTemplateId::LearnBrowser,
            Self::DevMergeOnly(_) => GuidedTemplateId::DevMergeOnly,
            Self::DevFeature(_) => GuidedTemplateId::DevFeature,
        }
    }

    /// Valide les bornes et contraintes sémantiques des paramètres.
    ///
    /// # Errors
    /// Retourne [`TemplateError::InvalidParameter`] en cas d'incohérence ou de valeur interdite.
    pub fn validate(&self) -> Result<(), TemplateError> {
        match self {
            Self::ReconcileCsv(p) => p.validate(),
            Self::ReplayRows(p) => p.validate(),
            Self::SupervisedReport(p) => p.validate(),
            Self::LearnBrowser(p) => p.validate(),
            Self::DevMergeOnly(p) => p.validate(),
            Self::DevFeature(p) => p.validate(),
        }
    }
}

/// Décode et valide de façon fermée des paramètres JSON pour un template Q-20 donné.
///
/// Rejette tout champ inconnu (`deny_unknown_fields`), chemin relatif, référence à `.claude/`,
/// dépassement de borne ou secret littéral (`INV-046`, `INV-052`).
///
/// # Errors
/// Retourne [`TemplateError`] si le JSON est malformé, contient un champ inconnu ou enfreint une contrainte.
pub fn validate_template_params(
    template_id: GuidedTemplateId,
    raw_params: &Value,
) -> Result<GuidedTemplateParams, TemplateError> {
    let params = match template_id {
        GuidedTemplateId::ReconcileCsv => {
            GuidedTemplateParams::ReconcileCsv(deserialize_closed(raw_params)?)
        }
        GuidedTemplateId::ReplayRows => {
            GuidedTemplateParams::ReplayRows(deserialize_closed(raw_params)?)
        }
        GuidedTemplateId::SupervisedReport => {
            GuidedTemplateParams::SupervisedReport(deserialize_closed(raw_params)?)
        }
        GuidedTemplateId::LearnBrowser => {
            GuidedTemplateParams::LearnBrowser(deserialize_closed(raw_params)?)
        }
        GuidedTemplateId::DevMergeOnly => {
            GuidedTemplateParams::DevMergeOnly(deserialize_closed(raw_params)?)
        }
        GuidedTemplateId::DevFeature => {
            GuidedTemplateParams::DevFeature(deserialize_closed(raw_params)?)
        }
    };
    params.validate()?;
    Ok(params)
}

fn deserialize_closed<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, TemplateError> {
    serde_json::from_value(value.clone()).map_err(|err| TemplateError::InvalidParameter {
        field: "parameters".to_owned(),
        // S2 : ne jamais recopier une valeur JSON brute potentiellement secrète issue de serde_json::Error.
        reason: format!(
            "structure ou valeur non conforme au contrat fermé ({:?}, ligne {}, colonne {})",
            err.classify(),
            err.line(),
            err.column()
        ),
    })
}

fn validate_column_list(field: &str, columns: &[String]) -> Result<(), TemplateError> {
    if columns.len() > MAX_COLUMN_LIST_LEN {
        return Err(TemplateError::InvalidParameter {
            field: field.to_owned(),
            reason: format!("au plus {MAX_COLUMN_LIST_LEN} colonnes autorisées"),
        });
    }
    for col in columns {
        validate_column_name(field, col)?;
    }
    Ok(())
}

fn validate_column_name(field: &str, name: &str) -> Result<(), TemplateError> {
    validate_no_control_or_secret(field, name, 1, MAX_COLUMN_NAME_LEN)?;
    if name.starts_with('=') {
        return Err(TemplateError::InvalidParameter {
            field: field.to_owned(),
            reason: "un nom de colonne ne peut pas commencer par `=`".to_owned(),
        });
    }
    Ok(())
}

const fn is_unicode_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

fn validate_no_control_or_secret(
    field: &str,
    value: &str,
    min_chars: usize,
    max_chars: usize,
) -> Result<(), TemplateError> {
    let count = value.chars().count();
    if count < min_chars || count > max_chars {
        return Err(TemplateError::InvalidParameter {
            field: field.to_owned(),
            reason: format!("longueur {count} hors de la plage [{min_chars}..={max_chars}]"),
        });
    }
    if value
        .chars()
        .any(|ch| (ch.is_control() && !matches!(ch, ' ')) || is_unicode_format_char(ch))
    {
        return Err(TemplateError::InvalidParameter {
            field: field.to_owned(),
            reason: "caractère de contrôle ou de format Unicode interdit".to_owned(),
        });
    }
    if contains_literal_secret(value) {
        return Err(TemplateError::InvalidParameter {
            field: field.to_owned(),
            reason: "secret littéral interdit dans les paramètres (utiliser une SecretRef)"
                .to_owned(),
        });
    }
    Ok(())
}

/// Détecte la présence d'un secret littéral dans une chaîne utilisateur (`INV-052`).
#[must_use]
pub fn contains_literal_secret(text: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "sk-ant-",
        "sk-proj-",
        "sk-live-",
        "sk-test-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "glpat-",
        "AKIA",
        "AIza",
        "-----BEGIN ",
    ];
    if PREFIXES.iter().any(|prefix| text.contains(prefix)) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("bearer ")
        || lower.contains("anthropic_api_key=")
        || lower.contains("openai_api_key=")
        || lower.contains("unleash_dev_")
        || lower.contains("password=")
        || lower.contains("api_key=")
    {
        return true;
    }
    // Détecte toutes les occurrences de `sk-<alnum>=16+`.
    for (pos, _) in text.match_indices("sk-") {
        let rest = text.get(pos + 3..).unwrap_or("");
        let token_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
            .count();
        if token_len >= 16 {
            return true;
        }
    }
    // Détecte des identifiants dans toute URL présente (`scheme://user[:pass]@host`).
    for (scheme_end, _) in text.match_indices("://") {
        let after_scheme = text.get(scheme_end + 3..).unwrap_or("");
        let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
        if let Some((userinfo, _host)) = authority.split_once('@')
            && !userinfo.is_empty()
        {
            return true;
        }
    }
    false
}
